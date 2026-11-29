// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! In-person exchange persist dispatches screen-invalidation events.
//!
//! `Vauchi::update_contact` is the persist seam every exchange transport
//! converges on (BLE + multi-stage via `save_exchanged_contact`, QR
//! directly). Without a `VauchiEvent` dispatched there, the
//! `affected_screens` → presentation-invalidated bridge never fires and
//! frontends render a stale contacts list until process death — the
//! third sibling of the sync-UI invalidation family (relay receive
//! 9468ad3d, device-sync arms 5d13a463). Problem record:
//! 2026-07-01-android-contacts-list-stale-after-mutation.
//! Feature: contact_exchange.feature

use crate::common;

use std::sync::{Arc, Mutex};

use common::helpers::{create_vauchi_with_card, setup_ratchets};
use vauchi_core::api::VauchiEvent;
use vauchi_core::exchange_types::EventOrigin;
use vauchi_core::{Contact, FieldType, SymmetricKey, Vauchi};

fn capture_events(vauchi: &Vauchi) -> Arc<Mutex<Vec<VauchiEvent>>> {
    let events: Arc<Mutex<Vec<VauchiEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    vauchi.add_event_handler(Arc::new(move |event: VauchiEvent| {
        sink.lock().unwrap().push(event);
    }));
    events
}

fn contact_events(events: &[VauchiEvent]) -> Vec<&VauchiEvent> {
    events
        .iter()
        .filter(|e| {
            matches!(
                e,
                VauchiEvent::ContactAdded { .. } | VauchiEvent::ContactUpdated { .. }
            )
        })
        .collect()
}

// @internal
#[test]
fn a_failed_exchange_emits_no_contact_event_and_retry_emits_exactly_one() {
    for restored in [false, true] {
        let alice = create_vauchi_with_card("Alice", vec![]);
        let bob = create_vauchi_with_card("Bob", vec![]);
        let bob_pk = *bob.identity().unwrap().signing_public_key();
        let shared = SymmetricKey::generate();
        let (ratchet, _) = setup_ratchets(&shared);
        let contact = Contact::from_exchange(bob_pk, bob.own_card().unwrap().unwrap(), shared, 0);
        if restored {
            let old = Contact::from_exchange(
                bob_pk,
                vauchi_core::ContactCard::new("Bob before meeting"),
                SymmetricKey::generate(),
                0,
            );
            alice.storage().contacts().save_contact(&old).unwrap();
            alice
                .storage()
                .recovery()
                .mark_rekey_pending(contact.id())
                .unwrap();
        }
        let events = capture_events(&alice);
        alice
            .storage()
            .connection()
            .execute_batch(
                "CREATE TEMP TRIGGER reject_exchange_ratchet BEFORE INSERT ON contact_ratchets
             BEGIN SELECT RAISE(ABORT, 'forced exchange ratchet failure'); END;",
            )
            .unwrap();

        assert!(
            alice
                .save_exchanged_contact(&contact, &ratchet, true)
                .is_err()
        );

        {
            let captured = events.lock().unwrap();
            assert!(contact_events(&captured).is_empty(), "restored={restored}");
            assert!(
                !captured
                    .iter()
                    .any(|event| matches!(event, VauchiEvent::AhaMomentTriggered { .. })),
                "a failed exchange must not announce its first-contact milestone"
            );
        }
        alice
            .storage()
            .connection()
            .execute_batch("DROP TRIGGER reject_exchange_ratchet")
            .unwrap();

        alice
            .save_exchanged_contact(&contact, &ratchet, true)
            .unwrap();

        let captured = events.lock().unwrap();
        let mutations = contact_events(&captured);
        assert_eq!(mutations.len(), 1, "restored={restored}");
        assert!(if restored {
            matches!(mutations[0], VauchiEvent::ContactUpdated { .. })
        } else {
            matches!(
                mutations[0],
                VauchiEvent::ContactAdded {
                    origin: EventOrigin::Local,
                    ..
                }
            )
        });
        assert!(
            alice
                .storage()
                .ratchets()
                .load_ratchet_state(contact.id())
                .unwrap()
                .is_some()
        );
    }
}

