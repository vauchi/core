// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A device linked into a phone and tablet that hold bio A: whether an
//! edit made around the link reaches it, and whether a sibling that learns
//! of it late reaches it (vauchi/private#1559). The case of an edit the
//! tablet still holds undelivered at the link is vauchi/private#1558's and
//! is tested with its fix. Every link runs the app's channel link
//! (`DeviceSyncOrchestrator::finalize_device_link_channel`, the joiner's
//! `adopt_device_link_response_with_digest`, the host's ceremony ack), and
//! every item travels through cohort ticks over in-process relays.

#![cfg(all(feature = "network-http", feature = "testing"))]

use vauchi_core::Vauchi;
use vauchi_core::clock::Clock as _;

use crate::common::keychain::Keychain;
use crate::common::own_devices::{device_id, orchestrator, publish, warm_own_device_channel};
use crate::common::relay_installs::{Install, Relays, sync};
use crate::device_link_pictures_tests::link_via_channel_without_pictures;

pub(crate) struct Three {
    pub(crate) relays: Relays,
    pub(crate) phone: Vauchi,
    pub(crate) tablet: Vauchi,
    pub(crate) laptop: Vauchi,
    _installs: [Install; 3],
}

impl Three {
    /// The tablet's app restarts: a new engine opens its install's files.
    pub(crate) fn restart_tablet(&mut self) {
        self.tablet = self._installs[1].open(&self.relays);
    }

    /// Closes the tablet for good and returns a copy of its files and its
    /// keychain: a test runs several cases from that one state on copies
    /// of it.
    pub(crate) fn close_tablet_into_a_copy(&mut self) -> Install {
        self.close_tablet();
        self._installs[1].copy_with_keychain()
    }

    /// Closes the tablet, runs `change` on its profile directory while
    /// nothing holds it open, then opens it again.
    pub(crate) fn with_tablet_closed(&mut self, change: impl FnOnce(&std::path::Path)) {
        self.close_tablet();
        change(self._installs[1].dir.path());
        self.restart_tablet();
    }

    /// The tablet's app is closed: an in-memory stand-in takes its place
    /// until [`Self::restart_tablet`].
    pub(crate) fn close_tablet(&mut self) {
        let stand_in = Vauchi::in_memory().expect("stand-in");
        drop(std::mem::replace(&mut self.tablet, stand_in));
    }

    /// A second engine on the phone's profile, as a second process opens
    /// it while the first runs.
    pub(crate) fn open_phone_again(&self) -> Vauchi {
        self._installs[0].open(&self.relays)
    }

    /// The phone's keychain, to act from inside one of its rounds.
    pub(crate) fn phone_keychain(&self) -> std::sync::Arc<Keychain> {
        self._installs[0].keychain().expect("a keychain").clone()
    }

    pub(crate) fn tablet_install(&self) -> &Install {
        &self._installs[1]
    }

    pub(crate) fn tablet_directory(&self) -> &std::path::Path {
        self._installs[1].dir.path()
    }
}

pub(crate) fn bio(device: &Vauchi) -> Option<String> {
    device
        .own_card()
        .expect("card")
        .and_then(|card| card.bio().map(str::to_string))
}

pub(crate) fn set_bio(device: &Vauchi, bio: &str) {
    let mut card = device.own_card().expect("card").expect("own card");
    card.set_bio(bio).expect("bio");
    device.update_own_card(&card).expect("edit");
}

/// The phone holds bio A and links the tablet; neither has published since.
/// The laptop has no identity.
pub(crate) fn phone_and_tablet_linked() -> Three {
    let relays = Relays::start();
    let installs = [Install::new(), Install::new(), Install::new()];
    let [mut phone, mut tablet, laptop] = installs.each_ref().map(|i| i.open(&relays));
    phone.create_identity("Alice").expect("identity");
    set_bio(&phone, "A");
    let now = relays.clock.unix_seconds();
    link_via_channel_without_pictures(&phone, &mut tablet, "Tablet", now);
    Three {
        relays,
        phone,
        tablet,
        laptop,
        _installs: installs,
    }
}

