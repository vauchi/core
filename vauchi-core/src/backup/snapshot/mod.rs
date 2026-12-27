// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Private password-backup state. Its identity section is the public
//! `IdentitySection` a guardian backup carries too.

mod codec;
mod contacts;
mod duress;
mod validation;

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use serde::{Deserialize, Serialize};
use zeroize::Zeroize;

use crate::card::ContactCard;
use crate::contact::{Contact, Group};
use crate::identity::{DeviceRegistry, Identity, PinnedDeviceKeys, RegistryBroadcast};
use crate::sync::GroupSyncData;

use super::{BackupError, IdentitySection};
use contacts::SnapshotContact;

pub(crate) use codec::{Payload, SNAPSHOT_VERSION, decode, encode, encode_with_decoy};
pub(crate) use duress::{DuressPinFlags, DuressSection};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BackupSnapshot {
    pub version: u32,
    pub created_at: u64,
    pub identity: IdentitySection,
    #[serde(with = "super::full_backup::backup_contact_card")]
    pub own_card: Option<ContactCard>,
    pub contacts: Vec<SnapshotContact>,
    pub groups: Vec<GroupSyncData>,
    pub overrides: Vec<VisibilityOverride>,
    /// The mask and the credentials, in a real payload of v7 (ADR-080
    /// point 7); absent from v6 files and from a duress export.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duress: Option<DuressSection>,
    /// The registry the backed-up install held, so a restore joins it as a
    /// new device (vauchi/private#1247); absent from older files and from a
    /// decoy payload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_registry: Option<DeviceRegistry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub contact_routing: Vec<ContactRoutingBackup>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub contact_root_delegated_pins: Vec<ContactRootDelegatedPinBackup>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ContactRootDelegatedPinBackup {
    pub contact_id: String,
    pub pin: crate::recovery::root_delegated_certificates::RootDelegatedPinRecord,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ContactRoutingBackup {
    pub contact_id: String,
    pub registry: RegistryBroadcast,
    pub pins: PinnedDeviceKeys,
}

impl Drop for BackupSnapshot {
    fn drop(&mut self) {
        self.identity.master_seed_b64.zeroize();
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct VisibilityOverride {
    pub contact_id: String,
    pub field_id: String,
    pub visible: bool,
}

impl BackupSnapshot {
    pub(crate) fn from_captured_state(
        identity: &Identity,
        now: u64,
        own_card: Option<ContactCard>,
        contacts: Vec<Contact>,
        groups: Vec<Group>,
        overrides: Vec<VisibilityOverride>,
    ) -> Result<Self, BackupError> {
        let mut snapshot = Self {
            version: SNAPSHOT_VERSION.into(),
            created_at: now,
            identity: IdentitySection {
                display_name: identity.display_name().into(),
                master_seed_b64: BASE64.encode(identity.master_seed()),
                device_number: identity.device_number().into(),
                device_name: identity.device_info().device_name().into(),
            },
            own_card,
            contacts: contacts
                .iter()
                .map(SnapshotContact::capture)
                .collect::<Result<_, _>>()?,
            groups: groups.iter().map(GroupSyncData::from_group).collect(),
            overrides,
            duress: None,
            device_registry: None,
            contact_routing: Vec::new(),
            contact_root_delegated_pins: Vec::new(),
        };
        snapshot.normalize_references()?;
        Ok(snapshot)
    }

    // Deletions leave inert label rows (#64); normalize only local capture.
    // Authenticated input must pass strict validation.
    fn normalize_references(&mut self) -> Result<(), BackupError> {
        let contacts = self.restore_contacts()?;
        let ids: std::collections::HashSet<_> =
            contacts.iter().map(|contact| contact.id()).collect();
        let fields: std::collections::HashSet<_> = self
            .own_card
            .iter()
            .flat_map(|card| card.fields().iter().map(|field| field.id()))
            .collect();
        for group in &mut self.groups {
            group.contact_ids.retain(|id| ids.contains(id.as_str()));
            group
                .visible_fields
                .retain(|id| fields.contains(id.as_str()));
        }
        self.overrides.retain(|item| {
            ids.contains(item.contact_id.as_str()) && fields.contains(item.field_id.as_str())
        });
        Ok(())
    }

    pub fn restore_contacts(&self) -> Result<Vec<Contact>, BackupError> {
        self.contacts.iter().map(SnapshotContact::restore).collect()
    }

    pub fn restore_groups(&self) -> Vec<Group> {
        self.groups.iter().map(GroupSyncData::to_group).collect()
    }
}
