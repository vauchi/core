// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Device-link **responder** (join) state machine — M5 B3 Slice 2.
//!
//! The mirror of [`super::device_link_machine::DeviceLinkInitiatorMachine`]
//! for the *new* device that receives a [`DeviceLinkJoinInvitation`] to join
//! an existing identity. Poll-driven over the same [`DeviceLinkBroker`]
//! rendezvous seam so it can be advanced one non-blocking step at a time and
//! driven by a fake in tests (real crypto throughout — ADR-002, no mocking).
//!
//! Flow: `Scanning` → post the encrypted request on the broker (claim the
//! initiator's rendezvous code, deposit our request + a return-channel
//! `response_code`) → `AwaitingResponse` → poll the return channel until
//! the initiator posts the encrypted response → decrypt it into a
//! [`DeviceLinkResponse`] the caller adopts via
//! `Vauchi::adopt_device_link_response` (Slice 1).

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;

use vauchi_core::api::LinkAdoptOutcome;
use vauchi_core::exchange::{
    BURST_OFFER_TTL_SECS, DeviceLinkJoinInvitation, DeviceLinkQR, DeviceLinkRefusalReason,
    DeviceLinkResponder, DeviceLinkResponse, ExchangeError, JoinerRefusalReason, LINK_PULL_WINDOW,
    LinkSnapshotManifest,
};
use vauchi_core::network::NetworkError;

use super::device_link_burst::JoinerPictureBurst;
use super::device_link_channel::{
    ClaimOutcome, JoinerChannelState, JoinerChannelStep, MAX_CLAIM_TRANSPORT_RETRIES, PendingClaim,
    classify_ack_claim_result, classify_claim_result,
};
use super::device_link_completion::JoinerCompletionHandle;
use super::device_link_relay::{ClaimPayload, DeviceLinkBroker};

/// Errors that prevent the responder machine from starting.
#[derive(Debug, thiserror::Error)]
pub enum ResponderMachineError {
    /// The invitation URL could not be parsed.
    #[error("invalid invitation: {0}")]
    InvalidInvitation(#[from] vauchi_core::exchange::JoinInvitationError),
    /// The embedded QR data is expired or malformed.
    #[error("invalid QR: {0}")]
    InvalidQr(#[from] ExchangeError),
}

/// Observable phase of the responder machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResponderPhase {
    /// Constructed with an invitation; no relay I/O yet.
    Scanning,
    /// Request posted; polling the return channel for the response.
    AwaitingResponse,
    /// Response decrypted and ready to adopt.
    Completed,
    Failed,
    Cancelled,
}

/// What a transition produced. `DeviceLinkResponse` is deliberately not
/// `Clone` (it holds the master seed), so the response is retrieved via
/// [`DeviceLinkResponderMachine::take_response`] rather than carried here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResponderEvent {
    /// No observable change this step (e.g. response not yet posted).
    None,
    /// Request posted to the relay. `confirmation_code` matches the code
    /// the initiator shows, so the user can verify the two devices agree.
    RequestPosted { confirmation_code: String },
    /// The response is decrypted and ready — retrieve it with
    /// [`DeviceLinkResponderMachine::take_response`] and adopt it.
    ResponseReady,
    /// Signed `Ack` was accepted by the broker on `completion_code` (Slice 9b).
    AckSent,
    /// Adoption already committed locally, but `Ack` could not be delivered on
    /// `completion_code` (expired slot or retries exhausted); `ack_owed` stays
    /// set in storage and the UI should finish navigating home (Review F8).
    AckUnconfirmed,
    /// Terminal failure (stable reason ids: `qr_expired`, `host_no_response`,
    /// `host_stopped`, `decrypt_error`, the host's `user_denied`,
    /// `user_confirm_timeout`, `device_name_taken`, `cancelled`,
    /// `snapshot_too_large`, `invalid_qr`, `relay_failed`, `link_failed`).
    Failed { reason: String },
}

