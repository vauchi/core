// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What my phone keeps for my other devices: a change is kept with its item
//! or not made at all, a full queue refuses no change to my device list, and
//! a device I removed is kept nothing more (bar lines G13 and G15 of
//! vauchi/private#1486). Nothing sends these queues yet, so one that once
//! filled stays full.

use vauchi_core::Vauchi;
use vauchi_core::api::DeviceRemoval;
use vauchi_core::api::sync::DeviceSyncOrchestrator;
use vauchi_core::contact_card::{ContactField, FieldType};
use vauchi_core::sync::SyncItem;
use vauchi_core::sync::device_sync::InterDeviceSyncState;

use crate::common::own_devices::{device_id, device_of, orchestrator, own_devices};

/// The most items the phone keeps for one device before it refuses more.
const FULL: usize = 10_000;
const EMAIL: &str = "alice@example.invalid";

/// The phone holds `FULL` items for `device` that never left.
fn fill_the_queue(phone: &Vauchi, device: &Vauchi) {
    let mut state = InterDeviceSyncState::new(device_id(device));
    for edit in 0..FULL {
        state.queue_item(SyncItem::CardUpdated {
            field_label: "status".into(),
            new_value: format!("edit {edit}"),
            timestamp: edit as u64,
        });
    }
    phone
        .storage()
        .sync()
        .save_device_sync_state(&state)
        .expect("the queue is saved");
}

fn pending_for(phone: &Vauchi, device: &Vauchi) -> Vec<SyncItem> {
    orchestrator(phone)
        .pending_for_device(&device_id(device))
        .to_vec()
}

/// The phone adds an email: whether the edit succeeded, whether its card
/// holds it, and whether the item that carries it waits for `device`.
fn add_an_email(phone: &Vauchi, device: &Vauchi) -> (bool, bool, bool) {
    let succeeded = phone
        .add_own_field(ContactField::new(FieldType::Email, "Email", EMAIL, 0))
        .is_ok();
    let saved = phone
        .own_card()
        .expect("card")
        .expect("own card")
        .fields()
        .iter()
        .any(|field| field.value() == EMAIL);
    let kept = pending_for(phone, device).iter().any(
        |item| matches!(item, SyncItem::CardFieldSynced { field, .. } if field.value() == EMAIL),
    );
    (succeeded, saved, kept)
}

// T15, first case: the change and its item are kept together or not at all,
// when the item's write fails and when the queue is full.
// @scenario: sync_updates :: Sync survives app restart
#[test]
#[ignore = "private#1486: an edit is saved first and its item journaled after, best effort, so a failed or refused journal loses the item and keeps the edit; slice 5a commits a change with its item and drops the queue limit"]
fn an_edit_is_kept_with_its_item_or_not_at_all() {
    let devices = own_devices(1);
    let (phone, tablet) = (&devices[0], &devices[1]);
    phone.storage().arm_commit_fault();
    let failed_write = add_an_email(phone, tablet);
    let devices = own_devices(1);
    let (phone, tablet) = (&devices[0], &devices[1]);
    fill_the_queue(phone, tablet);
    let full_queue = add_an_email(phone, tablet);

    assert_eq!(
        (failed_write, full_queue),
        ((false, false, false), (true, true, true))
    );
}

// T7: a queue that filled for the tablet refuses none of: removing the
// tablet, linking another device, removing this phone.
// @scenario: device_management :: Unlink a device remotely
#[test]
#[ignore = "private#1486: a device-list change is staged in the queue that refuses its 10,001st item, so it fails once any queue is full; slice 5a removes the refusal"]
fn a_full_queue_for_another_device_does_not_block_removing_it() {
    let full = || {
        let devices = own_devices(1);
        fill_the_queue(&devices[0], &devices[1]);
        devices
    };
    let devices = full();
    let removed_the_tablet = devices[0].revoke_device(1).map_err(|e| e.to_string());

    let devices = full();
    let phone = &devices[0];
    let identity = phone.identity().expect("identity");
    let mut registry = identity.initial_device_registry();
    for number in [1, 2] {
        registry
            .add_device(
                device_of(phone, number)
                    .device_info()
                    .to_registered(identity.master_seed()),
                identity.signing_keypair(),
            )
            .expect("listed");
    }
    let linked_a_laptop = DeviceSyncOrchestrator::persist_device_registry_change(
        phone.storage(),
        identity,
        &registry,
        0,
    )
    .map_err(|e| e.to_string());

    let mut devices = full();
    let removed_this_phone = devices[0]
        .remove_identity_from_this_device(true)
        .map_err(|e| e.to_string());

    assert_eq!(
        (removed_the_tablet, linked_a_laptop, removed_this_phone),
        (
            Ok("device 1".to_string()),
            Ok(()),
            Ok(DeviceRemoval::OtherDevicesNotTold)
        )
    );
}

// T8: the phone removes the tablet, then edits its card; the laptop is the
// control that the edit was kept for the devices that remain.
// @scenario: device_management :: Unlink a device remotely
#[test]
#[ignore = "private#1486: the phone loads every stored queue, a removed device's too, and puts each new item in all of them; slice 6 (ii) deletes a removed device's queue"]
fn a_removed_device_is_queued_nothing_more() {
    let devices = own_devices(2);
    let (phone, tablet, laptop) = (&devices[0], &devices[1], &devices[2]);
    // A change made while the tablet was linked waits for it, unsent.
    phone
        .add_own_field(ContactField::new(
            FieldType::Phone,
            "Phone",
            "+41 79 000 00 00",
            0,
        ))
        .expect("field");
    let held_for_the_tablet = pending_for(phone, tablet).len();
    phone.revoke_device(1).expect("the tablet is removed");
    let after_the_removal = pending_for(phone, tablet).len();
    let laptop_before = pending_for(phone, laptop).len();

    add_an_email(phone, laptop);

    assert_eq!(
        (
            held_for_the_tablet > 0,
            after_the_removal,
            pending_for(phone, tablet).len(),
            pending_for(phone, laptop).len() - laptop_before
        ),
        (true, 0, 0, 1),
        "held for the tablet before its removal; for the tablet after the \
         removal and after the edit; queued for the laptop by the edit"
    );
}
