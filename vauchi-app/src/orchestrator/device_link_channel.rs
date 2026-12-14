// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Multi-part pulled snapshot channel helpers for [`super::device_link_machine`]
//! and [`super::device_link_responder_machine`] (vauchi/private#1528, Slice 9a).
//!
//! Keeps both state machines flat, non-blocking (one broker step per `advance`),
//! resilient to lost `exchange_claim` answers (T62), and respectful of relay
//! `RateLimited` backoff (`retry_after_secs`).

use std::collections::VecDeque;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;

use vauchi_core::api::AuthSession;
use vauchi_core::exchange::{
    ExchangeError, LinkPullWindow, MAX_LINK_PARTS, PreparedSnapshotParts, open_pull_window,
};
use vauchi_core::identity::DeviceNumber;
use vauchi_core::network::NetworkError;

use super::device_link_burst::HostPictureBurst;
use super::device_link_completion::{CompletionPollResult, HostCeremonyContext};
pub(crate) use super::device_link_joiner_channel::{JoinerChannelState, JoinerChannelStep};
use super::device_link_relay::DeviceLinkBroker;

/// Maximum consecutive transport-error retries on a single `exchange_claim`.
pub(crate) const MAX_CLAIM_TRANSPORT_RETRIES: u8 = 4;

/// Upper bound on host-served pull rounds for one ceremony.
const MAX_PULL_ROUNDS: u32 = (MAX_LINK_PARTS as u32) * 2;

/// Outcome of classifying a single `exchange_claim` attempt.
pub(crate) enum ClaimOutcome {
    /// Stored on the broker (either `Ok` or idempotent duplicate after post-send retry).
    Stored,
    /// Broker rate-limited the call; pause for at least this many seconds.
    RateLimited(u64),
    /// Transient transport failure *after* connect (request may have been stored);
    /// next attempt marks `retried = true` so `AlreadyClaimed` counts as `Stored`.
    RetryAfterSend(String),
    /// Connection failed before transmission, or the relay's certificate was
    /// refused before any byte was written (nothing was stored on the broker);
    /// next attempt retries without treating `AlreadyClaimed` as `Stored`.
    RetryBeforeSend(String),
    /// Unrecoverable broker refusal or error.
    Fatal(String),
}

/// Pending `exchange_claim` with retry tracking for lost answers (T62).
pub(crate) struct PendingClaim {
    pub(crate) code: String,
    pub(crate) payload_b64: String,
    pub(crate) retried: bool,
    pub(crate) attempts: u8,
}

impl PendingClaim {
    pub(crate) fn new(code: String, payload_b64: String) -> Self {
        Self {
            code,
            payload_b64,
            retried: false,
            attempts: 0,
        }
    }
}

/// Classifies an `exchange_claim` result.
///
/// Only when `is_retry` is true (a prior attempt on this exact claim failed
/// *after* connecting via `SendFailed`/`ReceiveFailed`/`Timeout`, never
/// `ConnectionFailed`) does `already claimed` or an already-consumed code
/// count as [`ClaimOutcome::Stored`]: on the relay, `exchange_complete`
/// removes the slot as soon as the peer reads the stored claim, so a retry
/// racing behind the peer's read observes `invalid or expired code`.
pub(crate) fn classify_claim_result(
    result: Result<String, NetworkError>,
    is_retry: bool,
) -> ClaimOutcome {
    match result {
        Ok(_) => ClaimOutcome::Stored,
        Err(NetworkError::RateLimited { retry_after_secs }) => {
            ClaimOutcome::RateLimited(retry_after_secs.max(1))
        }
        Err(ref e) if is_retry && (is_already_claimed(e) || is_consumed_code(e)) => {
            ClaimOutcome::Stored
        }
        Err(ref e) if is_post_send_transport_error(e) => {
            ClaimOutcome::RetryAfterSend(e.to_string())
        }
        Err(NetworkError::ConnectionFailed(msg)) => ClaimOutcome::RetryBeforeSend(msg),
        Err(e @ NetworkError::RelayNotVerified) => ClaimOutcome::RetryBeforeSend(e.to_string()),
        Err(e) => ClaimOutcome::Fatal(e.to_string()),
    }
}

