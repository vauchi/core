// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! BLE handshake state machine (slice 32m T2.2a).
//!
//! Lifts the encrypted four-phase BLE exchange driver out of
//! `vauchi-platform/src/mobile_ble.rs` (1007 LOC) into a
//! deterministic, synchronous machine the engine owns and feeds
//! through the `Event` / `Command` protocol (ADR-031). Replaces the
//! `MobileBleDelegate` callback trait and `MobileBleExchangeSession`
//! UniFFI object with a pure input/output state machine — the same
//! pattern the slice 32m T1.2 series applied to multi-stage exchange.
//!
//! Pattern source: slice 32l's
//! [`DeviceLinkInitiatorMachine`](super::device_link_machine::DeviceLinkInitiatorMachine)
//! and slice 32m T1.2b's
//! [`MultiStageMachine`](super::multi_stage_machine::MultiStageMachine).
//! Same five-method shape (`new` / `state` / `handle_hardware_event`
//! / `cancel` / a side-effect-emitting drive method), same `now: u64`
//! time discipline (no `Sleeper`, no `Clock`, no thread, no mpsc —
//! CC-06).
//!
//! Design: `_private/docs/designs/2026-05-28-slice-32m-phase-0-event-command-mapping-design.md` §3.
//!
//! # Protocol overview (mirrors the cycle-thread `mobile_ble.rs`)
//!
//! Four-phase encrypted exchange:
//!
//! - **Phase 1** — Initiator: `create_key_offer` → write
//!   `CHAR_HANDSHAKE_WRITE` with the offer. Responder: receive on
//!   `CHAR_HANDSHAKE_WRITE`, `process_key_offer` → write
//!   `CHAR_HANDSHAKE_NOTIFY` with the KeyAck + send our encrypted
//!   card as chunks on `CHAR_DATA_NOTIFY`.
//! - **Phase 2** — Initiator: receive on `CHAR_HANDSHAKE_NOTIFY`
//!   (KeyAck) + chunked encrypted card on `CHAR_DATA_NOTIFY`,
//!   reassemble, `process_key_ack` → write commitment on
//!   `CHAR_HANDSHAKE_WRITE` + our encrypted card chunks on
//!   `CHAR_DATA_WRITE`.
//! - **Phase 3** — Responder: receive commitment + chunked encrypted
//!   card on `CHAR_HANDSHAKE_WRITE` / `CHAR_DATA_WRITE`, reassemble,
//!   `process_committed_payload` → write reveal on
//!   `CHAR_HANDSHAKE_NOTIFY`.
//! - **Phase 4** — Initiator: receive reveal on
//!   `CHAR_HANDSHAKE_NOTIFY`, `complete_exchange`. Responder:
//!   already in `PayloadsExchanged`; same path.
//!
//! Subscribe-notify Commands are NOT emitted — per T0.2 design §3.1
//! the favored hypothesis (verified by T2.1's
//! `happy_path_emits_no_subscribe_notify_command` test) is that
//! frontends auto-subscribe on connect via Manifest +
//! `writeDescriptor(ENABLE_NOTIFICATION_VALUE)`. T3.1 retires the
//! `subscribe_notify` delegate method outright.

use super::ble_failure_text::ble_failure_text;
use crate::i18n::Locale;
use vauchi_core::Command;
use vauchi_core::crypto::X25519KeyPair;
use vauchi_core::exchange::{
    BLE_CHUNK_OVERHEAD, BLE_DEFAULT_USABLE, BleCardPayload, BleChunker, BleExchangeResult,
    BleHandshakeSession, BleHandshakeState, BleReassembler, CHAR_DATA_NOTIFY, CHAR_DATA_WRITE,
    CHAR_HANDSHAKE_NOTIFY, CHAR_HANDSHAKE_WRITE, ExchangeError, KEY_ACK_SIZE, KEY_OFFER_SIZE,
};
use vauchi_core::platform::BleLinkDirection;

/// The initiator's Phase 3 commitment: a SHA-256 over its encrypted card.
const COMMITMENT_SIZE: usize = 32;

/// Role on the BLE exchange — initiator sends the KeyOffer first,
/// responder waits for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BleRole {
    Initiator,
    Responder,
}

/// Decide this device's BLE role from the symmetric role-tiebreak
/// tokens. Both peers advertise + scan symmetrically; the device whose
/// token is lexicographically smaller becomes the **initiator**
/// (central, connects + sends the KeyOffer), the other the
/// **responder** (peripheral).
///
/// Both sides compare at the width the peer advertised (two bytes on
/// iOS), because comparing a full key against the short token made the
/// longer side "greater" on both phones whenever the prefixes matched,
/// and nobody dialled. Equal prefixes resolve to **initiator**: both
/// dial and the glare handling keeps one link (owner decision
/// 2026-10-13, vauchi/private#275). An empty peer token stays responder,
/// so a malformed advertisement never makes this side dial.
///
/// This is the single source of truth for the tiebreak, shared by the
/// chrome-side [`super::super::ui::exchange::ble::BleExchangeFlow`]
/// (decides whether to emit `BleConnect`) and the crypto-side
/// `AppEngine::start_ble_handshake_on_discovery` (decides the session
/// role). Keeping it in one place means the two can never disagree.
pub fn decide_ble_role(own_token: &[u8], peer_token: &[u8]) -> BleRole {
    if peer_token.is_empty() {
        return BleRole::Responder;
    }
    let width = own_token.len().min(peer_token.len());
    match own_token[..width].cmp(&peer_token[..width]) {
        std::cmp::Ordering::Less | std::cmp::Ordering::Equal => BleRole::Initiator,
        std::cmp::Ordering::Greater => BleRole::Responder,
    }
}

