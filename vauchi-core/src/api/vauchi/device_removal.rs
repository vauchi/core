// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Removing the identity from this device while it lives on elsewhere
//! (vauchi/private#915, ADR-033 amendment 2026-10-29, vauchi/private#1486
//! slice 6).
//!
//! Tell-first flow (OQ4): while this device is still active in its stored
//! `DeviceRegistry`, persist a durable `SelfRemovalState` and queue the
//! root-signed revocation (`DeviceRegistryChanged`) to every active sibling;
//! send it in one urgent sync outside the timing gate; mark `relay_accepted`
//! only when the relay accepted the exact staged revocation for every active
//! non-pending sibling; then revoke locally and wipe.
//!
//! Stated limits:
//! - OQ4 / F6: `OtherDevicesTold` means the relay accepted the revocation. A
//!   sibling offline past relay retention does not learn of the removal.
//! - Decentralized last-two simultaneous removal: without a central relay lock,
//!   if the last two active devices independently invoke self-removal in the
//!   same unread 60s cohort tick before either can observe the other's write,
//!   both can wipe.

use std::collections::BTreeSet;

use super::super::error::{VauchiError, VauchiResult};
use super::ProfileEngine;
use crate::api::sync::DeviceSyncOrchestrator;
use crate::identity::DeviceRegistry;
use crate::storage::SelfRemovalState;
use crate::sync::SyncItem;

/// What removing the identity from this device achieved; the device is
/// wiped in every case.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceRemoval {
    /// The other devices were sent this device's revocation.
    OtherDevicesTold,
    /// The revocation could not be sent (offline). Without
    /// `wipe_if_not_told` the device is not wiped yet, so the user can try
    /// again or erase anyway; with it the device is wiped, and the user
    /// removes it from one of the other devices.
    OtherDevicesNotTold,
    /// Duress mode: the emergency wipe ran and nothing was sent.
    Wiped,
}

impl ProfileEngine {
    /// Completes an interrupted wipe on launch when a previous self-removal
    /// already persisted `relay_accepted = true` before crashing (Codex Review
    /// F5 / Redteam F5). Never runs in duress mode.
    pub(super) fn complete_accepted_self_removal_on_launch(&mut self) -> VauchiResult<()> {
        if self.in_duress_mode() {
            return Ok(());
        }
        let existing = self.storage.self_removal().load()?;
        if let Some(state) = existing
            && state.relay_accepted
        {
            self.save_revoked_registry_best_effort(&state.revoked_registry_json);
            self.perform_emergency_wipe(true)?;
        }
        Ok(())
    }

    /// Returns whether an own-device removal was started and persisted in
    /// `self_removal_state` without finishing its wipe yet (e.g. offline stop
    /// or crash mid-removal). Always returns `false` in duress mode.
    pub fn has_pending_self_removal(&self) -> VauchiResult<bool> {
        if self.in_duress_mode() {
            return Ok(false);
        }
        Ok(self.storage.self_removal().load()?.is_some())
    }

    /// Resumes an interrupted own-device removal recorded in
    /// `self_removal_state`: finishes wiping immediately if the relay already
    /// accepted the revocation before a crash, or retries tell-then-wipe
    /// otherwise. Returns `Ok(None)` if no removal is pending or in duress mode.
    pub fn resume_pending_self_removal(
        &mut self,
        wipe_if_not_told: bool,
    ) -> VauchiResult<Option<DeviceRemoval>> {
        if !self.has_pending_self_removal()? {
            return Ok(None);
        }
        self.remove_identity_from_this_device(wipe_if_not_told)
            .map(Some)
    }