/// Classifies an `exchange_claim` result for joiner `Ack` submission
/// (Consult F3): ONLY explicit `Ok(_)` or `is_already_claimed` after a
/// post-send retry counts as `Stored`. An expired/consumed slot MUST NOT clear
/// `ack_owed` so subsequent own-device sync converges (T59).
pub(crate) fn classify_ack_claim_result(
    result: Result<String, NetworkError>,
    is_retry: bool,
) -> ClaimOutcome {
    match result {
        Ok(_) => ClaimOutcome::Stored,
        Err(NetworkError::RateLimited { retry_after_secs }) => {
            ClaimOutcome::RateLimited(retry_after_secs.max(1))
        }
        Err(ref e) if is_retry && is_already_claimed(e) => ClaimOutcome::Stored,
        Err(ref e) if is_post_send_transport_error(e) => {
            ClaimOutcome::RetryAfterSend(e.to_string())
        }
        Err(NetworkError::ConnectionFailed(msg)) => ClaimOutcome::RetryBeforeSend(msg),
        Err(e @ NetworkError::RelayNotVerified) => ClaimOutcome::RetryBeforeSend(e.to_string()),
        Err(e) => ClaimOutcome::Fatal(e.to_string()),
    }
}

fn is_already_claimed(err: &NetworkError) -> bool {
    match err {
        NetworkError::InvalidMessage(msg) | NetworkError::RelayRejected(msg) => {
            let lower = msg.to_ascii_lowercase();
            lower.contains("already claimed") || lower.contains("already_claimed")
        }
        _ => false,
    }
}

fn is_consumed_code(err: &NetworkError) -> bool {
    match err {
        NetworkError::InvalidMessage(msg) | NetworkError::RelayRejected(msg) => {
            let lower = msg.to_ascii_lowercase();
            lower.contains("invalid or expired code") || lower.contains("unknown rendezvous code")
        }
        _ => false,
    }
}

fn is_explicit_claim_rejection(err: &NetworkError) -> bool {
    match err {
        NetworkError::RelayRejected(_) => true,
        NetworkError::InvalidMessage(msg) => {
            let lower = msg.to_ascii_lowercase();
            lower.starts_with("exchange_claim failed:")
                || lower.contains("already claimed")
                || lower.contains("already_claimed")
                || lower.contains("invalid or expired code")
                || lower.contains("unknown rendezvous code")
        }
        _ => false,
    }
}

fn is_post_send_transport_error(err: &NetworkError) -> bool {
    match err {
        NetworkError::SendFailed(_) | NetworkError::ReceiveFailed(_) | NetworkError::Timeout => {
            true
        }
        // Any `InvalidMessage` that is NOT an explicit broker rejection (e.g.,
        // `"missing payload in response"` or OHTTP response decode failure)
        // occurs AFTER submission and proves no pre-send non-delivery (Review F2).
        NetworkError::InvalidMessage(_) => !is_explicit_claim_rejection(err),
        _ => false,
    }
}

/// Result of one non-blocking host-side channel step.
pub(crate) enum HostChannelStep {
    Pending,
    Completed {
        device_name: String,
        device_number: DeviceNumber,
        burst: Option<Box<HostPictureBurst>>,
    },
    Failed(String),
}

enum HostChannelPhase {
    SendingControl(PendingClaim),
    AwaitingPullWindow {
        pull_code: String,
        expected_round: u32,
    },
    OpeningNextPull {
        window: LinkPullWindow,
        next_round: u32,
    },
    ServingWindow {
        pending_claims: VecDeque<PendingClaim>,
        next_pull_code: Option<String>,
        next_round: u32,
    },
    AwaitingCompletion,
    /// Verified signed `Ack` received from the broker, awaiting durable SQLite
    /// activation retry after a transient lock/storage error (Review F3 / Redteam F2).
    PersistingAck {
        burst_offers: Vec<String>,
    },
    Done,
}

