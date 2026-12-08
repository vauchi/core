// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Device-link **initiator** state machine (slice 32l Phase 1).
//!
//! Replaces the spawned `vauchi-device-link-cycle` thread + bespoke
//! `DeviceLinkSessionListener` callback trait with a deterministic,
//! synchronous machine the engine owns and advances via the
//! `poll_notifications` tick — **one non-blocking relay step per
//! [`DeviceLinkInitiatorMachine::advance`]** through the
//! [`DeviceLinkBroker`] seam (ADR-030: relay is core's domain; not the
//! hardware command/event protocol).
//!
//! Design:
//! `_private/docs/designs/2026-05-24-slice-32l-phase-1-device-link-state-machine-design.md`.
//!
//! State sequence (extracted from the old `run_initiator_cycle`):
//!
//! ```text
//! new ─(no I/O)→ CreatingOffer
//! CreatingOffer ─advance: exchange_offer─▶ AwaitingClaim {QR emitted} | Failed
//! AwaitingClaim ─advance: one exchange_complete─▶
//!       claimed       → AwaitingConfirmation
//!       now≥deadline  → Failed("qr_expired")
//!       else          → unchanged
//! AwaitingConfirmation ─confirm_manual / deny / timeout─▶ Finalizing | Failed
//! Finalizing ─advance: confirm_link + persist + send_response─▶ Completed | Failed
//! (any) ─cancel─▶ Cancelled (absorbing)
//! ```
//!
//! **All relay I/O happens inside `advance`** (driven from the poll
//! thread) — `new` touches nothing, so navigation into the screen
//! never blocks the action thread on a network round-trip. Time is
//! passed explicitly as `now: u64`; tests drive expiry by passing
//! `now` values — no `Clock`/`Sleeper`, no thread, no mpsc channel
//! (CC-06).

use std::path::PathBuf;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;

use vauchi_core::api::{AuthSession, DeviceLinkFinalizeError, DeviceSyncOrchestrator};
use vauchi_core::crypto::SymmetricKey;
use vauchi_core::exchange::{
    DeviceLinkInitiator, DeviceLinkJoinInvitation, DeviceLinkRefusalReason, DeviceLinkRequest,
    ExchangeError, ProximityProof,
};
use vauchi_core::identity::DeviceNumber;
use vauchi_core::network::NetworkError;
use vauchi_core::storage::Storage;

use super::device_link_burst::HostPictureBurst;
use super::device_link_channel::{
    ClaimOutcome, HostChannelState, HostChannelStep, MAX_CLAIM_TRANSPORT_RETRIES, PendingClaim,
    classify_claim_result,
};
use super::device_link_completion::HostCeremonyContext;
use super::device_link_relay::{ClaimPayload, DeviceLinkBroker};

/// Persistence handle the machine uses to save the updated device
/// registry on a successful link.
#[derive(Clone)]
pub struct DeviceLinkPersistence {
    pub storage_path: PathBuf,
    pub storage_key: SymmetricKey,
}

/// User-confirmation window once the peer has claimed the offer.
const USER_CONFIRM_TIMEOUT_S: u64 = 60;

/// Observable phase of the initiator machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InitiatorPhase {
    /// Constructed, offer not yet posted (no relay I/O has occurred).
    Preparing,
    AwaitingClaim,
    AwaitingConfirmation,
    Finalizing,
    Completed,
    Failed,
    Cancelled,
}

/// What a transition produced. The engine maps each to a `ScreenModel`
/// via the existing `ui/app_engine/device_link.rs` handlers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InitiatorEvent {
    /// No observable change this step (e.g. relay not yet claimed).
    None,
    /// QR is ready to display.
    QrReady {
        qr_data: String,
        expires_at_unix: u64,
    },
    /// Peer claimed; user must confirm or deny.
    ConfirmationRequired {
        device_name: String,
        confirmation_code: String,
        identity_fingerprint: String,
    },
    /// Link completed; new device registered.
    Completed {
        device_name: String,
        device_number: DeviceNumber,
    },
    /// Terminal failure (stable reason ids: `qr_expired`,
    /// `user_denied`, `user_confirm_timeout`, `device_name_taken`, or a
    /// relay message).
    Failed { reason: String },
}