/// Observable phase of the BLE handshake machine. 1:1 with
/// [`BleHandshakeState`] (renamed for engine-side ergonomics — the
/// underlying protocol model is unchanged).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BleMachinePhase {
    /// Constructed, pre-connection. No commands emitted yet.
    Preparing,
    /// Driving the handshake — KeyOffer / KeyAck / commitment exchange
    /// in flight.
    Handshaking,
    /// Bulk encrypted-card chunk transfer in flight.
    Transferring,
    /// Both payloads exchanged; awaiting / sending reveal.
    Verifying,
    /// Exchange completed — peer card available.
    Completed,
    /// Terminal failure.
    Failed { reason: String },
    /// User-initiated cancel (absorbing).
    Cancelled,
}

/// What a transition produced. Engine integration maps each onto the
/// existing `BleExchangeFlow` setters / `ActionResult`s.
#[derive(Debug, Clone)]
pub enum BleMachineEvent {
    /// No observable change this step.
    None,
    /// Transferring entered (KeyAck observed).
    TransferringStarted,
    /// Verifying entered (both payloads exchanged).
    VerifyingStarted,
    /// Exchange completed; the peer's card + ratchet keys are
    /// available in the carried result.
    Completed(Box<BleExchangeResult>),
    /// The peer's reciprocity confirmation ack verified (P1 step 2b): the
    /// exchange is now mutually confirmed. Carries the peer's identity key so
    /// the AppEngine can flip that contact's reciprocity to Confirmed. NOT a
    /// terminal event — the exchange already completed and persisted.
    ReciprocityConfirmed { their_identity: [u8; 32] },
    /// Terminal failure.
    Failed { reason: String },
}

/// Out-of-band material threaded into a [`BleHandshakeMachine`] when the
/// exchange was bootstrapped over an OOB channel (scanned QR / NFC tap).
///
/// Each field is independently optional; a `None` field leaves that check
/// inactive, and `None` for the whole binding is the radio-only case
/// (Magic/Bump/Shake have no OOB peer). The *caller* populates the fields for
/// its role — the connector/scanner pins [`Self::expected_peer`] and echoes
/// [`Self::oob_nonce_echo`]; the advertiser/displayer sets
/// [`Self::required_oob_nonce`]. The machine is a neutral conduit: it forwards
/// present fields to the session and makes no role decision itself.
#[derive(Clone, Copy, Debug, Default)]
pub struct BleOobBinding {
    /// Pin the expected wire identity; a mismatch aborts (scanner side).
    pub expected_peer: Option<[u8; 32]>,
    /// Pin the expected wire X25519 exchange key (the DH input). Without this,
    /// the identity pin is cosmetic — the Ed25519 identity never enters the DH
    /// (scanner side).
    pub expected_exchange_key: Option<[u8; 32]>,
    /// Carry this OOB nonce in our KeyOffer so the displayer can verify we
    /// saw the QR/tap (scanner side).
    pub oob_nonce_echo: Option<[u8; 16]>,
    /// Require the peer's KeyOffer to echo this nonce; absence/mismatch
    /// aborts (displayer side).
    pub required_oob_nonce: Option<[u8; 16]>,
    /// The attempt token the displayer advertises, derived from the scanned
    /// QR (vauchi/private#726): the scanner connects only to an advertiser
    /// whose prefix matches. Read by the discovery gate, never forwarded to
    /// the session (scanner side).
    pub expected_advert: Option<[u8; 32]>,
}

/// Forward the present [`BleOobBinding`] fields to the session before the
/// handshake advances. No-op for the radio-only (`None`) case.
fn apply_oob(inner: &mut BleHandshakeSession, oob: Option<BleOobBinding>) {
    let Some(binding) = oob else { return };
    if let Some(peer) = binding.expected_peer {
        inner.expect_peer(peer);
    }
    if let Some(exchange) = binding.expected_exchange_key {
        inner.expect_exchange_key(exchange);
    }
    if let Some(nonce) = binding.oob_nonce_echo {
        inner.set_oob_nonce(nonce);
    }
    if let Some(nonce) = binding.required_oob_nonce {
        inner.require_oob_nonce(nonce);
    }
}

