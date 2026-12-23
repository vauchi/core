// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The cohort sync writer: owned preparation, fixed traffic and durable receipts.

mod context;
pub(super) use context::wipe_name;
mod controls;
pub(in crate::api) use controls::{queue_reciprocity, request_resync};
pub(in crate::api) use stream::{queue_registry_ack, queue_registry_pushes};
mod failing_items;
mod fetch;
mod genesis;
mod guard;
mod heal;
mod inbox;
mod lease;
mod locked;
mod look_back;
mod own_sync;
mod pairs;
mod prepare;
mod receipt;
mod receive;
mod state;
mod stream;

pub(in crate::api) use locked::receive as receive_locked;

use std::collections::BTreeMap;

#[cfg(feature = "testing")]
pub use failing_items::{InjectedStoreFailure, OwnItemFault};

use crate::notice::direction::{PendingOwnOpening, PendingOwnRefresh};

/// In-memory per-engine cache for own-device split-window half-pairs and
/// cumulative R15 backward-move observations across sync ticks.
#[derive(Default)]
pub(super) struct OwnRuntimeCache {
    pub(super) pending_refreshes: BTreeMap<[u8; 32], Vec<PendingOwnRefresh>>,
    pub(super) pending_openings: BTreeMap<[u8; 32], Vec<PendingOwnOpening>>,
    pub(super) moves_back: u64,
    /// A committed draft of this engine read the kept notices back
    /// (vauchi/private#1559, `look_back::reads_back`).
    pub(super) looked_back_since_start: bool,
    pub(super) failed_item: Option<failing_items::FailedOwnItem>,
    #[cfg(feature = "testing")]
    pub(super) item_fault: Option<OwnItemFault>,
}

#[cfg(feature = "testing")]
impl ProfileEngine {
    /// Cumulative number of times any own-device `Sender` moved `writes_in`
    /// to a lower epoch number during this engine's lifetime (R15).
    pub fn own_device_moves_back(&self) -> u64 {
        self.own_runtime_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .moves_back
    }

    /// Makes the apply of the own-device items `fault` selects fail with its
    /// store failure on every receive, until called again with `None`.
    pub fn fail_own_sync_items_for_testing(&self, fault: Option<OwnItemFault>) {
        self.own_runtime_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .item_fault = fault;
    }
}

use base64::{Engine as _, engine::general_purpose::STANDARD};
use vauchi_protocol::cohort::CohortRegisterRequest;

use super::{ProfileEngine, VauchiSyncOutcome};
use crate::api::{VauchiError, VauchiResult};
use crate::network::HttpTransport;
use crate::storage::{NoticeWriter, StorageError};
use prepare::Preparation;
use receipt::{Prepared, registration_accepted};
use state::{Checkpoint, unavailable};

/// How often one sync reads its state and tries its commit: the store
/// refuses a commit each time a second engine moves the notice state's
/// row in between, and each further attempt needs another such change.
const ATTEMPTS: usize = 4;

/// What one sync holds across its attempts.
struct Attempts<'a> {
    writer: Option<NoticeWriter<'a>>,
    transport: Option<HttpTransport>,
    refused: Option<RefusedWindow>,
    changed: CardsChanged,
}

/// Cards a sync moved that change what the other side holds: contacts
/// whose card received here changed this device's copy, and contacts sent
/// a card other than the one they last had from this device. The
/// milestones count these; `received` and `sent` count every card moved,
/// the one a meeting's first sync repeats among them (vauchi/private#848).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct CardsChanged {
    pub(super) received: usize,
    pub(super) sent: usize,
}

/// A window whose commit the store refused because the notice state's row
/// moved after the sync read it: where its download started, and what the
/// relay answered.
struct RefusedWindow {
    from: fetch::Cursors,
    window: fetch::BatchWindow,
}

impl ProfileEngine {
    pub(super) fn sync_cohort(&self) -> VauchiResult<(VauchiSyncOutcome, CardsChanged)> {
        self.sync_cohort_with_options(false)
    }

    pub(super) fn sync_cohort_for_self_removal(&self) -> VauchiResult<VauchiSyncOutcome> {
        self.sync_cohort_with_options(true)
            .map(|(outcome, _)| outcome)
    }

