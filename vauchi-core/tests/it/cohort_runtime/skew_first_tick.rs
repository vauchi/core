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