/// Deterministic, event-driven BLE handshake machine.
///
/// Owns the inner [`BleHandshakeSession`] plus the chunker /
/// reassembler / mtu_usable state that lived in
/// `MobileBleExchangeSession` pre-32m. Replaces both the
/// `MobileBleDelegate` callback trait (frontends now consume
/// `Command::BleWriteCharacteristic` / `Command::BleDisconnect`)
/// and the `MobileBleExchangeSession` UniFFI object (`AppEngine`
/// holds the machine; the binding crate's surface narrows to
/// dispatching `Event`s through `handle_hardware_event`).
pub struct BleHandshakeMachine {
    inner: BleHandshakeSession,
    role: BleRole,
    reassembler: Option<BleReassembler>,
    /// Cached intermediate payload between protocol steps:
    /// - Initiator post-KeyAck: holds the KeyAck bytes while we
    ///   reassemble the responder's encrypted card.
    /// - Responder post-commitment: holds the commitment bytes while
    ///   we reassemble the initiator's encrypted card.
    pending_intermediate: Option<Vec<u8>>,
    /// A fully reassembled encrypted card that arrived before its
    /// cross-characteristic KeyAck/commitment. GATT preserves order within one
    /// characteristic, not across characteristics, so either half may arrive
    /// first. The reassembler's total-size bound also bounds this quarantine.
    pending_encrypted_card: Option<Vec<u8>>,
    /// Usable payload bytes per BLE chunk. Updated by
    /// [`Self::update_mtu`]; defaults to [`BLE_DEFAULT_USABLE`] when
    /// no negotiation has happened.
    mtu_usable: usize,
    /// Phase derived from `inner.state()`, overridden by terminal
    /// transitions (`Cancelled`, host-side `Failed { reason }`).
    phase: BleMachinePhase,
    /// `true` once `cancel` has been called. Subsequent ingress
    /// returns [`BleMachineEvent::None`] and the phase stays
    /// [`BleMachinePhase::Cancelled`].
    cancelled: bool,
    /// Peer device id of the link this machine drives, latched on
    /// `on_connected` for a central and on the accepted KeyOffer for a
    /// peripheral. Stamped onto every outgoing BLE command so shells
    /// route writes/disconnects to this link under glare (`device_id +
    /// direction` is the connection id — design doc §synthesized final).
    link_device: Option<String>,
    /// Physical direction of the latched link (see `link_device`).
    link_direction: Option<BleLinkDirection>,
    /// A peripheral's most recent inbound connection before it accepts an
    /// offer. Reported by `active_link` so a disconnect is judged as before
    /// the latch moved to the accepted offer; never used by the stale-link
    /// gate (vauchi/private#706).
    inbound_candidate: Option<(String, BleLinkDirection)>,
    /// The language a failure reason the person reads is written in.
    locale: Locale,
}

impl BleHandshakeMachine {
    /// Construct an initiator machine. No I/O — the KeyOffer is
    /// created on the first `on_connected` call.
    ///
    /// `oob` supplies bootstrapped-mode pin/nonce material (Glance QR / NFC);
    /// `None` is the radio-only case.
    pub fn new_initiator(
        identity_key: [u8; 32],
        identity_exchange_keypair: X25519KeyPair,
        card: BleCardPayload,
        now: u64,
        oob: Option<BleOobBinding>,
    ) -> Self {
        let mut inner = BleHandshakeSession::new_initiator_from_key(
            identity_key,
            identity_exchange_keypair,
            card,
            now,
        );
        apply_oob(&mut inner, oob);
        Self {
            inner,
            role: BleRole::Initiator,
            reassembler: None,
            pending_intermediate: None,
            pending_encrypted_card: None,
            mtu_usable: BLE_DEFAULT_USABLE,
            phase: BleMachinePhase::Preparing,
            cancelled: false,
            link_device: None,
            link_direction: None,
            inbound_candidate: None,
            locale: Locale::ENGLISH,
        }
    }

    /// Construct a responder machine. No I/O — the KeyOffer ingress
    /// happens on the first `CHAR_HANDSHAKE_WRITE` notification.
    ///
    /// `oob` supplies bootstrapped-mode pin/nonce material (Glance QR / NFC);
    /// `None` is the radio-only case.
    pub fn new_responder(
        identity_key: [u8; 32],
        identity_exchange_keypair: X25519KeyPair,
        card: BleCardPayload,
        now: u64,
        oob: Option<BleOobBinding>,
    ) -> Self {
        let mut inner = BleHandshakeSession::new_responder_from_key(
            identity_key,
            identity_exchange_keypair,
            card,
            now,
        );
        apply_oob(&mut inner, oob);
        Self {
            inner,
            role: BleRole::Responder,
            reassembler: None,
            pending_intermediate: None,
            pending_encrypted_card: None,
            mtu_usable: BLE_DEFAULT_USABLE,
            phase: BleMachinePhase::Preparing,
            cancelled: false,
            link_device: None,
            link_direction: None,
            inbound_candidate: None,
            locale: Locale::ENGLISH,
        }
    }

    /// Send `registry` with our card, proved by `device_key` over the
    /// handshake (vauchi/private#1572). Set before the first message.
    pub fn carry_registry(
        &mut self,
        registry: &vauchi_core::identity::RegistryBroadcast,
        device_key: vauchi_core::crypto::SigningKeyPair,
    ) {
        self.inner.carry_registry(registry, device_key);
    }

    /// Write the failure reasons the person reads in `locale` (English
    /// unless set).
    pub fn set_locale(&mut self, locale: Locale) {
        self.locale = locale;
    }

    /// Current observable phase.
    pub fn phase(&self) -> BleMachinePhase {
        self.phase.clone()
    }

    /// Inner protocol state — test seam and engine-integration
    /// convenience for callers that need a finer view than `phase()`.
    pub fn handshake_state(&self) -> &BleHandshakeState {
        self.inner.state()
    }

    /// Role marker — read-only.
    pub fn role(&self) -> BleRole {
        self.role
    }

