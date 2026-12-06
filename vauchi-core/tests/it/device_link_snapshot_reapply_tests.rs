// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Reapplying a device-link snapshot over existing device state
//! (vauchi/private#1528, review findings F3, F5, F6, F8 and red-team F2, F5).

use vauchi_core::Vauchi;
use vauchi_core::contact::{Contact, ImportSource};
use vauchi_core::contact_card::ContactCard;
use vauchi_core::crypto::SymmetricKey;
use vauchi_core::identity::Identity;
use vauchi_core::sync::registry_activation::ActivationTracker;
use vauchi_core::sync::{DeviceSyncPayload, SyncItem};

use crate::common::device_sync::{
    apply_link_snapshot, device_signed_broadcast_for, full_sync_json_of, tablet_joined_by_full_sync,
};
use crate::common::helpers::create_vauchi_with_identity;
use crate::common::own_devices::{device_id, list_together, orchestrator};

// Review F6 / red-team F2: soft-deleting an imported contact that has an
// exchange location must not leave that location in the next snapshot and roll
// back the reapply with `Contact not found`.
// @internal
#[test]
fn reapplying_after_soft_deleting_an_imported_contact_with_a_location_succeeds() {
    let phone = create_vauchi_with_identity("Alice");
    let imported = Contact::from_import(
        "imported-alice".into(),
        ContactCard::new("Imported Alice"),
        ImportSource::Manual,
        None,
        10,
    );
    let id = imported.id().to_string();
    phone.add_contact(imported).expect("imported contact");
    phone
        .set_exchange_location(&id, 46.0, 7.0)
        .expect("location");
    let tablet = tablet_joined_by_full_sync(&phone);

    phone
        .soft_delete_imported_contact(&id)
        .expect("soft deleted");
    let tag = phone.create_tag("after deletion").expect("tag");

    let reapplied = apply_link_snapshot(&phone, &tablet, &full_sync_json_of(&phone));

    assert_eq!(
        (
            reapplied.map_err(|error| error.to_string()),
            tablet.list_contacts().expect("contacts").len(),
            tablet
                .list_tags()
                .expect("tags")
                .into_iter()
                .map(|t| t.id)
                .collect::<Vec<_>>(),
            tablet
                .storage()
                .list_exchange_locations()
                .expect("locations")
                .len(),
        ),
        (Ok(()), 0, vec![tag.id], 0)
    );
}

// Review F3 / red-team F5: removing and re-exchanging a contact with the same
// identity key reproduces the contact id, so a reapply must clear the previous
// relationship's peer-device registry, pins, and activation row.
// @internal
#[test]
fn reapplying_after_re_exchanging_a_contact_drops_its_old_registry_pins_and_activation() {
    let phone = create_vauchi_with_identity("Alice");
    let bob = Identity::create("Bob", 0);
    let add_bob = |device: &Vauchi| {
        let contact = Contact::from_exchange(
            *bob.signing_public_key(),
            ContactCard::new("Bob"),
            SymmetricKey::generate(),
            0,
        );
        let id = contact.id().to_string();
        device.add_contact(contact).expect("Bob");
        id
    };
    let id = add_bob(&phone);
    let (broadcast, _) = device_signed_broadcast_for(&bob, 1);
    phone
        .storage()
        .device()
        .save_contact_device_registry(&id, &broadcast, bob.signing_public_key(), u64::MAX)
        .expect("Bob's device registry");
    let active = ActivationTracker::from_parts(None, Some(1), Some(1));
    phone
        .storage()
        .registry_activation()
        .save_activation(&id, &active)
        .expect("Bob's activation");
    let tablet = tablet_joined_by_full_sync(&phone);
    assert!(
        tablet
            .storage()
            .device()
            .load_contact_device_registry(&id)
            .expect("registry")
            .is_some()
    );
    assert!(
        tablet
            .storage()
            .device()
            .load_contact_device_pins(&id)
            .expect("pins")
            .is_some()
    );
    assert!(
        tablet
            .storage()
            .registry_activation()
            .load_activation(&id)
            .expect("activation")
            .is_some()
    );

    assert!(phone.remove_contact(&id).expect("removed"));
    add_bob(&phone);
    assert!(
        phone
            .storage()
            .device()
            .load_contact_device_registry(&id)
            .expect("phone registry")
            .is_none()
    );

    apply_link_snapshot(&phone, &tablet, &full_sync_json_of(&phone)).expect("reapplied");

    assert_eq!(
        (
            tablet
                .storage()
                .device()
                .load_contact_device_registry(&id)
                .expect("tablet registry")
                .is_some(),
            tablet
                .storage()
                .device()
                .load_contact_device_pins(&id)
                .expect("tablet pins")
                .is_some(),
            tablet
                .storage()
                .registry_activation()
                .load_activation(&id)
                .expect("tablet activation")
                .is_some(),
        ),
        (false, false, false),
        "old relationship's registry, pins, and activation must not outlive re-exchange"
    );
}

// Review F5: reapplying through a fresh `DeviceSyncOrchestrator::new` must not
// rewind the tablet's persisted version vector (which would assign lower
// sequences to subsequent edits).
// @internal
#[test]
fn reapplying_through_a_fresh_orchestrator_does_not_rewind_the_tablets_version_vector() {
    let phone = create_vauchi_with_identity("Alice");
    let bob = Contact::from_exchange(
        [7; 32],
        ContactCard::new("Bob"),
        SymmetricKey::generate(),
        0,
    );
    let bob_id = bob.id().to_string();
    phone.add_contact(bob).expect("Bob");
    let tablet = tablet_joined_by_full_sync(&phone);
    list_together(&[&phone, &tablet]);
    let tablet_id = device_id(&tablet);

    let mut tablet_orch = orchestrator(&tablet);
    for seq in 1..=5 {
        tablet_orch
            .record_local_change(SyncItem::PersonalNoteChanged {
                contact_id: bob_id.clone(),
                note: format!("draft {seq}"),
                timestamp: 100 + seq,
            })
            .expect("recorded");
    }
    let before = tablet_orch.version_vector().get(&tablet_id);
    assert!(before >= 5, "expected >= 5, got {before}");
    drop(tablet_orch);

    apply_link_snapshot(&phone, &tablet, &full_sync_json_of(&phone)).expect("reapplied");

    let after = orchestrator(&tablet).version_vector().get(&tablet_id);
    assert!(
        after > before,
        "reapplying must advance, not rewind, version vector (before={before}, after={after})"
    );
}

// Review F8: a failed snapshot commit must restore the orchestrator's
// in-memory version vector as well as its field timestamps.
// @internal
#[test]
fn a_failed_snapshot_commit_leaves_the_orchestrators_version_vector_unchanged() {
    let phone = create_vauchi_with_identity("Alice");
    let tablet = tablet_joined_by_full_sync(&phone);
    list_together(&[&phone, &tablet]);
    let payload = DeviceSyncPayload::from_json(&full_sync_json_of(&phone)).expect("payload");
    let mut orch = orchestrator(&tablet);
    let tablet_id = device_id(&tablet);
    let before = orch.version_vector().get(&tablet_id);

    tablet.storage().arm_commit_fault();
    let failed = orch.apply_full_sync(payload);

    assert!(failed.is_err(), "commit fault must fail apply_full_sync");
    assert_eq!(
        orch.version_vector().get(&tablet_id),
        before,
        "in-memory version vector must roll back on commit failure"
    );
}