/// Host-side state for sending the control response, serving pulled parts,
/// and awaiting the joiner's signed `Ack` or `Refuse`.
pub(crate) struct HostChannelState {
    prepared_parts: PreparedSnapshotParts,
    served_parts: Vec<bool>,
    device_name: String,
    device_number: DeviceNumber,
    ceremony: HostCeremonyContext,
    phase: HostChannelPhase,
}

impl HostChannelState {
    pub(crate) fn new(
        prepared_parts: PreparedSnapshotParts,
        device_name: String,
        device_number: DeviceNumber,
        ceremony: HostCeremonyContext,
        control_response_b64: String,
    ) -> Self {
        let part_count = usize::from(prepared_parts.part_count());
        let response_channel_code = ceremony.sender_token.clone();
        Self {
            prepared_parts,
            served_parts: vec![false; part_count],
            device_name,
            device_number,
            ceremony,
            phase: HostChannelPhase::SendingControl(PendingClaim::new(
                response_channel_code,
                control_response_b64,
            )),
        }
    }

    /// If the control response has never been transmitted (`!released` and no
    /// post-send retry occurred), revokes the prepared device and returns its
    /// `sender_token` so the caller can send a `Cancelled` refusal.
    pub(crate) fn cancel_if_unreleased(&self, now: u64) -> Option<String> {
        let retried = matches!(
            &self.phase,
            HostChannelPhase::SendingControl(claim) if claim.retried
        );
        if !self.ceremony.released && !retried {
            if let Err(e) = self.ceremony.revoke(now) {
                tracing::warn!("device-link: failed to revoke ceremony: {e}");
            }
            return Some(self.ceremony.sender_token.clone());
        }
        None
    }

    pub(crate) fn advance(
        &mut self,
        broker: &dyn DeviceLinkBroker,
        now: u64,
        relay_timeout_secs: u64,
        retry_not_before: &mut Option<u64>,
        built_under: AuthSession,
    ) -> HostChannelStep {
        if retry_not_before.is_some_and(|t| now < t) {
            return HostChannelStep::Pending;
        }
        match std::mem::replace(&mut self.phase, HostChannelPhase::Done) {
            HostChannelPhase::SendingControl(claim) => {
                self.step_sending_control(broker, now, retry_not_before, claim)
            }
            HostChannelPhase::AwaitingPullWindow {
                pull_code,
                expected_round,
            } => self.step_awaiting_window(
                broker,
                now,
                relay_timeout_secs,
                retry_not_before,
                pull_code,
                expected_round,
                built_under,
            ),
            HostChannelPhase::OpeningNextPull { window, next_round } => self
                .step_opening_next_pull(
                    broker,
                    now,
                    relay_timeout_secs,
                    retry_not_before,
                    window,
                    next_round,
                ),
            HostChannelPhase::ServingWindow {
                pending_claims,
                next_pull_code,
                next_round,
            } => self.step_serving_window(
                broker,
                now,
                retry_not_before,
                pending_claims,
                next_pull_code,
                next_round,
            ),
            HostChannelPhase::AwaitingCompletion => {
                self.step_awaiting_completion(broker, now, retry_not_before, built_under)
            }
            HostChannelPhase::PersistingAck { burst_offers } => {
                self.step_persisting_ack(now, burst_offers, built_under)
            }
            HostChannelPhase::Done => HostChannelStep::Pending,
        }
    }

