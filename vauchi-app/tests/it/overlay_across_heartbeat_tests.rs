// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A menu the person opened stays open when a wake-up re-presents the
//! surface under it (vauchi/private#1488).
//!
//! Shells drop a surface's overlay when that surface is replaced
//! (tui-display's `replace_surface`), so a re-present that does not present
//! the overlay again leaves the shell without the menu Core still records
//! as open: the next keystroke meant for the menu lands on the screen
//! instead. `Shell` below applies a batch the way such a shell does.

#![cfg(all(feature = "network-http", feature = "testing"))]

use std::collections::HashMap;

use crate::common::meeting::{deliver, meet};
use crate::common::mock_relay::MockRelay;
use crate::event_path_support::{action, activate};
use vauchi_app::ui::{AppEngine, AppScreen};
use vauchi_core::api::vauchi::VauchiBuilder;
use vauchi_core::api::{Vauchi, VauchiConfig};
use vauchi_core::{
    ActionSpec, Command, Event, OverlayKind, OverlaySpec, PresentationNode, SurfaceId,
};
use vauchi_core_testkit::request_limit::TestRequestLimit as _;

const MORE: &str = "More";
const MY_CARD: &str = "My Card";

/// What a shell shows after applying batches in order: the latest
/// revision of each surface, and an overlay only while the revision it was
/// presented for is the one shown.
#[derive(Default)]
struct Shell {
    surfaces: HashMap<SurfaceId, (u64, Vec<PresentationNode>)>,
    overlays: HashMap<SurfaceId, OverlaySpec>,
    active: Option<SurfaceId>,
    all: Vec<Command>,
}

impl Shell {
    fn apply(&mut self, commands: &[Command]) {
        for command in commands {
            self.all.push(command.clone());
            match command {
                Command::ReplaceSurface { surface } => {
                    let stale = self
                        .surfaces
                        .get(&surface.surface_id)
                        .is_some_and(|(shown, _)| *shown > surface.revision);
                    if !stale {
                        self.surfaces.insert(
                            surface.surface_id.clone(),
                            (surface.revision, surface.nodes.clone()),
                        );
                        self.overlays.remove(&surface.surface_id);
                        self.active = Some(surface.surface_id.clone());
                    }
                }
                Command::PresentOverlay {
                    surface_id,
                    revision,
                    overlay,
                } if self
                    .surfaces
                    .get(surface_id)
                    .is_some_and(|(shown, _)| shown == revision) =>
                {
                    self.overlays.insert(surface_id.clone(), overlay.clone());
                }
                Command::DismissOverlay {
                    surface_id, kind, ..
                } if self
                    .overlays
                    .get(surface_id)
                    .is_some_and(|open| open.kind == *kind) =>
                {
                    self.overlays.remove(surface_id);
                }
                _ => {}
            }
        }
    }

    fn active(&self) -> SurfaceId {
        self.active.clone().expect("a surface is shown")
    }

    fn overlay(&self) -> Option<&OverlaySpec> {
        self.overlays.get(&self.active())
    }

    fn overlay_item(&self, label: &str) -> ActionSpec {
        self.overlay()
            .and_then(|overlay| overlay.items.iter().find(|item| item.label == label))
            .cloned()
            .unwrap_or_else(|| panic!("the shown overlay has no {label}: {:?}", self.overlay()))
    }

    /// The context-bar action the shell shows now, from the latest batch.
    fn bar_action(&self, label: &str) -> ActionSpec {
        action(&self.all, label)
            .unwrap_or_else(|| panic!("no {label} in the context bar"))
            .1
    }

    fn input_values(&self) -> Vec<String> {
        let (_, nodes) = &self.surfaces[&self.active()];
        let mut flat = Vec::new();
        crate::event_path_support::nodes_of(nodes, &mut flat);
        flat.into_iter()
            .filter_map(|node| match node {
                PresentationNode::Input { value, .. } => Some(value),
                _ => None,
            })
            .collect()
    }
}

