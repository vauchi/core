// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! One person's phone, the host, and two devices it links, on in-memory
//! installs of one identity, each on its own settable clock, with the
//! picture traffic between them carried in process: the link snapshot and
//! its burst, the own-device journals, and picture requests
//! (vauchi/private#1486, round 15).
//!
//! The link is the snapshot the host builds and the joiner applies, not the
//! ceremony around it: the three devices are listed in one registry from
//! the start, and a joiner takes part only once its snapshot is applied.
//!
//! A saved proptest seed replays the steps and the clocks, not the order of
//! the device ids: those come from the identity, made from the OS's random
//! source, so a counterexample that turns on which id is higher may not
//! replay.

use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use sha2::{Digest, Sha256};
use vauchi_core::Vauchi;
use vauchi_core::api::sync::DeviceSyncOrchestrator;
use vauchi_core::avatar::generate_initials_avatar;
use vauchi_core::clock::{Clock as _, FakeClock};
use vauchi_core::exchange::BurstPictureItem;
use vauchi_core::rng::DeterministicRng;
use vauchi_core::sync::{DeviceLinkIntent, FieldStamp, OwedPictureRef, PictureTarget, SyncItem};

use super::helpers::offline;
use super::own_devices::{
    carry, carry_sequenced, device_id, device_of, list_together, orchestrator, take_journal,
};

pub const HOST: usize = 0;
pub const DEVICES: usize = 3;

/// The two pictures every device holds a stamp for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    Own,
    Group,
}

pub const KEYS: [Key; 2] = [Key::Own, Key::Group];

/// One item on its way to a device: a journal row or a link burst item.
#[derive(Clone, Debug)]
pub enum Delivery {
    Journal {
        from: usize,
        to: usize,
        key: String,
        item: Box<SyncItem>,
        sequence: u64,
    },
    Burst {
        to: usize,
        item: BurstPictureItem,
    },
}

pub struct Fleet {
    pub devices: Vec<Vauchi>,
    clocks: Vec<Arc<FakeClock>>,
    skews: [i64; DEVICES],
    base: u64,
    pub linked: [bool; DEVICES],
    pub group: String,
    in_flight: Vec<(usize, BurstPictureItem)>,
    painted: u8,
}

