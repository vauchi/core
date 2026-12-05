// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Which of my devices my contacts write to: not one I removed, not one I
//! linked that never started, whichever of my devices tells them; one that
//! started, yes (bar lines G6 and G9 of vauchi/private#1486). Until the
//! signed device list marks a device pending, a contact writes to every
//! active device the list names. The relay cannot show which device a
//! contact's record is for, so these tests read the list a contact holds,
//! or the one a sibling would push, and apply the rule a contact's writer
//! applies to it (`peers` in `cohort_runtime/context.rs`). Slice 7 adds its
//! pending mark to that rule, and to `routable` here.

#![cfg(all(feature = "network-http", feature = "testing"))]

use vauchi_core::Vauchi;
use vauchi_core::identity::BroadcastDevice;
use vauchi_core_testkit::scenarios::duress_mode::worker::{link_device_named, link_tablet};

use crate::common::own_devices::{
    Linked, carry, device_id, linked_then_met, met_then_linked, publish, take_journal,
};
use crate::common::relay_installs::{Install, sync};

/// An entry a contact's writer addresses once it accepted the list: in
/// cohort 1, with a notice capability and a signing key to pin.
fn routable(listed: &BroadcastDevice) -> bool {
    listed.notice_cohort == Some(1)
        && listed.notice_capability_version != 0
        && listed.signing_public_key.is_some()
}

/// Whether `bob` writes to `device` of the contact `alice_at_bob`: Bob holds
/// it as an active, routable device of Alice's, with the signing key he
/// pinned for it.
fn bob_writes_to(bob: &Vauchi, alice_at_bob: &str, device: &Vauchi) -> bool {
    let devices = bob.storage().device();
    let pins = devices
        .load_contact_device_pins(alice_at_bob)
        .expect("pins");
    let registry = devices
        .load_contact_device_registry(alice_at_bob)
        .expect("registry");
    let (Some(pins), Some(registry)) = (pins, registry) else {
        return false;
    };
    registry.active_devices().iter().any(|listed| {
        listed.device_id == device_id(device)
            && routable(listed)
            && pins.pinned(&listed.device_id) == listed.signing_public_key
    })
}

/// The tablet syncs once, the phone reads it and syncs, and Bob reads what
/// the phone wrote: the tablet has started, so no rule keeps it pending.
fn the_tablet_starts(alice: &mut Linked) {
    publish(&alice.relays, &mut alice.tablet);
    publish(&alice.relays, &mut alice.phone);
    sync(&mut alice.bob);
}

// T4: Bob met the phone after the link, and the tablet has started, so he
// writes to it; then the phone removes it.
// @scenario: device_management :: Unlink a device remotely
#[test]
#[ignore = "private#1486: nothing sends a contact the registry that drops the removed device; slice 6 (ii) pushes it once stream slice 1b carries the push"]
fn a_tablet_removed_from_the_phone_is_dropped_by_the_phone_and_by_contacts() {
    let mut alice = linked_then_met();
    the_tablet_starts(&mut alice);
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

// T14: the phone links a laptop the way the app links one, while the
// tablet is away; the tablet comes back, takes the new list, and builds
// the push it sends contacts. The laptop never started. The phone's entry
// for the laptop is the control that it holds all a contact needs to write
// to it, so only its being pending can keep it out.
// @internal
#[test]
#[ignore = "private#1486: a registry push serializes the whole stored list, so a sibling announces a linked device that never started; slice 7 marks it pending in the signed list every device sends"]
fn a_pending_device_is_not_in_a_push_from_another_device() {
    let alice = met_then_linked(link_tablet);
    let laptop_install = Install::new();
    let mut laptop = laptop_install.open(&alice.relays);
    link_device_named(&alice.phone, &mut laptop, "Laptop");
    let (phone, tablet) = (&alice.phone, &alice.tablet);
    let identity = phone.identity().expect("identity");
    let linked_entry = phone
        .storage()
        .device()
        .load_device_registry_if_own(identity)
        .expect("registry")
        .expect("the phone's registry")
        .find_device(&device_id(&laptop))
        .map(|entry| {
            (
                entry.notice_cohort,
                entry.notice_capability_version != 0,
                entry.signing_public_key.is_some(),
            )
        });

    carry(phone, tablet, take_journal(phone, tablet));
    let push = tablet
        .own_registry_broadcast(tablet.identity().expect("identity"))
        .expect("the tablet's push");

    let named = |device: &Vauchi| {
        push.active_devices()
            .iter()
            .any(|listed| listed.device_id == device_id(device) && routable(listed))
    };
    assert_eq!(
        (
            linked_entry,
            tablet.list_devices().expect("devices").len(),
            [named(phone), named(tablet), named(&laptop)]
        ),
        (Some((Some(1), true, true)), 3, [true, true, false])
    );
}
