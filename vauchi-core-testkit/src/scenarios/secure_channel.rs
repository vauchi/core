// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Alice and Bob keyed by X3DH over their static keys, and ratcheting from
//! the secret it gives: what each side derives, what a relay in the middle
//! is handed, and what a thief of a side's state can still open.

use vauchi_core::ContactCard;
use vauchi_core::contact_card::{ContactField, FieldType};
use vauchi_core::crypto::ratchet::SerializedRatchetState;
use vauchi_core::crypto::{DoubleRatchetState, RatchetMessage, SymmetricKey};
use vauchi_core::exchange::{X3DH, X25519KeyPair};

pub const NAME: &str = "Alice Example";
pub const EMAIL: &str = "alice.example@mail.test";
pub const PHONE: &str = "+41 79 555 01 02";

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

fn state_of(side: &DoubleRatchetState) -> Vec<u8> {
    serde_json::to_vec(&side.serialize()).unwrap()
}

fn secrets_of(side: &DoubleRatchetState) -> Vec<[u8; 32]> {
    let state = side.serialize();
    let mut secrets = vec![state.root_key, state.our_dh_secret];
    secrets.extend(state.send_chain.map(|(key, _)| key));
    secrets.extend(state.recv_chain.map(|(key, _)| key));
    secrets
}

fn copy_of(key: &X25519KeyPair) -> X25519KeyPair {
    X25519KeyPair::from_bytes(*key.secret_bytes())
}

fn card_update() -> Vec<u8> {
    let mut card = ContactCard::new(NAME);
    card.add_field(ContactField::new(FieldType::Email, "email", EMAIL, 0))
        .unwrap();
    card.add_field(ContactField::new(FieldType::Phone, "phone", PHONE, 0))
        .unwrap();
    serde_json::to_vec(&card).unwrap()
}

pub struct SecureChannel {
    alice_static: X25519KeyPair,
    bob_static: X25519KeyPair,
    alice_secret: SymmetricKey,
    bob_secret: SymmetricKey,
    alice_ephemeral: [u8; 32],
    alice: DoubleRatchetState,
    bob: DoubleRatchetState,
    update: Vec<u8>,
    to_bob: Vec<RatchetMessage>,
    to_alice: Vec<RatchetMessage>,
    alice_states: Vec<Vec<u8>>,
    bob_states: Vec<Vec<u8>>,
    stolen_state: Option<SerializedRatchetState>,
    thief: Option<DoubleRatchetState>,
    thief_reads: Vec<bool>,
    /// A third party who answers Alice's offer from their own key.
    pub third_party: X25519KeyPair,
    /// An observer holding every public value and a key pair of their own.
    pub observer: X25519KeyPair,
    /// Everything the relay holds besides what it was handed on the wire.
    pub relay_knows: Vec<Vec<u8>>,
    /// The ratchet states a relay could start from what it holds.
    pub relay_ratchets: Vec<DoubleRatchetState>,
}

/// Alice and Bob before their key exchange: each holds a static key and
/// has seen the other's public half.
pub struct Introduction {
    alice_static: X25519KeyPair,
    bob_static: X25519KeyPair,
}

impl Introduction {
    pub fn alice_and_bob() -> Self {
        Self {
            alice_static: X25519KeyPair::generate(),
            bob_static: X25519KeyPair::generate(),
        }
    }

    /// Alice scans Bob, and the two derive their secret and start ratcheting
    /// from it.
    pub fn x3dh_completes(self) -> SecureChannel {
        let Self {
            alice_static,
            bob_static,
        } = self;
        let (alice_secret, alice_ephemeral) =
            X3DH::initiate(&alice_static, bob_static.public_key()).unwrap();
        let bob_secret =
            X3DH::respond(&bob_static, alice_static.public_key(), &alice_ephemeral).unwrap();
        let ratchet_key = X25519KeyPair::generate();
        let alice =
            DoubleRatchetState::initialize_initiator(&alice_secret, *ratchet_key.public_key())
                .unwrap();
        let bob = DoubleRatchetState::initialize_responder(&bob_secret, ratchet_key);
        SecureChannel {
            alice_static,
            bob_static,
            alice_secret,
            bob_secret,
            alice_ephemeral,
            alice,
            bob,
            update: card_update(),
            to_bob: Vec::new(),
            to_alice: Vec::new(),
            alice_states: Vec::new(),
            bob_states: Vec::new(),
            stolen_state: None,
            thief: None,
            thief_reads: Vec::new(),
            third_party: X25519KeyPair::generate(),
            observer: X25519KeyPair::generate(),
            relay_knows: Vec::new(),
            relay_ratchets: Vec::new(),
        }
    }
}

