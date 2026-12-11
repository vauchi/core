// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! BLE Encrypted Handshake Session
//!
//! Four-phase state machine for bidirectional encrypted BLE contact exchange
//! with commitment scheme for atomic reciprocity.
//!
//! ## Protocol Overview
//!
//! ```text
//! Phase 1 (Initiator → Responder): KeyOffer
//!   [version(1)][identity_pub(32)][exchange_pub(32)][ephemeral_pub(32)]
//!   [nonce(16)][timestamp(8)][oob_nonce_echo(16)] = 137 bytes
//!
//! Phase 2 (Responder → Initiator): KeyAck + commitment + encrypted card
//!   [version(1)][identity_pub(32)][exchange_pub(32)][ephemeral_pub(32)]
//!   [nonce(16)][commitment(32)][sender_timestamp(8)] = 153 bytes
//!   + encrypted card bytes (separate BLE data characteristic)
//!
//! Phase 3 (Initiator → Responder): commitment + encrypted card
//!   [commitment(32)] + encrypted card bytes
//!
//! Phase 4 (Both sides): Reveal — verify commitments, decrypt
//! ```
//!
//! Since v5 the encrypted card is an envelope carrying the sender's signed
//! device registry and a device proof over the handshake transcript
//! (`ble_envelope`, vauchi/private#1572).
//!
//! ## Key Derivation (v5 wire; identity binding since v2)
//!
//! Two DH operations: identity binding (DH1) + forward secrecy (DH2):
//! ```text
//! dh1 = our_identity_x25519.dh(their_exchange_pub)  // identity binding
//! dh2 = our_ephemeral.dh(their_ephemeral)            // forward secrecy
//! ikm = dh1 || dh2  (64 bytes)
//! salt = sorted(our_nonce, their_nonce)
//! info = b"vauchi-ble-handshake-v5" || sorted(our_exchange_pub, their_exchange_pub)
//! session_key = HKDF(salt, ikm, info)
//! ```
//!
//! ## Commitment Scheme
//!
//! Each side commits to their encrypted card before seeing the other's:
//! `commitment = SHA-256(encrypted_card_bytes)`
//!
//! This prevents a malicious party from crafting their card based on
//! the other's card content.
//!
//! ## Security Properties
//!
//! - **Forward secrecy**: Ephemeral X25519 keypairs are per-session.
//! - **Atomic reciprocity**: Commitment scheme ensures both cards are
//!   locked before either is revealed.
//! - **Context binding**: AAD binds ciphertext to sender/receiver identity
//!   and timestamp, preventing replay and misdirection.
//! - **Expiry**: KeyOffer timestamps expire after 60 seconds.
//! - **Self-exchange prevention**: Identity key comparison rejects
//!   attempts to exchange with yourself.

#![cfg_attr(
    not(test),
    deny(
        clippy::arithmetic_side_effects,
        clippy::indexing_slicing,
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic
    )
)]

use std::collections::HashMap;

use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use zeroize::Zeroize;

use super::ble_envelope::{self, HandshakeSide, OwnRegistry};
use super::ble_payload::BleCardPayload;
use super::error::ExchangeError;
use super::key_agreement::X25519KeyPair;
use crate::crypto::SigningKeyPair;
use crate::crypto::encryption::{self, SymmetricKey};
use crate::crypto::hkdf::HKDF;
use crate::identity::{Identity, RegistryBroadcast};

/// HKDF info prefix for BLE handshake key derivation. Bumped in
/// lockstep with the wire version (ADR-007): v5 keys must not collide
/// with v4 keys even when DH inputs are identical (same pattern as the
/// v1 → v2 bump shipped in `core@a388d78e`).
pub const BLE_HANDSHAKE_INFO: &[u8] = b"vauchi-ble-handshake-v5";

/// Protocol version byte (v5: the encrypted card carries the sender's
/// device registry and a session-bound device proof, vauchi/private#1572;
/// v4: KeyOffer carries a 16-byte OOB nonce echo for bootstrap binding,
/// ADR-053; v3 added `sender_timestamp` to the KeyAck for AAD
/// reconstruction under clock drift).
pub const BLE_HANDSHAKE_VERSION: u8 = 0x05;

/// Maximum age of a KeyOffer before it is considered expired (seconds).
const BLE_HANDSHAKE_EXPIRY_SECS: u64 = 60;

/// Size of the random nonce in KeyOffer/KeyAck messages.
const NONCE_SIZE: usize = 16;

/// KeyOffer wire size: version(1) + identity(32) + exchange(32) + ephemeral(32) + nonce(16) + timestamp(8).
// v4 appends a 16-byte OOB nonce echo after the timestamp — zeroes
// when the session was not OOB-bootstrapped (no QR scan / NFC tap).
// This is the EXACT minimum: the `< KEY_OFFER_SIZE` ingress guard makes
// the fixed `[121..137]` echo slice safe — keep guard and slice in sync.
pub const KEY_OFFER_SIZE: usize = 1 + 32 + 32 + 32 + NONCE_SIZE + 8 + NONCE_SIZE;

/// KeyAck wire size (v3): version(1) + identity(32) + exchange(32) +
/// ephemeral(32) + nonce(16) + commitment(32) + sender_timestamp(8).
///
/// The trailing `sender_timestamp` was added in v3 — pre-v3 KeyAcks
/// were 145 bytes and the receiver had no value to plug into AAD
/// reconstruction (problem record `2026-05-21-ble-aad-asymmetry`).
pub const KEY_ACK_SIZE: usize = 1 + 32 + 32 + 32 + NONCE_SIZE + 32 + 8;

/// State of a BLE handshake session.
///
/// Tracks the 4-phase protocol progression from key exchange through
/// commitment verification to completed card exchange.
#[derive(Debug)]
#[non_exhaustive]
pub enum BleHandshakeState {
    /// Session created, no action taken yet.
    Idle,
    /// Initiator has sent KeyOffer, awaiting KeyAck.
    KeyOfferSent { exchange_id: [u8; 32] },
    /// Responder has received KeyOffer, derived session key, encrypted card.
    KeyOfferReceived { exchange_id: [u8; 32] },
    /// Session key established, ready to send/receive encrypted payloads.
    SessionEstablished { exchange_id: [u8; 32] },
    /// Local encrypted card has been sent.
    SendingPayload { exchange_id: [u8; 32] },
    /// Awaiting remote encrypted card + commitment verification.
    AwaitingPayload {
        exchange_id: [u8; 32],
        local_commitment: [u8; 32],
    },
    /// Both encrypted cards received, pending reveal/verification.
    PayloadsExchanged {
        exchange_id: [u8; 32],
        local_commitment: [u8; 32],
        remote_commitment: [u8; 32],
        remote_encrypted: Vec<u8>,
    },
    /// Reveal has been sent, pending completion.
    RevealSent { exchange_id: [u8; 32] },
    /// Exchange completed successfully.
    Complete {
        local_card: BleCardPayload,
        remote_card: BleCardPayload,
    },
    /// Exchange failed.
    Failed { reason: ExchangeError },
}

