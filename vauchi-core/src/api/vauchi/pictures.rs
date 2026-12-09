// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Post-link picture delivery, owed-picture resolution, host burst-remainder
//! draining, and `PictureRequest` handling (vauchi/private#1486 / #1528,
//! Slice 9e, Consult `r26120805465367373` F1–F6).

use sha2::{Digest, Sha256};

use crate::api::sync::DeviceSyncOrchestrator;
use crate::card::{ContactCard, MAX_AVATAR_SIZE};
use crate::exchange::BurstPictureItem;
use crate::identity::Identity;
use crate::storage::{Storage, StorageError};
use crate::sync::{
    FieldStamp, MAX_PICTURE_REQUEST_TARGETS, OwedPictureRef, PictureTarget, SyncItem,
    next_monotonic_stamp, within_ceiling,
};

use super::super::error::{VauchiError, VauchiResult};
use super::ProfileEngine;
use super::sync_apply::group_if_present;

/// Looks up the current stored picture bytes (if any) for `target`.
pub(crate) fn load_current_picture_bytes(
    storage: &Storage,
    target: &PictureTarget,
) -> Result<Option<Vec<u8>>, StorageError> {
    match target {
        PictureTarget::OwnCard => Ok(storage
            .contacts()
            .load_own_card()?
            .and_then(|c| c.avatar().map(<[u8]>::to_vec))
            .filter(|b| !b.is_empty())),
        PictureTarget::Group(id) => Ok(group_if_present(storage.labels().load_group(id))?
            .and_then(|group| group.avatar_override().map(<[u8]>::to_vec))
            .filter(|b| !b.is_empty())),
        PictureTarget::Contact(id) | PictureTarget::ImportedContact(id) => Ok(storage
            .contacts()
            .load_contact(id)?
            .and_then(|c| c.card().avatar().map(<[u8]>::to_vec))
            .filter(|b| !b.is_empty())),
    }
}

/// Computes the current SHA-256 hash of `target`'s stored picture (`None` if
/// absent or removed).
pub(crate) fn current_picture_hash(
    storage: &Storage,
    target: &PictureTarget,
) -> Result<Option<[u8; 32]>, StorageError> {
    Ok(load_current_picture_bytes(storage, target)?.map(|bytes| Sha256::digest(&bytes).into()))
}

/// Builds a live [`BurstPictureItem`] from current storage for `target`
/// (Consult F1/F2):
/// - If unchanged from `fallback_owed`, preserves the snapshot hash and stamp.
/// - If replaced since the snapshot, sends the current bytes with a strictly
///   newer monotonic stamp so B supersedes A.
/// - If removed since the snapshot, emits an explicit removal (`bytes: []`,
///   `hash: [0; 32]`, monotonic stamp > `fallback_owed.stamp`) so the joiner
///   clears the picture and its owed row (unblocking `OwnCard` publication).
pub(crate) fn build_live_picture_item(
    storage: &Storage,
    host_device_id: [u8; 32],
    fallback_owed: &OwedPictureRef,
    now: u64,
) -> Result<Option<BurstPictureItem>, StorageError> {
    let mut stamps = storage.sync().load_field_timestamps()?;
    let key = fallback_owed.target.conflict_key();
    let stored_stamp = stamps.get(&key).copied();
    let owed_stamp = within_ceiling(Some(fallback_owed.stamp));
    let floor_stamp = stored_stamp.max(owed_stamp);

    if let Some(bytes) = load_current_picture_bytes(storage, &fallback_owed.target)? {
        let hash: [u8; 32] = Sha256::digest(&bytes).into();
        let own = fallback_owed.target == PictureTarget::OwnCard;
        let stamp = if own && hash == fallback_owed.hash {
            stamp_for_asked_bytes(
                storage,
                &mut stamps,
                key,
                stored_stamp,
                owed_stamp,
                host_device_id,
                now,
            )?
        } else if hash == fallback_owed.hash
            && let Some(s) = stored_stamp.or(owed_stamp)
        {
            s
        } else if let Some(s) = stored_stamp.filter(|s| owed_stamp.is_none_or(|owed| *s > owed)) {
            // Live bytes already have a recorded stamp strictly newer than the
            // snapshot reference: reuse it directly so a frozen clock does not
            // steal the next edit's monotonic stamp (Redteam F4).
            s
        } else {
            stamp_anew(storage, &mut stamps, key, floor_stamp, host_device_id, now)?
        };
        Ok(Some(BurstPictureItem {
            target: fallback_owed.target.clone(),
            hash,
            stamp,
            bytes,
        }))
    } else if storage.owed_pictures().is_owed(&fallback_owed.target)? {
        // Host itself still owes this picture (e.g., tablet linked laptop
        // before receiving the picture from phone): do not emit a false
        // removal (Redteam F3).
        Ok(None)
    } else {
        let stamp =
            if let Some(s) = stored_stamp.filter(|s| owed_stamp.is_none_or(|owed| *s > owed)) {
                s
            } else {
                stamp_anew(storage, &mut stamps, key, floor_stamp, host_device_id, now)?
            };
        Ok(Some(BurstPictureItem {
            target: fallback_owed.target.clone(),
            hash: [0u8; 32],
            stamp,
            bytes: Vec::new(),
        }))
    }
}