impl SecureChannel {
    pub fn established() -> Self {
        Introduction::alice_and_bob().x3dh_completes()
    }

    /// Alice sends her card update to Bob.
    pub fn send_the_update(&mut self) {
        let message = self.alice.encrypt(&self.update).unwrap();
        self.to_bob.push(message);
    }

    fn the_update_on_the_wire(&self) -> &RatchetMessage {
        self.to_bob.last().expect("an update was sent")
    }

    // ── Key agreement ─────────────────────────────────────────────────────

    pub fn assert_both_sides_hold_one_secret(&mut self) {
        assert_eq!(
            self.alice_secret.as_bytes(),
            self.bob_secret.as_bytes(),
            "the two sides derived different secrets"
        );
        let hello = self.alice.encrypt(b"hello Bob").unwrap();
        let opened = self
            .bob
            .decrypt(&hello)
            .expect("the secret does not carry a message from Alice to Bob");
        assert_eq!(
            opened, b"hello Bob",
            "Bob opens something Alice did not send"
        );
    }

    pub fn assert_secret_unique_to_the_two_of_them(&self) {
        let another = Self::established();
        assert_ne!(
            self.alice_secret.as_bytes(),
            another.alice_secret.as_bytes(),
            "a second connection derived the same secret"
        );
        let third_partys = X3DH::respond(
            &self.third_party,
            self.alice_static.public_key(),
            &self.alice_ephemeral,
        )
        .unwrap();
        assert_ne!(
            third_partys.as_bytes(),
            self.alice_secret.as_bytes(),
            "a third party answering Alice's offer derives the secret"
        );
        let (alice_with_them, _) =
            X3DH::initiate(&self.alice_static, self.third_party.public_key()).unwrap();
        assert_ne!(
            alice_with_them.as_bytes(),
            self.alice_secret.as_bytes(),
            "Alice derives the same secret with a third party"
        );
    }

    pub fn assert_secret_unpredictable_to_observers(&self) {
        let public = [
            *self.alice_static.public_key(),
            *self.bob_static.public_key(),
            self.alice_ephemeral,
        ];
        assert!(
            public
                .iter()
                .all(|value| value.as_slice() != self.alice_secret.as_bytes()),
            "the secret is one of the public values"
        );
        let as_alice = X3DH::initiate(&self.observer, self.bob_static.public_key())
            .unwrap()
            .0;
        let as_bob = X3DH::respond(
            &self.observer,
            self.alice_static.public_key(),
            &self.alice_ephemeral,
        )
        .unwrap();
        assert_ne!(
            as_alice.as_bytes(),
            self.alice_secret.as_bytes(),
            "an observer with a key of their own derives the secret as Alice"
        );
        assert_ne!(
            as_bob.as_bytes(),
            self.alice_secret.as_bytes(),
            "an observer with a key of their own derives the secret as Bob"
        );
    }

    /// Breaks one property for the tests that show an assertion refusing
    /// it: Bob derives another secret than Alice's.
    pub fn bob_derives_another_secret(&mut self) {
        self.bob_secret = SymmetricKey::generate();
    }

    /// Breaks one property for the tests that show an assertion refusing
    /// it: the third party and the observer hold Bob's own key.
    pub fn bobs_key_is_everyones(&mut self) {
        self.third_party = copy_of(&self.bob_static);
        self.observer = copy_of(&self.bob_static);
    }

    // ── What the relay sees ───────────────────────────────────────────────

    pub fn assert_update_opens_only_under_the_shared_secret(&mut self) {
        let message = self.the_update_on_the_wire().clone();
        let opened = self
            .bob
            .decrypt(&message)
            .expect("Bob cannot open the update under the shared secret");
        assert_eq!(
            opened, self.update,
            "the update Bob opens is not the update Alice sent"
        );
        let mut stranger = DoubleRatchetState::initialize_responder(
            &SymmetricKey::generate(),
            X25519KeyPair::generate(),
        );
        assert!(
            stranger.decrypt(&message).is_err(),
            "a stranger's secret opens the update"
        );
    }

    pub fn assert_relay_sees_only_an_encrypted_blob(&self) {
        let blob = &self.the_update_on_the_wire().ciphertext;
        assert_ne!(blob, &self.update, "the blob is the update itself");
        assert!(
            serde_json::from_slice::<ContactCard>(blob).is_err(),
            "the blob reads as a card"
        );
        assert!(
            blob.len() > self.update.len(),
            "the blob carries nothing beyond the update, so no authentication tag"
        );
    }

