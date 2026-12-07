// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Slice 5b security, atomicity, and consult F1–F5 regression tests for
//! own-device ordered-stream sync carriage (vauchi/private#1486, SC-75 / G10).

#![cfg(all(feature = "network-http", feature = "testing"))]

use std::time::Duration;

use vauchi_core::clock::Clock as _;
use vauchi_core::contact::Contact;
use vauchi_core::contact_card::{ContactCard, ContactField, FieldType};
use vauchi_core::crypto::{SigningKeyPair, SymmetricKey};
use vauchi_core::notice::direction::{Receiver, Sender};
use vauchi_core::notice::keys::{Label, own_device_seed_epoch, seed_epoch};
use vauchi_core::notice::own_pairing::OwnDeviceAuth;
use vauchi_core::notice::session::{FAST, Session};
use vauchi_core::notice::stream::{
    ExpiredStreamEntry, KIND_SYNC_ITEM_PART, OwnSyncSenderState, STREAM_RETENTION_SECONDS,
    StreamDirectionId, StreamPending,
};
use vauchi_core::sync::SyncItem;
use vauchi_core::{Identity, Vauchi, X25519KeyPair};
use vauchi_core_testkit::scenarios::duress_mode::worker::link_tablet;

use crate::common::own_devices::{
    carry, device_id, device_of, met_then_linked, own_devices, publish, sync_both_until,
    warm_own_device_channel,
};
use crate::common::relay_installs::{Install, Relays, sync};
use crate::common::signed_gateway::NOW;

const SECRET_EMAIL: &str = "forward-secret-contact@example.invalid";

/// Extracts every `(notice, content)` cohort record written on `relays` from `mark` onward.
fn recorded_cohort_records(relays: &Relays, mark: usize) -> (Vec<[u8; 96]>, Vec<[u8; 576]>) {
    use base64::Engine as _;
    let mut notices = Vec::new();
    let mut contents = Vec::new();
    for raw in &relays.outer.ohttp_inner_requests()[mark..] {
        let Ok(req) = serde_json::from_slice::<serde_json::Value>(raw) else {
            continue;
        };
        if req["action"] != "cohort_write" {
            continue;
        }
        let Some(b64) = req["record"].as_str() else {
            continue;
        };
        let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(b64) else {
            continue;
        };
        match req["class"].as_str() {
            Some("notice") if bytes.len() == 96 => {
                notices.push(bytes.try_into().expect("96B notice"));
            }
            Some("content") if bytes.len() == 576 => {
                contents.push(bytes.try_into().expect("576B content"));
            }
            _ => {}
        }
    }
    (notices, contents)
}

/// G10 / SC-75 test 1: a recorded own-device cohort sync batch does not open
/// from the identity master seed alone (vauchi/private#1090, #1486 slice 5b).
// @internal
#[test]
fn a_recorded_device_sync_batch_does_not_open_from_the_identity_seed_alone() {
    let mut alice = met_then_linked(link_tablet);
    let phone_id = device_id(&alice.phone);
    let tablet_id = device_id(&alice.tablet);
    let identity_pk = *alice.phone.identity().expect("id").signing_public_key();
    let master_seed = *alice.phone.identity().expect("id").master_seed();

    alice
        .phone
        .add_own_field(ContactField::new(
            FieldType::Email,
            "Secret",
            SECRET_EMAIL,
            0,
        ))
        .expect("field");

    let mark = alice.relays.mark();
    publish(&alice.relays, &mut alice.phone);
    let (recorded_notices, recorded_contents) = recorded_cohort_records(&alice.relays, mark);
    assert!(!recorded_notices.is_empty());
    assert!(!recorded_contents.is_empty());

    // Control: the real linked tablet opens and applies the recorded batch.
    sync(&mut alice.tablet);
    let tablet_card = alice.tablet.own_card().expect("card").expect("own card");
    assert!(
        tablet_card
            .fields()
            .iter()
            .any(|f| f.value() == SECRET_EMAIL),
        "control: honest tablet must receive the field"
    );

    // Attacker derives both devices' static exchange keys and the seed epoch
    // solely from the stolen identity master seed.
    let phone_rederived = device_of(&alice.phone, 0);
    let tablet_rederived = device_of(&alice.phone, 1);
    assert_eq!(phone_rederived.master_seed(), &master_seed);
    let phone_ex = phone_rederived.device_info().exchange_keypair();
    let tablet_ex = tablet_rederived.device_info().exchange_keypair();
    let dh = phone_ex.diffie_hellman(tablet_ex.public_key()).expect("dh");
    let label = Label::new(phone_ex.public_key(), tablet_ex.public_key());
    let seed = own_device_seed_epoch(&*dh, &identity_pk, &phone_id, &tablet_id, &label);
    let mut attacker_rx = Receiver::new(
        seed,
        label,
        X25519KeyPair::from_bytes(*tablet_ex.secret_bytes()),
        *phone_ex.public_key(),
        alice.relays.clock.unix_seconds(),
    );
    let read = attacker_rx.read_stream(&recorded_notices, alice.relays.clock.unix_seconds());
    assert!(
        read.update_keys.is_empty() && read.message_keys.is_empty(),
        "seed-derived receiver must not open any epoch-1 own-device notice"
    );
    let mut attacker_pending = StreamPending::new();
    let bodies = attacker_pending.read(&recorded_contents, alice.relays.clock.unix_seconds());
    assert!(
        bodies.is_empty(),
        "attacker with seed alone must not assemble any recorded content body"
    );
}

