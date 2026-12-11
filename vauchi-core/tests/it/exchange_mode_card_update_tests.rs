// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A card update reaches a contact whatever exchange made it
//! (vauchi/private#1572). In a build with the notice core a sync is a
//! cohort sync and nothing else, and a cohort writer addresses a contact
//! only through the device registry saved for it at the exchange. Each
//! test makes the contact by one mode, through the core session that mode
//! runs and the save the app calls when it completes; then Alice edits a
//! field, both sync through the mock relay, and Bob must hold the new
//! value. Hover is the control.

#![cfg(all(feature = "network-http", feature = "testing"))]

use vauchi_core::crypto::ratchet::DoubleRatchetState;
use vauchi_core::exchange::link_mode::{LinkExchangeBinding, serialize_link_card_payload};
use vauchi_core::exchange::multistage::confirmation::Holding;
use vauchi_core::exchange::multistage::session::MultiStageSession;
use vauchi_core::exchange::multistage::types::ProtocolState;
use vauchi_core::exchange::ratchet_bootstrap::bootstrap_exchange_ratchet;
use vauchi_core::exchange::reciprocity::Reciprocity;
use vauchi_core::exchange::{
    BleCardPayload, BleExchangeResult, BleHandshakeSession, X25519KeyPair,
};
use vauchi_core::{
    Contact, ContactField, ExchangeTransport, FieldType, ProximityConfidence, SymmetricKey, Vauchi,
};

use std::time::Duration;

use crate::common::relay_installs::{Install, Relays, sync};

const BEFORE: &str = "before@example.test";
const AFTER: &str = "after@example.test";

const LINK: LinkExchangeBinding = LinkExchangeBinding {
    nonce: [0x5a; 32],
    initiator_epk: [0x5b; 32],
    responder_epk: [0x5c; 32],
};

struct World {
    relays: Relays,
    _installs: [Install; 2],
    alice: Vauchi,
    bob: Vauchi,
}

/// Each side's id for the other after an exchange.
struct Met {
    bob_at_alice: String,
    alice_at_bob: String,
}

fn profile(relays: &Relays, install: &Install, name: &str) -> Vauchi {
    let mut profile = install.open(relays);
    profile.create_identity(name).unwrap();
    let field = ContactField::new(FieldType::Email, "work", BEFORE, 0);
    let field_id = field.id().to_string();
    profile.add_own_field(field).unwrap();
    profile.set_own_field_public(&field_id).unwrap();
    profile
}

fn world() -> World {
    let relays = Relays::start();
    let installs = [Install::new(), Install::new()];
    let alice = profile(&relays, &installs[0], "Alice");
    let bob = profile(&relays, &installs[1], "Bob");
    World {
        relays,
        _installs: installs,
        alice,
        bob,
    }
}

fn now(profile: &Vauchi) -> u64 {
    profile.clock().unix_seconds()
}

// Hover: the multi-stage session the app opens for a cohort exchange, and
// `save_exchanged_cohort_contact` with the registry the peer's payload
// carried (vauchi-app `multi_stage_exchange.rs`, `save_exchange_material`).

fn meet_by_hover(alice: &Vauchi, bob: &Vauchi) -> Met {
    let mut at_alice = alice
        .cohort_exchange_session(&alice.own_card().unwrap().unwrap())
        .unwrap();
    let mut at_bob = bob
        .cohort_exchange_session(&bob.own_card().unwrap().unwrap())
        .unwrap();
    show_and_scan_until_finalized(&mut at_alice, &mut at_bob);
    Met {
        bob_at_alice: save_hover(alice, &at_alice),
        alice_at_bob: save_hover(bob, &at_bob),
    }
}

fn show_and_scan_until_finalized(left: &mut MultiStageSession, right: &mut MultiStageSession) {
    for _ in 0..200 {
        for session in [&mut *left, &mut *right] {
            if session.peer_awaiting_statement().is_some() {
                session.state_holding(Holding::Nothing);
            }
        }
        let (shown_left, shown_right) = (left.get_display_qr(), right.get_display_qr());
        if let Some(qr) = shown_left {
            right.process_scanned_qr(&qr.data);
        }
        if let Some(qr) = shown_right {
            left.process_scanned_qr(&qr.data);
        }
        if left.get_state() == ProtocolState::Finalized
            && right.get_state() == ProtocolState::Finalized
        {
            return;
        }
    }
    panic!(
        "the Hover exchange did not finalize: {:?} and {:?}",
        left.get_state(),
        right.get_state()
    );
}

