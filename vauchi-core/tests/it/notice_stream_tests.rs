// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Stream slice 1a acceptance and property tests (vauchi/private#1375,
//! ordered-messages design sections 3.1-3.7 and 8.1).

use proptest::prelude::*;
use vauchi_core::crypto::{SigningKeyPair, SymmetricKey, X25519KeyPair};
use vauchi_core::identity::{DeviceInfo, DeviceNumber, DeviceRegistry, Identity};
use vauchi_core::notice::chain::PERIOD_SECONDS;
use vauchi_core::notice::content::{CHUNK_BYTES, MAX_BODY_BYTES};
use vauchi_core::notice::direction::Receiver;
use vauchi_core::notice::own_pairing::{OwnDeviceAuth, open_own_directions};
use vauchi_core::notice::pairing::open_directions;
use vauchi_core::notice::record::{Malformed, Record};
use vauchi_core::notice::seal::PLAINTEXT_BYTES;
use vauchi_core::notice::stream::{
    BULK_BUDGET_BYTES_PER_DIRECTION, ENVELOPE_V1_OVERHEAD, EnqueueRequest, KIND_LOW_ADVANCE,
    MAX_V1_PAYLOAD_BYTES, MAX_V1_SMALL_PAYLOAD_BYTES, OutboxError, PROFILE_OUTBOX_CAP,
    SMALL_BUDGET_PER_DIRECTION, SMALL_POSITIONS_RESERVE, STREAM_RETENTION_SECONDS,
    STREAM_WINDOW_WIDTH, StreamDelivery, StreamDirectionId, StreamEnvelopeError, StreamEnvelopeV1,
    StreamOutbox, StreamPending, StreamWindow, direction_label_digest,
};
use vauchi_core::storage::{Storage, StorageError};
use zeroize::Zeroizing;

const T0: u64 = 1_760_000_000;

fn contact_dir(tag: u8) -> StreamDirectionId {
    StreamDirectionId::Contact([tag; 32])
}

// @internal
#[test]
fn notice_records_kind_3_and_kind_4_round_trip_and_reject_nonzero_padding() {
    let key = Zeroizing::new([0x5Au8; 32]);
    let comm = [0xA5u8; 31];
    let msg_key = Record::MessageKey {
        message_key: key.clone(),
        commitment: comm,
    };
    let pt = msg_key.to_plaintext();
    assert_eq!(pt[0], 0x03);
    assert_eq!(Record::from_plaintext(&pt), Ok(msg_key));

    let ack = Record::StreamAck {
        floor: 42,
        bitmap: 0xDEAD_BEEF_CAFE_BABEu64,
    };
    let mut ack_pt = ack.to_plaintext();
    assert_eq!(ack_pt[0], 0x04);
    assert_eq!(
        u32::from_be_bytes(ack_pt[1..5].try_into().unwrap()),
        42,
        "floor big-endian at bytes 1..5"
    );
    assert_eq!(
        u64::from_be_bytes(ack_pt[5..13].try_into().unwrap()),
        0xDEAD_BEEF_CAFE_BABEu64,
        "bitmap big-endian at bytes 5..13"
    );
    assert!(ack_pt[13..PLAINTEXT_BYTES].iter().all(|&b| b == 0));
    assert_eq!(Record::from_plaintext(&ack_pt), Ok(ack));

    ack_pt[13] = 1;
    assert_eq!(Record::from_plaintext(&ack_pt), Err(Malformed));
}