/// Result of a completed BLE exchange.
#[derive(Debug, Clone)]
pub struct BleExchangeResult {
    /// The local card that was sent.
    pub local_card: BleCardPayload,
    /// The remote card that was received and decrypted.
    pub remote_card: BleCardPayload,
    /// The peer's device registry, signed by the identity its card names
    /// and proved by one of its devices over this handshake; `None` when
    /// the peer sent none.
    pub remote_registry: Option<RegistryBroadcast>,
}

/// Manages the 4-phase BLE encrypted handshake.
///
/// Each session uses a fresh ephemeral X25519 keypair and a random nonce.
/// The session key is derived via single DH + HKDF. Encrypted cards are
/// committed before exchange to ensure atomic reciprocity.
///
/// # Key Lifecycle
///
/// - Ephemeral X25519 keypair: generated in constructor, consumed during key derivation.
/// - Session nonce (16 bytes): generated from OS CSPRNG in constructor.
/// - Session key: derived during Phase 2 processing, zeroized on Drop.
/// - Private key material: should not be used after `derive_session_key` completes.
pub struct BleHandshakeSession {
    state: BleHandshakeState,
    our_exchange_keypair: X25519KeyPair,
    our_identity_exchange_keypair: X25519KeyPair,
    our_nonce: [u8; NONCE_SIZE],
    our_identity_key: [u8; 32],
    our_exchange_key: [u8; 32],
    our_card: BleCardPayload,
    our_timestamp: u64,
    /// The PEER's offer/ack timestamp, parsed off the wire and held so
    /// the reciprocal-decrypt site can reconstruct AAD with the value
    /// the sender used to encrypt. `None` until the first wire message
    /// from the peer has been parsed. v3 wire format addition (problem
    /// record `2026-05-21-ble-aad-asymmetry`).
    their_timestamp: Option<u64>,
    session_key: Option<SymmetricKey>,
    their_card: Option<BleCardPayload>,
    their_identity_key: Option<[u8; 32]>,
    /// The peer's handshake exchange key, which its card must repeat
    /// (vauchi/private#941).
    their_exchange_key: Option<[u8; 32]>,
    /// Reciprocity confirmation tokens (design spec §2), derived from the
    /// agreed session key once key agreement completes. `our_confirmation_token`
    /// is sent to prove our side persisted; `expected_their_token` is checked
    /// against the peer's token to confirm reciprocity over the native BLE
    /// channel (relay-free). Both peers derive a cross-matching pair.
    our_confirmation_token: Option<[u8; 32]>,
    expected_their_token: Option<[u8; 32]>,
    our_encrypted_card: Option<Vec<u8>>,
    our_commitment: Option<[u8; 32]>,
    their_commitment: Option<[u8; 32]>,
    /// Set once this side has taken a KeyAck: it is the initiator, and the
    /// responder's reveal is what checks the commitment in that ack. The
    /// responder checked the initiator's in `process_committed_payload`
    /// and completes without one (vauchi/private#949).
    awaits_reveal: bool,
    their_encrypted_card: Option<Vec<u8>>,
    completed_cache: HashMap<[u8; 32], BleExchangeResult>,
    /// OOB-bootstrap binding (v4): identity pin + exchange-key pin + nonce
    /// echo. See `2026-06-10-oob-bootstrap-exchange-rituals-design.md` Tier 0.
    expected_peer: Option<[u8; 32]>,
    /// Pinned X25519 exchange key (from the scanned QR). The identity pin
    /// alone is insufficient — the Ed25519 identity never enters the DH; the
    /// X25519 exchange key does — so an unpinned exchange key lets a MITM
    /// present the (public) identity while substituting its own DH key.
    expected_exchange_key: Option<[u8; 32]>,
    oob_nonce: Option<[u8; NONCE_SIZE]>,
    required_oob_nonce: Option<[u8; NONCE_SIZE]>,
    /// The echo of the one KeyOffer this responder accepted: ADR-053 makes
    /// the OOB nonce single-use, so a replay of that offer, or a second
    /// scanner of the same QR, is refused for the life of the session,
    /// across resets (vauchi/private#892).
    spent_oob_echo: Option<[u8; NONCE_SIZE]>,
    /// The device registry we send, kept across resets.
    own_registry: Option<OwnRegistry>,
    /// Both sides' handshake keys, hashed once key agreement completes;
    /// what the device proofs sign.
    transcript: Option<[u8; 32]>,
    their_registry: Option<RegistryBroadcast>,
}

impl BleHandshakeSession {
    /// Creates a new initiator session.
    ///
    /// The initiator sends the first KeyOffer message and drives the protocol forward.
    /// Generates a fresh ephemeral X25519 keypair and random nonce.
    pub fn new_initiator(identity: &Identity, card: BleCardPayload, now: u64) -> Self {
        Self::new(identity, card, now)
    }

    /// Creates a new responder session.
    ///
    /// The responder waits for a KeyOffer, then responds with KeyAck + encrypted card.
    /// Generates a fresh ephemeral X25519 keypair and random nonce.
    pub fn new_responder(identity: &Identity, card: BleCardPayload, now: u64) -> Self {
        Self::new(identity, card, now)
    }

    /// Creates an initiator session from raw key bytes.
    ///
    /// Used by mobile bindings that don't have access to a full `Identity` object.
    /// Requires both the Ed25519 signing key and the X25519 exchange keypair.
    pub fn new_initiator_from_key(
        identity_key: [u8; 32],
        identity_exchange_keypair: X25519KeyPair,
        card: BleCardPayload,
        now: u64,
    ) -> Self {
        let exchange_key = *identity_exchange_keypair.public_key();
        Self::new_from_keys(
            identity_key,
            identity_exchange_keypair,
            exchange_key,
            card,
            now,
        )
    }

    /// Creates a responder session from raw key bytes.
    ///
    /// Used by mobile bindings that don't have access to a full `Identity` object.
    /// Requires both the Ed25519 signing key and the X25519 exchange keypair.
    pub fn new_responder_from_key(
        identity_key: [u8; 32],
        identity_exchange_keypair: X25519KeyPair,
        card: BleCardPayload,
        now: u64,
    ) -> Self {
        let exchange_key = *identity_exchange_keypair.public_key();
        Self::new_from_keys(
            identity_key,
            identity_exchange_keypair,
            exchange_key,
            card,
            now,
        )
    }