/// A stamp newer than `floor` for the picture under `key`, stored before it
/// is sent: a stamp sent and not stored would be minted again by the next
/// local edit (ADR-020 amendment of 2026-12-09).
fn stamp_anew(
    storage: &Storage,
    stamps: &mut std::collections::HashMap<String, FieldStamp>,
    key: String,
    floor: Option<FieldStamp>,
    own_device_id: [u8; 32],
    now: u64,
) -> Result<FieldStamp, StorageError> {
    let stamp = next_monotonic_stamp(floor, own_device_id, now);
    stamps.insert(key, stamp);
    storage.sync().save_field_timestamps(stamps)?;
    Ok(stamp)
}

/// The stamp the exact bytes of the own picture someone asked for go out
/// under: the higher of the stamp stored for them and the usable stamp they
/// were asked under, stored first when it is not the stored one, and minted
/// and stored only when neither exists. The bytes keep the place the asker
/// knows them by, and this device's next edit goes above it (R1 and R3 of
/// rule 4 of the own-device stamps design; vauchi/private#1486, gate-4 red
/// team Codex F1 and F4).
fn stamp_for_asked_bytes(
    storage: &Storage,
    stamps: &mut std::collections::HashMap<String, FieldStamp>,
    key: String,
    stored: Option<FieldStamp>,
    asked: Option<FieldStamp>,
    own_device_id: [u8; 32],
    now: u64,
) -> Result<FieldStamp, StorageError> {
    let stored = within_ceiling(stored);
    match stored.max(asked) {
        Some(known) if Some(known) == stored => Ok(known),
        Some(known) => {
            stamps.insert(key, known);
            storage.sync().save_field_timestamps(stamps)?;
            Ok(known)
        }
        None => stamp_anew(storage, stamps, key, None, own_device_id, now),
    }
}

/// Drains every remaining `active = 1` row in `host_link_owed_pictures` for
/// `device_id` into recipient-specific `SyncItem::PictureDelivered` rows in
/// `device_sync_pending` atomically in one SQLite transaction (Consult F2).
///
/// Never call in duress mode (T54).
pub(crate) fn drain_host_owed_pictures_to_stream(
    storage: &Storage,
    device_id: &[u8; 32],
    now: u64,
) -> Result<usize, StorageError> {
    storage.with_transaction(|| {
        let owed = storage.owed_pictures().list_active_host_owed(device_id)?;
        if owed.is_empty() {
            return Ok(0);
        }
        let Some(identity_bytes) = storage.identity().load_identity()? else {
            storage
                .owed_pictures()
                .clear_host_owed_for_device(device_id)?;
            return Ok(0);
        };
        let identity = Identity::from_storage_bytes(&identity_bytes, now)
            .map_err(|e| StorageError::InvalidData(e.to_string()))?;
        let Some(registry) = storage.device().load_device_registry_if_own(&identity)? else {
            storage
                .owed_pictures()
                .clear_host_owed_for_device(device_id)?;
            return Ok(0);
        };
        let is_active = registry
            .find_device(device_id)
            .is_some_and(|d| d.is_active() && !d.pending);
        if !is_active {
            storage
                .owed_pictures()
                .clear_host_owed_for_device(device_id)?;
            return Ok(0);
        }
        let mut orchestrator =
            DeviceSyncOrchestrator::load(storage, identity.create_device_info(now), registry)
                .map_err(|e| StorageError::Serialization(e.to_string()))?;
        let host_id = *identity.device_id();
        let mut queued = 0usize;
        for reference in &owed {
            let Some(live) = build_live_picture_item(storage, host_id, reference, now)? else {
                continue;
            };
            let item = SyncItem::PictureDelivered {
                target: live.target,
                hash: live.hash,
                stamp: live.stamp,
                bytes: live.bytes,
                timestamp: live.stamp.timestamp,
            };
            orchestrator
                .enqueue_pending_item_for_device(device_id, item)
                .map_err(|e| StorageError::Serialization(e.to_string()))?;
            queued = queued.saturating_add(1);
        }
        storage
            .owed_pictures()
            .clear_host_owed_for_device(device_id)?;
        Ok(queued)
    })
}

