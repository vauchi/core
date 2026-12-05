// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The Recovery screen (#459, design pass #419 item 8; owner decisions
//! 2026-10-01): who you trust for recovery, by name, with the real
//! threshold; guardians are never told, and the screen says to reach them
//! personally, one at a time, only when recovery is needed; Start recovery
//! is always reachable, because it is used from a new device that has no
//! contacts yet.

use vauchi_app::i18n::{Locale, get_string};
use vauchi_app::ui::{
    ActionResult, AppEngine, AppScreen, Component, Item, RecoveryEngine, ScreenModel, UserAction,
    WorkflowEngine,
};
use vauchi_core::contact_card::ContactCard;
use vauchi_core::{Contact, Identity, SymmetricKey, Vauchi};

const NOT_TOLD: &str = "Vauchi does not tell them they are trusted, and it is safest if you do \
not either. Only if you lose every device, reach them yourself, one at a time, by phone or in \
person and never in a shared group, and ask each to vouch for you.";

fn person(id: &str, name: &str) -> Item {
    Item {
        id: id.into(),
        name: name.into(),
        subtitle: None,
        initials: name.chars().take(1).collect(),
        status: None,
        actions: vec![],
        a11y: None,
    }
}

fn texts(screen: &ScreenModel) -> Vec<String> {
    screen
        .components
        .iter()
        .filter_map(|c| match c {
            Component::Text { content, .. } => Some(content.clone()),
            _ => None,
        })
        .collect()
}

fn trusted_rows(screen: &ScreenModel) -> Vec<String> {
    screen
        .components
        .iter()
        .find_map(|c| match c {
            Component::List { id, items, .. } if id == "recovery_trusted" => {
                Some(items.iter().map(|i| i.name.clone()).collect())
            }
            _ => None,
        })
        .unwrap_or_default()
}

fn button(screen: &ScreenModel, id: &str) -> Option<(String, Option<String>)> {
    screen.components.iter().find_map(|c| match c {
        Component::ButtonList { id: list, items } if list == "recovery_actions" => items
            .iter()
            .find(|i| i.id == id)
            .map(|i| (i.label.clone(), i.detail.clone())),
        _ => None,
    })
}

fn select(engine: &mut impl WorkflowEngine, list: &str, id: &str) -> ActionResult {
    engine.handle_action(UserAction::ListItemSelected {
        component_id: list.into(),
        item_id: id.into(),
    })
}

fn six_trusted() -> RecoveryEngine {
    RecoveryEngine::new(
        ["Amira", "Priya", "Tomás", "Jonas", "Léa", "Kofi"]
            .iter()
            .map(|n| person(&format!("c-{n}"), n))
            .collect(),
        3,
    )
}

// @internal
#[test]
fn it_names_who_you_trust_and_how_many_are_needed() {
    let names = ["Amira", "Priya", "Tomás", "Jonas", "Léa", "Kofi"];
    let screen = offered_screen(trusting(&names));
    let threshold = 3;
    let texts = texts(&screen);
    assert!(texts.contains(&format!(
        "If you lose every device, the contacts you trust can vouch for you in person. \
         {threshold} of 6 are needed."
    )));
    assert!(texts.contains(&"Trusted for recovery · 6".to_string()));
    let mut rows = trusted_rows(&screen);
    rows.sort();
    let mut expected = names.map(String::from);
    expected.sort();
    assert_eq!(rows, expected);
    assert!(screen.contextual_actions.is_empty());
}

// @internal
#[test]
fn guardians_are_never_told_and_the_screen_says_so() {
    for names in [&["Amira", "Priya"][..], &[]] {
        assert!(
            texts(&offered_screen(trusting(names))).contains(&NOT_TOLD.to_string()),
            "the guardian text shows whatever the setup"
        );
    }
}

// @internal
#[test]
fn too_few_trusted_says_how_far_along() {
    let screen = offered_screen(trusting(&["Amira"]));
    assert!(
        texts(&screen).contains(
            &"If you lose every device, the contacts you trust can vouch for you in person. \
          3 are needed; you trust 1 so far."
                .to_string()
        )
    );
}