/// Internal state carrying the owned data each phase needs.
enum State {
    Scanning {
        qr: DeviceLinkQR,
        broker_code: String,
        device_name: String,
    },
    RetryingRequestClaim {
        responder: DeviceLinkResponder,
        claim: PendingClaim,
        response_code: String,
        confirmation_code: String,
        deadline_unix: u64,
    },
    AwaitingResponse {
        responder: DeviceLinkResponder,
        response_code: String,
        deadline_unix: u64,
    },
    PullingParts(Box<JoinerChannelState>),
    AwaitingAdoption(Option<Box<JoinerCompletionHandle>>),
    OpeningBurstOffers {
        handle: Box<JoinerCompletionHandle>,
        opened: Vec<String>,
        target_count: usize,
        deadline_unix: Option<u64>,
    },
    SendingCompletion {
        claim: PendingClaim,
        ack_mode: bool,
        failure_reason: Option<String>,
        burst_setup: Option<(LinkSnapshotManifest, Vec<String>)>,
        deadline_unix: Option<u64>,
    },
    Completed,
    Failed,
    Cancelled,
}

/// Deterministic, poll-driven device-link responder.
pub struct DeviceLinkResponderMachine {
    state: State,
    relay_timeout_secs: u64,
    retry_not_before: Option<u64>,
    response: Option<DeviceLinkResponse>,
    pending_burst: Option<JoinerPictureBurst>,
}

impl DeviceLinkResponderMachine {
    /// Construct in `Scanning` from a parsed or received
    /// [`DeviceLinkJoinInvitation`]. **No relay I/O** — the request is
    /// posted on the first [`advance`](Self::advance).
    pub fn new(
        invitation: DeviceLinkJoinInvitation,
        device_name: String,
        relay_timeout_secs: u64,
    ) -> Result<Self, ResponderMachineError> {
        let qr = DeviceLinkQR::from_data_string(&invitation.qr_data)?;
        Ok(Self {
            state: State::Scanning {
                qr,
                broker_code: invitation.broker_code,
                device_name,
            },
            relay_timeout_secs,
            retry_not_before: None,
            response: None,
            pending_burst: None,
        })
    }

    /// Takes the post-Ack picture burst state machine created on `AckSent`
    /// (Slice 9e, T67), if the snapshot referenced any deferred pictures.
    pub fn take_picture_burst(&mut self) -> Option<JoinerPictureBurst> {
        self.pending_burst.take()
    }

    /// Current observable phase.
    pub fn phase(&self) -> ResponderPhase {
        match &self.state {
            State::Scanning { .. } | State::RetryingRequestClaim { .. } => ResponderPhase::Scanning,
            State::AwaitingResponse { .. }
            | State::PullingParts(_)
            | State::AwaitingAdoption(_)
            | State::OpeningBurstOffers { .. }
            | State::SendingCompletion { .. } => ResponderPhase::AwaitingResponse,
            State::Completed => ResponderPhase::Completed,
            State::Failed => ResponderPhase::Failed,
            State::Cancelled => ResponderPhase::Cancelled,
        }
    }