    /// Tells the identity's other active devices that this device is leaving,
    /// waits for relay acceptance of the exact signed revocation (OQ4), then
    /// revokes locally and wipes this device; contacts and the relay are not
    /// told separately. When the sync cannot confirm relay acceptance it wipes
    /// only with `wipe_if_not_told`; a retry reuses (or reconciles against a
    /// newer stored registry) the durable `SelfRemovalState`. In duress mode it
    /// is the emergency wipe and sends nothing.
    ///
    /// The sync runs outside the timing gate (maintainer decision
    /// 2026-10-29): the revocation must leave before the wipe destroys the
    /// queue, and the device is gone right after.
    ///
    /// Errors, before wiping anything, if no identity is set or this is the
    /// identity's last active non-pending device (that is Leave Vauchi, #916).
    pub fn remove_identity_from_this_device(
        &mut self,
        wipe_if_not_told: bool,
    ) -> VauchiResult<DeviceRemoval> {
        if self.in_duress_mode() {
            self.perform_emergency_wipe(true)?;
            return Ok(DeviceRemoval::Wiped);
        }

        // Crash recovery after relay acceptance but before local wipe completed
        // (Codex F5 / Kimi F3): finish wiping immediately without re-sending.
        let existing_accepted = self.storage.self_removal().load()?;
        if let Some(existing) = existing_accepted
            && existing.relay_accepted
        {
            self.save_revoked_registry_best_effort(&existing.revoked_registry_json);
            self.perform_emergency_wipe(true)?;
            return Ok(DeviceRemoval::OtherDevicesTold);
        }

        // Fallback if a legacy caller already persisted own revocation into
        // `device_registry` without going through tell-first staging.
        if self.this_device_is_revoked()? {
            if !wipe_if_not_told {
                return Ok(DeviceRemoval::OtherDevicesNotTold);
            }
            self.perform_emergency_wipe(true)?;
            return Ok(DeviceRemoval::OtherDevicesNotTold);
        }

        let (state, reused) = self.prepare_or_reconcile_self_removal()?;
        // If an ordinary sync already published this exact staged revocation
        // to every target sibling, complete the wipe now without issuing a
        // same-minute replacement that could overwrite those relay slots
        // (Codex Review F3).
        if reused && self.self_removal_published_to_all_targets(&state)? {
            return self.finalize_accepted_self_removal(&state);
        }

        let now = self.clock.unix_seconds();
        let allow_same_tick_replacement = state.forced_tick != Some(now / 60);
        let sync_ok = self.sync_once_outside_the_gate_for_removal(allow_same_tick_replacement);

        // A remote `WipeThisDevice` received during the sync's read phase must
        // wipe immediately even if the subsequent outbound write failed
        // (Codex Review F6).
        if self.apply_pending_wipe()? {
            return Ok(DeviceRemoval::Wiped);
        }

        // Unconditionally re-check the last-device guard after the receive
        // phase committed, even when `sync_ok == false`, so `wipe_if_not_told`
        // cannot erase a device that just learned it is the last active one
        // (Codex Review F2 / Redteam F1).
        self.check_last_active_device_guard()?;

        let state = self.storage.self_removal().load()?.unwrap_or(state);
        let told = sync_ok && self.self_removal_published_to_all_targets(&state)?;
        if told {
            return self.finalize_accepted_self_removal(&state);
        }

        if !wipe_if_not_told {
            return Ok(DeviceRemoval::OtherDevicesNotTold);
        }
        self.save_revoked_registry_best_effort(&state.revoked_registry_json);
        self.perform_emergency_wipe(true)?;
        Ok(DeviceRemoval::OtherDevicesNotTold)
    }

    fn finalize_accepted_self_removal(
        &mut self,
        state: &SelfRemovalState,
    ) -> VauchiResult<DeviceRemoval> {
        let mut accepted = state.clone();
        accepted.relay_accepted = true;
        self.storage
            .self_removal()
            .save(&accepted, self.clock.unix_seconds())?;
        self.save_revoked_registry_best_effort(&accepted.revoked_registry_json);
        self.perform_emergency_wipe(true)?;
        Ok(DeviceRemoval::OtherDevicesTold)
    }

    /// Enforces `CannotRemoveLastDevice` against the current persisted
    /// registry after a sync's receive phase may have committed a sibling's
    /// concurrent revocation (Codex Review F2 / Redteam F1).
    fn check_last_active_device_guard(&self) -> VauchiResult<()> {
        let Some(identity) = self.identity.as_ref() else {
            return Ok(());
        };
        let Some(reg) = self
            .storage
            .device()
            .load_device_registry_if_own(identity)?
        else {
            return Ok(());
        };
        let own_id = *identity.device_id();
        let has_live_sibling = reg
            .active_devices()
            .into_iter()
            .any(|d| !d.pending && d.device_id != own_id);
        if !has_live_sibling {
            self.storage.self_removal().clear()?;
            return Err(VauchiError::InvalidState(format!(
                "Revoke failed: {:?}",
                crate::identity::DeviceError::CannotRemoveLastDevice
            )));
        }
        Ok(())
    }