    /// The disconnect that ends a completed exchange's link, sent after the
    /// reciprocity ack. Only the initiator offers it: it completes last, on
    /// the responder's reveal, so nothing the peer needs is still in flight.
    /// A link left up kept the next Glance on the advertiser stuck on
    /// "Exchanging" (vauchi/private#673).
    pub fn link_release_command(&self) -> Option<Command> {
        (self.phase == BleMachinePhase::Completed && self.role == BleRole::Initiator).then(|| {
            Command::BleDisconnect {
                device_id: self.link_device_id(),
                direction: self.link_direction(),
            }
        })
    }

    /// The handshake's derived session key, once key agreement has
    /// produced it. Used to persist the exchanged contact (transport
    /// key + Double Ratchet seed) when the machine reaches `Completed`.
    pub fn session_key(&self) -> Option<&vauchi_core::crypto::SymmetricKey> {
        self.inner.session_key()
    }

    /// Build the post-persist reciprocity confirmation ack (design P1) as a BLE
    /// write on the handshake-notify characteristic. The AppEngine calls this
    /// ONLY after durably persisting the contact (G1 ordering: "peer received
    /// my token ⇒ I persisted") and queues the command; the peer verifies it
    /// against its `expected_their_token`. `None` until key agreement derived
    /// the tokens.
    pub fn build_reciprocity_ack_command(&self) -> Option<Command> {
        let ack = self.inner.build_reciprocity_ack()?;
        Some(Command::BleWriteCharacteristic {
            device_id: self.link_device_id(),
            direction: self.link_direction(),
            uuid: self.handshake_egress_char().to_string(),
            data: ack,
        })
    }

