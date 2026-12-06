// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A change to a contact holds on every one of my devices whatever order its
//! items arrive in (bar line G14 of vauchi/private#1486). The ordered stream
//! applies each item once and in no fixed order, so a block can reach a
//! sibling before the contact it blocks.
//!
//! The items are carried in process through `process_incoming`, the one
//! public receive path, which hands every item on with no sequence: these
//! tests exercise the stamps and the apply, not the per-origin sequence
//! floor, which no public path reaches today (`process_ordered_items` is
//! private to the orchestrator). Slice 5b points `carry` at its carrier's
//! receive path, sequences included, and these tests then run through it.

use proptest::prelude::*;
use vauchi_core::api::VauchiConfig;
use vauchi_core::contact::Contact;
use vauchi_core::contact_card::ContactCard;
use vauchi_core::crypto::SymmetricKey;
use vauchi_core::sync::DeviceSyncError;
use vauchi_core::{Identity, Vauchi};

use crate::common::helpers::offline;
use crate::common::own_devices::{
    carry, device_id, device_of, list_together, orchestrator, own_devices, take_journal,
};

const NOTE: &str = "met at the station";

/// A change the phone makes to a contact it holds.
#[derive(Debug, Clone, Copy)]
enum Change {
    Block,
    Archive,
    Ignore,
    PersonalNote,
    RecoveryTrust,
}

const CHANGES: [Change; 5] = [
    Change::Block,
    Change::Archive,
    Change::Ignore,
    Change::PersonalNote,
    Change::RecoveryTrust,
];

impl Change {
    fn make(self, device: &Vauchi, contact_id: &str) {
        match self {
            Change::Block => device.block_contact(contact_id).expect("block"),
            Change::Archive => device.archive_contact(contact_id).expect("archive"),
            Change::Ignore => device.ignore_contact(contact_id).expect("ignore"),
            Change::PersonalNote => device
                .add_personal_note(contact_id, NOTE)
                .expect("personal note"),
            Change::RecoveryTrust => {
                assert!(
                    device
                        .toggle_recovery_trust(contact_id)
                        .expect("recovery trust"),
                    "toggling recovery trust on an untrusted contact must enable it"
                );
            }
        }
    }

    /// Whether `device` shows the change: `None` while it holds no contact.
    fn shown_on(self, device: &Vauchi, contact_id: &str) -> Option<bool> {
        let contact = device.get_contact(contact_id).expect("lookup")?;
        Some(match self {
            Change::Block => contact.is_blocked(),
            Change::Archive => contact.is_archived(),
            Change::Ignore => contact.is_ignored(),
            Change::PersonalNote => {
                device.read_personal_note(contact_id).expect("note") == Some(NOTE.into())
            }
            Change::RecoveryTrust => contact.is_recovery_trusted(),
        })
    }
}

/// `device` adds Bob, as an exchange saves him (verified so recovery trust
/// is allowed); his contact id.
fn adds_bob(device: &Vauchi) -> String {
    let mut bob = Contact::from_exchange(
        *Identity::create("Bob", 0).signing_public_key(),
        ContactCard::new("Bob"),
        SymmetricKey::generate(),
        0,
    );
    bob.mark_fingerprint_verified().expect("verified");
    let id = bob.id().to_string();
    device.add_contact(bob).expect("Bob is added");
    id
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(24))]

    // T12: the phone adds Bob and changes him; the tablet receives the
    // items one by one in an order the property picks, the change before
    // the add among them. The phone is the control: it shows the change.
    // @scenario: release_privacy_multidevice_certification :: Faulted delivery still converges deterministically
    #[test]
    fn a_change_that_arrives_before_its_contact_still_holds(
        change in prop::sample::select(CHANGES.to_vec()),
        arrival in prop::collection::vec(any::<u64>(), 8),
    ) {
        let devices = own_devices(1);
        let (phone, tablet) = (&devices[0], &devices[1]);
        let bob = adds_bob(phone);
        change.make(phone, &bob);
        let mut items: Vec<_> = take_journal(phone, tablet)
            .into_iter()
            .zip(arrival.iter().cycle())
            .collect();
        items.sort_by_key(|(_, order)| **order);
        let order: Vec<String> = items
            .iter()
            .map(|(item, _)| format!("{item:?}").split(' ').next().unwrap_or_default().into())
            .collect();

        for (item, _) in items {
            carry(phone, tablet, vec![item]);
        }

        prop_assert_eq!(
            (change.shown_on(phone, &bob), change.shown_on(tablet, &bob)),
            (Some(true), Some(true)),
            "arrival order {:?}", order
        );
    }
}

/// A sibling on a file-backed profile, so it can stop and start again.
struct Restartable {
    dir: tempfile::TempDir,
    key: SymmetricKey,
}

impl Restartable {
    fn new() -> Self {
        Restartable {
            dir: tempfile::tempdir().expect("profile directory"),
            key: SymmetricKey::generate(),
        }
    }

    fn open(&self) -> Vauchi {
        let config = VauchiConfig::with_profile_directory(self.dir.path())
            .with_storage_key(self.key.clone());
        offline(Vauchi::new(config).expect("the profile opens"))
    }
}

// T13: A adds Bob; B hears of him second and blocks him; C hears B's block
// first, restarts, then fails to store A's add once and takes it again. A
// is the control that the block was made and carried: it shows it.
// @scenario: release_privacy_multidevice_certification :: Faulted delivery still converges deterministically
#[test]
fn three_devices_agree_on_a_block_made_on_a_device_that_heard_of_the_contact_second() {
    let devices = own_devices(1);
    let (a, b) = (&devices[0], &devices[1]);
    let profile = Restartable::new();
    let mut c = profile.open();
    c.set_identity(device_of(a, 2)).expect("device 2");
    list_together(&[a, b, &c]);
    let bob = adds_bob(a);
    carry(a, b, take_journal(a, b));
    b.block_contact(&bob).expect("B blocks Bob");
    let add_for_c = take_journal(a, &c);

    carry(b, &c, take_journal(b, &c));
    drop(c);
    // The profile keeps no identity of its own here; the restart hands it
    // the same device back.
    let mut c = profile.open();
    c.set_identity(device_of(a, 2)).expect("device 2");
    // The failure hits the transaction that records the batch, so nothing
    // of it is settled and the batch comes again.
    c.storage().arm_commit_fault();
    let failed = orchestrator(&c).process_incoming(add_for_c.clone(), &device_id(a));
    let held_after_the_failure = c.get_contact(&bob).expect("lookup").is_some();
    carry(a, &c, add_for_c);
    carry(b, a, take_journal(b, a));

    assert_eq!(
        (
            matches!(failed, Err(DeviceSyncError::Serialization(_))),
            held_after_the_failure,
            [a, b, &c].map(|device| Change::Block.shown_on(device, &bob))
        ),
        (true, false, [Some(true); 3])
    );
}