// @internal
#[test]
fn start_recovery_works_on_a_new_device_with_no_contacts() {
    let mut engine = RecoveryEngine::new(vec![], 3);
    assert_eq!(
        button(&engine.current_screen(), "start_recovery_process"),
        Some((
            "Start recovery".into(),
            Some("Enter your OLD public key (from backup or previous device). The key is a 64-character hex string.".into())
        ))
    );
    let result = select(&mut engine, "recovery_actions", "start_recovery_process");
    let ActionResult::UpdateScreen(screen) = result else {
        panic!("start opens the claim step, got {result:?}");
    };
    assert!(
        screen
            .components
            .iter()
            .any(|c| matches!(c, Component::TextInput { id, .. } if id == "old_public_key"))
    );
}

// @internal
#[test]
fn how_recovery_works_is_one_tap_away() {
    let mut engine = six_trusted();
    match select(&mut engine, "recovery_actions", "how_it_works") {
        ActionResult::ShowInfoOverlay { title, body } => {
            assert_eq!(title, "How recovery works");
            assert!(body.contains("Create New Identity"), "{body}");
        }
        other => panic!("expected the how-it-works overlay, got {other:?}"),
    }
}

// @internal
#[test]
fn a_trusted_row_opens_the_contact() {
    let mut engine = six_trusted();
    assert_eq!(
        select(&mut engine, "recovery_trusted", "c-Priya"),
        ActionResult::OpenContact {
            contact_id: "c-Priya".into()
        }
    );
}

fn contact(vauchi: &Vauchi, name: &str) -> String {
    let identity = Identity::create(name, 0);
    let contact = Contact::from_exchange(
        *identity.signing_public_key(),
        ContactCard::new(name),
        SymmetricKey::generate(),
        0,
    );
    let id = contact.id().to_string();
    vauchi.add_contact(contact).unwrap();
    id
}

/// An offline profile that marks each named contact trusted for recovery.
fn trusting(names: &[&str]) -> Vauchi {
    let mut vauchi = Vauchi::in_memory().unwrap();
    vauchi.config_mut().offline = true;
    vauchi.create_identity("Ada").unwrap();
    for name in names {
        let id = contact(&vauchi, name);
        vauchi.verify_contact_fingerprint(&id).unwrap();
        vauchi.toggle_recovery_trust(&id).unwrap();
    }
    vauchi
}

fn offered_screen(vauchi: Vauchi) -> ScreenModel {
    let mut engine = AppEngine::new(vauchi);
    engine.set_guardian_designation_offered_for_testing(true);
    engine.navigate_to(AppScreen::Recovery)
}

// @internal
#[test]
fn the_screen_counts_only_contacts_marked_trusted_against_the_real_threshold() {
    let mut vauchi = Vauchi::in_memory().unwrap();
    vauchi.create_identity("Ada").unwrap();
    let amira = contact(&vauchi, "Amira");
    let _bob = contact(&vauchi, "Bob");
    // Recovery trust needs a Verified or High trust level (ADR-034).
    vauchi.verify_contact_fingerprint(&amira).unwrap();
    vauchi.toggle_recovery_trust(&amira).unwrap();
    let threshold = vauchi.get_recovery_readiness().unwrap().threshold;

    let mut engine = AppEngine::new(vauchi);
    engine.set_guardian_designation_offered_for_testing(true);
    let screen = engine.navigate_to(AppScreen::Recovery);

    assert_eq!(
        trusted_rows(&screen),
        ["Amira"],
        "Bob is a contact, not trusted"
    );
    assert!(texts(&screen).contains(&format!(
        "If you lose every device, the contacts you trust can vouch for you in person. \
         {threshold} are needed; you trust 1 so far."
    )));
}

/// Ada, offline, with Amira marked trusted for recovery when `amira_trusted`.
fn ada(amira_trusted: bool) -> Vauchi {
    let mut vauchi = Vauchi::in_memory().unwrap();
    vauchi.config_mut().offline = true;
    vauchi.create_identity("Ada").unwrap();
    let amira = contact(&vauchi, "Amira");
    if amira_trusted {
        vauchi.verify_contact_fingerprint(&amira).unwrap();
        vauchi.toggle_recovery_trust(&amira).unwrap();
    }
    vauchi
}