    /// One non-blocking relay step. In `Scanning`: build + post the
    /// request → `RequestPosted`. In `AwaitingResponse`: poll the return
    /// channel once → `ResponseReady`, `None` (not yet), or
    /// `Failed("qr_expired")` once `now >= deadline`.
    pub fn advance(&mut self, broker: &dyn DeviceLinkBroker, now: u64) -> ResponderEvent {
        if !matches!(
            self.state,
            State::Completed | State::Failed | State::Cancelled
        ) && self.retry_not_before.is_some_and(|t| now < t)
        {
            return ResponderEvent::None;
        }
        // `State::Failed` is a transient placeholder; every arm reassigns
        // `self.state` before returning.
        match std::mem::replace(&mut self.state, State::Failed) {
            State::Scanning {
                qr,
                broker_code,
                device_name,
            } => self.post_request(broker, qr, broker_code, device_name, now),
            State::RetryingRequestClaim {
                responder,
                claim,
                response_code,
                confirmation_code,
                deadline_unix,
            } => self.submit_request_claim(
                broker,
                responder,
                claim,
                response_code,
                confirmation_code,
                deadline_unix,
                now,
            ),
            State::AwaitingResponse {
                responder,
                response_code,
                deadline_unix,
            } => {
                // Poll before giving up: the host saves the new device
                // before it sends the seed, so a seed sent in time must be
                // read even if it is first polled after the deadline
                // (vauchi/private#808).
                match broker.exchange_complete(&response_code) {
                    Ok(Some(response_b64)) => self.on_response(responder, &response_b64, now),
                    Ok(None) if now >= deadline_unix => {
                        self.state = State::Failed;
                        ResponderEvent::Failed {
                            reason: "host_no_response".to_string(),
                        }
                    }
                    Ok(None) => {
                        self.state = State::AwaitingResponse {
                            responder,
                            response_code,
                            deadline_unix,
                        };
                        ResponderEvent::None
                    }
                    Err(NetworkError::RateLimited { retry_after_secs }) => {
                        self.retry_not_before = Some(now.saturating_add(retry_after_secs.max(1)));
                        self.state = State::AwaitingResponse {
                            responder,
                            response_code,
                            deadline_unix,
                        };
                        ResponderEvent::None
                    }
                    Err(_) => {
                        self.state = State::Failed;
                        ResponderEvent::Failed {
                            reason: "relay_failed".to_string(),
                        }
                    }
                }
            }
            State::PullingParts(mut channel) => match channel.advance(
                broker,
                now,
                self.relay_timeout_secs,
                &mut self.retry_not_before,
            ) {
                JoinerChannelStep::Pending => {
                    self.state = State::PullingParts(channel);
                    ResponderEvent::None
                }
                JoinerChannelStep::Ready(response, handle) => {
                    self.response = Some(*response);
                    self.state = match handle {
                        Some(h) => State::AwaitingAdoption(Some(h)),
                        None => State::Completed,
                    };
                    ResponderEvent::ResponseReady
                }
                JoinerChannelStep::Failed(reason) => {
                    self.state = State::Failed;
                    ResponderEvent::Failed { reason }
                }
            },
            State::AwaitingAdoption(handle) => {
                self.state = State::AwaitingAdoption(handle);
                ResponderEvent::None
            }
            State::OpeningBurstOffers {
                handle,
                opened,
                target_count,
                deadline_unix,
            } => self.step_opening_burst_offers(
                broker,
                now,
                handle,
                opened,
                target_count,
                deadline_unix,
            ),
            State::SendingCompletion {
                claim,
                ack_mode,
                failure_reason,
                burst_setup,
                deadline_unix,
            } => self.step_sending_completion(
                broker,
                now,
                claim,
                ack_mode,
                failure_reason,
                burst_setup,
                deadline_unix,
            ),
            terminal => {
                self.state = terminal;
                ResponderEvent::None
            }
        }
    }

