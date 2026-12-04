// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Test Helpers
//!
//! Common helper functions for setting up test scenarios.

use vauchi_core::{
    Contact, ContactCard, ContactField, FieldType, Identity, SymmetricKey, Vauchi, VisibilityRules,
    crypto::ratchet::DoubleRatchetState, exchange::X25519KeyPair,
};

/// Create an in-memory Vauchi with an identity, offline.
pub fn create_vauchi_with_identity(name: &str) -> Vauchi {
    let mut wb = offline(Vauchi::in_memory().unwrap());
    wb.create_identity(name).unwrap();
    wb
}

/// `engine` offline. An in-memory engine takes the production relay
/// configuration; offline, it builds no transport and reaches no host, so
/// a test never waits on production's (vauchi/private#1505). A test that
/// needs a relay passes a local mock's URL instead.
pub fn offline(mut engine: Vauchi) -> Vauchi {
    engine.config_mut().offline = true;
    engine
}

pub fn create_vauchi_with_contact(
    name: &str,
    contact_name: &str,
    public_key: [u8; 32],
) -> (Vauchi, String) {
    let wb = create_vauchi_with_identity(name);
    let contact = Contact::from_exchange(
        public_key,
        ContactCard::new(contact_name),
        SymmetricKey::generate(),
        0,
    );
    let contact_id = contact.id().to_string();
    wb.add_contact(contact).unwrap();
    (wb, contact_id)
}

/// Adds a contact named `name` with a ratchet this device initiated, so
/// card updates to it can be encrypted. Returns its contact id.
pub fn add_contact_with_ratchet(wb: &Vauchi, name: &str) -> String {
    add_contact_with_ratchet_and_visibility(wb, name, |_| {})
}

/// [`add_contact_with_ratchet`], with `setup_rules` applied to the
/// contact's visibility rules before it is saved.
pub fn add_contact_with_ratchet_and_visibility(
    wb: &Vauchi,
    name: &str,
    setup_rules: impl FnOnce(&mut VisibilityRules),
) -> String {
    let identity = Identity::create(name, 0);
    let shared = SymmetricKey::generate();
    let mut contact = Contact::from_exchange(
        *identity.signing_public_key(),
        ContactCard::new(name),
        shared.clone(),
        0,
    );
    let contact_id = contact.id().to_string();
    setup_rules(contact.visibility_rules_mut().unwrap());
    wb.add_contact(contact).unwrap();
    let their_dh = X25519KeyPair::generate();
    wb.create_ratchet_as_initiator(&contact_id, &shared, *their_dh.public_key())
        .unwrap();
    contact_id
}

/// Create a Vauchi with identity and some fields on the card.
pub fn create_vauchi_with_card(name: &str, fields: Vec<(FieldType, &str, &str)>) -> Vauchi {
    let wb = create_vauchi_with_identity(name);
    for (field_type, label, value) in fields {
        wb.add_own_field(ContactField::new(field_type, label, value, 0))
            .unwrap();
    }
    wb
}

/// Set up two Vauchis with a mutual contact relationship.
/// Returns (alice_wb, bob_wb, shared_secret, bob_contact_id_at_alice, alice_contact_id_at_bob)
pub fn setup_alice_bob_exchange() -> (Vauchi, Vauchi, SymmetricKey, String, String) {
    let alice_wb = create_vauchi_with_identity("Alice");
    let bob_wb = create_vauchi_with_identity("Bob");

    let alice_pk = *alice_wb.identity().unwrap().signing_public_key();
    let bob_pk = *bob_wb.identity().unwrap().signing_public_key();

    let shared_secret = SymmetricKey::generate();

    let bob_contact =
        Contact::from_exchange(bob_pk, ContactCard::new("Bob"), shared_secret.clone(), 0);
    let bob_contact_id = bob_contact.id().to_string();
    alice_wb.add_contact(bob_contact).unwrap();

    let alice_card = alice_wb
        .own_card()
        .unwrap()
        .unwrap_or_else(|| ContactCard::new("Alice"));
    let alice_contact = Contact::from_exchange(alice_pk, alice_card, shared_secret.clone(), 0);
    let alice_contact_id = alice_contact.id().to_string();
    bob_wb.add_contact(alice_contact).unwrap();

    (
        alice_wb,
        bob_wb,
        shared_secret,
        bob_contact_id,
        alice_contact_id,
    )
}

/// Set up ratchet states for Alice and Bob.
/// Returns (alice_ratchet, bob_ratchet)
pub fn setup_ratchets(shared_secret: &SymmetricKey) -> (DoubleRatchetState, DoubleRatchetState) {
    let bob_dh = X25519KeyPair::generate();
    let alice_ratchet =
        DoubleRatchetState::initialize_initiator(shared_secret, *bob_dh.public_key()).unwrap();
    let bob_ratchet = DoubleRatchetState::initialize_responder(shared_secret, bob_dh);
    (alice_ratchet, bob_ratchet)
}