fn save_hover(profile: &Vauchi, session: &MultiStageSession) -> String {
    let own = *profile.identity().unwrap().signing_public_key();
    let peer = session.received_peer().expect("a finalized peer");
    let (ratchet, is_initiator) = session
        .build_exchange_ratchet(&own, &peer.identity_pk)
        .unwrap();
    let contact = Contact::from_exchange(
        peer.identity_pk,
        peer.card.clone(),
        SymmetricKey::from_bytes(session.get_transport_key().unwrap()),
        now(profile),
    );
    let registry = peer.registry.as_ref().expect("a Hover payload's registry");
    profile
        .save_exchanged_cohort_contact(&contact, &ratchet, is_initiator, registry, true)
        .unwrap();
    contact.id().to_string()
}

// Glance: the BLE handshake a Glance scan dials into, each side carrying
// the registry the app gets from `cohort_exchange_bootstrap`, and what the
// app saves when it completes (vauchi-app `ble_handshake.rs`,
// `persist_ble_exchanged_contact`). The one-sided QR before it only picks
// the peer to dial and binds its nonce; it saves nothing.

fn ble_card(profile: &Vauchi) -> BleCardPayload {
    let identity = profile.identity().unwrap();
    let card = profile.own_card().unwrap().unwrap();
    let fields = card
        .fields()
        .iter()
        .map(|field| (field.label().to_string(), field.value().to_string()))
        .collect();
    BleCardPayload::new(
        *identity.signing_public_key(),
        card.display_name().to_string(),
        *identity.exchange_keypair().public_key(),
        fields,
        None,
    )
}

/// The two completed sides of one Glance: Alice dials, Bob displays.
struct Glanced {
    dialer: BleHandshakeSession,
    at_alice: BleExchangeResult,
    displayer: BleHandshakeSession,
    at_bob: BleExchangeResult,
}

fn glance(alice: &Vauchi, bob: &Vauchi, with_registries: bool) -> Glanced {
    let at = now(alice);
    let mut dialer =
        BleHandshakeSession::new_initiator(alice.identity().unwrap(), ble_card(alice), at);
    let mut displayer =
        BleHandshakeSession::new_responder(bob.identity().unwrap(), ble_card(bob), at);
    if with_registries {
        let (registry, device_key) = alice.cohort_exchange_bootstrap().unwrap();
        dialer.carry_registry(&registry, device_key);
        let (registry, device_key) = bob.cohort_exchange_bootstrap().unwrap();
        displayer.carry_registry(&registry, device_key);
    }
    let offer = dialer.create_key_offer().unwrap();
    let (ack, displayer_card) = displayer.process_key_offer(&offer, at).unwrap();
    let (commitment, dialer_card) = dialer.process_key_ack(&ack, &displayer_card, at).unwrap();
    let reveal = displayer
        .process_committed_payload(&commitment, &dialer_card)
        .unwrap();
    let at_alice = dialer.complete_exchange(&reveal).unwrap();
    let at_bob = displayer.complete_exchange(&[]).unwrap();
    Glanced {
        dialer,
        at_alice,
        displayer,
        at_bob,
    }
}

fn meet_by_glance(alice: &Vauchi, bob: &Vauchi) -> Met {
    let met = glance(alice, bob, true);
    Met {
        bob_at_alice: save_ble(alice, &met.dialer, &met.at_alice),
        alice_at_bob: save_ble(bob, &met.displayer, &met.at_bob),
    }
}

/// A Glance as the app ran and saved it before vauchi/private#1572: no
/// registry carried, and the contact saved without one.
fn meet_by_glance_before_the_fix(alice: &Vauchi, bob: &Vauchi) -> Met {
    let met = glance(alice, bob, false);
    let save = |profile: &Vauchi, session, result| {
        let (contact, ratchet, is_initiator) = ble_contact(profile, session, result);
        profile
            .save_exchanged_contact(&contact, &ratchet, is_initiator)
            .unwrap();
        contact.id().to_string()
    };
    Met {
        bob_at_alice: save(alice, &met.dialer, &met.at_alice),
        alice_at_bob: save(bob, &met.displayer, &met.at_bob),
    }
}

