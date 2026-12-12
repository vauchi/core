// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The link-mode exchange domain API (private#670) against the in-process
//! relay's real escrow gate store: Alice shares, Bob accepts, both advance
//! until each holds the other.

#![cfg(feature = "network-http")]

use vauchi_core::api::VauchiConfig;
use vauchi_core::api::{LinkExchange, LinkExchangeProgress, VauchiBuilder};

use crate::common::mock_relay::MockRelay;
use crate::common::request_limit::TestRequestLimit as _;

fn user_at(mock: &MockRelay, name: &str) -> (vauchi_core::Vauchi, tempfile::TempDir) {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut config = VauchiConfig::with_storage_path(dir.path().join("vauchi.db"))
        .with_relay_url(mock.url())
        .with_test_request_limit();
    config.ohttp.allow_direct = true;
    let mut vauchi = VauchiBuilder::new().config(config).build().expect("build");
    vauchi.create_identity(name).expect("identity");
    (vauchi, dir)
}

fn advance_until_done(
    users: [(&vauchi_core::Vauchi, &mut LinkExchange); 2],
) -> [LinkExchangeProgress; 2] {
    let [(a, ex_a), (b, ex_b)] = users;
    let mut progress = [LinkExchangeProgress::Waiting, LinkExchangeProgress::Waiting];
    for _ in 0..20 {
        progress = [
            a.advance_link_exchange(ex_a).expect("advance initiator"),
            b.advance_link_exchange(ex_b).expect("advance responder"),
        ];
        if !progress.contains(&LinkExchangeProgress::Waiting) {
            break;
        }
    }
    progress
}

fn shown_code(exchange: &LinkExchange) -> String {
    exchange
        .code()
        .expect("the sender has a code")
        .as_str()
        .to_string()
}

fn a_wrong_code(right: &str) -> &'static str {
    if right == "000000" {
        "000001"
    } else {
        "000000"
    }
}

fn contact_id(vauchi: &vauchi_core::Vauchi) -> String {
    hex::encode(vauchi.identity().unwrap().signing_public_key())
}

// @scenario: contact_exchange :: two users exchange over a link without the app screens
// @internal
#[test]
fn a_shared_link_accepted_by_the_peer_completes_on_both_sides() {
    let mock = MockRelay::start();
    mock.enable_escrow_store();
    let (alice, _a) = user_at(&mock, "Alice");
    let (bob, _b) = user_at(&mock, "Bob");

    let (link, mut alice_exchange) = alice.start_link_exchange().expect("share");
    let code = shown_code(&alice_exchange);
    let mut bob_exchange = bob
        .accept_link_exchange_with_code(&link, &code)
        .expect("accept");
    let progress = advance_until_done([(&alice, &mut alice_exchange), (&bob, &mut bob_exchange)]);

    assert_eq!(
        progress,
        [
            LinkExchangeProgress::Completed {
                contact_id: contact_id(&bob),
                already_held: false,
            },
            LinkExchangeProgress::Completed {
                contact_id: contact_id(&alice),
                already_held: false,
            },
        ]
    );
    assert!(alice.get_contact(&contact_id(&bob)).unwrap().is_some());
    assert!(bob.get_contact(&contact_id(&alice)).unwrap().is_some());
}

fn exchange_over_a_link(
    sharer: &vauchi_core::Vauchi,
    accepter: &vauchi_core::Vauchi,
) -> [LinkExchangeProgress; 2] {
    let (link, mut shared) = sharer.start_link_exchange().expect("share");
    let code = shown_code(&shared);
    let mut accepted = accepter
        .accept_link_exchange_with_code(&link, &code)
        .expect("accept");
    advance_until_done([(sharer, &mut shared), (accepter, &mut accepted)])
}

fn key_held(holder: &vauchi_core::Vauchi, of: &vauchi_core::Vauchi) -> Option<[u8; 32]> {
    holder
        .get_contact(&contact_id(of))
        .unwrap()
        .and_then(|contact| contact.shared_key().map(|key| *key.as_bytes()))
}