/// Internal state. Carries the owned domain data each phase needs.
enum State {
    CreatingOffer,
    AwaitingClaim {
        broker_code: String,
    },
    AwaitingConfirmation {
        request: DeviceLinkRequest,
        sender_token: String,
    },
    Finalizing {
        request: DeviceLinkRequest,
        proof: ProximityProof,
        sender_token: String,
        initial_pull_code: Option<String>,
        completion_code: Option<String>,
    },
    SendingLegacyResponse {
        claim: PendingClaim,
        device_name: String,
        device_number: DeviceNumber,
    },
    TransferringParts(Box<HostChannelState>),
    Completed,
    Failed,
    Cancelled,
}

/// Deterministic, poll-driven device-link initiator.
pub struct DeviceLinkInitiatorMachine {
    initiator: DeviceLinkInitiator,
    state: State,
    identity_id: String,
    relay_timeout_secs: u64,
    deadline_unix: u64,
    confirm_deadline_unix: Option<u64>,
    retry_not_before: Option<u64>,
    persistence: Option<DeviceLinkPersistence>,
    local_rendezvous: Option<String>,
    built_under: AuthSession,
    pending_burst: Option<HostPictureBurst>,
}

impl DeviceLinkInitiatorMachine {
    /// Construct the machine in `Preparing` — **no relay I/O**. The
    /// offer is posted on the first [`advance`](Self::advance), so the
    /// caller (navigation/action thread) never blocks on the network.
    /// `built_under` is the authentication session whose identity the
    /// initiator holds.
    pub fn new(
        initiator: DeviceLinkInitiator,
        identity_id: String,
        relay_timeout_secs: u64,
        persistence: Option<DeviceLinkPersistence>,
        built_under: AuthSession,
    ) -> Self {
        Self {
            initiator,
            state: State::CreatingOffer,
            identity_id,
            relay_timeout_secs,
            deadline_unix: 0,
            confirm_deadline_unix: None,
            retry_not_before: None,
            persistence,
            local_rendezvous: None,
            built_under,
            pending_burst: None,
        }
    }

    /// Takes the post-Ack picture burst state machine created on `Completed`
    /// (Slice 9e, T67), if the snapshot referenced any deferred pictures and
    /// the joiner supplied burst offers.
    pub fn take_picture_burst(&mut self) -> Option<HostPictureBurst> {
        self.pending_burst.take()
    }

    /// Current observable phase.
    pub fn phase(&self) -> InitiatorPhase {
        match &self.state {
            State::CreatingOffer => InitiatorPhase::Preparing,
            State::AwaitingClaim { .. } => InitiatorPhase::AwaitingClaim,
            State::AwaitingConfirmation { .. } => InitiatorPhase::AwaitingConfirmation,
            State::Finalizing { .. }
            | State::SendingLegacyResponse { .. }
            | State::TransferringParts(_) => InitiatorPhase::Finalizing,
            State::Completed => InitiatorPhase::Completed,
            State::Failed => InitiatorPhase::Failed,
            State::Cancelled => InitiatorPhase::Cancelled,
        }
    }

    /// Advertise `addr` as the rendezvous this device hosts itself, so the
    /// invitation points a joiner at us instead of the relay (ADR-070).
    ///
    /// Set separately rather than passed to `new` because the address only
    /// exists once a listener has bound, and `new` performs no I/O by
    /// design.
    pub fn set_local_rendezvous(&mut self, addr: String) {
        self.local_rendezvous = Some(addr);
    }

    /// The rendezvous this device is hosting, if any. `None` means the
    /// ceremony is going through the relay.
    pub fn local_rendezvous(&self) -> Option<&str> {
        self.local_rendezvous.as_deref()
    }