/// G10 test 2: a recorded first-chain (epoch 1) own-device message does not
/// open from a later compromised exchange key + identity seed + epoch-2 state
/// once epoch 1's refresh private key has been erased (vauchi/private#1486).
// @internal
#[test]
fn a_recorded_first_chain_message_does_not_open_from_a_later_compromised_exchange_key() {
    let mut alice = met_then_linked(link_tablet);
    let phone_id = device_id(&alice.phone);
    let tablet_id = device_id(&alice.tablet);
    let identity_pk = *alice.phone.identity().expect("id").signing_public_key();
    let phone_ex = *alice
        .phone
        .identity()
        .expect("id")
        .device_info()
        .exchange_keypair()
        .public_key();
    let tablet_ex = *alice
        .tablet
        .identity()
        .expect("id")
        .device_info()
        .exchange_keypair()
        .public_key();

    // Send a secret field in the current post-link epoch and record wire traffic.
    alice
        .phone
        .add_own_field(ContactField::new(
            FieldType::Email,
            "Epoch1",
            SECRET_EMAIL,
            0,
        ))
        .expect("field");
    let mark = alice.relays.mark();
    publish(&alice.relays, &mut alice.phone);
    let (recorded_notices, recorded_contents) = recorded_cohort_records(&alice.relays, mark);
    let recorded_at = alice.relays.clock.unix_seconds();
    publish(&alice.relays, &mut alice.tablet);

    // Advance past the 7-day refresh cadence and 21-day epoch retention so
    // the receiver advances to a later epoch and erases the recorded epoch's keys.
    for _ in 0..4 {
        alice.relays.clock.advance(Duration::from_secs(8 * 86_400));
        publish(&alice.relays, &mut alice.tablet);
        publish(&alice.relays, &mut alice.phone);
        publish(&alice.relays, &mut alice.tablet);
    }

    // Load tablet's current persisted Receiver state (compromised AFTER rotation)
    // plus re-derived static exchange keys from the seed.
    let later_rx_bytes = alice
        .tablet
        .storage()
        .own_device_notices()
        .load(
            &phone_id,
            vauchi_core::storage::OwnDeviceNoticeKind::Receiver,
        )
        .expect("load rx")
        .expect("receiver persisted");
    let mut compromised_later_rx =
        Receiver::load(&later_rx_bytes, alice.relays.clock.unix_seconds()).expect("decode rx");
    assert!(
        compromised_later_rx.current_number() > 1,
        "receiver must have rotated past epoch 1"
    );
    let read_later = compromised_later_rx.read_stream(&recorded_notices, recorded_at);
    assert!(
        read_later.update_keys.is_empty() && read_later.message_keys.is_empty(),
        "later compromised receiver state must not open recorded earlier-epoch notices"
    );

    // Combining the stolen static exchange keys + seed epoch also fails.
    let phone_rederived = device_of(&alice.phone, 0);
    let tablet_rederived = device_of(&alice.phone, 1);
    let dh = phone_rederived
        .device_info()
        .exchange_keypair()
        .diffie_hellman(&tablet_ex)
        .expect("dh");
    let label = Label::new(&phone_ex, &tablet_ex);
    let seed = own_device_seed_epoch(&*dh, &identity_pk, &phone_id, &tablet_id, &label);
    let mut seed_rx = Receiver::new(
        seed,
        label,
        X25519KeyPair::from_bytes(
            *tablet_rederived
                .device_info()
                .exchange_keypair()
                .secret_bytes(),
        ),
        phone_ex,
        recorded_at,
    );
    let read_seed = seed_rx.read_stream(&recorded_notices, recorded_at);
    assert!(read_seed.message_keys.is_empty());
    let mut pending = StreamPending::new();
    assert!(pending.read(&recorded_contents, recorded_at).is_empty());
}