fn save_ble(profile: &Vauchi, session: &BleHandshakeSession, result: &BleExchangeResult) -> String {
    let (contact, ratchet, is_initiator) = ble_contact(profile, session, result);
    let registry = result
        .remote_registry
        .as_ref()
        .expect("a Glance peer's registry");
    profile
        .save_exchanged_cohort_contact(&contact, &ratchet, is_initiator, registry, true)
        .unwrap();
    contact.id().to_string()
}

fn ble_contact(
    profile: &Vauchi,
    session: &BleHandshakeSession,
    result: &BleExchangeResult,
) -> (Contact, DoubleRatchetState, bool) {
    let identity = profile.identity().unwrap();
    let shared = session
        .session_key()
        .expect("a completed session's key")
        .clone();
    let peer = &result.remote_card;
    let (ratchet, is_initiator) = bootstrap_exchange_ratchet(
        &shared,
        identity.signing_public_key(),
        &peer.identity_key,
        Some(peer.exchange_key),
        Some(identity.exchange_keypair()),
    )
    .unwrap();
    let at = now(profile);
    let mut contact = Contact::from_exchange_full(
        peer.identity_key,
        peer.to_contact_card(at).unwrap(),
        shared,
        ProximityConfidence::Unknown,
        ExchangeTransport::Ble,
        at,
    );
    contact.set_reciprocity(Reciprocity::Pending);
    (contact, ratchet, is_initiator)
}

// Link: each side completes the other's signed card payload with
// `complete_link_exchange`, the save at the end of the relay handshake
// (`link_exchange.rs`).

fn link_payload(profile: &Vauchi, relay_url: &str) -> (Vec<u8>, X25519KeyPair) {
    let keys = X25519KeyPair::generate();
    let payload = serialize_link_card_payload(
        profile.identity().unwrap().signing_keypair(),
        keys.public_key(),
        relay_url,
        &profile.own_card().unwrap().unwrap(),
        &LINK,
    );
    (payload, keys)
}

fn meet_by_link(alice: &Vauchi, bob: &Vauchi, relay_url: &str) -> Met {
    let (from_alice, alice_keys) = link_payload(alice, relay_url);
    let (from_bob, bob_keys) = link_payload(bob, relay_url);
    Met {
        bob_at_alice: alice
            .complete_link_exchange(&from_bob, &alice_keys, &LINK)
            .unwrap(),
        alice_at_bob: bob
            .complete_link_exchange(&from_alice, &bob_keys, &LINK)
            .unwrap(),
    }
}

fn work_values(bob: &Vauchi, alice_at_bob: &str) -> Vec<String> {
    bob.get_contact(alice_at_bob)
        .unwrap()
        .expect("Bob holds Alice")
        .card()
        .fields()
        .iter()
        .filter(|field| field.label() == "work")
        .map(|field| field.value().to_string())
        .collect()
}

/// Alice edits her work address and syncs, the relay publishes her tick,
/// and Bob syncs the next minute. Bob must then hold the edit. The message
/// names how many of the other's devices each writer addresses, so a red
/// run says where the update stopped.
fn assert_alice_edit_reaches_bob(world: &mut World, met: &Met) {
    let World {
        relays, alice, bob, ..
    } = world;
    assert_edit_reaches(relays, alice, bob, &met.bob_at_alice, &met.alice_at_bob);
}

fn assert_bob_edit_reaches_alice(world: &mut World, met: &Met) {
    let World {
        relays, alice, bob, ..
    } = world;
    assert_edit_reaches(relays, bob, alice, &met.alice_at_bob, &met.bob_at_alice);
}

fn assert_edit_reaches(
    relays: &Relays,
    writer: &mut Vauchi,
    reader: &mut Vauchi,
    reader_at_writer: &str,
    writer_at_reader: &str,
) {
    assert_eq!(work_values(reader, writer_at_reader), [BEFORE]);
    let mut card = writer.own_card().unwrap().unwrap();
    let field_id = card
        .fields()
        .iter()
        .find(|field| field.label() == "work")
        .unwrap()
        .id()
        .to_string();
    card.update_field_value(&field_id, AFTER, now(writer))
        .unwrap();
    writer.update_own_card(&card).unwrap();
    let mark = relays.mark();
    let writer_outcome = sync(writer);
    relays.deliver_since(mark);
    let reader_outcome = sync(reader);
    assert_eq!(
        work_values(reader, writer_at_reader),
        [AFTER],
        "the writer addresses {} of the reader's devices, the reader {} of the writer's; \
         writer's sync: {writer_outcome:?}; reader's sync: {reader_outcome:?}",
        writer.notice_peer_devices(reader_at_writer).unwrap().len(),
        reader.notice_peer_devices(writer_at_reader).unwrap().len(),
    );
}