/// A first exchange persists a NEW contact → exactly one
/// `ContactAdded { origin: Local }` so `affected_screens` invalidates the
/// contacts list. RED while `Vauchi::update_contact` is a bare save.
// @scenario: contact_exchange :: First exchange persists the contact
#[test]
fn first_exchange_dispatches_contact_added_local() {
    let alice = create_vauchi_with_card("Alice", vec![(FieldType::Email, "work", "a@work.com")]);
    let bob = create_vauchi_with_card("Bob", vec![(FieldType::Email, "personal", "bob@v1.com")]);

    let bob_pk = *bob.identity().unwrap().signing_public_key();
    let bob_card = bob.own_card().unwrap().unwrap();

    let secret = SymmetricKey::generate();
    let (a_rat, _b_rat) = setup_ratchets(&secret);
    let bob_at_alice = Contact::from_exchange(bob_pk, bob_card, secret, 0);
    let bob_id = bob_at_alice.id().to_string();

    let events = capture_events(&alice);
    alice
        .save_exchanged_contact(&bob_at_alice, &a_rat, true)
        .unwrap();

    let captured = events.lock().unwrap();
    let contact_evts = contact_events(&captured);
    assert_eq!(
        contact_evts.len(),
        1,
        "first exchange must dispatch exactly one contact event, got: {contact_evts:?}"
    );
    match contact_evts[0] {
        VauchiEvent::ContactAdded {
            contact_id, origin, ..
        } => {
            assert_eq!(
                contact_id, &bob_id,
                "event must carry the exchanged contact's id"
            );
            assert_eq!(
                origin,
                &EventOrigin::Local,
                "in-person exchange is Local origin (Synced would trigger an OS notification)"
            );
        }
        other => panic!("expected ContactAdded, got {other:?}"),
    }
}

/// A repeat exchange carrying a CHANGED card → exactly one
/// `ContactUpdated` with the changed field labels. RED while
/// `Vauchi::update_contact` is a bare save.
// @scenario: contact_exchange :: Repeat in-person exchange of the same pair
#[test]
fn repeat_exchange_with_changed_card_dispatches_contact_updated() {
    let alice = create_vauchi_with_card("Alice", vec![(FieldType::Email, "work", "a@work.com")]);
    let bob = create_vauchi_with_card("Bob", vec![(FieldType::Email, "personal", "bob@v1.com")]);

    let bob_pk = *bob.identity().unwrap().signing_public_key();
    let bob_card_v1 = bob.own_card().unwrap().unwrap();

    let secret1 = SymmetricKey::generate();
    let (a_rat1, _) = setup_ratchets(&secret1);
    let bob_at_alice_v1 = Contact::from_exchange(bob_pk, bob_card_v1.clone(), secret1, 0);
    let bob_id = bob_at_alice_v1.id().to_string();
    alice
        .save_exchanged_contact(&bob_at_alice_v1, &a_rat1, true)
        .unwrap();

    let bob_email_id = bob_card_v1
        .fields()
        .iter()
        .find(|f| f.label() == "personal")
        .unwrap()
        .id()
        .to_string();
    let mut bob_card_v2 = bob_card_v1.clone();
    bob_card_v2
        .update_field_value(&bob_email_id, "bob@v2.com", 1)
        .unwrap();

    let secret2 = SymmetricKey::generate();
    let (a_rat2, _) = setup_ratchets(&secret2);
    let bob_at_alice_v2 = Contact::from_exchange(bob_pk, bob_card_v2, secret2, 2);

    let events = capture_events(&alice);
    alice
        .save_exchanged_contact(&bob_at_alice_v2, &a_rat2, true)
        .unwrap();

    let captured = events.lock().unwrap();
    let contact_evts = contact_events(&captured);
    assert_eq!(
        contact_evts.len(),
        1,
        "repeat exchange with a changed card must dispatch exactly one contact event, got: {contact_evts:?}"
    );
    match contact_evts[0] {
        VauchiEvent::ContactUpdated {
            contact_id,
            changed_fields,
            ..
        } => {
            assert_eq!(
                contact_id, &bob_id,
                "event must carry the exchanged contact's id"
            );
            assert_eq!(
                changed_fields,
                &vec!["personal".to_string()],
                "changed_fields must name exactly the changed field label"
            );
        }
        other => panic!("expected ContactUpdated, got {other:?}"),
    }
}

/// A repeat exchange whose ONLY change is the avatar must still
/// dispatch `ContactUpdated` — the avatar renders on the contacts
/// list/detail, so an avatar-only diff is a visible change
/// (ADR-042 flow; blind spot of a fields/display_name-only diff).
// @scenario: contact_exchange :: Repeat in-person exchange of the same pair
#[test]
fn repeat_exchange_with_avatar_only_change_dispatches_contact_updated() {
    let alice = create_vauchi_with_card("Alice", vec![(FieldType::Email, "work", "a@work.com")]);
    let bob = create_vauchi_with_card("Bob", vec![(FieldType::Email, "personal", "bob@v1.com")]);

    let bob_pk = *bob.identity().unwrap().signing_public_key();
    let bob_card_v1 = bob.own_card().unwrap().unwrap();

    let secret1 = SymmetricKey::generate();
    let (a_rat1, _) = setup_ratchets(&secret1);
    let bob_at_alice_v1 = Contact::from_exchange(bob_pk, bob_card_v1.clone(), secret1, 0);
    alice
        .save_exchanged_contact(&bob_at_alice_v1, &a_rat1, true)
        .unwrap();

    let mut bob_card_v2 = bob_card_v1.clone();
    let red_pixel_png = {
        let img = image::RgbaImage::from_pixel(1, 1, image::Rgba([255, 0, 0, 255]));
        let mut buf = std::io::Cursor::new(Vec::new());
        img.write_to(&mut buf, image::ImageFormat::Png).unwrap();
        buf.into_inner()
    };
    bob_card_v2.set_avatar(red_pixel_png).unwrap();

    let secret2 = SymmetricKey::generate();
    let (a_rat2, _) = setup_ratchets(&secret2);
    let bob_at_alice_v2 = Contact::from_exchange(bob_pk, bob_card_v2, secret2, 2);

    let events = capture_events(&alice);
    alice
        .save_exchanged_contact(&bob_at_alice_v2, &a_rat2, true)
        .unwrap();

    let captured = events.lock().unwrap();
    let contact_evts = contact_events(&captured);
    assert_eq!(
        contact_evts.len(),
        1,
        "avatar-only repeat exchange must dispatch exactly one contact event, got: {contact_evts:?}"
    );
    match contact_evts[0] {
        VauchiEvent::ContactUpdated { changed_fields, .. } => {
            assert_eq!(
                changed_fields,
                &vec!["avatar".to_string()],
                "the avatar change must be named in changed_fields"
            );
        }
        other => panic!("expected ContactUpdated, got {other:?}"),
    }
}

