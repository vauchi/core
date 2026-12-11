// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Every production path that writes a device registry names a device key
//! for each device it lists as active. A peer refuses a registry that does
//! not, and an entry without a key stays refused (vauchi/private#1585).

use vauchi_core::Vauchi;
use vauchi_core::api::sync::DeviceSyncOrchestrator;
use vauchi_core::sync::DeviceLinkIntent;

use crate::common::helpers::{create_vauchi_with_identity, offline};
use crate::common::lost_phone::{alice_pk_hex, hand_over, lost};
use vauchi_core_testkit::scenarios::duress_mode::worker::{
    link_device_named, link_tablet, link_tablet_with_state,
};

const PASSWORD: &str = "correct-horse-battery-staple-1585";

/// How many devices the registry the path saved lists as active, and the
/// names of those it lists without a device key. Read as saved: the reader
/// exchanges use names this device's own key when its entry has none, which
/// would hide a path that saved it without one.
fn keyless_listed(device: &Vauchi) -> (usize, Vec<String>) {
    let identity = device.identity().expect("identity");
    let registry = device
        .storage()
        .device()
        .load_own_device_registry(identity)
        .expect("the saved registry is this identity's")
        .expect("the path saved a registry");
    let active = registry.active_devices();
    let keyless = active
        .iter()
        .filter(|entry| entry.signing_public_key.is_none())
        .map(|entry| entry.device_name.clone())
        .collect();
    (active.len(), keyless)
}

fn fresh() -> Vauchi {
    offline(Vauchi::in_memory().unwrap())
}

fn phone_and_linked_tablet() -> (Vauchi, Vauchi) {
    let phone = create_vauchi_with_identity("Alice");
    let mut tablet = fresh();
    link_tablet(&phone, &mut tablet);
    (phone, tablet)
}

// A tablet just linked has not finished its first sync: it is pending on
// both devices.
// @internal
#[test]
fn a_link_to_add_a_device_names_both_keys_before_the_first_sync() {
    let (phone, tablet) = phone_and_linked_tablet();

    let pending = phone
        .storage()
        .device()
        .own_device_registry(phone.identity().unwrap())
        .unwrap()
        .find_device(tablet.identity().unwrap().device_id())
        .map(|entry| entry.pending);
    assert_eq!(pending, Some(true), "the tablet has not synced yet");
    assert_eq!(keyless_listed(&phone), (2, vec![]));
    assert_eq!(keyless_listed(&tablet), (2, vec![]));
}

// @internal
#[test]
fn a_link_to_replace_a_device_names_both_keys() {
    let phone = create_vauchi_with_identity("Alice");
    let identity = phone.identity().unwrap();
    let registry = phone
        .storage()
        .device()
        .own_device_registry(identity)
        .unwrap();
    let state =
        DeviceSyncOrchestrator::new(phone.storage(), identity.create_device_info(0), registry)
            .create_full_sync_payload(DeviceLinkIntent::ReplaceDevice)
            .unwrap()
            .to_json();
    let mut tablet = fresh();

    link_tablet_with_state(&phone, &mut tablet, &state);

    assert_eq!(keyless_listed(&phone), (2, vec![]));
    assert_eq!(keyless_listed(&tablet), (2, vec![]));
}

// The restored install is listed beside the phone and the tablet it was
// backed up with.
// @internal
#[test]
fn a_full_backup_restore_names_a_key_for_every_device_it_lists() {
    let (phone, _tablet) = phone_and_linked_tablet();
    let backup = phone.export_full_backup(PASSWORD).unwrap();
    let mut restored = fresh();

    restored.import_full_backup(&backup, PASSWORD).unwrap();

    assert_eq!(keyless_listed(&restored), (3, vec![]));
}

// An identity backup carries no registry: the restored install lists only
// itself until its siblings' registries reach it.
// @internal
#[test]
fn an_identity_backup_restore_names_the_key_of_the_device_it_lists() {
    let (phone, _tablet) = phone_and_linked_tablet();
    let backup = phone.export_backup(PASSWORD).unwrap();
    let mut restored = fresh();

    restored.import_backup(&backup, PASSWORD).unwrap();

    assert_eq!(keyless_listed(&restored), (1, vec![]));
}

// @internal
#[test]
fn a_recovery_from_guardians_names_the_new_device_s_key() {
    let lost = lost();
    let mut phone = Vauchi::in_memory().unwrap();
    let claim = phone.begin_recovery(&alice_pk_hex(&lost)).unwrap();
    for guardian in &lost.guardians {
        hand_over(guardian.vauchi(), &claim, &phone);
    }

    phone.restore_identity_from_hand_backs(None).unwrap();

    assert_eq!(keyless_listed(&phone), (1, vec![]));
}

// @internal
#[test]
fn revoking_a_device_leaves_every_listed_device_with_its_key() {
    let (phone, _tablet) = phone_and_linked_tablet();
    let mut laptop = fresh();
    link_device_named(&phone, &mut laptop, "Laptop");
    let laptop_index = phone
        .list_devices()
        .unwrap()
        .iter()
        .find(|device| device.device_name == "Laptop")
        .unwrap()
        .device_index;

    phone.revoke_device(laptop_index as usize).unwrap();

    assert_eq!(keyless_listed(&phone), (2, vec![]));
}