    /// Build a [`DeviceLinkJoinInvitation`] for the current session.
    ///
    /// Available once the offer has been posted and the relay returned the
    /// rendezvous code (i.e., state is `AwaitingClaim`). Before that the
    /// broker code is not yet known. The invitation URL is what a joining
    /// device scans or receives to start its responder machine.
    pub fn join_invitation(&self) -> Option<DeviceLinkJoinInvitation> {
        let broker_code = match &self.state {
            State::AwaitingClaim { broker_code } => broker_code.clone(),
            _ => return None,
        };
        Some(DeviceLinkJoinInvitation {
            qr_data: self.initiator.qr().to_data_string(),
            broker_code,
            relay_url: None,
            local_rendezvous: self.local_rendezvous.clone(),
        })
    }

    /// One non-blocking relay step. In `CreatingOffer`: post the offer
    /// → `QrReady`. In `AwaitingClaim`: poll `exchange_complete` once →
    /// `ConfirmationRequired`, or `Failed("qr_expired")` once
    /// `now >= deadline`. In `AwaitingConfirmation`: surfaces
    /// `user_confirm_timeout`. In `Finalizing`: `confirm_link` +
    /// persist + `send_response` → `Completed`.
    ///
    /// `session` is the authentication session as of this step. In any other
    /// session than the one the machine was built under (including after a
    /// `Normal -> Duress -> Normal` sequence between steps, vauchi/private#1538),
    /// the step ends a ceremony still under way as [`cancel`](Self::cancel)
    /// does, before it reads storage or sends anything: a duress unlock after
    /// the codes were confirmed must not release the identity the machine holds
    /// (ADR-080, vauchi/private#1530). A finished ceremony keeps its outcome.
    pub fn advance(
        &mut self,
        broker: &dyn DeviceLinkBroker,
        now: u64,
        session: AuthSession,
    ) -> InitiatorEvent {
        let finished = matches!(
            self.state,
            State::Completed | State::Failed | State::Cancelled
        );
        if session != self.built_under && !finished {
            return self.abort_on_session_change(broker);
        }
        if !finished && self.retry_not_before.is_some_and(|t| now < t) {
            return InitiatorEvent::None;
        }
        // `State::Failed` is a transient placeholder; every arm
        // reassigns `self.state` before returning.
        match std::mem::replace(&mut self.state, State::Failed) {
            State::CreatingOffer => self.create_offer(broker, now),
            State::AwaitingClaim { broker_code } => {
                if now >= self.deadline_unix {
                    self.state = State::Failed;
                    return InitiatorEvent::Failed {
                        reason: "qr_expired".to_string(),
                    };
                }
                match broker.exchange_complete(&broker_code) {
                    Ok(Some(claim_b64)) => self.on_claim(broker, &claim_b64, now),
                    Ok(None) => {
                        self.state = State::AwaitingClaim { broker_code };
                        InitiatorEvent::None
                    }
                    Err(NetworkError::RateLimited { retry_after_secs }) => {
                        self.retry_not_before = Some(now.saturating_add(retry_after_secs.max(1)));
                        self.state = State::AwaitingClaim { broker_code };
                        InitiatorEvent::None
                    }
                    Err(e) => {
                        self.state = State::Failed;
                        InitiatorEvent::Failed {
                            reason: format!("relay poll failed: {e}"),
                        }
                    }
                }
            }
            State::AwaitingConfirmation {
                request,
                sender_token,
            } => {
                if self.confirm_deadline_unix.is_some_and(|d| now >= d) {
                    return self.refuse(
                        broker,
                        &sender_token,
                        DeviceLinkRefusalReason::ConfirmationTimedOut,
                        "user_confirm_timeout",
                    );
                }
                self.state = State::AwaitingConfirmation {
                    request,
                    sender_token,
                };
                InitiatorEvent::None
            }
            // The joiner stops waiting when the QR expires, so a link
            // finished later would register a device that never received
            // the seed (vauchi/private#808). Once TransferringParts has
            // begun, HostChannelState enforces pre-send QR expiry with
            // durable revocation (T47) and uses channel_deadline_unix once
            // Released (T45/T55/T57).
            State::Finalizing { .. } | State::SendingLegacyResponse { .. }
                if now >= self.initiator.qr().expires_at() =>
            {
                self.state = State::Failed;
                InitiatorEvent::Failed {
                    reason: "qr_expired".to_string(),
                }
            }
            State::Finalizing {
                request,
                proof,
                sender_token,
                initial_pull_code,
                completion_code,
            } => self.finalize(
                broker,
                request,
                proof,
                sender_token,
                initial_pull_code,
                completion_code,
                now,
            ),
            State::SendingLegacyResponse {
                claim,
                device_name,
                device_number,
            } => self.send_legacy_response(broker, claim, device_name, device_number, now),
            State::TransferringParts(channel) => self.advance_channel(broker, channel, now),
            terminal => {
                self.state = terminal;
                InitiatorEvent::None
            }
        }
    }