// Over Link only the phone that still holds the contact is told
// (owner, 2026-11-19, vauchi/private#1285). The phone that lost it saves
// a contact under a key the holder does not take: the known limit.
// @internal
#[test]
fn a_repeat_link_exchange_tells_the_holder_and_leaves_what_it_holds() {
    let mock = MockRelay::start();
    mock.enable_escrow_store();
    let (alice, _a) = user_at(&mock, "Alice");
    let (bob, _b) = user_at(&mock, "Bob");
    exchange_over_a_link(&alice, &bob);
    let first_key = key_held(&alice, &bob);
    assert!(bob.remove_contact(&contact_id(&alice)).unwrap());

    let progress = exchange_over_a_link(&alice, &bob);

    assert_eq!(
        progress,
        [
            LinkExchangeProgress::Completed {
                contact_id: contact_id(&bob),
                already_held: true,
            },
            LinkExchangeProgress::Completed {
                contact_id: contact_id(&alice),
                already_held: false,
            },
        ]
    );
    assert_eq!(key_held(&alice, &bob), first_key);
    assert_ne!(key_held(&bob, &alice), first_key);
    assert!(key_held(&bob, &alice).is_some());
}

// Whoever holds only the link gets no contact and no card, on either side, and
// the slot is spent, so a second guess has to come from a new link (#727, SC-74).
// @claim: S9
// @internal
#[test]
fn a_wrong_code_makes_no_contact_on_either_side_and_uses_up_the_link() {
    let mock = MockRelay::start();
    mock.enable_escrow_store();
    let (alice, _a) = user_at(&mock, "Alice");
    let (mallory, _m) = user_at(&mock, "Mallory");
    let (bob, _b) = user_at(&mock, "Bob");
    let (link, mut alice_exchange) = alice.start_link_exchange().expect("share");
    let code = shown_code(&alice_exchange);
    let mut mallory_exchange = mallory
        .accept_link_exchange_with_code(&link, a_wrong_code(&code))
        .expect("accept");

    let progress = advance_until_done([
        (&alice, &mut alice_exchange),
        (&mallory, &mut mallory_exchange),
    ]);

    assert_eq!(
        progress,
        [LinkExchangeProgress::Waiting, LinkExchangeProgress::Waiting]
    );
    assert!(alice.list_contacts().unwrap().is_empty());
    assert!(mallory.list_contacts().unwrap().is_empty());

    let mut bob_exchange = bob
        .accept_link_exchange_with_code(&link, &code)
        .expect("accept");
    assert_eq!(
        bob.advance_link_exchange(&mut bob_exchange)
            .expect("advance"),
        LinkExchangeProgress::Failed {
            reason: "link_already_used".to_string()
        }
    );
    assert!(bob.list_contacts().unwrap().is_empty());
}

// @internal
#[test]
fn only_the_sender_of_a_link_has_a_code_to_show() {
    let mock = MockRelay::start();
    let (alice, _a) = user_at(&mock, "Alice");
    let (bob, _b) = user_at(&mock, "Bob");
    let (link, sharing) = alice.start_link_exchange().expect("share");

    let accepting = bob
        .accept_link_exchange_with_code(&link, &shown_code(&sharing))
        .expect("accept");

    assert!(accepting.code().is_none());
}

// CC-14: the typed code is untrusted input, refused before anything reaches
// the relay.
// @internal
#[test]
fn accepting_with_anything_but_six_digits_is_refused() {
    let mock = MockRelay::start();
    let (alice, _a) = user_at(&mock, "Alice");
    let (bob, _b) = user_at(&mock, "Bob");
    let (link, _sharing) = alice.start_link_exchange().expect("share");

    for typed in ["", "12345", "1234567", "abcdef", "١٢٣٤٥٦", "12 34 56"] {
        assert!(
            bob.accept_link_exchange_with_code(&link, typed).is_err(),
            "{typed:?}"
        );
    }
}

// @internal
#[test]
fn a_shared_link_is_an_https_exchange_link() {
    let mock = MockRelay::start();
    let (alice, _a) = user_at(&mock, "Alice");

    let (link, _exchange) = alice.start_link_exchange().expect("share");

    assert!(
        vauchi_core::exchange::link_mode::parse_link_url(&link).is_some(),
        "{link}"
    );
    assert!(link.starts_with("https://vauchi.app/x#"), "{link}");
}

// CC-14: the link is untrusted input.
// @internal
#[test]
fn accepting_anything_but_an_exchange_link_is_refused() {
    let mock = MockRelay::start();
    let (bob, _b) = user_at(&mock, "Bob");

    for junk in [
        "",
        "hello",
        "https://example.com/x#pk=a&n=b",
        "https://vauchi.app/x#",
    ] {
        assert!(
            bob.accept_link_exchange_with_code(junk, "123456").is_err(),
            "{junk:?}"
        );
    }
}