    /// Enqueues signed `IdentityRevoked` (`KIND_IDENTITY_REVOKED = 0x07`)
    /// records onto each matching contact's cohort stream and flushes one
    /// cohort sync (`vauchi/private#1375`, `SC-81`).
    pub fn publish_identity_revocations_to_cohorts(
        &self,
        revocations: &[crate::network::IdentityRevoked],
    ) -> VauchiResult<usize> {
        let Some(identity) = self.identity.as_ref() else {
            return Ok(0);
        };
        if revocations.is_empty() || self.config.offline || self.is_mask() {
            return Ok(0);
        }
        let Some(context) = context::Context::read(self)? else {
            return Ok(0);
        };
        let own_exchange_pk = *identity.device_info().exchange_keypair().public_key();
        let now = self.clock.unix_seconds();
        let mut outbox_snap = self.storage.stream().load_outbox_snapshot()?;
        let dirs = stream::enqueue_identity_revocations(
            &context,
            &own_exchange_pk,
            &mut outbox_snap.outbox,
            revocations,
            now,
        )?;
        if dirs.is_empty() {
            return Ok(0);
        }
        self.storage.stream().save_outbox_cas(&outbox_snap)?;
        Ok(self
            .flush_stream_items(&dirs, crate::notice::stream::KIND_IDENTITY_REVOKED)?
            .unwrap_or(0))
    }

    pub(in crate::api) fn publish_safety_alerts_to_cohorts(
        &self,
        contact_id: &str,
        copies: &[(Option<[u8; 32]>, Vec<u8>)],
        subject_key: [u8; 16],
    ) -> VauchiResult<usize> {
        let Some(identity) = self.identity.as_ref() else {
            return Ok(0);
        };
        if copies.is_empty() || self.config.offline || self.is_mask() {
            return Ok(0);
        }
        let Some(context) = context::Context::read(self)? else {
            return Ok(0);
        };
        let own_exchange_pk = *identity.device_info().exchange_keypair().public_key();
        let now = self.clock.unix_seconds();
        let mut outbox_snap = self.storage.stream().load_outbox_snapshot()?;
        let dirs = stream::enqueue_safety_alerts(
            &context,
            &own_exchange_pk,
            &mut outbox_snap.outbox,
            contact_id,
            copies,
            subject_key,
            now,
        )?;
        let operation = copies
            .iter()
            .find(|(target, _)| target.is_none())
            .map(|(_, payload)| genesis::queue_safety_alert(self, contact_id, payload, now))
            .transpose()?;
        if dirs.is_empty() && operation.is_none() {
            return Ok(0);
        }
        self.storage.stream().save_outbox_cas(&outbox_snap)?;
        let Some(direct) =
            self.flush_stream_items(&dirs, crate::notice::stream::KIND_SAFETY_ALERT)?
        else {
            return Ok(0);
        };
        let genesis_sent = match operation {
            Some(operation) => !genesis::safety_alert_pending(self, contact_id, operation, now)?,
            None => false,
        };
        Ok(direct + usize::from(genesis_sent))
    }

    fn flush_stream_items(
        &self,
        dirs: &[crate::notice::stream::StreamDirectionId],
        kind: u8,
    ) -> VauchiResult<Option<usize>> {
        let (outcome, _) = match self.sync_cohort() {
            Ok(outcome) => outcome,
            Err(VauchiError::Network(crate::network::NetworkError::ConnectionFailed(_))) => {
                return Ok(None);
            }
            Err(error) => return Err(error),
        };
        if !matches!(outcome, VauchiSyncOutcome::Ok { ref errors, .. } if errors.is_empty()) {
            return Ok(None);
        }
        let after = self.storage.stream().load_outbox_snapshot()?;
        Ok(Some(
            dirs.iter()
                .filter(|direction| !after.outbox.has_unwritten_kind(direction, kind))
                .count(),
        ))
    }