    fn step_sending_control(
        &mut self,
        broker: &dyn DeviceLinkBroker,
        now: u64,
        retry_not_before: &mut Option<u64>,
        mut claim: PendingClaim,
    ) -> HostChannelStep {
        // Pre-send QR expiry check (T47): if nothing has left the host yet and
        // the QR expired, revoke the Prepared device and fail qr_expired.
        if !claim.retried && !self.ceremony.released && now >= self.ceremony.qr_expires_at {
            if let Err(e) = self.ceremony.revoke(now) {
                tracing::warn!("device-link: failed to revoke ceremony: {e}");
            }
            return HostChannelStep::Failed("qr_expired".to_string());
        }
        // Fail closed if `Releasing` cannot be persisted before any byte leaves
        // the host so startup recovery can never revoke a released seed (Review F3).
        if !claim.retried
            && let Err(reason) = self.ceremony.mark_releasing(now)
        {
            return HostChannelStep::Failed(format!("ceremony_persist_failed: {reason}"));
        }
        match classify_claim_result(
            broker.exchange_claim(&claim.code, &claim.payload_b64),
            claim.retried,
        ) {
            ClaimOutcome::Stored => {
                self.ceremony.mark_released(false, now);
                self.enter_released_phase()
            }
            ClaimOutcome::RateLimited(wait) => {
                if !claim.retried {
                    self.ceremony.revert_to_prepared(now);
                }
                *retry_not_before = Some(now.saturating_add(wait));
                self.phase = HostChannelPhase::SendingControl(claim);
                HostChannelStep::Pending
            }
            ClaimOutcome::RetryAfterSend(_) => {
                claim.retried = true;
                claim.attempts = claim.attempts.saturating_add(1);
                if claim.attempts > MAX_CLAIM_TRANSPORT_RETRIES {
                    self.ceremony.mark_released(true, now);
                    return self.enter_released_phase();
                }
                self.phase = HostChannelPhase::SendingControl(claim);
                HostChannelStep::Pending
            }
            ClaimOutcome::RetryBeforeSend(_) => {
                if !claim.retried {
                    self.ceremony.revert_to_prepared(now);
                }
                claim.attempts = claim.attempts.saturating_add(1);
                if claim.attempts > MAX_CLAIM_TRANSPORT_RETRIES {
                    return self.on_control_refused_or_uncertain(claim.retried, now);
                }
                self.phase = HostChannelPhase::SendingControl(claim);
                HostChannelStep::Pending
            }
            ClaimOutcome::Fatal(_) => self.on_control_refused_or_uncertain(claim.retried, now),
        }
    }

    /// Consult F3: once any attempt hit a post-send failure (`retried == true`),
    /// NEVER revoke — transition to `Released { uncertain: true }` (T55).
    /// Only revoke when `retried == false` (proving nothing left — T56).
    fn on_control_refused_or_uncertain(&mut self, retried: bool, now: u64) -> HostChannelStep {
        if retried {
            self.ceremony.mark_released(true, now);
            self.enter_released_phase()
        } else {
            if let Err(e) = self.ceremony.revoke(now) {
                tracing::warn!("device-link: failed to revoke ceremony: {e}");
            }
            HostChannelStep::Failed("control_refused".to_string())
        }
    }

    fn enter_released_phase(&mut self) -> HostChannelStep {
        if self.prepared_parts.part_count() == 0 {
            self.phase = HostChannelPhase::AwaitingCompletion;
        } else {
            self.phase = HostChannelPhase::AwaitingPullWindow {
                pull_code: self.prepared_parts.manifest().initial_pull_code.clone(),
                expected_round: 0,
            };
        }
        HostChannelStep::Pending
    }

