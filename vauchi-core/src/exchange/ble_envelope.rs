// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The plaintext a BLE handshake v5 seals: the card, the sender's signed
//! device registry and a proof by the registry's signer device over the
//! handshake transcript, so the receiver can address the sender as cohort
//! peers (vauchi/private#1572).
//!
//! ```text
//! plaintext  = postcard(card bytes, registry json, device proof)
//! transcript = SHA-256("vauchi-ble-transcript-v5" ||
//!              initiator identity, exchange key, ephemeral, nonce ||
//!              responder identity, exchange key, ephemeral, nonce)
//! proof      = Sign_device("vauchi-ble-device-proof-v5" || sender role ||
//!              transcript || SHA-256(registry json) || SHA-256(card bytes))
//! ```
//!
//! The transcript fields are the ones the KeyOffer and KeyAck carry, in
//! wire order, so each side builds it from what it sent and received.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::ble::BLE_MIN_MTU;
use super::ble_chunking::{BLE_CHUNK_OVERHEAD, MAX_TOTAL_CHUNKS};
use super::ble_payload::BleCardPayload;
use super::error::ExchangeError;
use super::registry_bootstrap;
use crate::crypto::SigningKeyPair;
use crate::identity::RegistryBroadcast;
use crate::identity::device::MAX_REGISTRY_BROADCAST_JSON_BYTES;

const TRANSCRIPT_DOMAIN: &[u8] = b"vauchi-ble-transcript-v5";
const DEVICE_PROOF_DOMAIN: &[u8] = b"vauchi-ble-device-proof-v5";
const FROM_INITIATOR: u8 = 1;
const FROM_RESPONDER: u8 = 2;
const PROOF_LEN: usize = 64;
const ATT_HEADER: usize = 3;
/// `encrypt_with_ad` framing: algorithm tag, 24-byte nonce, 16-byte tag.
const SEAL_OVERHEAD: usize = 1 + 24 + 16;

/// The largest sealed card a receiver takes at any MTU from
/// [`BLE_MIN_MTU`] up: the reassembler refuses more than
/// [`MAX_TOTAL_CHUNKS`] chunks.
pub const BLE_MAX_SEALED_CARD_BYTES: usize =
    MAX_TOTAL_CHUNKS * (BLE_MIN_MTU - ATT_HEADER - BLE_CHUNK_OVERHEAD);

#[derive(Serialize, Deserialize)]
struct Envelope {
    card: Vec<u8>,
    registry_json: String,
    device_proof: Vec<u8>,
}

/// One side's handshake keys as its KeyOffer or KeyAck carries them.
pub(crate) struct HandshakeSide<'a> {
    pub identity: &'a [u8; 32],
    pub exchange: &'a [u8; 32],
    pub ephemeral: &'a [u8; 32],
    pub nonce: &'a [u8; 16],
}

pub(crate) fn transcript(initiator: &HandshakeSide<'_>, responder: &HandshakeSide<'_>) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(TRANSCRIPT_DOMAIN);
    for side in [initiator, responder] {
        hash.update(side.identity);
        hash.update(side.exchange);
        hash.update(side.ephemeral);
        hash.update(side.nonce);
    }
    hash.finalize().into()
}

fn proof_message(
    from_initiator: bool,
    transcript: &[u8; 32],
    registry_json: &str,
    card: &[u8],
) -> Vec<u8> {
    let role = if from_initiator {
        FROM_INITIATOR
    } else {
        FROM_RESPONDER
    };
    [
        DEVICE_PROOF_DOMAIN,
        &[role],
        transcript,
        Sha256::digest(registry_json.as_bytes()).as_slice(),
        Sha256::digest(card).as_slice(),
    ]
    .concat()
}

/// The registry this device sends and the device key that proves it.
pub(crate) struct OwnRegistry {
    json: String,
    device_key: SigningKeyPair,
}

impl OwnRegistry {
    pub(crate) fn new(registry: &RegistryBroadcast, device_key: SigningKeyPair) -> Self {
        Self {
            json: registry.to_json(),
            device_key,
        }
    }
}

fn encode(
    card: &[u8],
    registry_json: &str,
    device_proof: Vec<u8>,
) -> Result<Vec<u8>, ExchangeError> {
    postcard::to_allocvec(&Envelope {
        card: card.to_vec(),
        registry_json: registry_json.to_string(),
        device_proof,
    })
    .map_err(|_| ExchangeError::SerializationFailed)
}

/// Refuses a card and registry that would not reach the peer, before any
/// byte of the handshake is sent.
pub(crate) fn check_fits(
    card: &BleCardPayload,
    own: Option<&OwnRegistry>,
) -> Result<(), ExchangeError> {
    let card = card
        .to_bytes()
        .map_err(|_| ExchangeError::SerializationFailed)?;
    let (json, proof_len) = own.map_or(("", 0), |own| (own.json.as_str(), PROOF_LEN));
    within_limit(encode(&card, json, vec![0; proof_len])?).map(|_| ())
}

