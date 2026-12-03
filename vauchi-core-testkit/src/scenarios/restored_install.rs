// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Two installs that exchanged, one of them removed and restored from its
//! password full backup, and both carrying on updating their cards without
//! a new exchange: the restored install resumes both directions through its
//! own queues.

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use crate::meeting::meet;
use vauchi_core::api::{ReceiveOutcome, process_single_card_update_for_device};
use vauchi_core::clock::{Clock, FakeClock};
use vauchi_core::{ContactField, FieldType, Vauchi};

pub const PASSWORD: &str = "correct-horse-battery-staple-resumption";
const SYNC_ROUNDS_AFTER_RESTORE: usize = 6;

fn deliver(from: &Vauchi, to: &Vauchi, to_id: &str, from_id: &str) {
    for update in from.storage().pending().get_pending_updates(to_id).unwrap() {
        from.storage()
            .pending()
            .delete_pending_update(&update.id)
            .unwrap();
        if update
            .target_device_id
            .is_some_and(|target| &target != to.identity().unwrap().device_id())
        {
            continue;
        }
        let origin = update
            .target_device_id
            .map(|_| *from.identity().unwrap().device_id())
            .unwrap_or([0; 32]);
        let outcome = process_single_card_update_for_device(
            to.identity().unwrap(),
            to.storage(),
            from_id,
            &origin,
            &update.payload,
        )
        .unwrap_or_else(|error| {
            panic!(
                "{} (device {}) to {} (device {}): {error:?}",
                from.identity().unwrap().display_name(),
                hex::encode(&from.identity().unwrap().device_id()[..4]),
                to.identity().unwrap().display_name(),
                hex::encode(&to.identity().unwrap().device_id()[..4]),
            )
        });
        match outcome {
            ReceiveOutcome::RegistryPushReceived(reply)
            | ReceiveOutcome::RegistryAckReceived {
                reply: Some(reply), ..
            } => {
                let before = to
                    .storage()
                    .pending()
                    .get_pending_updates(&reply.sender_id)
                    .unwrap();
                to.queue_registry_ack(&reply).unwrap();
                let after = to
                    .storage()
                    .pending()
                    .get_pending_updates(&reply.sender_id)
                    .unwrap();
                let replies: Vec<_> = after
                    .iter()
                    .filter(|update| !before.iter().any(|old| old.id == update.id))
                    .collect();
                assert_eq!(
                    replies.len(),
                    1,
                    "one ACK must answer the requesting device"
                );
                assert_eq!(
                    replies[0].target_device_id,
                    Some(reply.sender_device_id),
                    "other devices must not drain the requester's ACK"
                );
            }
            ReceiveOutcome::CardDelta | ReceiveOutcome::RegistryAckReceived { reply: None, .. } => {
            }
            other => panic!("unexpected queued payload: {other:?}"),
        }
    }
}

fn sync_pair(alice: &Vauchi, bob: &Vauchi, bob_at_alice: &str, alice_at_bob: &str) {
    alice.queue_registry_pushes().unwrap();
    alice.run_owed_repropagation().unwrap();
    deliver(alice, bob, bob_at_alice, alice_at_bob);
    bob.queue_registry_pushes().unwrap();
    bob.run_owed_repropagation().unwrap();
    deliver(bob, alice, alice_at_bob, bob_at_alice);
}

fn add_public_field(owner: &Vauchi, label: &str, value: &str) {
    let field = ContactField::new(FieldType::Email, label, value, owner.clock().unix_seconds());
    let id = field.id().to_string();
    owner.add_own_field(field).unwrap();
    owner.set_own_field_public(&id).unwrap();
}

fn edit(owner: &Vauchi, label: &str, value: &str) {
    let mut card = owner.own_card().unwrap().unwrap();
    let id = card
        .fields()
        .iter()
        .find(|field| field.label() == label)
        .unwrap()
        .id()
        .to_string();
    card.update_field_value(&id, value, owner.clock().unix_seconds())
        .unwrap();
    owner.update_own_card(&card).unwrap();
}

fn received(owner: &Vauchi, contact_id: &str, label: &str) -> Option<String> {
    owner
        .get_contact(contact_id)
        .unwrap()
        .unwrap()
        .card()
        .fields()
        .iter()
        .find(|field| field.label() == label)
        .map(|field| field.value().to_string())
}

pub struct RestoredInstall {
    clock: Arc<FakeClock>,
    alice: Option<Vauchi>,
    bob: Vauchi,
    alice_at_bob: String,
    bob_at_alice: String,
    backup: Option<String>,
}