    /// User confirmed via matching codes (manual path). Builds the
    /// proximity proof and moves to `Finalizing`; the relay send
    /// happens on the next [`advance`](Self::advance). Cancels (and notifies
    /// the joiner on `broker`) without staging `Finalizing` if `session` no
    /// longer matches `built_under`.
    pub fn confirm_manual(
        &mut self,
        broker: &dyn DeviceLinkBroker,
        confirmation_code: String,
        at: u64,
        session: AuthSession,
    ) -> InitiatorEvent {
        if session != self.built_under {
            if !matches!(
                self.state,
                State::Completed | State::Failed | State::Cancelled
            ) {
                return self.abort_on_session_change(broker);
            }
            return InitiatorEvent::None;
        }
        match std::mem::replace(&mut self.state, State::Failed) {
            State::AwaitingConfirmation {
                request,
                sender_token,
            } => {
                let proof = ProximityProof::manual_confirmation(
                    self.initiator.qr().link_key(),
                    &confirmation_code,
                    at,
                );
                self.state = State::Finalizing {
                    request,
                    proof,
                    sender_token,
                    initial_pull_code: None,
                    completion_code: None,
                };
                InitiatorEvent::None
            }
            other => {
                self.state = other;
                InitiatorEvent::None
            }
        }
    }

    /// User declined the link → `Failed("user_denied")`, and the joiner
    /// is told so on its return channel.
    pub fn deny(&mut self, broker: &dyn DeviceLinkBroker) -> InitiatorEvent {
        match std::mem::replace(&mut self.state, State::Failed) {
            State::AwaitingConfirmation { sender_token, .. } => self.refuse(
                broker,
                &sender_token,
                DeviceLinkRefusalReason::Declined,
                "user_denied",
            ),
            other => {
                self.state = other;
                InitiatorEvent::None
            }
        }
    }

    /// Stops an in-flight ceremony when `AuthSession` changes (e.g., duress
    /// unlock — ADR-080 / Review F4) WITHOUT opening or writing the previous
    /// session's storage handle.
    fn abort_on_session_change(&mut self, broker: &dyn DeviceLinkBroker) -> InitiatorEvent {
        match std::mem::replace(&mut self.state, State::Cancelled) {
            State::AwaitingConfirmation { sender_token, .. } => {
                let _ = self.refuse(
                    broker,
                    &sender_token,
                    DeviceLinkRefusalReason::Cancelled,
                    "cancelled",
                );
                self.state = State::Cancelled;
            }
            State::TransferringParts(_) => {
                // Drop without touching the captured persistence handle;
                // startup reconciliation cleans up any `Prepared` record once
                // the original profile is unlocked again.
                self.state = State::Cancelled;
            }
            _ => {}
        }
        InitiatorEvent::None
    }

    /// Navigation left the device-linking screen. Absorbing; a joiner
    /// already waiting for confirmation (or a `Prepared` ceremony whose seed
    /// has not yet left) is told the link was canceled and any prepared
    /// registry entry is revoked.
    pub fn cancel(&mut self, broker: &dyn DeviceLinkBroker) -> InitiatorEvent {
        match std::mem::replace(&mut self.state, State::Cancelled) {
            State::AwaitingConfirmation { sender_token, .. } => {
                let _ = self.refuse(
                    broker,
                    &sender_token,
                    DeviceLinkRefusalReason::Cancelled,
                    "cancelled",
                );
                self.state = State::Cancelled;
            }
            State::TransferringParts(channel) => {
                let now = self.initiator.qr().timestamp();
                if let Some(sender_token) = channel.cancel_if_unreleased(now) {
                    let _ = self.refuse(
                        broker,
                        &sender_token,
                        DeviceLinkRefusalReason::Cancelled,
                        "cancelled",
                    );
                    self.state = State::Cancelled;
                }
            }
            _ => {}
        }
        InitiatorEvent::None
    }

