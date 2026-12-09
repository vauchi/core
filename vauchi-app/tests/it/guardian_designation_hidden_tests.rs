// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! While guardian pieces do not travel, a contact cannot be made a
//! guardian (vauchi/private#1509): the contact detail offers no recovery
//! trust, asks no guardian group and shows no "Recovery trusted" row, and
//! the actions behind them refuse and store nothing. Offered again through
//! the app engine's seam, the controls are back, so the hidden code keeps
//! its coverage.

use vauchi_app::i18n::{Locale, get_string};
use vauchi_app::ui::{
    ActionResult, AppEngine, AppScreen, Component, ContactDetailEngine, Field, Item, ScreenModel,
    UserAction, WorkflowEngine,
};
use vauchi_core::api::Vauchi;
use vauchi_core::{Contact, ContactCard, Identity, SymmetricKey};

/// Alice with exchanged, verified contacts named `names`; returns their ids.
fn alice_with(names: &[&str]) -> (Vauchi, Vec<String>) {
    let mut vauchi = Vauchi::in_memory().unwrap();
    vauchi.config_mut().offline = true;
    vauchi.create_identity("Alice").unwrap();
    let ids = names
        .iter()
        .map(|name| {
            let contact = Contact::from_exchange(
                *Identity::create(name, 0).signing_public_key(),
                ContactCard::new(name),
                SymmetricKey::generate(),
                0,
            );
            let id = contact.id().to_string();
            vauchi.add_contact(contact).unwrap();
            vauchi.verify_contact_fingerprint(&id).unwrap();
            id
        })
        .collect();
    (vauchi, ids)
}

fn open(engine: &mut AppEngine, contact_id: &str) -> ScreenModel {
    engine.navigate_to(AppScreen::ContactDetail {
        contact_id: contact_id.into(),
    });
    engine.current_screen()
}

/// What the screen shows of guardians: the recovery trust group, the
/// guardian group question, and the "Recovery trusted" row.
fn guardian_controls(screen: &ScreenModel) -> (bool, bool, bool) {
    let trusted_row = get_string(Locale::ENGLISH, "contact_detail.recovery_trusted_label");
    let mut shown = (false, false, false);
    for component in &screen.components {
        match component {
            Component::SettingsGroup { id, .. } if id == "recovery_permissions" => shown.0 = true,
            Component::ActionList { id, .. } if id == "guardian_group" => shown.1 = true,
            Component::InfoPanel { items, .. } => {
                shown.2 |= items.iter().any(|item| item.title == trusted_row);
            }
            _ => {}
        }
    }
    shown
}

fn has_group(screen: &ScreenModel, wanted: &str) -> bool {
    screen
        .components
        .iter()
        .any(|component| matches!(component, Component::SettingsGroup { id, .. } if id == wanted))
}

// @internal
#[test]
fn the_contact_detail_of_an_exchanged_contact_offers_no_guardian_control() {
    let (vauchi, ids) = alice_with(&["Bob", "Carol"]);
    vauchi.toggle_recovery_trust(&ids[1]).unwrap();
    let mut engine = AppEngine::new(vauchi);

    let plain = open(&mut engine, &ids[0]);
    let marked = open(&mut engine, &ids[1]);

    assert_eq!(
        (
            plain.screen_id.as_str(),
            has_group(&plain, "trust_permissions"),
            guardian_controls(&plain),
            guardian_controls(&marked),
        ),
        (
            "contact_detail",
            true,
            (false, false, false),
            (false, false, false)
        )
    );
}

// @internal
#[test]
fn turning_on_recovery_trust_is_refused_and_stores_nothing() {
    let (vauchi, ids) = alice_with(&["Bob"]);
    let mut engine = AppEngine::new(vauchi);
    open(&mut engine, &ids[0]);

    let result = engine.handle_action(UserAction::SettingsToggled {
        component_id: "recovery_permissions".into(),
        item_id: "recovery_trusted".into(),
    });

    assert!(
        matches!(&result, ActionResult::ValidationError { component_id, message }
            if component_id == "recovery_permissions" && message.is_empty()),
        "{result:?}"
    );
    let bob = engine.vauchi().get_contact(&ids[0]).unwrap().unwrap();
    assert_eq!(
        (
            bob.is_recovery_trusted(),
            engine.vauchi().guardian_groups().unwrap()
        ),
        (false, Vec::new())
    );
}

// @internal
#[test]
fn picking_a_guardian_group_is_refused_and_stores_nothing() {
    let (vauchi, ids) = alice_with(&["Bob", "Carol"]);
    vauchi.toggle_recovery_trust(&ids[0]).unwrap();
    let groups_before = vauchi.guardian_groups().unwrap();
    let mut engine = AppEngine::new(vauchi);
    open(&mut engine, &ids[1]);

    let result = engine.handle_action(UserAction::ListItemSelected {
        component_id: "guardian_group".into(),
        item_id: "new_group".into(),
    });

    assert!(
        matches!(&result, ActionResult::ValidationError { component_id, message }
            if component_id == "guardian_group" && message.is_empty()),
        "{result:?}"
    );
    let carol = engine.vauchi().get_contact(&ids[1]).unwrap().unwrap();
    assert_eq!(
        (
            carol.is_recovery_trusted(),
            engine.vauchi().guardian_groups().unwrap()
        ),
        (false, groups_before)
    );
}

// @internal
#[test]
fn offered_through_the_seam_the_guardian_controls_are_back() {
    let (vauchi, ids) = alice_with(&["Bob", "Carol", "Dave"]);
    vauchi.toggle_recovery_trust(&ids[1]).unwrap();
    let mut engine = AppEngine::new(vauchi);
    engine.set_guardian_designation_offered_for_testing(true);

    let plain = open(&mut engine, &ids[0]);
    let marked = open(&mut engine, &ids[1]);
    open(&mut engine, &ids[2]);
    let asked = match engine.handle_action(UserAction::SettingsToggled {
        component_id: "recovery_permissions".into(),
        item_id: "recovery_trusted".into(),
    }) {
        ActionResult::UpdateScreen(screen) => screen,
        other => panic!("expected the group question, got {other:?}"),
    };

    assert_eq!(
        (
            guardian_controls(&plain),
            guardian_controls(&marked),
            guardian_controls(&asked),
        ),
        (
            (true, false, false),
            (true, false, true),
            (true, true, false)
        )
    );
}

fn contact_detail(recovery_trusted: bool, offered: bool) -> ScreenModel {
    let item = Item {
        id: "c-bob".into(),
        name: "Bob".into(),
        subtitle: None,
        initials: "B".into(),
        status: None,
        actions: vec![],
        a11y: None,
    };
    ContactDetailEngine::new(item, Vec::<Field>::new(), String::new())
        .with_recovery_trusted(recovery_trusted)
        .with_guardian_designation_offered(offered)
        .current_screen()
}

// @internal
#[test]
fn the_contact_detail_engine_shows_guardian_controls_only_when_offered() {
    assert_eq!(
        (
            guardian_controls(&contact_detail(true, false)),
            guardian_controls(&contact_detail(true, true)),
            guardian_controls(&contact_detail(false, true)),
        ),
        (
            (false, false, false),
            (true, false, true),
            (true, false, false)
        )
    );
}