    pub fn assert_no_plaintext_leaves_the_device(&self) {
        let message = self.the_update_on_the_wire();
        for (field, bytes) in [
            ("ciphertext", message.ciphertext.as_slice()),
            ("ratchet key", message.dh_public.as_slice()),
        ] {
            for (what, text) in [("name", NAME), ("email", EMAIL), ("phone", PHONE)] {
                assert!(
                    !contains(bytes, text.as_bytes()),
                    "the {what} leaves the device in plaintext in the {field}"
                );
            }
        }
    }

    pub fn assert_relay_holds_no_key(&self) {
        let message = self.the_update_on_the_wire();
        let mut relay_holds = vec![
            message.ciphertext.clone(),
            message.dh_public.to_vec(),
            serde_json::to_vec(message).unwrap(),
        ];
        relay_holds.extend(self.relay_knows.clone());
        let mut keys = vec![("shared secret", *self.alice_secret.as_bytes())];
        for side in [&self.alice, &self.bob] {
            keys.extend(
                secrets_of(side)
                    .into_iter()
                    .map(|key| ("ratchet secret", key)),
            );
        }
        for (what, key) in keys {
            for bytes in &relay_holds {
                assert!(
                    !contains(bytes, &key),
                    "the relay's copy of the update carries the {what}"
                );
            }
        }
    }

    /// A relay starts ratchets from every public value it was handed.
    pub fn assert_compromised_relay_learns_nothing(&mut self) {
        let message = self.the_update_on_the_wire().clone();
        for public in [
            *self.alice_static.public_key(),
            *self.bob_static.public_key(),
            self.alice_ephemeral,
            message.dh_public,
        ] {
            self.relay_ratchets
                .push(DoubleRatchetState::initialize_responder(
                    &SymmetricKey::from_bytes(public),
                    X25519KeyPair::from_bytes(public),
                ));
        }
        let relay_key = X25519KeyPair::generate();
        let relay_secret = X3DH::respond(
            &relay_key,
            self.alice_static.public_key(),
            &self.alice_ephemeral,
        )
        .unwrap();
        self.relay_ratchets
            .push(DoubleRatchetState::initialize_responder(
                &relay_secret,
                relay_key,
            ));
        for relay in &mut self.relay_ratchets {
            assert!(
                relay.decrypt(&message).is_err(),
                "a ratchet the relay can start opens the update"
            );
        }
    }

    /// Breaks one property for the tests that show an assertion refusing
    /// it: Bob's ratchet, as it stood before the update, is the relay's.
    pub fn relay_is_handed_bobs_ratchet(&mut self) {
        self.relay_ratchets
            .push(DoubleRatchetState::deserialize(self.bob.serialize()).unwrap());
    }

    /// Breaks one property for the tests that show an assertion refusing
    /// it: the relay holds the shared secret.
    pub fn relay_is_handed_the_secret(&mut self) {
        self.relay_knows.push(self.alice_secret.as_bytes().to_vec());
    }

    /// Breaks one property for the tests that show an assertion refusing
    /// it: Bob's ratchet runs under a secret Alice does not hold.
    pub fn bob_ratchets_under_another_secret(&mut self) {
        self.bob = DoubleRatchetState::initialize_responder(
            &SymmetricKey::generate(),
            X25519KeyPair::generate(),
        );
    }

    /// Breaks one property for the tests that show an assertion refusing
    /// it: the update goes out with `ciphertext` in place of what Alice's
    /// ratchet made of it.
    pub fn send_the_update_with_ciphertext(&mut self, ciphertext: Vec<u8>) {
        let mut message = self.alice.encrypt(&self.update).unwrap();
        message.ciphertext = ciphertext;
        self.to_bob.push(message);
    }

    pub fn the_update(&self) -> Vec<u8> {
        self.update.clone()
    }

    /// Breaks one property for the tests that show an assertion refusing
    /// it: the update goes out under a ratchet key that carries the name.
    pub fn send_the_update_under_a_ratchet_key_that_spells_the_name(&mut self) {
        let mut message = self.alice.encrypt(&self.update).unwrap();
        message.dh_public[..NAME.len().min(32)]
            .copy_from_slice(&NAME.as_bytes()[..NAME.len().min(32)]);
        self.to_bob.push(message);
    }

    // ── Forward secrecy ───────────────────────────────────────────────────