/// Done-check (§3.8): an own-device item delivered twice across a tablet
/// restart applies once (window replay guard persists across restart).
// @internal
#[test]
fn an_item_delivered_twice_across_restart_applies_once() {
    let relays = Relays::start();
    let phone_install = Install::new();
    let tablet_install = Install::new();
    let mut phone = phone_install.open(&relays);
    phone.create_identity("Alice").expect("id");
    let mut tablet = tablet_install.open(&relays);
    link_tablet(&phone, &mut tablet);
    warm_own_device_channel(&relays, &mut phone, &mut tablet);

    let mut bob_card = ContactCard::new("Bob");
    bob_card
        .add_field(ContactField::new(
            FieldType::Email,
            "Email",
            "bob@dup.invalid",
            0,
        ))
        .expect("field");
    let bob = Contact::from_exchange(
        *Identity::create("Bob", 0).signing_public_key(),
        bob_card,
        SymmetricKey::generate(),
        0,
    );
    let bob_id = bob.id().to_string();
    phone.add_contact(bob).expect("add bob");
    phone.block_contact(&bob_id).expect("block");

    for _ in 0..3 {
        publish(&relays, &mut phone);
    }
    sync(&mut tablet);
    assert!(
        tablet
            .get_contact(&bob_id)
            .expect("lookup")
            .is_some_and(|c| c.is_blocked())
    );

    // Restart the tablet and replay a sync against the same relay; StreamWindow
    // settled floor persists across restart so nothing applies a second time.
    drop(tablet);
    relays.clock.advance(Duration::from_secs(60));
    let mut tablet_reopened = tablet_install.open(&relays);
    let outcome = sync(&mut tablet_reopened);
    let received = match outcome {
        vauchi_core::api::VauchiSyncOutcome::Ok { received, .. } => received,
        other => panic!("unexpected outcome: {other:?}"),
    };
    assert_eq!(received, 0, "replayed settled items must not apply twice");
    assert!(
        tablet_reopened
            .get_contact(&bob_id)
            .expect("lookup")
            .is_some_and(|c| c.is_blocked())
    );
}

/// Done-check (§3.8): a storage commit fault during apply + StreamWindow
/// settlement leaves NEITHER committed, and the subsequent retry commits BOTH.
// @internal
#[test]
fn storage_commit_failure_between_apply_and_window_leaves_both_or_neither() {
    let mut alice = met_then_linked(link_tablet);
    let phone_id = device_id(&alice.phone);
    let before_floor = alice
        .tablet
        .storage()
        .stream()
        .load_window(&StreamDirectionId::OwnDevice(phone_id))
        .expect("win")
        .floor();

    alice
        .phone
        .add_own_field(ContactField::new(
            FieldType::Email,
            "Atomic",
            "atomic@example.invalid",
            0,
        ))
        .expect("field");
    publish(&alice.relays, &mut alice.phone);

    // Inject commit fault on tablet's prepare_runtime transaction.
    alice.tablet.storage().arm_commit_fault();
    alice
        .tablet
        .set_next_sync_allowed(std::time::Instant::now());
    let faulted = alice.tablet.sync();
    assert!(faulted.is_err(), "commit fault must fail the sync");

    let field_after_fault = alice
        .tablet
        .own_card()
        .expect("card")
        .expect("own")
        .fields()
        .iter()
        .any(|f| f.value() == "atomic@example.invalid");
    let floor_after_fault = alice
        .tablet
        .storage()
        .stream()
        .load_window(&StreamDirectionId::OwnDevice(phone_id))
        .expect("win")
        .floor();
    assert!(
        !field_after_fault,
        "rolled-back tx must not commit the synced field"
    );
    assert_eq!(
        floor_after_fault, before_floor,
        "rolled-back tx must not advance StreamWindow floor"
    );

    // Retry without fault: BOTH the field and the StreamWindow floor commit.
    sync(&mut alice.tablet);
    let field_after_retry = alice
        .tablet
        .own_card()
        .expect("card")
        .expect("own")
        .fields()
        .iter()
        .any(|f| f.value() == "atomic@example.invalid");
    let floor_after_retry = alice
        .tablet
        .storage()
        .stream()
        .load_window(&StreamDirectionId::OwnDevice(phone_id))
        .expect("win")
        .floor();
    assert!(field_after_retry, "retry must commit the field");
    assert!(
        floor_after_retry > before_floor,
        "retry must advance StreamWindow floor"
    );
}

