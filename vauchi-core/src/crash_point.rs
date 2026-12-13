// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Places where the process may be gone the next moment: before and after
//! each relay request and each storage commit. A test ends a run of its
//! thread at one of them, opens the profile again and checks what was left
//! (vauchi/private#1632). Nothing happens until a test arms its thread.

use std::cell::Cell;

/// What a run ended at a place unwinds with: the kind of place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ended(pub &'static str);

thread_local! {
    static LEFT: Cell<u64> = const { Cell::new(0) };
}

/// The work of this thread ends at its `place`th place from now; 0: never.
pub fn end_at(place: u64) {
    LEFT.with(|left| left.set(place));
}

/// A place of kind `kind` where the process may be gone the next moment.
pub(crate) fn point(kind: &'static str) {
    let left = LEFT.with(Cell::get);
    if left == 0 {
        return;
    }
    LEFT.with(|cell| cell.set(left - 1));
    if left == 1 {
        // WHY: `resume_unwind` skips the panic hook, so a sweep over many
        // places prints nothing for each one it ends.
        std::panic::resume_unwind(Box::new(Ended(kind)));
    }
}
