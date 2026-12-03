// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Which single-use addresses a side sealed at twice. A notice's tag and its
//! key come out of one derivation of its address (`notice/keys.rs`,
//! `chain_step` and `address`), so a tag seen twice is a key used twice; two
//! different records under it are two plaintexts under one key and the fixed
//! nonce (ADR-019 amendment 2026-11-24).

use std::collections::BTreeMap;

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

/// What `writer` seals at in the two seed epochs it shares with the other,
/// by tag: its sender's notice chain positions and openings, and its
/// receiver's refreshes in every week since the two met.
fn seed_addresses(world: &World, writer: usize) -> BTreeMap<[u8; 16], String> {
    let public = |side: usize| {
        *world.clients[side]
            .identity()
            .unwrap()
            .device_info()
            .exchange_public_key()
    };
    let (own, other) = (public(writer), public(1 - writer));
    let contact = world.clients[writer]
        .get_contact(world.other_at(writer))
        .unwrap()
        .unwrap();
    let shared = *contact.shared_key().unwrap().as_bytes();
    let mut named = BTreeMap::new();
    let mut sending = seed_epoch(&shared, &Label::new(&own, &other));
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
    let receiving = seed_epoch(&shared, &Label::new(&other, &own));
    for refresh_week in week(NOW)..=week(world.relays.clock.unix_seconds()) {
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

/// Each record `side` wrote from its `from`th on whose tag or id one of its
/// earlier records carried: the address, and whether the two records differ.
pub(super) fn reused_addresses(world: &World, side: usize, from: usize) -> Vec<String> {
    let named = seed_addresses(world, side);
    let (early, late) = world.written[side].split_at(from);
    late.iter()
        .filter_map(|record| {
            let first = early.iter().find(|first| first.bytes == record.bytes)?;
            Some(format!(
                "{} ({} slot {} minute {}; first {} slot {} minute {}; {})",
                named
                    .get(&record.bytes)
                    .map_or("an unnamed address", String::as_str),
                record.class,
                record.slot,
                record.minute,
                first.class,
                first.slot,
                first.minute,
                if first.record == record.record {
                    "the same record"
                } else {
                    "a different record"
                }
            ))
        })
        .collect()
}