fn hash(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

impl Fleet {
    /// The host holds its own picture and a group picture, stamped or, as
    /// an install from before the stamps, unstamped; each device's clock
    /// reads `base` plus its skew. `seed` fixes what the installs draw from
    /// the injected rng; the identity's master seed comes from the OS, so
    /// the device ids, and the order in which they break stamp ties, differ
    /// from run to run (vauchi/private#1486, gate-6 red team Codex F6).
    pub fn new(base: u64, skews: [i64; DEVICES], host_stamped: bool, seed: u64) -> Self {
        let clocks: Vec<Arc<FakeClock>> = (0..DEVICES)
            .map(|_| Arc::new(FakeClock::new(UNIX_EPOCH)))
            .collect();
        let mut devices: Vec<Vauchi> = clocks
            .iter()
            .zip(0u64..)
            .map(|(clock, device)| {
                let rng = DeterministicRng::shared(seed.wrapping_add(device));
                offline(Vauchi::in_memory_with_clock_and_rng(clock.clone(), rng).expect("install"))
            })
            .collect();
        Self::set_clocks(&clocks, base, skews);
        devices[HOST].create_identity("Alice").expect("identity");
        for number in 1..DEVICES {
            let identity = device_of(&devices[HOST], u32::try_from(number).expect("a number"));
            devices[number]
                .set_identity(identity)
                .expect("the joiner holds the identity");
        }
        list_together(&devices.iter().collect::<Vec<_>>());
        let mut fleet = Self {
            devices,
            clocks,
            skews,
            base,
            linked: [true, false, false],
            group: String::new(),
            in_flight: Vec::new(),
            painted: 0,
        };
        let own = fleet.fresh_bytes();
        fleet.devices[HOST]
            .set_own_avatar(&own)
            .expect("own picture");
        fleet.group = fleet.devices[HOST]
            .create_group("Friends")
            .expect("group")
            .id()
            .to_string();
        let group_picture = fleet.fresh_bytes();
        fleet.devices[HOST]
            .set_group_avatar_override(&fleet.group, Some(&group_picture))
            .expect("group picture");
        if !host_stamped {
            let sync = fleet.devices[HOST].storage().sync();
            let mut stamps = sync.load_field_timestamps().expect("stamps");
            for key in KEYS {
                stamps.remove(&fleet.target(key).conflict_key());
            }
            sync.save_field_timestamps(&stamps).expect("unstamped");
        }
        for joiner in 1..DEVICES {
            take_journal(&fleet.devices[HOST], &fleet.devices[joiner]);
        }
        fleet
    }

    fn set_clocks(clocks: &[Arc<FakeClock>], base: u64, skews: [i64; DEVICES]) {
        for (clock, skew) in clocks.iter().zip(skews) {
            let reading = base.saturating_add_signed(skew);
            clock.set(UNIX_EPOCH + Duration::from_secs(reading));
        }
    }

    /// Every clock reads `reading` until the next [`Self::tick`]: one broken
    /// clock reading, such as one beyond `CLOCK_CEILING`.
    pub fn glitch(&mut self, reading: u64) {
        for clock in &self.clocks {
            clock.set(UNIX_EPOCH + Duration::from_secs(reading));
        }
    }

    /// Every clock moves on by `seconds`, each keeping its skew.
    pub fn tick(&mut self, seconds: u64) {
        self.base = self.base.saturating_add(seconds);
        Self::set_clocks(&self.clocks, self.base, self.skews);
    }

    pub fn now(&self, device: usize) -> u64 {
        self.clocks[device].unix_seconds()
    }

    pub fn id(&self, device: usize) -> [u8; 32] {
        device_id(&self.devices[device])
    }

    pub fn target(&self, key: Key) -> PictureTarget {
        match key {
            Key::Own => PictureTarget::OwnCard,
            Key::Group => PictureTarget::Group(self.group.clone()),
        }
    }

    pub fn key_of(&self, target: &PictureTarget) -> Option<Key> {
        KEYS.into_iter().find(|key| self.target(*key) == *target)
    }

    /// Picture bytes no device held before: each call paints a new colour.
    fn fresh_bytes(&mut self) -> Vec<u8> {
        self.painted = self.painted.wrapping_add(1);
        let n = self.painted;
        generate_initials_avatar(
            [
                n.wrapping_mul(37),
                n.wrapping_mul(91).wrapping_add(60),
                n.wrapping_mul(53),
            ],
            32,
        )
    }

    /// The hash of the picture `device` holds for `key`.
    pub fn held(&self, device: usize, key: Key) -> Option<[u8; 32]> {
        let engine = &self.devices[device];
        match key {
            Key::Own => engine
                .own_card()
                .expect("card")
                .and_then(|card| card.avatar().map(hash)),
            Key::Group => engine
                .storage()
                .labels()
                .load_group(&self.group)
                .ok()
                .and_then(|group| group.avatar_override().map(hash)),
        }
    }

    pub fn stored(&self, device: usize, key: Key) -> Option<FieldStamp> {
        self.devices[device]
            .storage()
            .sync()
            .load_field_timestamps()
            .expect("stamps")
            .get(&self.target(key).conflict_key())
            .copied()
    }

    pub fn owed(&self, device: usize, key: Key) -> Option<OwedPictureRef> {
        self.devices[device]
            .storage()
            .owed_pictures()
            .load_owed(&self.target(key))
            .expect("owed")
    }

    /// The host snapshots its state for `joiner`, which applies it. Returns
    /// the references the snapshot names.
    pub fn snapshot(&mut self, joiner: usize) -> Vec<OwedPictureRef> {
        let now = self.now(HOST);
        let host = &self.devices[HOST];
        let mut payload = orchestrator(host)
            .create_full_sync_payload(DeviceLinkIntent::AddDevice)
            .expect("snapshot");
        let refs = DeviceSyncOrchestrator::snapshot_picture_references(
            host.storage(),
            &mut payload,
            device_id(host),
            now,
        )
        .expect("references");
        let joiner_id = self.id(joiner);
        let owed = host.storage().owed_pictures();
        owed.stage_host_owed(&joiner_id, &refs, now)
            .expect("staged");
        owed.activate_host_owed(&joiner_id, now).expect("active");
        orchestrator(&self.devices[joiner])
            .apply_full_sync(payload)
            .expect("the joiner applies the snapshot");
        self.linked[joiner] = true;
        refs
    }

    /// The references the host still owes `joiner` from its link.
    pub fn host_owed(&self, joiner: usize) -> Vec<OwedPictureRef> {
        self.devices[HOST]
            .storage()
            .owed_pictures()
            .list_active_host_owed(&self.id(joiner))
            .expect("host owed")
    }

    /// The host builds `joiner`'s link burst; its items go on the way.
    pub fn burst(&mut self, joiner: usize) -> Vec<BurstPictureItem> {
        let items = DeviceSyncOrchestrator::load_host_burst_items(
            self.devices[HOST].storage(),
            &self.id(joiner),
            self.now(HOST),
        )
        .expect("burst");
        self.in_flight
            .extend(items.iter().cloned().map(|item| (joiner, item)));
        items
    }

    /// The burst ends early: what the host still owes `joiner` goes into
    /// its journal.
    pub fn drain(&mut self, joiner: usize) {
        DeviceSyncOrchestrator::drain_host_owed_pictures(
            self.devices[HOST].storage(),
            &self.id(joiner),
            self.now(HOST),
        )
        .expect("drained");
    }

    /// `device` chooses new bytes for `key`; returns their hash.
    pub fn edit(&mut self, device: usize, key: Key) -> [u8; 32] {
        let bytes = self.fresh_bytes();
        let engine = &self.devices[device];
        match key {
            Key::Own => engine.set_own_avatar(&bytes).expect("own picture"),
            Key::Group => engine
                .set_group_avatar_override(&self.group, Some(&bytes))
                .expect("group picture"),
        }
        self.held(device, key).expect("the new picture")
    }

    /// `joiner` asks `replier` for every picture it owes; the reply goes
    /// into the replier's journal. Returns the references asked for.
    pub fn request(&mut self, joiner: usize, replier: usize) -> Vec<OwedPictureRef> {
        let owed = self.devices[joiner].list_owed_pictures().expect("owed");
        if !owed.is_empty() {
            let item = SyncItem::PictureRequest {
                requester_device_id: self.id(joiner),
                targets: owed.clone(),
                timestamp: self.now(joiner),
            };
            carry(&self.devices[joiner], &self.devices[replier], vec![item]);
        }
        owed
    }

    /// Every item on its way to a linked device.
    pub fn deliveries(&self) -> Vec<Delivery> {
        let mut out = Vec::new();
        for (from, engine) in self.devices.iter().enumerate() {
            let mut rows = engine
                .storage()
                .sync()
                .load_all_pending_items()
                .expect("journal");
            for to in (0..DEVICES).filter(|to| *to != from && self.linked[*to]) {
                for (key, item, sequence) in rows.remove(&self.id(to)).unwrap_or_default() {
                    out.push(Delivery::Journal {
                        from,
                        to,
                        key,
                        item: Box::new(item),
                        sequence,
                    });
                }
            }
        }
        out.extend(self.in_flight.iter().map(|(to, item)| Delivery::Burst {
            to: *to,
            item: item.clone(),
        }));
        out
    }

    /// Every journal row: `(from, to, key, item, sequence)`.
    pub fn journal(&self) -> Vec<(usize, usize, String, SyncItem, u64)> {
        let mut out = Vec::new();
        for (from, engine) in self.devices.iter().enumerate() {
            let mut rows = engine
                .storage()
                .sync()
                .load_all_pending_items()
                .expect("journal");
            for to in (0..DEVICES).filter(|to| *to != from) {
                for (key, item, sequence) in rows.remove(&self.id(to)).unwrap_or_default() {
                    out.push((from, to, key, item, sequence));
                }
            }
        }
        out
    }

    /// Carries `delivery` to its device; whether the device applied it.
    pub fn deliver(&mut self, delivery: &Delivery) -> bool {
        match delivery {
            Delivery::Journal {
                from,
                to,
                key,
                item,
                sequence,
            } => {
                self.devices[*from]
                    .storage()
                    .sync()
                    .delete_pending_item_if_seq(&self.id(*to), key, *sequence)
                    .expect("taken from the journal");
                carry_sequenced(
                    &self.devices[*from],
                    &self.devices[*to],
                    vec![(SyncItem::clone(item), Some(*sequence))],
                ) == 1
            }
            Delivery::Burst { to, item } => {
                if let Some(position) = self
                    .in_flight
                    .iter()
                    .position(|(joiner, sent)| joiner == to && sent == item)
                {
                    self.in_flight.remove(position);
                }
                let took = self.devices[*to]
                    .apply_picture_delivery(&item.target, item.hash, item.stamp, &item.bytes)
                    .expect("applied");
                if took {
                    DeviceSyncOrchestrator::retire_host_burst_applied(
                        self.devices[HOST].storage(),
                        &self.id(*to),
                        &[(item.target.clone(), item.hash)],
                    )
                    .expect("retired");
                }
                took
            }
        }
    }
}