    /// Internal constructor shared by initiator and responder.
    fn new(identity: &Identity, card: BleCardPayload, now: u64) -> Self {
        let identity_exchange_keypair = identity.exchange_keypair();
        let exchange_key = *identity_exchange_keypair.public_key();
        Self::new_from_keys(
            *identity.signing_public_key(),
            identity_exchange_keypair,
            exchange_key,
            card,
            now,
        )
    }

    /// Pin the expected peer identity (Ed25519 signing key) received
    /// over an OOB channel (scanned QR / NFC tap). Once set, a wire
    /// identity that differs aborts the handshake with
    /// [`ExchangeError::IdentityMismatch`] — the radio cannot
    /// substitute a peer the human didn't point at.
    pub fn expect_peer(&mut self, identity_key: [u8; 32]) {
        self.expected_peer = Some(identity_key);
    }

    /// Pin the expected peer X25519 exchange key received over the same OOB
    /// channel as [`Self::expect_peer`]. Required for real MITM defense: the
    /// pinned Ed25519 identity is never used in the DH, so without also pinning
    /// the exchange key (the actual DH input) an attacker presenting the
    /// public identity but its own exchange key completes the handshake as the
    /// pinned peer. A wire exchange key that differs aborts with
    /// [`ExchangeError::ExchangeKeyMismatch`].
    pub fn expect_exchange_key(&mut self, exchange_key: [u8; 32]) {
        self.expected_exchange_key = Some(exchange_key);
    }

    /// Carry the OOB session nonce (from the scanned/tapped payload)
    /// in our KeyOffer so the displayer can verify we actually saw it.
    /// Initiator-side counterpart of [`Self::require_oob_nonce`].
    pub fn set_oob_nonce(&mut self, nonce: [u8; NONCE_SIZE]) {
        self.oob_nonce = Some(nonce);
    }

    /// Require the KeyOffer to echo the OOB nonce this device
    /// displayed/transmitted; absence or mismatch aborts with
    /// [`ExchangeError::OobNonceMismatch`] — winning the radio race is
    /// not enough, the connector must have seen the QR/tap.
    pub fn require_oob_nonce(&mut self, nonce: [u8; NONCE_SIZE]) {
        self.required_oob_nonce = Some(nonce);
    }

    /// Send `registry` with our card, proved by `device_key` over this
    /// handshake, so the peer can address our devices with card updates.
    pub fn carry_registry(&mut self, registry: &RegistryBroadcast, device_key: SigningKeyPair) {
        self.own_registry = Some(OwnRegistry::new(registry, device_key));
    }

    /// The transcript the device proofs sign: the initiator's keys, then the
    /// responder's, whichever side we are.
    fn transcript_with(&self, theirs: HandshakeSide<'_>, we_initiated: bool) -> [u8; 32] {
        let ours = HandshakeSide {
            identity: &self.our_identity_key,
            exchange: &self.our_exchange_key,
            ephemeral: self.our_exchange_keypair.public_key(),
            nonce: &self.our_nonce,
        };
        if we_initiated {
            ble_envelope::transcript(&ours, &theirs)
        } else {
            ble_envelope::transcript(&theirs, &ours)
        }
    }

    /// Internal constructor from raw key material.
    fn new_from_keys(
        identity_key: [u8; 32],
        identity_exchange_keypair: X25519KeyPair,
        exchange_key: [u8; 32],
        card: BleCardPayload,
        now: u64,
    ) -> Self {
        let nonce: [u8; NONCE_SIZE] = crate::crypto::random_bytes();

        let timestamp = now;

        Self {
            state: BleHandshakeState::Idle,
            our_exchange_keypair: X25519KeyPair::generate(),
            our_identity_exchange_keypair: identity_exchange_keypair,
            our_nonce: nonce,
            our_identity_key: identity_key,
            our_exchange_key: exchange_key,
            our_card: card,
            our_timestamp: timestamp,
            their_timestamp: None,
            session_key: None,
            their_card: None,
            their_identity_key: None,
            their_exchange_key: None,
            our_confirmation_token: None,
            expected_their_token: None,
            our_encrypted_card: None,
            our_commitment: None,
            their_commitment: None,
            awaits_reveal: false,
            their_encrypted_card: None,
            completed_cache: HashMap::new(),
            expected_peer: None,
            expected_exchange_key: None,
            oob_nonce: None,
            required_oob_nonce: None,
            spent_oob_echo: None,
            own_registry: None,
            transcript: None,
            their_registry: None,
        }
    }

    /// Returns the current handshake state.
    pub fn state(&self) -> &BleHandshakeState {
        &self.state
    }

    /// Our reciprocity confirmation token, once key agreement completes.
    pub fn our_confirmation_token(&self) -> Option<&[u8; 32]> {
        self.our_confirmation_token.as_ref()
    }

    /// The peer's expected confirmation token, once key agreement completes.
    pub fn expected_their_token(&self) -> Option<&[u8; 32]> {
        self.expected_their_token.as_ref()
    }

    /// Build the encrypted reciprocity confirmation ack (design P1) — our token
    /// AEAD-sealed under the session key, via the transport-agnostic
    /// `reciprocity_tokens::build_ack`. MUST be emitted only after our contact
    /// and ratchet are durably persisted (G1: "peer received my token ⇒ I
    /// persisted"). `None` until key agreement produced the tokens.
    pub fn build_reciprocity_ack(&self) -> Option<Vec<u8>> {
        super::reciprocity_tokens::build_ack(
            self.session_key.as_ref()?,
            &self.our_confirmation_token?,
            self.our_identity_key.as_slice(),
            self.their_identity_key?.as_slice(),
        )
    }

    /// Verify an incoming reciprocity ack against `expected_their_token` via the
    /// transport-agnostic `reciprocity_tokens::verify_ack`. `Ok(Some(peer_id))`
    /// = Confirmed (returns the peer identity so the caller resolves the
    /// contact); `Ok(None)` = mismatch (keep Pending, fail-safe); `Err` =
    /// malformed / undecryptable. Tampering, a MITM's token, or a foreign-
    /// session replay all fail — a false Confirmed is impossible.
    pub fn process_reciprocity_ack(&self, ack: &[u8]) -> Result<Option<[u8; 32]>, ExchangeError> {
        let session_key = self
            .session_key
            .as_ref()
            .ok_or_else(|| ExchangeError::InvalidState("no session key for ack".into()))?;
        let expected = self
            .expected_their_token
            .ok_or_else(|| ExchangeError::InvalidState("no expected token for ack".into()))?;
        let their_id = self
            .their_identity_key
            .ok_or_else(|| ExchangeError::InvalidState("no peer identity for ack".into()))?;
        let confirmed = super::reciprocity_tokens::verify_ack(
            session_key,
            &expected,
            self.our_identity_key.as_slice(),
            their_id.as_slice(),
            ack,
        )
        .map_err(|()| ExchangeError::BleDecryptionFailed)?;
        Ok(confirmed.then_some(their_id))
    }