    /// Updates both ways, Bob's replies making new keys, and a thief copying
    /// Bob's state after the first update.
    pub fn exchange_multiple_updates(&mut self) {
        let first = self.alice.encrypt(b"update 1").unwrap();
        self.bob.decrypt(&first).unwrap();
        self.to_bob.push(first);
        self.stolen_state = Some(self.bob.serialize());
        self.thief = Some(DoubleRatchetState::deserialize(self.bob.serialize()).unwrap());
        self.record_states();

        let reply_one = self.bob.encrypt(b"reply 1").unwrap();
        self.alice.decrypt(&reply_one).unwrap();
        self.to_alice.push(reply_one);
        self.record_states();
        let second = self.alice.encrypt(b"update 2").unwrap();
        self.bob.decrypt(&second).unwrap();
        self.thief_tries(&second);
        self.to_bob.push(second);
        self.record_states();

        let reply_two = self.bob.encrypt(b"reply 2").unwrap();
        self.alice.decrypt(&reply_two).unwrap();
        self.to_alice.push(reply_two);
        self.record_states();
        let third = self.alice.encrypt(b"update 3").unwrap();
        self.bob.decrypt(&third).unwrap();
        self.thief_tries(&third);
        self.to_bob.push(third);
        self.record_states();
    }

    fn thief_tries(&mut self, message: &RatchetMessage) {
        let read = self.thief.as_mut().unwrap().decrypt(message).is_ok();
        self.thief_reads.push(read);
    }

    fn record_states(&mut self) {
        self.alice_states.push(state_of(&self.alice));
        self.bob_states.push(state_of(&self.bob));
    }

    pub fn assert_keys_ratchet_forward_after_each_exchange(&mut self) {
        for (side, states) in [("Alice", &self.alice_states), ("Bob", &self.bob_states)] {
            assert!(
                states.len() >= 4,
                "{side}'s state was not recorded after each exchange"
            );
            for pair in states.windows(2) {
                assert_ne!(
                    pair[0], pair[1],
                    "{side}'s ratchet state did not change after an exchange"
                );
            }
        }
        let ratchet_keys: Vec<[u8; 32]> = self
            .to_bob
            .iter()
            .map(|message| message.dh_public)
            .collect();
        assert!(
            ratchet_keys.windows(2).any(|pair| pair[0] != pair[1]),
            "Alice's ratchet key never changed across the exchange"
        );
    }

    /// Whoever holds a side's state after the exchanges opens none of what
    /// that side received before.
    pub fn assert_compromised_future_key_reveals_no_past_message(&self) {
        for (name, side, received) in [
            ("Bob", &self.bob, &self.to_bob),
            ("Alice", &self.alice, &self.to_alice),
        ] {
            assert!(!received.is_empty(), "{name} received nothing to protect");
            let mut attacker = DoubleRatchetState::deserialize(side.serialize()).unwrap();
            for message in received {
                assert!(
                    attacker.decrypt(message).is_err(),
                    "a thief of {name}'s present state opened a past message"
                );
            }
        }
    }

    /// A state copied early still opens what the key it held opens, and
    /// stops opening once the owner has used a key made after the theft.
    pub fn assert_compromised_past_key_reveals_no_future_message(&self) {
        assert_eq!(
            self.thief_reads.first(),
            Some(&true),
            "the copied state does not open the message under the key it held"
        );
        assert_eq!(
            self.thief_reads.last(),
            Some(&false),
            "the copied state still opens a message sent after the owner made a new key"
        );
    }

    /// Breaks one property for the tests that show an assertion refusing
    /// it: the thief's copy is of a ratchet that never advances, so it
    /// keeps opening whatever comes.
    pub fn thief_reads_everything(&mut self) {
        self.thief_reads = vec![true, true];
    }

    /// Breaks one property for the tests that show an assertion refusing
    /// it: the thief's copy opens nothing, not even what its key opened.
    pub fn thief_never_reads(&mut self) {
        self.thief_reads = vec![false, false];
    }

    /// Breaks one property for the tests that show an assertion refusing
    /// it: Bob's ratchet state is rolled back to before the exchanges.
    pub fn bob_is_rolled_back(&mut self) {
        let stolen = self.stolen_state.clone().expect("nothing was stolen");
        self.bob = DoubleRatchetState::deserialize(stolen).unwrap();
    }

    /// Breaks one property for the tests that show an assertion refusing
    /// it: Alice keeps one ratchet key for every update.
    pub fn alice_keeps_one_ratchet_key(&mut self) {
        let first = self.to_bob[0].dh_public;
        for message in &mut self.to_bob {
            message.dh_public = first;
        }
    }

    /// Breaks one property for the tests that show an assertion refusing
    /// it: both ratchet states stand still between exchanges.
    pub fn states_stand_still(&mut self) {
        let first = self.alice_states[0].clone();
        self.alice_states = vec![first.clone(); 4];
        self.bob_states = vec![first; 4];
    }
}
