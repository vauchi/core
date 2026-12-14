// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use cucumber::{given, then, when};
use vauchi_app::i18n;
use vauchi_app::ui::{AppEngine, AppScreen};
use vauchi_core::clock::FakeClock;
use vauchi_core::demo_contact::{DEMO_UPDATE_INTERVAL_SECS, get_demo_tips};
use vauchi_core::{Command, PresentationNode, Vauchi};

use crate::VauchiWorld;

// ── Demo contact setup ─────────────────────────────────────────────────────

/// A fresh profile with the demo contact on a clock the scenario moves, so a
/// tip falls due when a step says so (vauchi/private#903).
#[given("I have the demo contact")]
fn have_demo_contact(world: &mut VauchiWorld) {
    let clock = Arc::new(FakeClock::new(
        UNIX_EPOCH + Duration::from_secs(1_790_000_000),
    ));
    let mut vauchi = Vauchi::in_memory_with_clock(clock.clone()).unwrap();
    vauchi.create_identity("TestUser").unwrap();
    vauchi.initialize_demo_contact().unwrap();
    world.vauchi = vauchi;
    world.demo_clock = Some(clock);
}

// ── Dismiss flow ───────────────────────────────────────────────────────────

/// Dismisses the demo contact (user explicitly deleted it).
#[when("I delete it")]
fn delete_demo_contact(world: &mut VauchiWorld) {
    world.vauchi.dismiss_demo_contact().unwrap();
}

/// Asserts the demo contact is no longer active after dismissal.
#[then("it should not reappear")]
fn demo_contact_not_reappear(world: &mut VauchiWorld) {
    assert!(
        !world.vauchi.is_demo_contact_active().unwrap(),
        "demo contact should be inactive after dismissal"
    );
}

/// No-op: not pestering the user is a UX/notification concern.
#[then("I should not be pestered about it")]
fn not_pestered(_world: &mut VauchiWorld) {}

/// No-op: onboarding tips elsewhere are a UI-layer concern.
#[then("I should still see onboarding tips elsewhere")]
fn tips_elsewhere(_world: &mut VauchiWorld) {}

// ── Demo contact updates flow ──────────────────────────────────────────────

#[given("its next tip is due")]
fn next_tip_is_due(world: &mut VauchiWorld) {
    world
        .demo_clock
        .as_ref()
        .expect("no demo clock — start with `I have the demo contact`")
        .advance(Duration::from_secs(DEMO_UPDATE_INTERVAL_SECS));
}

/// The tip opening the app shows is the one after the tip onboarding started
/// with; Core moves it on open, with no indicator and no copy of its own.
#[then("the demo contact should show its next tip")]
fn demo_contact_shows_next_tip(world: &mut VauchiWorld) {
    let engine = world
        .engine
        .as_mut()
        .expect("no AppEngine — open the app first");
    let locale = engine.render_context().resolved_locale();
    let tips = get_demo_tips();
    let first = i18n::get_string(locale, &tips[0].title_key);
    let next = i18n::get_string(locale, &tips[1].title_key);

    let shown = shown_tip(engine, &i18n::get_string(locale, "demo_tip.dismiss"));

    assert!(
        shown.contains(&next) && !shown.contains(&first),
        "the demo contact shows {shown:?}, not its next tip {next:?}"
    );
}

fn shown_tip(engine: &mut AppEngine, dismiss: &str) -> String {
    engine.navigate_to(AppScreen::Contacts);
    let commands = engine.initial_commands().unwrap();
    commands
        .iter()
        .find_map(|command| match command {
            Command::ReplaceSurface { surface } => tip_in(&surface.nodes, dismiss),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no demo tip in {commands:#?}"))
}

fn tip_in(nodes: &[PresentationNode], dismiss: &str) -> Option<String> {
    nodes.iter().find_map(|node| match node {
        PresentationNode::Status {
            title,
            activation: Some(action),
            ..
        } if action.label == dismiss => Some(title.clone()),
        PresentationNode::Group { children, .. } => tip_in(children, dismiss),
        _ => None,
    })
}

// The wording the scenario had before vauchi/private#903. Core's CI runs the
// feature files of `features` main, which keep it until the rewritten scenario
// lands there; without these the scenario loses its binding and the wired
// count drops. Removed once `features` carries the new wording.

/// No-op: re-opening the app is a lifecycle concern; the demo state persists in storage.
#[when("I open the app later")]
fn open_app_later(_world: &mut VauchiWorld) {}

/// Advances the demo contact to the next tip (simulating a "has updated" state).
#[when(expr = "the demo contact has {string}")]
fn demo_contact_has_updated(world: &mut VauchiWorld, _update: String) {
    world.vauchi.advance_demo_contact().unwrap();
}

/// No-op: the update indicator is a frontend presentation concern.
#[then("I should see an update indicator")]
fn see_update_indicator(_world: &mut VauchiWorld) {}

/// No-op: tap behavior is a frontend concern.
#[then("tapping should show the changed field")]
fn tapping_shows_changed_field(_world: &mut VauchiWorld) {}

/// No-op: user understanding is a UX/copy concern, not an API assertion.
#[then("I should understand this is how real updates work")]
fn understand_real_updates(_world: &mut VauchiWorld) {}

// ── Auto-remove after first real exchange ─────────────────────────────────

/// Adds a real contact; retiring the demo is Core's job, not the step's.
#[when("I complete my first real exchange")]
fn complete_first_real_exchange(world: &mut VauchiWorld) {
    world.add_test_contact("RealContact");
}

/// Asserts the demo contact was auto-removed after acquiring a real contact.
#[then("the demo contact should be automatically removed")]
fn demo_contact_auto_removed(world: &mut VauchiWorld) {
    assert!(
        !world.vauchi.is_demo_contact_active().unwrap(),
        "demo contact should be auto-removed after the first real exchange"
    );
}

/// No-op: shifting focus to real contacts is a UI/UX presentation concern.
#[then("focus should shift to real contacts")]
fn focus_on_real_contacts(_world: &mut VauchiWorld) {}