    /// Derive + store the reciprocity confirmation token pair from the agreed
    /// session key (design spec §2), via the shared transport-agnostic
    /// primitive. No-op until `session_key` + `their_identity_key` are set;
    /// both peers derive a cross-matching pair.
    fn store_confirmation_tokens(&mut self) {
        if let (Some(session_key), Some(their_id)) =
            (self.session_key.as_ref(), self.their_identity_key)
        {
            let (our, their) = super::reciprocity_tokens::derive_confirmation_tokens(
                session_key.as_bytes(),
                &self.our_identity_key,
                &their_id,
            );
            self.our_confirmation_token = Some(*our);
            self.expected_their_token = Some(*their);
        }
    }

    /// The derived session key, available once the handshake has
    /// produced it (responder: after `process_key_offer`; initiator:
    /// after `process_key_ack`). Used as the exchanged contact's
    /// transport key + Double Ratchet seed when persisting the peer
    /// card. `None` before key agreement.
    pub fn session_key(&self) -> Option<&SymmetricKey> {
        self.session_key.as_ref()
    }

    /// Phase 1 (Initiator): Create and serialize a KeyOffer message.
    ///
    /// Produces a 137-byte v4 message:
    /// `[version(1)][identity_pub(32)][exchange_pub(32)][ephemeral_pub(32)][nonce(16)][timestamp(8)][oob_nonce(16)]`
    /// The trailing `oob_nonce` echoes the OOB bootstrap payload's
    /// session nonce ([`Self::set_oob_nonce`]); all-zero when the
    /// session was not OOB-bootstrapped.
    ///
    /// Transitions: `Idle → KeyOfferSent`
    pub fn create_key_offer(&mut self) -> Result<Vec<u8>, ExchangeError> {
        if !matches!(self.state, BleHandshakeState::Idle) {
            return Err(ExchangeError::InvalidState(
                "Expected Idle state for key offer".into(),
            ));
        }
        ble_envelope::check_fits(&self.our_card, self.own_registry.as_ref())?;

        let mut offer = Vec::with_capacity(KEY_OFFER_SIZE);
        offer.push(BLE_HANDSHAKE_VERSION);
        offer.extend_from_slice(&self.our_identity_key);
        offer.extend_from_slice(&self.our_exchange_key);
        offer.extend_from_slice(self.our_exchange_keypair.public_key());
        offer.extend_from_slice(&self.our_nonce);
        offer.extend_from_slice(&self.our_timestamp.to_be_bytes());
        offer.extend_from_slice(&self.oob_nonce.unwrap_or([0u8; NONCE_SIZE]));

        let exchange_id = compute_exchange_id(
            &self.our_identity_key,
            self.our_exchange_keypair.public_key(),
        );
        self.state = BleHandshakeState::KeyOfferSent { exchange_id };

        Ok(offer)
    }

    /// Our Ed25519 identity signing key — the first 32 bytes (after the version
    /// byte) of every KeyOffer we send. Used by glare resolution to compare
    /// against the peer's identity in a received KeyOffer.
    pub fn our_identity_key(&self) -> &[u8; 32] {
        &self.our_identity_key
    }

    /// Rewind to a fresh `Idle` session, regenerating the ephemeral exchange keypair
    /// and nonce, while keeping our identity, card, and OOB bindings. Used for
    /// glare resolution: an initiator that has already sent its KeyOffer
    /// (`KeyOfferSent`) and then loses the identity-key tiebreak yields to
    /// responder, and must reset to `Idle` so `process_key_offer` accepts the
    /// peer's offer. The stale ephemeral is dropped (zeroized); the KeyOffer we
    /// sent is ignored by the peer (which stays initiator).
    pub fn reset(&mut self, now: u64) {
        self.state = BleHandshakeState::Idle;
        self.our_exchange_keypair = X25519KeyPair::generate();
        self.our_nonce = crate::crypto::random_bytes();
        self.our_timestamp = now;
        self.their_timestamp = None;
        self.session_key = None;
        self.their_card = None;
        self.their_identity_key = None;
        self.their_exchange_key = None;
        self.transcript = None;
        self.their_registry = None;
        self.our_confirmation_token = None;
        self.expected_their_token = None;
        self.our_encrypted_card = None;
        self.our_commitment = None;
        self.their_commitment = None;
        self.their_encrypted_card = None;
        // Kept: our_identity_key/identity_exchange_keypair/exchange_key/card,
        // completed_cache, and the OOB pins (expected_peer/exchange_key,
        // oob_nonce, required_oob_nonce).
    }