    /// Loads or atomically stages/reconciles durable `SelfRemovalState` +
    /// `device_sync_pending` without marking this device revoked in
    /// `device_registry` yet (Codex F3 & F4). Returns `(state, reused)`.
    fn prepare_or_reconcile_self_removal(&self) -> VauchiResult<(SelfRemovalState, bool)> {
        let identity = self
            .identity
            .as_ref()
            .ok_or(VauchiError::IdentityNotInitialized)?;
        let own_id = *identity.device_id();
        let current_registry = self
            .storage
            .device()
            .load_own_device_registry(identity)?
            .ok_or_else(|| VauchiError::InvalidState("No device registry found".into()))?;
        let mut active_non_pending_siblings: Vec<[u8; 32]> = current_registry
            .active_devices()
            .into_iter()
            .filter(|d| !d.pending && d.device_id != own_id)
            .map(|d| d.device_id)
            .collect();
        active_non_pending_siblings.sort_unstable();

        let existing = self.storage.self_removal().load()?;
        let conflict_key = DeviceSyncOrchestrator::conflict_key(&SyncItem::DeviceRegistryChanged {
            registry_json: String::new(),
            version: 0,
        });
        if let Some(ref state) = existing
            && !active_non_pending_siblings.is_empty()
            && current_registry.version() < state.revoked_version
            && state.target_siblings == active_non_pending_siblings
            && self.pending_or_acked_exact_seq(state, &conflict_key)?
        {
            return Ok((state.clone(), true));
        }

        // Fresh removal or reconciliation after offline registry drift (e.g.
        // another device was linked or revoked while we were offline). Calling
        // `revoke_device` on the latest stored registry re-enforces
        // `CannotRemoveLastDevice` (Codex F4).
        let now = self.clock.unix_seconds();
        let mut revoked = current_registry.clone();
        revoked
            .revoke_device(&own_id, identity.signing_keypair(), now)
            .map_err(|e| VauchiError::InvalidState(format!("Revoke failed: {:?}", e)))?;
        let forced_tick = existing.as_ref().and_then(|s| s.forced_tick);

        let state = self.storage.with_transaction(|| {
            let pending_seq = DeviceSyncOrchestrator::stage_self_removal_revocation(
                &self.storage,
                identity,
                &current_registry,
                &revoked,
                now,
            )
            .map_err(|e| VauchiError::InvalidState(format!("Revoke failed: {e}")))?;
            let state = SelfRemovalState {
                revoked_registry_json: revoked.to_json(),
                revoked_version: revoked.version(),
                pending_seq,
                target_siblings: active_non_pending_siblings,
                relay_accepted: false,
                acked_siblings: BTreeSet::new(),
                forced_tick,
                created_at: now,
            };
            self.storage.self_removal().save(&state, now)?;
            Ok::<_, VauchiError>(state)
        })?;
        Ok((state, false))
    }

    fn pending_or_acked_exact_seq(
        &self,
        state: &SelfRemovalState,
        conflict_key: &str,
    ) -> VauchiResult<bool> {
        let pending = self.storage.sync().load_all_pending_items()?;
        Ok(state.target_siblings.iter().all(|sibling| {
            state.acked_siblings.contains(sibling)
                || pending.get(sibling).is_some_and(|rows| {
                    rows.iter()
                        .any(|(k, _, seq)| k == conflict_key && *seq == state.pending_seq)
                })
        }))
    }

    fn save_revoked_registry_best_effort(&self, revoked_registry_json: &str) {
        let Some(identity) = self.identity.as_ref() else {
            return;
        };
        let Ok(revoked) = DeviceRegistry::from_json(revoked_registry_json) else {
            return;
        };
        if !revoked.verify(&identity.signing_keypair().public_key()) {
            return;
        }
        let Ok(current) = self.storage.device().load_device_registry_if_own(identity) else {
            return;
        };
        if current.is_none_or(|c| revoked.version() > c.version())
            && let Err(err) = self.storage.device().save_device_registry(&revoked)
        {
            tracing::warn!(%err, "failed to save revoked device registry before wipe");
        }
    }