fn within_limit(plaintext: Vec<u8>) -> Result<Vec<u8>, ExchangeError> {
    let size = plaintext.len().saturating_add(SEAL_OVERHEAD);
    if size > BLE_MAX_SEALED_CARD_BYTES {
        return Err(ExchangeError::BleCardTooLarge {
            size,
            max: BLE_MAX_SEALED_CARD_BYTES,
        });
    }
    Ok(plaintext)
}

/// Our plaintext, with the registry proved over `transcript` when we carry
/// one; refused when it would not reach the peer, whatever was carried
/// since the offer was checked.
pub(crate) fn seal_plaintext(
    card: &BleCardPayload,
    own: Option<&OwnRegistry>,
    our_identity: &[u8; 32],
    from_initiator: bool,
    transcript: &[u8; 32],
) -> Result<Vec<u8>, ExchangeError> {
    let card = card
        .to_bytes()
        .map_err(|_| ExchangeError::SerializationFailed)?;
    let Some(own) = own else {
        return within_limit(encode(&card, "", Vec::new())?);
    };
    let proof = own
        .device_key
        .sign(&proof_message(from_initiator, transcript, &own.json, &card));
    let plaintext = within_limit(encode(&card, &own.json, proof.as_bytes().to_vec())?)?;
    // The peer opens our card after we may have completed: a refusal there
    // would leave the exchange saved on one phone only (vauchi/private#1572).
    // A registry refused here is ours, not the peer's, and is named so.
    open_plaintext(&plaintext, our_identity, from_initiator, transcript).map_err(|error| {
        match error {
            ExchangeError::BleDeviceRegistryInvalid => ExchangeError::OwnDeviceRegistryInvalid,
            other => other,
        }
    })?;
    Ok(plaintext)
}

/// The peer's card and registry, as [`open_plaintext`] gives them; a
/// session that carries a registry refuses a peer that sends none, so its
/// contact is never saved where card updates cannot reach it
/// (vauchi/private#1572).
///
/// The initiator opens the responder's card before it reveals its own, so
/// its refusal ends the exchange on both phones. The responder opens the
/// initiator's card last: a bare initiator meeting a carrying responder has
/// completed by then and keeps the contact. Accepted because only a build
/// without the notice core is bare, and no release build lacks it (ADR-081,
/// core!2578).
pub(crate) fn open_peer(
    bytes: &[u8],
    sender_identity: &[u8; 32],
    from_initiator: bool,
    transcript: &[u8; 32],
    we_carry_one: bool,
) -> Result<(BleCardPayload, Option<RegistryBroadcast>), ExchangeError> {
    let (card, registry) = open_plaintext(bytes, sender_identity, from_initiator, transcript)?;
    if we_carry_one && registry.is_none() {
        return Err(ExchangeError::DeviceRegistryMissing);
    }
    Ok((card, registry))
}

/// Opens the peer's plaintext: its card, and its registry when it carries
/// one, signed by `sender_identity` and proved over `transcript`.
pub(crate) fn open_plaintext(
    bytes: &[u8],
    sender_identity: &[u8; 32],
    from_initiator: bool,
    transcript: &[u8; 32],
) -> Result<(BleCardPayload, Option<RegistryBroadcast>), ExchangeError> {
    let (envelope, rest) = postcard::take_from_bytes::<Envelope>(bytes)
        .map_err(|_| ExchangeError::SerializationFailed)?;
    if !rest.is_empty() {
        return Err(ExchangeError::SerializationFailed);
    }
    let card = BleCardPayload::from_bytes(&envelope.card)
        .map_err(|_| ExchangeError::SerializationFailed)?;
    if envelope.registry_json.is_empty() && envelope.device_proof.is_empty() {
        return Ok((card, None));
    }
    if envelope.registry_json.len() > MAX_REGISTRY_BROADCAST_JSON_BYTES {
        return Err(ExchangeError::BleDeviceRegistryInvalid);
    }
    let registry = registry_bootstrap::open(envelope.registry_json.as_bytes(), sender_identity)
        .map_err(|_| ExchangeError::BleDeviceRegistryInvalid)?
        .ok_or(ExchangeError::BleDeviceRegistryInvalid)?;
    registry_bootstrap::verify_device_proof(
        &registry,
        &proof_message(
            from_initiator,
            transcript,
            &envelope.registry_json,
            &envelope.card,
        ),
        &envelope.device_proof,
    )
    .map_err(|_| ExchangeError::BleDeviceRegistryInvalid)?;
    Ok((card, Some(registry)))
}
