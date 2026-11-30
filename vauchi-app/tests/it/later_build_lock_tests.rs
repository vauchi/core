// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! After an update the app starts over data a password protects. What the
//! person chose to protect must not be shown before they pass the lock
//! (vauchi/private#1020, SC-72). Owner, 2026-11-30: the test pins what is
//! shown; the storage key is not wrapped by the password, a stated limit.

use super::common::app_engine_helpers::enter_pin;
use vauchi_app::ui::{AppEngine, AppScreen, UserAction, WorkflowEngine};
use vauchi_core::contact_card::ContactCard;
use vauchi_core::{Contact, Identity, SymmetricKey, Vauchi};

const PASSWORD: &str = "correct horse battery staple";
const OWN_NAME: &str = "Aurelia Protected";
const CONTACT_NAME: &str = "Bartholomew Hidden";

/// An install with an identity, one contact and an app password, as a
/// later build finds it at start: nobody has authenticated yet.
fn engine_started_over_a_password_protected_install() -> AppEngine {
    let mut vauchi = Vauchi::in_memory().unwrap();
    vauchi.create_identity(OWN_NAME).unwrap();
    let contact = Contact::from_exchange(
        *Identity::create(CONTACT_NAME, 0).signing_public_key(),
        ContactCard::new(CONTACT_NAME),
        SymmetricKey::generate(),
        0,
    );
    vauchi.storage().contacts().save_contact(&contact).unwrap();
    vauchi.setup_app_password(PASSWORD).unwrap();
    AppEngine::new(vauchi)
}

/// Which of the protected names the screen the app shows now carries.
fn protected_names_shown(engine: &AppEngine) -> Vec<&'static str> {
    let shown = serde_json::to_string(&engine.current_screen()).unwrap();
    [OWN_NAME, CONTACT_NAME]
        .into_iter()
        .filter(|name| shown.contains(name))
        .collect()
}

// @internal
#[test]
fn a_later_build_asks_for_the_app_password_before_opening_sealed_storage() {
    let mut engine = engine_started_over_a_password_protected_install();
    let at_start = (
        engine.current_app_screen().clone(),
        protected_names_shown(&engine),
    );

    enter_pin(&mut engine, PASSWORD);
    let _ = engine.handle_action(UserAction::ActionPressed {
        action_id: "unlock".into(),
    });
    let after_the_password = (
        engine.current_app_screen().clone(),
        protected_names_shown(&engine),
    );

    assert_eq!(
        (at_start, after_the_password),
        (
            (AppScreen::Lock, vec![]),
            (AppScreen::MyInfo, vec![OWN_NAME])
        )
    );
}