// @scenario: sync_updates :: Update propagates to online contacts
#[test]
fn a_contact_made_by_hover_receives_a_card_update() {
    let mut world = world();
    let met = meet_by_hover(&world.alice, &world.bob);
    assert_alice_edit_reaches_bob(&mut world, &met);
}

// @scenario: sync_updates :: Update propagates to online contacts
#[test]
fn a_contact_made_by_glance_receives_a_card_update() {
    let mut world = world();
    let met = meet_by_glance(&world.alice, &world.bob);
    assert_alice_edit_reaches_bob(&mut world, &met);
}

// @scenario: sync_updates :: Update propagates to online contacts
#[test]
#[ignore = "red on d1cf1aa10: a Link contact gets no device registry, so no cohort peer (vauchi/private#1572)"]
fn a_contact_made_by_link_receives_a_card_update() {
    let mut world = world();
    let relay_url = world.relays.application.url();
    let met = meet_by_link(&world.alice, &world.bob, &relay_url);
    assert_alice_edit_reaches_bob(&mut world, &met);
}

// @scenario: sync_updates :: Update propagates to online contacts
#[test]
fn a_contact_made_by_glance_and_met_again_by_hover_receives_a_card_update() {
    let mut world = world();
    let by_glance = meet_by_glance_before_the_fix(&world.alice, &world.bob);
    let by_hover = meet_by_hover(&world.alice, &world.bob);
    assert_eq!(by_hover.bob_at_alice, by_glance.bob_at_alice);
    assert_eq!(by_hover.alice_at_bob, by_glance.alice_at_bob);
    assert_alice_edit_reaches_bob(&mut world, &by_hover);
}

// A contact a Glance made before the registry was carried heals at the
// next Glance: the held contact gains the registry (vauchi/private#1572).
// @scenario: sync_updates :: Update propagates to online contacts
#[test]
fn a_contact_made_by_glance_before_the_fix_receives_updates_after_a_new_glance() {
    let mut world = world();
    let before = meet_by_glance_before_the_fix(&world.alice, &world.bob);
    assert!(
        world
            .alice
            .notice_peer_devices(&before.bob_at_alice)
            .unwrap()
            .is_empty(),
        "before the fix a Glance contact has no cohort peer"
    );

    let again = meet_by_glance(&world.alice, &world.bob);

    assert_eq!(again.bob_at_alice, before.bob_at_alice);
    assert_eq!(again.alice_at_bob, before.alice_at_bob);
    assert_alice_edit_reaches_bob(&mut world, &again);
}

// One side saved a Glance and the other did not (its save failed, or it
// left before completing); then they Glance again. Both phones should end
// with one key for each other and an edit should reach each way. What a
// repeat Glance does to such a state is vauchi/private#728's ground.
// @scenario: sync_updates :: Update propagates to online contacts
#[test]
#[ignore = "red on 045813da5: after a one-sided save a repeat Glance leaves the phones different keys and no edit arrives either way (vauchi/private#728)"]
fn a_repeat_glance_after_a_one_sided_save_leaves_both_phones_one_key() {
    let mut world = world();
    let first = glance(&world.alice, &world.bob, true);
    save_ble(&world.alice, &first.dialer, &first.at_alice);

    let again = meet_by_glance(&world.alice, &world.bob);

    let key = |profile: &Vauchi, id: &str| {
        profile
            .get_contact(id)
            .unwrap()
            .expect("held")
            .shared_key()
            .map(|key| *key.as_bytes())
    };
    assert_eq!(
        key(&world.alice, &again.bob_at_alice),
        key(&world.bob, &again.alice_at_bob),
        "Alice and Bob hold different keys for each other"
    );
    assert_alice_edit_reaches_bob(&mut world, &again);
    world.relays.clock.advance(Duration::from_secs(60));
    assert_bob_edit_reaches_alice(&mut world, &again);
}