impl ProfileEngine {
    /// Whether this device still owes its own contact-card picture from a
    /// recent device link (T52, T65, T69).
    pub fn is_own_picture_owed(&self) -> VauchiResult<bool> {
        self.is_picture_owed(&PictureTarget::OwnCard)
    }

    /// Whether `target` is currently owed on this device (returns `false` in
    /// duress mode).
    pub fn is_picture_owed(&self, target: &PictureTarget) -> VauchiResult<bool> {
        if self.in_duress_mode() {
            return Ok(false);
        }
        Ok(self.storage.owed_pictures().is_owed(target)?)
    }

    /// Whether this device owes its own picture AND has no remaining active
    /// sibling device that can deliver it (T69: prompts the user to pick a
    /// picture again or continue without one).
    pub fn own_picture_owed_without_siblings(&self) -> VauchiResult<bool> {
        if !self.is_own_picture_owed()? {
            return Ok(false);
        }
        let Some(identity) = self.identity.as_ref() else {
            return Ok(false);
        };
        let has_sibling = self
            .storage
            .device()
            .load_device_registry_if_own(identity)?
            .is_some_and(|reg| {
                reg.active_devices()
                    .iter()
                    .any(|d| d.device_id != *identity.device_id() && !d.pending)
            });
        Ok(!has_sibling)
    }

    /// Lists all pictures currently owed by this device (for diagnostics/tests).
    pub fn list_owed_pictures(&self) -> VauchiResult<Vec<OwedPictureRef>> {
        if self.in_duress_mode() {
            return Ok(Vec::new());
        }
        Ok(self.storage.owed_pictures().list_owed()?)
    }

    /// Sets the user's own card picture (normalized to WebP <= 8 KiB), clears
    /// any owed own-picture reference, journals `PictureDelivered { target:
    /// OwnCard }` (or matching duress cover), and arms repropagation (T69).
    pub fn set_own_avatar(&self, avatar_bytes: &[u8]) -> VauchiResult<()> {
        let mut card = self
            .storage
            .own_card()
            .load()?
            .ok_or(VauchiError::IdentityNotInitialized)?;
        card.set_avatar(avatar_bytes.to_vec())
            .map_err(VauchiError::from)?;
        let _ = self.update_own_card(&card)?;
        Ok(())
    }

    /// Explicitly resolves an owed own picture by continuing without one (T69,
    /// OQ15): clears the own avatar, removes the `OwnCard` owed reference,
    /// journals explicit own-picture removal to any remaining siblings, and
    /// unblocks own-card publication to contacts.
    pub fn continue_without_own_picture(&self) -> VauchiResult<()> {
        self.run_with_staged_sync(|| {
            let mut card = self
                .storage
                .own_card()
                .load()?
                .ok_or(VauchiError::IdentityNotInitialized)?;
            let had_avatar = card.avatar().is_some();
            card.clear_avatar();
            self.storage.own_card().save(&card)?;
            let owed = !self.in_duress_mode()
                && self
                    .storage
                    .owed_pictures()
                    .is_owed(&PictureTarget::OwnCard)?;
            self.mark_own_card_repropagate()?;
            let item = if had_avatar || owed {
                Some(self.build_own_picture_sync_item(None)?)
            } else {
                None
            };
            Ok(((), item))
        })
    }

