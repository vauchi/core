// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What a link exchange sends, with no group picked (the zero-argument
//! forms the CLI calls) and with one picked (vauchi/private#1602). Both
//! people hold a field toggled Nobody (also listed by Work), one toggled
//! Everyone, an untoggled one and one only Work lists.

#![cfg(feature = "network-http")]

use std::collections::BTreeSet;

use vauchi_core::Vauchi;
use vauchi_core::api::{LinkExchange, LinkExchangeProgress, VauchiBuilder, VauchiConfig};
use vauchi_core::contact_card::{ContactField, FieldType};

use crate::common::mock_relay::MockRelay;
use crate::common::request_limit::TestRequestLimit as _;
use crate::link_exchange_update_propagation_tests::deliver_all;

const NOBODY: &str = "nobody";
const EVERYONE: &str = "everyone";
const UNTOGGLED: &str = "untoggled";
const WORK_ONLY: &str = "work only";

/// A profile holding the four fields and a Work group, and Work's id.
fn dressed_at(mock: &MockRelay, name: &str) -> (Vauchi, tempfile::TempDir, String) {
    let dir = tempfile::tempdir().unwrap();
    let mut config = VauchiConfig::with_storage_path(dir.path().join("vauchi.db"))
        .with_relay_url(mock.url())
        .with_test_request_limit();
    config.ohttp.allow_direct = true;
    let mut vauchi = VauchiBuilder::new().config(config).build().unwrap();
    vauchi.create_identity(name).unwrap();
    let work = vauchi.create_group("Work").unwrap().id().to_owned();
    for label in [NOBODY, EVERYONE, UNTOGGLED, WORK_ONLY] {
        let field = ContactField::new(FieldType::Custom, label, &format!("{label} value"), 0);
        let id = field.id().to_owned();
        vauchi.add_own_field(field).unwrap();
        match label {
            NOBODY => vauchi.set_own_field_private(&id).unwrap(),
            EVERYONE => vauchi.set_own_field_public(&id).unwrap(),
            _ => {}
        }
        if [NOBODY, WORK_ONLY].contains(&label) {
            vauchi.set_group_field_visibility(&work, &id, true).unwrap();
        }
    }
    (vauchi, dir, work)
}

fn advance_until_done(users: [(&Vauchi, &mut LinkExchange); 2]) -> [LinkExchangeProgress; 2] {
    let [(a, ex_a), (b, ex_b)] = users;
    let mut progress = [LinkExchangeProgress::Waiting, LinkExchangeProgress::Waiting];
    for _ in 0..20 {
        progress = [
            a.advance_link_exchange(ex_a).unwrap(),
            b.advance_link_exchange(ex_b).unwrap(),
        ];
        if !progress.contains(&LinkExchangeProgress::Waiting) {
            break;
        }
    }
    progress
}

fn contact_id(of: &Vauchi) -> String {
    hex::encode(of.identity().unwrap().signing_public_key())
}

/// The labels `holder` stored for `of`.
fn stored(holder: &Vauchi, of: &Vauchi) -> BTreeSet<String> {
    holder
        .get_contact(&contact_id(of))
        .unwrap()
        .expect("the exchange saved the contact")
        .card()
        .fields()
        .iter()
        .map(|field| field.label().to_owned())
        .collect()
}

/// The names of the groups `holder` put `of` in.
fn groups_of(holder: &Vauchi, of: &Vauchi) -> Vec<String> {
    holder
        .get_groups_for_contact(&contact_id(of))
        .unwrap()
        .iter()
        .map(|group| group.name().to_owned())
        .collect()
}