/// A repeat exchange with an UNCHANGED card (pure rekey) → no contact
/// event: nothing on the contacts list changed, so no invalidation.
// @scenario: contact_exchange :: Repeat in-person exchange of the same pair
#[test]
fn repeat_exchange_with_unchanged_card_dispatches_no_contact_events() {
    let alice = create_vauchi_with_card("Alice", vec![(FieldType::Email, "work", "a@work.com")]);
    let bob = create_vauchi_with_card("Bob", vec![(FieldType::Email, "personal", "bob@v1.com")]);

    let bob_pk = *bob.identity().unwrap().signing_public_key();
    let bob_card = bob.own_card().unwrap().unwrap();

    let secret1 = SymmetricKey::generate();
    let (a_rat1, _) = setup_ratchets(&secret1);
    alice
        .save_exchanged_contact(
            &Contact::from_exchange(bob_pk, bob_card.clone(), secret1, 0),
            &a_rat1,
            true,
        )
        .unwrap();

    let secret2 = SymmetricKey::generate();
    let (a_rat2, _) = setup_ratchets(&secret2);
    let bob_at_alice_rekey = Contact::from_exchange(bob_pk, bob_card, secret2, 2);

    let events = capture_events(&alice);
    alice
        .save_exchanged_contact(&bob_at_alice_rekey, &a_rat2, true)
        .unwrap();

    let captured = events.lock().unwrap();
    let contact_evts = contact_events(&captured);
    assert_eq!(
        contact_evts.len(),
        0,
        "a pure rekey (unchanged card) must not invalidate the contacts list, got: {contact_evts:?}"
    );
}

fn stored_ratchet_bytes(vauchi: &Vauchi, contact_id: &str) -> Vec<u8> {
    let (ratchet, _) = vauchi
        .storage()
        .ratchets()
        .load_ratchet_state(contact_id)
        .unwrap()
        .expect("a stored ratchet");
    serde_json::to_vec(&ratchet.serialize()).unwrap()
}

/// A repeat exchange refreshes the card but keeps the channel the first
/// exchange established: an exchange never rekeys an existing contact
/// (vauchi/private#941, ship checklist SC-06). The Bluetooth, multi-stage
/// and QR completion paths all persist through `save_exchanged_contact`.
// @internal
#[test]
fn a_ble_exchange_never_rekeys_an_existing_contact() {
    let alice = create_vauchi_with_card("Alice", vec![(FieldType::Email, "work", "a@work.com")]);
    let bob = create_vauchi_with_card("Bob", vec![(FieldType::Email, "personal", "bob@v1.com")]);
    let bob_pk = *bob.identity().unwrap().signing_public_key();
    let bob_card = bob.own_card().unwrap().unwrap();
    let first_secret = SymmetricKey::generate();
    let (first_ratchet, _) = setup_ratchets(&first_secret);
    let first = Contact::from_exchange(bob_pk, bob_card.clone(), first_secret.clone(), 0);
    let bob_id = first.id().to_string();
    alice
        .save_exchanged_contact(&first, &first_ratchet, true)
        .unwrap();
    let ratchet_after_first = stored_ratchet_bytes(&alice, &bob_id);

    let second_secret = SymmetricKey::generate();
    let (second_ratchet, _) = setup_ratchets(&second_secret);
    let second = Contact::from_exchange(bob_pk, bob_card, second_secret, 2);
    alice
        .save_exchanged_contact(&second, &second_ratchet, true)
        .unwrap();

    let stored = alice.get_contact(&bob_id).unwrap().unwrap();
    assert_eq!(
        stored.shared_key().map(|k| *k.as_bytes()),
        Some(*first_secret.as_bytes())
    );
    assert_eq!(stored_ratchet_bytes(&alice, &bob_id), ratchet_after_first);
}