impl RestoredInstall {
    /// Alice and Bob met in person; `alice_initiates` picks who ran the first ratchet step.
    pub fn exchanged(alice_initiates: bool) -> Self {
        let clock = Arc::new(FakeClock::new(
            SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000),
        ));
        let mut bob = Vauchi::in_memory_with_clock(clock.clone()).unwrap();
        bob.create_identity("Bob").unwrap();
        let alice = loop {
            let mut candidate = Vauchi::in_memory_with_clock(clock.clone()).unwrap();
            candidate.create_identity("Alice").unwrap();
            if (candidate.identity().unwrap().signing_public_key()
                < bob.identity().unwrap().signing_public_key())
                == alice_initiates
            {
                break candidate;
            }
        };
        let (alice_at_bob, bob_at_alice) = meet(&bob, &alice, false);
        for (receiver, peer, contact_id) in
            [(&alice, &bob, &bob_at_alice), (&bob, &alice, &alice_at_bob)]
        {
            let identity = peer.identity().unwrap();
            receiver
                .storage()
                .device()
                .save_contact_device_registry(
                    contact_id,
                    &peer.own_registry_broadcast(identity).unwrap(),
                    identity.signing_public_key(),
                    clock.unix_seconds(),
                )
                .unwrap();
        }
        Self {
            clock,
            alice: Some(alice),
            bob,
            alice_at_bob,
            bob_at_alice,
            backup: None,
        }
    }

    fn alice(&self) -> &Vauchi {
        self.alice.as_ref().expect("Alice's install exists")
    }

    fn sync(&self, rounds: usize) {
        for _ in 0..rounds {
            sync_pair(
                self.alice(),
                &self.bob,
                &self.bob_at_alice,
                &self.alice_at_bob,
            );
        }
    }

    /// Each shares an email and keeps a note back; the second is hidden from the other.
    pub fn share_old_values_and_keep_one_hidden(&self) {
        add_public_field(self.alice(), "AliceEmail", "old-alice@example.test");
        add_public_field(&self.bob, "BobEmail", "old-bob@example.test");
        add_hidden_field(self.alice(), "AliceHidden", "hidden-alice@example.test");
        add_hidden_field(&self.bob, "BobHidden", "hidden-bob@example.test");
        self.sync(3);
        assert_eq!(
            received(&self.bob, &self.alice_at_bob, "AliceEmail").as_deref(),
            Some("old-alice@example.test")
        );
        assert_eq!(
            received(self.alice(), &self.bob_at_alice, "BobEmail").as_deref(),
            Some("old-bob@example.test")
        );
    }

    /// Shares the fields that were kept hidden, so an assertion that they stayed absent has something to catch.
    pub fn reveal_the_hidden_fields(&self) {
        for (owner, label) in [(self.alice(), "AliceHidden"), (&self.bob, "BobHidden")] {
            let id = owner
                .own_card()
                .unwrap()
                .unwrap()
                .fields()
                .iter()
                .find(|field| field.label() == label)
                .unwrap()
                .id()
                .to_string();
            owner.set_own_field_public(&id).unwrap();
        }
        self.sync(SYNC_ROUNDS_AFTER_RESTORE);
    }

    pub fn export_password_full_backup(&mut self) {
        self.backup = Some(self.alice().export_full_backup(PASSWORD).unwrap());
    }

    pub fn remove_and_restore_alice(&mut self) {
        let backup = self.backup.clone().expect("a backup was exported");
        drop(self.alice.take());
        self.clock.advance(Duration::from_secs(10));
        let mut restored = Vauchi::in_memory_with_clock(self.clock.clone()).unwrap();
        restored.import_full_backup(&backup, PASSWORD).unwrap();
        self.alice = Some(restored);
    }

    pub fn both_update_their_cards_without_a_new_exchange(&self) {
        edit(self.alice(), "AliceEmail", "new-alice@example.test");
        edit(
            self.alice(),
            "AliceHidden",
            "newer-hidden-alice@example.test",
        );
        edit(&self.bob, "BobEmail", "new-bob@example.test");
        edit(&self.bob, "BobHidden", "newer-hidden-bob@example.test");
        self.sync(SYNC_ROUNDS_AFTER_RESTORE);
    }

    pub fn assert_both_received_the_updated_shared_values(&self) {
        assert_eq!(
            received(&self.bob, &self.alice_at_bob, "AliceEmail").as_deref(),
            Some("new-alice@example.test"),
            "Bob did not receive Alice's updated value"
        );
        assert_eq!(
            received(self.alice(), &self.bob_at_alice, "BobEmail").as_deref(),
            Some("new-bob@example.test"),
            "Alice did not receive Bob's updated value"
        );
    }

    pub fn assert_hidden_fields_stayed_absent(&self) {
        assert_eq!(
            received(&self.bob, &self.alice_at_bob, "AliceHidden"),
            None,
            "Bob received Alice's hidden field"
        );
        assert_eq!(
            received(self.alice(), &self.bob_at_alice, "BobHidden"),
            None,
            "Alice received Bob's hidden field"
        );
    }
}

fn add_hidden_field(owner: &Vauchi, label: &str, value: &str) {
    owner
        .add_own_field(ContactField::new(
            FieldType::Email,
            label,
            value,
            owner.clock().unix_seconds(),
        ))
        .unwrap();
}