    fn sync_cohort_with_options(
        &self,
        urgent_self_removal: bool,
    ) -> VauchiResult<(VauchiSyncOutcome, CardsChanged)> {
        if self.identity.is_none() {
            return Err(unavailable());
        }
        let now = self.clock.unix_seconds();
        failing_items::forget_noted_failure(self);
        let Some(writer) = self.storage.try_notice_writer()? else {
            let too_soon = VauchiSyncOutcome::TooSoon {
                retry_after_secs: 1,
            };
            return Ok((too_soon, CardsChanged::default()));
        };
        let mut attempts = Attempts {
            writer: Some(writer),
            transport: None,
            refused: None,
            changed: CardsChanged::default(),
        };
        let mut outcome = self.sync_cohort_once(&mut attempts, now, urgent_self_removal);
        // WHY: a second engine on this profile changed something while this
        // one downloaded (a sibling revoked, a new receive key, the start of
        // a first read). Failing here drops the window, and the next sync
        // asks the relay for the same minutes again, which a device that
        // changed nothing never does (vauchi/private#1559, gate 9). A
        // further attempt reads everything again and takes the window if
        // the saved cursors are where its download started: the sync reads
        // as one that ran before the change.
        for _ in 1..ATTEMPTS {
            if attempts.refused.is_none() {
                break;
            }
            failing_items::forget_noted_failure(self);
            outcome = self.sync_cohort_once(&mut attempts, now, urgent_self_removal);
        }
        let delayed_ohttp = self.delayed_ohttp();
        let mut delayed = delayed_ohttp
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !matches!(outcome, Ok(VauchiSyncOutcome::TooSoon { .. }))
            || !delayed.has_pending_cohort()
        {
            delayed.cohort_answers.clear();
        }
        drop(delayed);
        outcome.map(|outcome| (outcome, attempts.changed))
    }

