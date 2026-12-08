// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Post-Ack picture burst over the existing device-link broker channel
//! (vauchi/private#1486 / #1528, Slice 9e, T67, Consult F1–F6).
//!
//! Runs strictly AFTER the signed `Ack` (so the link screen already reports
//! "Linked" and navigates home immediately). Each `advance` performs at most
//! one non-blocking broker call, keeps peak live broker slots `<= 3` (`<= 4`),
//! terminates without draining on duress unlock (T54), and drains any
//! undelivered host debt into per-device `PictureDelivered` stream items on
//! normal-mode exit or failure.

use std::collections::VecDeque;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;

use vauchi_core::Vauchi;
use vauchi_core::api::{AuthMode, AuthSession, DeviceSyncOrchestrator};
use vauchi_core::exchange::{
    BURST_OFFER_TTL_SECS, BurstPictureItem, LINK_PULL_WINDOW, LinkBurstPullWindow,
    LinkSnapshotManifest, MAX_BURST_APPLIED_PER_WINDOW, MAX_BURST_DURATION_SECS, MAX_BURST_PARTS,
    count_burst_items_for_part, open_burst_part, open_burst_pull_window, seal_burst_part,
    seal_burst_pull_window,
};
use vauchi_core::network::NetworkError;
use vauchi_core::storage::Storage;
use vauchi_core::sync::PictureTarget;

use super::device_link_channel::{
    ClaimOutcome, MAX_CLAIM_TRANSPORT_RETRIES, PendingClaim, classify_claim_result,
};
use super::device_link_machine::DeviceLinkPersistence;
use super::device_link_relay::DeviceLinkBroker;

/// Result of one non-blocking picture-burst step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BurstStep {
    /// Burst is still active; poll again on the next tick.
    Pending,
    /// Burst completed cleanly (every owed picture delivered or retired).
    Completed,
    /// Burst ended early (duress, timeout, or transport failure).
    Stopped,
}

enum HostBurstPhase {
    PreparingBatch {
        offers: Vec<String>,
    },
    OpeningNextPull {
        offers: Vec<String>,
        batches: Vec<Vec<BurstPictureItem>>,
        is_final_round: bool,
    },
    ServingParts {
        pending_claims: VecDeque<PendingClaim>,
        next_pull_code: String,
        expected_round: u32,
    },
    AwaitingPullWindow {
        pull_code: String,
        expected_round: u32,
    },
    Done {
        completed: bool,
    },
}

/// Host-side post-Ack picture burst machine.
pub struct HostPictureBurst {
    manifest: LinkSnapshotManifest,
    persistence: DeviceLinkPersistence,
    device_id: [u8; 32],
    built_under: AuthSession,
    deadline_unix: u64,
    next_part_index: u16,
    expected_round: u32,
    retry_not_before: Option<u64>,
    parts_sent: usize,
    phase: HostBurstPhase,
}

impl HostPictureBurst {
    /// Starts a host-side picture burst immediately after verified `Ack`.
    pub fn new(
        manifest: LinkSnapshotManifest,
        persistence: DeviceLinkPersistence,
        device_id: [u8; 32],
        built_under: AuthSession,
        initial_offers: Vec<String>,
        now: u64,
    ) -> Self {
        Self {
            manifest,
            persistence,
            device_id,
            built_under,
            deadline_unix: now.saturating_add(MAX_BURST_DURATION_SECS),
            next_part_index: 0,
            expected_round: 0,
            retry_not_before: None,
            parts_sent: 0,
            phase: HostBurstPhase::PreparingBatch {
                offers: initial_offers,
            },
        }
    }

    /// Number of padded 65,536-byte burst parts transmitted so far (for metrics).
    pub fn parts_sent(&self) -> usize {
        self.parts_sent
    }

    /// Whether this burst has finished (completed or stopped).
    pub fn is_done(&self) -> bool {
        matches!(self.phase, HostBurstPhase::Done { .. })
    }

    /// Aborts an active normal-mode host burst (e.g., when a second link starts
    /// a new burst) and drains remaining host owed pictures into the per-device
    /// stream (Redteam Kimi F4). Does not touch storage if `session` differs
    /// from `built_under` (T54) or if already terminal.
    pub fn abort_and_drain(&mut self, now: u64, session: AuthSession) {
        if matches!(self.phase, HostBurstPhase::Done { .. }) {
            return;
        }
        if session != self.built_under {
            self.phase = HostBurstPhase::Done { completed: false };
            return;
        }
        let _ = self.drain_and_stop(now);
    }

