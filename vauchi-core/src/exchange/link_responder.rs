// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Pure-Rust state machine driving the responder side of link-mode
//! contact exchange.
//!
//! Inputs are [`LinkResponderSession::apply_hardware_event`] (relay
//! events arriving from the cycle thread) and
//! [`LinkResponderSession::tick`] (wall-clock checks for the polling
//! deadline). Outputs are [`LinkResponderSession::drain_pending_commands`]
//! (commands the cycle thread should dispatch) and
//! [`LinkResponderSession::current_state`].
//!
//! The cycle thread (in `vauchi-platform`) wraps this state machine in
//! a thread-safe handle, dispatches the commands via the platform's
//! relay surface, and forwards events back. Keeping the state machine
//! pure Rust (no threads, no sleeps) lets it be exercised
//! deterministically by stateful property tests (CC-13) and by a
//! mock-relay integration test in `vauchi-platform/tests/it/`.
//!
//! Two gates, as on the initiator's side. In the handshake gate the session
//! deposits its key and SPAKE2 message and retrieves the sender's, which gives
//! the [`EscrowKeys`]. In the escrow gate it deposits its signed card and
//! retrieves the sender's. A wrong code leaves the two sides in different
//! escrow gates, so the session ends at its deadline.
//!
//! See `_private/docs/problems/2026-04-27-deep-link-responder-flow/`
//! for the full design + risk register.

use crate::exchange::escrow::{EscrowKeys, SLOT_TAKEN_REASON};
use crate::exchange::link_mode::{
    LinkExchangeBinding, LinkModeError, LinkOpening, OwnCardFault, build_escrow_deposit,
    responder_complete, within_escrow_limit,
};
use crate::platform::{Command, Event};

/// Suggested initial polling interval (ms) for the responder's
/// `RelayEscrowCheck`. Mirrors `exchange_link.rs::LINK_POLL_INTERVAL_MS`
/// — both sides poll on the same 30 s cadence, with relay-side backoff
/// capping at 5 min. Phase 0.1 of the implementation plan extracts both
/// constants to a shared module.
const RESPONDER_POLL_INTERVAL_MS: u32 = 30_000;

/// Why the responder cycle ended without a finalized contact.
///
/// Variants stable enough to drive distinct toasts and metrics.
/// `DecryptError` carries the underlying error message so logs are
/// useful.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkResponderFailureReason {
    /// Polling exhausted the deadline without a `RelayEscrowReady`
    /// event. The responder's encrypted card may still sit on the
    /// relay until its TTL elapses.
    PollingTimedOut,
    /// Card retrieved from escrow but symmetric decryption failed.
    /// Implies a corrupt slot write or a key-derivation drift between
    /// initiator and responder.
    DecryptError { detail: String },
    /// `RelayEscrowFailed` arrived for our gate. Most often indicates
    /// the responder's bootstrap deposit was rejected because the slot
    /// was already written (the same user re-opened a link they had
    /// previously accepted).
    DepositRejected,
    /// Our epk deposit found the link's epk slot taken: the link was opened
    /// before, by someone else or by us.
    LinkAlreadyUsed,
    /// The sender's handshake deposit was malformed, named another key than
    /// the link, or carried an invalid SPAKE2 message.
    HandshakeFailed { detail: String },
    /// User-initiated cancel via the Polling screen's Cancel action
    /// (or the engine's `Drop` impl on navigate-back).
    Cancelled,
    /// Our own card could not be deposited.
    OwnCard(OwnCardFault),
}

/// State of a link-mode responder cycle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkResponderState {
    /// Our handshake deposit dispatched; waiting for the sender's, which the
    /// relay serves once the gate holds two slots.
    AwaitingPresence,
    /// The escrow keys are derived; waiting for our card signed for the
    /// exchange binding.
    AwaitingCard,
    /// Our card deposited, waiting for `RelayEscrowReady` on the escrow gate
    /// or for the deadline to expire.
    Polling,
    /// `RelayEscrowReady` fired; `RelayEscrowRetrieve` dispatched;
    /// waiting for `RelayEscrowBlobReceived`.
    Retrieving,
    /// Blob retrieved + decrypted; carries the plaintext card-payload
    /// bytes the cycle thread hands to its persistence layer.
    Finalized { card_bytes: Vec<u8> },
    /// Terminal failure with typed reason.
    Failed(LinkResponderFailureReason),
}

/// Pure-Rust state machine for the responder side of link mode.
pub struct LinkResponderSession {
    state: LinkResponderState,
    /// Our side of the handshake, until the sender's deposit turns it into
    /// `keys`.
    opening: Option<LinkOpening>,
    keys: Option<EscrowKeys>,
    /// The exchange both cards are signed for.
    binding: LinkExchangeBinding,
    /// Unix-seconds deadline for the whole exchange. Once reached before
    /// the card arrives, transitions to `Failed(PollingTimedOut)`. Unix-secs
    /// (not `Instant`) so the deadline is injectable from the engine's `Clock`
    /// seam and deterministic in tests (slice 32l Phase 2 R1).
    poll_deadline_unix: u64,
    /// The link's handshake gate, where our deposit goes.
    handshake_gate: Vec<u8>,
    /// Our slot in the handshake gate.
    epk_slot: Vec<u8>,
    /// Commands queued for `drain_pending_commands`. One-shot per call.
    pending: Vec<Command>,
}