    fn sync_cohort_once(
        &self,
        attempts: &mut Attempts<'_>,
        now: u64,
        urgent_self_removal: bool,
    ) -> VauchiResult<VauchiSyncOutcome> {
        let identity = self.identity.as_ref().ok_or_else(unavailable)?;
        let refused = attempts.refused.take();
        let observed = self
            .storage
            .notices()
            .runtime_snapshot(identity.device_id())?;
        if observed.state().is_none() && self.storage.notices().holds_direction_state()? {
            return Err(crate::storage::StorageError::NoticeStateUntrusted.into());
        }
        let saved = Checkpoint::decode(observed.state())?;
        let guard = self.check_rollback(saved.lineage)?;
        context::check_scope(saved.scope, &self.config.relay)?;
        let registry = self
            .storage
            .device()
            .load_own_device_registry(identity)?
            .ok_or_else(unavailable)?;
        let own = registry
            .find_device(identity.device_id())
            .filter(|device| {
                !device.revoked
                    && device.notice_cohort == Some(1)
                    && device.notice_capability_version > 0
            })
            .ok_or_else(unavailable)?;
        let Attempts {
            writer,
            transport,
            refused: refused_now,
            changed,
        } = attempts;
        *changed = CardsChanged::default();
        let transport = &*transport.get_or_insert_with(|| {
            self.build_relay_transport(
                &self.config.relay.server_url,
                self.config.relay.connect_timeout_ms,
            )
        });
        let same_minute = saved.tick.is_some_and(|tick| tick >= now / 60);
        let delayed_enabled = self.delayed_window().is_some();
        let delayed_requests = self.delayed_ohttp();
        let mut delayed = delayed_requests
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut more = false;
        let result = (|| {
            let read_from = || -> VauchiResult<u64> {
                Ok(if saved.cursors.all_set() {
                    own.created_at
                } else {
                    context::Context::read(self)?
                        .map_or(own.created_at, |context| context.read_from(now))
                })
            };
            let held = refused
                .filter(|refused| refused.from == saved.cursors)
                .map(|refused| refused.window);
            let window = match held {
                Some(window) => window,
                None => {
                    // WHY: a device whose cursors are behind reads on in the
                    // same minute, without a second tick, once the tick's
                    // plan is sent (vauchi/private#1489). Decided from the
                    // saved checkpoint, so a restart does not stop a
                    // catch-up, and by a rule under which `draft` applies
                    // the step, so a step is not downloaded to be dropped.
                    let read_on = same_minute
                        && match context::Context::read(self)? {
                            Some(context) => prepare::reads_on(self, &saved, &context, now)?,
                            None => false,
                        };
                    if same_minute && !read_on {
                        fetch::BatchWindow::empty(saved.cursors.clone())
                    } else {
                        fetch::BatchWindow::download(
                            transport,
                            &saved.cursors,
                            read_from()?,
                            now,
                            true,
                            delayed_enabled.then_some(&mut *delayed),
                        )?
                    }
                }
            };
            if let Some(retry_after_secs) = window.not_yet() {
                return Ok(VauchiSyncOutcome::TooSoon { retry_after_secs });
            }
            more = window.more();
            let prepared =
                self.storage
                    .notices()
                    .prepare_runtime(identity.device_id(), |current| {
                        if !current.same_observation(&observed) {
                            return Err(StorageError::NoticeMoved.into());
                        }
                        prepare::draft(
                            self,
                            current,
                            now,
                            &window,
                            guard.as_ref().map(guard::Guard::parent),
                            urgent_self_removal,
                        )
                    });
            let prepared = match prepared {
                Ok(prepared) => prepared,
                Err(error) => {
                    if window.read_from.is_some()
                        && matches!(error, VauchiError::Storage(StorageError::NoticeMoved))
                    {
                        *refused_now = Some(RefusedWindow {
                            from: saved.cursors.clone(),
                            window: window.refused(),
                        });
                    }
                    return Err(error);
                }
            };
            let value = match prepared {
                Preparation::Deferred(retry_after_secs) => {
                    return Ok(VauchiSyncOutcome::TooSoon { retry_after_secs });
                }
                Preparation::Read(read) => {
                    let mut read = *read;
                    *changed = CardsChanged {
                        received: read.incoming.len(),
                        sent: 0,
                    };
                    self.finish_read(
                        std::mem::take(&mut read.events),
                        std::mem::take(&mut read.incoming),
                        std::mem::take(&mut read.handshake_contacts),
                        std::mem::take(&mut read.sync_events),
                        read.wipe_requested,
                        std::mem::take(&mut read.deferred_covers),
                    );
                    return Ok(VauchiSyncOutcome::Ok {
                        received: read.received,
                        fetched: read.fetched,
                        rejected: 0,
                        unresolved: 0,
                        reject_reasons: String::new(),
                        sent: 0,
                        acknowledged: 0,
                        errors: Vec::new(),
                        version_policy: transport.last_version_policy(),
                        aha_moments: Vec::new(),
                    });
                }
                Preparation::Ready(value) => *value,
            };
            let mut value = value;
            if value.read.looked_back {
                look_back::looked_back_since_start(self);
            }
            let received = value.read.received;
            let fetched = value.read.fetched;
            let changed_now = CardsChanged {
                received: value.read.incoming.len(),
                sent: value.edited_cards_sent,
            };
            self.finish_read(
                std::mem::take(&mut value.read.events),
                std::mem::take(&mut value.read.incoming),
                std::mem::take(&mut value.read.handshake_contacts),
                std::mem::take(&mut value.read.sync_events),
                value.read.wipe_requested,
                std::mem::take(&mut value.read.deferred_covers),
            );
            let allow_locked = self.auth_mode() == crate::api::AuthMode::Normal
                && !self.is_mask()
                && self.storage.has_receive_key();
            let committed = value.state.lineage;
            let writer = writer.take().ok_or_else(unavailable)?;
            let mut prepared = Prepared::capture(&self.storage, writer, value, allow_locked, now)?;
            if let Some(guard) = &guard {
                guard.confirm(committed)?;
            }
            let sent = (|| -> VauchiResult<()> {
                let registration = transport.cohort_register(&CohortRegisterRequest {
                    cohort: prepared.cohort,
                    device: STANDARD.encode(prepared.device),
                })?;
                registration_accepted(&registration)?;
                prepared.send(transport)
            })();
            let count = prepared.finish(now)?;
            sent?;
            *changed = changed_now;
            Ok(VauchiSyncOutcome::Ok {
                received,
                fetched,
                rejected: 0,
                unresolved: 0,
                reject_reasons: String::new(),
                sent: count,
                acknowledged: 0,
                errors: Vec::new(),
                version_policy: transport.last_version_policy(),
                aha_moments: Vec::new(),
            })
        })();
        if result.is_err() {
            failing_items::count_noted_failure(self);
        }
        self.relay().cohort_reads_pending = more && result.is_ok();
        self.keep_delay_window_advert(transport.delay_window_advert());
        result
    }
}