    /// Advances the host burst by at most one non-blocking broker call.
    pub fn advance(
        &mut self,
        broker: &dyn DeviceLinkBroker,
        now: u64,
        session: AuthSession,
    ) -> BurstStep {
        // T54 / Consult F5: any auth session change (including duress unlock)
        // stops the burst immediately WITHOUT touching storage or draining real
        // `host_link_owed_pictures`.
        if session != self.built_under {
            self.phase = HostBurstPhase::Done { completed: false };
            return BurstStep::Stopped;
        }
        if let HostBurstPhase::Done { completed } = self.phase {
            return if completed {
                BurstStep::Completed
            } else {
                BurstStep::Stopped
            };
        }
        if now >= self.deadline_unix {
            return self.drain_and_stop(now);
        }
        if self.retry_not_before.is_some_and(|t| now < t) {
            return BurstStep::Pending;
        }

        match std::mem::replace(&mut self.phase, HostBurstPhase::Done { completed: false }) {
            HostBurstPhase::PreparingBatch { offers } => {
                self.step_preparing_batch(broker, now, offers)
            }
            HostBurstPhase::OpeningNextPull {
                offers,
                batches,
                is_final_round,
            } => self.step_opening_next_pull(broker, now, offers, batches, is_final_round),
            HostBurstPhase::ServingParts {
                pending_claims,
                next_pull_code,
                expected_round,
            } => {
                self.step_serving_parts(broker, now, pending_claims, next_pull_code, expected_round)
            }
            HostBurstPhase::AwaitingPullWindow {
                pull_code,
                expected_round,
            } => self.step_awaiting_window(broker, now, pull_code, expected_round),
            HostBurstPhase::Done { completed } => {
                self.phase = HostBurstPhase::Done { completed };
                if completed {
                    BurstStep::Completed
                } else {
                    BurstStep::Stopped
                }
            }
        }
    }

    fn open_storage(&self) -> Result<Storage, String> {
        Storage::open(
            &self.persistence.storage_path,
            self.persistence.storage_key.clone(),
        )
        .map_err(|e| e.to_string())
    }

    /// Drains any remaining `active = 1` host owed pictures into per-device
    /// `PictureDelivered` stream items and finishes (normal mode only).
    /// Reports `Stopped` if storage open or draining failed (Review Kimi F6).
    fn drain_and_finish(&mut self, now: u64, mut completed: bool) -> BurstStep {
        match self.open_storage() {
            Ok(storage) => {
                if let Err(e) =
                    DeviceSyncOrchestrator::drain_host_owed_pictures(&storage, &self.device_id, now)
                {
                    tracing::warn!(
                        "device-link burst: failed to drain remaining owed pictures: {e}"
                    );
                    completed = false;
                }
            }
            Err(e) => {
                tracing::warn!("device-link burst: failed to open storage for drain: {e}");
                completed = false;
            }
        }
        self.phase = HostBurstPhase::Done { completed };
        if completed {
            BurstStep::Completed
        } else {
            BurstStep::Stopped
        }
    }

    fn drain_and_stop(&mut self, now: u64) -> BurstStep {
        self.drain_and_finish(now, false)
    }

