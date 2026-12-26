// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Tests for Glance repeat-exchange handling (vauchi/private#1285,
//! maintainer decision 2026-12-11).

// INLINE_TEST_REQUIRED: sets the private `pending_exchange_groups` field
// and reuses `super::tests::pump` to drive an in-process BLE handshake.
use super::tests::pump;
use super::*;
use vauchi_core::api::Vauchi;
use vauchi_core::platform::BleLinkDirection;

// Decision (maintainer, 2026-12-11, vauchi/private#1285): in the alpha
// Glance does not reconnect. When the holder meets a contact they already
// have, Glance says to use Hover to reconnect and changes no key (the
// treatment Link already has).
// @internal
#[test]
fn glance_repeat_exchange_leaves_existing_contact_unchanged_and_says_use_hover() {
    let mut va = Vauchi::in_memory().expect("vauchi alice");
    va.create_identity("Alice").expect("alice identity");
    let mut alice = AppEngine::new(va);

    let mut vb = Vauchi::in_memory().expect("vauchi bob");
    vb.create_identity("Bob").expect("bob identity");
    let mut bob = AppEngine::new(vb);

    let run_ble = |alice: &mut AppEngine, bob: &mut AppEngine| {
        alice.navigate_to(AppScreen::Contacts);
        bob.navigate_to(AppScreen::Contacts);
        alice.navigate_to(AppScreen::BleExchange {
            mode: vauchi_core::exchange::mode::ExchangeMode::Glance,
        });
        bob.navigate_to(AppScreen::BleExchange {
            mode: vauchi_core::exchange::mode::ExchangeMode::Glance,
        });
        let alice_token = alice.ble_attempt_token().to_vec();
        let bob_token = bob.ble_attempt_token().to_vec();
        alice.start_ble_handshake_on_discovery(&bob_token);
        bob.start_ble_handshake_on_discovery(&alice_token);
        let ea = alice.forward_ble_hardware_event(&vauchi_core::Event::BleConnected {
            device_id: "bob".into(),
            direction: BleLinkDirection::Outbound,
        });
        alice.apply_ble_machine_event(ea);
        let eb = bob.forward_ble_hardware_event(&vauchi_core::Event::BleConnected {
            device_id: "alice".into(),
            direction: BleLinkDirection::Inbound,
        });
        bob.apply_ble_machine_event(eb);
        for _ in 0..50 {
            let a = pump(alice, bob);
            let b = pump(bob, alice);
            if a + b == 0 {
                break;
            }
        }
    };

    run_ble(&mut alice, &mut bob);
    let contacts_before = alice.vauchi.list_contacts().expect("contacts before");
    assert_eq!(
        contacts_before.len(),
        1,
        "Alice holds Bob after first Glance"
    );
    let bob_id = contacts_before[0].id().to_string();
    let key_before = contacts_before[0]
        .shared_key()
        .expect("shared key before")
        .as_bytes()
        .to_vec();

    // Pick a new group before the repeat Glance — an unchanged contact must
    // not be silently added to it either.
    let work = alice.vauchi.create_group("Work").expect("create group");
    alice.pending_exchange_groups = vec![work.id().to_string()];

    // Second Glance with the same peer while Alice still holds Bob.
    run_ble(&mut alice, &mut bob);

    let contact_after = alice
        .vauchi
        .get_contact(&bob_id)
        .expect("get contact")
        .expect("Bob still present");
    let key_after = contact_after
        .shared_key()
        .expect("shared key after")
        .as_bytes()
        .to_vec();
    assert_eq!(
        key_before, key_after,
        "Glance must never change an existing contact's key"
    );
    assert!(
        alice
            .vauchi
            .get_groups_for_contact(&bob_id)
            .expect("groups")
            .is_empty(),
        "already-held contact must not be added to newly selected groups"
    );

    let screen = crate::ui::engine::WorkflowEngine::current_screen(&alice);
    assert_eq!(
        screen.title, "Already in Your Contacts",
        "Glance repeat must show the unchanged title, got: {}",
        screen.title
    );
    let has_hover_guidance = screen.components.iter().any(|c| match c {
        crate::ui::Component::Text { id, content, .. } => {
            id == "glance_needs_hover" && content.contains("Hover") && content.contains("Bob")
        }
        _ => false,
    });
    assert!(
        has_hover_guidance,
        "Glance repeat must tell the holder to use Hover to reconnect; components={:?}",
        screen.components
    );
    let has_stays_updated = screen.components.iter().any(|c| match c {
        crate::ui::Component::Text { id, .. } => id == "stays_updated",
        _ => false,
    });
    assert!(
        !has_stays_updated,
        "Glance repeat must not promise stays_updated when nothing changed"
    );
}
