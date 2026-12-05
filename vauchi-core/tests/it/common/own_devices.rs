// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! One person's own devices on in-memory installs, and the carriage of their
//! sync items in process: what a sibling accepts and applies when a batch
//! arrives, without the carrier that does not exist yet
//! (vauchi/private#1486).

use vauchi_core::api::sync::DeviceSyncOrchestrator;
use vauchi_core::identity::{DeviceNumber, DeviceRegistry};
use vauchi_core::sync::SyncItem;
use vauchi_core::{Identity, Vauchi};

use super::cohort_relay::{Met, cohort_meet};
use super::helpers::{create_vauchi_with_identity, offline};
use super::relay_installs::{Install, Relays, sync};
use super::signed_gateway::NOW;
use vauchi_core_testkit::scenarios::duress_mode::worker::link_tablet;

/// Alice's phone, device 0, and `siblings` devices joined to its identity,
/// each holding the one registry the identity signed that lists them all.
pub fn own_devices(siblings: u32) -> Vec<Vauchi> {
    let mut devices = vec![create_vauchi_with_identity("Alice")];
    for number in 1..=siblings {
        let mut joined = offline(Vauchi::in_memory().expect("install"));
        joined
            .set_identity(device_of(&devices[0], number))
            .expect("the sibling holds the identity");
        devices.push(joined);
    }
    list_together(&devices.iter().collect::<Vec<_>>());
    devices
}

/// Device `number` of `phone`'s identity, as a link gives it.
pub fn device_of(phone: &Vauchi, number: u32) -> Identity {
    let identity = phone.identity().expect("identity");
    Identity::from_device_link(
        *identity.master_seed(),
        "Alice".into(),
        DeviceNumber::from_u32(number),
        format!("device {number}"),
        0,
    )
}

/// Every one of `devices` holds the registry, signed by their identity,
/// that lists them all, the first one first.
pub fn list_together(devices: &[&Vauchi]) {
    let registry = registry_listing(devices);
    for device in devices {
        device
            .storage()
            .device()
            .save_device_registry(&registry)
            .expect("the registry is saved");
    }
}

fn registry_listing(devices: &[&Vauchi]) -> DeviceRegistry {
    let identity = devices[0].identity().expect("identity");
    let mut registry = identity.initial_device_registry();
    for device in &devices[1..] {
        let entry = device
            .identity()
            .expect("identity")
            .device_info()
            .to_registered(identity.master_seed());
        registry
            .add_device(entry, identity.signing_keypair())
            .expect("the device is listed");
    }
    registry
}

pub fn device_id(device: &Vauchi) -> [u8; 32] {
    *device.identity().expect("identity").device_id()
}

/// `device`'s orchestrator over the registry it holds.
pub fn orchestrator(device: &Vauchi) -> DeviceSyncOrchestrator<'_> {
    let identity = device.identity().expect("identity");
    let registry = device
        .storage()
        .device()
        .load_device_registry_if_own(identity)
        .expect("registry")
        .expect("the device holds its registry");
    DeviceSyncOrchestrator::load(device.storage(), identity.create_device_info(0), registry)
        .expect("orchestrator")
}

/// The items `from` journaled for `to` since the last take, marked carried.
pub fn take_journal(from: &Vauchi, to: &Vauchi) -> Vec<SyncItem> {
    let mut sender = orchestrator(from);
    let items = sender.pending_for_device(&device_id(to)).to_vec();
    let version = sender.version_vector().get(&device_id(from));
    sender
        .mark_synced(&device_id(to), version)
        .expect("marked carried");
    items
}

/// The items of `items` that pass `to`'s ordering as a batch from `from`,
/// their stamps recorded, ready to apply. They carry no sequence, as
/// `process_incoming` takes none, so no per-origin floor is kept.
pub fn accept(from: &Vauchi, to: &Vauchi, items: Vec<SyncItem>) -> Vec<SyncItem> {
    orchestrator(to)
        .process_incoming(items, &device_id(from))
        .expect("accepted")
}

/// `to` accepts and applies `items` from `from`; how many it applied.
pub fn carry(from: &Vauchi, to: &Vauchi, items: Vec<SyncItem>) -> usize {
    let accepted = accept(from, to, items);
    to.apply_sync_items(accepted).expect("applied")
}

/// Alice's phone and a tablet linked to it the way the app links one, and
/// Bob, who met the phone; on file-backed installs that sync over cohorts
/// through `relays`.
pub struct Linked {
    pub relays: Relays,
    pub phone: Vauchi,
    pub tablet: Vauchi,
    pub bob: Vauchi,
    /// Bob as the phone holds him, and Alice as Bob holds her.
    pub met: Met,
    _installs: [Install; 3],
}

/// The phone meets Bob, then links the tablet with `link`: Bob does not
/// know the tablet.
pub fn met_then_linked(link: fn(&Vauchi, &mut Vauchi)) -> Linked {
    linked(true, link)
}

/// The phone links the tablet, then meets Bob: Bob learns both devices.
pub fn linked_then_met() -> Linked {
    linked(false, link_tablet)
}

fn linked(meet_first: bool, link: fn(&Vauchi, &mut Vauchi)) -> Linked {
    let relays = Relays::start();
    let installs = [Install::new(), Install::new(), Install::new()];
    let [mut phone, mut tablet, mut bob] = installs.each_ref().map(|i| i.open(&relays));
    phone.create_identity("Alice").expect("identity");
    bob.create_identity("Bob").expect("identity");
    let met = if meet_first {
        let met = cohort_meet(&phone, &bob, NOW);
        link(&phone, &mut tablet);
        met
    } else {
        link(&phone, &mut tablet);
        cohort_meet(&phone, &bob, NOW)
    };
    Linked {
        relays,
        phone,
        tablet,
        bob,
        met,
        _installs: installs,
    }
}

/// `device` syncs and its tick becomes the minute's batches, which the
/// other installs read when they next sync.
pub fn publish(relays: &Relays, device: &mut Vauchi) {
    let mark = relays.mark();
    sync(device);
    relays.deliver_since(mark);
}

/// The content one device can publish in a fast tick: two records of a
/// 512-byte chunk each (`FAST` in `notice/session.rs`, `CHUNK_BYTES` in
/// `notice/content.rs`).
const CONTENT_BYTES_A_TICK: usize = 2 * 512;

/// A bound on the rounds that carry what `from` keeps for `to`: four times
/// the ticks its serialized items fill at one tick's content, so the bound
/// holds whatever the carrier spends on framing, acknowledgements and
/// other traffic, without assuming its rate.
pub fn rounds_to_carry(from: &Vauchi, to: &Vauchi) -> usize {
    let bytes: usize = orchestrator(from)
        .pending_for_device(&device_id(to))
        .iter()
        .map(|item| serde_json::to_vec(item).expect("json").len())
        .sum();
    4 * bytes.div_ceil(CONTENT_BYTES_A_TICK)
}

/// `first` and `second` publish in turn, each reading what the other
/// wrote, until `reached` holds or `rounds` ran out; the rounds it took,
/// `None` if it never held.
pub fn sync_both_until(
    relays: &Relays,
    first: &mut Vauchi,
    second: &mut Vauchi,
    rounds: usize,
    reached: impl Fn(&Vauchi, &Vauchi) -> bool,
) -> Option<usize> {
    (1..=rounds).find(|_| {
        publish(relays, first);
        publish(relays, second);
        reached(first, second)
    })
}