    /// Ends the ceremony and tells the joiner why on its return channel.
    /// Best effort: a refusal the relay loses leaves the joiner waiting
    /// for the QR's expiry, as before (vauchi/private#780).
    fn refuse(
        &mut self,
        broker: &dyn DeviceLinkBroker,
        sender_token: &str,
        reason: DeviceLinkRefusalReason,
        reason_id: &str,
    ) -> InitiatorEvent {
        self.state = State::Failed;
        let delivered = self.initiator.refuse(reason).is_ok_and(|refusal| {
            broker
                .exchange_claim(sender_token, &BASE64.encode(refusal))
                .is_ok()
        });
        if !delivered {
            tracing::warn!("device-link: the refusal did not reach the joiner");
        }
        InitiatorEvent::Failed {
            reason: reason_id.to_string(),
        }
    }

    /// Post the relay offer and emit `QrReady`. Sets the QR-expiry
    /// deadline from `now` capped at the QR's own expiry (ADR-035; Review F8).
    fn create_offer(&mut self, broker: &dyn DeviceLinkBroker, now: u64) -> InitiatorEvent {
        let (qr_data, expires_at_unix) = {
            let qr = self.initiator.qr();
            (qr.to_data_string(), qr.expires_at())
        };
        if now >= expires_at_unix {
            self.state = State::Failed;
            return InitiatorEvent::Failed {
                reason: "qr_expired".to_string(),
            };
        }
        match broker.exchange_offer(
            &BASE64.encode(self.identity_id.as_bytes()),
            Some(self.relay_timeout_secs),
        ) {
            Ok(broker_code) => {
                self.deadline_unix = now
                    .saturating_add(self.relay_timeout_secs)
                    .min(expires_at_unix);
                self.state = State::AwaitingClaim { broker_code };
                InitiatorEvent::QrReady {
                    qr_data,
                    expires_at_unix,
                }
            }
            Err(NetworkError::RateLimited { retry_after_secs }) => {
                self.retry_not_before = Some(now.saturating_add(retry_after_secs.max(1)));
                self.state = State::CreatingOffer;
                InitiatorEvent::None
            }
            Err(e) => {
                self.state = State::Failed;
                InitiatorEvent::Failed {
                    reason: format!("relay offer failed: {e}"),
                }
            }
        }
    }

    /// Decode a claim, prepare the confirmation, and move to
    /// `AwaitingConfirmation`. Self-contained so `advance` stays flat.
    fn on_claim(
        &mut self,
        broker: &dyn DeviceLinkBroker,
        claim_b64: &str,
        now: u64,
    ) -> InitiatorEvent {
        let (request_bytes, sender_token) = match decode_claim(claim_b64) {
            Ok(pair) => pair,
            Err(reason) => {
                self.state = State::Failed;
                return InitiatorEvent::Failed { reason };
            }
        };
        match self.initiator.prepare_confirmation(&request_bytes) {
            Ok((confirmation, request)) => {
                self.confirm_deadline_unix = Some(now.saturating_add(USER_CONFIRM_TIMEOUT_S));
                self.state = State::AwaitingConfirmation {
                    request,
                    sender_token,
                };
                InitiatorEvent::ConfirmationRequired {
                    device_name: confirmation.device_name,
                    confirmation_code: confirmation.confirmation_code,
                    identity_fingerprint: confirmation.identity_fingerprint,
                }
            }
            Err(ExchangeError::SelfLinkingNotAllowed) => self.refuse(
                broker,
                &sender_token,
                DeviceLinkRefusalReason::DeviceNameTaken,
                "device_name_taken",
            ),
            Err(e) => {
                self.state = State::Failed;
                InitiatorEvent::Failed {
                    reason: format!("prepare_confirmation: {e}"),
                }
            }
        }
    }