    /// Builds a strictly monotonic `SyncItem::PictureDelivered { target: OwnCard }`
    /// for either a new normalized avatar (`Some(bytes)`) or explicit removal
    /// (`None`), advancing `field_timestamps["picture:own"]` above every
    /// stamp this device stores or owes for it, and settling the owed row
    /// (Consult F1; R2 of rule 4 of the own-device stamps design,
    /// vauchi/private#1486, gate-5 red team Codex F3). Under duress the
    /// stamp is computed and nothing is written.
    pub(super) fn build_own_picture_sync_item(
        &self,
        avatar_bytes: Option<&[u8]>,
    ) -> VauchiResult<SyncItem> {
        let own_device_id = self
            .identity
            .as_ref()
            .map(|id| *id.device_id())
            .unwrap_or([0u8; 32]);
        let now = self.now_timestamp();
        let target = PictureTarget::OwnCard;
        let key = target.conflict_key();
        let mut stamps = self.storage.sync().load_field_timestamps()?;
        let owed = if self.in_duress_mode() {
            None
        } else {
            self.storage
                .owed_pictures()
                .load_owed(&target)?
                .map(|owed| owed.stamp)
        };
        let floor = within_ceiling(stamps.get(&key).copied()).max(within_ceiling(owed));
        let stamp = next_monotonic_stamp(floor, own_device_id, now);
        if !self.in_duress_mode() {
            stamps.insert(key, stamp);
            self.storage.sync().save_field_timestamps(&stamps)?;
            let _ = self.storage.owed_pictures().remove_owed(&target)?;
        }
        let (hash, bytes) = match avatar_bytes {
            Some(b) if !b.is_empty() => (Sha256::digest(b).into(), b.to_vec()),
            _ => ([0u8; 32], Vec::new()),
        };
        Ok(SyncItem::PictureDelivered {
            target,
            hash,
            stamp,
            bytes,
            timestamp: stamp.timestamp,
        })
    }

    /// Applies one picture delivery (from either the post-Ack burst or the
    /// own-device stream) inside the caller's open SQLite transaction
    /// (Consult F1, F2; T49–T54, T65, T67).
    ///
    /// Returns `Ok(true)` when the delivery was accepted and applied, `Ok(false)`
    /// when dropped (duress mode, not owed, older stamp, or invalid bytes).
    pub fn apply_picture_delivery(
        &self,
        target: &PictureTarget,
        hash: [u8; 32],
        stamp: FieldStamp,
        bytes: &[u8],
    ) -> VauchiResult<bool> {
        // T54: a device under duress never applies real picture deliveries to
        // what it shows or mutates real owed rows.
        if self.in_duress_mode() || stamp.timestamp > crate::sync::STAMP_CEILING {
            return Ok(false);
        }
        let is_removal = bytes.is_empty();
        if is_removal {
            if hash != [0u8; 32] {
                return Ok(false);
            }
        } else {
            if bytes.len() > MAX_AVATAR_SIZE {
                return Ok(false);
            }
            let actual: [u8; 32] = Sha256::digest(bytes).into();
            if actual != hash {
                return Ok(false);
            }
            // Validate normalized WebP payload before mutating storage.
            let mut probe = ContactCard::new("probe");
            if probe.set_validated_avatar(bytes.to_vec()).is_err() {
                return Ok(false);
            }
        }

        let key = target.conflict_key();
        let owed = self.storage.owed_pictures().load_owed(target)?;
        let mut stamps = self.storage.sync().load_field_timestamps()?;
        let stored_stamp = stamps.get(&key).copied();

        match owed {
            Some(owed_ref) => {
                // Consult F1: settle owed picture when EITHER:
                // - exact hash match (any sibling holding the exact owed A), OR
                // - strictly newer stamp (B supersedes A, including explicit removal).
                // An owed stamp above the ceiling reads as none (rule 1,
                // ADR-020 amendment of 2026-12-09): any valid one supersedes it.
                let owed_stamp = within_ceiling(Some(owed_ref.stamp));
                let exact_match = !is_removal && hash == owed_ref.hash;
                let strictly_newer = owed_stamp.is_none_or(|owed| stamp > owed);
                if !exact_match && !strictly_newer {
                    return Ok(false);
                }
                if stored_stamp.is_some_and(|prev| !exact_match && stamp <= prev) {
                    return Ok(false);
                }
                if !self.install_picture_bytes(target, bytes)? {
                    // Target no longer exists (e.g. contact/group deleted);
                    // still clear the stale owed row so it never loops.
                    let _ = self.storage.owed_pictures().remove_owed(target)?;
                    return Ok(false);
                }
                let _ = self.storage.owed_pictures().remove_owed(target)?;
                let winning = owed_stamp.map_or(stamp, |owed| stamp.max(owed));
                stamps.insert(key, winning);
                self.storage.sync().save_field_timestamps(&stamps)?;
                if matches!(target, PictureTarget::OwnCard) {
                    self.mark_own_card_repropagate()?;
                }
                Ok(true)
            }
            None => {
                // Plan §10.1: for contacts, imported contacts, and groups, a
                // delivery for a target that owes nothing is dropped (T51,
                // burst duplicates). For OwnCard, PictureDelivered is also the
                // ongoing own-picture producer ordered by LWW stamp.
                if !matches!(target, PictureTarget::OwnCard) {
                    return Ok(false);
                }
                if stored_stamp.is_some_and(|prev| stamp <= prev) {
                    return Ok(false);
                }
                if !self.install_picture_bytes(target, bytes)? {
                    return Ok(false);
                }
                stamps.insert(key, stamp);
                self.storage.sync().save_field_timestamps(&stamps)?;
                self.mark_own_card_repropagate()?;
                Ok(true)
            }
        }
    }