/// Consult F1 regression: an in-flight multi-part transfer superseded by a
/// newer pending note on the same conflict key survives sender restart and
/// delivers both cleanly without byte splicing.
// @internal
#[test]
fn consult_f1_multipart_transfer_is_immutable_across_supersede_and_restart() {
    let relays = Relays::start();
    let phone_install = Install::new();
    let tablet_install = Install::new();
    let mut phone = phone_install.open(&relays);
    phone.create_identity("Alice").expect("id");
    let mut tablet = tablet_install.open(&relays);
    link_tablet(&phone, &mut tablet);
    warm_own_device_channel(&relays, &mut phone, &mut tablet);

    let bob = Contact::from_exchange(
        *Identity::create("Bob", 0).signing_public_key(),
        ContactCard::new("Bob"),
        SymmetricKey::generate(),
        0,
    );
    let bob_id = bob.id().to_string();
    phone.add_contact(bob).expect("bob");
    for _ in 0..3 {
        publish(&relays, &mut phone);
        publish(&relays, &mut tablet);
    }

    // Queue a >4 KiB multi-part personal note A (U+0001 escapes to 6 bytes in JSON).
    let note_a = format!("A{}", "\u{1}".repeat(900));
    phone.add_personal_note(&bob_id, &note_a).expect("note A");
    // Publish one tick so part 0 of transfer A is in flight, then supersede with B.
    publish(&relays, &mut phone);
    let note_b = format!("B{}", "\u{1}".repeat(900));
    phone.add_personal_note(&bob_id, &note_b).expect("note B");

    // Restart phone mid-transfer to prove InFlightTransfer is persisted durably.
    drop(phone);
    let mut phone = phone_install.open(&relays);

    let reached = sync_both_until(&relays, &mut phone, &mut tablet, 40, |_, t| {
        t.read_personal_note(&bob_id).ok().flatten().as_deref() == Some(note_b.as_str())
    });
    assert!(
        reached.is_some(),
        "superseding multi-part note B must arrive byte-for-byte after A completes"
    );
}

/// Consult F2 regression: `pending_remote_wipe` persisted in the same SQLite
/// transaction as `WipeThisDevice` survives a process crash/restart and wipes
/// the profile on the next `apply_pending_wipe()`.
// @internal
#[test]
fn consult_f2_pending_remote_wipe_survives_restart_before_apply() {
    let relays = Relays::start();
    let install = Install::new();
    let mut client = install.open(&relays);
    client.create_identity("Alice").expect("id");
    client
        .storage()
        .stream()
        .set_pending_remote_wipe()
        .expect("persist wipe flag");
    // Simulate crash before in-memory `apply_pending_wipe` runs.
    drop(client);

    let mut reopened = install.open(&relays);
    assert!(reopened.has_identity());
    let wiped = reopened.apply_pending_wipe().expect("apply pending wipe");
    assert!(wiped, "persisted remote wipe must execute after restart");
    assert!(reopened.was_wiped_by_another_device());
    assert!(!reopened.has_identity());
}

