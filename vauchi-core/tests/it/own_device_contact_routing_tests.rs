// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Which of my devices my contacts write to: not one I removed, not one I
//! linked that never started, whichever of my devices tells them; one that
//! started, yes (bar lines G6 and G9 of vauchi/private#1486). Until the
//! signed device list marks a device pending, a contact writes to every
//! active device the list names. The relay cannot show which device a
//! contact's record is for, so these tests ask Bob's writer which devices
//! it chooses (`peers` in `cohort_runtime/context.rs`, through
//! `notice_peer_devices`), and for the list a sibling would push, which no
//! contact holds yet, apply that rule's conditions on an entry
//! (`routable`). Slice 7 adds its pending mark to the rule, and to
//! `routable` here.

#![cfg(all(feature = "network-http", feature = "testing"))]

use vauchi_core::Vauchi;
use vauchi_core::identity::BroadcastDevice;
use vauchi_core_testkit::scenarios::duress_mode::worker::{link_device_named, link_tablet};

use crate::common::own_devices::{
    Linked, carry_sequenced, device_id, linked_then_met, met_then_linked, met_then_linked_unwarmed,
    publish, take_sequenced_journal,
};
use crate::common::relay_installs::{Install, sync};

/// An entry a contact's writer addresses once it accepted the list: in
/// cohort 1, with a notice capability and a signing key to pin.
fn routable(listed: &BroadcastDevice) -> bool {
    listed.notice_cohort == Some(1)
        && listed.notice_capability_version != 0
        && listed.signing_public_key.is_some()
}

/// Whether `bob` writes to `device` of the contact `alice_at_bob`: the
/// device is among those Bob's writer chooses for Alice (`peers`).
fn bob_writes_to(bob: &Vauchi, alice_at_bob: &str, device: &Vauchi) -> bool {
    bob.notice_peer_devices(alice_at_bob)
        .expect("Bob's peers")
        .contains(&device_id(device))
}

/// The tablet syncs once, the phone reads it and finishes transmitting its
/// multi-chunk signed registry push (2 FAST ticks for 3 content chunks), and
/// Bob reads what the phone wrote: the tablet has started and Bob pins it.
fn the_tablet_starts(alice: &mut Linked) {
    publish(&alice.relays, &mut alice.tablet);
    publish_registry(&alice.relays, &mut alice.phone);
    sync(&mut alice.bob);
}

/// Transmits a complete `0x05` registry push from `device` (a 2-device
/// signed `RegistryBroadcast` plus stream framing spans up to 4 content
/// chunks, and may share ticks with an initial card chunk; at
/// `FAST.contents = 2`, three ticks finish the envelope on the relay).
fn publish_registry(relays: &crate::common::relay_installs::Relays, device: &mut Vauchi) {
    for _ in 0..3 {
        publish(relays, device);
    }
}

// T4: Bob met the phone after the link, and the tablet has started, so he
// writes to it; then the phone removes it.
// @scenario: device_management :: Unlink a device remotely
#[test]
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

    publish_registry(&alice.relays, &mut alice.phone);
    sync(&mut alice.bob);

    let phone_lists_it = alice.phone.list_devices().expect("devices")[tablet].is_active;
    let after = bob_writes_to(&alice.bob, &alice.met.a_at_b, &alice.tablet);
    assert_eq!((before, phone_lists_it, after), (true, false, false));
}

// T5: Bob met the phone before the link; the tablet syncs for the first
// time only after the phone told Bob of its device list once.
// @internal
#[test]
fn a_linked_device_that_never_syncs_stays_pending_and_no_contact_addresses_it() {
    let mut alice = met_then_linked_unwarmed(link_tablet);
    let phone_version_before = alice
        .phone
        .storage()
        .device()
        .load_own_device_registry(alice.phone.identity().expect("identity"))
        .expect("registry")
        .expect("phone registry")
        .version();
    // Phone pushes its post-link registry (tablet is pending -> omitted from broadcast).
    publish_registry(&alice.relays, &mut alice.phone);
    sync(&mut alice.bob);
    let bob_version_before = alice
        .bob
        .storage()
        .device()
        .load_contact_device_registry(&alice.met.a_at_b)
        .expect("registry")
        .expect("Bob holds Alice's registry")
        .version();
    assert_eq!(
        bob_version_before, phone_version_before,
        "Bob must have received the phone's post-link broadcast before checking pending exclusion"
    );
    let before_it_started = bob_writes_to(&alice.bob, &alice.met.a_at_b, &alice.tablet);

    publish(&alice.relays, &mut alice.tablet);
    publish_registry(&alice.relays, &mut alice.phone);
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
fn a_pending_device_is_not_in_a_push_from_another_device() {
    let mut alice = met_then_linked(link_tablet);
    // Establish the tablet as active before linking the unstarted laptop
    // (Slice 7 Consult F3: newly linked devices stay pending until they start).
    the_tablet_starts(&mut alice);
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

    carry_sequenced(phone, tablet, take_sequenced_journal(phone, tablet));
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

// @internal
#[test]
fn revoking_tablet_pushes_new_registry_to_contact_even_with_unacked_prior_push() {
    // Kimi F6: phone pushes a 2-device registry to Bob (outstanding, Bob has
    // not ACKed yet), then immediately revokes tablet before Bob responds ->
    // `ActivationTracker::may_push` must still push the newer revocation so Bob
    // drops the tablet once he syncs.
    let mut alice = met_then_linked_unwarmed(link_tablet);
    the_tablet_starts(&mut alice);
    assert!(
        bob_writes_to(&alice.bob, &alice.met.a_at_b, &alice.tablet),
        "Bob must initially address the started tablet"
    );
    // Note: Bob read the 2-device push, but phone has NOT synced Bob's ACK yet,
    // so phone's ActivationTracker still has an outstanding unacknowledged push.
    let tracker_before = alice
        .phone
        .storage()
        .registry_activation()
        .load_activation(&alice.met.b_at_a)
        .expect("tracker")
        .expect("outstanding push recorded");
    assert!(
        tracker_before.outstanding_push().is_some(),
        "prior push must still be unacknowledged on phone"
    );

    let tablet_idx = alice
        .phone
        .list_devices()
        .expect("devices")
        .iter()
        .position(|d| !d.is_current)
        .expect("tablet");
    alice
        .phone
        .revoke_device(tablet_idx)
        .expect("revoke tablet while prior push is unacked");

    publish_registry(&alice.relays, &mut alice.phone);
    sync(&mut alice.bob);
    assert!(
        !bob_writes_to(&alice.bob, &alice.met.a_at_b, &alice.tablet),
        "Bob must stop addressing the revoked tablet even when prior push was unacked"
    );
}