    fn install_picture_bytes(&self, target: &PictureTarget, bytes: &[u8]) -> VauchiResult<bool> {
        match target {
            PictureTarget::OwnCard => {
                let Some(mut card) = self.storage.contacts().load_own_card()? else {
                    return Ok(false);
                };
                if bytes.is_empty() {
                    card.clear_avatar();
                } else {
                    card.set_validated_avatar(bytes.to_vec())
                        .map_err(VauchiError::from)?;
                }
                self.storage.contacts().save_own_card(&card)?;
                Ok(true)
            }
            PictureTarget::Group(id) => {
                let Some(mut group) = group_if_present(self.storage.labels().load_group(id))?
                else {
                    return Ok(false);
                };
                let avatar_opt = (!bytes.is_empty()).then(|| bytes.to_vec());
                group
                    .set_validated_avatar_override(avatar_opt, group.modified_at())
                    .map_err(|e| VauchiError::InvalidState(e.to_string()))?;
                self.storage.labels().save_group(&group)?;
                Ok(true)
            }
            PictureTarget::Contact(id) | PictureTarget::ImportedContact(id) => {
                let Some(mut contact) = self.storage.contacts().load_contact(id)? else {
                    return Ok(false);
                };
                let mut card = contact.card().clone();
                if bytes.is_empty() {
                    card.clear_avatar();
                } else {
                    card.set_validated_avatar(bytes.to_vec())
                        .map_err(VauchiError::from)?;
                }
                contact.update_card(card, self.now_timestamp());
                self.storage.contacts().save_contact(&contact)?;
                Ok(true)
            }
        }
    }

    /// Queues a `SyncItem::PictureRequest` to active siblings if this device
    /// still holds owed pictures and has not yet requested at the current
    /// registry version (T53).
    pub(crate) fn queue_owed_picture_request_if_needed(&self, force: bool) -> VauchiResult<bool> {
        if self.in_duress_mode() {
            return Ok(false);
        }
        let Some(identity) = self.identity.as_ref() else {
            return Ok(false);
        };
        let owed = self.storage.owed_pictures().list_owed()?;
        if owed.is_empty() {
            return Ok(false);
        }
        let Some(registry) = self
            .storage
            .device()
            .load_device_registry_if_own(identity)?
        else {
            return Ok(false);
        };
        let has_active_sibling = registry
            .active_devices()
            .iter()
            .any(|d| d.device_id != *identity.device_id() && !d.pending);
        if !has_active_sibling {
            return Ok(false);
        }
        let reg_ver = registry.version();
        let targets = self.storage.owed_pictures().list_unrequested_owed(
            reg_ver,
            force,
            MAX_PICTURE_REQUEST_TARGETS,
        )?;
        if targets.is_empty() {
            return Ok(false);
        }
        let target_ids: Vec<PictureTarget> = targets.iter().map(|r| r.target.clone()).collect();
        let item = SyncItem::PictureRequest {
            requester_device_id: *identity.device_id(),
            targets,
            timestamp: self.now_timestamp(),
        };
        self.record_sync_item(item)?;
        self.storage
            .owed_pictures()
            .mark_owed_requested(&target_ids, reg_ver)?;
        self.storage
            .device_link_ceremony()
            .record_picture_request_version(reg_ver)?;
        Ok(true)
    }