    fn step_preparing_batch(
        &mut self,
        broker: &dyn DeviceLinkBroker,
        now: u64,
        offers: Vec<String>,
    ) -> BurstStep {
        if offers.is_empty() || offers.len() > LINK_PULL_WINDOW {
            return self.drain_and_stop(now);
        }
        let Ok(storage) = self.open_storage() else {
            return self.drain_and_stop(now);
        };
        let Ok(mut live_items) =
            DeviceSyncOrchestrator::load_host_burst_items(&storage, &self.device_id, now)
        else {
            return self.drain_and_stop(now);
        };
        if live_items.is_empty() {
            self.phase = HostBurstPhase::Done { completed: true };
            return BurstStep::Completed;
        }

        let remaining_cap = usize::from(MAX_BURST_PARTS.saturating_sub(self.next_part_index));
        let max_parts_this_round = offers.len().min(remaining_cap);
        if max_parts_this_round == 0 {
            return self.drain_and_stop(now);
        }

        let mut batches = Vec::with_capacity(max_parts_this_round);
        let mut cursor = 0usize;
        for _ in 0..max_parts_this_round {
            if cursor >= live_items.len() {
                break;
            }
            let count = count_burst_items_for_part(&live_items[cursor..]);
            if count == 0 {
                // Should never happen for valid <= 8 KiB avatars; skip safely.
                cursor += 1;
                continue;
            }
            let end = cursor + count;
            batches.push(live_items[cursor..end].to_vec());
            cursor = end;
        }
        let _ = &mut live_items;
        if batches.is_empty() {
            return self.drain_and_stop(now);
        }

        let used_offers: Vec<String> = offers.into_iter().take(batches.len()).collect();
        let all_packed = cursor >= live_items.len();
        let hits_cap =
            usize::from(self.next_part_index) + batches.len() >= usize::from(MAX_BURST_PARTS);
        let is_final_round = all_packed || hits_cap;

        self.step_opening_next_pull(broker, now, used_offers, batches, is_final_round)
    }

    fn step_opening_next_pull(
        &mut self,
        broker: &dyn DeviceLinkBroker,
        now: u64,
        offers: Vec<String>,
        batches: Vec<Vec<BurstPictureItem>>,
        is_final_round: bool,
    ) -> BurstStep {
        match broker.exchange_offer("", Some(BURST_OFFER_TTL_SECS)) {
            Ok(next_pull_code) => {
                let mut pending_claims = VecDeque::with_capacity(batches.len());
                let last_idx = batches.len().saturating_sub(1);
                for (offset, (offer_code, items)) in offers.into_iter().zip(batches).enumerate() {
                    let part_index = self.next_part_index;
                    self.next_part_index = self.next_part_index.saturating_add(1);
                    let is_final = is_final_round && offset == last_idx;
                    let Ok(ct) = seal_burst_part(
                        &self.manifest,
                        part_index,
                        is_final,
                        &next_pull_code,
                        &items,
                    ) else {
                        return self.drain_and_stop(now);
                    };
                    pending_claims.push_back(PendingClaim::new(offer_code, BASE64.encode(ct)));
                }
                let expected_round = self.expected_round;
                self.expected_round = self.expected_round.saturating_add(1);
                // Strictly at most one broker call per `advance` (Review F8 / Kimi F7):
                // serve the first part claim on the next tick.
                self.phase = HostBurstPhase::ServingParts {
                    pending_claims,
                    next_pull_code,
                    expected_round,
                };
                BurstStep::Pending
            }
            Err(NetworkError::RateLimited { retry_after_secs }) => {
                self.retry_not_before = Some(now.saturating_add(retry_after_secs.max(1)));
                self.phase = HostBurstPhase::OpeningNextPull {
                    offers,
                    batches,
                    is_final_round,
                };
                BurstStep::Pending
            }
            Err(_) => self.drain_and_stop(now),
        }
    }

    fn step_serving_parts(
        &mut self,
        broker: &dyn DeviceLinkBroker,
        now: u64,
        mut pending_claims: VecDeque<PendingClaim>,
        next_pull_code: String,
        expected_round: u32,
    ) -> BurstStep {
        if let Some(mut claim) = pending_claims.pop_front() {
            match classify_claim_result(
                broker.exchange_claim(&claim.code, &claim.payload_b64),
                claim.retried,
            ) {
                ClaimOutcome::Stored => {
                    self.parts_sent = self.parts_sent.saturating_add(1);
                    if pending_claims.is_empty() {
                        self.phase = HostBurstPhase::AwaitingPullWindow {
                            pull_code: next_pull_code,
                            expected_round,
                        };
                    } else {
                        self.phase = HostBurstPhase::ServingParts {
                            pending_claims,
                            next_pull_code,
                            expected_round,
                        };
                    }
                    return BurstStep::Pending;
                }
                ClaimOutcome::RateLimited(wait) => {
                    pending_claims.push_front(claim);
                    self.retry_not_before = Some(now.saturating_add(wait));
                    self.phase = HostBurstPhase::ServingParts {
                        pending_claims,
                        next_pull_code,
                        expected_round,
                    };
                    return BurstStep::Pending;
                }
                ClaimOutcome::RetryAfterSend(_) => {
                    claim.retried = true;
                    claim.attempts = claim.attempts.saturating_add(1);
                    if claim.attempts > MAX_CLAIM_TRANSPORT_RETRIES {
                        return self.drain_and_stop(now);
                    }
                    pending_claims.push_front(claim);
                    self.phase = HostBurstPhase::ServingParts {
                        pending_claims,
                        next_pull_code,
                        expected_round,
                    };
                    return BurstStep::Pending;
                }
                ClaimOutcome::RetryBeforeSend(_) => {
                    claim.attempts = claim.attempts.saturating_add(1);
                    if claim.attempts > MAX_CLAIM_TRANSPORT_RETRIES {
                        return self.drain_and_stop(now);
                    }
                    pending_claims.push_front(claim);
                    self.phase = HostBurstPhase::ServingParts {
                        pending_claims,
                        next_pull_code,
                        expected_round,
                    };
                    return BurstStep::Pending;
                }
                ClaimOutcome::Fatal(_) => return self.drain_and_stop(now),
            }
        }
        self.phase = HostBurstPhase::AwaitingPullWindow {
            pull_code: next_pull_code,
            expected_round,
        };
        BurstStep::Pending
    }