/// As [`phone_and_tablet_linked`], the channel then warmed until neither
/// journal nor outbox holds anything.
pub(crate) fn phone_and_tablet_on_a() -> Three {
    let mut w = phone_and_tablet_linked();
    warm_own_device_channel(&w.relays, &mut w.phone, &mut w.tablet);
    w
}

pub(crate) fn link_laptop(w: &mut Three) {
    let now = w.relays.clock.unix_seconds();
    link_via_channel_without_pictures(&w.phone, &mut w.laptop, "Laptop", now);
}

pub(crate) fn outbox(device: &Vauchi) -> usize {
    device
        .storage()
        .stream()
        .load_outbox_snapshot()
        .expect("outbox")
        .outbox
        .total_entries()
}

pub(crate) fn pending(from: &Vauchi, to: &Vauchi) -> Vec<String> {
    orchestrator(from)
        .pending_for_device(&device_id(to))
        .iter()
        .map(|item| format!("{item:?}").chars().take(48).collect())
        .collect()
}

/// Every device publishes in turn, phone, laptop, tablet, until no journal
/// and no outbox holds anything; the rounds it took, `None` when 24 rounds
/// left something.
pub(crate) fn sync_until_still(w: &mut Three) -> Option<usize> {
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
            return Some(round);
        }
    }
    None
}