// @internal
#[test]
fn envelope_v1_round_trips_and_rejects_adversarial_headers_before_signature() {
    assert_eq!(ENVELOPE_V1_OVERHEAD, 124);
    assert_eq!(MAX_V1_SMALL_PAYLOAD_BYTES, CHUNK_BYTES - 124);
    assert_eq!(MAX_V1_PAYLOAD_BYTES, MAX_BODY_BYTES - 124);

    let sender_sign = SigningKeyPair::generate();
    let other_sign = SigningKeyPair::generate();
    let s_ex = X25519KeyPair::generate();
    let r_ex = X25519KeyPair::generate();
    let digest = direction_label_digest(s_ex.public_key(), r_ex.public_key());
    let wrong_digest = direction_label_digest(r_ex.public_key(), s_ex.public_key());

    let env = StreamEnvelopeV1 {
        direction_label_digest: digest,
        sequence: 5,
        low: 2,
        kind: 0x05,
        barrier_key: [0x11; 16],
        subject_key: [0x22; 16],
        payload: vec![0xAB; MAX_V1_SMALL_PAYLOAD_BYTES],
    };
    assert!(env.is_small());
    let wire = env.encode_signed(&sender_sign).expect("encode");
    assert_eq!(wire.len(), CHUNK_BYTES);

    let decoded =
        StreamEnvelopeV1::decode_and_verify(&wire, &digest, &sender_sign.public_key()).expect("ok");
    assert_eq!(decoded, env);

    // Wrong signing key rejected with InvalidSignature.
    assert_eq!(
        StreamEnvelopeV1::decode_and_verify(&wire, &digest, &other_sign.public_key()),
        Err(StreamEnvelopeError::InvalidSignature)
    );

    // Adversarial header checks fail BEFORE signature verification (even with wrong key!).
    let mut bad_format = wire.clone();
    bad_format[0] = 0x09;
    assert_eq!(
        StreamEnvelopeV1::decode_and_verify(&bad_format, &digest, &other_sign.public_key()),
        Err(StreamEnvelopeError::UnknownFormat)
    );

    assert_eq!(
        StreamEnvelopeV1::decode_and_verify(&wire, &wrong_digest, &other_sign.public_key()),
        Err(StreamEnvelopeError::MismatchedDirection)
    );

    let mut zero_seq = wire.clone();
    zero_seq[17..21].copy_from_slice(&0u32.to_be_bytes());
    assert_eq!(
        StreamEnvelopeV1::decode_and_verify(&zero_seq, &digest, &other_sign.public_key()),
        Err(StreamEnvelopeError::ZeroSequence)
    );

    let mut low_gt_seq = wire.clone();
    low_gt_seq[21..25].copy_from_slice(&6u32.to_be_bytes());
    assert_eq!(
        StreamEnvelopeV1::decode_and_verify(&low_gt_seq, &digest, &other_sign.public_key()),
        Err(StreamEnvelopeError::LowExceedsSequence)
    );

    let mut trailing = wire.clone();
    trailing.push(0x00);
    assert_eq!(
        StreamEnvelopeV1::decode_and_verify(&trailing, &digest, &other_sign.public_key()),
        Err(StreamEnvelopeError::LengthMismatch)
    );

    // Kind 0x00 must carry empty payload.
    let mut bad_kind0 = StreamEnvelopeV1 {
        direction_label_digest: digest,
        sequence: 1,
        low: 1,
        kind: KIND_LOW_ADVANCE,
        barrier_key: [0; 16],
        subject_key: [0; 16],
        payload: vec![1],
    };
    assert_eq!(
        bad_kind0.encode_signed(&sender_sign),
        Err(StreamEnvelopeError::NonEmptyLowAdvance)
    );
    bad_kind0.payload.clear();
    let k0_wire = bad_kind0.encode_signed(&sender_sign).expect("k0");
    assert_eq!(
        StreamEnvelopeV1::decode_and_verify(&k0_wire, &digest, &sender_sign.public_key()),
        Ok(bad_kind0)
    );
}

// @internal
#[test]
fn window_handles_gap_behind_63_barriers_above_window_low_and_kind_0() {
    assert_eq!(STREAM_WINDOW_WIDTH, 64);
    let mut win = StreamWindow::new();
    assert_eq!(win.floor(), 1);
    assert_eq!(win.bitmap(), 0);

    // Q1 regression: receive sequences 2..=64 while sequence 1 is missing.
    for seq in 2..=64 {
        assert_eq!(
            win.check_and_settle(seq, 1, 0x03, [0; 16], [0; 16]),
            StreamDelivery::Deliver
        );
    }
    assert_eq!(win.floor(), 1);
    // Sequence 65 is at floor + 64 -> held above window when low == 1.
    assert_eq!(
        win.check_and_settle(65, 1, 0x03, [0; 16], [0; 16]),
        StreamDelivery::HeldAboveWindow
    );
    // Replaying sequence 10 returns Replay.
    assert_eq!(
        win.check_and_settle(10, 1, 0x03, [0; 16], [0; 16]),
        StreamDelivery::Replay
    );
    // Advancing low to 2 (carried on sequence 65!) collapses all 63 buffered
    // sequences AND admits sequence 65 immediately!
    assert_eq!(
        win.check_and_settle(65, 2, 0x03, [0; 16], [0; 16]),
        StreamDelivery::Deliver
    );
    assert_eq!(win.floor(), 66);
    assert_eq!(win.bitmap(), 0);

    // Barrier at sequence 70 closes subject S for sequences < 70, allows > 70.
    let subject = [0x42u8; 16];
    assert_eq!(
        win.check_and_settle(70, 66, 0x05, subject, subject),
        StreamDelivery::Deliver
    );
    assert_eq!(win.open_barriers_len(), 1);
    assert_eq!(
        win.check_and_settle(68, 66, 0x05, [0; 16], subject),
        StreamDelivery::DroppedByBarrier
    );
    // Sequence 68 was settled despite being dropped by barrier -> replay now.
    assert!(win.is_settled(68));
    assert_eq!(
        win.check_and_settle(68, 66, 0x05, [0; 16], subject),
        StreamDelivery::Replay
    );
    assert_eq!(
        win.check_and_settle(71, 66, 0x05, [0; 16], subject),
        StreamDelivery::Deliver
    );
    // Kind 0x00 settles as no-op and raises floor via low=70, pruning the barrier!
    assert_eq!(
        win.check_and_settle(72, 70, KIND_LOW_ADVANCE, [0; 16], [0; 16]),
        StreamDelivery::SettledNoOp
    );
    assert_eq!(win.floor(), 73);
    assert_eq!(win.open_barriers_len(), 0);
}