    fn step_awaiting_window(
        &mut self,
        broker: &dyn DeviceLinkBroker,
        now: u64,
        pull_code: String,
        expected_round: u32,
    ) -> BurstStep {
        match broker.exchange_complete(&pull_code) {
            Ok(None) => {
                self.phase = HostBurstPhase::AwaitingPullWindow {
                    pull_code,
                    expected_round,
                };
                BurstStep::Pending
            }
            Ok(Some(window_b64)) => {
                let Ok(bytes) = BASE64.decode(&window_b64) else {
                    return self.drain_and_stop(now);
                };
                let Ok(window) = open_burst_pull_window(&self.manifest, expected_round, &bytes)
                else {
                    return self.drain_and_stop(now);
                };
                if let Ok(storage) = self.open_storage()
                    && let Err(e) = DeviceSyncOrchestrator::retire_host_burst_applied(
                        &storage,
                        &self.device_id,
                        &window.applied,
                    )
                {
                    tracing::warn!("device-link burst: failed to retire applied pictures: {e}");
                }
                if window.done || window.offers.is_empty() {
                    return self.drain_and_finish(now, true);
                }
                self.phase = HostBurstPhase::PreparingBatch {
                    offers: window.offers.into_iter().map(|(_, code)| code).collect(),
                };
                BurstStep::Pending
            }
            Err(NetworkError::RateLimited { retry_after_secs }) => {
                self.retry_not_before = Some(now.saturating_add(retry_after_secs.max(1)));
                self.phase = HostBurstPhase::AwaitingPullWindow {
                    pull_code,
                    expected_round,
                };
                BurstStep::Pending
            }
            Err(_) => self.drain_and_stop(now),
        }
    }
}

enum JoinerBurstPhase {
    PollingParts {
        pending_offers: VecDeque<(u16, String)>,
        applied: Vec<(PictureTarget, [u8; 32])>,
        next_pull_code: Option<String>,
        saw_final: bool,
    },
    OpeningOffers {
        pull_code: String,
        applied: Vec<(PictureTarget, [u8; 32])>,
        opened: Vec<String>,
        target_count: usize,
    },
    SendingWindow {
        claim: PendingClaim,
        next_offers: Vec<String>,
        is_done: bool,
    },
    Done {
        completed: bool,
    },
}

/// Joiner-side post-Ack picture burst machine.
pub struct JoinerPictureBurst {
    manifest: LinkSnapshotManifest,
    deadline_unix: u64,
    next_part_index: u16,
    round: u32,
    retry_not_before: Option<u64>,
    parts_received: usize,
    phase: JoinerBurstPhase,
}

