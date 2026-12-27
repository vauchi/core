// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Password full-backup capture and atomic restoration.

use crate::api::{AuthResult, VauchiError, VauchiResult};
use crate::backup::snapshot::{self, BackupSnapshot, DuressSection, Payload};
use crate::card::ContactCard;
use crate::identity::{DeviceInfo, DeviceNumber, DeviceRegistry, Identity};

use super::ProfileEngine;

impl ProfileEngine {
    /// Exports an encrypted v6 password backup, including sharing choices.
    ///
    /// Returns hex-encoded bytes. Readers predating v6 reject this format.
    pub fn export_full_backup(&self, password: &str) -> VauchiResult<String> {
        let identity = self
            .identity
            .as_ref()
            .ok_or(VauchiError::IdentityNotInitialized)?;
        self.refuse_reused_passwords(&[password])?;
        // The same gate as the identity-only export: this file holds every
        // contact's shared key, so it must not be weaker (private#891).
        validate_backup_password(password)?;
        let snapshot = self.real_snapshot(identity)?;
        let blob = snapshot::encode(&snapshot, password).map_err(backup_error)?;
        Ok(self.finish_export(&blob))
    }

    /// Exports a v7 backup whose second payload opens with
    /// `decoy_password` and holds the decoy profile only (ADR-080 point 7).
    /// Only the real profile with a duress PIN has a decoy to export; a
    /// duress session is refused with the same error as an install
    /// without a duress PIN.
    pub fn export_full_backup_with_decoy(
        &self,
        password: &str,
        decoy_password: &str,
    ) -> VauchiResult<String> {
        let config = match self.password_config()? {
            Some(config) if !self.is_mask() && config.duress_enabled() => config,
            _ => return Err(no_decoy_to_export()),
        };
        let identity = self
            .identity
            .as_ref()
            .ok_or(VauchiError::IdentityNotInitialized)?;
        self.refuse_reused_passwords(&[password, decoy_password])?;
        validate_backup_password(password)?;
        validate_backup_password(decoy_password)?;
        let real = self.real_snapshot(identity)?;
        let decoy = BackupSnapshot::capture_decoy(
            &self.storage,
            &config,
            identity.display_name(),
            self.clock.unix_seconds(),
        )?;
        decoy.validate().map_err(backup_error)?;
        let blob = snapshot::encode_with_decoy(
            &Payload {
                snapshot: &real,
                password,
            },
            Some(&Payload {
                snapshot: &decoy,
                password: decoy_password,
            }),
        )
        .map_err(backup_error)?;
        Ok(self.finish_export(&blob))
    }

    /// The snapshot of the profile in front, with its duress section. On
    /// the mask, the export is shaped as a decoy payload is: locked with
    /// the duress PIN, with a fresh mask and no duress, so a backup made
    /// under duress restores as a decoy backup does (ADR-080 point 7).
    fn real_snapshot(&self, identity: &Identity) -> VauchiResult<BackupSnapshot> {
        let now = self.clock.unix_seconds();
        let config = self.password_config()?;
        let snapshot = match config {
            Some(config) if self.is_mask() => {
                BackupSnapshot::capture_decoy(&self.storage, &config, identity.display_name(), now)?
            }
            Some(config) => {
                let mut snapshot =
                    BackupSnapshot::capture(&self.storage, identity, now).map_err(backup_error)?;
                snapshot.duress = Some(DuressSection::capture(&self.storage, &config)?);
                snapshot
            }
            None => BackupSnapshot::capture(&self.storage, identity, now).map_err(backup_error)?,
        };
        snapshot.validate().map_err(backup_error)?;
        Ok(snapshot)
    }

    /// Refuses backup passwords that unlock this install, or that equal
    /// each other, since one guess would then open two layers (ADR-080
    /// point 7, D3). It runs before the strength check, so a duress PIN is
    /// refused for reuse under duress just as the app password is on the
    /// real profile.
    fn refuse_reused_passwords(&self, passwords: &[&str]) -> VauchiResult<()> {
        let config = self.password_config()?;
        let unlocks = |password: &str| {
            config
                .as_ref()
                .is_some_and(|c| !matches!(c.verify(password), AuthResult::Invalid))
        };
        let repeated = passwords
            .iter()
            .enumerate()
            .any(|(i, p)| passwords.iter().skip(i + 1).any(|q| q == p));
        if repeated || passwords.iter().any(|p| unlocks(p)) {
            return Err(VauchiError::Configuration(
                "Export failed: a backup password must differ from the app password, \
                 the duress PIN and the other backup password"
                    .into(),
            ));
        }
        Ok(())
    }

    fn finish_export(&self, blob: &[u8]) -> String {
        // The completion timestamp is a UX hint, not part of backup integrity.
        #[allow(clippy::let_underscore_must_use)]
        let _ = self.record_backup_completed();
        hex::encode(blob)
    }