// @internal
#[test]
fn outbox_enforces_budgets_admission_coalescing_expiry_kind_0_and_record_0_coupling() {
    let mut outbox = StreamOutbox::new();
    let dir = contact_dir(1);
    let signer = SigningKeyPair::generate();
    let s_ex = X25519KeyPair::generate();
    let r_ex = X25519KeyPair::generate();
    let digest = direction_label_digest(s_ex.public_key(), r_ex.public_key());

    // Coalescing replaces an unwritten entry with the same subject key.
    let subj = [0x77; 16];
    let seq1 = outbox
        .enqueue_v1(
            dir,
            digest,
            &signer,
            EnqueueRequest {
                kind: 0x05,
                barrier_key: subj,
                subject_key: subj,
                payload: vec![1; 20],
                coalesce: true,
                bypass_admission: false,
            },
            T0,
        )
        .expect("enqueue 1");
    assert_eq!(seq1, 1);
    assert_eq!(outbox.len_for(&dir), 1);

    let seq2 = outbox
        .enqueue_v1(
            dir,
            digest,
            &signer,
            EnqueueRequest {
                kind: 0x05,
                barrier_key: subj,
                subject_key: subj,
                payload: vec![2; 20],
                coalesce: true,
                bypass_admission: false,
            },
            T0 + 1,
        )
        .expect("coalesce");
    assert_eq!(seq2, 1, "tail coalescing reuses unwritten sequence 1");
    assert_eq!(outbox.len_for(&dir), 1);

    // Record 0 is ONLY written when BOTH a content slot and notice slot + position exist.
    let none_written = outbox.write_coupled(&dir, T0 + 2, 0, 1, |_| true, 100);
    assert!(none_written.notices.is_empty());
    assert!(none_written.contents.is_empty());
    let none_written2 = outbox.write_coupled(&dir, T0 + 2, 1, 0, |_| true, 100);
    assert!(none_written2.notices.is_empty());
    assert!(none_written2.contents.is_empty());

    // Bulk message (2 records) takes record 0 with notice in batch 100; record 1
    // cannot go in an earlier batch (99) under E9, only in batch >= 100.
    let bulk_seq = outbox
        .enqueue_v1(
            dir,
            digest,
            &signer,
            EnqueueRequest {
                kind: 0x05,
                barrier_key: [0; 16],
                subject_key: [0; 16],
                payload: vec![0xCC; 700],
                coalesce: false,
                bypass_admission: false,
            },
            T0 + 3,
        )
        .expect("bulk");
    assert_eq!(bulk_seq, 2);
    let written = outbox.write_coupled(&dir, T0 + 4, 2, 2, |_| true, 100);
    assert_eq!(written.notices.len(), 2);
    assert_eq!(written.contents.len(), 2);
    outbox.acknowledge_receipt(&written.receipt, T0 + 4);

    // Follow-up record 1 of bulk_seq is blocked for batch_pub_order 99, allowed for 100.
    assert!(
        outbox
            .write_follow_up_records(T0 + 5, 2, 99)
            .contents
            .is_empty()
    );
    let follow = outbox.write_follow_up_records(T0 + 5, 2, 100);
    assert_eq!(follow.contents.len(), 1);
    outbox.acknowledge_receipt(&follow.receipt, T0 + 5);

    // 21-day expiry erases keys, raises low, and enqueues AT MOST ONE kind 0x00.
    let t_exp = T0 + STREAM_RETENTION_SECONDS + 10;
    let expired = outbox.expire_v1(t_exp, &|d| (d == dir).then_some((digest, &signer)));
    assert_eq!(expired.len(), 2);
    assert_eq!(outbox.low_for(&dir), 3);
    assert!(outbox.has_low_advance(&dir));
    assert_eq!(outbox.len_for(&dir), 1);

    // Expiring that kind 0x00 enqueues NOTHING (point 7).
    let expired2 = outbox.expire_v1(t_exp + STREAM_RETENTION_SECONDS + 1, &|d| {
        (d == dir).then_some((digest, &signer))
    });
    assert_eq!(expired2.len(), 1);
    assert!(!outbox.has_low_advance(&dir));
    assert_eq!(outbox.len_for(&dir), 0);

    // Bulk budget full NEVER refuses a small message.
    let dir2 = contact_dir(2);
    // Raise schedulable history so admission bound does not trigger before bulk budget.
    outbox.record_written_history(T0, 1_000);
    let mut bulk_bytes = 0usize;
    while bulk_bytes + 3_800 <= BULK_BUDGET_BYTES_PER_DIRECTION {
        outbox
            .enqueue_v1(
                dir2,
                digest,
                &signer,
                EnqueueRequest {
                    kind: 0x05,
                    barrier_key: [0; 16],
                    subject_key: [0; 16],
                    payload: vec![0xEE; 3_800],
                    coalesce: false,
                    bypass_admission: false,
                },
                T0 + 10,
            )
            .expect("bulk fits");
        bulk_bytes += 3_800;
    }
    assert_eq!(
        outbox.enqueue_v1(
            dir2,
            digest,
            &signer,
            EnqueueRequest {
                kind: 0x05,
                barrier_key: [0; 16],
                subject_key: [0; 16],
                payload: vec![0xEE; 3_800],
                coalesce: false,
                bypass_admission: false,
            },
            T0 + 11,
        ),
        Err(OutboxError::OutboxFull)
    );
    // Small message still admitted!
    assert!(
        outbox
            .enqueue_v1(
                dir2,
                digest,
                &signer,
                EnqueueRequest {
                    kind: 0x03,
                    barrier_key: [0; 16],
                    subject_key: [0; 16],
                    payload: vec![0x55; 40],
                    coalesce: false,
                    bypass_admission: false,
                },
                T0 + 12,
            )
            .is_ok()
    );

    // Fresh outbox enforces D6 schedulable admission floor (0.8 * 85 = 68 records).
    let mut fresh = StreamOutbox::new();
    assert_eq!(fresh.schedulable_records(T0), 68);
    assert_eq!(SMALL_BUDGET_PER_DIRECTION, 32);
    assert_eq!(PROFILE_OUTBOX_CAP, 1_024);
    let mut admitted_records = 0u64;
    for i in 0..20u8 {
        let d = contact_dir(100 + i);
        match fresh.enqueue_v1(
            d,
            digest,
            &signer,
            EnqueueRequest {
                kind: 0x05,
                barrier_key: [0; 16],
                subject_key: [0; 16],
                payload: vec![0x11; 3_800], // 8 records each
                coalesce: false,
                bypass_admission: false,
            },
            T0,
        ) {
            Ok(_) => admitted_records += 8,
            Err(OutboxError::OutboxFull) => break,
            Err(other) => panic!("unexpected error: {other:?}"),
        }
    }
    assert_eq!(
        admitted_records, 64,
        "8 * 8 = 64 <= 68, 9th (72 > 68) refused"
    );
}

