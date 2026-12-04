// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Which single-use addresses were sealed at twice. A notice's tag and its
//! key come out of one derivation of its address (`notice/keys.rs`,
//! `chain_step` and `address`), so a tag seen twice is a key used twice; two
//! different records under it are two plaintexts under one key and the fixed
//! nonce (ADR-019 amendment 2026-11-24).

use std::collections::BTreeMap;
use std::ops::RangeInclusive;

use vauchi_core::api::ProfileEngine;
use vauchi_core::clock::Clock as _;
use vauchi_core::notice::chain::ChainWriter;
use vauchi_core::notice::direction::{ATTEMPTS, week};
use vauchi_core::notice::keys::{Label, opening_address, refresh_address, seed_epoch};

use super::state_loss_world::World;
use crate::common::signed_gateway::NOW;

/// Positions of the seed epoch's notice chain named when a repeat is found.
const POSITIONS_NAMED: u32 = 512;
/// Opening numbers named when a repeat is found.
const OPENINGS_NAMED: u32 = 8;

/// What a device with exchange key `own` seals at in the two seed epochs it
/// shares, under `shared`, with the device whose key is `other`, by tag: its
/// sender's notice chain positions and openings, and its receiver's
/// refreshes in `weeks`.
pub(super) fn seed_addresses(
    shared: &[u8; 32],
    own: &[u8; 32],
    other: &[u8; 32],
    weeks: RangeInclusive<u32>,
) -> BTreeMap<[u8; 16], String> {
    let mut named = BTreeMap::new();
    let mut sending = seed_epoch(shared, &Label::new(own, other));
    for number in 0..OPENINGS_NAMED {
        for attempt in 0..ATTEMPTS {
            let at = opening_address(sending.opening_key(), number, attempt);
            named.insert(
                at.tag,
                format!("seed epoch opening {number} attempt {attempt}"),
            );
        }
    }
    let mut chain = ChainWriter::new(&sending.take_notice_chain().unwrap());
    while let Some((position, at)) = chain.assign() {
        if position > POSITIONS_NAMED {
            break;
        }
        named.insert(at.tag, format!("seed epoch chain position {position}"));
    }
    let receiving = seed_epoch(shared, &Label::new(other, own));
    for refresh_week in weeks {
        for attempt in 0..ATTEMPTS {
            let at = refresh_address(receiving.control_key(), refresh_week, attempt);
            named.insert(
                at.tag,
                format!("seed epoch refresh week {refresh_week} attempt {attempt}"),
            );
        }
    }
    named
}

/// The device exchange key `client` holds.
pub(super) fn exchange_key(client: &ProfileEngine) -> [u8; 32] {
    *client
        .identity()
        .unwrap()
        .device_info()
        .exchange_public_key()
}

/// One record as written: its clear 16 bytes and the whole record.
pub(super) type Written<'a> = (&'a [u8; 16], &'a [u8]);

/// Each record of `late` whose clear bytes one of `early`, or an earlier
/// one of `late`, carried: the address by `named`, and whether the two
/// records differ.
pub(super) fn repeats(
    named: &BTreeMap<[u8; 16], String>,
    early: &[Written<'_>],
    late: &[Written<'_>],
) -> Vec<String> {
    late.iter()
        .enumerate()
        .filter_map(|(index, (tag, record))| {
            let (_, first) = early
                .iter()
                .chain(&late[..index])
                .find(|(other, _)| other == tag)?;
            Some(format!(
                "{} ({})",
                named.get(*tag).map_or("an unnamed address", String::as_str),
                if first == record {
                    "the same record"
                } else {
                    "a different record"
                }
            ))
        })
        .collect()
}

/// Each record `side` wrote from its `from`th on whose tag or id any of its
/// earlier records carried, named as one of its seed-epoch addresses toward
/// the other side when it is one.
pub(super) fn reused_addresses(world: &World, side: usize, from: usize) -> Vec<String> {
    let shared = *world
        .engine(side)
        .get_contact(world.other_at(side))
        .unwrap()
        .unwrap()
        .shared_key()
        .unwrap()
        .as_bytes();
    let named = seed_addresses(
        &shared,
        &exchange_key(world.engine(side)),
        &exchange_key(world.engine(1 - side)),
        week(NOW)..=week(world.relays.clock.unix_seconds()),
    );
    let written: Vec<Written<'_>> = world.written[side]
        .iter()
        .map(|clear| (&clear.bytes, clear.record.as_slice()))
        .collect();
    let (early, late) = written.split_at(from);
    repeats(&named, early, late)
}