/// Consult F3 regression: 21-day expiry of a multi-part transfer + low-advance
/// ACK must NOT report completion (so `device_sync_pending` stays intact for
/// re-admission when the sibling returns).
// @internal
#[test]
fn consult_f3_expired_multipart_transfer_and_low_advance_keep_pending_row() {
    let mut sender = OwnSyncSenderState::default();
    let peer = [0x44u8; 32];
    let tid = [0x99u8; 16];
    let mut recipients = std::collections::BTreeMap::new();
    let mut in_flight = std::collections::BTreeMap::new();
    in_flight.insert(1u32, 0u16);
    in_flight.insert(2u32, 1u16);
    recipients.insert(
        peer,
        vauchi_core::notice::stream::RecipientTransferProgress {
            pending_seq: 7,
            next_part: 2,
            in_flight,
            acked_parts: 0,
        },
    );
    sender.transfers.insert(
        tid,
        vauchi_core::notice::stream::InFlightTransfer {
            transfer_id: tid,
            conflict_key: "contact:bob".into(),
            origin_seq: 7,
            payload_json: zeroize::Zeroizing::new(vec![b'x'; 5_000]),
            part_count: 2,
            started_at: 1_000,
            recipients,
        },
    );

    // Expire part 1 after 21 days -> transfer aborted for peer, NO completion.
    let changed = sender.handle_expired(&[ExpiredStreamEntry {
        direction: StreamDirectionId::OwnDevice(peer),
        sequence: 1,
        kind: KIND_SYNC_ITEM_PART,
        subject_key: [0; 16],
    }]);
    assert!(changed);
    assert!(sender.transfers.is_empty());

    // Even if a later low-advance ACK arrives with floor=10, zero completions!
    let completed = sender.apply_ack(&peer, 10, 0, 1_000 + STREAM_RETENTION_SECONDS + 10, |_| {
        false
    });
    assert!(
        completed.is_empty(),
        "expired partial transfer must never complete device_sync_pending"
    );
}

/// Consult F4 regression: two distinct source devices producing equal-revision
/// cards for the same contact with opposite passing-device clocks converge to
/// the exact same winner regardless of arrival order.
// @internal
#[test]
fn consult_f4_cross_source_card_revision_tie_break_converges_regardless_of_order() {
    let devices = own_devices(2);
    let (dev_a, dev_b, dev_c) = (&devices[0], &devices[1], &devices[2]);
    let bob = Contact::from_exchange(
        *Identity::create("Bob", 0).signing_public_key(),
        ContactCard::new("Bob"),
        SymmetricKey::generate(),
        0,
    );
    let bob_id = bob.id().to_string();
    for d in [dev_a, dev_b, dev_c] {
        d.storage().contacts().save_contact(&bob).expect("save bob");
    }

    let mut card_x = ContactCard::new("Bob");
    card_x
        .add_field(ContactField::new(
            FieldType::Email,
            "Email",
            "x@bob.invalid",
            0,
        ))
        .expect("x");
    let mut card_y = ContactCard::new("Bob");
    card_y
        .add_field(ContactField::new(
            FieldType::Email,
            "Email",
            "y@bob.invalid",
            0,
        ))
        .expect("y");

    let item_x = SyncItem::ContactCardUpdated {
        contact_id: bob_id.clone(),
        card_json: serde_json::to_string(&card_x).expect("json x"),
        timestamp: 5_000, // Newer wall clock, LOWER source_device
        source_device: Some([0x11; 32]),
        revision: Some(3),
    };
    let item_y = SyncItem::ContactCardUpdated {
        contact_id: bob_id.clone(),
        card_json: serde_json::to_string(&card_y).expect("json y"),
        timestamp: 1_000, // Older wall clock, HIGHER source_device -> deterministic winner!
        source_device: Some([0x22; 32]),
        revision: Some(3),
    };

    // dev_b receives X then Y; dev_c receives Y then X.
    carry(dev_a, dev_b, vec![item_x.clone()]);
    carry(dev_a, dev_b, vec![item_y.clone()]);
    carry(dev_a, dev_c, vec![item_y]);
    carry(dev_a, dev_c, vec![item_x]);

    let val = |d: &Vauchi| {
        d.get_contact(&bob_id)
            .expect("lookup")
            .expect("bob")
            .card()
            .fields()[0]
            .value()
            .to_string()
    };
    assert_eq!(val(dev_b), "y@bob.invalid");
    assert_eq!(val(dev_c), "y@bob.invalid");
}

