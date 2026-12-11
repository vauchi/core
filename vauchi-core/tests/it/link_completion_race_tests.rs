// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Two first Links completing on one profile at once, through two handles
//! on its database, decide whether the contact is held and whether a slot
//! is free under the write lock, so the second sees the first
//! (vauchi/private#1572). The first completes inside a write transaction it
//! holds; the second reads while it does, then waits for the lock, which
//! the first releases by committing.

#![cfg(feature = "notice-core")]

use std::path::Path;
use std::sync::{Arc, Barrier};
use std::time::Duration;

use vauchi_core::api::VauchiConfig;
use vauchi_core::contact_card::ContactCard;
use vauchi_core::exchange::X25519KeyPair;
use vauchi_core::exchange::link_mode::LinkExchangeBinding;
use vauchi_core::{SymmetricKey, Vauchi, VauchiError};

use crate::common::helpers::{create_vauchi_with_identity, offline};
use crate::common::link_payload::signed_link_card;

const EXCHANGE: LinkExchangeBinding = LinkExchangeBinding {
    nonce: [0x61; 32],
    initiator_epk: [0x62; 32],
    responder_epk: [0x63; 32],
};

fn handle(path: &Path, key: &SymmetricKey) -> Vauchi {
    offline(
        Vauchi::new(VauchiConfig::with_storage_path(path).with_storage_key(key.clone()))
            .expect("a handle on Bob's database"),
    )
}

fn card_from(sender: &Vauchi, name: &str) -> Vec<u8> {
    let exchange = X25519KeyPair::generate();
    signed_link_card(
        sender,
        exchange.public_key(),
        "https://relay.example",
        &ContactCard::new(name),
        &EXCHANGE,
    )
}

/// Bob's database, with his identity.
fn bobs_database(dir: &Path) -> (std::path::PathBuf, SymmetricKey) {
    let path = dir.join("bob.db");
    let key = SymmetricKey::generate();
    let mut bob = handle(&path, &key);
    bob.create_identity("Bob").expect("Bob");
    (path, key)
}

/// `first` completes on one handle inside a write transaction; `second`
/// completes on another handle while it is open; then the first commits.
fn race(
    path: &Path,
    key: &SymmetricKey,
    first: Vec<u8>,
    second: Vec<u8>,
) -> (Result<String, String>, Result<String, String>) {
    let holder = handle(path, key);
    let step = Arc::new(Barrier::new(2));
    let other_step = Arc::clone(&step);
    let (other_path, other_key) = (path.to_path_buf(), key.clone());
    let other = std::thread::spawn(move || {
        // Opened before the lock is taken: opening a handle writes too.
        let other = handle(&other_path, &other_key);
        other_step.wait();
        other_step.wait();
        other
            .complete_link_exchange(&second, &X25519KeyPair::generate(), &EXCHANGE)
            .map_err(|error| format!("{error:?}"))
    });

    step.wait();
    holder
        .storage()
        .begin_transaction()
        .expect("the write lock");
    let first = holder
        .complete_link_exchange(&first, &X25519KeyPair::generate(), &EXCHANGE)
        .map_err(|error| format!("{error:?}"));
    step.wait();
    std::thread::sleep(Duration::from_millis(500));
    holder.storage().commit().expect("commit");
    (first, other.join().expect("the second completion"))
}

// @internal
#[test]
fn a_second_first_link_of_one_peer_keeps_the_first_card() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (path, key) = bobs_database(dir.path());
    let alice = create_vauchi_with_identity("Alice");

    let (first, second) = race(
        &path,
        &key,
        card_from(&alice, "Alice One"),
        card_from(&alice, "Alice Two"),
    );

    let bob = handle(&path, &key);
    let id = first.expect("the first completion saves Alice");
    assert_eq!(second, Ok(id.clone()));
    assert_eq!(bob.list_contacts().unwrap().len(), 1);
    assert_eq!(
        bob.get_contact(&id).unwrap().unwrap().card().display_name(),
        "Alice One"
    );
}

// @internal
#[test]
fn two_first_links_of_different_peers_never_pass_the_contact_limit() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (path, key) = bobs_database(dir.path());
    let setup = handle(&path, &key);
    let held = setup.storage().contacts().count_contacts().unwrap();
    setup
        .storage()
        .contacts()
        .set_contact_limit(held + 1)
        .unwrap();
    drop(setup);
    let carol = create_vauchi_with_identity("Carol");
    let dave = create_vauchi_with_identity("Dave");

    let (first, second) = race(
        &path,
        &key,
        card_from(&carol, "Carol"),
        card_from(&dave, "Dave"),
    );

    let bob = handle(&path, &key);
    assert!(first.is_ok(), "{first:?}");
    assert_eq!(
        second,
        Err(format!("{:?}", VauchiError::ContactLimitReached(held + 1)))
    );
    assert_eq!(bob.storage().contacts().count_contacts().unwrap(), held + 1);
}
