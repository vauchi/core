// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Joiner-side multi-part pulled snapshot channel helper for
//! [`super::device_link_responder_machine`] (vauchi/private#1528, Slices 9a & 9b).

use std::collections::VecDeque;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;

use vauchi_core::exchange::{
    DeviceLinkControlResponse, DeviceLinkResponse, ExchangeError, JoinerRefusalReason,
    LINK_PULL_WINDOW, LinkPullWindow, open_part, reassemble_snapshot, seal_pull_window,
};
use vauchi_core::network::NetworkError;
use vauchi_core::sync::DeviceSyncPayload;

use super::device_link_channel::{
    ClaimOutcome, MAX_CLAIM_TRANSPORT_RETRIES, PendingClaim, classify_claim_result,
};
use super::device_link_completion::JoinerCompletionHandle;
use super::device_link_relay::DeviceLinkBroker;

/// Result of one non-blocking joiner-side channel step.
pub(crate) enum JoinerChannelStep {
    Pending,
    Ready(Box<DeviceLinkResponse>, Option<Box<JoinerCompletionHandle>>),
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
    SendingRefuse {
        claim: PendingClaim,
        final_reason: String,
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
            JoinerChannelPhase::SendingRefuse {
                claim,
                final_reason,
            } => self.step_sending_refuse(broker, now, retry_not_before, claim, final_reason),
            JoinerChannelPhase::Done => JoinerChannelStep::Pending,
        }
    }

    /// Transitions into `SendingRefuse` (best-effort signed `Refuse` on
    /// `manifest.completion_code`) and immediately attempts one send, falling
    /// back to `Failed(final_reason)` if no completion handle exists.
    fn fail_with_refuse(
        &mut self,
        broker: &dyn DeviceLinkBroker,
        now: u64,
        retry_not_before: &mut Option<u64>,
        refusal: JoinerRefusalReason,
        final_reason: impl Into<String>,
    ) -> JoinerChannelStep {
        let final_reason = final_reason.into();
        let claim = self
            .control
            .as_ref()
            .and_then(JoinerCompletionHandle::from_control)
            .and_then(|h| h.seal_refuse_claim(refusal));
        match claim {
            Some(claim) => {
                self.step_sending_refuse(broker, now, retry_not_before, claim, final_reason)
            }
            None => JoinerChannelStep::Failed(final_reason),
        }
    }

    fn step_sending_refuse(
        &mut self,
        broker: &dyn DeviceLinkBroker,
        now: u64,
        retry_not_before: &mut Option<u64>,
        mut claim: PendingClaim,
        final_reason: String,
    ) -> JoinerChannelStep {
        match classify_claim_result(
            broker.exchange_claim(&claim.code, &claim.payload_b64),
            claim.retried,
        ) {
            ClaimOutcome::Stored | ClaimOutcome::Fatal(_) => {
                JoinerChannelStep::Failed(final_reason)
            }
            ClaimOutcome::RateLimited(wait) => {
                *retry_not_before = Some(now.saturating_add(wait));
                self.phase = JoinerChannelPhase::SendingRefuse {
                    claim,
                    final_reason,
                };
                JoinerChannelStep::Pending
            }
            ClaimOutcome::RetryAfterSend(_) => {
                claim.retried = true;
                claim.attempts = claim.attempts.saturating_add(1);
                if claim.attempts > MAX_CLAIM_TRANSPORT_RETRIES {
                    return JoinerChannelStep::Failed(final_reason);
                }
                self.phase = JoinerChannelPhase::SendingRefuse {
                    claim,
                    final_reason,
                };
                JoinerChannelStep::Pending
            }
            ClaimOutcome::RetryBeforeSend(_) => {
                claim.attempts = claim.attempts.saturating_add(1);
                if claim.attempts > MAX_CLAIM_TRANSPORT_RETRIES {
                    return JoinerChannelStep::Failed(final_reason);
                }
                self.phase = JoinerChannelPhase::SendingRefuse {
                    claim,
                    final_reason,
                };
                JoinerChannelStep::Pending
            }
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
            return self.fail_with_refuse(
                broker,
                now,
                retry_not_before,
                JoinerRefusalReason::PartCorruptOrMissing,
                "host_stopped",
            );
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
            return self.fail_with_refuse(
                broker,
                now,
                retry_not_before,
                JoinerRefusalReason::PartCorruptOrMissing,
                "host_stopped",
            );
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
                        return self.fail_with_refuse(
                            broker,
                            now,
                            retry_not_before,
                            JoinerRefusalReason::PartCorruptOrMissing,
                            "decrypt_error",
                        );
                    };
                    let Some(control) = self.control.as_ref() else {
                        return JoinerChannelStep::Failed("decrypt_error".to_string());
                    };
                    let (chunk, part_next_code) =
                        match open_part(control.manifest(), part_idx, &bytes) {
                            Ok(pair) => pair,
                            Err(e) => {
                                return self.fail_with_refuse(
                                    broker,
                                    now,
                                    retry_not_before,
                                    JoinerRefusalReason::PartCorruptOrMissing,
                                    map_channel_error(&e),
                                );
                            }
                        };
                    let Some(slot) = self.parts.get_mut(usize::from(part_idx)) else {
                        return self.fail_with_refuse(
                            broker,
                            now,
                            retry_not_before,
                            JoinerRefusalReason::PartCorruptOrMissing,
                            "decrypt_error",
                        );
                    };
                    *slot = Some(chunk);
                    if let Some(code) = part_next_code {
                        if next_pull_code.as_ref().is_some_and(|prev| prev != &code) {
                            return self.fail_with_refuse(
                                broker,
                                now,
                                retry_not_before,
                                JoinerRefusalReason::PartCorruptOrMissing,
                                "decrypt_error",
                            );
                        }
                        next_pull_code = Some(code);
                    }
                }
                Ok(None) if now >= self.deadline_unix => {
                    return self.fail_with_refuse(
                        broker,
                        now,
                        retry_not_before,
                        JoinerRefusalReason::PartCorruptOrMissing,
                        "host_stopped",
                    );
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
            self.finish_round(broker, now, retry_not_before, next_pull_code)
        } else {
            self.phase = JoinerChannelPhase::PollingParts {
                pending_offers,
                next_pull_code,
            };
            JoinerChannelStep::Pending
        }
    }

    fn finish_round(
        &mut self,
        broker: &dyn DeviceLinkBroker,
        now: u64,
        retry_not_before: &mut Option<u64>,
        next_pull_code: Option<String>,
    ) -> JoinerChannelStep {
        let Some(control) = self.control.as_ref() else {
            return JoinerChannelStep::Failed("decrypt_error".to_string());
        };
        if self.parts.iter().all(Option::is_some) {
            let collected: Vec<Vec<u8>> = self.parts.iter_mut().filter_map(Option::take).collect();
            let uncompressed = match reassemble_snapshot(control.manifest(), &collected) {
                Ok(bytes) => bytes,
                Err(e) => {
                    let refusal = match e {
                        ExchangeError::CryptoError => JoinerRefusalReason::DigestMismatch,
                        ExchangeError::SnapshotTooLarge => JoinerRefusalReason::PayloadRejected,
                        _ => JoinerRefusalReason::PartCorruptOrMissing,
                    };
                    return self.fail_with_refuse(
                        broker,
                        now,
                        retry_not_before,
                        refusal,
                        map_channel_error(&e),
                    );
                }
            };
            let Ok(payload) = DeviceSyncPayload::from_wire_bytes(&uncompressed) else {
                return self.fail_with_refuse(
                    broker,
                    now,
                    retry_not_before,
                    JoinerRefusalReason::PayloadRejected,
                    "decrypt_error",
                );
            };
            let Some(control) = self.control.take() else {
                return JoinerChannelStep::Failed("decrypt_error".to_string());
            };
            let handle = JoinerCompletionHandle::from_control(&control).map(Box::new);
            return JoinerChannelStep::Ready(
                Box::new(control.into_device_link_response(payload.to_json())),
                handle,
            );
        }

        let Some(pull_code) = next_pull_code else {
            return self.fail_with_refuse(
                broker,
                now,
                retry_not_before,
                JoinerRefusalReason::PartCorruptOrMissing,
                "decrypt_error",
            );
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