    /// Restores a password backup of either kind onto a fresh installation.
    ///
    /// The file's first byte says which kind it is: an identity-only backup
    /// starts with `0x02`, a full backup with another version. The app's
    /// restore screens do not ask, so they call this (vauchi/private#1301).
    pub fn import_password_backup(
        &mut self,
        backup_data: &str,
        password: &str,
    ) -> VauchiResult<()> {
        if self.identity.is_some() || self.storage.root_delegated_own().load_record()?.is_some() {
            return Err(VauchiError::AlreadyInitialized);
        }
        if is_identity_only_backup(backup_data) {
            self.import_backup(backup_data, password)
        } else {
            self.import_full_backup(backup_data, password)
        }
    }

    /// Atomically restores a password backup onto a fresh installation.
    ///
    /// Accepts v6 and legacy v3; missing legacy privacy state cannot be recovered.
    pub fn import_full_backup(&mut self, backup_data: &str, password: &str) -> VauchiResult<()> {
        if self.identity.is_some() || self.storage.root_delegated_own().load_record()?.is_some() {
            return Err(VauchiError::AlreadyInitialized);
        }
        let bytes = crate::backup::decode_full_backup_hex(backup_data).map_err(backup_error)?;
        let snapshot = snapshot::decode(&bytes, password).map_err(backup_error)?;
        let contacts = snapshot.validate().map_err(backup_error)?;
        let groups = snapshot.restore_groups();
        let seed = crate::backup::extract_master_seed(&snapshot.identity).map_err(backup_error)?;
        let now = self.clock.unix_seconds();
        let backed_up_device = device_id_at(
            &seed,
            snapshot.identity.device_number().map_err(backup_error)?,
        );
        let backed_up_registry = registry_signed_by(&seed, snapshot.device_registry.clone());
        // The restored install is a new device of the identity: signing as
        // the backed-up one with a fresh key would make every contact that
        // pinned that device refuse its deltas for good (vauchi/private#1247).
        let identity = Identity::from_device_link(
            *seed,
            snapshot.identity.display_name.clone(),
            restored_device_number(&seed, backed_up_registry.as_ref()),
            snapshot.identity.device_name.clone(),
            now,
        );
        let fallback_card = ContactCard::new(identity.display_name());
        let own_card = snapshot.own_card.as_ref().unwrap_or(&fallback_card);

        self.storage
            .with_backup_restore(|storage| -> VauchiResult<()> {
                // Startup loads the storage encoding without the user's backup password.
                storage.identity().save(&identity)?;
                storage.contacts().save_own_card(own_card)?;
                for contact in &contacts {
                    storage.contacts().save_contact(contact)?;
                }
                for routing in &snapshot.contact_routing {
                    let contact = contacts
                        .iter()
                        .find(|contact| contact.id() == routing.contact_id)
                        .ok_or_else(|| {
                            VauchiError::InvalidState(
                                "backup routing names an unknown contact".into(),
                            )
                        })?;
                    let owner = contact.public_key().ok_or_else(|| {
                        VauchiError::InvalidState("backup routing names no identity".into())
                    })?;
                    storage.device().save_contact_device_registry(
                        &routing.contact_id,
                        &routing.registry,
                        owner,
                        u64::MAX,
                    )?;
                    storage
                        .device()
                        .save_contact_device_pins(&routing.contact_id, &routing.pins)?;
                }
                for pin_entry in &snapshot.contact_root_delegated_pins {
                    let restored_pin =
                        crate::recovery::root_delegated_certificates::PinnedIdentityState::from_record(
                            &pin_entry.pin,
                        )
                        .map_err(|e| VauchiError::InvalidState(e.to_string()))?
                        .mark_restored_from_backup();
                    storage
                        .root_delegated_pins()
                        .save_pin(&pin_entry.contact_id, &restored_pin, now)?;
                }
                for group in &groups {
                    storage.labels().save_group(group)?;
                }
                for item in &snapshot.overrides {
                    storage.labels().save_contact_override(
                        &item.contact_id,
                        &item.field_id,
                        item.visible,
                    )?;
                }
                if let Some(duress) = &snapshot.duress {
                    duress.restore(storage)?;
                }
                // A backup carries no device key; one left on this install
                // belongs to an identity it held before (ADR-079).
                storage.device().clear_device_signing_key()?;
                Self::register_restored_device(
                    storage,
                    &identity,
                    backed_up_registry.clone(),
                    &backed_up_device,
                    now,
                )?;
                Ok(())
            })?;
        self.identity = Some(identity);
        Ok(())
    }
}

