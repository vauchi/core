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

use vauchi_core::exchange::{
    DeviceLinkControlResponse, DeviceLinkResponse, ExchangeError, LINK_PULL_WINDOW, LinkPullWindow,
    MAX_LINK_PARTS, PreparedSnapshotParts, open_part, open_pull_window, reassemble_snapshot,
    seal_pull_window,
};
use vauchi_core::identity::DeviceNumber;
use vauchi_core::network::NetworkError;
use vauchi_core::sync::DeviceSyncPayload;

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
    /// Connection failed before transmission (nothing was stored on the broker);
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

fn is_post_send_transport_error(err: &NetworkError) -> bool {
    matches!(
        err,
        NetworkError::SendFailed(_) | NetworkError::ReceiveFailed(_) | NetworkError::Timeout
    )
}

/// Result of one non-blocking host-side channel step.
pub(crate) enum HostChannelStep {
    Pending,
    Completed {
        device_name: String,
        device_number: DeviceNumber,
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
    Done,
}

/// Host-side state for sending the control response and serving pulled parts.
pub(crate) struct HostChannelState {
    prepared_parts: PreparedSnapshotParts,
    served_parts: Vec<bool>,
    device_name: String,
    device_number: DeviceNumber,
    phase: HostChannelPhase,
}

impl HostChannelState {
    pub(crate) fn new(
        prepared_parts: PreparedSnapshotParts,
        device_name: String,
        device_number: DeviceNumber,
        response_channel_code: String,
        control_response_b64: String,
    ) -> Self {
        let part_count = usize::from(prepared_parts.part_count());
        Self {
            prepared_parts,
            served_parts: vec![false; part_count],
            device_name,
            device_number,
            phase: HostChannelPhase::SendingControl(PendingClaim::new(
                response_channel_code,
                control_response_b64,
            )),
        }
    }

    pub(crate) fn advance(
        &mut self,
        broker: &dyn DeviceLinkBroker,
        now: u64,
        relay_timeout_secs: u64,
        retry_not_before: &mut Option<u64>,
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
        match classify_claim_result(
            broker.exchange_claim(&claim.code, &claim.payload_b64),
            claim.retried,
        ) {
            ClaimOutcome::Stored => {
                if self.prepared_parts.part_count() == 0 {
                    return self.completed();
                }
                self.phase = HostChannelPhase::AwaitingPullWindow {
                    pull_code: self.prepared_parts.manifest().initial_pull_code.clone(),
                    expected_round: 0,
                };
                HostChannelStep::Pending
            }
            ClaimOutcome::RateLimited(wait) => {
                *retry_not_before = Some(now.saturating_add(wait));
                self.phase = HostChannelPhase::SendingControl(claim);
                HostChannelStep::Pending
            }
            ClaimOutcome::RetryAfterSend(reason) => {
                claim.retried = true;
                claim.attempts = claim.attempts.saturating_add(1);
                if claim.attempts > MAX_CLAIM_TRANSPORT_RETRIES {
                    return HostChannelStep::Failed(format!("send_response: {reason}"));
                }
                self.phase = HostChannelPhase::SendingControl(claim);
                HostChannelStep::Pending
            }
            ClaimOutcome::RetryBeforeSend(reason) => {
                claim.attempts = claim.attempts.saturating_add(1);
                if claim.attempts > MAX_CLAIM_TRANSPORT_RETRIES {
                    return HostChannelStep::Failed(format!("send_response: {reason}"));
                }
                self.phase = HostChannelPhase::SendingControl(claim);
                HostChannelStep::Pending
            }
            ClaimOutcome::Fatal(reason) => {
                HostChannelStep::Failed(format!("send_response: {reason}"))
            }
        }
    }

