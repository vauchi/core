// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Pure mapping from applied [`SyncItem`]s to screen-invalidation [`VauchiEvent`]s.

use crate::sync::device_sync::SyncItem;

use super::super::events::{EventOrigin, VauchiEvent};

/// Map an applied [`SyncItem`] to the screen-invalidation [`VauchiEvent`] its
/// successful apply should dispatch.
///
/// Pure: no storage, no dispatch. [`super::ProfileEngine::apply_sync_items`]
/// calls this before the per-item match consumes the item, then dispatches the
/// result at the success seam so a device-synced change live-refreshes the
/// matching screen (ADR-021/043; Gap A of
/// `2026-06-30-sync-ui-invalidation-sibling-gaps`, same class as the `!1209`
/// relay-receive fix).
pub(super) fn sync_item_event(item: &SyncItem) -> Option<VauchiEvent> {
    match item {
        SyncItem::ContactAdded { contact_data, .. }
        | SyncItem::ContactAddedWithRegistry { contact_data, .. } => contact_data
            .to_contact()
            .ok()
            .map(|contact| VauchiEvent::ContactAdded {
                contact_id: contact.id().to_string(),
                origin: EventOrigin::Synced,
            }),
        SyncItem::ContactRemoved { contact_id, .. } => Some(VauchiEvent::ContactRemoved {
            contact_id: contact_id.clone(),
        }),
        SyncItem::ContactCardUpdated { contact_id, .. } => Some(VauchiEvent::ContactUpdated {
            contact_id: contact_id.clone(),
            changed_fields: vec!["card".to_string()],
        }),
        SyncItem::ContactRekeyed { rekey, .. } => Some(VauchiEvent::ContactRemoved {
            contact_id: rekey.old_contact_id.clone(),
        }),
        SyncItem::RekeySettled { .. }
        | SyncItem::DeviceRegistryChanged { .. }
        | SyncItem::ContactRegistryReceived { .. }
        | SyncItem::ContactRootDelegatedPinUpdated { .. }
        | SyncItem::ContactActivationChanged { .. } => None,
        SyncItem::CardUpdated { field_label, .. } => Some(VauchiEvent::OwnCardUpdated {
            changed_fields: vec![field_label.clone()],
        }),
        SyncItem::CardFieldSynced { field, .. } => Some(VauchiEvent::OwnCardUpdated {
            changed_fields: vec![field.label().to_string()],
        }),
        SyncItem::CardFieldRemoved { field_label, .. } => Some(VauchiEvent::OwnCardUpdated {
            changed_fields: vec![field_label.clone()],
        }),
        SyncItem::OwnDisplayNameChanged { .. } => Some(VauchiEvent::OwnCardUpdated {
            changed_fields: vec!["display_name".to_string()],
        }),
        SyncItem::OwnBioChanged { .. } => Some(VauchiEvent::OwnCardUpdated {
            changed_fields: vec!["bio".to_string()],
        }),
        SyncItem::PictureDelivered { target, .. } => match target {
            crate::sync::PictureTarget::OwnCard => Some(VauchiEvent::OwnCardUpdated {
                changed_fields: vec!["avatar".to_string()],
            }),
            crate::sync::PictureTarget::Group(label_id) => Some(VauchiEvent::LabelSyncCompleted {
                label_id: label_id.clone(),
            }),
            crate::sync::PictureTarget::Contact(contact_id)
            | crate::sync::PictureTarget::ImportedContact(contact_id) => {
                Some(VauchiEvent::ContactUpdated {
                    contact_id: contact_id.clone(),
                    changed_fields: vec!["avatar".to_string()],
                })
            }
        },
        SyncItem::PictureRequest { .. } => None,
        SyncItem::VisibilityChanged {
            contact_id,
            field_id,
            ..
        }
        | SyncItem::VisibilityOverrideRemoved {
            contact_id,
            field_id,
            ..
        } => Some(VauchiEvent::VisibilityChanged {
            contact_id: contact_id.clone(),
            field: field_id.clone(),
        }),
        SyncItem::GroupChanged { group_data, .. } => Some(VauchiEvent::LabelSyncCompleted {
            label_id: group_data.id.clone(),
        }),
        SyncItem::GroupDeleted { group_id, .. } => Some(VauchiEvent::LabelSyncCompleted {
            label_id: group_id.clone(),
        }),
        SyncItem::TagChanged { .. } | SyncItem::TagDeleted { .. } | SyncItem::Cover { .. } => None,
        SyncItem::ContactTrustChanged { contact_id, .. } => Some(VauchiEvent::ContactUpdated {
            contact_id: contact_id.clone(),
            changed_fields: vec!["recovery_trusted".to_string()],
        }),
        SyncItem::PersonalNoteChanged { contact_id, .. }
        | SyncItem::PersonalNoteRemoved { contact_id, .. } => Some(VauchiEvent::ContactUpdated {
            contact_id: contact_id.clone(),
            changed_fields: vec!["personal_note".to_string()],
        }),
        SyncItem::ContactFieldNoteChanged { contact_id, .. } => Some(VauchiEvent::ContactUpdated {
            contact_id: contact_id.clone(),
            changed_fields: vec!["field_note".to_string()],
        }),
        SyncItem::ProposalTrustChanged { contact_id, .. } => Some(VauchiEvent::ContactUpdated {
            contact_id: contact_id.clone(),
            changed_fields: vec!["proposal_trusted".to_string()],
        }),
        SyncItem::ImportedContactAdded { contact_data, .. } => {
            contact_data
                .to_contact()
                .ok()
                .map(|contact| VauchiEvent::ContactAdded {
                    contact_id: contact.id().to_string(),
                    origin: EventOrigin::Synced,
                })
        }
        SyncItem::ImportedContactUpdated { contact_data, .. } => contact_data
            .to_contact()
            .ok()
            .map(|contact| VauchiEvent::ContactUpdated {
                contact_id: contact.id().to_string(),
                changed_fields: Vec::new(),
            }),
        SyncItem::ImportedContactRemoved { contact_id, .. } => Some(VauchiEvent::ContactRemoved {
            contact_id: contact_id.clone(),
        }),
        SyncItem::ContactArchived { contact_id, .. } => Some(VauchiEvent::ContactArchived {
            contact_id: contact_id.clone(),
        }),
        SyncItem::ContactUnarchived { contact_id, .. } => Some(VauchiEvent::ContactUnarchived {
            contact_id: contact_id.clone(),
        }),
        SyncItem::ContactIgnored { contact_id, .. } => Some(VauchiEvent::ContactIgnored {
            contact_id: contact_id.clone(),
        }),
        SyncItem::ContactUnignored { contact_id, .. } => Some(VauchiEvent::ContactUnignored {
            contact_id: contact_id.clone(),
        }),
        SyncItem::ContactBlocked { contact_id, .. } => Some(VauchiEvent::ContactBlocked {
            contact_id: contact_id.clone(),
        }),
        SyncItem::ContactUnblocked { contact_id, .. } => Some(VauchiEvent::ContactUnblocked {
            contact_id: contact_id.clone(),
        }),
        SyncItem::DeletionScheduled { .. }
        | SyncItem::DeletionCancelled { .. }
        | SyncItem::WipeThisDevice { .. } => None,
    }
}

/// Returns the target `contact_id` for contact-scoped sync items that park
/// when the contact has not yet arrived on a sibling device.
pub(super) fn contact_scoped_id(item: &SyncItem) -> Option<&str> {
    match item {
        SyncItem::ContactRegistryReceived { contact_id, .. }
        | SyncItem::ContactRootDelegatedPinUpdated { contact_id, .. }
        | SyncItem::ContactActivationChanged { contact_id, .. }
        | SyncItem::ContactTrustChanged { contact_id, .. }
        | SyncItem::ProposalTrustChanged { contact_id, .. }
        | SyncItem::PersonalNoteChanged { contact_id, .. }
        | SyncItem::PersonalNoteRemoved { contact_id, .. }
        | SyncItem::ContactFieldNoteChanged { contact_id, .. }
        | SyncItem::ContactArchived { contact_id, .. }
        | SyncItem::ContactUnarchived { contact_id, .. }
        | SyncItem::ContactIgnored { contact_id, .. }
        | SyncItem::ContactUnignored { contact_id, .. }
        | SyncItem::ContactBlocked { contact_id, .. }
        | SyncItem::ContactUnblocked { contact_id, .. } => Some(contact_id.as_str()),
        _ => None,
    }
}
