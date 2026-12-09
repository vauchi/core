// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A device linked while a sibling still holds an undelivered edit
//! (vauchi/private#1558): the phone and the tablet hold bio A; the tablet
//! sets B and its item is not delivered yet; the phone links the laptop.
//! Every link runs the app's channel link
//! (`DeviceSyncOrchestrator::finalize_device_link_channel`, the joiner's
//! `adopt_device_link_response_with_digest`, the host's ceremony ack), and
//! every item travels through cohort ticks over in-process relays.

#![cfg(all(feature = "network-http", feature = "testing"))]

use vauchi_core::Vauchi;
use vauchi_core::clock::Clock as _;

use crate::common::own_devices::{device_id, orchestrator, publish, warm_own_device_channel};
use crate::common::relay_installs::{Install, Relays};
use crate::device_link_pictures_tests::link_via_channel_without_pictures;

struct Three {
    relays: Relays,
    phone: Vauchi,
    tablet: Vauchi,
    laptop: Vauchi,
    _installs: [Install; 3],
}

fn bio(device: &Vauchi) -> Option<String> {
    device
        .own_card()
        .expect("card")
        .and_then(|card| card.bio().map(str::to_string))
}

fn set_bio(device: &Vauchi, bio: &str) {
    let mut card = device.own_card().expect("card").expect("own card");
    card.set_bio(bio).expect("bio");
    device.update_own_card(&card).expect("edit");
}

/// The phone holds bio A and links the tablet; the channel is warmed until
/// neither journal nor outbox holds anything. The laptop has no identity.
fn phone_and_tablet_on_a() -> Three {
    let relays = Relays::start();
    let installs = [Install::new(), Install::new(), Install::new()];
    let [mut phone, mut tablet, laptop] = installs.each_ref().map(|i| i.open(&relays));
    phone.create_identity("Alice").expect("identity");
    set_bio(&phone, "A");
    let now = relays.clock.unix_seconds();
    link_via_channel_without_pictures(&phone, &mut tablet, "Tablet", now);
    warm_own_device_channel(&relays, &mut phone, &mut tablet);
    Three {
        relays,
        phone,
        tablet,
        laptop,
        _installs: installs,
    }
}

fn link_laptop(w: &mut Three) {
    let now = w.relays.clock.unix_seconds();
    link_via_channel_without_pictures(&w.phone, &mut w.laptop, "Laptop", now);
}

fn outbox(device: &Vauchi) -> usize {
    device
        .storage()
        .stream()
        .load_outbox_snapshot()
        .expect("outbox")
        .outbox
        .total_entries()
}

fn pending(from: &Vauchi, to: &Vauchi) -> Vec<String> {
    orchestrator(from)
        .pending_for_device(&device_id(to))
        .iter()
        .map(|item| format!("{item:?}").chars().take(48).collect())
        .collect()
}

/// Every device publishes in turn, phone, laptop, tablet, until no journal
/// and no outbox holds anything; the rounds it took.
fn sync_until_still(w: &mut Three) -> usize {
    for round in 1..=24 {
        publish(&w.relays, &mut w.phone);
        publish(&w.relays, &mut w.laptop);
        publish(&w.relays, &mut w.tablet);
        let devices = [&w.phone, &w.tablet, &w.laptop];
        let journals_empty = devices.iter().all(|from| {
            devices
                .iter()
                .filter(|to| device_id(to) != device_id(from))
                .all(|to| pending(from, to).is_empty())
        });
        if journals_empty && devices.iter().all(|device| outbox(device) == 0) {
            return round;
        }
    }
    24
}

fn report(
    case: &str,
    w: &Three,
    rounds: usize,
) -> (Option<String>, Option<String>, Option<String>) {
    let tablet_identity = w.tablet.identity().expect("identity");
    let registry = w
        .tablet
        .storage()
        .device()
        .load_device_registry_if_own(tablet_identity)
        .expect("registry")
        .expect("the tablet holds a registry");
    eprintln!(
        "LATE-JOIN {case}: rounds {rounds}; bio phone {:?} tablet {:?} laptop {:?}; tablet's \
         registry v{} lists {} devices, the laptop {}",
        bio(&w.phone),
        bio(&w.tablet),
        bio(&w.laptop),
        registry.version(),
        registry.device_count(),
        registry.find_device(&device_id(&w.laptop)).is_some()
    );
    let names = [
        ("phone", &w.phone),
        ("tablet", &w.tablet),
        ("laptop", &w.laptop),
    ];
    for (from_name, from) in names {
        for (to_name, to) in names {
            if from_name != to_name {
                eprintln!(
                    "LATE-JOIN {case}: pending {from_name}->{to_name} {:?}",
                    pending(from, to)
                );
            }
        }
    }
    (bio(&w.phone), bio(&w.tablet), bio(&w.laptop))
}

// @internal
#[test]
fn a_laptop_linked_while_the_tablet_s_bio_edit_is_undelivered_ends_on_it() {
    let mut w = phone_and_tablet_on_a();
    set_bio(&w.tablet, "B");
    link_laptop(&mut w);
    let rounds = sync_until_still(&mut w);

    assert_eq!(
        report("tablet edit undelivered", &w, rounds),
        (Some("B".into()), Some("B".into()), Some("B".into())),
        "(phone, tablet, laptop) bio"
    );
}

/// Control: the phone itself holds the undelivered edit when it links the
/// laptop, so the snapshot carries it.
// @internal
#[test]
fn a_laptop_linked_while_the_phone_s_bio_edit_is_undelivered_ends_on_it() {
    let mut w = phone_and_tablet_on_a();
    set_bio(&w.phone, "B");
    link_laptop(&mut w);
    let rounds = sync_until_still(&mut w);

    assert_eq!(
        report("phone edit undelivered", &w, rounds),
        (Some("B".into()), Some("B".into()), Some("B".into())),
        "(phone, tablet, laptop) bio"
    );
}

/// Control: the tablet's edit reaches the phone before the link, so the
/// snapshot carries it.
// @internal
#[test]
fn a_laptop_linked_after_the_tablet_s_bio_edit_reached_the_phone_ends_on_it() {
    let mut w = phone_and_tablet_on_a();
    set_bio(&w.tablet, "B");
    let mut delivered = 0;
    while bio(&w.phone).as_deref() != Some("B") && delivered < 8 {
        publish(&w.relays, &mut w.tablet);
        publish(&w.relays, &mut w.phone);
        delivered += 1;
    }
    let phone_before_link = bio(&w.phone);
    link_laptop(&mut w);
    let rounds = sync_until_still(&mut w);

    assert_eq!(
        (
            phone_before_link,
            report("tablet edit delivered first", &w, rounds)
        ),
        (
            Some("B".into()),
            (Some("B".into()), Some("B".into()), Some("B".into()))
        ),
        "(phone before the link, (phone, tablet, laptop) bio)"
    );
}
