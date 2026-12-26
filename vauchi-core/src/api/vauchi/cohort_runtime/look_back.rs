// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The local look-back (vauchi/private#1559): a device keeps the notices
//! it read from the fast tier, and a draft that opens an own-device pair
//! the checkpoint does not know reads them for that pair before the
//! window it just read. A sibling can read a new device's first refresh
//! before, or in the same read as, the registry change that lists it;
//! without the look-back that refresh is read once, by no pair, and the
//! pair waits for the next weekly refresh. Nothing is asked of the relay
//! for it, so what the relay sees does not depend on who was linked
//! (ADR-081 decision 11).

use super::super::ProfileEngine;
use super::context::Context;
use super::fetch::BatchWindow;
use super::pairs::ObservedPair;
use super::receive::{self, ReadResult};
use super::state::{Checkpoint, PairId, PairTarget};
use crate::api::VauchiResult;

/// Fast periods kept behind the fast cursor: a week, the span after which
/// the new device's weekly refresh opens the pair without them.
const KEPT_PERIODS: u64 = 7 * 24 * 60;

/// The ceiling on the kept rows' sealed bytes, `length(records_encrypted)`,
/// not on the pages the table takes: SQLite's page and row overhead come
/// on top (2,157 rows of 3,889 bytes, 8,388,573 bytes of values, took
/// 8,859,648 bytes of 4 KiB pages). At 40 notices a device-minute for 100
/// open devices, some twenty minutes of the busiest cohort.
const KEPT_BYTES: u64 = 8 * 1024 * 1024;

/// Whether the draft reads the kept notices for `pair`: an own-device pair
/// this checkpoint does not know; or, in the first draft since the engine
/// started (`after_start`), one whose sender kept no refresh past the seed
/// epoch or whose receiver is still at the seed epoch. Both a refresh
/// waiting for its signature (`Sender::pending_own_refreshes`) and an
/// opening waiting for its signature (`Receiver::pending_own_openings`),
/// which the relay may file in a later minute, are held in memory only, so a
/// restart loses them; the kept notices hold them again.
pub(super) fn reads_back(state: &Checkpoint, pair: &ObservedPair, after_start: bool) -> bool {
    is_new(state, &pair.pair.id)
        || (matches!(pair.pair.id.target, PairTarget::OwnDevice { .. })
            && after_start
            && (pair.pair.sender.kept_numbers().iter().all(|n| *n == 0)
                || pair.pair.receiver.current_number() == 0))
}

/// Whether `id` is an own-device pair this checkpoint does not know.
pub(super) fn is_new(state: &Checkpoint, id: &PairId) -> bool {
    matches!(id.target, PairTarget::OwnDevice { .. })
        && !state.known.iter().any(|known| known.id == *id)
}

/// Whether no committed draft of this engine has read the kept notices
/// back yet.
pub(super) fn first_since_start(engine: &ProfileEngine) -> bool {
    !engine
        .own_runtime_cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .looked_back_since_start
}

/// Notes that a draft that read the kept notices back committed.
pub(super) fn looked_back_since_start(engine: &ProfileEngine) {
    engine
        .own_runtime_cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .looked_back_since_start = true;
}

/// Reads the kept notices, oldest first, and then `window` for each
/// own-device pair in `pairs` that [`reads_back`], as a first read of them
/// all.
pub(super) fn open(
    engine: &ProfileEngine,
    state: &mut Checkpoint,
    context: &Context,
    pairs: &mut [ObservedPair],
    window: &BatchWindow,
    now: u64,
    after_start: bool,
) -> VauchiResult<ReadResult> {
    let new: Vec<_> = pairs
        .iter()
        .map(|pair| reads_back(state, pair, after_start))
        .collect();
    if !new.contains(&true) {
        return Ok(ReadResult {
            looked_back: true,
            ..ReadResult::default()
        });
    }
    let kept = engine
        .storage
        .notices()
        .kept_notices(&context.device, drop_before(window))?;
    let looked_back = window.after(kept);
    let mut result = receive::apply_to(
        engine,
        state,
        context,
        pairs
            .iter_mut()
            .zip(new)
            .filter_map(|(pair, new)| new.then_some(pair)),
        &looked_back,
        now,
    )?;
    result.fetched = 0;
    result.looked_back = true;
    Ok(result)
}

/// Keeps the notices of each fast period `window` read, in the draft's
/// transaction, so they commit or roll back with the cursor it moves to.
pub(super) fn keep(
    engine: &ProfileEngine,
    context: &Context,
    window: &BatchWindow,
) -> VauchiResult<()> {
    let periods: Vec<_> = window.fast_notices().collect();
    engine.storage.notices().keep_notices(
        &context.device,
        &periods,
        drop_before(window),
        KEPT_BYTES,
    )?;
    Ok(())
}

/// The first period kept behind the fast cursor `window` moves to.
fn drop_before(window: &BatchWindow) -> u64 {
    window
        .cursors
        .fast
        .unwrap_or_default()
        .saturating_sub(KEPT_PERIODS)
}
