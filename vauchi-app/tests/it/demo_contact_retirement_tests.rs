// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The Vauchi Tips banner on Contacts gives way once a real contact
//! arrives (vauchi/private#860, vauchi/private#903).

use crate::common::meeting::meet;
use crate::event_path_support::surfaces;
use vauchi_app::ui::{AppEngine, AppScreen};
use vauchi_core::api::Vauchi;
use vauchi_core::{Contact, ContactCard, PresentationNode, SymmetricKey};

const DISMISS: &str = "Dismiss";

/// Alice's app on Contacts right after onboarding started the demo contact.
fn alice_with_tips() -> AppEngine {
    let mut vauchi = Vauchi::in_memory().unwrap();
    vauchi.create_identity("Alice").unwrap();
    vauchi.initialize_demo_contact().unwrap();
    let mut engine = AppEngine::new(vauchi);
    engine.navigate_to(AppScreen::Contacts);
    assert!(shows_tips(&mut engine), "the tips banner after onboarding");
    engine
}

fn shows_tips(engine: &mut AppEngine) -> bool {
    engine.navigate_to(AppScreen::Contacts);
    let commands = engine.initial_commands().unwrap();
    surfaces(&commands)
        .into_iter()
        .flat_map(|(_, nodes)| nodes)
        .any(|node| {
            matches!(
                node,
                PresentationNode::Status { activation: Some(action), .. } if action.label == DISMISS
            )
        })
}

// @scenario: onboarding :: Demo contact removed after first real contact
#[test]
fn the_tips_banner_leaves_contacts_after_the_first_exchange() {
    let mut engine = alice_with_tips();
    let mut bob = Vauchi::in_memory().unwrap();
    bob.create_identity("Bob").unwrap();

    meet(engine.vauchi(), &bob, true);

    assert!(
        !shows_tips(&mut engine),
        "the tips banner stays on Contacts after Bob was met in person"
    );
}

// @internal
#[test]
fn the_tips_banner_leaves_contacts_after_a_contact_is_added() {
    let mut engine = alice_with_tips();
    let carol = Contact::from_exchange(
        [7u8; 32],
        ContactCard::new("Carol"),
        SymmetricKey::generate(),
        0,
    );

    engine.vauchi().add_contact(carol).unwrap();

    assert!(
        !shows_tips(&mut engine),
        "the tips banner stays on Contacts after Carol was added"
    );
}
