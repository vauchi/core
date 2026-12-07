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
use vauchi_core::notice::stream::{SyncPartAssembler, build_sync_item_part, sync_item_part_count};
use vauchi_core::sync::SyncItem;
use vauchi_core::{Identity, Vauchi};
use vauchi_core_testkit::scenarios::duress_mode::worker::link_tablet;

use crate::common::avatars::max_size_avatar;
use crate::common::own_devices::{
    Linked, device_of, met_then_linked, publish, rounds_to_carry, sync_both_until,
};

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

fn arrange_largest_items_then_block() -> (Linked, ContactCard, String, String) {
    let alice = met_then_linked(link_tablet);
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
    (alice, card, id, note)
}

// T16: the phone meets Carol, whose card is at the limit, writes the
// longest note on her, lists ten devices, then blocks her: the block is the
// last and smallest item. The phone is the control: it holds all of it.
// @scenario: sync_updates :: Large sync queue handling
#[test]
fn the_largest_valid_item_of_each_kind_reaches_the_tablet() {
    let (mut alice, card, id, note) = arrange_largest_items_then_block();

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

// T16 second half (G16): a small item (ContactBlocked) queued AFTER the
// 67 KiB contact, 6 KiB note, and 10-device registry overtakes them and lands
// at the tablet (parked for the absent contact) strictly before the large
// contact finishes transferring.
// @scenario: sync_updates :: Large sync queue handling
#[test]
fn a_block_queued_after_large_items_arrives_at_the_tablet_before_they_complete() {
    let (mut alice, _, id, _) = arrange_largest_items_then_block();

    // Two ticks are ample for the small prioritized ContactBlocked to travel
    // while the 19-part 67 KiB ContactAdded is still mid-transfer.
    for _ in 0..2 {
        publish(&alice.relays, &mut alice.phone);
        publish(&alice.relays, &mut alice.tablet);
    }

    let carol_already_arrived = alice.tablet.get_contact(&id).expect("lookup").is_some();
    let parked_blocks = alice
        .tablet
        .storage()
        .sync()
        .list_parked_items_for_contact(&id)
        .expect("parked")
        .into_iter()
        .filter(|entry| matches!(entry.item, SyncItem::ContactBlocked { .. }))
        .count();

    assert!(
        !carol_already_arrived,
        "67 KiB ContactAdded must not finish in 2 ticks"
    );
    assert_eq!(
        parked_blocks, 1,
        "ContactBlocked must overtake the large multi-part items and park at the tablet"
    );
}

// T16 group coverage (§0.6 / §3.8): a group with 100 member IDs exceeds one V2
// body and is carried whole in parts over the own-device stream.
// @scenario: sync_updates :: Large sync queue handling
#[test]
fn a_group_of_one_hundred_members_reaches_the_tablet_in_parts() {
    let mut alice = met_then_linked(link_tablet);
    let group = alice.phone.create_group("Hundred").expect("group");
    let group_id = group.id().to_string();
    let mut member_ids = Vec::with_capacity(100);
    for i in 0..100u16 {
        let member_id = format!("{i:064x}");
        alice
            .phone
            .add_contact_to_group(&group_id, &member_id)
            .expect("add member");
        member_ids.push(member_id);
    }

    let rounds = rounds_to_carry(&alice.phone, &alice.tablet).max(20);
    let took = sync_both_until(
        &alice.relays,
        &mut alice.phone,
        &mut alice.tablet,
        rounds,
        |_, tablet| {
            tablet
                .storage()
                .labels()
                .load_group(&group_id)
                .ok()
                .is_some_and(|g| g.contacts().len() == 100)
        },
    );
    let tablet_group = alice
        .tablet
        .storage()
        .labels()
        .load_group(&group_id)
        .expect("group must reach tablet");
    assert!(
        took.is_some(),
        "100-member group did not arrive in {rounds} rounds"
    );
    assert_eq!(tablet_group.name(), "Hundred");
    assert_eq!(tablet_group.contacts().len(), 100);
    for id in &member_ids {
        assert!(tablet_group.contains_contact(id), "missing member {id}");
    }
}

// T16 registry integrity (§3.8): tampering with a byte inside one part of a
// multi-part 10-device `DeviceRegistryChanged` item makes the reassembled
// registry fail signature verification at apply time.
// @internal
#[test]
fn a_tampered_part_of_a_ten_device_registry_fails_signature_verification() {
    let alice = met_then_linked(link_tablet);
    link_up_to_the_most_devices(&alice.phone);
    let identity = alice.phone.identity().expect("identity");
    let registry = alice
        .phone
        .storage()
        .device()
        .load_device_registry_if_own(identity)
        .expect("registry")
        .expect("phone registry");
    let item = SyncItem::DeviceRegistryChanged {
        registry_json: registry.to_json(),
        version: registry.version(),
    };
    let mut json = serde_json::to_vec(&item).expect("serialize");
    let part_count = sync_item_part_count(json.len()).expect("part count");
    assert!(part_count >= 2, "10-device registry must span >= 2 parts");

    // Flip a signed field (`revoked: false -> true`) inside a non-zero part
    // (after `SYNC_PART_CHUNK_BYTES`? Actually tamper part 1's wire bytes directly)
    // so JSON stays valid while the signed registry content is altered.
    let needle = b"\\\"revoked\\\":false";
    let pos = json
        .windows(needle.len())
        .rposition(|w| w == needle)
        .expect("revoked field in serialized registry");
    json.splice(
        pos..pos + needle.len(),
        b"\\\"revoked\\\":true".iter().copied(),
    );

    let mut assembler = SyncPartAssembler::default();
    let mut reassembled = None;
    for idx in 0..part_count {
        let part = build_sync_item_part([0xAA; 16], 1, &json, idx).expect("part");
        let wire = part.encode().expect("encode");
        let decoded_part =
            vauchi_core::notice::stream::SyncItemPart::decode(&wire).expect("decode");
        if let Some(done) = assembler.insert_part(decoded_part, 1_000) {
            reassembled = Some(done);
        }
    }
    let decoded = reassembled.expect("reassembled tampered registry");
    let tampered: SyncItem = serde_json::from_slice(&decoded.payload_json).expect("valid JSON");

    let before_count = alice.tablet.list_devices().expect("before").len();
    let applied = alice
        .tablet
        .apply_sync_items(vec![tampered])
        .expect("domain rejection does not error batch");
    let after_count = alice.tablet.list_devices().expect("after").len();

    assert_eq!(applied, 0, "tampered 10-device registry must be rejected");
    assert_eq!(before_count, 2);
    assert_eq!(after_count, 2);
}

// Slice 5b (§0.6 / §3.8): a picture inside a sync item travels as raw bytes on
// the own-device stream (not as a JSON number list), so an 8 KiB full picture
// costs 3 bodies (~18 content records) instead of ~8–9 bodies, and duress cover
// matches the compact wire length.
// @scenario: sync_updates :: Large sync queue handling
#[test]
fn a_full_picture_contact_encodes_avatar_as_raw_bytes_in_three_parts() {
    // Build a valid ContactCard holding an exact 8,192-byte WebP avatar
    // (as received from a peer with a complex photo; `set_avatar` re-encodes
    // the synthetic JUNK chunk away).
    let base = ContactCard::new("Carol");
    let mut val = serde_json::to_value(&base).expect("card value");
    let full_webp = max_size_avatar();
    assert_eq!(full_webp.len(), 8_192);
    val["avatar"] = serde_json::to_value(&full_webp).expect("avatar array");
    let card: ContactCard = serde_json::from_value(val).expect("card with 8 KiB avatar");
    card.validate_size().expect("valid 8 KiB avatar card");
    assert_eq!(card.avatar().expect("avatar").len(), 8_192);

    let carol = Contact::from_exchange(
        *Identity::create("Carol", 0).signing_public_key(),
        card.clone(),
        SymmetricKey::generate(),
        0,
    );
    let item = SyncItem::ContactAdded {
        contact_data: vauchi_core::sync::ContactSyncData::from_contact(&carol)
            .expect("contact sync data"),
        timestamp: 1_000,
    };

    let plain_json_len = serde_json::to_vec(&item).expect("plain json").len();
    let wire = item.encode_for_stream().expect("encode for stream");
    let parts = sync_item_part_count(wire.len()).expect("parts");
    assert!(
        plain_json_len > 18_000,
        "sanity: JSON number array expands 8 KiB picture ({plain_json_len} B)"
    );
    assert_eq!(
        parts,
        3,
        "an 8 KiB picture must fit in 3 stream parts when carried as raw bytes (got {} bytes = {} parts)",
        wire.len(),
        parts
    );

    let decoded = SyncItem::decode_from_stream(&wire).expect("decode from stream");
    assert_eq!(
        decoded, item,
        "raw-bytes avatar codec must round-trip exact SyncItem"
    );

    let cover = SyncItem::cover_of(&item, |buf| buf.fill(0xA5)).expect("cover");
    let cover_wire = cover.encode_for_stream().expect("encode cover");
    assert_eq!(
        cover_wire.len(),
        wire.len(),
        "duress cover wire length must match compact raw-bytes avatar wire length"
    );

    // Malformed / oversized / non-WebP avatar frames must fail closed.
    assert!(SyncItem::decode_from_stream(&[0x01, 0, 0]).is_err());
    let mut bad_avatar = vec![0x01];
    bad_avatar.extend_from_slice(&4u32.to_be_bytes());
    bad_avatar.extend_from_slice(b"NOPE");
    bad_avatar.extend_from_slice(b"{}");
    assert!(SyncItem::decode_from_stream(&bad_avatar).is_err());
}