impl LinkResponderSession {
    /// Construct a new responder session.
    ///
    /// `opening` comes from `responder_open` (link_mode.rs). The first drain
    /// holds our handshake deposit and a `RelayEscrowCheck` on that gate.
    ///
    /// `poll_deadline_unix` is the unix-seconds time after which the
    /// session transitions to `Failed(PollingTimedOut)` if it has not
    /// reached a terminal state.
    pub fn new(opening: LinkOpening, poll_deadline_unix: u64) -> Self {
        let handshake_gate = opening.handshake_gate();
        let pending = vec![
            opening.deposit_command(),
            Command::RelayEscrowCheck {
                gate_hash: handshake_gate.clone(),
                suggested_interval_ms: RESPONDER_POLL_INTERVAL_MS,
            },
        ];

        Self {
            state: LinkResponderState::AwaitingPresence,
            binding: *opening.binding(),
            epk_slot: opening.epk_slot(),
            opening: Some(opening),
            keys: None,
            poll_deadline_unix,
            handshake_gate,
            pending,
        }
    }

    /// The exchange our card must be signed for; also the binding the sender's
    /// card is verified against.
    pub fn binding(&self) -> &LinkExchangeBinding {
        &self.binding
    }

    /// The link's handshake gate, watched until the sender's deposit arrives.
    pub fn handshake_gate_bytes(&self) -> Vec<u8> {
        self.handshake_gate.clone()
    }

    /// Encrypt and deposit our card, signed for [`Self::binding`], and start
    /// polling the escrow gate. Ignored unless the session is
    /// [`LinkResponderState::AwaitingCard`].
    pub fn deposit_card(&mut self, signed_card: &[u8]) {
        if !matches!(self.state, LinkResponderState::AwaitingCard) {
            return;
        }
        let Some(keys) = &self.keys else {
            return;
        };
        match keys.encrypt_card(signed_card) {
            Ok(sealed) => {
                let encrypted = match within_escrow_limit(sealed) {
                    Ok(encrypted) => encrypted,
                    Err(fault) => return self.fail(LinkResponderFailureReason::OwnCard(fault)),
                };
                let mut commands = build_escrow_deposit(keys, encrypted);
                commands.push(Command::RelayEscrowCheck {
                    gate_hash: hex::decode(&keys.gate_hash)
                        .expect("hex from hex::encode is always valid"),
                    suggested_interval_ms: RESPONDER_POLL_INTERVAL_MS,
                });
                self.state = LinkResponderState::Polling;
                self.pending.extend(commands);
            }
            Err(e) => self.fail(LinkResponderFailureReason::HandshakeFailed {
                detail: e.to_string(),
            }),
        }
    }

    /// End the session without depositing, as our own card cannot be: the
    /// person is told why rather than that someone cancelled. Ignored
    /// unless the session is [`LinkResponderState::AwaitingCard`].
    pub fn refuse_own_card(&mut self, fault: OwnCardFault) {
        if matches!(self.state, LinkResponderState::AwaitingCard) {
            self.fail(LinkResponderFailureReason::OwnCard(fault));
        }
    }

    /// Current state — read-only accessor for the cycle thread + tests.
    pub fn current_state(&self) -> &LinkResponderState {
        &self.state
    }

    /// Drain queued commands. Idempotent: a second call returns empty.
    pub fn drain_pending_commands(&mut self) -> Vec<Command> {
        std::mem::take(&mut self.pending)
    }

