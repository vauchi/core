// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The first tick after a meeting under clock skew (vauchi/private#1478).
//! A relay whose clock is behind files a write made at the start of a
//! minute under its own previous minute. The first tick after the meeting
//! carries the pair's group update with the writer's visible card, and here
//! also an edit made before that tick: the reader must end up holding it,
//! and nothing may be read or applied twice when the relay is ahead.

use super::skew_world::{Attempt, Shape, Who, World};
use crate::common::signed_gateway::NOW;

const MINUTES: u64 = 5;
const EDIT: &str = "w-0@example.invalid";

/// Both run foreground ticks for [`MINUTES`] after an edit W made before
/// its first sync.
fn after_first_tick_edit(skew: i64, older: Option<(Who, u64)>) -> World {
    let mut world = World::with_older(Some(skew), older);
    world.edit(EDIT);
    let (mut writer_at, mut reader_at) = (NOW, NOW);
    let end = NOW + MINUTES * 60;
    while writer_at.min(reader_at) < end {
        let at = writer_at.min(reader_at);
        world.advance_to(at);
        if writer_at == at {
            world.attempt(Who::Writer, Shape::Foreground);
            writer_at = world.next_wake(Who::Writer, Shape::Foreground);
        }
        if reader_at == at {
            world.attempt(Who::Reader, Shape::Foreground);
            reader_at = world.next_wake(Who::Reader, Shape::Foreground);
        }
    }
    world
}

fn read_twice(world: &World, who: Who) -> Vec<String> {
    let mut seen = std::collections::BTreeSet::new();
    world
        .batches_read(who)
        .into_iter()
        .filter(|batch| !seen.insert(batch.clone()))
        .collect()
}

// @internal
#[test]
fn a_first_tick_edit_reaches_the_reader_when_the_relay_is_behind() {
    let cases = [
        ("both new", None),
        ("W new, R older by 10 min", Some((Who::Reader, 600))),
        ("R new, W older by 10 min", Some((Who::Writer, 600))),
    ];
    let mut lost = Vec::new();
    for (name, older) in cases {
        assert_eq!(
            after_first_tick_edit(0, older).reader_view(),
            vec![EDIT.to_owned()],
            "{name}: without skew R must hold the edit, or the test proves nothing"
        );
        for skew in [1, 5, 30] {
            let world = after_first_tick_edit(skew, older);
            let view = world.reader_view();
            if view != [EDIT] {
                lost.push(format!("{name}, relay behind {skew} s: R holds {view:?}"));
            }
            let filed = world.earliest_filed_minute();
            if filed != Some(NOW / 60) {
                lost.push(format!(
                    "{name}, relay behind {skew} s: first write filed under minute {filed:?}, not {}",
                    NOW / 60
                ));
            }
        }
    }
    assert!(lost.is_empty(), "first-tick edit lost: {lost:#?}");
}

// @internal
#[test]
fn a_first_tick_edit_is_read_and_applied_once_when_the_relay_is_ahead() {
    let unskewed = after_first_tick_edit(0, None);
    for skew in [-1, -5, -30] {
        let world = after_first_tick_edit(skew, None);
        assert_eq!(world.reader_view(), vec![EDIT.to_owned()], "ahead {skew}");
        for who in [Who::Writer, Who::Reader] {
            assert_eq!(
                read_twice(&world, who),
                Vec::<String>::new(),
                "ahead {skew}"
            );
            assert_eq!(
                world.received(who),
                unskewed.received(who),
                "ahead {skew}: {who:?} applied another number of updates than without skew"
            );
        }
    }
}

/// A relay serves an ended minute without records as an empty batch
/// (relay `src/cohort.rs` `batch`), the first minute of its life too.
// @internal
#[test]
fn a_new_devices_first_sync_reads_the_minute_before_its_creation_served_empty() {
    let mut world = World::new(Some(0));
    world.advance_to(NOW);
    assert_eq!(
        world.attempt(Who::Reader, Shape::Foreground),
        Attempt::Ok { read: false }
    );
    let before = format!(
        "{}/{}/{}",
        serde_json::json!("fast"),
        serde_json::json!("notice"),
        serde_json::json!(NOW - 60)
    );
    assert_eq!(world.batches_read(Who::Reader).first(), Some(&before));
}

/// `who` syncs at its wakes from `from` until a sync is `Ok`.
fn sync_until_ok(world: &mut World, who: Who, from: u64) {
    let mut at = from;
    for _ in 0..60 {
        world.advance_to(at);
        if matches!(world.attempt(who, Shape::Foreground), Attempt::Ok { .. }) {
            return;
        }
        at = world.next_wake(who, Shape::Foreground);
    }
    panic!("{who:?} never synced");
}

/// The fast period after the last one `who`'s successful syncs read: its
/// cursor.
fn cursor(world: &World, who: Who) -> Option<u64> {
    world
        .batches_read(who)
        .iter()
        .filter(|batch| batch.starts_with("\"fast\""))
        .filter_map(|batch| batch.rsplit('/').next()?.parse::<u64>().ok())
        .max()
        .map(|at| at / 60 + 1)
}

/// R syncs with no contact (`no_contact_at`), meets W (`met_at`), W edits
/// and syncs at once, then R syncs from `read_at` for three minutes, on a
/// relay 5 s behind. R's cursor at the meeting, the minutes W's writes
/// were filed under, and what R ends holding of W.
fn met_after_a_no_contact_sync(
    no_contact_at: u64,
    met_at: u64,
    read_at: u64,
) -> (Option<u64>, Vec<u64>, Vec<String>) {
    let mut world = World::unmet(5);
    sync_until_ok(&mut world, Who::Reader, no_contact_at);
    let cursor = cursor(&world, Who::Reader);
    world.advance_to(met_at);
    world.meet();
    world.edit(EDIT);
    sync_until_ok(&mut world, Who::Writer, met_at);
    let mut at = read_at;
    while at < read_at + 180 {
        world.advance_to(at);
        world.attempt(Who::Reader, Shape::Foreground);
        at = world.next_wake(Who::Reader, Shape::Foreground);
    }
    (
        cursor,
        world.filed_minutes(Who::Writer),
        world.reader_view(),
    )
}

/// Red team F1 (r26120315275914208): R syncs with no contact at T+5,
/// meets W at T+6, W writes at once; R must still read W's first tick.
// @internal
#[test]
fn a_contact_met_after_a_no_contact_sync_is_read_red_team_sequence() {
    let t = NOW + 60;
    let (cursor, filed, held) = met_after_a_no_contact_sync(t + 5, t + 6, t + 60);
    eprintln!(
        "red team: R's cursor {cursor:?} (T/60 = {}), W filed under {filed:?}, R holds {held:?}",
        t / 60
    );
    assert_eq!(held, [EDIT]);
}

/// Review F1 (r26120315350519307): R syncs with no contact at minute M,
/// meets W at M+30 s, W syncs; R syncs after M+60 s.
// @internal
#[test]
fn a_contact_met_after_a_no_contact_sync_is_read_review_sequence() {
    let m = NOW + 120;
    let (cursor, filed, held) = met_after_a_no_contact_sync(m, m + 30, m + 60);
    eprintln!(
        "review: R's cursor {cursor:?} (M = {}), W filed under {filed:?}, R holds {held:?}",
        m / 60
    );
    assert_eq!(held, [EDIT]);
}