/// Set up three users with mutual contacts.
/// Returns (alice, bob, carol, secrets_map)
#[allow(clippy::type_complexity)]
pub fn setup_three_users() -> (
    Vauchi,
    Vauchi,
    Vauchi,
    std::collections::HashMap<(String, String), SymmetricKey>,
) {
    let alice = create_vauchi_with_identity("Alice");
    let bob = create_vauchi_with_identity("Bob");
    let carol = create_vauchi_with_identity("Carol");

    let alice_pk = *alice.identity().unwrap().signing_public_key();
    let bob_pk = *bob.identity().unwrap().signing_public_key();
    let carol_pk = *carol.identity().unwrap().signing_public_key();

    let mut secrets = std::collections::HashMap::new();

    let ab_secret = SymmetricKey::generate();
    secrets.insert(("alice".to_string(), "bob".to_string()), ab_secret.clone());
    alice
        .add_contact(Contact::from_exchange(
            bob_pk,
            ContactCard::new("Bob"),
            ab_secret.clone(),
            0,
        ))
        .unwrap();
    bob.add_contact(Contact::from_exchange(
        alice_pk,
        ContactCard::new("Alice"),
        ab_secret,
        0,
    ))
    .unwrap();

    let ac_secret = SymmetricKey::generate();
    secrets.insert(
        ("alice".to_string(), "carol".to_string()),
        ac_secret.clone(),
    );
    alice
        .add_contact(Contact::from_exchange(
            carol_pk,
            ContactCard::new("Carol"),
            ac_secret.clone(),
            0,
        ))
        .unwrap();
    carol
        .add_contact(Contact::from_exchange(
            alice_pk,
            ContactCard::new("Alice"),
            ac_secret,
            0,
        ))
        .unwrap();

    let bc_secret = SymmetricKey::generate();
    secrets.insert(("bob".to_string(), "carol".to_string()), bc_secret.clone());
    bob.add_contact(Contact::from_exchange(
        carol_pk,
        ContactCard::new("Carol"),
        bc_secret.clone(),
        0,
    ))
    .unwrap();
    carol
        .add_contact(Contact::from_exchange(
            bob_pk,
            ContactCard::new("Bob"),
            bc_secret,
            0,
        ))
        .unwrap();

    (alice, bob, carol, secrets)
}

/// Drive one card-update through the full Vauchi pipeline over an already
/// established + persisted ratchet pair, asserting the recipient decrypts and
/// applies it. `sender` edits its first card field; the `recipient` must see
/// the new value. The `sender` must be the ratchet INITIATOR — the responder
/// has no sending chain until it has received once.
///
/// `recipient_id_at_sender` is the recipient's contact id as stored at the
/// sender (the `prepare` target); `sender_id_at_recipient` is the sender's
/// contact id as stored at the recipient (the `process` source).
pub fn assert_card_update_round_trips(
    sender: &Vauchi,
    recipient: &Vauchi,
    recipient_id_at_sender: &str,
    sender_id_at_recipient: &str,
) {
    let sender_old = sender.own_card().unwrap().unwrap();
    let field_id = sender_old
        .fields()
        .first()
        .expect("sender has a card field to edit")
        .id()
        .to_string();
    let mut new_card = sender_old.clone();
    new_card
        .update_field_value(&field_id, "updated@new.com", 1)
        .unwrap();
    sender.update_own_card(&new_card).unwrap();
    let sender_new = sender.own_card().unwrap().unwrap();

    let encrypted = super::card_update::seal_update_default(
        sender,
        recipient_id_at_sender,
        &sender_old,
        &sender_new,
    );
    vauchi_core::api::process_single_card_update(
        recipient.identity().unwrap(),
        recipient.storage(),
        sender_id_at_recipient,
        &encrypted,
    )
    .expect("the in-person-exchanged peer must decrypt the first card update");

    let updated = recipient
        .get_contact(sender_id_at_recipient)
        .unwrap()
        .unwrap();
    assert!(
        updated
            .card()
            .fields()
            .iter()
            .any(|f| f.value() == "updated@new.com"),
        "the updated value must reflect at the peer after a real-exchange decrypt"
    );
}

/// Assert that a Vauchi has a specific number of contacts.
pub fn assert_contact_count(wb: &Vauchi, expected: usize) {
    let contacts = wb.storage().contacts().list_contacts().unwrap();
    assert_eq!(
        contacts.len(),
        expected,
        "Expected {} contacts, found {}",
        expected,
        contacts.len()
    );
}

/// Assert that a card has a field with specific value.
pub fn assert_card_has_field(card: &ContactCard, label: &str, expected_value: &str) {
    let field = card
        .fields()
        .iter()
        .find(|f| f.label() == label)
        .unwrap_or_else(|| panic!("Field '{}' not found in card", label));
    assert_eq!(
        field.value(),
        expected_value,
        "Field '{}' has value '{}', expected '{}'",
        label,
        field.value(),
        expected_value
    );
}

/// The key the duress content and the fields inside it are under: the
/// storage key through HKDF (ADR-080, vauchi/private#1117).
pub fn duress_mask_key(storage_key: &vauchi_core::SymmetricKey) -> vauchi_core::SymmetricKey {
    let derived = vauchi_core::crypto::HKDF::derive_key(
        None,
        storage_key.as_bytes(),
        b"Vauchi_Duress_Mask_Key_v1",
    );
    vauchi_core::SymmetricKey::from_bytes(*derived)
}