impl ProfileEngine {
    /// Saves an identity-only backup's identity as a new device of it and
    /// returns that identity. Signing as the backed-up device with a new key
    /// would make every contact that pinned it refuse its deltas
    /// (vauchi/private#970), so the install takes a new index, as a full
    /// backup restore does (vauchi/private#1247).
    pub(super) fn save_as_new_device(
        &self,
        backed_up: &Identity,
        now: u64,
    ) -> VauchiResult<Identity> {
        let identity = Identity::from_device_link(
            *backed_up.master_seed(),
            backed_up.display_name().to_string(),
            restored_device_number(backed_up.master_seed(), None),
            backed_up.device_info().device_name().to_string(),
            now,
        );
        // The storage encoding, not the password-encrypted backup bytes: no
        // startup loader has the backup password
        // (2026-06-11-restore-identity-unloadable-after-restart). One step,
        // or the new identity could start signing with the device key of the
        // identity it replaced (ADR-079): a backup carries no device key.
        self.storage.with_savepoint(|| -> VauchiResult<()> {
            self.storage.identity().save(&identity)?;
            self.storage.device().clear_device_signing_key()?;
            Self::register_restored_device(
                &self.storage,
                &identity,
                None,
                backed_up.device_id(),
                now,
            )
        })?;
        Ok(identity)
    }

    /// Saves the registry the restored install signs: the backed-up one, or
    /// none for a backup that predates carrying it, with this install added
    /// as a new device. The next sync pushes it to every contact.
    fn register_restored_device(
        storage: &crate::storage::Storage,
        identity: &Identity,
        backed_up: Option<DeviceRegistry>,
        backed_up_device: &[u8; 32],
        now: u64,
    ) -> VauchiResult<()> {
        let device_key = storage
            .device()
            .load_or_create_device_signing_key(identity)?;
        let entry = identity
            .device_info()
            .to_registered(identity.master_seed())
            .with_signing_key(*device_key.public_key().as_bytes());
        #[cfg(feature = "notice-core")]
        let entry = crate::identity::RegisteredDevice {
            notice_cohort: Some(1),
            notice_capability_version: 1,
            ..entry
        };
        let registry = match backed_up {
            Some(mut registry) => {
                registry
                    .register_restored_device(
                        entry,
                        backed_up_device,
                        identity.signing_keypair(),
                        now,
                    )
                    .map_err(|e| VauchiError::InvalidState(e.to_string()))?;
                registry
            }
            None => {
                let mut registry = DeviceRegistry::new(entry, identity.signing_keypair());
                registry.lift_version_to(now, identity.signing_keypair());
                registry
            }
        };
        storage.device().save_device_registry(&registry)?;
        Ok(())
    }
}

/// A device number no device of this identity has used: random in the
/// restored half, clear of the first device's, the counted and the linked
/// numbers and of any device a stale backup does not list.
fn restored_device_number(seed: &[u8; 32], registry: Option<&DeviceRegistry>) -> DeviceNumber {
    crate::identity::draw_restored_device_number(
        seed,
        |device_id| registry.is_some_and(|registry| registry.find_device(device_id).is_some()),
        || u32::from_le_bytes(crate::crypto::random_bytes::<4>()),
    )
}

/// The backup's registry, unless another identity signed it. A backup made
/// before core!2413 can carry one a previous identity left on the phone,
/// and restoring would re-sign it as this identity's (private#970); without
/// it the restore names only this device, as a backup with none does.
fn registry_signed_by(seed: &[u8; 32], registry: Option<DeviceRegistry>) -> Option<DeviceRegistry> {
    let owner = crate::crypto::SigningKeyPair::from_seed(seed).public_key();
    registry.filter(|registry| registry.verify(&owner))
}

fn device_id_at(seed: &[u8; 32], number: DeviceNumber) -> [u8; 32] {
    *DeviceInfo::derive(seed, number, String::new(), 0).device_id()
}

/// Whether a hex-encoded backup file is an identity-only backup: its first
/// byte is that format's version.
fn is_identity_only_backup(hex_encoded: &str) -> bool {
    hex_encoded
        .trim_start()
        .starts_with(&format!("{:02x}", crate::identity::IDENTITY_BACKUP_VERSION))
}

fn backup_error(error: crate::backup::BackupError) -> VauchiError {
    VauchiError::Configuration(format!("Full backup operation failed: {error}"))
}

fn no_decoy_to_export() -> VauchiError {
    VauchiError::InvalidState("no decoy profile to export".into())
}

fn validate_backup_password(password: &str) -> VauchiResult<()> {
    crate::identity::password::validate_password(password)
        .map(|_| ())
        .map_err(|e| VauchiError::Configuration(format!("Export failed: {:?}", e)))
}

// INLINE_TEST_REQUIRED: a backup carrying another identity's registry can
// only be built with the crate-private snapshot codec; export refuses one
// since core!2413, and the tests/ crate cannot reach the codec.
#[cfg(test)]
#[path = "full_backup_foreign_registry_tests.rs"]
mod foreign_registry_tests;