// @internal
#[test]
fn sender_reserves_32_positions_for_small_messages_and_enforces_rule_e_on_kind_3() {
    assert_eq!(SMALL_POSITIONS_RESERVE, 32);
    let shared = [0x33; 32];
    let s_dev = X25519KeyPair::generate();
    let r_dev = X25519KeyPair::generate();
    let (mut sender, _) = open_directions(&shared, &s_dev, r_dev.public_key(), T0);
    let (_, mut receiver) = open_directions(&shared, &r_dev, s_dev.public_key(), T0);

    // Non-small notices (e.g. group updates / bulk) can use at most 96 positions in a period.
    assert_eq!(sender.positions_left_for_non_small(T0), 96);
    assert_eq!(sender.positions_left_for_small(T0), 128);

    for i in 0..100u32 {
        let mut key = [0u8; 32];
        key[..4].copy_from_slice(&i.to_be_bytes());
        let comm = [i as u8; 31];
        sender.queue_stream_message(key, comm, false);
    }
    let bulk_written = sender.write_within(T0, 0, 128);
    assert_eq!(
        bulk_written.len(),
        96,
        "non-small notices must stop at 96 positions, preserving 32 for small messages"
    );
    sender.acknowledge();

    // Queue 40 user-sent small stream messages: all 32 reserved positions are available!
    for i in 0..40u32 {
        let mut key = [0xFFu8; 32];
        key[..4].copy_from_slice(&i.to_be_bytes());
        let comm = [(i + 1) as u8; 31];
        sender.queue_stream_message(key, comm, true);
    }
    let small_written = sender.write_within(T0 + 1, 0, 40);
    assert_eq!(
        small_written.len(),
        32,
        "user-sent small messages must fill the 32 reserved positions"
    );
    sender.acknowledge();

    // Receiver reads all 128 kind-3 notices into StreamPending (NOT truncated to 32 like card Pending!).
    let mut all_notices = bulk_written;
    all_notices.extend(small_written);
    let events = receiver.read_stream(&all_notices, T0 + 2);
    assert_eq!(events.message_keys.len(), 128);
    let mut pending = StreamPending::new();
    for mk in &events.message_keys {
        pending.note(&mk.message_key, &mk.commitment, T0 + 2);
    }
    assert_eq!(pending.len(), 128);

    // Group updates under stream mode also stop at 96 positions so small messages keep 32.
    let (mut grp_sender, _) = open_directions(&shared, &s_dev, r_dev.public_key(), T0);
    for i in 0..100u64 {
        let mut key = [0x10u8; 32];
        key[..8].copy_from_slice(&i.to_be_bytes());
        grp_sender
            .queue_group_update(1, &key, &[i as u8; 31])
            .expect("group 1");
        let w = grp_sender.write_within_stream(T0 + i, 0, 1, None);
        if i < 96 {
            assert_eq!(w.len(), 1, "group update {i} allowed up to 96");
        } else {
            assert!(
                w.is_empty(),
                "group update {i} blocked by E10 32-position reserve"
            );
        }
        grp_sender.acknowledge();
    }
    grp_sender.queue_stream_message([0xEE; 32], [0xDD; 31], true);
    assert_eq!(
        grp_sender.write_within_stream(T0 + 200, 0, 1, None).len(),
        1,
        "user-sent small message still takes position 97 from the reserve"
    );

    // Reverse direction carries kind-4 StreamAck on control turn without UI events.
    sender.queue_stream_ack(12, 0b1010);
    let ack_notices = sender.write_within(T0 + PERIOD_SECONDS + 1, 1, 0);
    assert_eq!(ack_notices.len(), 1);
    let rx_ack = receiver.read_stream(&ack_notices, T0 + PERIOD_SECONDS + 2);
    assert_eq!(rx_ack.stream_acks.len(), 1);
    assert_eq!(rx_ack.stream_acks[0].floor, 12);
    assert_eq!(rx_ack.stream_acks[0].bitmap, 0b1010);

    // Rule E on own-device directions: kind-3 MessageKey held in epoch 0 at Sender
    // AND ignored in epoch 0 at Receiver!
    let id_pk = [0x99u8; 32];
    let s_id = [0x01u8; 32];
    let r_id = [0x02u8; 32];
    let s_own = X25519KeyPair::generate();
    let r_own = X25519KeyPair::generate();
    let s_sig = SigningKeyPair::generate();
    let r_sig = SigningKeyPair::generate();
    let (mut own_sender, _) =
        open_own_directions(&id_pk, &s_id, &s_own, &r_id, r_own.public_key(), T0).unwrap();
    let (_, mut own_receiver) =
        open_own_directions(&id_pk, &r_id, &r_own, &s_id, s_own.public_key(), T0).unwrap();
    let auth_s = OwnDeviceAuth {
        identity_public: id_pk,
        sender_device_id: s_id,
        receiver_device_id: r_id,
        own_signing: Some(&s_sig),
        peer_signing: r_sig.public_key(),
    };
    own_sender.queue_stream_message([0x44; 32], [0x55; 31], true);
    let epoch0_written = own_sender.write_within_own(T0, 2, 2, &auth_s);
    assert!(
        epoch0_written.is_empty(),
        "Rule E: own-device sender must not write kind-3 notice in epoch 0"
    );
    // Even if a seed-holder forges a kind-3 notice directly into epoch 0, own-device receiver ignores it.
    let forged = own_sender.write_within(T0, 0, 1);
    assert_eq!(forged.len(), 1);
    let auth_r = OwnDeviceAuth {
        identity_public: id_pk,
        sender_device_id: s_id,
        receiver_device_id: r_id,
        own_signing: Some(&r_sig),
        peer_signing: s_sig.public_key(),
    };
    let rx_own = own_receiver.read_own_stream(&forged, T0 + 1, &auth_r);
    assert!(
        rx_own.message_keys.is_empty(),
        "Rule E: own-device receiver must ignore kind-3 notice in epoch 0"
    );
}