    /// The handshake characteristic this side may actually write on its
    /// current link.
    ///
    /// The GATT layout gives each side exactly one egress: a central writes
    /// the write characteristic, a peripheral notifies the notify one. Sending
    /// on the other is rejected by the peer's GATT server, so this follows the
    /// transport direction rather than the protocol role — the two agree
    /// during the handshake, but the post-persist reciprocity ack is sent by
    /// whichever side completed, including an initiator that is always the
    /// central.
    fn handshake_egress_char(&self) -> &'static str {
        match self.link_direction() {
            BleLinkDirection::Inbound => CHAR_HANDSHAKE_NOTIFY,
            _ => CHAR_HANDSHAKE_WRITE,
        }
    }

    /// Latched peer device id for stamping outgoing commands. Empty until
    /// `on_connected` — shells treat an empty id as "the current link".
    fn link_device_id(&self) -> String {
        self.link_device.clone().unwrap_or_default()
    }

    /// Latched physical direction for stamping outgoing commands.
    fn link_direction(&self) -> BleLinkDirection {
        self.link_direction.unwrap_or(BleLinkDirection::Outbound)
    }

    /// The link this machine currently rides, if one is latched. Lets the
    /// AppEngine distinguish the surviving link's disconnect (a real
    /// failure) from the torn-down glare loser's (cleanup).
    pub fn active_link(&self) -> Option<(String, BleLinkDirection)> {
        match (&self.link_device, self.link_direction) {
            (Some(device), Some(direction)) => Some((device.clone(), direction)),
            _ => self.inbound_candidate.clone(),
        }
    }

    /// Currently negotiated usable MTU (payload bytes per chunk).
    pub fn mtu_usable(&self) -> usize {
        self.mtu_usable
    }

    /// Whether this machine is in a terminal phase. `true` for
    /// `Completed`, `Failed`, `Cancelled`; `false` otherwise.
    pub fn is_terminal(&self) -> bool {
        matches!(
            self.phase,
            BleMachinePhase::Completed
                | BleMachinePhase::Failed { .. }
                | BleMachinePhase::Cancelled
        )
    }

    /// Update the chunker's MTU window. Called on
    /// `Event::BleMtuNegotiated`. Idempotent under re-negotiation:
    /// a second call mid-session overwrites cleanly.
    pub fn update_mtu(&mut self, mtu: u32) {
        let usable = (mtu as usize).saturating_sub(3);
        self.mtu_usable = usable.max(BLE_CHUNK_OVERHEAD + 1);
    }

    /// Called when the BLE connection completes. `direction` is the physical
    /// GATT role of the link: the **central** (dialed out → `Outbound`) drives
    /// the handshake as initiator by creating + sending the KeyOffer; the
    /// **peripheral** (connected to → `Inbound`) responds, waiting for the
    /// initiator's KeyOffer on `CHAR_HANDSHAKE_WRITE`.
    ///
    /// The link direction — not the pre-connection token tiebreak — is the
    /// authority on the role. This is what heals asymmetric BLE discovery: a
    /// side the tiebreak labelled responder that ends up dialing out (its
    /// backoff fallback fired) is reconciled to initiator here, so it actually
    /// sends the KeyOffer instead of waiting forever
    /// (`2026-07-22-role-tiebreak-and-glare-design.md`, F0).
    pub fn on_connected(
        &mut self,
        device_id: &str,
        direction: BleLinkDirection,
        _now: u64,
    ) -> (BleMachineEvent, Vec<Command>) {
        if self.cancelled || self.is_terminal() {
            return (BleMachineEvent::None, Vec::new());
        }
        // Reconcile the role to the physical link before the handshake starts.
        // Only while `Idle` (no KeyOffer created yet) — once the handshake has
        // advanced, a second connect in the other direction is a glare duplicate
        // handled by the idempotency guard below, not a role flip (and the
        // latched link stays frozen on the one the handshake is riding). The
        // inner session is role-agnostic (initiator/responder build
        // identically), so flipping `role` here needs no session rebuild.
        if matches!(self.inner.state(), BleHandshakeState::Idle) {
            // A peripheral can be connected to by several clients before any
            // offers — everyone in line of sight of a displayed Glance code.
            // It latches the link whose KeyOffer it accepts, not the last
            // one to connect, which took the link from a scanner already
            // connected (vauchi/private#706).
            self.link_device = match direction {
                BleLinkDirection::Inbound => {
                    self.inbound_candidate = Some((device_id.to_string(), direction));
                    None
                }
                _ => Some(device_id.to_string()),
            };
            self.link_direction = Some(direction);
            self.role = match direction {
                BleLinkDirection::Outbound => BleRole::Initiator,
                BleLinkDirection::Inbound => BleRole::Responder,
            };
        }
        if self.role == BleRole::Responder {
            // Frontends auto-subscribe on connect (T0.2 §3.1
            // hypothesis); no subscribe Command emitted.
            self.phase = BleMachinePhase::Handshaking;
            return (BleMachineEvent::None, Vec::new());
        }
        // Idempotency: a duplicate `BleConnected` can arrive because the
        // initiator is ALSO a peripheral — its own GATT server accepts the
        // peer's connection, producing a second connect event. The KeyOffer is
        // created exactly once; `create_key_offer` requires the `Idle` inner
        // state, so a second call hit `InvalidState` and `mark_failed`,
        // killing the handshake just as the peer's KeyAck arrived. If the offer
        // already exists (state advanced past `Idle`), the duplicate is a no-op.
        if !matches!(self.inner.state(), BleHandshakeState::Idle) {
            return (BleMachineEvent::None, Vec::new());
        }
        match self.inner.create_key_offer() {
            Ok(offer) => {
                self.phase = BleMachinePhase::Handshaking;
                let cmd = Command::BleWriteCharacteristic {
                    device_id: self.link_device_id(),
                    direction: self.link_direction(),
                    uuid: CHAR_HANDSHAKE_WRITE.into(),
                    data: offer,
                };
                (BleMachineEvent::None, vec![cmd])
            }
            Err(e) => self.mark_refused("Failed to create key offer", e),
        }
    }

    /// Called when a BLE characteristic notification arrives. `device_id`
    /// names the link the data arrived on (empty = unknown/legacy link);
    /// the `uuid` selects the handler; the `data` is fed through the
    /// reassembler for chunked characteristics (data write / data
    /// notify) and consumed directly for handshake characteristics.
    pub fn on_data_received(
        &mut self,
        device_id: &str,
        direction: BleLinkDirection,
        uuid: &str,
        data: &[u8],
        now: u64,
    ) -> (BleMachineEvent, Vec<Command>) {
        // Stale-link gate: data arriving on a link other than the one this
        // machine rides is residue of a resolved glare (or a peer's dying
        // link) — feeding it into the surviving session would corrupt it.
        // Exactly one exception passes: a KeyOffer while we are an
        // initiator that already sent ours — that IS the glare, and
        // `handle_handshake_write` runs the tiebreak (possibly re-latching
        // onto this link). Empty ids are wildcards (legacy/unaddressed).
        if self.is_stale_link(device_id, direction) {
            let glare_ingress = uuid == CHAR_HANDSHAKE_WRITE
                && self.role == BleRole::Initiator
                && data.len() >= KEY_OFFER_SIZE
                && matches!(self.inner.state(), BleHandshakeState::KeyOfferSent { .. });
            if !glare_ingress {
                return (BleMachineEvent::None, Vec::new());
            }
        }
        // P1 step 2b: once we've Completed, a notify on the handshake channel
        // may be the peer's post-persist reciprocity ack. Handle it BEFORE the
        // terminal guard drops it. `process_reciprocity_ack` rejects anything
        // that is not a valid ack (wrong version / undecryptable / token
        // mismatch), so residue never yields a false Confirmed.
        // Either handshake characteristic: the sender picks it from its own
        // link direction, so a completed central acks on the write
        // characteristic and a completed peripheral notifies. Accepting only
        // one spelling here would drop half the acks.
        if matches!(self.phase, BleMachinePhase::Completed)
            && (uuid == CHAR_HANDSHAKE_NOTIFY || uuid == CHAR_HANDSHAKE_WRITE)
        {
            if let Ok(Some(their_identity)) = self.inner.process_reciprocity_ack(data) {
                return (
                    BleMachineEvent::ReciprocityConfirmed { their_identity },
                    Vec::new(),
                );
            }
            return (BleMachineEvent::None, Vec::new());
        }
        if self.cancelled || self.is_terminal() {
            return (BleMachineEvent::None, Vec::new());
        }
        match uuid {
            CHAR_HANDSHAKE_WRITE => self.handle_handshake_write(device_id, direction, data, now),
            CHAR_HANDSHAKE_NOTIFY => self.handle_handshake_notify(data, now),
            CHAR_DATA_WRITE | CHAR_DATA_NOTIFY => self.handle_data_chunk(data, now),
            _ => (BleMachineEvent::None, Vec::new()),
        }
    }

    /// Whether `device_id` names a link other than the one this machine
    /// rides. Empty on either side is a wildcard, never stale.
    fn is_stale_link(&self, device_id: &str, direction: BleLinkDirection) -> bool {
        match (&self.link_device, self.link_direction) {
            (Some(active), Some(active_direction))
                if !active.is_empty() && !device_id.is_empty() =>
            {
                active != device_id || active_direction != direction
            }
            _ => false,
        }
    }

    /// Called when a BLE link is lost. `device_id` + `direction` name the
    /// dropped link (empty id = unknown/legacy link).
    pub fn on_disconnected(
        &mut self,
        device_id: &str,
        direction: BleLinkDirection,
        reason: &str,
    ) -> (BleMachineEvent, Vec<Command>) {
        if self.cancelled || self.is_terminal() {
            return (BleMachineEvent::None, Vec::new());
        }
        // A central dial can fail while the peer is simultaneously connecting
        // to our peripheral. Until a link has advanced the protocol out of
        // Idle, this is only a failed candidate — not the loss of an active
        // exchange. Keep listening so the inbound half of that glare can win;
        // the orchestration timeout remains responsible if no link succeeds.
        if matches!(self.inner.state(), BleHandshakeState::Idle) {
            return (BleMachineEvent::None, Vec::new());
        }
        // Only the ACTIVE link's loss fails the handshake. The dropped
        // glare loser also produces a disconnect — treating it as fatal is
        // the phantom-disconnect that link addressing exists to prevent.
        // Empty ids are wildcards (legacy/unaddressed): those still fail.
        if let (Some(active), Some(active_dir)) = (&self.link_device, self.link_direction)
            && !active.is_empty()
            && !device_id.is_empty()
            && (device_id != active || direction != active_dir)
        {
            return (BleMachineEvent::None, Vec::new());
        }
        self.mark_failed(format!("BLE disconnected: {reason}"))
    }

    /// User-initiated cancel. Idempotent.
    pub fn cancel(&mut self) -> Vec<Command> {
        if self.cancelled {
            return Vec::new();
        }
        self.cancelled = true;
        self.phase = BleMachinePhase::Cancelled;
        vec![Command::BleDisconnect {
            device_id: self.link_device_id(),
            direction: self.link_direction.unwrap_or(BleLinkDirection::Outbound),
        }]
    }

    // ── Internal handlers ──────────────────────────────────────────

    fn handle_handshake_write(
        &mut self,
        link: &str,
        direction: BleLinkDirection,
        data: &[u8],
        now: u64,
    ) -> (BleMachineEvent, Vec<Command>) {
        // Targeted teardown of the losing outbound link when this side
        // yields on glare — populated below, prepended to the yield's
        // response commands.
        let mut pre_cmds: Vec<Command> = Vec::new();
        if self.role == BleRole::Initiator {
            // Glare (symmetric BLE discovery, device-confirmed): we initiated
            // AND the peer initiated, so we — an initiator that already sent its
            // KeyOffer — received the peer's KeyOffer here. A deterministic
            // tiebreak on the Ed25519 identity keys resolves it: the peer whose
            // identity is LARGER yields to responder and processes this offer;
            // the smaller stays initiator and ignores it. Both sides read the
            // same two keys (ours + the peer's, at bytes 1..33 of the offer), so
            // exactly one yields. Without this, both ignore each other's KeyOffer,
            // neither sends a KeyAck, and the exchange stalls
            // (`2026-07-22-role-tiebreak-and-glare-design.md`).
            let glare_offer = data.len() >= KEY_OFFER_SIZE
                && matches!(self.inner.state(), BleHandshakeState::KeyOfferSent { .. });
            if !glare_offer {
                return (BleMachineEvent::None, Vec::new());
            }
            let peer_identity = &data[1..33];
            if self.inner.our_identity_key().as_slice() <= peer_identity {
                // Smaller identity → stay initiator; the peer will yield.
                return (BleMachineEvent::None, Vec::new());
            }
            // Yielding is only possible on a link where we are the peripheral.
            // The design makes the role direction-driven ("outbound-central =
            // Initiator, inbound-peripheral = Responder") and conditions the
            // yield on holding BOTH links; the GATT layout enforces the same
            // thing physically, since a responder answers on notify
            // characteristics and a central has no notify egress. An offer on
            // our own outbound link is the peer's traffic on the connection we
            // dialed — there is nothing to yield onto, and treating it as glare
            // produced writes to CHAR_HANDSHAKE_NOTIFY that the peer's GATT
            // server rejected (Pixel 3a, 2026-08-07).
            if direction != BleLinkDirection::Inbound {
                return (BleMachineEvent::None, Vec::new());
            }
            // Larger identity → yield: rewind to a fresh Idle responder
            // session and fall through to process the peer's KeyOffer below.
            // The handshake now rides the link the offer arrived on; the
            // outbound link we dialed lost the glare and is torn down with a
            // targeted disconnect — leaving it idle would leak a half-open
            // link the peer writes into until supervision timeout.
            if let (Some(old), Some(old_dir)) = (self.link_device.clone(), self.link_direction)
                && !old.is_empty()
                && (old != link || old_dir != direction)
            {
                pre_cmds.push(Command::BleDisconnect {
                    device_id: old,
                    direction: old_dir,
                });
            }
            if !link.is_empty() {
                self.link_device = Some(link.to_string());
                self.link_direction = Some(direction);
            }
            self.reassembler = None;
            self.pending_intermediate = None;
            self.pending_encrypted_card = None;
            self.inner.reset(now);
            self.role = BleRole::Responder;
        }
        let (event, cmds) = match self.inner.state() {
            BleHandshakeState::Idle => {
                // Phase 1 responder ingress: KeyOffer.
                match self.inner.process_key_offer(data, now) {
                    Ok((ack_bytes, encrypted_card)) => {
                        if self.link_device.is_none() {
                            self.link_device = Some(link.to_string());
                            self.link_direction = Some(direction);
                        }
                        let mut cmds =
                            Vec::with_capacity(2 + chunk_count(&encrypted_card, self.mtu_usable));
                        // KeyAck on handshake notify.
                        cmds.push(Command::BleWriteCharacteristic {
                            device_id: self.link_device_id(),
                            direction: self.link_direction(),
                            uuid: CHAR_HANDSHAKE_NOTIFY.into(),
                            data: ack_bytes,
                        });
                        // Our encrypted card chunks on data notify.
                        cmds.extend(self.chunk_to_commands(&encrypted_card, CHAR_DATA_NOTIFY));
                        self.phase = BleMachinePhase::Transferring;
                        (BleMachineEvent::TransferringStarted, cmds)
                    }
                    Err(e) => self.mark_refused("Failed to process key offer", e),
                }
            }
            _ => {
                // Phase 3 responder ingress: the commitment, followed by the
                // chunked encrypted card on data write. Only the first write
                // of exactly a commitment's size is taken: a second scanner of
                // a displayed code writes its KeyOffer here too, and stashing
                // it replaced the real commitment (vauchi/private#705).
                if data.len() == COMMITMENT_SIZE && self.pending_intermediate.is_none() {
                    self.pending_intermediate = Some(data.to_vec());
                    if let Some(card) = self.pending_encrypted_card.take() {
                        self.on_remote_encrypted_card_received(&card, now)
                    } else {
                        (BleMachineEvent::None, Vec::new())
                    }
                } else {
                    (BleMachineEvent::None, Vec::new())
                }
            }
        };
        if pre_cmds.is_empty() {
            (event, cmds)
        } else {
            pre_cmds.extend(cmds);
            (event, pre_cmds)
        }
    }

    fn handle_handshake_notify(
        &mut self,
        data: &[u8],
        now: u64,
    ) -> (BleMachineEvent, Vec<Command>) {
        match (self.role, self.inner.state()) {
            (BleRole::Initiator, BleHandshakeState::KeyOfferSent { .. }) => {
                // Phase 2 initiator ingress: KeyAck. A wire KeyAck is exactly
                // KEY_ACK_SIZE bytes — anything else is quarantine-dropped
                // BEFORE buffering so pending_intermediate never holds an
                // attacker-sized allocation (DC-01,
                // backlog/2026-07-20-ble-exchange-orchestrator-unification).
                // Dropped, not failed: the genuine KeyAck may still arrive.
                if data.len() != KEY_ACK_SIZE {
                    return (BleMachineEvent::None, Vec::new());
                }
                // Stash for process_key_ack once chunks complete; flip to
                // Transferring chrome.
                self.pending_intermediate = Some(data.to_vec());
                if let Some(card) = self.pending_encrypted_card.take() {
                    self.on_remote_encrypted_card_received(&card, now)
                } else {
                    self.phase = BleMachinePhase::Transferring;
                    (BleMachineEvent::TransferringStarted, Vec::new())
                }
            }
            (BleRole::Initiator, BleHandshakeState::PayloadsExchanged { .. })
            | (BleRole::Responder, BleHandshakeState::PayloadsExchanged { .. }) => {
                // Phase 4 reveal — both roles complete here.
                self.complete_with_reveal(data)
            }
            _ => (BleMachineEvent::None, Vec::new()),
        }
    }

    fn handle_data_chunk(&mut self, data: &[u8], now: u64) -> (BleMachineEvent, Vec<Command>) {
        if data.len() < BLE_CHUNK_OVERHEAD {
            return (BleMachineEvent::None, Vec::new());
        }
        let total = u16::from_le_bytes([data[2], data[3]]);
        if self.reassembler.is_none() {
            match BleReassembler::new(total) {
                Ok(r) => self.reassembler = Some(r),
                Err(e) => return self.mark_failed(format!("Reassembler creation failed: {e:?}")),
            }
        }
        let reass = self
            .reassembler
            .as_mut()
            .expect("reassembler set above on first chunk");
        if let Err(e) = reass.insert_chunk(data) {
            return self.mark_failed(format!("Chunk reassembly failed: {e:?}"));
        }
        if !reass.is_complete() {
            return (BleMachineEvent::None, Vec::new());
        }
        let assembled = reass
            .assemble()
            .expect("reassembler reports complete; assemble cannot fail");
        // Reset reassembler for any subsequent chunked transfer
        // (initiator post-KeyAck sends its OWN encrypted card on
        // data write; we may reassemble peer's reveal-time payload
        // in a future protocol extension).
        self.reassembler = None;
        if self.pending_intermediate.is_none() {
            // Cross-characteristic ordering is unspecified by GATT. Keep the
            // first complete bounded card until its KeyAck/commitment arrives;
            // a duplicate complete payload cannot displace it.
            if self.pending_encrypted_card.is_none() {
                self.pending_encrypted_card = Some(assembled);
            }
            return (BleMachineEvent::None, Vec::new());
        }
        self.on_remote_encrypted_card_received(&assembled, now)
    }

    fn on_remote_encrypted_card_received(
        &mut self,
        encrypted_card: &[u8],
        now: u64,
    ) -> (BleMachineEvent, Vec<Command>) {
        match self.role {
            BleRole::Initiator => {
                let Some(ack_bytes) = self.pending_intermediate.take() else {
                    return self.mark_failed("No pending KeyAck data".into());
                };
                match self.inner.process_key_ack(&ack_bytes, encrypted_card, now) {
                    Ok((commitment, our_encrypted)) => {
                        let mut cmds =
                            Vec::with_capacity(1 + chunk_count(&our_encrypted, self.mtu_usable));
                        cmds.push(Command::BleWriteCharacteristic {
                            device_id: self.link_device_id(),
                            direction: self.link_direction(),
                            uuid: CHAR_HANDSHAKE_WRITE.into(),
                            data: commitment,
                        });
                        cmds.extend(self.chunk_to_commands(&our_encrypted, CHAR_DATA_WRITE));
                        self.phase = BleMachinePhase::Verifying;
                        (BleMachineEvent::VerifyingStarted, cmds)
                    }
                    Err(e) => self.mark_refused("Failed to process key ack", e),
                }
            }
            BleRole::Responder => {
                let Some(commitment) = self.pending_intermediate.take() else {
                    return self.mark_failed("No pending commitment".into());
                };
                let reveal = match self
                    .inner
                    .process_committed_payload(&commitment, encrypted_card)
                {
                    Ok(reveal) => reveal,
                    Err(e) => {
                        return self.mark_refused("Failed to process committed payload", e);
                    }
                };
                // Send our reveal so the initiator can finalize, then
                // complete our own side immediately. By Phase 3 the
                // responder has already verified the initiator's
                // commitment and holds the (decryptable) reciprocal card,
                // so `complete_exchange` takes an empty reveal (per its
                // doc: "responder: reveal is empty, already verified in
                // Phase 3"). Without this the responder sat in `Verifying`
                // forever — the initiator emits nothing after it
                // completes, so no closing notification ever arrived and
                // the responder never persisted the contact.
                let reveal_cmd = Command::BleWriteCharacteristic {
                    device_id: self.link_device_id(),
                    direction: self.link_direction(),
                    uuid: CHAR_HANDSHAKE_NOTIFY.into(),
                    data: reveal,
                };
                match self.inner.complete_exchange(&[]) {
                    Ok(result) => {
                        self.phase = BleMachinePhase::Completed;
                        (
                            BleMachineEvent::Completed(Box::new(result)),
                            vec![reveal_cmd],
                        )
                    }
                    Err(e) => self.mark_refused("Responder completion failed", e),
                }
            }
        }
    }

    fn complete_with_reveal(&mut self, reveal: &[u8]) -> (BleMachineEvent, Vec<Command>) {
        match self.inner.complete_exchange(reveal) {
            Ok(result) => {
                self.phase = BleMachinePhase::Completed;
                (BleMachineEvent::Completed(Box::new(result)), Vec::new())
            }
            Err(e) => self.mark_refused("Exchange verification failed", e),
        }
    }

    /// The failure screen shows the reason as its detail, so a refusal the
    /// person can act on or should know is put in words (vauchi/private#1572).
    fn mark_refused(
        &mut self,
        step: &str,
        error: ExchangeError,
    ) -> (BleMachineEvent, Vec<Command>) {
        match ble_failure_text(&error, self.locale) {
            Some(text) => self.mark_failed(text),
            None => self.mark_failed(format!("{step}: {error:?}")),
        }
    }

    fn mark_failed(&mut self, reason: String) -> (BleMachineEvent, Vec<Command>) {
        tracing::warn!("[Exchange] BLE handshake failed: {reason}");
        self.phase = BleMachinePhase::Failed {
            reason: reason.clone(),
        };
        (BleMachineEvent::Failed { reason }, Vec::new())
    }

    fn chunk_to_commands(&self, data: &[u8], uuid: &str) -> Vec<Command> {
        let chunker = BleChunker::new(data, self.mtu_usable);
        (0..chunker.total_chunks())
            .filter_map(|i| {
                chunker
                    .chunk(i)
                    .map(|payload| Command::BleWriteCharacteristic {
                        device_id: self.link_device_id(),
                        direction: self.link_direction(),
                        uuid: uuid.into(),
                        data: payload,
                    })
            })
            .collect()
    }
}

/// Predict chunk count without materialising the chunker — used
/// only for `Vec::with_capacity` hints. Off-by-one is harmless.
fn chunk_count(data: &[u8], mtu_usable: usize) -> usize {
    let payload_size = mtu_usable.saturating_sub(BLE_CHUNK_OVERHEAD).max(1);
    if data.is_empty() {
        1
    } else {
        data.len().div_ceil(payload_size)
    }
}