    /// Phase 2 (Responder): Process a KeyOffer, derive session key, return KeyAck + encrypted card.
    ///
    /// Parses the initiator's 121-byte KeyOffer, validates version and
    /// timestamp, detects self-exchange, persists the initiator's
    /// `their_timestamp` for the eventual reciprocal-decrypt AAD at
    /// `complete_exchange`, derives the shared session key via
    /// DH1 (identity binding) + DH2 (forward secrecy) + HKDF, encrypts our
    /// card, and computes commitment.
    ///
    /// Returns `(key_ack_bytes, encrypted_card_bytes)`.
    ///
    /// Transitions: `Idle → AwaitingPayload`
    pub fn process_key_offer(
        &mut self,
        their_offer: &[u8],
        now: u64,
    ) -> Result<(Vec<u8>, Vec<u8>), ExchangeError> {
        if !matches!(self.state, BleHandshakeState::Idle) {
            return Err(ExchangeError::InvalidState(
                "Expected Idle state for processing key offer".into(),
            ));
        }
        ble_envelope::check_fits(&self.our_card, self.own_registry.as_ref())?;

        if their_offer.len() != KEY_OFFER_SIZE {
            return Err(ExchangeError::InvalidBleFormat);
        }

        let mut fields = crate::byte_reader::ByteReader::new(their_offer);
        let [version] = fields.array().ok_or(ExchangeError::InvalidBleFormat)?;
        if version != BLE_HANDSHAKE_VERSION {
            return Err(ExchangeError::InvalidProtocolVersion);
        }

        let their_identity: [u8; 32] = fields.array().ok_or(ExchangeError::InvalidBleFormat)?;
        let their_exchange: [u8; 32] = fields.array().ok_or(ExchangeError::InvalidBleFormat)?;
        let their_ephemeral: [u8; 32] = fields.array().ok_or(ExchangeError::InvalidBleFormat)?;
        let their_nonce: [u8; NONCE_SIZE] =
            fields.array().ok_or(ExchangeError::InvalidBleFormat)?;
        let their_timestamp =
            u64::from_be_bytes(fields.array().ok_or(ExchangeError::InvalidBleFormat)?);

        if their_identity == self.our_identity_key {
            return Err(ExchangeError::SelfExchange);
        }

        // OOB bootstrap binding (v4) — both checks run before any key
        // derivation so a rejected peer never advances session state.
        if let Some(expected) = self.expected_peer
            && !bool::from(their_identity.ct_eq(&expected))
        {
            return Err(ExchangeError::IdentityMismatch);
        }
        // Pin the DH input, not just the (public, DH-inert) identity: the
        // exchange key is what derive_session_key actually consumes.
        if let Some(expected_exchange) = self.expected_exchange_key
            && !bool::from(their_exchange.ct_eq(&expected_exchange))
        {
            return Err(ExchangeError::ExchangeKeyMismatch);
        }
        let their_oob_echo: [u8; NONCE_SIZE] =
            fields.array().ok_or(ExchangeError::InvalidBleFormat)?;
        if let Some(required) = self.required_oob_nonce
            && !bool::from(their_oob_echo.ct_eq(&required))
        {
            return Err(ExchangeError::OobNonceMismatch);
        }
        if self.required_oob_nonce.is_some()
            && let Some(spent) = self.spent_oob_echo
            && bool::from(their_oob_echo.ct_eq(&spent))
        {
            return Err(ExchangeError::OobNonceReplayed);
        }

        if now.saturating_sub(their_timestamp) > BLE_HANDSHAKE_EXPIRY_SECS {
            return Err(ExchangeError::BleExpired);
        }
        // A Glance displayer's own age is its QR's window: the connector
        // chooses `t_S` unsigned, so it cannot reopen it (private#948).
        if self.required_oob_nonce.is_some()
            && now.saturating_sub(self.our_timestamp) > BLE_HANDSHAKE_EXPIRY_SECS
        {
            return Err(ExchangeError::BleExpired);
        }

        let exchange_id = compute_exchange_id(&their_identity, &their_ephemeral);

        if self.completed_cache.contains_key(&exchange_id) {
            return Err(ExchangeError::InvalidState(
                "Exchange already processed".into(),
            ));
        }

        let transcript = self.transcript_with(
            HandshakeSide {
                identity: &their_identity,
                exchange: &their_exchange,
                ephemeral: &their_ephemeral,
                nonce: &their_nonce,
            },
            false,
        );

        // Derive session key: DH1 (identity binding) + DH2 (forward secrecy) + HKDF
        let session_key = derive_session_key(&SessionKeyParams {
            our_identity: &self.our_identity_exchange_keypair,
            their_exchange_pub: &their_exchange,
            our_ephemeral: &self.our_exchange_keypair,
            their_ephemeral: &their_ephemeral,
            our_exchange_pub: &self.our_exchange_key,
            our_nonce: &self.our_nonce,
            their_nonce: &their_nonce,
        })?;

        // Build AAD: sender_identity || receiver_identity || timestamp
        let aad = build_aad(&self.our_identity_key, &their_identity, self.our_timestamp);

        let plaintext = ble_envelope::seal_plaintext(
            &self.our_card,
            self.own_registry.as_ref(),
            &self.our_identity_key,
            false,
            &transcript,
        )?;
        let encrypted_card = encryption::encrypt_with_ad(&session_key, &plaintext, &aad)
            .map_err(|_| ExchangeError::CryptoError)?;

        // Compute commitment: SHA-256(encrypted_card)
        let commitment = compute_commitment(&encrypted_card);

        // Build v4 KeyAck (structure unchanged from v3; the OOB slot is
        // KeyOffer-only in Tier 0): version(1) + identity(32) + exchange(32) + ephemeral(32)
        //                   + nonce(16) + commitment(32) + sender_timestamp(8) = 153
        let mut ack = Vec::with_capacity(KEY_ACK_SIZE);
        ack.push(BLE_HANDSHAKE_VERSION);
        ack.extend_from_slice(&self.our_identity_key);
        ack.extend_from_slice(&self.our_exchange_key);
        ack.extend_from_slice(self.our_exchange_keypair.public_key());
        ack.extend_from_slice(&self.our_nonce);
        ack.extend_from_slice(&commitment);
        ack.extend_from_slice(&self.our_timestamp.to_be_bytes());

        self.session_key = Some(session_key);
        self.their_identity_key = Some(their_identity);
        self.their_exchange_key = Some(their_exchange);
        self.transcript = Some(transcript);
        self.store_confirmation_tokens();
        // Persist initiator's offer-timestamp for the reciprocal-decrypt
        // AAD reconstruction in `complete_exchange` (v3 AAD-asymmetry fix).
        self.their_timestamp = Some(their_timestamp);
        self.our_encrypted_card = Some(encrypted_card.clone());
        self.our_commitment = Some(commitment);
        if self.required_oob_nonce.is_some() {
            self.spent_oob_echo = Some(their_oob_echo);
        }
        self.state = BleHandshakeState::AwaitingPayload {
            exchange_id,
            local_commitment: commitment,
        };

        Ok((ack, encrypted_card))
    }