/// Consult F5 regression: own-device `Receiver` entering epoch 1 queues a
/// one-shot confirmation refresh immediately, while contact `Receiver` keeps
/// its 7-day refresh cadence untouched.
// @internal
#[test]
fn consult_f5_only_own_device_receiver_issues_epoch_one_confirmation_refresh() {
    let k_a = X25519KeyPair::generate();
    let k_b = X25519KeyPair::generate();
    let k_a_pub = *k_a.public_key();
    let shared = SymmetricKey::generate();
    let label = Label::new(k_a.public_key(), k_b.public_key());

    // Contact pair: entering epoch 1 must NOT queue a second immediate refresh.
    let c_seed = seed_epoch(shared.as_bytes(), &label);
    let mut c_tx = Sender::new(
        c_seed.clone(),
        label.clone(),
        X25519KeyPair::from_bytes(*k_a.secret_bytes()),
        *k_b.public_key(),
        NOW,
    );
    let mut c_rx = Receiver::new(
        c_seed,
        label.clone(),
        X25519KeyPair::from_bytes(*k_b.secret_bytes()),
        *k_a.public_key(),
        NOW,
    );
    let r1 = c_rx.write(NOW);
    c_rx.acknowledge();
    c_tx.read(&r1, NOW);
    let o1 = c_tx.write(NOW + 60);
    c_tx.acknowledge();
    c_rx.read(&o1, NOW + 60);
    assert_eq!(c_rx.current_number(), 1);
    assert_eq!(
        c_rx.newest_number(),
        1,
        "contact receiver must not issue a second refresh on entering epoch 1"
    );
    assert_eq!(
        c_rx.wants(NOW + 120),
        0,
        "contact receiver must keep 7-day cadence after entering epoch 1"
    );

    // Own-device pair: entering epoch 1 MUST queue confirmation refresh immediately.
    let id_pk = [0x10; 32];
    let dev_a = [0x01; 32];
    let dev_b = [0x02; 32];
    let sign_a = SigningKeyPair::generate();
    let sign_b = SigningKeyPair::generate();
    let auth_tx = OwnDeviceAuth {
        identity_public: id_pk,
        sender_device_id: dev_a,
        receiver_device_id: dev_b,
        own_signing: Some(&sign_a),
        peer_signing: sign_b.public_key(),
    };
    let auth_rx = OwnDeviceAuth {
        identity_public: id_pk,
        sender_device_id: dev_a,
        receiver_device_id: dev_b,
        own_signing: Some(&sign_b),
        peer_signing: sign_a.public_key(),
    };
    let dh = k_a.diffie_hellman(k_b.public_key()).expect("dh");
    let o_seed = own_device_seed_epoch(&*dh, &id_pk, &dev_a, &dev_b, &label);
    let k_b_pub = *k_b.public_key();
    let mut o_tx = Sender::new(o_seed.clone(), label.clone(), k_a, k_b_pub, NOW);
    let mut o_rx = Receiver::new(o_seed, label, k_b, k_a_pub, NOW);
    let mut session = Session::default();
    let r1_own = o_rx.write_own(NOW, &auth_rx);
    o_rx.acknowledge();
    o_tx.read_own(&r1_own, NOW, &auth_tx);
    let o1_own = o_tx.write_own(NOW + 60, &auth_tx);
    o_tx.acknowledge();
    o_rx.read_own(&o1_own, NOW + 60, &auth_rx);
    assert_eq!(o_rx.current_number(), 1);
    assert_eq!(
        o_rx.newest_number(),
        2,
        "own-device receiver must immediately issue epoch-1 confirmation refresh"
    );
    assert!(
        o_rx.wants_own(NOW + 120) >= 2,
        "own-device receiver must immediately queue epoch-1 confirmation refresh"
    );
    // Ensure session writes the confirmation refresh cleanly within FAST slots.
    let w = session.write_with_own_auth(
        &mut [(&mut o_tx, Some(&auth_tx))],
        &mut [(&mut o_rx, Some(&auth_rx))],
        &mut [],
        FAST,
        NOW + 120,
    );
    assert_eq!(w.notices.len(), FAST.notices);
}
