// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The Vauchi Tips banner moves to the next tip once one is due, when the
//! app opens or wakes up (vauchi/private#903).

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use crate::event_path_support::surfaces;
use vauchi_app::ui::{AppEngine, AppScreen};
use vauchi_core::api::Vauchi;
use vauchi_core::clock::FakeClock;
use vauchi_core::demo_contact::DEMO_UPDATE_INTERVAL_SECS;
use vauchi_core::{Event, PresentationNode};

const DISMISS: &str = "Dismiss";

/// Ada right after onboarding started the demo, on a clock she controls.
fn ada_with_tips() -> (Vauchi, Arc<FakeClock>) {
    let clock = Arc::new(FakeClock::new(
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_790_000_000),
    ));
    let mut vauchi = Vauchi::in_memory_with_clock(clock.clone()).unwrap();
    vauchi.create_identity("Ada").unwrap();
    vauchi.initialize_demo_contact().unwrap();
    (vauchi, clock)
}

fn tip(engine: &mut AppEngine) -> String {
    engine.navigate_to(AppScreen::Contacts);
    let commands = engine.initial_commands().unwrap();
    surfaces(&commands)
        .into_iter()
        .flat_map(|(_, nodes)| nodes)
        .find_map(|node| match node {
            PresentationNode::Status {
                title,
                activation: Some(action),
                ..
            } if action.label == DISMISS => Some(title),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no tips banner: {commands:#?}"))
}

/// The tip a freshly onboarded app shows.
fn first_tip() -> String {
    let (vauchi, _) = ada_with_tips();
    tip(&mut AppEngine::new(vauchi))
}

fn interval() -> Duration {
    Duration::from_secs(DEMO_UPDATE_INTERVAL_SECS)
}

// @scenario: onboarding :: Demo contact updates demonstrate value
#[test]
fn an_app_opened_once_a_tip_is_due_shows_the_next_tip() {
    let (vauchi, clock) = ada_with_tips();
    clock.advance(interval());

    let shown = tip(&mut AppEngine::new(vauchi));

    assert_ne!(shown, first_tip(), "the banner kept the first tip");
}

// @internal
#[test]
fn an_app_opened_before_a_tip_is_due_keeps_the_tip() {
    let (vauchi, clock) = ada_with_tips();
    clock.advance(interval() - Duration::from_secs(1));

    let shown = tip(&mut AppEngine::new(vauchi));

    assert_eq!(shown, first_tip());
}

// @internal
#[test]
fn a_wakeup_once_a_tip_is_due_shows_the_next_tip() {
    let (vauchi, clock) = ada_with_tips();
    let mut engine = AppEngine::new(vauchi);
    let before = tip(&mut engine);
    clock.advance(interval());

    engine.dispatch(Event::WakeupFired).unwrap();

    assert_ne!(tip(&mut engine), before, "the banner kept its tip");
}

// @internal
#[test]
fn a_wakeup_before_a_tip_is_due_keeps_the_tip() {
    let (vauchi, clock) = ada_with_tips();
    let mut engine = AppEngine::new(vauchi);
    let before = tip(&mut engine);
    clock.advance(interval() - Duration::from_secs(1));

    engine.dispatch(Event::WakeupFired).unwrap();

    assert_eq!(tip(&mut engine), before);
}
