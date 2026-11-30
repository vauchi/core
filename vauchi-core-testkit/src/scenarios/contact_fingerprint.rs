// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Alice looks up Bob's key fingerprint and compares it with what Bob's own
//! device shows.

use vauchi_core::api::Vauchi;
use vauchi_core::crypto::SymmetricKey;
use vauchi_core::{Contact, ContactCard};

pub struct ContactFingerprint {
    alice: Vauchi,
    bob: Vauchi,
    bob_id: String,
    shown: Option<String>,
}

fn installed(name: &str) -> Vauchi {
    let mut vauchi = Vauchi::in_memory().unwrap();
    vauchi.create_identity(name).unwrap();
    vauchi
}

impl ContactFingerprint {
    /// Alice holds Bob as a contact under the key Bob's device holds.
    pub fn bob_in_alices_contacts() -> Self {
        let bob = installed("Bob");
        let key = *bob.identity().unwrap().signing_public_key();
        Self::alice_holding(bob, key)
    }

    /// Breaks one property for the tests that show an assertion refusing
    /// it: Alice holds another key under Bob's name.
    pub fn alice_holds_an_impostors_key() -> Self {
        let impostor = installed("Bob");
        let key = *impostor.identity().unwrap().signing_public_key();
        Self::alice_holding(installed("Bob"), key)
    }

    fn alice_holding(bob: Vauchi, key: [u8; 32]) -> Self {
        let alice = installed("Alice");
        let contact =
            Contact::from_exchange(key, ContactCard::new("Bob"), SymmetricKey::generate(), 0);
        let bob_id = contact.id().to_string();
        alice.add_contact(contact).unwrap();
        Self {
            alice,
            bob,
            bob_id,
            shown: None,
        }
    }

    /// Alice opens Bob's security details and reads his fingerprint.
    pub fn view_bobs_security_details(&mut self) {
        self.shown = Some(
            self.alice
                .storage()
                .contacts()
                .load_contact(&self.bob_id)
                .unwrap()
                .expect("Bob is not in Alice's contacts")
                .fingerprint(),
        );
    }

    fn bobs_security_details(&self) -> String {
        self.shown
            .clone()
            .expect("Alice has not opened Bob's security details")
    }

    pub fn assert_fingerprint_shown_in_groups_of_four(&self) {
        let shown = self.bobs_security_details();
        let groups: Vec<&str> = shown.split(' ').collect();
        assert_eq!(
            groups.len(),
            16,
            "the fingerprint is not 16 groups: {shown}"
        );
        assert!(
            groups.iter().all(|group| group.len() == 4
                && group
                    .chars()
                    .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_lowercase())),
            "the fingerprint is not groups of four uppercase hex digits: {shown}"
        );
    }

    pub fn assert_matches_what_bobs_device_shows(&self) {
        assert_eq!(
            self.bobs_security_details(),
            self.bob.own_fingerprint().unwrap(),
            "the fingerprint Alice sees for Bob is not the one Bob's device shows"
        );
    }

    fn is_verified(&self) -> bool {
        self.alice
            .storage()
            .contacts()
            .load_contact(&self.bob_id)
            .unwrap()
            .expect("Bob is not in Alice's contacts")
            .is_fingerprint_verified()
    }

    pub fn mark_bob_verified(&self) {
        assert!(
            !self.is_verified(),
            "Bob was verified before Alice marked him"
        );
        self.alice.verify_contact_fingerprint(&self.bob_id).unwrap();
    }

    pub fn assert_bob_marked_verified(&self) {
        assert!(self.is_verified(), "Bob is not marked verified");
    }
}