// @internal
#[test]
fn storage_stream_apply_is_atomic_across_crash_duplicate_rekey_and_revocation() {
    let key = SymmetricKey::generate();
    let storage = Storage::in_memory(key).expect("storage");
    let dir = contact_dir(0xAB);

    // First apply commits handler side effect AND window update together.
    let mut applied_count = 0usize;
    let outcome = storage
        .stream()
        .apply_message_atomically(&dir, 1, 1, 0x03, [0; 16], [0; 16], || {
            applied_count += 1;
            Ok(())
        })
        .expect("apply 1");
    assert_eq!(outcome, StreamDelivery::Deliver);
    assert_eq!(applied_count, 1);

    // Duplicate delivery across fresh load applies zero additional times.
    let dup = storage
        .stream()
        .apply_message_atomically(&dir, 1, 1, 0x03, [0; 16], [0; 16], || {
            applied_count += 1;
            Ok(())
        })
        .expect("dup");
    assert_eq!(dup, StreamDelivery::Replay);
    assert_eq!(applied_count, 1);

    // CC-27 rollback: handler failure rolls back BOTH handler write AND window update!
    let err = storage
        .stream()
        .apply_message_atomically(&dir, 2, 1, 0x03, [0; 16], [0; 16], || {
            Err(StorageError::InvalidData("injected handler fault".into()))
        });
    assert!(err.is_err());
    let win_after_fault = storage.stream().load_window(&dir).expect("load");
    assert_eq!(
        win_after_fault.floor(),
        2,
        "window must NOT advance past sequence 2 when handler fails"
    );
    assert!(!win_after_fault.is_settled(2));

    // Rekey preserves encrypted stream states; sibling revocation erases only revoked sibling's rows.
    let (identity, mut registry, tablet_id) = setup_two_device_registry(&storage);

    let own_dir = StreamDirectionId::OwnDevice(tablet_id);
    storage
        .stream()
        .apply_message_atomically(&own_dir, 1, 1, 0x05, [0; 16], [0; 16], || Ok(()))
        .expect("own apply");
    assert_eq!(storage.stream().load_window(&own_dir).unwrap().floor(), 2);

    // Revoke tablet -> its stream state is erased atomically in save_device_registry,
    // while contact stream state survives.
    registry
        .revoke_device(&tablet_id, identity.signing_keypair(), T0 + 1)
        .expect("revoke");
    storage
        .device()
        .save_device_registry(&registry)
        .expect("save revoked");
    assert_eq!(storage.stream().load_window(&own_dir).unwrap().floor(), 1);
    assert_eq!(storage.stream().load_window(&dir).unwrap().floor(), 2);
}

fn setup_two_device_registry(storage: &Storage) -> (Identity, DeviceRegistry, [u8; 32]) {
    let identity = Identity::create("Alice", T0);
    let phone = identity.device_info().to_registered(identity.master_seed());
    let tablet_dev = DeviceInfo::derive(
        identity.master_seed(),
        DeviceNumber::from_u32(1),
        "Tablet".into(),
        T0,
    );
    let tablet = tablet_dev.to_registered(identity.master_seed());
    let tablet_id = tablet.device_id;
    let mut registry = DeviceRegistry::new(phone, identity.signing_keypair());
    registry
        .add_device(tablet, identity.signing_keypair())
        .expect("add tablet");
    storage
        .device()
        .save_device_registry(&registry)
        .expect("save reg");
    (identity, registry, tablet_id)
}

