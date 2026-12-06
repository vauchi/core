// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Every valid change reaches my other device whole, the largest of each
//! kind included, and a later change is not held behind a large one (bar
//! line G16 of vauchi/private#1486). Measured on Core `ce8581259` as the
//! items serialize today: a contact with the largest card 67,055 bytes, a
//! personal note of 1,000 U+0001 characters 6,138 (JSON writes each as a
//! six-byte escape, more than any character takes unescaped; 1,000
//! four-byte characters give 4,138), a registry of ten
//! devices 4,038; the ordered stream carries 3,860 bytes of payload in one
//! message, and a device publishes two 512-byte content records a fast
//! tick. The half of G16 that the block arrives before the large items is
//! slice 5b's to add with its carrier (decided on 2026-12-05).

#![cfg(all(feature = "network-http", feature = "testing"))]

use vauchi_core::api::sync::DeviceSyncOrchestrator;
use vauchi_core::card::MAX_CARD_SIZE_BYTES;
use vauchi_core::contact::Contact;
use vauchi_core::contact_card::{ContactCard, ContactField, FieldType};
use vauchi_core::crypto::SymmetricKey;
use vauchi_core::identity::MAX_DEVICES;
use vauchi_core::{Identity, Vauchi};
use vauchi_core_testkit::scenarios::duress_mode::worker::link_tablet;

use crate::common::avatars::max_size_avatar;
use crate::common::own_devices::{device_of, met_then_linked, rounds_to_carry, sync_both_until};

/// The largest card a contact can hold: the largest picture and full
/// fields, the last one cut so the card is exactly at the size limit.
fn the_largest_card() -> ContactCard {
    let mut card = ContactCard::new("Carol");
    card.set_avatar(max_size_avatar()).expect("picture");
    for n in 0.. {
        let field =
            |value: &str| ContactField::new(FieldType::Custom, &format!("{n:064}"), value, 0);
        card.add_field(field(&"v".repeat(1_000))).expect("field");
        if card.validate_size().is_ok() {
            continue;
        }
        let over = serde_json::to_vec(&card).expect("json").len() - MAX_CARD_SIZE_BYTES;
        let last = card.fields().last().expect("field").id().to_string();
        card.remove_field(&last).expect("removed");
        if let Some(left) = 1_000usize.checked_sub(over) {
            card.add_field(field(&"v".repeat(left))).expect("field");
        }
        break;
    }
    card
}

/// The phone lists `MAX_DEVICES` devices, as linking them would.
fn link_up_to_the_most_devices(phone: &Vauchi) {
    let identity = phone.identity().expect("identity");
    let mut registry = phone
        .storage()
        .device()
        .load_device_registry_if_own(identity)
        .expect("registry")
        .expect("the phone's registry");
    for number in 2..MAX_DEVICES as u32 {
        let device = device_of(phone, number);
        registry
            .add_device(
                device.device_info().to_registered(identity.master_seed()),
                identity.signing_keypair(),
            )
            .expect("listed");
    }
    DeviceSyncOrchestrator::persist_device_registry_change(phone.storage(), identity, &registry, 0)
        .expect("linked");
}

/// The character whose note serializes longest: the store takes it as
/// text, and JSON escapes it as `\u0001`.
const NOTE_CHAR: &str = "\u{1}";

// T16: the phone meets Carol, whose card is at the limit, writes the
// longest note on her, lists ten devices, then blocks her: the block is the
// last and smallest item. The phone is the control: it holds all of it.
// @scenario: sync_updates :: Large sync queue handling
#[test]
#[ignore = "private#1486: no own-device carrier yet, and items over one stream message are not cut; slice 5b carries them in parts"]
fn the_largest_valid_item_of_each_kind_reaches_the_tablet() {
    let mut alice = met_then_linked(link_tablet);
    let card = the_largest_card();
    let carol = Contact::from_exchange(
        *Identity::create("Carol", 0).signing_public_key(),
        card.clone(),
        SymmetricKey::generate(),
        0,
    );
    let id = carol.id().to_string();
    alice.phone.add_contact(carol).expect("Carol");
    let note = NOTE_CHAR.repeat(1_000);
    alice.phone.add_personal_note(&id, &note).expect("note");
    link_up_to_the_most_devices(&alice.phone);
    alice.phone.block_contact(&id).expect("block");

    let rounds = rounds_to_carry(&alice.phone, &alice.tablet);

    let whole_card = serde_json::to_vec(&card).expect("json");
    let shows = |device: &Vauchi| {
        let contact = device.get_contact(&id).expect("lookup");
        (
            contact
                .as_ref()
                .map(|c| serde_json::to_vec(c.card()).expect("json") == whole_card),
            contact.map(|c| c.is_blocked()),
            matches!(device.read_personal_note(&id), Ok(Some(held)) if held == note),
            device.list_devices().expect("devices").len(),
        )
    };
    let all = (Some(true), Some(true), true, MAX_DEVICES);
    let took = sync_both_until(
        &alice.relays,
        &mut alice.phone,
        &mut alice.tablet,
        rounds,
        |_, tablet| shows(tablet) == all,
    );
    assert_eq!(
        (shows(&alice.phone), shows(&alice.tablet)),
        (all, all),
        "within {rounds} rounds (took {took:?})"
    );
}