fn labels(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

// @internal
#[test]
fn a_link_exchange_with_no_group_picked_sends_only_the_everyone_fields() {
    let mock = MockRelay::start();
    mock.enable_escrow_store();
    let (alice, _a, _) = dressed_at(&mock, "Alice");
    let (bob, _b, _) = dressed_at(&mock, "Bob");

    let (link, mut sharing) = alice.start_link_exchange().unwrap();
    let code = sharing.code().unwrap().as_str().to_owned();
    let mut accepting = bob.accept_link_exchange_with_code(&link, &code).unwrap();
    advance_until_done([(&alice, &mut sharing), (&bob, &mut accepting)]);

    assert_eq!(
        [stored(&bob, &alice), stored(&alice, &bob)],
        [labels(&[EVERYONE]), labels(&[EVERYONE])]
    );
}

// @internal
#[test]
fn a_link_exchange_with_work_picked_sends_work_fields_and_files_the_contact_in_work() {
    let mock = MockRelay::start();
    mock.enable_escrow_store();
    let (alice, _a, work) = dressed_at(&mock, "Alice");
    let (bob, _b, _) = dressed_at(&mock, "Bob");

    let (link, mut sharing) = alice.start_link_exchange_for(&[work]).unwrap();
    let code = sharing.code().unwrap().as_str().to_owned();
    let mut accepting = bob.accept_link_exchange_with_code(&link, &code).unwrap();
    let progress = advance_until_done([(&alice, &mut sharing), (&bob, &mut accepting)]);

    assert!(
        progress
            .iter()
            .all(|p| matches!(p, LinkExchangeProgress::Completed { .. })),
        "{progress:?}"
    );
    assert_eq!(
        (stored(&bob, &alice), stored(&alice, &bob)),
        (labels(&[WORK_ONLY]), labels(&[EVERYONE]))
    );
    assert_eq!(
        (groups_of(&alice, &bob), groups_of(&bob, &alice)),
        (vec!["Work".to_owned()], Vec::<String>::new())
    );
}

fn own_field_id(of: &Vauchi, label: &str) -> String {
    of.own_card()
        .unwrap()
        .unwrap()
        .fields()
        .iter()
        .find(|field| field.label() == label)
        .map(|field| field.id().to_owned())
        .unwrap()
}

/// Runs both sides' owed card updates and delivers them until neither
/// owes one, the ratchet initiator first.
fn sync_both(alice: &Vauchi, bob: &Vauchi) {
    let (alice_id, bob_id) = (contact_id(alice), contact_id(bob));
    for _ in 0..3 {
        alice.run_owed_repropagation().unwrap();
        deliver_all(alice, bob, &bob_id, &alice_id);
        bob.run_owed_repropagation().unwrap();
        deliver_all(bob, alice, &alice_id, &bob_id);
    }
}

/// A field hidden while the link waits for its peer is not sent: the
/// owner's choice when the card is signed counts, not the one when the
/// link was made (round-20 red team Codex F2 on the app).
// @internal
#[test]
fn a_field_hidden_while_the_link_waits_is_not_sent() {
    let mock = MockRelay::start();
    mock.enable_escrow_store();
    let (alice, _a, work) = dressed_at(&mock, "Alice");
    let (bob, _b, _) = dressed_at(&mock, "Bob");
    let (link, mut sharing) = alice.start_link_exchange_for(&[work]).unwrap();

    alice
        .set_own_field_private(&own_field_id(&alice, WORK_ONLY))
        .unwrap();
    let code = sharing.code().unwrap().as_str().to_owned();
    let mut accepting = bob.accept_link_exchange_with_code(&link, &code).unwrap();
    let progress = advance_until_done([(&alice, &mut sharing), (&bob, &mut accepting)]);

    assert!(
        progress
            .iter()
            .all(|p| matches!(p, LinkExchangeProgress::Completed { .. })),
        "{progress:?}"
    );
    assert_eq!(stored(&bob, &alice), labels(&[]));
}

/// A field a Link sent and the owner revokes before the first card update
/// leaves the peer's card with that update, as for the other modes, which
/// record what the exchange sent (round-20 review Codex F5).
// @internal
#[test]
fn a_field_a_link_sent_and_revoked_before_any_update_leaves_the_peer() {
    let mock = MockRelay::start();
    mock.enable_escrow_store();
    let (alice, _a, work) = dressed_at(&mock, "Alice");
    let (bob, _b, _) = dressed_at(&mock, "Bob");
    let (link, mut sharing) = alice
        .start_link_exchange_for(std::slice::from_ref(&work))
        .unwrap();
    let code = sharing.code().unwrap().as_str().to_owned();
    let mut accepting = bob.accept_link_exchange_with_code(&link, &code).unwrap();
    advance_until_done([(&alice, &mut sharing), (&bob, &mut accepting)]);
    let sent = stored(&bob, &alice);

    alice
        .set_group_field_visibility(&work, &own_field_id(&alice, WORK_ONLY), false)
        .unwrap();
    sync_both(&alice, &bob);

    assert_eq!(
        (sent, stored(&bob, &alice)),
        (labels(&[WORK_ONLY]), labels(&[EVERYONE]))
    );
}
