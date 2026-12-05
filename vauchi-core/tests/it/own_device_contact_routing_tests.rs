// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Which of my devices my contacts write to: not one I removed, not one I
//! linked that never started, whichever of my devices tells them; one that
//! started, yes (bar lines G6 and G9 of vauchi/private#1486). Until the
//! signed device list marks a device pending, a contact writes to every
//! active device the list names.

#![cfg(all(feature = "network-http", feature = "testing"))]

use vauchi_core::Vauchi;
use vauchi_core::api::sync::DeviceSyncOrchestrator;
use vauchi_core_testkit::scenarios::duress_mode::worker::link_tablet;

use crate::common::own_devices::{
    carry, device_id, device_of, linked_then_met, met_then_linked, publish, take_journal,
};
use crate::common::relay_installs::sync;

/// Whether `bob` holds `device` among the active devices of the contact
/// `alice_at_bob`: the devices he writes to.
fn bob_writes_to(bob: &Vauchi, alice_at_bob: &str, device: &Vauchi) -> bool {
    bob.storage()
        .device()
        .load_contact_device_registry(alice_at_bob)
        .expect("registry")
        .is_some_and(|registry| registry.contains_device(&device_id(device)))
}

// T4: Bob met the phone after the link, so he writes to the tablet too.
// @scenario: device_management :: Unlink a device remotely
#[test]
#[ignore = "private#1486: nothing sends a contact the registry that drops the removed device; slice 6 (ii) pushes it once stream slice 1b carries the push"]
fn a_tablet_removed_from_the_phone_is_dropped_by_the_phone_and_by_contacts() {
    let mut alice = linked_then_met();
    let before = bob_writes_to(&alice.bob, &alice.met.a_at_b, &alice.tablet);
    let devices = alice.phone.list_devices().expect("devices");
    let tablet = devices.iter().position(|d| !d.is_current).expect("tablet");
    alice
        .phone
        .revoke_device(tablet)
        .expect("the tablet is removed");

    publish(&alice.relays, &mut alice.phone);
    sync(&mut alice.bob);

    let phone_lists_it = alice.phone.list_devices().expect("devices")[tablet].is_active;
    let after = bob_writes_to(&alice.bob, &alice.met.a_at_b, &alice.tablet);
    assert_eq!((before, phone_lists_it, after), (true, false, false));
}

// T5: Bob met the phone before the link; the tablet syncs for the first
// time only after the phone told Bob of its device list once.
// @internal
#[test]
#[ignore = "private#1486: a new device is never carried to contacts, nor marked pending until it starts, nor shown to the person as waiting; slice 7, on stream slice 1b's push"]
fn a_linked_device_that_never_syncs_stays_pending_and_no_contact_addresses_it() {
    let mut alice = met_then_linked(link_tablet);
    publish(&alice.relays, &mut alice.phone);
    sync(&mut alice.bob);
    let before_it_started = bob_writes_to(&alice.bob, &alice.met.a_at_b, &alice.tablet);

    publish(&alice.relays, &mut alice.tablet);
    publish(&alice.relays, &mut alice.phone);
    sync(&mut alice.bob);

    let after_it_started = bob_writes_to(&alice.bob, &alice.met.a_at_b, &alice.tablet);
    assert_eq!((before_it_started, after_it_started), (false, true));
}

// T14: the phone links a laptop while the tablet is away; the tablet comes
// back, takes the new list, and pushes its own to contacts. The laptop
// never started.
// @internal
#[test]
#[ignore = "private#1486: a registry push serializes the whole stored list, so a sibling announces a linked device that never started; slice 7 marks it pending in the signed list every device sends"]
fn a_pending_device_is_not_in_a_push_from_another_device() {
    let alice = met_then_linked(link_tablet);
    let (phone, tablet) = (&alice.phone, &alice.tablet);
    let laptop = device_of(phone, 2);
    let identity = phone.identity().expect("identity");
    let mut registry = phone
        .storage()
        .device()
        .load_device_registry_if_own(identity)
        .expect("registry")
        .expect("the phone's registry");
    registry
        .add_device(
            laptop.device_info().to_registered(identity.master_seed()),
            identity.signing_keypair(),
        )
        .expect("listed");
    DeviceSyncOrchestrator::persist_device_registry_change(phone.storage(), identity, &registry, 0)
        .expect("the laptop is linked");

    carry(phone, tablet, take_journal(phone, tablet));
    let push = tablet
        .own_registry_broadcast(tablet.identity().expect("identity"))
        .expect("the tablet's push");

    assert_eq!(
        (
            tablet.list_devices().expect("devices").len(),
            [phone.identity(), tablet.identity(), Some(&laptop)]
                .map(|device| push.contains_device(device.expect("identity").device_id()))
        ),
        (3, [true, true, false])
    );
}