    /// `confirm_link` + persist registry + send control response (and serve
    /// pulled snapshot parts + await signed `Ack`/`Refuse` when persistence is
    /// attached) → `Completed`.
    #[allow(clippy::too_many_arguments)]
    fn finalize(
        &mut self,
        broker: &dyn DeviceLinkBroker,
        request: DeviceLinkRequest,
        proof: ProximityProof,
        sender_token: String,
        initial_pull_code: Option<String>,
        completion_code: Option<String>,
        now: u64,
    ) -> InitiatorEvent {
        // Contacts, notes, stamps, and own-card entries made before this link
        // predate the new device in the registry, so device sync never journals
        // them for it. Reading the snapshot, verifying the link ceiling,
        // confirming the link, and saving the updated device registry run under
        // one SQLite write transaction so no concurrent edit can land between
        // snapshot and registry (T38) and an oversized phone lists nothing (T41).
        if let Some(ctx) = self.persistence.clone() {
            let mut codes = [initial_pull_code, completion_code];
            let mut rate_limit_wait = None;
            for slot in &mut codes {
                if slot.is_some() {
                    continue;
                }
                match broker.exchange_offer("", Some(self.relay_timeout_secs)) {
                    Ok(code) => *slot = Some(code),
                    Err(NetworkError::RateLimited { retry_after_secs }) => {
                        rate_limit_wait = Some(retry_after_secs.max(1));
                        break;
                    }
                    Err(e) => {
                        self.state = State::Failed;
                        return InitiatorEvent::Failed {
                            reason: format!("relay offer failed: {e}"),
                        };
                    }
                }
            }
            let [initial_pull_code, completion_code] = codes;
            if let Some(wait) = rate_limit_wait {
                self.retry_not_before = Some(now.saturating_add(wait));
                self.state = State::Finalizing {
                    request,
                    proof,
                    sender_token,
                    initial_pull_code,
                    completion_code,
                };
                return InitiatorEvent::None;
            }
            let pull_code = initial_pull_code.unwrap_or_default();
            let comp_code = completion_code.unwrap_or_default();
            let finalized = Storage::open(&ctx.storage_path, ctx.storage_key.clone())
                .map_err(|error| DeviceLinkFinalizeError::SyncPayload(error.to_string()))
                .and_then(|storage| {
                    DeviceSyncOrchestrator::finalize_device_link_channel(
                        &storage,
                        &self.initiator,
                        &request,
                        &proof,
                        now,
                        pull_code,
                        comp_code,
                    )
                });
            let channel_out = match finalized {
                Ok(out) => out,
                Err(DeviceLinkFinalizeError::SnapshotTooLarge) => {
                    return self.refuse(
                        broker,
                        &sender_token,
                        DeviceLinkRefusalReason::SnapshotTooLarge,
                        "snapshot_too_large",
                    );
                }
                Err(error) => {
                    self.state = State::Failed;
                    return InitiatorEvent::Failed {
                        reason: error.to_string(),
                    };
                }
            };
            let ceremony = HostCeremonyContext {
                persistence: ctx,
                device_id: *channel_out.device_info.device_id(),
                identity_public_key: channel_out.identity_public_key,
                device_signing_public_key: channel_out.device_signing_public_key,
                qr_expires_at: self.initiator.qr().expires_at(),
                channel_deadline_unix: now.saturating_add(self.relay_timeout_secs),
                sender_token,
                released: false,
            };
            let channel = Box::new(HostChannelState::new(
                channel_out.prepared_parts,
                channel_out.device_info.device_name().to_string(),
                channel_out.device_info.device_number(),
                ceremony,
                BASE64.encode(&channel_out.encrypted_control_response),
            ));
            return self.advance_channel(broker, channel, now);
        }

        let (encrypted_response, _registry, device_info) =
            match self.initiator.confirm_link(&request, &proof, now) {
                Ok(triple) => triple,
                Err(error) => {
                    self.state = State::Failed;
                    return InitiatorEvent::Failed {
                        reason: format!("confirm_link: {error}"),
                    };
                }
            };
        let claim = PendingClaim::new(sender_token, BASE64.encode(&encrypted_response));
        self.send_legacy_response(
            broker,
            claim,
            device_info.device_name().to_string(),
            device_info.device_number(),
            now,
        )
    }