    /// Phase 2 (Initiator): Process KeyAck + encrypted card from responder.
    ///
    /// Parses the responder's 153-byte v3 KeyAck, derives the session key
    /// via DH1 + DH2, verifies the responder's commitment against their
    /// encrypted card, decrypts the responder's card, encrypts our own card,
    /// and computes our commitment.
    ///
    /// Returns `(our_commitment, our_encrypted_card)`.
    ///
    /// `now` is the current Unix time in seconds. Used twice:
    /// (a) initiator-side session timeout — the ack is rejected if more
    ///     than `BLE_HANDSHAKE_EXPIRY_SECS` have elapsed since this
    ///     session sent its offer (catches replayed-ack-delivered-late);
    /// (b) freshness check on the peer's `sender_timestamp` parsed off
    ///     the v3 wire (mirror of `process_key_offer:345`).
    /// v3 carries `sender_timestamp` so the receiver can both
    /// freshness-check it and use it for AAD reconstruction; v2 had no
    /// timestamp slot and the receiver was forced to use its own
    /// `self.our_timestamp` for AAD, breaking AEAD under clock drift
    /// (problem record `2026-05-21-ble-aad-asymmetry`).
    ///
    /// Transitions: `KeyOfferSent → PayloadsExchanged`
    pub fn process_key_ack(
        &mut self,
        their_ack: &[u8],
        their_encrypted_card: &[u8],
        now: u64,
    ) -> Result<(Vec<u8>, Vec<u8>), ExchangeError> {
        let exchange_id = match &self.state {
            BleHandshakeState::KeyOfferSent { exchange_id } => *exchange_id,
            _ => {
                return Err(ExchangeError::InvalidState(
                    "Expected KeyOfferSent state for processing key ack".into(),
                ));
            }
        };

        // Initiator-side session timeout: reject ack arriving after
        // `BLE_HANDSHAKE_EXPIRY_SECS` since the offer was created.
        // `saturating_sub` handles clock-skew where `now < our_timestamp`
        // (yields 0, never expires); negative drift is treated as
        // "session still fresh" rather than "always expired".
        if now.saturating_sub(self.our_timestamp) > BLE_HANDSHAKE_EXPIRY_SECS {
            return Err(ExchangeError::BleExpired);
        }

        if their_ack.len() < KEY_ACK_SIZE {
            return Err(ExchangeError::InvalidBleFormat);
        }

        let mut fields = crate::byte_reader::ByteReader::new(their_ack);
        let [version] = fields.array().ok_or(ExchangeError::InvalidBleFormat)?;
        if version != BLE_HANDSHAKE_VERSION {
            return Err(ExchangeError::InvalidProtocolVersion);
        }

        let their_identity: [u8; 32] = fields.array().ok_or(ExchangeError::InvalidBleFormat)?;

        // Self-exchange check (mirror of `process_key_offer:340`).
        // Without this, a reflection attack reaches the
        // commitment-derivation layer instead of failing at the
        // identity layer the way the responder side already does.
        if their_identity == self.our_identity_key {
            return Err(ExchangeError::SelfExchange);
        }

        // OOB bootstrap binding (v4): the scanner pinned the identity
        // it scanned; a different wire identity is a radio interloper.
        if let Some(expected) = self.expected_peer
            && !bool::from(their_identity.ct_eq(&expected))
        {
            return Err(ExchangeError::IdentityMismatch);
        }

        let their_exchange: [u8; 32] = fields.array().ok_or(ExchangeError::InvalidBleFormat)?;
        // Pin the DH input (see process_key_offer): the scanner pinned the
        // displayer's QR-authenticated exchange key; a foreign one is a MITM
        // presenting the public identity but its own key-agreement key.
        if let Some(expected_exchange) = self.expected_exchange_key
            && !bool::from(their_exchange.ct_eq(&expected_exchange))
        {
            return Err(ExchangeError::ExchangeKeyMismatch);
        }
        let their_ephemeral: [u8; 32] = fields.array().ok_or(ExchangeError::InvalidBleFormat)?;
        let their_nonce: [u8; NONCE_SIZE] =
            fields.array().ok_or(ExchangeError::InvalidBleFormat)?;
        let their_commitment: [u8; 32] = fields.array().ok_or(ExchangeError::InvalidBleFormat)?;
        let their_ack_timestamp =
            u64::from_be_bytes(fields.array().ok_or(ExchangeError::InvalidBleFormat)?);

        // Freshness check on the peer-supplied timestamp (mirror of
        // `process_key_offer:345`). Without this, a v3 ack carrying an
        // old-but-self-consistent timestamp would authenticate; the
        // session timeout above only covers ack-delivery latency on
        // our own clock, not the responder's claimed ack-creation time.
        if now.saturating_sub(their_ack_timestamp) > BLE_HANDSHAKE_EXPIRY_SECS {
            return Err(ExchangeError::BleExpired);
        }

        // Verify commitment: SHA-256(encrypted_card) must match
        let computed_commitment = compute_commitment(their_encrypted_card);
        if !bool::from(computed_commitment.ct_eq(&their_commitment)) {
            return Err(ExchangeError::BleCommitmentMismatch);
        }

        // Derive session key: DH1 (identity binding) + DH2 (forward secrecy)
        let session_key = derive_session_key(&SessionKeyParams {
            our_identity: &self.our_identity_exchange_keypair,
            their_exchange_pub: &their_exchange,
            our_ephemeral: &self.our_exchange_keypair,
            their_ephemeral: &their_ephemeral,
            our_exchange_pub: &self.our_exchange_key,
            our_nonce: &self.our_nonce,
            their_nonce: &their_nonce,
        })?;

        let transcript = self.transcript_with(
            HandshakeSide {
                identity: &their_identity,
                exchange: &their_exchange,
                ephemeral: &their_ephemeral,
                nonce: &their_nonce,
            },
            true,
        );
        let their_aad = build_aad(&their_identity, &self.our_identity_key, their_ack_timestamp);
        let their_plaintext =
            encryption::decrypt_with_ad(&session_key, their_encrypted_card, &their_aad)
                .map_err(|_| ExchangeError::BleDecryptionFailed)?;
        let (their_card, their_registry) = ble_envelope::open_peer(
            &their_plaintext,
            &their_identity,
            false,
            &transcript,
            self.own_registry.is_some(),
        )?;

        if !their_card.verify_crc16() {
            return Err(ExchangeError::BleDecryptionFailed);
        }
        validate_card_keys(&their_card, &their_identity, &their_exchange)?;

        let our_aad = build_aad(&self.our_identity_key, &their_identity, self.our_timestamp);
        let our_plaintext = ble_envelope::seal_plaintext(
            &self.our_card,
            self.own_registry.as_ref(),
            &self.our_identity_key,
            true,
            &transcript,
        )?;
        let our_encrypted = encryption::encrypt_with_ad(&session_key, &our_plaintext, &our_aad)
            .map_err(|_| ExchangeError::CryptoError)?;

        let our_commitment = compute_commitment(&our_encrypted);

        self.session_key = Some(session_key);
        self.their_card = Some(their_card);
        self.their_registry = their_registry;
        self.their_identity_key = Some(their_identity);
        self.transcript = Some(transcript);
        self.store_confirmation_tokens();
        self.their_commitment = Some(their_commitment);
        self.awaits_reveal = true;
        self.their_encrypted_card = Some(their_encrypted_card.to_vec());
        self.our_encrypted_card = Some(our_encrypted.clone());
        self.our_commitment = Some(our_commitment);

        self.state = BleHandshakeState::PayloadsExchanged {
            exchange_id,
            local_commitment: our_commitment,
            remote_commitment: their_commitment,
            remote_encrypted: their_encrypted_card.to_vec(),
        };

        Ok((our_commitment.to_vec(), our_encrypted))
    }