fn report(
    case: &str,
    w: &Three,
    rounds: Option<usize>,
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
        "LATE-JOIN {case}: rounds {rounds:?}; bio phone {:?} tablet {:?} laptop {:?}; tablet's \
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

/// Who publishes first in each round after the laptop's link.
#[derive(Clone, Copy)]
pub(crate) enum Order {
    /// Phone, laptop, tablet: the laptop's first publication is out before
    /// the tablet holds the registry that lists it, as when the new device
    /// syncs right after its link.
    LaptopBeforeTablet,
    /// Phone, tablet, laptop: the tablet holds the 3-device registry before
    /// the laptop first publishes.
    TabletBeforeLaptop,
}

pub(crate) fn rounds(w: &mut Three, order: Order, count: usize) {
    for _ in 0..count {
        publish(&w.relays, &mut w.phone);
        match order {
            Order::LaptopBeforeTablet => {
                publish(&w.relays, &mut w.laptop);
                publish(&w.relays, &mut w.tablet);
            }
            Order::TabletBeforeLaptop => {
                publish(&w.relays, &mut w.tablet);
                publish(&w.relays, &mut w.laptop);
            }
        }
    }
}

/// The phone links the laptop and every device publishes in `order` for
/// six rounds; then the tablet, which by then lists the laptop, sets bio C
/// and twelve more rounds run. Returns the laptop's bio and what the tablet
/// still journals for it.
fn tablet_edit_after_the_link(order: Order) -> (Option<String>, usize) {
    let mut w = phone_and_tablet_on_a();
    link_laptop(&mut w);
    rounds(&mut w, order, 6);
    set_bio(&w.tablet, "C");
    rounds(&mut w, order, 12);
    (bio(&w.laptop), pending(&w.tablet, &w.laptop).len())
}

/// The tablet learns of the laptop in the same tick as, or after, it reads
/// the laptop's first publication: the tablet-to-laptop direction never
/// carries anything (vauchi/private#1558 round 19).
// @internal
#[test]
fn a_sibling_that_learns_of_a_new_device_after_its_first_publication_reaches_it() {
    assert_eq!(
        tablet_edit_after_the_link(Order::LaptopBeforeTablet),
        (Some("C".into()), 0),
        "(the laptop's bio, the tablet's journal rows for the laptop)"
    );
}

/// Control: the tablet lists the laptop before the laptop first publishes.
// @internal
#[test]
fn a_sibling_that_learns_of_a_new_device_before_its_first_publication_reaches_it() {
    assert_eq!(
        tablet_edit_after_the_link(Order::TabletBeforeLaptop),
        (Some("C".into()), 0),
        "(the laptop's bio, the tablet's journal rows for the laptop)"
    );
}

/// The phone links the laptop; in the first round only, the laptop
/// publishes before the tablet, so the tablet reads the laptop's first
/// refresh in the tick whose read gives it the registry that lists the
/// laptop. Every later round runs in the order that works. Returns the
/// laptop's bio after the tablet's edit and the tablet's rows for it.
fn one_round_laptop_first_then_tablet_edits() -> (Option<String>, usize) {
    let mut w = phone_and_tablet_on_a();
    link_laptop(&mut w);
    rounds(&mut w, Order::LaptopBeforeTablet, 1);
    rounds(&mut w, Order::TabletBeforeLaptop, 5);
    set_bio(&w.tablet, "C");
    rounds(&mut w, Order::TabletBeforeLaptop, 6);
    (bio(&w.laptop), pending(&w.tablet, &w.laptop).len())
}

/// One tick decides it: a sibling that learns of a new device in the read
/// that also carries the new device's first refresh never sends to it
/// within the week, whatever the order afterwards (vauchi/private#1559).
// @internal
#[test]
fn a_sibling_that_learns_of_a_new_device_in_the_read_of_its_first_refresh_reaches_it() {
    assert_eq!(
        one_round_laptop_first_then_tablet_edits(),
        (Some("C".into()), 0),
        "(the laptop's bio, the tablet's journal rows for the laptop)"
    );
}

/// Which reaches the relay first while the tablet is away.
#[derive(Clone, Copy)]
enum FirstOnRelay {
    /// The phone's tick with the registry change, then the laptop's first.
    RegistryChange,
    /// The laptop's first tick, with its refresh toward the tablet, then
    /// the phone's.
    Refresh,
}

/// The tablet syncs as the app does after being away: at once again while
/// its read is still behind, all in one minute.
pub(crate) fn catch_up(w: &mut Three) {
    let mark = w.relays.mark();
    for _ in 0..64 {
        sync(&mut w.tablet);
        let due = w.tablet.time_until_sync_due().unwrap_or_default();
        if due > std::time::Duration::from_secs(1) {
            break;
        }
    }
    w.relays.deliver_since(mark);
}

/// The tablet is away while the phone links the laptop and for `away`
/// rounds of the phone and the laptop; it catches up, every device
/// publishes for five rounds, the tablet sets C and six more rounds run.
/// Returns the laptop's bio and the tablet's rows for the laptop.
fn tablet_away_while_the_laptop_is_linked(
    first: FirstOnRelay,
    away: usize,
) -> (Option<String>, usize) {
    let mut w = phone_and_tablet_on_a();
    link_laptop(&mut w);
    for _ in 0..away {
        match first {
            FirstOnRelay::RegistryChange => {
                publish(&w.relays, &mut w.phone);
                publish(&w.relays, &mut w.laptop);
            }
            FirstOnRelay::Refresh => {
                publish(&w.relays, &mut w.laptop);
                publish(&w.relays, &mut w.phone);
            }
        }
    }
    catch_up(&mut w);
    rounds(&mut w, Order::TabletBeforeLaptop, 5);
    set_bio(&w.tablet, "C");
    rounds(&mut w, Order::TabletBeforeLaptop, 6);
    (bio(&w.laptop), pending(&w.tablet, &w.laptop).len())
}

/// Forty rounds away: the catch-up takes a tick and two further reads, and
/// the tick's read holds both the registry change and the laptop's first
/// refresh (vauchi/private#1559 round 21).
const AWAY: usize = 40;

/// The tablet comes back to the phone's registry change and, a minute
/// later on the relay, the laptop's first refresh.
// @internal
#[test]
fn a_sibling_away_during_a_link_reaches_the_new_device_when_the_registry_change_came_first() {
    assert_eq!(
        tablet_away_while_the_laptop_is_linked(FirstOnRelay::RegistryChange, AWAY),
        (Some("C".into()), 0),
        "(the laptop's bio, the tablet's journal rows for the laptop)"
    );
}

/// The tablet comes back to the laptop's first refresh and, a minute later
/// on the relay, the phone's registry change.
// @internal
#[test]
fn a_sibling_away_during_a_link_reaches_the_new_device_when_its_refresh_came_first() {
    assert_eq!(
        tablet_away_while_the_laptop_is_linked(FirstOnRelay::Refresh, AWAY),
        (Some("C".into()), 0),
        "(the laptop's bio, the tablet's journal rows for the laptop)"
    );
}

/// The tablet sets C and six rounds run in the order that works; then the
/// laptop sets D and six more. Returns, after the first six, the laptop's
/// bio and the tablet's rows for the laptop, and at the end the tablet's
/// bio and the laptop's rows for the tablet: both directions between the
/// two.
pub(crate) fn edits_both_ways(w: &mut Three) -> (Option<String>, usize, Option<String>, usize) {
    set_bio(&w.tablet, "C");
    rounds(w, Order::TabletBeforeLaptop, 6);
    let toward_laptop = (bio(&w.laptop), pending(&w.tablet, &w.laptop).len());
    set_bio(&w.laptop, "D");
    rounds(w, Order::TabletBeforeLaptop, 6);
    (
        toward_laptop.0,
        toward_laptop.1,
        bio(&w.tablet),
        pending(&w.laptop, &w.tablet).len(),
    )
}

/// Round 20's case in both directions: one round in which the laptop
/// publishes before the tablet, then the order that works.
// @internal
#[test]
fn a_sibling_that_learns_of_a_new_device_in_the_read_of_its_first_refresh_edits_both_ways() {
    let mut w = phone_and_tablet_on_a();
    link_laptop(&mut w);
    rounds(&mut w, Order::LaptopBeforeTablet, 1);
    rounds(&mut w, Order::TabletBeforeLaptop, 5);
    assert_eq!(
        edits_both_ways(&mut w),
        (Some("C".into()), 0, Some("D".into()), 0),
        "(laptop's bio, tablet's rows for it; tablet's bio, laptop's rows for it)"
    );
}

/// The tablet reads the laptop's first refresh a tick before the phone
/// publishes the registry change that lists the laptop: in the first round
/// after the link the laptop publishes, then the tablet, then the phone.
/// The phone sends the change on its next tick: the ceremony ack only
/// journals it (`DeviceSyncOrchestrator::persist_device_registry_change`).
// @internal
#[test]
fn a_sibling_that_reads_a_new_device_s_refresh_before_the_registry_change_edits_both_ways() {
    let mut w = phone_and_tablet_on_a();
    link_laptop(&mut w);
    publish(&w.relays, &mut w.laptop);
    publish(&w.relays, &mut w.tablet);
    publish(&w.relays, &mut w.phone);
    rounds(&mut w, Order::TabletBeforeLaptop, 5);
    assert_eq!(
        edits_both_ways(&mut w),
        (Some("C".into()), 0, Some("D".into()), 0),
        "(laptop's bio, tablet's rows for it; tablet's bio, laptop's rows for it)"
    );
}

/// Control: the tablet lists the laptop before the laptop first publishes.
// @internal
#[test]
fn a_sibling_that_learns_of_a_new_device_before_its_first_refresh_edits_both_ways() {
    let mut w = phone_and_tablet_on_a();
    link_laptop(&mut w);
    rounds(&mut w, Order::TabletBeforeLaptop, 6);
    assert_eq!(
        edits_both_ways(&mut w),
        (Some("C".into()), 0, Some("D".into()), 0),
        "(laptop's bio, tablet's rows for it; tablet's bio, laptop's rows for it)"
    );
}