/// The app on Contacts, rendered once into a shell.
fn on_contacts(mut engine: AppEngine) -> (AppEngine, Shell) {
    engine.navigate_to(AppScreen::Contacts);
    let mut shell = Shell::default();
    shell.apply(&engine.initial_commands().unwrap());
    (engine, shell)
}

fn open_more(engine: &mut AppEngine, shell: &mut Shell) {
    let more = shell.bar_action(MORE);
    shell.apply(&activate(engine, shell.active(), &more));
    assert_eq!(
        shell.overlay().map(|overlay| overlay.kind),
        Some(OverlayKind::Navigation),
        "More did not open the menu"
    );
}

fn wake(engine: &mut AppEngine, shell: &mut Shell) -> Vec<Command> {
    let commands = engine.dispatch(Event::WakeupFired).unwrap();
    shell.apply(&commands);
    commands
}

fn re_presented(commands: &[Command]) -> bool {
    commands
        .iter()
        .any(|command| matches!(command, Command::ReplaceSurface { .. }))
}

/// Ada with Bob as a contact and a relay that answers nothing: the
/// heartbeat's first sync fails, and the sync chip changes with it.
fn ada_with_a_contact(mock: &MockRelay, dir: &tempfile::TempDir) -> AppEngine {
    let mut config = VauchiConfig::with_storage_path(dir.path().join("vauchi.db"))
        .with_relay_url(mock.url())
        .with_test_request_limit();
    config.ohttp.allow_direct = true;
    let mut vauchi = VauchiBuilder::new().config(config).build().unwrap();
    vauchi.create_identity("Ada").unwrap();
    let mut bob = Vauchi::in_memory().unwrap();
    bob.create_identity("Bob").unwrap();
    meet(&vauchi, &bob, true);
    AppEngine::new(vauchi)
}

/// Ada's app on Contacts with the menu open, before the heartbeat's sync.
fn menu_open_before_a_sync(mock: &MockRelay, dir: &tempfile::TempDir) -> (AppEngine, Shell) {
    let (mut engine, mut shell) = on_contacts(ada_with_a_contact(mock, dir));
    open_more(&mut engine, &mut shell);
    (engine, shell)
}

/// The menu is still shown after the wake-up, and choosing in it works.
fn assert_menu_survives(engine: &mut AppEngine, shell: &mut Shell, woke: &[Command]) {
    assert!(
        re_presented(woke),
        "the wake-up did not re-present: {woke:?}"
    );
    assert_eq!(
        shell.overlay().map(|overlay| overlay.kind),
        Some(OverlayKind::Navigation),
        "the wake-up closed the menu in the shell: {woke:?}"
    );
    let my_card = shell.overlay_item(MY_CARD);
    let chosen = activate(engine, shell.active(), &my_card);
    shell.apply(&chosen);
    assert_eq!(shell.active().as_str(), "my_info", "{chosen:?}");
    assert_eq!(shell.overlay(), None);
}

// @internal
#[test]
fn a_sync_chip_changing_on_wakeup_keeps_the_open_menu() {
    let mock = MockRelay::start();
    let dir = tempfile::tempdir().unwrap();
    let (mut engine, mut shell) = menu_open_before_a_sync(&mock, &dir);

    let woke = wake(&mut engine, &mut shell);

    assert_menu_survives(&mut engine, &mut shell, &woke);
}

// @internal
#[test]
fn more_pressed_after_the_wakeup_toggles_what_is_shown() {
    let mock = MockRelay::start();
    let dir = tempfile::tempdir().unwrap();
    let (mut engine, mut shell) = menu_open_before_a_sync(&mock, &dir);
    let woke = wake(&mut engine, &mut shell);
    assert!(
        re_presented(&woke),
        "the wake-up did not re-present: {woke:?}"
    );
    let shown = shell.overlay().is_some();

    let more = shell.bar_action(MORE);
    let pressed = activate(&mut engine, shell.active(), &more);
    shell.apply(&pressed);

    assert!(!pressed.is_empty(), "the More press was dropped");
    assert_ne!(
        shell.overlay().is_some(),
        shown,
        "More changed nothing on screen: {pressed:?}"
    );
}

