// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The exchange and the card updates read one rule (vauchi/private#1602,
//! #1604). An update reaches a contact through `field_visible_to_contact`
//! (the cohort runtime's per-contact card), read here through its public
//! reader `get_effective_field_visibility`; the exchange shares what Core's
//! QR, Cable and Bluetooth constructors build for the groups picked.

use std::collections::{HashMap, HashSet};

use proptest::prelude::*;
use vauchi_core::contact_card::{ContactField, FieldType};
use vauchi_core::exchange::UsbRole;
use vauchi_core::{Contact, ContactCard, SymmetricKey, Vauchi};

/// A field's toggle on the owner's card.
#[derive(Debug, Clone, Copy)]
enum Toggle {
    Everyone,
    Nobody,
    Unset,
}

fn toggle() -> impl Strategy<Value = Toggle> {
    prop_oneof![
        Just(Toggle::Everyone),
        Just(Toggle::Nobody),
        Just(Toggle::Unset)
    ]
}

/// Alice with one field per toggle, `group_fields[g]` naming the fields
/// group `g` lists, and one exchanged contact in the groups `member_of`.
/// Returns the profile, the field ids, the group ids and the contact id.
fn alice(
    toggles: &[Toggle],
    group_fields: &[Vec<usize>],
    member_of: &[usize],
) -> (Vauchi, Vec<String>, Vec<String>, String) {
    let mut vauchi = Vauchi::in_memory().unwrap();
    vauchi.create_identity("Alice").unwrap();
    let mut card = vauchi.own_card().unwrap().unwrap();
    let mut field_ids = Vec::new();
    for (i, toggle) in toggles.iter().enumerate() {
        let field = ContactField::new(FieldType::Custom, &format!("f{i}"), "value", 0);
        let id = field.id().to_owned();
        card.add_field(field).unwrap();
        match toggle {
            Toggle::Everyone => card.field_visibility_mut().set_everyone(&id),
            Toggle::Nobody => card.field_visibility_mut().set_nobody(&id),
            Toggle::Unset => {}
        }
        field_ids.push(id);
    }
    vauchi.update_own_card(&card).unwrap();
    let group_ids: Vec<String> = group_fields
        .iter()
        .enumerate()
        .map(|(g, fields)| {
            let id = vauchi
                .create_group(&format!("G{g}"))
                .unwrap()
                .id()
                .to_owned();
            for &f in fields {
                vauchi
                    .set_group_field_visibility(&id, &field_ids[f], true)
                    .unwrap();
            }
            id
        })
        .collect();
    let contact = Contact::from_exchange(
        [7; 32],
        ContactCard::new("Bob"),
        SymmetricKey::generate(),
        0,
    );
    let contact_id = contact.id().to_owned();
    vauchi.add_contact(contact).unwrap();
    for &g in member_of {
        vauchi
            .add_contact_to_group(&group_ids[g], &contact_id)
            .unwrap();
    }
    (vauchi, field_ids, group_ids, contact_id)
}

fn updated(vauchi: &Vauchi, contact_id: &str, field_ids: &[String]) -> HashSet<String> {
    field_ids
        .iter()
        .filter(|id| {
            vauchi
                .get_effective_field_visibility(contact_id, id)
                .unwrap()
        })
        .cloned()
        .collect()
}

/// The field ids an exchange with `group_ids` picked sends, read from what
/// Core's constructors build: the QR and Cable sessions' cards and the
/// Bluetooth payload's fields, which must agree.
fn exchanged(vauchi: &Vauchi, group_ids: &[String]) -> HashSet<String> {
    let own = vauchi.own_card().unwrap().unwrap();
    let id_of: HashMap<&str, &str> = own
        .fields()
        .iter()
        .map(|field| (field.label(), field.id()))
        .collect();
    let ids = |card: &ContactCard| -> HashSet<String> {
        card.fields()
            .iter()
            .map(|field| field.id().to_owned())
            .collect()
    };
    let qr = ids(vauchi.qr_exchange_session(group_ids).unwrap().our_card());
    let cable = ids(vauchi
        .usb_exchange_session(group_ids, UsbRole::Initiator)
        .unwrap()
        .our_card());
    let bluetooth: HashSet<String> = vauchi
        .ble_card_payload(group_ids, None)
        .unwrap()
        .fields
        .iter()
        .map(|(label, _)| id_of[label.as_str()].to_owned())
        .collect();
    assert_eq!(
        (&cable, &bluetooth),
        (&qr, &qr),
        "the constructors disagree"
    );
    qr
}

/// The card of #1604: a field toggled Nobody that Work lists, a field
/// toggled Everyone, an untoggled one and one only Work lists; Bob is in
/// Work.
// @internal
#[test]
fn an_update_to_a_group_member_leaves_out_the_field_toggled_nobody() {
    let (vauchi, field_ids, _, bob) = alice(
        &[
            Toggle::Nobody,
            Toggle::Everyone,
            Toggle::Unset,
            Toggle::Unset,
        ],
        &[vec![0, 3]],
        &[0],
    );

    let shown = updated(&vauchi, &bob, &field_ids);

    let expected: HashSet<String> = [&field_ids[1], &field_ids[3]]
        .into_iter()
        .cloned()
        .collect();
    assert_eq!(shown, expected);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    /// For the same card, groups and toggles, what an update carries to a
    /// contact in groups S is what an exchange with S picked shares, plus
    /// the Everyone fields no group governs.
    // @internal
    #[test]
    fn an_update_carries_what_the_exchange_shares_plus_the_ungoverned_everyone_fields(
        toggles in prop::collection::vec(toggle(), 1..5),
        group_fields in prop::collection::vec(prop::collection::vec(0usize..5, 0..4), 0..3),
        member_of in prop::collection::hash_set(0usize..3, 0..3),
    ) {
        let group_fields: Vec<Vec<usize>> = group_fields
            .into_iter()
            .map(|fields| fields.into_iter().filter(|&f| f < toggles.len()).collect())
            .collect();
        let member_of: Vec<usize> =
            member_of.into_iter().filter(|&g| g < group_fields.len()).collect();
        let (vauchi, field_ids, group_ids, contact) = alice(&toggles, &group_fields, &member_of);
        let picked: Vec<String> = member_of.iter().map(|&g| group_ids[g].clone()).collect();

        let update = updated(&vauchi, &contact, &field_ids);

        // vauchi/private#1604, the owner's to decide: today a group member
        // also gets the Everyone fields no group governs, which an exchange
        // with the group picked does not send. Dropping this union makes an
        // update carry exactly what the exchange sent.
        let everyone_base = exchanged(&vauchi, &[]);
        let expected: HashSet<String> =
            exchanged(&vauchi, &picked).union(&everyone_base).cloned().collect();
        prop_assert_eq!(update, expected);
    }
}