// @internal
#[test]
fn review_and_redteam_stream_1a_regressions() {
    let key = SymmetricKey::generate();
    let storage = Storage::in_memory(key).expect("storage");
    let signer = SigningKeyPair::generate();
    let s_ex = X25519KeyPair::generate();
    let r_ex = X25519KeyPair::generate();
    let digest = direction_label_digest(s_ex.public_key(), r_ex.public_key());

    // Review F1: revoking a sibling also removes its entries from the durable outbox.
    let (identity, mut registry, tablet_id) = setup_two_device_registry(&storage);

    let own_dir = StreamDirectionId::OwnDevice(tablet_id);
    let contact_d = contact_dir(0xCD);
    let mut outbox_snap = storage.stream().load_outbox_snapshot().expect("load snap");
    outbox_snap
        .outbox
        .enqueue_v1(
            own_dir,
            digest,
            &signer,
            EnqueueRequest {
                kind: 0x05,
                barrier_key: [0; 16],
                subject_key: [0; 16],
                payload: vec![1; 16],
                coalesce: false,
                bypass_admission: false,
            },
            T0,
        )
        .expect("enqueue own");
    outbox_snap
        .outbox
        .enqueue_v1(
            contact_d,
            digest,
            &signer,
            EnqueueRequest {
                kind: 0x05,
                barrier_key: [0; 16],
                subject_key: [0; 16],
                payload: vec![2; 16],
                coalesce: false,
                bypass_admission: false,
            },
            T0,
        )
        .expect("enqueue contact");
    storage
        .stream()
        .save_outbox_cas(&outbox_snap)
        .expect("save cas");

    registry
        .revoke_device(&tablet_id, identity.signing_keypair(), T0 + 1)
        .expect("revoke");
    storage
        .device()
        .save_device_registry(&registry)
        .expect("save revoked");
    let reloaded = storage.stream().load_outbox().expect("reload");
    assert_eq!(
        reloaded.len_for(&own_dir),
        0,
        "F1: revoked sibling's outbox entries must be erased atomically"
    );
    assert_eq!(reloaded.len_for(&contact_d), 1);

    // Review F3 / Redteam F3: stale outbox save fails with NoticeMoved instead of clobbering.
    let mut snap_a = storage.stream().load_outbox_snapshot().expect("snap a");
    let mut snap_b = storage.stream().load_outbox_snapshot().expect("snap b");
    snap_a
        .outbox
        .enqueue_v1(
            contact_dir(0xA1),
            digest,
            &signer,
            EnqueueRequest {
                kind: 0x03,
                barrier_key: [0; 16],
                subject_key: [0; 16],
                payload: vec![0xAA; 10],
                coalesce: false,
                bypass_admission: false,
            },
            T0,
        )
        .expect("a");
    snap_b
        .outbox
        .enqueue_v1(
            contact_dir(0xB2),
            digest,
            &signer,
            EnqueueRequest {
                kind: 0x03,
                barrier_key: [0; 16],
                subject_key: [0; 16],
                payload: vec![0xBB; 10],
                coalesce: false,
                bypass_admission: false,
            },
            T0,
        )
        .expect("b");
    storage.stream().save_outbox_cas(&snap_a).expect("save a");
    assert!(
        matches!(
            storage.stream().save_outbox_cas(&snap_b),
            Err(StorageError::NoticeMoved)
        ),
        "F3: stale outbox snapshot must fail with NoticeMoved"
    );

    // Review F2 / Redteam F2: acknowledging session B must NOT ack failed session A.
    let mut ob2 = StreamOutbox::new();
    let da = contact_dir(10);
    let db = contact_dir(11);
    let req_small = EnqueueRequest {
        kind: 0x03,
        barrier_key: [0; 16],
        subject_key: [0; 16],
        payload: vec![7; 12],
        coalesce: false,
        bypass_admission: false,
    };
    ob2.enqueue_v1(da, digest, &signer, req_small.clone(), T0)
        .unwrap();
    ob2.enqueue_v1(db, digest, &signer, req_small, T0).unwrap();
    let failed_a = ob2.write_coupled(&da, T0 + 1, 1, 1, |_| true, 1);
    assert_eq!(failed_a.contents.len(), 1);
    // Session A failed -> do NOT acknowledge `failed_a.receipt`.
    let ok_b = ob2.write_coupled(&db, T0 + 2, 1, 1, |_| true, 2);
    assert_eq!(ok_b.contents.len(), 1);
    ob2.acknowledge_receipt(&ok_b.receipt, T0 + 2);
    let retry_a = ob2.write_coupled(&da, T0 + 3, 1, 1, |_| true, 3);
    assert_eq!(
        retry_a.contents.len(),
        1,
        "F2: failed session A must still retry record 0 after session B succeeds"
    );

    // Review F4 + F5 / Redteam F1: sender.wants counts stream work, and receiver.read
    // preserves kind-3 and kind-4 notices for stream consumers.
    let shared = [0x44; 32];
    let (mut sender, _) = open_directions(&shared, &s_ex, r_ex.public_key(), T0);
    let (_, mut receiver) = open_directions(&shared, &r_ex, s_ex.public_key(), T0);
    sender.queue_stream_message([0x11; 32], [0x22; 31], true);
    sender.queue_stream_ack(5, 0b110);
    let wants = sender.wants(T0);
    assert_eq!(
        wants.update, 1,
        "F5: queued stream message requests update slot"
    );
    assert_eq!(
        wants.control, 1,
        "F5: queued stream ack requests control slot"
    );
    let notices = sender.write_within(T0, wants.control, wants.update);
    assert_eq!(notices.len(), 2);
    let _updates = receiver.read(&notices, T0 + 1);
    // Stream 5s Review F2 / RT F1: ordinary `read` must NOT consume kind-3/4 chain
    // positions so stream keys and acks survive a Receiver checkpoint save/load!
    let saved_rx = receiver.save().expect("save receiver");
    let mut reloaded_rx = Receiver::load(&saved_rx, T0 + 1).expect("reload receiver");
    let stream_rx = reloaded_rx.read_stream(&notices, T0 + 2);
    assert_eq!(
        stream_rx.message_keys.len(),
        1,
        "F4/5s-F2: kind-3 message key survives ordinary read + checkpoint reload"
    );
    assert_eq!(
        stream_rx.stream_acks,
        vec![vauchi_core::notice::direction::StreamAckRead {
            floor: 5,
            bitmap: 0b110,
        }],
        "F4/5s-F2: kind-4 stream ack survives ordinary read + checkpoint reload"
    );
    assert!(
        reloaded_rx
            .read_stream(&notices, T0 + 3)
            .message_keys
            .is_empty(),
        "replaying already-consumed kind-3 notice yields nothing"
    );

    // Review F6 / Redteam F5: HeldAboveWindow persists low advancement in StreamStore.
    let held_dir = contact_dir(0xF6);
    let held_outcome = storage
        .stream()
        .apply_message_atomically(&held_dir, 66, 2, 0x05, [0; 16], [0; 16], || Ok(()))
        .expect("held apply");
    assert_eq!(held_outcome, StreamDelivery::HeldAboveWindow);
    assert_eq!(
        storage.stream().load_window(&held_dir).unwrap().floor(),
        2,
        "F6: floor advance from held-above-window message must persist"
    );

    // Review F7 / Redteam F6: StreamAck must NOT consume the 32 positions reserved for small messages.
    let (mut res_sender, _) = open_directions(&shared, &s_ex, r_ex.public_key(), T0);
    for i in 0..96u32 {
        let mut k = [0u8; 32];
        k[..4].copy_from_slice(&i.to_be_bytes());
        res_sender.queue_stream_message(k, [i as u8; 31], false);
    }
    assert_eq!(res_sender.write_within_stream(T0, 0, 96, None).len(), 96);
    res_sender.queue_stream_ack(9, 0);
    for i in 0..32u32 {
        let mut k = [0xAAu8; 32];
        k[..4].copy_from_slice(&i.to_be_bytes());
        res_sender.queue_stream_message(k, [i as u8; 31], true);
    }
    let burst = res_sender.write_within_stream(T0 + 1, 1, 32, None);
    assert_eq!(
        res_sender.last_written().update,
        32,
        "F7: all 32 small-message reserve slots must survive a queued ACK"
    );
    assert_eq!(burst.len(), 32);

    // Review F8: u32::MAX settles once and replays thereafter.
    let mut max_win = StreamWindow::new();
    assert_eq!(
        max_win.check_and_settle(u32::MAX, u32::MAX, 0x05, [0; 16], [0; 16]),
        StreamDelivery::Deliver
    );
    assert_eq!(
        max_win.check_and_settle(u32::MAX, u32::MAX, 0x05, [0; 16], [0; 16]),
        StreamDelivery::Replay,
        "F8: u32::MAX must never deliver twice"
    );

    // Redteam F4: coalescing does not strand a retained message above R's 64-wide window.
    let mut ob4 = StreamOutbox::new();
    ob4.record_written_history(T0, 1_000);
    let dc = contact_dir(0xF4);
    let s1 = ob4
        .enqueue_v1(
            dc,
            digest,
            &signer,
            EnqueueRequest {
                kind: 0x03,
                barrier_key: [0; 16],
                subject_key: [0; 16],
                payload: vec![1; 8],
                coalesce: false,
                bypass_admission: false,
            },
            T0,
        )
        .unwrap();
    assert_eq!(s1, 1);
    let subj = [0x55; 16];
    let mut last_seq = 0;
    for i in 0..66u8 {
        last_seq = ob4
            .enqueue_v1(
                dc,
                digest,
                &signer,
                EnqueueRequest {
                    kind: 0x05,
                    barrier_key: subj,
                    subject_key: subj,
                    payload: vec![i; 8],
                    coalesce: true,
                    bypass_admission: false,
                },
                T0 + u64::from(i),
            )
            .unwrap();
    }
    // Tail unwritten coalescing reuses sequence 2 (zero phantom gaps)!
    assert_eq!(
        last_seq, 2,
        "RT-F4: tail coalescing reuses unwritten sequence"
    );
    // Even with interleaved subjects creating a >64 gap, ensure_low_advance_v1 unblocks it.
    let mut ob_gap = StreamOutbox::new();
    ob_gap.record_written_history(T0, 1_000);
    ob_gap
        .enqueue_v1(
            dc,
            digest,
            &signer,
            EnqueueRequest {
                kind: 0x03,
                barrier_key: [0; 16],
                subject_key: [0; 16],
                payload: vec![1; 8],
                coalesce: false,
                bypass_admission: false,
            },
            T0,
        )
        .unwrap();
    for i in 0..65u8 {
        // Alternate two subjects so neither is the tail when the other coalesces.
        let sk = if i % 2 == 0 { [0xA1; 16] } else { [0xA2; 16] };
        ob_gap
            .enqueue_v1(
                dc,
                digest,
                &signer,
                EnqueueRequest {
                    kind: 0x05,
                    barrier_key: sk,
                    subject_key: sk,
                    payload: vec![i; 8],
                    coalesce: true,
                    bypass_admission: false,
                },
                T0 + u64::from(i),
            )
            .unwrap();
    }
    ob_gap.apply_ack(&dc, 2, 0);
    ob_gap.ensure_low_advance_v1(T0 + 100, &|d| (d == dc).then_some((digest, &signer)));
    assert!(
        ob_gap.has_low_advance(&dc),
        "RT-F4: stranded above-window entry triggers a kind-0x00 low-advance"
    );
}