// @internal
#[test]
fn the_reopened_menu_is_the_one_more_opens_now() {
    let mock = MockRelay::start();
    let dir = tempfile::tempdir().unwrap();
    let (mut engine, mut shell) = menu_open_before_a_sync(&mock, &dir);
    let woke = wake(&mut engine, &mut shell);
    assert!(
        re_presented(&woke),
        "the wake-up did not re-present: {woke:?}"
    );
    let reopened = shell.overlay().cloned();

    let surface_id = shell.active();
    let kind = OverlayKind::Navigation;
    shell.apply(
        &engine
            .dispatch(Event::OverlayDismissed { surface_id, kind })
            .unwrap(),
    );
    open_more(&mut engine, &mut shell);

    assert_eq!(reopened.as_ref(), shell.overlay());
}

// @internal
#[test]
fn a_wakeup_with_no_menu_open_presents_none() {
    let mock = MockRelay::start();
    let dir = tempfile::tempdir().unwrap();
    let (mut engine, mut shell) = on_contacts(ada_with_a_contact(&mock, &dir));

    let woke = wake(&mut engine, &mut shell);

    assert!(
        re_presented(&woke),
        "the wake-up did not re-present: {woke:?}"
    );
    assert!(
        !woke
            .iter()
            .any(|command| matches!(command, Command::PresentOverlay { .. })),
        "{woke:?}"
    );
}

// @internal
#[test]
fn a_menu_the_person_dismissed_stays_closed_after_a_wakeup() {
    let mock = MockRelay::start();
    let dir = tempfile::tempdir().unwrap();
    let (mut engine, mut shell) = menu_open_before_a_sync(&mock, &dir);
    let surface_id = shell.active();
    let kind = OverlayKind::Navigation;
    shell.apply(
        &engine
            .dispatch(Event::OverlayDismissed { surface_id, kind })
            .unwrap(),
    );

    let woke = wake(&mut engine, &mut shell);

    assert!(
        re_presented(&woke),
        "the wake-up did not re-present: {woke:?}"
    );
    assert_eq!(shell.overlay(), None, "{woke:?}");
}

// @internal
#[test]
fn a_wakeup_keeps_what_was_typed_in_the_search() {
    let mock = MockRelay::start();
    let dir = tempfile::tempdir().unwrap();
    let (mut engine, mut shell) = on_contacts(ada_with_a_contact(&mock, &dir));
    let binding_id = shell
        .surfaces
        .get(&shell.active())
        .and_then(|(_, nodes)| {
            let mut flat = Vec::new();
            crate::event_path_support::nodes_of(nodes, &mut flat);
            flat.into_iter().find_map(|node| match node {
                PresentationNode::Input { binding_id, .. } => Some(binding_id),
                _ => None,
            })
        })
        .expect("Contacts has a search field");
    let typed = Event::ValueChanged {
        surface_id: shell.active(),
        binding_id,
        value: vauchi_core::InputValue::Text("Bo".into()),
    };
    shell.apply(&engine.dispatch(typed).unwrap());
    open_more(&mut engine, &mut shell);

    let woke = wake(&mut engine, &mut shell);

    assert!(
        re_presented(&woke),
        "the wake-up did not re-present: {woke:?}"
    );
    assert_eq!(shell.input_values(), vec!["Bo".to_string()]);
}

// @internal
#[test]
fn a_contact_update_received_before_a_wakeup_keeps_the_open_menu() {
    let mut ada = Vauchi::in_memory().unwrap();
    ada.create_identity("Ada").unwrap();
    let mut bob = Vauchi::in_memory().unwrap();
    bob.create_identity("Bob").unwrap();
    let (ada_at_bob, bob_at_ada) = meet(&bob, &ada, true);
    let (mut engine, mut shell) = on_contacts(AppEngine::new(ada));
    open_more(&mut engine, &mut shell);
    bob.update_display_name("Robert").unwrap();
    deliver(&bob, &ada_at_bob, engine.vauchi(), &bob_at_ada);

    let woke = wake(&mut engine, &mut shell);

    assert_menu_survives(&mut engine, &mut shell, &woke);
}