// @internal
#[test]
fn accepting_your_own_link_never_completes_an_exchange_with_yourself() {
    let mock = MockRelay::start();
    mock.enable_escrow_store();
    let (alice, _a) = user_at(&mock, "Alice");
    let (link, mut sharing) = alice.start_link_exchange().expect("share");
    let code = shown_code(&sharing);
    let mut accepting = alice
        .accept_link_exchange_with_code(&link, &code)
        .expect("accept");

    let progress = advance_until_done([(&alice, &mut sharing), (&alice, &mut accepting)]);

    assert!(
        !progress
            .iter()
            .any(|p| matches!(p, LinkExchangeProgress::Completed { .. })),
        "{progress:?}"
    );
    assert!(alice.get_contact(&contact_id(&alice)).unwrap().is_none());
}

// A link is good for one attempt; a second opener is told it was used instead
// of waiting out the deadline (#942).
// @claim: S9
// @internal
#[test]
fn a_second_person_opening_a_used_link_is_told_it_was_used() {
    let mock = MockRelay::start();
    mock.enable_escrow_store();
    let (alice, _a) = user_at(&mock, "Alice");
    let (bob, _b) = user_at(&mock, "Bob");
    let (carol, _c) = user_at(&mock, "Carol");
    let (link, mut alice_exchange) = alice.start_link_exchange().expect("share");
    let code = shown_code(&alice_exchange);
    let mut bob_exchange = bob
        .accept_link_exchange_with_code(&link, &code)
        .expect("bob accepts");
    advance_until_done([(&alice, &mut alice_exchange), (&bob, &mut bob_exchange)]);

    let mut carol_exchange = carol
        .accept_link_exchange_with_code(&link, &code)
        .expect("carol accepts");
    let progress = carol
        .advance_link_exchange(&mut carol_exchange)
        .expect("advance");

    assert_eq!(
        progress,
        LinkExchangeProgress::Failed {
            reason: "link_already_used".to_string()
        }
    );
    assert!(carol.list_contacts().unwrap().is_empty());
    assert!(alice.get_contact(&contact_id(&carol)).unwrap().is_none());
}

// AppEngine holds a consented, parsed link rather than its text.
// @internal
#[test]
fn a_parsed_link_accepted_by_the_peer_completes_on_both_sides() {
    let mock = MockRelay::start();
    mock.enable_escrow_store();
    let (alice, _a) = user_at(&mock, "Alice");
    let (bob, _b) = user_at(&mock, "Bob");
    let (link, mut alice_exchange) = alice.start_link_exchange().expect("share");
    let payload = vauchi_core::exchange::link_mode::parse_exchange_deep_link(&link).expect("parse");
    let code = alice_exchange.code().expect("the sender's code").clone();

    let mut bob_exchange = bob
        .accept_link_exchange_payload(&payload, &code)
        .expect("accept");
    let progress = advance_until_done([(&alice, &mut alice_exchange), (&bob, &mut bob_exchange)]);

    assert!(
        progress
            .iter()
            .all(|p| matches!(p, LinkExchangeProgress::Completed { .. })),
        "{progress:?}"
    );
    assert!(!alice_exchange.is_live() && !bob_exchange.is_live());
}

// The share screen shows "waiting" until the peer's card is being retrieved.
// @internal
#[test]
fn a_fresh_exchange_is_live_and_not_yet_retrieving() {
    let mock = MockRelay::start();
    let (alice, _a) = user_at(&mock, "Alice");

    let (_link, exchange) = alice.start_link_exchange().expect("share");

    assert!(exchange.is_live());
    assert!(!exchange.is_retrieving());
}

// @internal
#[test]
fn an_unrelated_event_leaves_the_exchange_waiting() {
    let mock = MockRelay::start();
    let (alice, _a) = user_at(&mock, "Alice");
    let (_link, mut exchange) = alice.start_link_exchange().expect("share");

    let progress = alice
        .feed_link_exchange_event(
            &mut exchange,
            vauchi_core::Event::RelayEscrowReady {
                gate_hash: vec![0; 32],
            },
        )
        .expect("feed");

    assert_eq!(progress, LinkExchangeProgress::Waiting);
    assert!(exchange.is_live());
}

