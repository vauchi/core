// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The first tick after a meeting under clock skew (vauchi/private#1478).
//! A reader's fast cursor starts at the minute its device was created; a
//! relay whose clock is behind files a write made at the start of a minute
//! under its own previous minute. The first tick after the meeting carries
//! the pair's group update with the writer's visible card, and here also an
//! edit made before that tick: the reader must end up holding it.

use super::skew_world::{Shape, Who, World};
use crate::common::signed_gateway::NOW;

const MINUTES: u64 = 5;
const EDIT: &str = "w-0@example.invalid";

/// Both run foreground ticks for [`MINUTES`] after an edit W made before
/// its first sync; R's view of W at the end.
fn reader_view_after_first_tick_edit(skew: i64, older: Option<(Who, u64)>) -> Vec<String> {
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
    world.reader_view()
}

// @internal
#[test]
#[ignore = "vauchi/private#1478: a new device's first tick is lost to a new reader when the relay is behind"]
fn a_first_tick_edit_reaches_the_reader_when_the_relay_is_behind() {
    let cases = [
        ("both new", None),
        ("W new, R older by 10 min", Some((Who::Reader, 600))),
        ("R new, W older by 10 min", Some((Who::Writer, 600))),
    ];
    let mut lost = Vec::new();
    for (name, older) in cases {
        assert_eq!(
            reader_view_after_first_tick_edit(0, older),
            vec![EDIT.to_owned()],
            "{name}: without skew R must hold the edit, or the test proves nothing"
        );
        for skew in [1, 5, 30] {
            let view = reader_view_after_first_tick_edit(skew, older);
            if view != [EDIT] {
                lost.push(format!("{name}, relay behind {skew} s: R holds {view:?}"));
            }
        }
    }
    assert!(lost.is_empty(), "first-tick edit lost: {lost:#?}");
}
