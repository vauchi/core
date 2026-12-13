// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! How many ticks a linked device waits for an own-card edit
//! (vauchi/private#1633). Phone and tablet of one person, linked the way
//! the app links one; every minute each syncs once, in a fixed order, and
//! the minute then ends. The relay's store files a write under the minute
//! it arrives in and answers `not_published` until that minute has ended,
//! as relay `src/cohort.rs` does, so nothing written in a minute is read in
//! the same minute.
//!
//! A tick is one `sync` of one device. The count is the receiving device's
//! ticks after the edit, up to and including the first after which its own
//! card holds the edit.

#![cfg(all(feature = "network-http", feature = "testing"))]

use std::sync::Arc;
use std::time::Duration;

use vauchi_core::Vauchi;
use vauchi_core::clock::Clock;

use crate::common::relay_installs::sync;
use crate::own_device_late_join_tests::{
    Three, bio, outbox, pending, phone_and_tablet_linked, set_bio,
};

/// Which device edits; the other receives.
#[derive(Clone, Copy)]
enum Editor {
    /// The device that held the identity and linked the other.
    Phone,
    /// The device the link added.
    Tablet,
}

/// Who syncs first within a minute in which both sync.
#[derive(Clone, Copy)]
enum Order {
    EditorFirst,
    ReceiverFirst,
}

/// Whether the editor and the receiver sync in the minute numbered from 0.
type Ticking = fn(usize) -> (bool, bool);

const EVERY_MINUTE: Ticking = |_| (true, true);

/// More minutes than any count here, so a lost edit fails as `None`.
const MINUTES: usize = 30;

/// Phone and tablet linked, on bio A, with nothing synced since the link;
/// the relay's store answers reads as the relay does.
fn linked() -> Three {
    let w = phone_and_tablet_linked();
    w.relays
        .outer
        .serve_cohort_reads_as_the_relay(w.relays.clock.clone() as Arc<dyn Clock>, 0);
    w
}

fn devices(w: &mut Three, editor: Editor) -> (&mut Vauchi, &mut Vauchi) {
    match editor {
        Editor::Phone => (&mut w.phone, &mut w.tablet),
        Editor::Tablet => (&mut w.tablet, &mut w.phone),
    }
}

/// One minute: the devices `ticking` names sync in `order`, then the
/// minute ends. The receiver's bio right after its tick, `None` when it
/// did not sync.
fn minute(
    w: &mut Three,
    editor: Editor,
    order: Order,
    (editor_ticks, receiver_ticks): (bool, bool),
) -> Option<Option<String>> {
    let (editing, receiving) = devices(w, editor);
    let mut received = None;
    let mut receive = |receiving: &mut Vauchi| {
        if receiver_ticks {
            sync(receiving);
            received = Some(bio(receiving));
        }
    };
    match order {
        Order::EditorFirst => {
            if editor_ticks {
                sync(editing);
            }
            receive(receiving);
        }
        Order::ReceiverFirst => {
            receive(receiving);
            if editor_ticks {
                sync(editing);
            }
        }
    }
    w.relays.clock.advance(Duration::from_secs(60));
    received
}

/// The editor sets `edit`; minutes pass until the receiver holds it. The
/// receiver's ticks it took, `None` if [`MINUTES`] were not enough.
fn ticks_until_received(
    w: &mut Three,
    editor: Editor,
    order: Order,
    ticking: Ticking,
    edit: &str,
) -> Option<usize> {
    set_bio(devices(w, editor).0, edit);
    let mut ticks = 0;
    (0..MINUTES).find_map(|number| {
        let received = minute(w, editor, order, ticking(number))?;
        ticks += 1;
        (received.as_deref() == Some(edit)).then_some(ticks)
    })
}

/// Case A: the edit is made right after the link, before any tick.
fn right_after_the_link(editor: Editor, order: Order, ticking: Ticking) -> Option<usize> {
    ticks_until_received(&mut linked(), editor, order, ticking, "B")
}

/// Case B: minutes pass after the link until neither device journals or
/// holds in its outbox anything for the other; then the edit is made.
fn once_quiet(editor: Editor, order: Order) -> Option<usize> {
    let mut w = linked();
    let quiet = (0..MINUTES).any(|_| {
        minute(&mut w, editor, order, (true, true));
        pending(&w.phone, &w.tablet).is_empty()
            && pending(&w.tablet, &w.phone).is_empty()
            && outbox(&w.phone) == 0
            && outbox(&w.tablet) == 0
    });
    assert!(quiet, "the channel goes quiet within {MINUTES} minutes");
    ticks_until_received(&mut w, editor, order, EVERY_MINUTE, "C")
}

fn case_a_both_orders(editor: Editor) -> [Option<usize>; 2] {
    [Order::EditorFirst, Order::ReceiverFirst]
        .map(|order| right_after_the_link(editor, order, EVERY_MINUTE))
}

fn case_b_both_orders(editor: Editor) -> [Option<usize>; 2] {
    [Order::EditorFirst, Order::ReceiverFirst].map(|order| once_quiet(editor, order))
}

// @internal
#[test]
fn a_phone_edit_right_after_the_link_reaches_the_tablet_on_its_fifth_tick() {
    assert_eq!(
        case_a_both_orders(Editor::Phone),
        [Some(5), Some(5)],
        "case A, phone edits: the tablet's ticks until it holds the edit \
         [phone syncs first in each minute, tablet syncs first]"
    );
}

// @internal
#[test]
fn a_tablet_edit_right_after_the_link_reaches_the_phone_on_its_fifth_tick() {
    assert_eq!(
        case_a_both_orders(Editor::Tablet),
        [Some(5), Some(5)],
        "case A, tablet edits: the phone's ticks until it holds the edit \
         [tablet syncs first in each minute, phone syncs first]"
    );
}

/// Case A's wait is a chain of ticks, each reading what the one before
/// wrote: the receiver's, the editor's, the receiver's, the editor's that
/// sends the edit, the receiver's that reads it. Ticks of the editor
/// before the receiver's first do not shorten it.
// @internal
#[test]
fn the_wait_right_after_the_link_starts_at_the_receiver_s_first_tick() {
    let in_turn: Ticking = |number| (number % 2 == 1, number % 2 == 0);
    let editor_alone_first: Ticking = |number| (true, number >= 3);
    let counts = [Editor::Phone, Editor::Tablet].map(|editor| {
        [in_turn, editor_alone_first]
            .map(|ticking| right_after_the_link(editor, Order::EditorFirst, ticking))
    });
    assert_eq!(
        counts,
        [[Some(3), Some(5)], [Some(3), Some(5)]],
        "case A, the receiver's ticks until it holds the edit, [phone edits, tablet edits] x \
         [one device a minute in turn, the receiver first; the editor alone for three \
         minutes, then both every minute]"
    );
}

// @internal
#[test]
fn a_phone_edit_on_a_quiet_channel_reaches_the_tablet_on_its_second_tick() {
    assert_eq!(
        case_b_both_orders(Editor::Phone),
        [Some(2), Some(2)],
        "case B, phone edits: the tablet's ticks until it holds the edit \
         [phone syncs first in each minute, tablet syncs first]"
    );
}

// @internal
#[test]
fn a_tablet_edit_on_a_quiet_channel_reaches_the_phone_on_its_second_tick() {
    assert_eq!(
        case_b_both_orders(Editor::Tablet),
        [Some(2), Some(2)],
        "case B, tablet edits: the phone's ticks until it holds the edit \
         [tablet syncs first in each minute, phone syncs first]"
    );
}