impl JoinerPictureBurst {
    /// Starts a joiner-side picture burst immediately after `KIND_ACK_WITH_BURST`
    /// is stored on the broker.
    pub fn new(manifest: LinkSnapshotManifest, initial_offers: Vec<String>, now: u64) -> Self {
        let mut pending_offers = VecDeque::with_capacity(initial_offers.len());
        let mut next_part_index = 0u16;
        for code in initial_offers {
            pending_offers.push_back((next_part_index, code));
            next_part_index = next_part_index.saturating_add(1);
        }
        Self {
            manifest,
            deadline_unix: now.saturating_add(MAX_BURST_DURATION_SECS),
            next_part_index,
            round: 0,
            retry_not_before: None,
            parts_received: 0,
            phase: JoinerBurstPhase::PollingParts {
                pending_offers,
                applied: Vec::new(),
                next_pull_code: None,
                saw_final: false,
            },
        }
    }

    /// Number of burst parts received and verified so far (for metrics).
    pub fn parts_received(&self) -> usize {
        self.parts_received
    }

    /// Whether this burst has finished (completed or stopped).
    pub fn is_done(&self) -> bool {
        matches!(self.phase, JoinerBurstPhase::Done { .. })
    }

    /// Advances the joiner burst by at most one non-blocking broker call.
    pub fn advance(
        &mut self,
        broker: &dyn DeviceLinkBroker,
        vauchi: &Vauchi,
        now: u64,
    ) -> BurstStep {
        // T54: never apply real pictures or keep pulling under duress.
        if vauchi.auth_mode() == AuthMode::Duress {
            self.phase = JoinerBurstPhase::Done { completed: false };
            return BurstStep::Stopped;
        }
        if let JoinerBurstPhase::Done { completed } = self.phase {
            return if completed {
                BurstStep::Completed
            } else {
                BurstStep::Stopped
            };
        }
        if now >= self.deadline_unix {
            self.phase = JoinerBurstPhase::Done { completed: false };
            return BurstStep::Stopped;
        }
        if self.retry_not_before.is_some_and(|t| now < t) {
            return BurstStep::Pending;
        }

        match std::mem::replace(&mut self.phase, JoinerBurstPhase::Done { completed: false }) {
            JoinerBurstPhase::PollingParts {
                pending_offers,
                applied,
                next_pull_code,
                saw_final,
            } => self.step_polling_parts(
                broker,
                vauchi,
                now,
                pending_offers,
                applied,
                next_pull_code,
                saw_final,
            ),
            JoinerBurstPhase::OpeningOffers {
                pull_code,
                applied,
                opened,
                target_count,
            } => self.step_opening_offers(broker, now, pull_code, applied, opened, target_count),
            JoinerBurstPhase::SendingWindow {
                claim,
                next_offers,
                is_done,
            } => self.step_sending_window(broker, now, claim, next_offers, is_done),
            JoinerBurstPhase::Done { completed } => {
                self.phase = JoinerBurstPhase::Done { completed };
                if completed {
                    BurstStep::Completed
                } else {
                    BurstStep::Stopped
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn step_polling_parts(
        &mut self,
        broker: &dyn DeviceLinkBroker,
        vauchi: &Vauchi,
        now: u64,
        mut pending_offers: VecDeque<(u16, String)>,
        mut applied: Vec<(PictureTarget, [u8; 32])>,
        mut next_pull_code: Option<String>,
        mut saw_final: bool,
    ) -> BurstStep {
        let Some((part_idx, offer_code)) = pending_offers.pop_front() else {
            return self.transition_after_round(vauchi, applied, next_pull_code, saw_final);
        };

        match broker.exchange_complete(&offer_code) {
            Ok(None) => {
                // If we already saw `is_final` on an earlier offer in this
                // round (host had fewer parts than offers we opened), stop
                // polling unused offers and transition to sending the final
                // receipt on the next tick (<= 1 broker call per advance).
                if saw_final {
                    return self.transition_after_round(vauchi, applied, next_pull_code, true);
                }
                pending_offers.push_front((part_idx, offer_code));
                self.phase = JoinerBurstPhase::PollingParts {
                    pending_offers,
                    applied,
                    next_pull_code,
                    saw_final,
                };
                BurstStep::Pending
            }
            Ok(Some(part_b64)) => {
                let Ok(bytes) = BASE64.decode(&part_b64) else {
                    self.phase = JoinerBurstPhase::Done { completed: false };
                    return BurstStep::Stopped;
                };
                let Ok(opened) = open_burst_part(&self.manifest, part_idx, &bytes) else {
                    self.phase = JoinerBurstPhase::Done { completed: false };
                    return BurstStep::Stopped;
                };
                self.parts_received = self.parts_received.saturating_add(1);
                for item in opened.items {
                    if vauchi.auth_mode() == AuthMode::Duress {
                        self.phase = JoinerBurstPhase::Done { completed: false };
                        return BurstStep::Stopped;
                    }
                    match vauchi.apply_picture_delivery(
                        &item.target,
                        item.hash,
                        item.stamp,
                        &item.bytes,
                    ) {
                        Ok(true) => {
                            if applied.len() < MAX_BURST_APPLIED_PER_WINDOW {
                                applied.push((item.target, item.hash));
                            }
                        }
                        Ok(false) => {
                            // Only acknowledge an `Ok(false)` delivery when the
                            // joiner no longer owes the target (e.g. already
                            // superseded); never acknowledge a rejected/invalid
                            // delivery whose debt is still open (Review F6 / Kimi F2).
                            let still_owed = vauchi.is_picture_owed(&item.target).unwrap_or(true);
                            if !still_owed && applied.len() < MAX_BURST_APPLIED_PER_WINDOW {
                                applied.push((item.target, item.hash));
                            }
                        }
                        Err(err) => {
                            tracing::warn!(
                                "device-link burst: failed to apply picture delivery: {err}"
                            );
                        }
                    }
                }
                if !opened.next_pull_code.is_empty() {
                    next_pull_code = Some(opened.next_pull_code);
                }
                if opened.is_final {
                    saw_final = true;
                }
                if saw_final || pending_offers.is_empty() {
                    self.transition_after_round(vauchi, applied, next_pull_code, saw_final)
                } else {
                    self.phase = JoinerBurstPhase::PollingParts {
                        pending_offers,
                        applied,
                        next_pull_code,
                        saw_final,
                    };
                    BurstStep::Pending
                }
            }
            Err(NetworkError::RateLimited { retry_after_secs }) => {
                pending_offers.push_front((part_idx, offer_code));
                self.retry_not_before = Some(now.saturating_add(retry_after_secs.max(1)));
                self.phase = JoinerBurstPhase::PollingParts {
                    pending_offers,
                    applied,
                    next_pull_code,
                    saw_final,
                };
                BurstStep::Pending
            }
            Err(_) => {
                self.phase = JoinerBurstPhase::Done { completed: false };
                BurstStep::Stopped
            }
        }
    }

    /// Transitions to the next joiner burst phase WITHOUT performing an extra
    /// broker call in the same `advance` (Review F8 / Kimi F7).
    fn transition_after_round(
        &mut self,
        vauchi: &Vauchi,
        applied: Vec<(PictureTarget, [u8; 32])>,
        next_pull_code: Option<String>,
        saw_final: bool,
    ) -> BurstStep {
        let Some(pull_code) = next_pull_code else {
            self.phase = JoinerBurstPhase::Done {
                completed: saw_final,
            };
            return if saw_final {
                BurstStep::Completed
            } else {
                BurstStep::Stopped
            };
        };
        let nothing_left = vauchi
            .list_owed_pictures()
            .is_ok_and(|owed| owed.is_empty());
        if saw_final || nothing_left || self.next_part_index >= MAX_BURST_PARTS {
            let window = LinkBurstPullWindow {
                round: self.round,
                applied,
                offers: Vec::new(),
                done: true,
            };
            let Ok(ct) = seal_burst_pull_window(&self.manifest, &window) else {
                self.phase = JoinerBurstPhase::Done { completed: false };
                return BurstStep::Stopped;
            };
            let claim = PendingClaim::new(pull_code, BASE64.encode(ct));
            self.phase = JoinerBurstPhase::SendingWindow {
                claim,
                next_offers: Vec::new(),
                is_done: true,
            };
            return BurstStep::Pending;
        }

        let target_count = LINK_PULL_WINDOW.min(usize::from(
            MAX_BURST_PARTS.saturating_sub(self.next_part_index),
        ));
        self.phase = JoinerBurstPhase::OpeningOffers {
            pull_code,
            applied,
            opened: Vec::new(),
            target_count,
        };
        BurstStep::Pending
    }

    fn step_opening_offers(
        &mut self,
        broker: &dyn DeviceLinkBroker,
        now: u64,
        pull_code: String,
        applied: Vec<(PictureTarget, [u8; 32])>,
        mut opened: Vec<String>,
        target_count: usize,
    ) -> BurstStep {
        if opened.len() < target_count {
            match broker.exchange_offer("", Some(BURST_OFFER_TTL_SECS)) {
                Ok(code) => {
                    opened.push(code);
                    if opened.len() < target_count {
                        self.phase = JoinerBurstPhase::OpeningOffers {
                            pull_code,
                            applied,
                            opened,
                            target_count,
                        };
                        return BurstStep::Pending;
                    }
                }
                Err(NetworkError::RateLimited { retry_after_secs }) => {
                    self.retry_not_before = Some(now.saturating_add(retry_after_secs.max(1)));
                    self.phase = JoinerBurstPhase::OpeningOffers {
                        pull_code,
                        applied,
                        opened,
                        target_count,
                    };
                    return BurstStep::Pending;
                }
                Err(_) => {
                    self.phase = JoinerBurstPhase::Done { completed: false };
                    return BurstStep::Stopped;
                }
            }
        }
        let indexed_offers: Vec<(u16, String)> = opened
            .iter()
            .enumerate()
            .map(|(offset, code)| {
                (
                    self.next_part_index.saturating_add(offset as u16),
                    code.clone(),
                )
            })
            .collect();
        let window = LinkBurstPullWindow {
            round: self.round,
            applied,
            offers: indexed_offers,
            done: false,
        };
        let Ok(ct) = seal_burst_pull_window(&self.manifest, &window) else {
            self.phase = JoinerBurstPhase::Done { completed: false };
            return BurstStep::Stopped;
        };
        let claim = PendingClaim::new(pull_code, BASE64.encode(ct));
        // Submit the pull window claim on the next tick (<= 1 broker call per advance).
        self.phase = JoinerBurstPhase::SendingWindow {
            claim,
            next_offers: opened,
            is_done: false,
        };
        BurstStep::Pending
    }

    fn step_sending_window(
        &mut self,
        broker: &dyn DeviceLinkBroker,
        now: u64,
        mut claim: PendingClaim,
        next_offers: Vec<String>,
        is_done: bool,
    ) -> BurstStep {
        match classify_claim_result(
            broker.exchange_claim(&claim.code, &claim.payload_b64),
            claim.retried,
        ) {
            ClaimOutcome::Stored => {
                if is_done {
                    self.phase = JoinerBurstPhase::Done { completed: true };
                    return BurstStep::Completed;
                }
                self.round = self.round.saturating_add(1);
                let mut pending_offers = VecDeque::with_capacity(next_offers.len());
                for code in next_offers {
                    pending_offers.push_back((self.next_part_index, code));
                    self.next_part_index = self.next_part_index.saturating_add(1);
                }
                self.phase = JoinerBurstPhase::PollingParts {
                    pending_offers,
                    applied: Vec::new(),
                    next_pull_code: None,
                    saw_final: false,
                };
                BurstStep::Pending
            }
            ClaimOutcome::RateLimited(wait) => {
                self.retry_not_before = Some(now.saturating_add(wait));
                self.phase = JoinerBurstPhase::SendingWindow {
                    claim,
                    next_offers,
                    is_done,
                };
                BurstStep::Pending
            }
            ClaimOutcome::RetryAfterSend(_) => {
                claim.retried = true;
                claim.attempts = claim.attempts.saturating_add(1);
                if claim.attempts > MAX_CLAIM_TRANSPORT_RETRIES {
                    self.phase = JoinerBurstPhase::Done { completed: false };
                    return BurstStep::Stopped;
                }
                self.phase = JoinerBurstPhase::SendingWindow {
                    claim,
                    next_offers,
                    is_done,
                };
                BurstStep::Pending
            }
            ClaimOutcome::RetryBeforeSend(_) => {
                claim.attempts = claim.attempts.saturating_add(1);
                if claim.attempts > MAX_CLAIM_TRANSPORT_RETRIES {
                    self.phase = JoinerBurstPhase::Done { completed: false };
                    return BurstStep::Stopped;
                }
                self.phase = JoinerBurstPhase::SendingWindow {
                    claim,
                    next_offers,
                    is_done,
                };
                BurstStep::Pending
            }
            ClaimOutcome::Fatal(_) => {
                self.phase = JoinerBurstPhase::Done { completed: false };
                BurstStep::Stopped
            }
        }
    }
}