    /// Apply a hardware event from the relay. Events for unrelated
    /// gates are ignored. Terminal states (`Finalized` / `Failed`)
    /// ignore all events — once a session has completed, further
    /// events do not unset its outcome.
    pub fn apply_hardware_event(&mut self, event: Event) {
        if self.is_terminal() {
            return;
        }

        match event {
            Event::RelayEscrowReady { gate_hash } => {
                if gate_hash == self.handshake_gate {
                    if matches!(self.state, LinkResponderState::AwaitingPresence) {
                        // The relay answers with the other slot's blob.
                        self.pending.push(Command::RelayEscrowRetrieve {
                            gate_hash,
                            slot_hash: self.epk_slot.clone(),
                        });
                    }
                } else if Some(gate_hash) == self.escrow_gate_bytes()
                    && matches!(self.state, LinkResponderState::Polling)
                {
                    self.transition_to_retrieving();
                }
            }
            Event::RelayEscrowFailed { gate_hash, reason } => {
                if gate_hash == self.handshake_gate && reason == SLOT_TAKEN_REASON {
                    self.fail(LinkResponderFailureReason::LinkAlreadyUsed);
                } else if gate_hash == self.handshake_gate
                    || Some(gate_hash) == self.escrow_gate_bytes()
                {
                    self.fail(LinkResponderFailureReason::DepositRejected);
                }
            }
            Event::RelayEscrowBlobReceived { gate_hash, blob } => {
                if gate_hash == self.handshake_gate {
                    if matches!(self.state, LinkResponderState::AwaitingPresence) {
                        self.handle_presence(&blob);
                    }
                    return;
                }
                if Some(gate_hash) != self.escrow_gate_bytes() {
                    return;
                }
                if !matches!(self.state, LinkResponderState::Retrieving) {
                    return;
                }
                let Some(keys) = &self.keys else {
                    return;
                };
                match responder_complete(keys, &blob) {
                    Ok(card_bytes) => {
                        self.state = LinkResponderState::Finalized { card_bytes };
                    }
                    Err(LinkModeError::CardCryptoFailed(detail)) => {
                        self.fail(LinkResponderFailureReason::DecryptError { detail });
                    }
                    Err(other) => {
                        // responder_complete only emits CardCryptoFailed
                        // today, but stay defensive: any future error
                        // variant maps to DecryptError so the cycle
                        // thread always has a typed reason.
                        self.fail(LinkResponderFailureReason::DecryptError {
                            detail: other.to_string(),
                        });
                    }
                }
            }
            _ => {
                // Other hardware events (BLE / NFC / accelerometer /
                // direct transport / image picking) are not relevant
                // to the link-mode responder cycle.
            }
        }
    }

    /// Unix-seconds deadline check. Called from the engine's poll
    /// tick; tests pass arbitrary `now_unix` values.
    pub fn tick(&mut self, now_unix: u64) {
        if self.is_terminal() {
            return;
        }
        // Retrieving too: a retrieve that never answers would otherwise
        // hold the responder forever (vauchi/private#697).
        if now_unix >= self.poll_deadline_unix {
            self.fail(LinkResponderFailureReason::PollingTimedOut);
        }
    }

    /// User-initiated cancel. No-op if the session has already
    /// reached a terminal state.
    pub fn cancel(&mut self) {
        if self.is_terminal() {
            return;
        }
        self.fail(LinkResponderFailureReason::Cancelled);
    }

    /// Decoded escrow-gate bytes once the keys are derived — exposed for the
    /// cycle thread and tests. `None` before that.
    pub fn escrow_gate_bytes(&self) -> Option<Vec<u8>> {
        self.keys
            .as_ref()
            .map(|keys| hex::decode(&keys.gate_hash).expect("hex from hex::encode is always valid"))
    }

    /// Test-only helper: encrypt bytes with the session's card_key so
    /// tests can construct round-trip blobs without exposing the
    /// `EscrowKeys::encrypt_card` method through a non-test path. `None`
    /// before the keys are derived.
    ///
    /// Marked `#[cfg(any(test, feature = "testing"))]` so it is not
    /// part of the production surface.
    #[cfg(any(test, feature = "testing"))]
    pub fn test_encrypt_card(
        &self,
        plaintext: &[u8],
    ) -> Option<Result<Vec<u8>, crate::crypto::encryption::EncryptionError>> {
        self.keys.as_ref().map(|keys| keys.encrypt_card(plaintext))
    }

    fn handle_presence(&mut self, presence_blob: &[u8]) {
        let Some(opening) = self.opening.take() else {
            return;
        };
        match opening.finish(presence_blob) {
            Ok(keys) => {
                self.keys = Some(keys);
                self.state = LinkResponderState::AwaitingCard;
            }
            Err(e) => self.fail(LinkResponderFailureReason::HandshakeFailed {
                detail: e.to_string(),
            }),
        }
    }

    fn is_terminal(&self) -> bool {
        matches!(
            self.state,
            LinkResponderState::Finalized { .. } | LinkResponderState::Failed(_)
        )
    }

    fn transition_to_retrieving(&mut self) {
        let Some(keys) = &self.keys else {
            return;
        };
        let command = Command::RelayEscrowRetrieve {
            gate_hash: hex::decode(&keys.gate_hash).expect("hex from hex::encode is always valid"),
            // Our own slot, not the peer's: the relay authenticates the
            // requester by the slot it names and answers with the *other*
            // slot's blob (`relay/src/escrow.rs::get`).
            slot_hash: hex::decode(&keys.our_slot).expect("hex from hex::encode is always valid"),
        };
        self.state = LinkResponderState::Retrieving;
        self.pending.push(command);
    }

    fn fail(&mut self, reason: LinkResponderFailureReason) {
        self.state = LinkResponderState::Failed(reason);
        // Drop any queued commands — terminal-state cycles never emit.
        self.pending.clear();
    }
}
