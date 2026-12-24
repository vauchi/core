// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! One person's own devices on in-memory installs, and the carriage of their
//! sync items in process: what a sibling accepts and applies when a batch
//! arrives, without the carrier that does not exist yet
//! (vauchi/private#1486).

use vauchi_core::api::sync::DeviceSyncOrchestrator;
use vauchi_core::clock::Clock as _;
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

/// As [`take_journal`], preserving each item's monotonic per-origin sequence
/// from `device_sync_pending` so tests exercise the carrier's sequenced receive
/// path and per-origin sequence floor (vauchi/private#1486 slice 5b, T12/T13).
pub fn take_sequenced_journal(from: &Vauchi, to: &Vauchi) -> Vec<(SyncItem, Option<u64>)> {
    let target = device_id(to);
    let rows = from
        .storage()
        .sync()
        .load_all_pending_items()
        .expect("pending")
        .remove(&target)
        .unwrap_or_default();
    let items: Vec<(SyncItem, Option<u64>)> = rows
        .into_iter()
        .map(|(_, item, seq)| (item, Some(seq)))
        .collect();
    let mut sender = orchestrator(from);
    let version = sender.version_vector().get(&device_id(from));
    sender
        .mark_synced(&target, version)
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

/// As [`accept`], passing each item through the carrier's sequenced receive
/// path (`process_ordered_items_for_testing`) so the per-origin floor is
/// persisted and enforced.
pub fn accept_sequenced(
    from: &Vauchi,
    to: &Vauchi,
    items: Vec<(SyncItem, Option<u64>)>,
) -> Vec<SyncItem> {
    orchestrator(to)
        .process_ordered_items_for_testing(items, &device_id(from))
        .expect("accepted sequenced")
}

/// `to` accepts and applies `items` from `from`; how many it applied.
pub fn carry(from: &Vauchi, to: &Vauchi, items: Vec<SyncItem>) -> usize {
    let accepted = accept(from, to, items);
    to.apply_sync_items(accepted).expect("applied")
}

/// As [`carry`], through the carrier's sequenced receive path (T12/T13).
pub fn carry_sequenced(from: &Vauchi, to: &Vauchi, items: Vec<(SyncItem, Option<u64>)>) -> usize {
    let accepted = accept_sequenced(from, to, items);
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

impl Linked {
    /// The tablet's app restarts: a new engine opens its install's files.
    pub fn restart_tablet(&mut self) {
        self.tablet = self._installs[1].open(&self.relays);
    }

    /// The phone's app restarts.
    pub fn restart_phone(&mut self) {
        self.phone = self._installs[0].open(&self.relays);
    }

    /// Bob's app restarts.
    pub fn restart_bob(&mut self) {
        self.bob = self._installs[2].open(&self.relays);
    }
}

/// The phone meets Bob, then links the tablet with `link`: Bob does not
/// know the tablet.
pub fn met_then_linked(link: fn(&Vauchi, &mut Vauchi)) -> Linked {
    linked_with_options(true, link, true, false)
}

/// As [`met_then_linked`], with the cohort store retaining every warmup write.
pub fn met_then_linked_with_cohort_store(link: fn(&Vauchi, &mut Vauchi)) -> Linked {
    linked_with_options(true, link, true, true)
}

/// Like [`met_then_linked`] without warming the own-device channel, so the
/// newly linked tablet has not completed its first sync yet (T5).
pub fn met_then_linked_unwarmed(link: fn(&Vauchi, &mut Vauchi)) -> Linked {
    linked_with_options(true, link, false, false)
}

/// As [`met_then_linked`], with the phone↔tablet own-device channel already
/// warmed while Bob still holds only the phone's 1-device registry and has not
/// yet received any `0x05` contact registry push for the tablet.
pub fn met_then_linked_bob_unaware(link: fn(&Vauchi, &mut Vauchi)) -> Linked {
    let relays = Relays::start();
    let installs = [Install::new(), Install::new(), Install::new()];
    let [mut phone, mut tablet, mut bob] = installs.each_ref().map(|i| i.open(&relays));
    phone.create_identity("Alice").expect("identity");
    bob.create_identity("Bob").expect("identity");
    let phone_id = device_id(&phone);
    let alice_pk = *phone.identity().expect("identity").signing_public_key();
    let one_device_broadcast = phone
        .own_registry_broadcast(phone.identity().expect("identity"))
        .expect("1-device broadcast");
    link(&phone, &mut tablet);
    warm_own_device_channel(&relays, &mut phone, &mut tablet);
    let now = relays.clock.unix_seconds();
    let met = cohort_meet(&phone, &bob, now);
    // Keep Bob at Alice's pre-link 1-device registry (no 0x05 push delivered).
    bob.storage()
        .device()
        .delete_contact_device_registry(&met.a_at_b)
        .expect("clear 2-device registry at Bob");
    bob.storage()
        .device()
        .save_contact_device_registry(&met.a_at_b, &one_device_broadcast, &alice_pk, u64::MAX / 2)
        .expect("pin 1-device registry at Bob");
    // Give tablet Bob's initial contact row (as `link_tablet_with_the_phone_s_state`
    // does) and clear the `ContactAdded` pending row that `cohort_meet` just
    // journaled so the phone starts with a clean own-device queue.
    let bob_at_phone = phone
        .get_contact(&met.b_at_a)
        .expect("lookup")
        .expect("Bob at phone");
    tablet
        .storage()
        .contacts()
        .save_contact(&bob_at_phone)
        .expect("copy Bob to tablet");
    let tablet_id = device_id(&tablet);
    let mut orch = orchestrator(&phone);
    let ver = orch.version_vector().get(&phone_id);
    orch.mark_synced(&tablet_id, ver)
        .expect("clear initial add");
    assert_eq!(
        bob.notice_peer_devices(&met.a_at_b).expect("Bob peers"),
        vec![phone_id],
        "Bob must address only the phone"
    );
    Linked {
        relays,
        phone,
        tablet,
        bob,
        met,
        _installs: installs,
    }
}

/// The phone links the tablet, then meets Bob: Bob learns both devices.
pub fn linked_then_met() -> Linked {
    linked_with_options(false, link_tablet, true, false)
}

fn linked_with_options(
    meet_first: bool,
    link: fn(&Vauchi, &mut Vauchi),
    warm: bool,
    serve_store: bool,
) -> Linked {
    let relays = Relays::start();
    if serve_store {
        relays
            .outer
            .serve_cohort_reads_as_the_relay(relays.clock.clone(), 0);
    }
    let installs = [Install::new(), Install::new(), Install::new()];
    let [mut phone, mut tablet, mut bob] = installs.each_ref().map(|i| i.open(&relays));
    phone.create_identity("Alice").expect("identity");
    bob.create_identity("Bob").expect("identity");
    let met = if meet_first {
        let met = cohort_meet(&phone, &bob, NOW);
        link(&phone, &mut tablet);
        if warm {
            warm_own_device_channel(&relays, &mut phone, &mut tablet);
        }
        met
    } else {
        link(&phone, &mut tablet);
        if warm {
            warm_own_device_channel(&relays, &mut phone, &mut tablet);
        }
        cohort_meet(&phone, &bob, relays.clock.unix_seconds())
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

/// Completes the post-link Rule E epoch-1 handshake and drains post-link
/// registry/handshake stream items between `phone` and `tablet` (R6: own-device
/// directions hold real items in epoch 0 until epoch 1 is confirmed).
pub fn warm_own_device_channel(relays: &Relays, phone: &mut Vauchi, tablet: &mut Vauchi) {
    let phone_id = device_id(phone);
    let tablet_id = device_id(tablet);
    for round in 0..8 {
        publish(relays, phone);
        publish(relays, tablet);
        if round >= 2 {
            let phone_idle = orchestrator(phone)
                .pending_for_device(&tablet_id)
                .is_empty()
                && phone
                    .storage()
                    .stream()
                    .load_outbox_snapshot()
                    .expect("phone outbox")
                    .outbox
                    .total_entries()
                    == 0;
            let tablet_idle = orchestrator(tablet)
                .pending_for_device(&phone_id)
                .is_empty()
                && tablet
                    .storage()
                    .stream()
                    .load_outbox_snapshot()
                    .expect("tablet outbox")
                    .outbox
                    .total_entries()
                    == 0;
            if phone_idle && tablet_idle {
                break;
            }
        }
    }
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