    fn step_awaiting_window(
        &mut self,
        broker: &dyn DeviceLinkBroker,
        now: u64,
        relay_timeout_secs: u64,
        retry_not_before: &mut Option<u64>,
        pull_code: String,
        expected_round: u32,
    ) -> HostChannelStep {
        if expected_round >= MAX_PULL_ROUNDS {
            return HostChannelStep::Failed("invalid_pull_window".to_string());
        }
        match broker.exchange_complete(&pull_code) {
            Ok(None) => {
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
            None => self.completed(),
        }
    }

    fn completed(&self) -> HostChannelStep {
        HostChannelStep::Completed {
            device_name: self.device_name.clone(),
            device_number: self.device_number,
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

/// Result of one non-blocking joiner-side channel step.
pub(crate) enum JoinerChannelStep {
    Pending,
    Ready(Box<DeviceLinkResponse>),
    Failed(String),
}

enum JoinerChannelPhase {
    OpeningOffers {
        pull_code: String,
        target_indices: Vec<u16>,
        opened: Vec<(u16, String)>,
        is_final: bool,
    },
    SendingWindow {
        claim: PendingClaim,
        pending_offers: Vec<(u16, String)>,
    },
    PollingParts {
        pending_offers: VecDeque<(u16, String)>,
        next_pull_code: Option<String>,
    },
    Done,
}

/// Joiner-side state for pulling, verifying, and reassembling snapshot parts.
pub(crate) struct JoinerChannelState {
    control: Option<DeviceLinkControlResponse>,
    deadline_unix: u64,
    parts: Vec<Option<Vec<u8>>>,
    next_part_to_request: u16,
    round: u32,
    phase: JoinerChannelPhase,
}

impl JoinerChannelState {
    pub(crate) fn new(control: DeviceLinkControlResponse, deadline_unix: u64) -> Self {
        let part_count = control.manifest().part_count;
        let initial_pull_code = control.manifest().initial_pull_code.clone();
        let end = part_count.min(LINK_PULL_WINDOW as u16);
        let target_indices: Vec<u16> = (0..end).collect();
        let is_final = end == part_count;
        Self {
            control: Some(control),
            deadline_unix,
            parts: vec![None; usize::from(part_count)],
            next_part_to_request: end,
            round: 0,
            phase: JoinerChannelPhase::OpeningOffers {
                pull_code: initial_pull_code,
                target_indices,
                opened: Vec::new(),
                is_final,
            },
        }
    }

    pub(crate) fn advance(
        &mut self,
        broker: &dyn DeviceLinkBroker,
        now: u64,
        relay_timeout_secs: u64,
        retry_not_before: &mut Option<u64>,
    ) -> JoinerChannelStep {
        if retry_not_before.is_some_and(|t| now < t) {
            return JoinerChannelStep::Pending;
        }
        match std::mem::replace(&mut self.phase, JoinerChannelPhase::Done) {
            JoinerChannelPhase::OpeningOffers {
                pull_code,
                target_indices,
                opened,
                is_final,
            } => self.step_opening_offers(
                broker,
                now,
                relay_timeout_secs,
                retry_not_before,
                pull_code,
                target_indices,
                opened,
                is_final,
            ),
            JoinerChannelPhase::SendingWindow {
                claim,
                pending_offers,
            } => self.step_sending_window(broker, now, retry_not_before, claim, pending_offers),
            JoinerChannelPhase::PollingParts {
                pending_offers,
                next_pull_code,
            } => self.step_polling_parts(
                broker,
                now,
                retry_not_before,
                pending_offers,
                next_pull_code,
            ),
            JoinerChannelPhase::Done => JoinerChannelStep::Pending,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn step_opening_offers(
        &mut self,
        broker: &dyn DeviceLinkBroker,
        now: u64,
        relay_timeout_secs: u64,
        retry_not_before: &mut Option<u64>,
        pull_code: String,
        target_indices: Vec<u16>,
        mut opened: Vec<(u16, String)>,
        is_final: bool,
    ) -> JoinerChannelStep {
        if now >= self.deadline_unix {
            return JoinerChannelStep::Failed("qr_expired".to_string());
        }
        while let Some(&part_idx) = target_indices.get(opened.len()) {
            match broker.exchange_offer("", Some(relay_timeout_secs)) {
                Ok(offer_code) => opened.push((part_idx, offer_code)),
                Err(NetworkError::RateLimited { retry_after_secs }) => {
                    *retry_not_before = Some(now.saturating_add(retry_after_secs.max(1)));
                    self.phase = JoinerChannelPhase::OpeningOffers {
                        pull_code,
                        target_indices,
                        opened,
                        is_final,
                    };
                    return JoinerChannelStep::Pending;
                }
                Err(_) => return JoinerChannelStep::Failed("relay_failed".to_string()),
            }
        }
        let Some(control) = self.control.as_ref() else {
            return JoinerChannelStep::Failed("decrypt_error".to_string());
        };
        let window = LinkPullWindow {
            round: self.round,
            slots: opened.clone(),
            is_final,
        };
        let Ok(sealed) = seal_pull_window(control.manifest(), &window) else {
            return JoinerChannelStep::Failed("decrypt_error".to_string());
        };
        self.step_sending_window(
            broker,
            now,
            retry_not_before,
            PendingClaim::new(pull_code, BASE64.encode(sealed)),
            opened,
        )
    }

    fn step_sending_window(
        &mut self,
        broker: &dyn DeviceLinkBroker,
        now: u64,
        retry_not_before: &mut Option<u64>,
        mut claim: PendingClaim,
        pending_offers: Vec<(u16, String)>,
    ) -> JoinerChannelStep {
        if now >= self.deadline_unix {
            return JoinerChannelStep::Failed("qr_expired".to_string());
        }
        match classify_claim_result(
            broker.exchange_claim(&claim.code, &claim.payload_b64),
            claim.retried,
        ) {
            ClaimOutcome::Stored => {
                self.phase = JoinerChannelPhase::PollingParts {
                    pending_offers: VecDeque::from(pending_offers),
                    next_pull_code: None,
                };
                JoinerChannelStep::Pending
            }
            ClaimOutcome::RateLimited(wait) => {
                *retry_not_before = Some(now.saturating_add(wait));
                self.phase = JoinerChannelPhase::SendingWindow {
                    claim,
                    pending_offers,
                };
                JoinerChannelStep::Pending
            }
            ClaimOutcome::RetryAfterSend(_) => {
                claim.retried = true;
                claim.attempts = claim.attempts.saturating_add(1);
                if claim.attempts > MAX_CLAIM_TRANSPORT_RETRIES {
                    return JoinerChannelStep::Failed("relay_failed".to_string());
                }
                self.phase = JoinerChannelPhase::SendingWindow {
                    claim,
                    pending_offers,
                };
                JoinerChannelStep::Pending
            }
            ClaimOutcome::RetryBeforeSend(_) => {
                claim.attempts = claim.attempts.saturating_add(1);
                if claim.attempts > MAX_CLAIM_TRANSPORT_RETRIES {
                    return JoinerChannelStep::Failed("relay_failed".to_string());
                }
                self.phase = JoinerChannelPhase::SendingWindow {
                    claim,
                    pending_offers,
                };
                JoinerChannelStep::Pending
            }
            ClaimOutcome::Fatal(_) => JoinerChannelStep::Failed("relay_failed".to_string()),
        }
    }

    fn step_polling_parts(
        &mut self,
        broker: &dyn DeviceLinkBroker,
        now: u64,
        retry_not_before: &mut Option<u64>,
        mut pending_offers: VecDeque<(u16, String)>,
        mut next_pull_code: Option<String>,
    ) -> JoinerChannelStep {
        let mut remaining_polls = pending_offers.len();
        while remaining_polls > 0 {
            remaining_polls -= 1;
            let Some((part_idx, offer_code)) = pending_offers.pop_front() else {
                break;
            };
            match broker.exchange_complete(&offer_code) {
                Ok(Some(part_b64)) => {
                    let Ok(bytes) = BASE64.decode(&part_b64) else {
                        return JoinerChannelStep::Failed("decrypt_error".to_string());
                    };
                    let Some(control) = self.control.as_ref() else {
                        return JoinerChannelStep::Failed("decrypt_error".to_string());
                    };
                    let (chunk, part_next_code) =
                        match open_part(control.manifest(), part_idx, &bytes) {
                            Ok(pair) => pair,
                            Err(e) => {
                                return JoinerChannelStep::Failed(
                                    map_channel_error(&e).to_string(),
                                );
                            }
                        };
                    let Some(slot) = self.parts.get_mut(usize::from(part_idx)) else {
                        return JoinerChannelStep::Failed("decrypt_error".to_string());
                    };
                    *slot = Some(chunk);
                    if let Some(code) = part_next_code {
                        if next_pull_code.as_ref().is_some_and(|prev| prev != &code) {
                            return JoinerChannelStep::Failed("decrypt_error".to_string());
                        }
                        next_pull_code = Some(code);
                    }
                }
                Ok(None) if now >= self.deadline_unix => {
                    return JoinerChannelStep::Failed("qr_expired".to_string());
                }
                Ok(None) => {
                    pending_offers.push_back((part_idx, offer_code));
                }
                Err(NetworkError::RateLimited { retry_after_secs }) => {
                    pending_offers.push_front((part_idx, offer_code));
                    *retry_not_before = Some(now.saturating_add(retry_after_secs.max(1)));
                    self.phase = JoinerChannelPhase::PollingParts {
                        pending_offers,
                        next_pull_code,
                    };
                    return JoinerChannelStep::Pending;
                }
                Err(_) => return JoinerChannelStep::Failed("relay_failed".to_string()),
            }
        }
        if pending_offers.is_empty() {
            self.finish_round(next_pull_code)
        } else {
            self.phase = JoinerChannelPhase::PollingParts {
                pending_offers,
                next_pull_code,
            };
            JoinerChannelStep::Pending
        }
    }

    fn finish_round(&mut self, next_pull_code: Option<String>) -> JoinerChannelStep {
        let Some(control) = self.control.as_ref() else {
            return JoinerChannelStep::Failed("decrypt_error".to_string());
        };
        if self.parts.iter().all(Option::is_some) {
            let collected: Vec<Vec<u8>> = self.parts.iter_mut().filter_map(Option::take).collect();
            let uncompressed = match reassemble_snapshot(control.manifest(), &collected) {
                Ok(bytes) => bytes,
                Err(e) => return JoinerChannelStep::Failed(map_channel_error(&e).to_string()),
            };
            let Ok(payload) = DeviceSyncPayload::from_wire_bytes(&uncompressed) else {
                return JoinerChannelStep::Failed("decrypt_error".to_string());
            };
            let Some(control) = self.control.take() else {
                return JoinerChannelStep::Failed("decrypt_error".to_string());
            };
            return JoinerChannelStep::Ready(Box::new(
                control.into_device_link_response(payload.to_json()),
            ));
        }

        let Some(pull_code) = next_pull_code else {
            return JoinerChannelStep::Failed("decrypt_error".to_string());
        };
        let part_count = control.manifest().part_count;
        let start = self.next_part_to_request;
        let end = start
            .saturating_add(LINK_PULL_WINDOW as u16)
            .min(part_count);
        if start >= end {
            return JoinerChannelStep::Failed("decrypt_error".to_string());
        }
        self.round = self.round.saturating_add(1);
        self.next_part_to_request = end;
        self.phase = JoinerChannelPhase::OpeningOffers {
            pull_code,
            target_indices: (start..end).collect(),
            opened: Vec::new(),
            is_final: end == part_count,
        };
        JoinerChannelStep::Pending
    }
}

fn map_channel_error(e: &ExchangeError) -> &'static str {
    match e {
        ExchangeError::SnapshotTooLarge => "snapshot_too_large",
        ExchangeError::InvalidQRFormat | ExchangeError::InvalidProtocolVersion => "invalid_qr",
        _ => "decrypt_error",
    }
}
