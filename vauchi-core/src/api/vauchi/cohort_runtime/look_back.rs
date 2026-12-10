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
use super::state::{Checkpoint, PairTarget};
use crate::api::VauchiResult;

/// Fast periods kept behind the fast cursor: a week, the span after which
/// the new device's weekly refresh opens the pair without them.
const KEPT_PERIODS: u64 = 7 * 24 * 60;

/// The kept notices' ceiling on disk: at 40 notices a device-minute for
/// 100 open devices, some twenty minutes of the busiest cohort.
const KEPT_BYTES: u64 = 8 * 1024 * 1024;

/// Whether `pair` is an own-device pair this checkpoint does not know.
pub(super) fn is_new(state: &Checkpoint, pair: &ObservedPair) -> bool {
    matches!(pair.pair.id.target, PairTarget::OwnDevice { .. })
        && !state.known.iter().any(|known| known.id == pair.pair.id)
}

/// Reads the kept notices, oldest first, and then `window` for each new
/// own-device pair in `pairs`, as a first read of them all.
pub(super) fn open(
    engine: &ProfileEngine,
    state: &mut Checkpoint,
    context: &Context,
    pairs: &mut [ObservedPair],
    window: &BatchWindow,
    now: u64,
) -> VauchiResult<ReadResult> {
    let new: Vec<_> = pairs.iter().map(|pair| is_new(state, pair)).collect();
    if !new.contains(&true) {
        return Ok(ReadResult::default());
    }
    let kept = engine.storage.notices().kept_notices(&context.device)?;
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
    let drop_before = window
        .cursors
        .fast
        .unwrap_or_default()
        .saturating_sub(KEPT_PERIODS);
    engine
        .storage
        .notices()
        .keep_notices(&context.device, &periods, drop_before, KEPT_BYTES)?;
    Ok(())
}