    /// Answers an incoming `SyncItem::PictureRequest` from `requester_device_id`
    /// by queuing recipient-specific `SyncItem::PictureDelivered` rows for each
    /// requested target whose picture this device holds (T53, Consult F1/F2).
    pub(super) fn answer_picture_request(
        &self,
        requester_device_id: &[u8; 32],
        targets: &[OwedPictureRef],
    ) -> VauchiResult<usize> {
        if self.in_duress_mode() {
            return Ok(0);
        }
        let Some(identity) = self.identity.as_ref() else {
            return Ok(0);
        };
        if requester_device_id == identity.device_id() {
            return Ok(0);
        }
        let Some(registry) = self
            .storage
            .device()
            .load_device_registry_if_own(identity)?
        else {
            return Ok(0);
        };
        let is_active_requester = registry
            .find_device(requester_device_id)
            .is_some_and(|d| d.is_active());
        if !is_active_requester {
            return Ok(0);
        }
        let now = self.now_timestamp();
        let mut orchestrator =
            DeviceSyncOrchestrator::load(&self.storage, identity.create_device_info(now), registry)
                .map_err(|e| VauchiError::from_device_sync("load orchestrator", e))?;
        let mut stamps = self.storage.sync().load_field_timestamps()?;
        let mut answered = 0usize;

        for req in targets.iter().take(MAX_PICTURE_REQUEST_TARGETS) {
            if req.validate().is_err() {
                continue;
            }
            let Some(bytes) = load_current_picture_bytes(&self.storage, &req.target)? else {
                continue;
            };
            if bytes.len() > MAX_AVATAR_SIZE {
                continue;
            }
            let hash: [u8; 32] = Sha256::digest(&bytes).into();
            let stored_stamp = stamps.get(&req.target.conflict_key()).copied();
            // Answer when we hold the exact requested hash OR a strictly newer revision.
            let requested = within_ceiling(Some(req.stamp));
            let can_satisfy = hash == req.hash
                || stored_stamp.is_some_and(|s| requested.is_none_or(|requested| s > requested));
            if !can_satisfy {
                continue;
            }
            // A reply sends what is held under the stamp stored for it: a
            // stamp minted here and not stored would be minted again by the
            // next local edit (ADR-020 amendment of 2026-12-09).
            let stamp = if req.target == PictureTarget::OwnCard {
                // Newer bytes than those asked for go out under the stamp
                // stored for them, which `can_satisfy` found above the
                // requested one.
                match stored_stamp {
                    Some(stamp) if hash != req.hash => stamp,
                    _ => stamp_for_asked_bytes(
                        &self.storage,
                        &mut stamps,
                        req.target.conflict_key(),
                        stored_stamp,
                        requested,
                        *identity.device_id(),
                        now,
                    )?,
                }
            } else {
                match stored_stamp.or(requested) {
                    Some(stamp) => stamp,
                    None => stamp_anew(
                        &self.storage,
                        &mut stamps,
                        req.target.conflict_key(),
                        None,
                        *identity.device_id(),
                        now,
                    )?,
                }
            };
            let item = SyncItem::PictureDelivered {
                target: req.target.clone(),
                hash,
                stamp,
                bytes,
                timestamp: stamp.timestamp,
            };
            orchestrator
                .enqueue_pending_item_for_device(requester_device_id, item)
                .map_err(|e| VauchiError::from_device_sync("queue picture response", e))?;
            answered = answered.saturating_add(1);
        }
        Ok(answered)
    }
}

// INLINE_TEST_REQUIRED: build_live_picture_item is crate-private and reached in tests only through a full device link.
#[cfg(test)]
#[path = "pictures_tests.rs"]
mod tests;