    /// Phase 3 (Responder): Process initiator's commitment + encrypted card.
    ///
    /// Verifies the initiator's commitment matches their encrypted card,
    /// stores the encrypted card for later decryption in Phase 4.
    ///
    /// Returns our reveal (the original commitment for the initiator to verify).
    ///
    /// Transitions: `AwaitingPayload → PayloadsExchanged`
    pub fn process_committed_payload(
        &mut self,
        their_commitment: &[u8],
        their_encrypted_card: &[u8],
    ) -> Result<Vec<u8>, ExchangeError> {
        let (exchange_id, local_commitment) = match &self.state {
            BleHandshakeState::AwaitingPayload {
                exchange_id,
                local_commitment,
            } => (*exchange_id, *local_commitment),
            _ => {
                return Err(ExchangeError::InvalidState(
                    "Expected AwaitingPayload state for processing committed payload".into(),
                ));
            }
        };

        let computed = compute_commitment(their_encrypted_card);
        let their_commitment_arr: [u8; 32] = their_commitment
            .try_into()
            .map_err(|_| ExchangeError::InvalidBleFormat)?;

        if !bool::from(computed.ct_eq(&their_commitment_arr)) {
            return Err(ExchangeError::BleCommitmentMismatch);
        }

        // Store for decryption in complete_exchange
        self.their_encrypted_card = Some(their_encrypted_card.to_vec());
        self.their_commitment = Some(their_commitment_arr);

        // Return our commitment as the reveal
        let reveal = local_commitment.to_vec();

        self.state = BleHandshakeState::PayloadsExchanged {
            exchange_id,
            local_commitment,
            remote_commitment: their_commitment_arr,
            remote_encrypted: their_encrypted_card.to_vec(),
        };

        Ok(reveal)
    }

    /// Phase 4: Complete the exchange — decrypt remote card and finalize.
    ///
    /// For the **initiator**: `reveal` is the responder's reveal (32 bytes)
    /// which must match the commitment from the KeyAck.
    ///
    /// For the **responder**: `reveal` is empty (already verified in Phase 3).
    ///
    /// Transitions: `PayloadsExchanged → Complete`
    pub fn complete_exchange(&mut self, reveal: &[u8]) -> Result<BleExchangeResult, ExchangeError> {
        let exchange_id = match &self.state {
            BleHandshakeState::PayloadsExchanged { exchange_id, .. } => *exchange_id,
            _ => {
                return Err(ExchangeError::InvalidState(
                    "Expected PayloadsExchanged state for completing exchange".into(),
                ));
            }
        };

        if self.awaits_reveal && reveal.is_empty() {
            return Err(ExchangeError::BleCommitmentMismatch);
        }
        if !reveal.is_empty() {
            let their_commitment = self
                .their_commitment
                .ok_or_else(|| ExchangeError::InvalidState("No remote commitment".into()))?;

            let reveal_arr: [u8; 32] = reveal
                .try_into()
                .map_err(|_| ExchangeError::InvalidBleFormat)?;

            // The reveal from Phase 3 is the responder's local_commitment,
            // which should match our stored their_commitment from the KeyAck
            if !bool::from(reveal_arr.ct_eq(&their_commitment)) {
                return Err(ExchangeError::BleCommitmentMismatch);
            }
        }

        // Responder needs to decrypt the remote card now
        if self.their_card.is_none() {
            let session_key = self
                .session_key
                .as_ref()
                .ok_or_else(|| ExchangeError::InvalidState("No session key".into()))?;
            let their_encrypted = self
                .their_encrypted_card
                .as_ref()
                .ok_or_else(|| ExchangeError::InvalidState("No remote encrypted card".into()))?;
            let their_identity = self
                .their_identity_key
                .ok_or_else(|| ExchangeError::InvalidState("No remote identity key".into()))?;

            // Responder reconstructing AAD for the initiator's reciprocal
            // payload — initiator encrypted at `process_key_ack:520` with
            // its own `self.our_timestamp`, which here is the value we
            // parsed and persisted at `process_key_offer:333` into
            // `self.their_timestamp`.
            let their_offer_timestamp = self
                .their_timestamp
                .ok_or_else(|| ExchangeError::InvalidState("No peer timestamp".into()))?;
            let aad = build_aad(
                &their_identity,
                &self.our_identity_key,
                their_offer_timestamp,
            );
            let plaintext = encryption::decrypt_with_ad(session_key, their_encrypted, &aad)
                .map_err(|_| ExchangeError::BleDecryptionFailed)?;
            let transcript = self
                .transcript
                .ok_or_else(|| ExchangeError::InvalidState("No transcript".into()))?;
            let (card, registry) = ble_envelope::open_peer(
                &plaintext,
                &their_identity,
                true,
                &transcript,
                self.own_registry.is_some(),
            )?;

            if !card.verify_crc16() {
                return Err(ExchangeError::BleDecryptionFailed);
            }
            let their_exchange = self
                .their_exchange_key
                .ok_or_else(|| ExchangeError::InvalidState("No peer exchange key".into()))?;
            validate_card_keys(&card, &their_identity, &their_exchange)?;

            self.their_card = Some(card);
            self.their_registry = registry;
        }

        let remote_card = self
            .their_card
            .take()
            .ok_or_else(|| ExchangeError::InvalidState("No remote card".into()))?;

        let result = BleExchangeResult {
            local_card: self.our_card.clone(),
            remote_card,
            remote_registry: self.their_registry.take(),
        };

        self.completed_cache.insert(exchange_id, result.clone());
        self.state = BleHandshakeState::Complete {
            local_card: result.local_card.clone(),
            remote_card: result.remote_card.clone(),
        };

        Ok(result)
    }
}

/// The card's keys are the ones the handshake used: a card naming another
/// identity or exchange key would be stored under keys this exchange never
/// proved (vauchi/private#941, SC-06).
fn validate_card_keys(
    card: &BleCardPayload,
    identity: &[u8; 32],
    exchange_key: &[u8; 32],
) -> Result<(), ExchangeError> {
    if !bool::from(card.identity_key.ct_eq(identity)) {
        return Err(ExchangeError::IdentityMismatch);
    }
    if !bool::from(card.exchange_key.ct_eq(exchange_key)) {
        return Err(ExchangeError::ExchangeKeyMismatch);
    }
    Ok(())
}

impl Drop for BleHandshakeSession {
    fn drop(&mut self) {
        // SymmetricKey has ZeroizeOnDrop; clear our Option explicitly
        self.session_key = None;
        // Zeroize nonces
        self.our_nonce.zeroize();
        // WHY: oob_nonce / required_oob_nonce are intentionally NOT
        // zeroized — they are public OOB-channel values (printed in the
        // QR / NFC payload), not secret material (ADR-053).
    }
}