    fn step_awaiting_completion(
        &mut self,
        broker: &dyn DeviceLinkBroker,
        now: u64,
        retry_not_before: &mut Option<u64>,
        built_under: AuthSession,
    ) -> HostChannelStep {
        match self
            .ceremony
            .poll_completion(broker, self.prepared_parts.manifest(), now)
        {
            CompletionPollResult::Acknowledged { burst_offers } => {
                self.completed_with_burst(burst_offers, now, built_under)
            }
            CompletionPollResult::AckPersistFailed { burst_offers } => {
                self.on_ack_persist_failed(now, burst_offers)
            }
            CompletionPollResult::IgnoredRefusalAlreadyActive => {
                self.completed_with_burst(Vec::new(), now, built_under)
            }
            CompletionPollResult::RefusedAndRevoked
            | CompletionPollResult::RefusalPersistFailed => {
                HostChannelStep::Failed("joiner_refused".to_string())
            }
            CompletionPollResult::RateLimited(wait) => {
                *retry_not_before = Some(now.saturating_add(wait));
                self.phase = HostChannelPhase::AwaitingCompletion;
                HostChannelStep::Pending
            }
            CompletionPollResult::Pending | CompletionPollResult::TransportError => {
                if now >= self.ceremony.channel_deadline_unix {
                    HostChannelStep::Failed("joiner_unconfirmed".to_string())
                } else {
                    self.phase = HostChannelPhase::AwaitingCompletion;
                    HostChannelStep::Pending
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn step_awaiting_window(
        &mut self,
        broker: &dyn DeviceLinkBroker,
        now: u64,
        relay_timeout_secs: u64,
        retry_not_before: &mut Option<u64>,
        pull_code: String,
        expected_round: u32,
        built_under: AuthSession,
    ) -> HostChannelStep {
        if expected_round >= MAX_PULL_ROUNDS {
            return HostChannelStep::Failed("invalid_pull_window".to_string());
        }
        match broker.exchange_complete(&pull_code) {
            Ok(None) => {
                // Concurrently poll completion_code (Consult F4) so an early
                // joiner Refuse on round 0 terminates without waiting for timeout.
                match self
                    .ceremony
                    .poll_completion(broker, self.prepared_parts.manifest(), now)
                {
                    CompletionPollResult::Acknowledged { burst_offers } => {
                        return self.completed_with_burst(burst_offers, now, built_under);
                    }
                    CompletionPollResult::AckPersistFailed { burst_offers } => {
                        return self.on_ack_persist_failed(now, burst_offers);
                    }
                    CompletionPollResult::IgnoredRefusalAlreadyActive => {
                        return self.completed_with_burst(Vec::new(), now, built_under);
                    }
                    CompletionPollResult::RefusedAndRevoked
                    | CompletionPollResult::RefusalPersistFailed => {
                        return HostChannelStep::Failed("joiner_refused".to_string());
                    }
                    CompletionPollResult::RateLimited(wait) => {
                        *retry_not_before = Some(now.saturating_add(wait));
                    }
                    CompletionPollResult::Pending | CompletionPollResult::TransportError => {}
                }
                if now >= self.ceremony.channel_deadline_unix {
                    return HostChannelStep::Failed("joiner_unconfirmed".to_string());
                }
                self.phase = HostChannelPhase::AwaitingPullWindow {
                    pull_code,
                    expected_round,
                };
                HostChannelStep::Pending
            }
            Ok(Some(window_b64)) => {
                let Ok(bytes) = BASE64.decode(&window_b64) else {
                    return HostChannelStep::Failed("invalid_pull_window".to_string());
                };
                let Ok(window) =
                    open_pull_window(self.prepared_parts.manifest(), expected_round, &bytes)
                else {
                    return HostChannelStep::Failed("invalid_pull_window".to_string());
                };
                if has_duplicate_part_indices(&window) || !self.accept_window_parts(&window) {
                    return HostChannelStep::Failed("invalid_pull_window".to_string());
                }
                let next_round = expected_round.saturating_add(1);
                if window.is_final {
                    match self.build_part_claims(&window, None) {
                        Ok(pending_claims) => self.step_serving_window(
                            broker,
                            now,
                            retry_not_before,
                            pending_claims,
                            None,
                            next_round,
                        ),
                        Err(e) => HostChannelStep::Failed(format!("seal_part: {e}")),
                    }
                } else {
                    self.step_opening_next_pull(
                        broker,
                        now,
                        relay_timeout_secs,
                        retry_not_before,
                        window,
                        next_round,
                    )
                }
            }
            Err(NetworkError::RateLimited { retry_after_secs }) => {
                *retry_not_before = Some(now.saturating_add(retry_after_secs.max(1)));
                self.phase = HostChannelPhase::AwaitingPullWindow {
                    pull_code,
                    expected_round,
                };
                HostChannelStep::Pending
            }
            Err(e) => HostChannelStep::Failed(format!("relay poll failed: {e}")),
        }
    }

    /// Marks the requested parts as served; rejects `is_final = true` if any
    /// part of the snapshot has still not been requested (Review F7).
    fn accept_window_parts(&mut self, window: &LinkPullWindow) -> bool {
        for &(part_idx, _) in &window.slots {
            let Some(slot) = self.served_parts.get_mut(usize::from(part_idx)) else {
                return false;
            };
            *slot = true;
        }
        !window.is_final || self.served_parts.iter().all(|&served| served)
    }

    fn step_opening_next_pull(
        &mut self,
        broker: &dyn DeviceLinkBroker,
        now: u64,
        relay_timeout_secs: u64,
        retry_not_before: &mut Option<u64>,
        window: LinkPullWindow,
        next_round: u32,
    ) -> HostChannelStep {
        match broker.exchange_offer("", Some(relay_timeout_secs)) {
            Ok(next_pull_code) => match self.build_part_claims(&window, Some(&next_pull_code)) {
                Ok(pending_claims) => self.step_serving_window(
                    broker,
                    now,
                    retry_not_before,
                    pending_claims,
                    Some(next_pull_code),
                    next_round,
                ),
                Err(e) => HostChannelStep::Failed(format!("seal_part: {e}")),
            },
            Err(NetworkError::RateLimited { retry_after_secs }) => {
                *retry_not_before = Some(now.saturating_add(retry_after_secs.max(1)));
                self.phase = HostChannelPhase::OpeningNextPull { window, next_round };
                HostChannelStep::Pending
            }
            Err(e) => HostChannelStep::Failed(format!("relay offer failed: {e}")),
        }
    }

    fn step_serving_window(
        &mut self,
        broker: &dyn DeviceLinkBroker,
        now: u64,
        retry_not_before: &mut Option<u64>,
        mut pending_claims: VecDeque<PendingClaim>,
        next_pull_code: Option<String>,
        next_round: u32,
    ) -> HostChannelStep {
        while let Some(mut claim) = pending_claims.pop_front() {
            match classify_claim_result(
                broker.exchange_claim(&claim.code, &claim.payload_b64),
                claim.retried,
            ) {
                ClaimOutcome::Stored => {}
                ClaimOutcome::RateLimited(wait) => {
                    pending_claims.push_front(claim);
                    *retry_not_before = Some(now.saturating_add(wait));
                    self.phase = HostChannelPhase::ServingWindow {
                        pending_claims,
                        next_pull_code,
                        next_round,
                    };
                    return HostChannelStep::Pending;
                }
                ClaimOutcome::RetryAfterSend(reason) => {
                    claim.retried = true;
                    claim.attempts = claim.attempts.saturating_add(1);
                    if claim.attempts > MAX_CLAIM_TRANSPORT_RETRIES {
                        return HostChannelStep::Failed(format!("send_part: {reason}"));
                    }
                    pending_claims.push_front(claim);
                    self.phase = HostChannelPhase::ServingWindow {
                        pending_claims,
                        next_pull_code,
                        next_round,
                    };
                    return HostChannelStep::Pending;
                }
                ClaimOutcome::RetryBeforeSend(reason) => {
                    claim.attempts = claim.attempts.saturating_add(1);
                    if claim.attempts > MAX_CLAIM_TRANSPORT_RETRIES {
                        return HostChannelStep::Failed(format!("send_part: {reason}"));
                    }
                    pending_claims.push_front(claim);
                    self.phase = HostChannelPhase::ServingWindow {
                        pending_claims,
                        next_pull_code,
                        next_round,
                    };
                    return HostChannelStep::Pending;
                }
                ClaimOutcome::Fatal(reason) => {
                    return HostChannelStep::Failed(format!("send_part: {reason}"));
                }
            }
        }
        self.finish_window(next_pull_code, next_round)
    }

    fn finish_window(
        &mut self,
        next_pull_code: Option<String>,
        next_round: u32,
    ) -> HostChannelStep {
        match next_pull_code {
            Some(pull_code) => {
                self.phase = HostChannelPhase::AwaitingPullWindow {
                    pull_code,
                    expected_round: next_round,
                };
                HostChannelStep::Pending
            }
            None => {
                self.phase = HostChannelPhase::AwaitingCompletion;
                HostChannelStep::Pending
            }
        }
    }

    fn on_ack_persist_failed(&mut self, now: u64, burst_offers: Vec<String>) -> HostChannelStep {
        if now >= self.ceremony.channel_deadline_unix {
            HostChannelStep::Failed("ceremony_persist_failed".to_string())
        } else {
            self.phase = HostChannelPhase::PersistingAck { burst_offers };
            HostChannelStep::Pending
        }
    }

    fn step_persisting_ack(
        &mut self,
        now: u64,
        burst_offers: Vec<String>,
        built_under: AuthSession,
    ) -> HostChannelStep {
        match self.ceremony.acknowledge(now) {
            Ok(()) => self.completed_with_burst(burst_offers, now, built_under),
            Err(e) => {
                tracing::warn!("device-link: retrying ack activation failed: {e}");
                self.on_ack_persist_failed(now, burst_offers)
            }
        }
    }

    fn completed_with_burst(
        &self,
        burst_offers: Vec<String>,
        now: u64,
        built_under: AuthSession,
    ) -> HostChannelStep {
        let manifest = self.prepared_parts.manifest();
        let burst = if manifest.picture_count > 0 && !burst_offers.is_empty() {
            Some(Box::new(HostPictureBurst::new(
                manifest.clone(),
                self.ceremony.persistence.clone(),
                self.ceremony.device_id,
                built_under,
                burst_offers,
                now,
            )))
        } else {
            if manifest.picture_count > 0 {
                // Joiner sent v1 Ack without burst offers (or already active):
                // drain host owed pictures directly into the own-device stream.
                self.ceremony.drain_owed_pictures(now);
            }
            None
        };
        HostChannelStep::Completed {
            device_name: self.device_name.clone(),
            device_number: self.device_number,
            burst,
        }
    }

    fn build_part_claims(
        &self,
        window: &LinkPullWindow,
        next_pull_code: Option<&str>,
    ) -> Result<VecDeque<PendingClaim>, ExchangeError> {
        let mut claims = VecDeque::with_capacity(window.slots.len());
        for (part_index, offer_code) in &window.slots {
            let ciphertext = self.prepared_parts.seal_part(*part_index, next_pull_code)?;
            claims.push_back(PendingClaim::new(
                offer_code.clone(),
                BASE64.encode(ciphertext),
            ));
        }
        Ok(claims)
    }
}

fn has_duplicate_part_indices(window: &LinkPullWindow) -> bool {
    window.slots.iter().enumerate().any(|(i, (idx, _))| {
        window
            .slots
            .iter()
            .skip(i + 1)
            .any(|(other, _)| other == idx)
    })
}

// INLINE_TEST_REQUIRED: the claim classifiers are pub(crate); a refused
// relay certificate cannot reach them through a public path without a
// whole device-link session.
#[cfg(test)]
mod tests {
    use super::*;

    /// A refused relay certificate stops the handshake before the claim is
    /// written, so the claim is retried as one never sent (vauchi/private#896).
    // @internal
    #[test]
    fn a_relay_not_verified_claim_is_retried_as_never_sent() {
        let first = classify_claim_result(Err(NetworkError::RelayNotVerified), false);
        let after_a_send = classify_claim_result(Err(NetworkError::RelayNotVerified), true);
        let ack = classify_ack_claim_result(Err(NetworkError::RelayNotVerified), false);

        assert!(matches!(first, ClaimOutcome::RetryBeforeSend(_)));
        assert!(matches!(after_a_send, ClaimOutcome::RetryBeforeSend(_)));
        assert!(matches!(ack, ClaimOutcome::RetryBeforeSend(_)));
    }
}