    /// Build the encrypted request, deposit it on the broker under the
    /// initiator's rendezvous code with a fresh return-channel code, and
    /// move to `AwaitingResponse`.
    fn post_request(
        &mut self,
        broker: &dyn DeviceLinkBroker,
        qr: DeviceLinkQR,
        broker_code: String,
        device_name: String,
        now: u64,
    ) -> ResponderEvent {
        // Check QR expiry before touching the broker so expired QRs never
        // make network calls.
        let qr_expires_at = qr.expires_at();
        if qr.is_expired(now) {
            return self.fail(&ExchangeError::TokenExpired);
        }
        let response_code = match broker.exchange_offer("", Some(self.relay_timeout_secs)) {
            Ok(code) => code,
            Err(NetworkError::RateLimited { retry_after_secs }) => {
                self.retry_not_before = Some(now.saturating_add(retry_after_secs.max(1)));
                self.state = State::Scanning {
                    qr,
                    broker_code,
                    device_name,
                };
                return ResponderEvent::None;
            }
            Err(_) => {
                self.state = State::Failed;
                return ResponderEvent::Failed {
                    reason: "relay_failed".to_string(),
                };
            }
        };
        let mut responder = match DeviceLinkResponder::from_qr(qr, device_name, now) {
            Ok(r) => r,
            Err(e) => return self.fail(&e),
        };
        let request = match responder.create_request(now) {
            Ok(r) => r,
            Err(e) => return self.fail(&e),
        };
        let confirmation_code = match responder.compute_confirmation_code() {
            Ok(c) => c,
            Err(e) => return self.fail(&e),
        };

        let claim = ClaimPayload {
            request,
            response_code: response_code.clone(),
        };
        let claim_b64 =
            BASE64.encode(serde_json::to_vec(&claim).expect("ClaimPayload always serializes"));
        let deadline_unix = now
            .saturating_add(self.relay_timeout_secs)
            .min(qr_expires_at);
        self.submit_request_claim(
            broker,
            responder,
            PendingClaim::new(broker_code, claim_b64),
            response_code,
            confirmation_code,
            deadline_unix,
            now,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn submit_request_claim(
        &mut self,
        broker: &dyn DeviceLinkBroker,
        responder: DeviceLinkResponder,
        mut claim: PendingClaim,
        response_code: String,
        confirmation_code: String,
        deadline_unix: u64,
        now: u64,
    ) -> ResponderEvent {
        if now >= deadline_unix {
            self.state = State::Failed;
            let reason = if claim.retried {
                "host_no_response"
            } else {
                "qr_expired"
            };
            return ResponderEvent::Failed {
                reason: reason.to_string(),
            };
        }
        match classify_claim_result(
            broker.exchange_claim(&claim.code, &claim.payload_b64),
            claim.retried,
        ) {
            ClaimOutcome::Stored => {
                self.state = State::AwaitingResponse {
                    responder,
                    response_code,
                    deadline_unix,
                };
                ResponderEvent::RequestPosted { confirmation_code }
            }
            ClaimOutcome::RateLimited(wait) => {
                self.retry_not_before = Some(now.saturating_add(wait));
                self.state = State::RetryingRequestClaim {
                    responder,
                    claim,
                    response_code,
                    confirmation_code,
                    deadline_unix,
                };
                ResponderEvent::None
            }
            ClaimOutcome::RetryAfterSend(_) => {
                claim.retried = true;
                claim.attempts = claim.attempts.saturating_add(1);
                if claim.attempts > MAX_CLAIM_TRANSPORT_RETRIES {
                    self.state = State::Failed;
                    return ResponderEvent::Failed {
                        reason: "relay_failed".to_string(),
                    };
                }
                self.state = State::RetryingRequestClaim {
                    responder,
                    claim,
                    response_code,
                    confirmation_code,
                    deadline_unix,
                };
                ResponderEvent::None
            }
            ClaimOutcome::RetryBeforeSend(_) => {
                claim.attempts = claim.attempts.saturating_add(1);
                if claim.attempts > MAX_CLAIM_TRANSPORT_RETRIES {
                    self.state = State::Failed;
                    return ResponderEvent::Failed {
                        reason: "relay_failed".to_string(),
                    };
                }
                self.state = State::RetryingRequestClaim {
                    responder,
                    claim,
                    response_code,
                    confirmation_code,
                    deadline_unix,
                };
                ResponderEvent::None
            }
            ClaimOutcome::Fatal(_) => {
                self.state = State::Failed;
                ResponderEvent::Failed {
                    reason: "relay_failed".to_string(),
                }
            }
        }
    }

    /// Decrypt the initiator's response into a `DeviceLinkResponse` (or start
    /// pulling multi-part snapshot chunks), or decrypt its refusal into the
    /// reason it gave.
    fn on_response(
        &mut self,
        responder: DeviceLinkResponder,
        response_b64: &str,
        now: u64,
    ) -> ResponderEvent {
        let bytes = match BASE64.decode(response_b64) {
            Ok(b) => b,
            Err(_) => {
                self.state = State::Failed;
                return ResponderEvent::Failed {
                    reason: "decrypt_error".to_string(),
                };
            }
        };
        match responder.process_control_response(&bytes) {
            Ok(control) => {
                if control.manifest().part_count == 0 {
                    let handle = JoinerCompletionHandle::from_control(&control).map(Box::new);
                    self.response = Some(control.into_device_link_response(String::new()));
                    self.state = match handle {
                        Some(h) => State::AwaitingAdoption(Some(h)),
                        None => State::Completed,
                    };
                    return ResponderEvent::ResponseReady;
                }
                // Once a valid control response arrived, the host already
                // verified the QR and opened fresh channel slots with
                // `relay_timeout_secs`; match its channel transfer budget so a
                // healthy transfer near QR expiry never aborts (Review F7).
                let channel_deadline = now.saturating_add(self.relay_timeout_secs);
                self.state = State::PullingParts(Box::new(JoinerChannelState::new(
                    control,
                    channel_deadline,
                )));
                return ResponderEvent::None;
            }
            Err(e) if !matches!(e, ExchangeError::CryptoError) => {
                return self.fail(&e);
            }
            Err(_) => {}
        }
        match responder.process_response(&bytes) {
            Ok(response) => {
                self.response = Some(response);
                self.state = State::Completed;
                ResponderEvent::ResponseReady
            }
            Err(e) => match responder.process_refusal(&bytes) {
                Ok(reason) => {
                    self.state = State::Failed;
                    ResponderEvent::Failed {
                        reason: refusal_reason_id(reason).to_string(),
                    }
                }
                Err(_) => self.fail(&e),
            },
        }
    }

    /// Navigation left the join screen. Absorbing.
    pub fn cancel(&mut self) -> ResponderEvent {
        self.state = State::Cancelled;
        ResponderEvent::None
    }

    /// Take the decrypted response once [`ResponderEvent::ResponseReady`]
    /// has been observed, for `Vauchi::adopt_device_link_response`.
    pub fn take_response(&mut self) -> Option<DeviceLinkResponse> {
        self.response.take()
    }

    /// Snapshot SHA-256 bound to the pending adoption, if a completion channel
    /// is active (Slice 9b).
    pub fn pending_snapshot_sha256(&self) -> Option<[u8; 32]> {
        match &self.state {
            State::AwaitingAdoption(Some(h)) => Some(h.snapshot_sha256()),
            _ => None,
        }
    }

    /// Whether a signed completion channel (`Ack`/`Refuse`) is awaiting the
    /// caller's adoption result.
    pub fn has_completion_channel(&self) -> bool {
        matches!(self.state, State::AwaitingAdoption(Some(_)))
    }

    /// Reports that adoption committed locally so the machine sends a signed
    /// `Ack` on `completion_code` (or completes silently without refusing when
    /// a different snapshot was already committed per Consult F6).
    pub fn confirm_adopted(&mut self, outcome: LinkAdoptOutcome) {
        let handle = match std::mem::replace(&mut self.state, State::Completed) {
            State::AwaitingAdoption(h) => h,
            other => {
                self.state = other;
                return;
            }
        };
        let Some(handle) = handle else {
            return;
        };
        match outcome {
            LinkAdoptOutcome::Adopted | LinkAdoptOutcome::AlreadyAdoptedSameSnapshot => {
                if handle.picture_count() > 0 {
                    self.state = State::OpeningBurstOffers {
                        handle,
                        opened: Vec::with_capacity(LINK_PULL_WINDOW),
                        target_count: LINK_PULL_WINDOW,
                        deadline_unix: None,
                    };
                } else if let Some(claim) = handle.seal_ack_claim() {
                    self.state = State::SendingCompletion {
                        claim,
                        ack_mode: true,
                        failure_reason: None,
                        burst_setup: None,
                        deadline_unix: None,
                    };
                }
            }
            LinkAdoptOutcome::AlreadyAdoptedDifferentSnapshot { .. } => {
                // Consult F6: never sign Ack for an unapplied snapshot, and
                // never send Refuse for an already-adopted device.
                self.state = State::Completed;
            }
        }
    }

    fn step_opening_burst_offers(
        &mut self,
        broker: &dyn DeviceLinkBroker,
        now: u64,
        handle: Box<JoinerCompletionHandle>,
        mut opened: Vec<String>,
        target_count: usize,
        deadline_unix: Option<u64>,
    ) -> ResponderEvent {
        let deadline = deadline_unix.unwrap_or_else(|| now.saturating_add(self.relay_timeout_secs));
        if now >= deadline {
            // Persistent rate limiting or stall while opening burst offers:
            // fall back cleanly to plain v1 Ack or unconfirmed completion (Kimi F4).
            return self.finish_completion_unconfirmed(true, None);
        }
        if opened.len() < target_count {
            match broker.exchange_offer("", Some(BURST_OFFER_TTL_SECS)) {
                Ok(code) => {
                    opened.push(code);
                    if opened.len() < target_count {
                        self.state = State::OpeningBurstOffers {
                            handle,
                            opened,
                            target_count,
                            deadline_unix: Some(deadline),
                        };
                        return ResponderEvent::None;
                    }
                }
                Err(NetworkError::RateLimited { retry_after_secs }) => {
                    self.retry_not_before = Some(now.saturating_add(retry_after_secs.max(1)));
                    self.state = State::OpeningBurstOffers {
                        handle,
                        opened,
                        target_count,
                        deadline_unix: Some(deadline),
                    };
                    return ResponderEvent::None;
                }
                Err(_) => {
                    // Best-effort burst: if opening offers fails, fall back
                    // cleanly to plain v1 Ack on the next tick so the link still
                    // completes and pictures flow over the own-device stream.
                    if let Some(claim) = handle.seal_ack_claim() {
                        self.state = State::SendingCompletion {
                            claim,
                            ack_mode: true,
                            failure_reason: None,
                            burst_setup: None,
                            deadline_unix: Some(deadline),
                        };
                        return ResponderEvent::None;
                    }
                    return self.finish_completion_unconfirmed(true, None);
                }
            }
        }
        let manifest = handle.manifest().clone();
        if let Some(claim) = handle.seal_ack_with_burst_claim(&opened) {
            self.state = State::SendingCompletion {
                claim,
                ack_mode: true,
                failure_reason: None,
                burst_setup: Some((manifest, opened)),
                deadline_unix: Some(deadline),
            };
            ResponderEvent::None
        } else if let Some(claim) = handle.seal_ack_claim() {
            self.state = State::SendingCompletion {
                claim,
                ack_mode: true,
                failure_reason: None,
                burst_setup: None,
                deadline_unix: Some(deadline),
            };
            ResponderEvent::None
        } else {
            self.finish_completion_unconfirmed(true, None)
        }
    }

    /// Reports that local adoption failed so the machine sends a signed
    /// `Refuse` (`AnotherIdentityPresent` or `PayloadRejected`) on
    /// `completion_code`.
    pub fn report_adopt_failed(&mut self, another_identity: bool, reason: String) {
        let handle = match std::mem::replace(&mut self.state, State::Failed) {
            State::AwaitingAdoption(h) => h,
            other => {
                self.state = other;
                return;
            }
        };
        let refusal = if another_identity {
            JoinerRefusalReason::AnotherIdentityPresent
        } else {
            JoinerRefusalReason::PayloadRejected
        };
        if let Some(claim) = handle.and_then(|h| h.seal_refuse_claim(refusal)) {
            self.state = State::SendingCompletion {
                claim,
                ack_mode: false,
                failure_reason: Some(reason),
                burst_setup: None,
                deadline_unix: None,
            };
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn step_sending_completion(
        &mut self,
        broker: &dyn DeviceLinkBroker,
        now: u64,
        mut claim: PendingClaim,
        ack_mode: bool,
        failure_reason: Option<String>,
        burst_setup: Option<(LinkSnapshotManifest, Vec<String>)>,
        deadline_unix: Option<u64>,
    ) -> ResponderEvent {
        let deadline = deadline_unix.unwrap_or_else(|| now.saturating_add(self.relay_timeout_secs));
        if now >= deadline {
            return self.finish_completion_unconfirmed(ack_mode, failure_reason);
        }
        let res = broker.exchange_claim(&claim.code, &claim.payload_b64);
        let outcome = if ack_mode {
            classify_ack_claim_result(res, claim.retried)
        } else {
            classify_claim_result(res, claim.retried)
        };
        match outcome {
            ClaimOutcome::Stored => {
                if ack_mode {
                    if let Some((manifest, offers)) = burst_setup
                        && !offers.is_empty()
                    {
                        self.pending_burst = Some(JoinerPictureBurst::new(manifest, offers, now));
                    }
                    self.state = State::Completed;
                    ResponderEvent::AckSent
                } else {
                    self.state = State::Failed;
                    ResponderEvent::Failed {
                        reason: failure_reason.unwrap_or_else(|| "link_failed".to_string()),
                    }
                }
            }
            ClaimOutcome::RateLimited(wait) => {
                let next_try = now.saturating_add(wait);
                if next_try >= deadline {
                    return self.finish_completion_unconfirmed(ack_mode, failure_reason);
                }
                self.retry_not_before = Some(next_try);
                self.state = State::SendingCompletion {
                    claim,
                    ack_mode,
                    failure_reason,
                    burst_setup,
                    deadline_unix: Some(deadline),
                };
                ResponderEvent::None
            }
            ClaimOutcome::RetryAfterSend(_) => {
                claim.retried = true;
                claim.attempts = claim.attempts.saturating_add(1);
                if claim.attempts > MAX_CLAIM_TRANSPORT_RETRIES {
                    return self.finish_completion_unconfirmed(ack_mode, failure_reason);
                }
                self.state = State::SendingCompletion {
                    claim,
                    ack_mode,
                    failure_reason,
                    burst_setup,
                    deadline_unix: Some(deadline),
                };
                ResponderEvent::None
            }
            ClaimOutcome::RetryBeforeSend(_) => {
                claim.attempts = claim.attempts.saturating_add(1);
                if claim.attempts > MAX_CLAIM_TRANSPORT_RETRIES {
                    return self.finish_completion_unconfirmed(ack_mode, failure_reason);
                }
                self.state = State::SendingCompletion {
                    claim,
                    ack_mode,
                    failure_reason,
                    burst_setup,
                    deadline_unix: Some(deadline),
                };
                ResponderEvent::None
            }
            ClaimOutcome::Fatal(_) => self.finish_completion_unconfirmed(ack_mode, failure_reason),
        }
    }

    fn finish_completion_unconfirmed(
        &mut self,
        ack_mode: bool,
        failure_reason: Option<String>,
    ) -> ResponderEvent {
        if ack_mode {
            // Tablet already committed adoption; leave `ack_owed = true` in DB
            // so own-device sync activates it on the host (T59, Consult F3) and
            // emit `AckUnconfirmed` so AppEngine finishes navigating home (Review F8).
            self.state = State::Completed;
            ResponderEvent::AckUnconfirmed
        } else {
            self.state = State::Failed;
            ResponderEvent::Failed {
                reason: failure_reason.unwrap_or_else(|| "link_failed".to_string()),
            }
        }
    }

    /// Move to `Failed` and map the crypto error to a stable reason id
    /// (the join engine renders these via a `failure_detail` map, Slice 3).
    fn fail(&mut self, e: &ExchangeError) -> ResponderEvent {
        self.state = State::Failed;
        ResponderEvent::Failed {
            reason: failure_reason(e).to_string(),
        }
    }
}

/// The host's stated reason, as the same stable id the host's own screen
/// uses for it.
fn refusal_reason_id(reason: DeviceLinkRefusalReason) -> &'static str {
    match reason {
        DeviceLinkRefusalReason::Declined => "user_denied",
        DeviceLinkRefusalReason::ConfirmationTimedOut => "user_confirm_timeout",
        DeviceLinkRefusalReason::DeviceNameTaken => "device_name_taken",
        DeviceLinkRefusalReason::Cancelled => "cancelled",
        DeviceLinkRefusalReason::SnapshotTooLarge => "snapshot_too_large",
    }
}

/// Map an `ExchangeError` to a stable, user-agnostic failure id. Never
/// leaks the raw error text — the join engine maps these to sentences.
fn failure_reason(e: &ExchangeError) -> &'static str {
    match e {
        ExchangeError::TokenExpired
        | ExchangeError::QRExpired
        | ExchangeError::DeviceLinkQRExpired => "qr_expired",
        ExchangeError::SnapshotTooLarge => "snapshot_too_large",
        ExchangeError::InvalidSignature
        | ExchangeError::CryptoError
        | ExchangeError::SerializationFailed
        | ExchangeError::KeyAgreementFailed(_) => "decrypt_error",
        ExchangeError::InvalidQRFormat | ExchangeError::InvalidProtocolVersion => "invalid_qr",
        _ => "link_failed",
    }
}

// INLINE_TEST_REQUIRED: the machine is driven via the in-crate
// DeviceLinkBroker fakes and constructs the pub(crate) ClaimPayload —
// neither is reachable from the tests/ integration crate.
#[cfg(test)]
#[path = "device_link_responder_machine_tests.rs"]
mod tests;