#[derive(Debug, Clone)]
enum StreamOp {
    Enqueue { barrier: bool, subject: u8 },
    Deliver(usize),
    Ack,
    AdvanceClock(u64),
}

fn stream_op_strategy() -> impl Strategy<Value = StreamOp> {
    prop_oneof![
        (any::<bool>(), 0u8..4)
            .prop_map(|(barrier, subject)| StreamOp::Enqueue { barrier, subject }),
        (0usize..12).prop_map(StreamOp::Deliver),
        Just(StreamOp::Ack),
        (1u64..(8 * 86_400)).prop_map(StreamOp::AdvanceClock),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    // @internal
    #[test]
    fn proptest_stream_invariants_hold_under_reorder_duplicate_loss_and_expiry(
        ops in prop::collection::vec(stream_op_strategy(), 1..60)
    ) {
        let mut outbox = StreamOutbox::new();
        outbox.record_written_history(T0, 1_000);
        let mut window = StreamWindow::new();
        let dir = contact_dir(7);
        let signer = SigningKeyPair::generate();
        let s_ex = X25519KeyPair::generate();
        let r_ex = X25519KeyPair::generate();
        let digest = direction_label_digest(s_ex.public_key(), r_ex.public_key());

        let mut now = T0;
        let mut in_flight: Vec<Vec<u8>> = Vec::new();
        let mut applied_seqs = std::collections::BTreeSet::new();
        let mut highest_barrier: std::collections::BTreeMap<[u8; 16], u32> =
            std::collections::BTreeMap::new();
        let mut enqueued_seqs = Vec::new();

        for op in ops {
            match op {
                StreamOp::Enqueue { barrier, subject } => {
                    let subj_key = if subject == 0 { [0; 16] } else { [subject; 16] };
                    let barr_key = if barrier && subject != 0 { subj_key } else { [0; 16] };
                    if let Ok(seq) = outbox.enqueue_v1(
                        dir,
                        digest,
                        &signer,
                        EnqueueRequest {
                            kind: 0x05,
                            barrier_key: barr_key,
                            subject_key: subj_key,
                            payload: vec![subject; 16],
                            coalesce: false,
                            bypass_admission: false,
                        },
                        now,
                    ) {
                        enqueued_seqs.push(seq);
                        if let Some(wire) = outbox.encoded_body(&dir, seq) {
                            in_flight.push(wire.to_vec());
                        }
                    }
                }
                StreamOp::Deliver(idx) => {
                    if in_flight.is_empty() {
                        continue;
                    }
                    let wire = &in_flight[idx % in_flight.len()];
                    let env = StreamEnvelopeV1::decode_and_verify(wire, &digest, &signer.public_key())
                        .expect("valid signed envelope");
                    let decision = window.check_and_settle(
                        env.sequence,
                        env.low,
                        env.kind,
                        env.barrier_key,
                        env.subject_key,
                    );
                    if decision == StreamDelivery::Deliver {
                        // Invariant 1: every sequence applies at most once.
                        prop_assert!(applied_seqs.insert(env.sequence));
                        // Invariant 3: no message of a subject applies after a higher barrier.
                        if env.subject_key != [0; 16]
                            && let Some(&b_seq) = highest_barrier.get(&env.subject_key)
                        {
                            prop_assert!(env.sequence >= b_seq);
                        }
                        if env.barrier_key != [0; 16] {
                            let entry = highest_barrier.entry(env.barrier_key).or_insert(0);
                            *entry = (*entry).max(env.sequence);
                        }
                    }
                }
                StreamOp::Ack => {
                    outbox.apply_ack(&dir, window.floor(), window.bitmap());
                }
                StreamOp::AdvanceClock(dt) => {
                    now = now.saturating_add(dt);
                    outbox.expire_v1(now, &|d| (d == dir).then_some((digest, &signer)));
                    // Invariant 4: no retained entry outlives 21-day retention.
                    prop_assert!(outbox.oldest_age_seconds(now) < STREAM_RETENTION_SECONDS);
                }
            }
        }
        // Deliver remaining retained messages and ack -> every enqueued sequence
        // either applied, was dropped by a barrier, or fell below outbox low.
        let final_low = outbox.low_for(&dir);
        for wire in &in_flight {
            let env = StreamEnvelopeV1::decode_and_verify(wire, &digest, &signer.public_key())
                .expect("valid");
            let _ = window.check_and_settle(
                env.sequence,
                env.low.max(final_low),
                env.kind,
                env.barrier_key,
                env.subject_key,
            );
        }
        for seq in enqueued_seqs {
            prop_assert!(
                window.is_settled(seq) || seq < final_low || seq >= window.floor() + STREAM_WINDOW_WIDTH
            );
        }
    }
}
