// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What a link exchange sends when its caller picked no group: the
//! zero-argument forms the CLI calls (vauchi/private#1602). Both people
//! hold a field toggled Nobody (also listed by Work), one toggled Everyone,
//! an untoggled one and one only Work lists.

#![cfg(feature = "network-http")]

use std::collections::BTreeSet;

use vauchi_core::Vauchi;
use vauchi_core::api::{LinkExchange, LinkExchangeProgress, VauchiBuilder, VauchiConfig};
use vauchi_core::contact_card::{ContactField, FieldType};

use crate::common::mock_relay::MockRelay;
use crate::common::request_limit::TestRequestLimit as _;

const NOBODY: &str = "nobody";
const EVERYONE: &str = "everyone";
const UNTOGGLED: &str = "untoggled";
const WORK_ONLY: &str = "work only";

fn dressed_at(mock: &MockRelay, name: &str) -> (Vauchi, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let mut config = VauchiConfig::with_storage_path(dir.path().join("vauchi.db"))
        .with_relay_url(mock.url())
        .with_test_request_limit();
    config.ohttp.allow_direct = true;
    let mut vauchi = VauchiBuilder::new().config(config).build().unwrap();
    vauchi.create_identity(name).unwrap();
    let mut card = vauchi.own_card().unwrap().unwrap();
    let mut ids = Vec::new();
    for label in [NOBODY, EVERYONE, UNTOGGLED, WORK_ONLY] {
        let field = ContactField::new(FieldType::Custom, label, &format!("{label} value"), 0);
        ids.push(field.id().to_owned());
        card.add_field(field).unwrap();
    }
    card.field_visibility_mut().set_nobody(&ids[0]);
    card.field_visibility_mut().set_everyone(&ids[1]);
    vauchi.update_own_card(&card).unwrap();
    let work = vauchi.create_group("Work").unwrap().id().to_owned();
    vauchi
        .set_group_field_visibility(&work, &ids[0], true)
        .unwrap();
    vauchi
        .set_group_field_visibility(&work, &ids[3], true)
        .unwrap();
    (vauchi, dir)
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

/// The labels `holder` stored for `of`.
fn stored(holder: &Vauchi, of: &Vauchi) -> BTreeSet<String> {
    let id = hex::encode(of.identity().unwrap().signing_public_key());
    holder
        .get_contact(&id)
        .unwrap()
        .expect("the exchange saved the contact")
        .card()
        .fields()
        .iter()
        .map(|field| field.label().to_owned())
        .collect()
}

// @internal
#[test]
fn a_link_exchange_with_no_group_picked_sends_only_the_everyone_fields() {
    let mock = MockRelay::start();
    mock.enable_escrow_store();
    let (alice, _a) = dressed_at(&mock, "Alice");
    let (bob, _b) = dressed_at(&mock, "Bob");

    let (link, mut sharing) = alice.start_link_exchange().unwrap();
    let code = sharing.code().unwrap().as_str().to_owned();
    let mut accepting = bob.accept_link_exchange_with_code(&link, &code).unwrap();
    advance_until_done([(&alice, &mut sharing), (&bob, &mut accepting)]);

    let everyone_only = BTreeSet::from([EVERYONE.to_owned()]);
    assert_eq!(
        [stored(&bob, &alice), stored(&alice, &bob)],
        [everyone_only.clone(), everyone_only]
    );
}