    fn send_legacy_response(
        &mut self,
        broker: &dyn DeviceLinkBroker,
        mut claim: PendingClaim,
        device_name: String,
        device_number: DeviceNumber,
        now: u64,
    ) -> InitiatorEvent {
        match classify_claim_result(
            broker.exchange_claim(&claim.code, &claim.payload_b64),
            claim.retried,
        ) {
            ClaimOutcome::Stored => {
                self.state = State::Completed;
                InitiatorEvent::Completed {
                    device_name,
                    device_number,
                }
            }
            ClaimOutcome::RateLimited(wait) => {
                self.retry_not_before = Some(now.saturating_add(wait));
                self.state = State::SendingLegacyResponse {
                    claim,
                    device_name,
                    device_number,
                };
                InitiatorEvent::None
            }
            ClaimOutcome::RetryAfterSend(reason) => {
                claim.retried = true;
                claim.attempts = claim.attempts.saturating_add(1);
                if claim.attempts > MAX_CLAIM_TRANSPORT_RETRIES {
                    self.state = State::Failed;
                    return InitiatorEvent::Failed {
                        reason: format!("send_response: {reason}"),
                    };
                }
                self.state = State::SendingLegacyResponse {
                    claim,
                    device_name,
                    device_number,
                };
                InitiatorEvent::None
            }
            ClaimOutcome::RetryBeforeSend(reason) => {
                claim.attempts = claim.attempts.saturating_add(1);
                if claim.attempts > MAX_CLAIM_TRANSPORT_RETRIES {
                    self.state = State::Failed;
                    return InitiatorEvent::Failed {
                        reason: format!("send_response: {reason}"),
                    };
                }
                self.state = State::SendingLegacyResponse {
                    claim,
                    device_name,
                    device_number,
                };
                InitiatorEvent::None
            }
            ClaimOutcome::Fatal(reason) => {
                self.state = State::Failed;
                InitiatorEvent::Failed {
                    reason: format!("send_response: {reason}"),
                }
            }
        }
    }

    fn advance_channel(
        &mut self,
        broker: &dyn DeviceLinkBroker,
        mut channel: Box<HostChannelState>,
        now: u64,
    ) -> InitiatorEvent {
        match channel.advance(
            broker,
            now,
            self.relay_timeout_secs,
            &mut self.retry_not_before,
            self.built_under,
        ) {
            HostChannelStep::Pending => {
                self.state = State::TransferringParts(channel);
                InitiatorEvent::None
            }
            HostChannelStep::Completed {
                device_name,
                device_number,
                burst,
            } => {
                self.pending_burst = burst.map(|b| *b);
                self.state = State::Completed;
                InitiatorEvent::Completed {
                    device_name,
                    device_number,
                }
            }
            HostChannelStep::Failed(reason) => {
                self.state = State::Failed;
                InitiatorEvent::Failed { reason }
            }
        }
    }
}

/// Decode the base64 `ClaimPayload` a responder deposited.
fn decode_claim(claim_b64: &str) -> Result<(Vec<u8>, String), String> {
    let bytes = BASE64
        .decode(claim_b64)
        .map_err(|e| format!("claim decode: {e}"))?;
    let claim: ClaimPayload =
        serde_json::from_slice(&bytes).map_err(|e| format!("claim parse: {e}"))?;
    Ok((claim.request, claim.response_code))
}

// INLINE_TEST_REQUIRED: state-machine unit tests drive the machine via
// the in-crate DeviceLinkBroker fake and decode pub(crate) ClaimPayload —
// neither is reachable from the tests/ integration crate.
#[cfg(test)]
#[path = "device_link_machine_tests.rs"]
mod tests;