/// Alice's own card cannot be deposited: she fails saying why, before Bob
/// could take a card he would refuse, and neither holds the other.
fn assert_alice_fails_alone(alice: &vauchi_core::Vauchi, bob: &vauchi_core::Vauchi, reason: &str) {
    let [at_alice, at_bob] = exchange_over_a_link(alice, bob);

    assert_eq!(
        at_alice,
        LinkExchangeProgress::Failed {
            reason: reason.to_owned()
        }
    );
    assert!(
        !matches!(at_bob, LinkExchangeProgress::Completed { .. }),
        "{at_bob:?}"
    );
    assert_eq!(key_held(alice, bob), None);
    assert_eq!(key_held(bob, alice), None);
}

// A sender checks its card as its peer will (as Glance does, 6329986d2): a
// registry listing a sibling without a device key is one the peer refuses
// (vauchi/private#1572).
// @internal
#[test]
fn a_sender_whose_registry_its_peer_would_refuse_fails_before_depositing() {
    let mock = MockRelay::start();
    mock.enable_escrow_store();
    let (alice, _a) = user_at(&mock, "Alice");
    let (bob, _b) = user_at(&mock, "Bob");
    let identity = alice.identity().unwrap();
    let sibling = crate::common::own_devices::device_of(&alice, 1)
        .initial_device_registry()
        .all_devices()[0]
        .clone();
    let store = alice.storage().device();
    let mut registry = store.own_device_registry(identity).unwrap();
    registry
        .add_device(sibling, identity.signing_keypair())
        .unwrap();
    store.save_device_registry(&registry).unwrap();

    assert_alice_fails_alone(&alice, &bob, "card_refused");
}

// A device that has not finished its first sync has no registry to carry; it
// is told so, not that someone cancelled (vauchi/private#1572).
// @internal
#[test]
fn a_device_before_its_first_sync_is_told_so_and_not_cancelled() {
    let mock = MockRelay::start();
    mock.enable_escrow_store();
    let (alice, _a) = user_at(&mock, "Alice");
    let (bob, _b) = user_at(&mock, "Bob");
    let identity = alice.identity().unwrap();
    let store = alice.storage().device();
    let held = store.own_device_registry(identity).unwrap();
    let key = store.load_or_create_device_signing_key(identity).unwrap();
    let mut pending = vauchi_core::identity::DeviceRegistry::new(
        identity
            .device_info()
            .to_registered(identity.master_seed())
            .with_signing_key(*key.public_key().as_bytes())
            .with_pending(true),
        identity.signing_keypair(),
    );
    pending.lift_version_to(held.version() + 1, identity.signing_keypair());
    store.save_device_registry(&pending).unwrap();

    assert_alice_fails_alone(&alice, &bob, "card_unsigned");
}

// A card this device cannot sign for another reason than its first sync (a
// saved device list it cannot use, a storage or key failure) is not
// reported as one: telling the person to sync would send them to the wrong
// fix (vauchi/private#1585).
// @internal
#[test]
fn a_sender_whose_device_list_cannot_be_used_is_not_told_to_sync() {
    let mock = MockRelay::start();
    mock.enable_escrow_store();
    let (alice, _a) = user_at(&mock, "Alice");
    let (bob, _b) = user_at(&mock, "Bob");
    let another = vauchi_core::identity::Identity::create("Mallory", 0);
    alice
        .storage()
        .device()
        .save_device_registry(&another.initial_device_registry())
        .unwrap();

    assert_alice_fails_alone(&alice, &bob, "card_failed");
}

// A card whose sealed deposit the relay would refuse fails at the sender,
// saying why (vauchi/private#1572).
// @internal
#[test]
fn a_card_too_large_to_deposit_fails_at_the_sender() {
    let mock = MockRelay::start();
    mock.enable_escrow_store();
    let (alice, _a) = user_at(&mock, "Alice");
    let (bob, _b) = user_at(&mock, "Bob");
    // A card from before the size check (vauchi/private#1589): no edit
    // makes one this large now. Toggled Everyone: a link started with no
    // group picked sends only those (vauchi/private#1602).
    let mut card = alice.own_card().unwrap().unwrap();
    for n in 0..70 {
        let field = vauchi_core::ContactField::new(
            vauchi_core::FieldType::Custom,
            &format!("note {n}"),
            &"v".repeat(1000),
            0,
        );
        card.field_visibility_mut().set_everyone(field.id());
        card.add_field(field).unwrap();
    }
    alice
        .storage()
        .own_card()
        .save_past_size_limit(&card)
        .unwrap();

    assert_alice_fails_alone(&alice, &bob, "card_too_large");
}
