// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Reachability test for `StorageLockPresentation` (CC-22): every action a
//! storage-lock screen renders, its bar's primary and back and every item
//! of its action menu, is handled in that state; none answers with Core's
//! rejection. The screens are walked from each reason through every
//! affordance (vauchi/private#1492 added the untrusted profile's).

use vauchi_app::i18n::Locale;
use vauchi_app::ui::{StorageLockPresentation, StorageLockReason, StorageLockStep};
use vauchi_core::{ActionSpec, Command, Event, SurfaceId};

/// The surface a batch renders and the actions it offers there, the action
/// menu's items in place of its launcher.
fn affordances(
    lock: &mut StorageLockPresentation,
    batch: &[Command],
) -> (SurfaceId, Vec<ActionSpec>) {
    let Some((surface_id, bar)) = batch.iter().find_map(|command| match command {
        Command::SetContextBar {
            surface_id, bar, ..
        } => Some((surface_id.clone(), bar.clone())),
        _ => None,
    }) else {
        panic!("a storage-lock batch carries its context bar: {batch:?}");
    };
    let mut offered: Vec<ActionSpec> = bar.primary.iter().chain(bar.back.iter()).cloned().collect();
    if let Some(launcher) = &bar.secondary {
        let launched = lock.dispatch(Event::ActionActivated {
            surface_id: surface_id.clone(),
            interaction_id: launcher.interaction_id.clone(),
        });
        if let StorageLockStep::Commands(menu) = launched {
            for command in menu {
                if let Command::PresentOverlay { overlay, .. } = command {
                    offered.extend(overlay.items.iter().cloned());
                }
            }
        }
    }
    (surface_id, offered)
}

/// Activates every affordance of the screen `path` leads to from `reason`,
/// each on a fresh presentation, and walks on into the screens they open.
fn walk(reason: StorageLockReason, path: &[usize], depth: usize, visited: &mut Vec<String>) {
    let replay = |path: &[usize]| {
        let mut lock = StorageLockPresentation::new(reason, Locale::ENGLISH);
        let mut batch = lock.initial_commands();
        for index in path {
            let (surface_id, offered) = affordances(&mut lock, &batch);
            match lock.dispatch(Event::ActionActivated {
                surface_id,
                interaction_id: offered[*index].interaction_id.clone(),
            }) {
                StorageLockStep::Commands(next) => batch = next,
                _ => return None,
            }
        }
        Some((lock, batch))
    };
    let Some((mut lock, batch)) = replay(path) else {
        return;
    };
    let (surface_id, offered) = affordances(&mut lock, &batch);
    visited.push(format!("{reason:?} {surface_id:?}"));
    for (index, action) in offered.iter().enumerate() {
        let (mut fresh, fresh_batch) = replay(path).expect("the path replays");
        let (surface_id, _) = affordances(&mut fresh, &fresh_batch);
        let step = fresh.dispatch(Event::ActionActivated {
            surface_id: surface_id.clone(),
            interaction_id: action.interaction_id.clone(),
        });
        assert_ne!(
            step,
            StorageLockStep::Commands(fresh.failure()),
            "{reason:?}: {:?} on {surface_id:?} is rendered but not handled",
            action.interaction_id
        );
        if depth > 0 && matches!(step, StorageLockStep::Commands(_)) {
            let mut next = path.to_vec();
            next.push(index);
            walk(reason, &next, depth - 1, visited);
        }
    }
}

// @internal
#[test]
fn every_storage_lock_affordance_is_handled() {
    let mut visited = Vec::new();
    for reason in [
        StorageLockReason::Locked,
        StorageLockReason::Unreadable,
        StorageLockReason::Unavailable,
        StorageLockReason::Untrusted,
    ] {
        walk(reason, &[], 3, &mut visited);
    }
    assert!(
        visited
            .iter()
            .any(|screen| screen.starts_with("Untrusted") && screen.contains("confirm_start_over")),
        "the walk must reach the untrusted profile's confirmation: {visited:?}"
    );
}