/// Parameters for v2 session key derivation.
struct SessionKeyParams<'a> {
    our_identity: &'a X25519KeyPair,
    their_exchange_pub: &'a [u8; 32],
    our_ephemeral: &'a X25519KeyPair,
    their_ephemeral: &'a [u8; 32],
    our_exchange_pub: &'a [u8; 32],
    our_nonce: &'a [u8; NONCE_SIZE],
    their_nonce: &'a [u8; NONCE_SIZE],
}

/// Derives the session key via DH1 (identity binding) + DH2 (forward secrecy) + HKDF.
///
/// DH1: our_identity × their_exchange (identity binding — same on both sides)
/// DH2: our_ephemeral × their_ephemeral (forward secrecy — same on both sides)
/// IKM: DH1 ‖ DH2 (64 bytes)
/// Salt: sorted nonces
/// Info: handshake info prefix + sorted exchange public keys
fn derive_session_key(p: &SessionKeyParams<'_>) -> Result<SymmetricKey, ExchangeError> {
    // DH1: identity binding (our_identity × their_exchange)
    let dh1 = p.our_identity.diffie_hellman(p.their_exchange_pub)?;
    // DH2: forward secrecy (our_ephemeral × their_ephemeral)
    let dh2 = p.our_ephemeral.diffie_hellman(p.their_ephemeral)?;

    // Concatenate DH1 ‖ DH2 as IKM
    let mut ikm = [0u8; 64];
    ikm[..32].copy_from_slice(&*dh1);
    ikm[32..].copy_from_slice(&*dh2);

    // Salt: sorted nonces for deterministic derivation
    let mut salt = [0u8; NONCE_SIZE * 2];
    if p.our_nonce <= p.their_nonce {
        salt[..NONCE_SIZE].copy_from_slice(p.our_nonce);
        salt[NONCE_SIZE..].copy_from_slice(p.their_nonce);
    } else {
        salt[..NONCE_SIZE].copy_from_slice(p.their_nonce);
        salt[NONCE_SIZE..].copy_from_slice(p.our_nonce);
    }

    // Info: handshake info + sorted exchange public keys (identity binding context)
    let mut info = BLE_HANDSHAKE_INFO.to_vec();
    if p.our_exchange_pub <= p.their_exchange_pub {
        info.extend_from_slice(p.our_exchange_pub);
        info.extend_from_slice(p.their_exchange_pub);
    } else {
        info.extend_from_slice(p.their_exchange_pub);
        info.extend_from_slice(p.our_exchange_pub);
    }

    let derived = HKDF::derive_key(Some(&salt), &ikm, &info);
    ikm.zeroize();
    Ok(SymmetricKey::from_bytes(*derived))
}

/// Computes SHA-256 commitment over encrypted card bytes.
fn compute_commitment(encrypted_card: &[u8]) -> [u8; 32] {
    let d = Sha256::digest(encrypted_card);
    let mut out = [0u8; 32];
    out.copy_from_slice(d.as_ref());
    out
}

/// Builds the Associated Authenticated Data (AAD) for encryption/decryption.
///
/// AAD = sender_identity(32) || receiver_identity(32) || timestamp(8)
fn build_aad(sender_identity: &[u8; 32], receiver_identity: &[u8; 32], timestamp: u64) -> Vec<u8> {
    let mut aad = Vec::with_capacity(72);
    aad.extend_from_slice(sender_identity);
    aad.extend_from_slice(receiver_identity);
    aad.extend_from_slice(&timestamp.to_be_bytes());
    aad
}

/// Computes a deterministic exchange ID from identity + ephemeral keys.
fn compute_exchange_id(identity_key: &[u8; 32], ephemeral_key: &[u8; 32]) -> [u8; 32] {
    let mut data = Vec::with_capacity(64);
    data.extend_from_slice(identity_key);
    data.extend_from_slice(ephemeral_key);
    let d = Sha256::digest(&data);
    let mut out = [0u8; 32];
    out.copy_from_slice(d.as_ref());
    out
}

// INLINE_TEST_REQUIRED: build_aad, compute_exchange_id and derive_session_key
// are private, and both peers compute them alike, so a consistently wrong
// layout still lets an exchange complete; only these tests pin the wire
// contract.
#[cfg(test)]
mod tests {
    use super::*;

    // @internal
    #[test]
    fn aad_is_sender_then_receiver_then_big_endian_timestamp() {
        let aad = build_aad(&[1u8; 32], &[2u8; 32], 0x0102_0304_0506_0708);

        assert_eq!(
            aad,
            [[1u8; 32].as_slice(), &[2u8; 32], &[1, 2, 3, 4, 5, 6, 7, 8]].concat()
        );
    }

    // @internal
    #[test]
    fn exchange_id_is_the_hash_of_identity_then_ephemeral() {
        let expected: [u8; 32] = Sha256::digest([[3u8; 32], [4u8; 32]].concat()).into();

        assert_eq!(compute_exchange_id(&[3u8; 32], &[4u8; 32]), expected);
    }

    // Salt is the two nonces in ascending order and info the two exchange
    // keys in ascending order, whichever side computes it.
    // @internal
    #[test]
    fn session_key_sorts_nonces_and_exchange_keys_ascending() {
        let our_identity = X25519KeyPair::generate();
        let their_exchange = X25519KeyPair::generate();
        let our_ephemeral = X25519KeyPair::generate();
        let their_ephemeral = X25519KeyPair::generate();
        let (low_nonce, high_nonce) = ([1u8; NONCE_SIZE], [2u8; NONCE_SIZE]);
        let our_exchange_pub = [6u8; 32];

        let key = derive_session_key(&SessionKeyParams {
            our_identity: &our_identity,
            their_exchange_pub: their_exchange.public_key(),
            our_ephemeral: &our_ephemeral,
            their_ephemeral: their_ephemeral.public_key(),
            our_exchange_pub: &our_exchange_pub,
            our_nonce: &high_nonce,
            their_nonce: &low_nonce,
        })
        .unwrap();

        let ikm = [
            *our_identity
                .diffie_hellman(their_exchange.public_key())
                .unwrap(),
            *our_ephemeral
                .diffie_hellman(their_ephemeral.public_key())
                .unwrap(),
        ]
        .concat();
        let salt = [low_nonce, high_nonce].concat();
        let their_pub = their_exchange.public_key();
        let (first, second) = if their_pub.as_slice() <= our_exchange_pub.as_slice() {
            (their_pub.as_slice(), our_exchange_pub.as_slice())
        } else {
            (our_exchange_pub.as_slice(), their_pub.as_slice())
        };
        let info = [BLE_HANDSHAKE_INFO, first, second].concat();
        let expected = HKDF::derive_key(Some(&salt), &ikm, &info);

        assert_eq!(key.as_bytes(), &*expected);
    }
}