    /// Exact OQ4 publication predicate (Codex F3 / Kimi F1 & F2): returns
    /// `true` only if every live active non-pending sibling is covered by
    /// `state.target_siblings` and either sent a verified kind-4 ACK for
    /// `state.pending_seq` (`state.acked_siblings`) or has the exact
    /// `state.pending_seq` published in `StreamOutbox` (notice acked AND every
    /// content record acked, across all parts if multi-part). Never treats a
    /// missing, superseded, or unacked row as published.
    #[cfg(feature = "notice-core")]
    fn self_removal_published_to_all_targets(
        &self,
        state: &SelfRemovalState,
    ) -> VauchiResult<bool> {
        if state.target_siblings.is_empty() {
            return Ok(false);
        }
        self.check_last_active_device_guard()?;
        let conflict_key = DeviceSyncOrchestrator::conflict_key(&SyncItem::DeviceRegistryChanged {
            registry_json: String::new(),
            version: 0,
        });
        let live_registry = self
            .identity
            .as_ref()
            .and_then(|id| self.storage.device().load_device_registry_if_own(id).ok())
            .flatten();
        if let (Some(identity), Some(reg)) = (self.identity.as_ref(), live_registry.as_ref()) {
            let own_id = *identity.device_id();
            let has_uncovered_sibling = reg
                .active_devices()
                .into_iter()
                .filter(|d| !d.pending && d.device_id != own_id)
                .any(|d| !state.target_siblings.contains(&d.device_id));
            if has_uncovered_sibling {
                return Ok(false);
            }
        }
        let pending = self.storage.sync().load_all_pending_items()?;
        let sender = self.storage.stream().load_own_sync_sender()?;
        let outbox = self.storage.stream().load_outbox_snapshot()?.outbox;

        for sibling in &state.target_siblings {
            if let Some(ref reg) = live_registry
                && reg.find_device(sibling).is_none_or(|d| d.revoked)
            {
                continue;
            }
            if state.acked_siblings.contains(sibling) {
                continue;
            }
            let pending_row = pending
                .get(sibling)
                .and_then(|rows| rows.iter().find(|(k, _, _)| k == &conflict_key));
            match pending_row {
                Some((_, _, seq)) if *seq == state.pending_seq => {}
                _ => return Ok(false),
            }
            let dir = crate::notice::stream::StreamDirectionId::OwnDevice(*sibling);
            if !own_item_published_for_sibling(
                &sender,
                &outbox,
                *sibling,
                &dir,
                &conflict_key,
                state.pending_seq,
            ) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    #[cfg(not(feature = "notice-core"))]
    fn self_removal_published_to_all_targets(
        &self,
        _state: &SelfRemovalState,
    ) -> VauchiResult<bool> {
        Ok(false)
    }

    fn this_device_is_revoked(&self) -> VauchiResult<bool> {
        let Some(identity) = self.identity.as_ref() else {
            return Ok(false);
        };
        Ok(self
            .storage
            .device()
            .load_device_registry_if_own(identity)?
            .and_then(|registry| {
                registry
                    .find_device(identity.device_id())
                    .map(|device| device.revoked)
            })
            .unwrap_or(false))
    }

    #[cfg(feature = "network-http")]
    pub(super) fn sync_once_outside_the_gate(&mut self) -> bool {
        if self.config.offline {
            return false;
        }
        if !self.has_ohttp_key() && self.connect().is_err() {
            return false;
        }
        self.relay().next_sync_allowed = None;
        matches!(
            self.sync(),
            Ok(super::VauchiSyncOutcome::Ok { ref errors, .. }) if errors.is_empty()
        )
    }

    #[cfg(not(feature = "network-http"))]
    pub(super) fn sync_once_outside_the_gate(&mut self) -> bool {
        false
    }

    #[cfg(all(feature = "network-http", feature = "notice-core"))]
    fn sync_once_outside_the_gate_for_removal(
        &mut self,
        allow_same_tick_replacement: bool,
    ) -> bool {
        if self.config.offline {
            return false;
        }
        if !self.has_ohttp_key() && self.connect().is_err() {
            return false;
        }
        self.relay().next_sync_allowed = None;
        let outcome = self.run_with_ohttp_key_retry(|engine| {
            engine.sync_cohort_for_self_removal(allow_same_tick_replacement)
        });
        if matches!(
            outcome,
            Err(VauchiError::Storage(
                crate::storage::StorageError::NoticeStateUntrusted
            ))
        ) {
            self.notice_state_untrusted = true;
        }
        matches!(
            outcome,
            Ok(super::VauchiSyncOutcome::Ok { ref errors, .. }) if errors.is_empty()
        )
    }

    #[cfg(not(all(feature = "network-http", feature = "notice-core")))]
    fn sync_once_outside_the_gate_for_removal(
        &mut self,
        _allow_same_tick_replacement: bool,
    ) -> bool {
        false
    }
}

#[cfg(feature = "notice-core")]
fn own_item_published_for_sibling(
    sender: &crate::notice::stream::OwnSyncSenderState,
    outbox: &crate::notice::stream::StreamOutbox,
    sibling: [u8; 32],
    dir: &crate::notice::stream::StreamDirectionId,
    conflict_key: &str,
    pending_seq: u64,
) -> bool {
    if let Some(stream_seq) = sender.singles.get(&sibling).and_then(|entries| {
        entries
            .iter()
            .find(|s| s.conflict_key == conflict_key && s.pending_seq == pending_seq)
            .map(|s| s.stream_seq)
    }) {
        return outbox.is_entry_published(dir, stream_seq);
    }
    sender
        .transfers
        .values()
        .find(|t| t.conflict_key == conflict_key && t.origin_seq == pending_seq)
        .and_then(|transfer| {
            let progress = transfer.recipients.get(&sibling)?;
            if progress.next_part != transfer.part_count {
                return Some(false);
            }
            if progress.in_flight.len() != usize::from(transfer.part_count) {
                return Some(false);
            }
            Some(
                progress
                    .in_flight
                    .keys()
                    .all(|&seq| outbox.is_entry_published(dir, seq)),
            )
        })
        .unwrap_or(false)
}