fn recovery_screen(vauchi: Vauchi, designation_offered: bool) -> ScreenModel {
    let mut engine = AppEngine::new(vauchi);
    engine.set_guardian_designation_offered_for_testing(designation_offered);
    engine.navigate_to(AppScreen::Recovery)
}

/// What the screen says of the trusted list: its rows, then whether it
/// shows the empty-list instruction, the manage hint and the notice that
/// recovery through trusted contacts is not available.
fn trusted_section(screen: &ScreenModel) -> (Vec<String>, bool, bool, bool) {
    let texts = texts(screen);
    let shows = |key: &str| texts.contains(&get_string(Locale::ENGLISH, key));
    (
        trusted_rows(screen),
        shows("recovery.trusted_empty"),
        shows("recovery.trusted_manage_hint"),
        shows("recovery.trusted_unavailable"),
    )
}

// While designation is hidden for the alpha (vauchi/private#1509) no
// contact page can add or remove a guardian, so the screen says recovery
// through trusted contacts is not available instead of sending the user
// there.
// @internal
#[test]
fn while_designation_is_hidden_nobody_trusted_says_trusted_recovery_is_unavailable() {
    assert_eq!(
        trusted_section(&recovery_screen(ada(false), false)),
        (vec![], false, false, true)
    );
}

// A mark from before designation was hidden is still listed, as the
// profile holds it, but nothing says it can be managed from the contact.
// @internal
#[test]
fn while_designation_is_hidden_a_trusted_mark_is_listed_without_a_manage_hint() {
    assert_eq!(
        trusted_section(&recovery_screen(ada(true), false)),
        (vec!["Amira".to_string()], false, false, true)
    );
}

// @internal
#[test]
fn offered_through_the_seam_the_screen_explains_how_to_add_and_manage_guardians() {
    assert_eq!(
        (
            trusted_section(&recovery_screen(ada(false), true)),
            trusted_section(&recovery_screen(ada(true), true)),
        ),
        (
            (vec![], true, false, false),
            (vec!["Amira".to_string()], false, true, false)
        )
    );
}

const TRUSTED_UNAVAILABLE: &str = "Recovery through contacts you trust is not available in this \
version. Keep a backup so you can restore your identity.";

fn text_with_id(screen: &ScreenModel, wanted: &str) -> Option<String> {
    screen.components.iter().find_map(|c| match c {
        Component::Text { id, content, .. } if id == wanted => Some(content.clone()),
        _ => None,
    })
}

// While nobody can be designated (vauchi/private#1509) the screen must not
// promise vouching by trusted contacts nor tell how to reach them.
// @internal
#[test]
fn while_designation_is_hidden_the_screen_promises_no_vouching() {
    for amira_trusted in [false, true] {
        let screen = recovery_screen(ada(amira_trusted), false);
        assert_eq!(
            (
                text_with_id(&screen, "intro"),
                text_with_id(&screen, "guardians_not_told"),
                text_with_id(&screen, "recovery_trusted_unavailable"),
            ),
            (None, None, Some(TRUSTED_UNAVAILABLE.to_string())),
            "amira_trusted = {amira_trusted}"
        );
        assert!(
            text_with_id(&screen, "recovery_trusted_label").is_some(),
            "the trusted label stays"
        );
    }
}

// @internal
#[test]
fn offered_through_the_seam_the_screen_shows_the_intro_and_the_guardians_text() {
    let short = recovery_screen(ada(false), true);
    let ready_threshold = 3;
    assert_eq!(
        (
            text_with_id(&short, "intro"),
            text_with_id(&short, "guardians_not_told"),
            text_with_id(&short, "recovery_trusted_unavailable"),
        ),
        (
            Some(format!(
                "If you lose every device, the contacts you trust can vouch for you in person. \
                 {ready_threshold} are needed; you trust 0 so far."
            )),
            Some(NOT_TOLD.to_string()),
            None,
        )
    );
}
