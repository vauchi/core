// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Regression tests for every Slice 5s Codex review (r26120718320902014) and
//! redteam (r26120718323202245) finding.

use vauchi_core::crypto::{SigningKeyPair, X25519KeyPair};
use vauchi_core::notice::chain::PERIOD_SECONDS;
use vauchi_core::notice::direction::Receiver;
use vauchi_core::notice::pairing::open_directions;
use vauchi_core::notice::stream::{
    EnqueueRequest, OutboxError, STREAM_RETENTION_SECONDS, StreamDirectionId, StreamEnvelopeError,
    StreamOutbox, direction_label_digest,
};

const T0: u64 = 1_780_000_000;

// @internal
#[test]
fn review_f1_rt_f2_recipient_selection_terminates_without_oscillation() {
    let identity_pk = [0xAA; 32];
    let sender_id = [0x01; 32];
    let sib_a = [0x11; 32];
    let sib_b = [0x22; 32];
    let signer = SigningKeyPair::from_seed(&[0x33; 32]);
    let mut ob = StreamOutbox::new();
    ob.record_written_history(T0, 256);

    // Fill sib_b's 64 KiB bulk budget (17 * 3,840 = 65,280 B), leaving sib_b's
    // small budget completely empty and sib_a completely empty.
    for i in 0..17u8 {
        ob.enqueue_v2(
            &[sib_b],
            &identity_pk,
            &sender_id,
            &signer,
            EnqueueRequest {
                kind: 0x05,
                barrier_key: [0; 16],
                subject_key: [0; 16],
                payload: vec![i; 3_840],
                coalesce: false,
                bypass_admission: true,
            },
            T0,
        )
        .expect("fill sib_b bulk");
    }

    // 380 B is bulk for n=2 (149+380=529 > 512) and small for n=1 (125+380=505 <= 512).
    // Must terminate cleanly and admit sib_a while deferring sib_b (never oscillate 2->1->2).
    let outcome = ob
        .enqueue_v2(
            &[sib_a, sib_b],
            &identity_pk,
            &sender_id,
            &signer,
            EnqueueRequest {
                kind: 0x05,
                barrier_key: [0; 16],
                subject_key: [0; 16],
                payload: vec![0x77; 380],
                coalesce: false,
                bypass_admission: false,
            },
            T0 + 1,
        )
        .expect("terminates cleanly for sib_a");
    assert_eq!(outcome.accepted.len(), 1);
    assert_eq!(outcome.accepted[0].0, sib_a);
    assert_eq!(outcome.deferred, vec![sib_b]);
}

// @internal
#[test]
fn review_f2_rt_f1_ordinary_read_preserves_stream_key_across_checkpoint_reload() {
    let s_ex = X25519KeyPair::generate();
    let r_ex = X25519KeyPair::generate();
    let shared = [0x42; 32];
    let (mut sender, _) = open_directions(&shared, &s_ex, r_ex.public_key(), T0);
    let (_, mut receiver) = open_directions(&shared, &r_ex, s_ex.public_key(), T0);

    let key = [0x9A; 32];
    let comm = [0x5B; 31];
    sender.queue_stream_message(key, comm, true);
    let notices = sender.write_within(T0, 0, 1);
    assert_eq!(notices.len(), 1);

    // Ordinary Receiver::read must NOT consume kind-3; checkpoint save + reload preserves it.
    assert!(receiver.read(&notices, T0 + 1).is_empty());
    let saved = receiver.save().expect("save receiver");
    let mut reloaded = Receiver::load(&saved, T0 + 1).expect("reload receiver");
    let stream_rx = reloaded.read_stream(&notices, T0 + 2);
    assert_eq!(stream_rx.message_keys.len(), 1);
    assert_eq!(*stream_rx.message_keys[0].message_key, key);
    assert_eq!(stream_rx.message_keys[0].commitment, comm);
    assert!(
        reloaded
            .read_stream(&notices, T0 + 3)
            .message_keys
            .is_empty()
    );
}

// @internal
#[test]
fn review_f3_rt_f3_coupled_stream_notice_takes_sole_update_slot_before_card_update() {
    let s_ex = X25519KeyPair::generate();
    let r_ex = X25519KeyPair::generate();
    let shared = [0x55; 32];
    let signer = SigningKeyPair::generate();
    let digest = direction_label_digest(s_ex.public_key(), r_ex.public_key());
    let (mut sender, _) = open_directions(&shared, &s_ex, r_ex.public_key(), T0);
    let (_, mut receiver) = open_directions(&shared, &r_ex, s_ex.public_key(), T0);

    // Queue an uncoupled group card edit first.
    sender
        .queue_group_update(1, &[0xCC; 32], &[0xDD; 31])
        .expect("queue card update");

    // Schedule coupled stream record 0 + notice and grant ONLY 1 update slot.
    let dir = StreamDirectionId::Contact([0x12; 32]);
    let mut ob = StreamOutbox::new();
    ob.enqueue_v1(
        dir,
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
    .unwrap();
    let coupled = ob.write_coupled(&dir, T0, 1, 1, |_| true, 1);
    assert_eq!(coupled.notices.len(), 1);
    sender.queue_stream_message(
        *coupled.notices[0].message_key,
        coupled.notices[0].commitment,
        coupled.notices[0].is_small,
    );

    let emitted = sender.write_within_stream(T0, 0, 1, None);
    assert_eq!(emitted.len(), 1);
    let decoded = receiver.read_stream(&emitted, T0 + 1);
    assert!(decoded.update_keys.is_empty(), "group update must defer");
    assert_eq!(decoded.message_keys.len(), 1);
    assert_eq!(
        decoded.message_keys[0].commitment,
        coupled.notices[0].commitment
    );
}

// @internal
#[test]
fn review_f5_f6_f7_f8_and_rt_f4_f5_f6_outbox_and_reserve_regressions() {
    let identity_pk = [0xD1; 32];
    let sender_id = [0x01; 32];
    let sib = [0x22; 32];
    let sib_dir = StreamDirectionId::OwnDevice(sib);
    let signer = SigningKeyPair::from_seed(&[0x44; 32]);
    let s_ex = X25519KeyPair::generate();
    let r_ex = X25519KeyPair::generate();
    let digest = direction_label_digest(s_ex.public_key(), r_ex.public_key());

    // Review F5 / RT F5: pub_week rollover with already-acked notices still emits chunk 1.
    let mut ob_roll = StreamOutbox::new();
    ob_roll
        .enqueue_v2(
            &[sib],
            &identity_pk,
            &sender_id,
            &signer,
            EnqueueRequest {
                kind: 0x05,
                barrier_key: [0; 16],
                subject_key: [0; 16],
                payload: vec![0xAA; 700],
                coalesce: false,
                bypass_admission: false,
            },
            T0,
        )
        .unwrap();
    let w0 = ob_roll.write_coupled(&sib_dir, T0, 1, 1, |_| true, 1);
    ob_roll.acknowledge_receipt(&w0.receipt, T0);
    let t_two_weeks = T0 + 2 * PERIOD_SECONDS;
    let w_roll = ob_roll.write_coupled(&sib_dir, t_two_weeks, 1, 1, |_| true, 2);
    assert_eq!(
        w_roll.contents.len(),
        1,
        "record 0 republished after rollover"
    );
    ob_roll.acknowledge_receipt(&w_roll.receipt, t_two_weeks);
    let follow = ob_roll.write_follow_up_records(t_two_weeks, 1, 3);
    assert_eq!(
        follow.contents.len(),
        1,
        "RT-F5: chunk 1 must be emitted after pub_week rollover"
    );

    // Review F6: 4 failed V1 writes retry in a fresh publication week.
    let cdir = StreamDirectionId::Contact([0x33; 32]);
    let mut ob_v1 = StreamOutbox::new();
    ob_v1
        .enqueue_v1(
            cdir,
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
        .unwrap();
    for attempt in 1..=4u64 {
        let w = ob_v1.write_coupled(&cdir, T0 + attempt, 1, 1, |_| true, attempt);
        assert_eq!(w.contents.len(), 1);
    }
    let w_fifth_fresh_week = ob_v1.write_coupled(&cdir, t_two_weeks, 1, 1, |_| true, 5);
    assert_eq!(
        w_fifth_fresh_week.contents.len(),
        1,
        "F6: fresh pub_week resets transmission budget for failed V1 record 0"
    );

    // Review F7: failed enqueue_v2 (TooLong) must NOT erase expired entries or suppress low-advance.
    let mut ob_f7 = StreamOutbox::new();
    ob_f7
        .enqueue_v2(
            &[sib],
            &identity_pk,
            &sender_id,
            &signer,
            EnqueueRequest {
                kind: 0x05,
                barrier_key: [0; 16],
                subject_key: [0; 16],
                payload: vec![9; 16],
                coalesce: false,
                bypass_admission: false,
            },
            T0,
        )
        .unwrap();
    let t_exp = T0 + STREAM_RETENTION_SECONDS;
    let rejected = ob_f7.enqueue_v2(
        &[sib],
        &identity_pk,
        &sender_id,
        &signer,
        EnqueueRequest {
            kind: 0x05,
            barrier_key: [0; 16],
            subject_key: [0; 16],
            payload: vec![0; 4_000],
            coalesce: false,
            bypass_admission: false,
        },
        t_exp,
    );
    assert_eq!(
        rejected,
        Err(OutboxError::Envelope(StreamEnvelopeError::TooLong))
    );
    let expired = ob_f7.expire_v2(t_exp, &identity_pk, &sender_id, &signer);
    assert_eq!(
        expired.len(),
        1,
        "F7: rejected enqueue leaves expired entry intact"
    );
    assert!(
        ob_f7.has_low_advance(&sib_dir),
        "F7: expire_v2 emits kind-0x00"
    );

    // RT F4: delayed receipt from removed direction cannot ack replacement entry at seq 1.
    let mut ob_f4 = StreamOutbox::new();
    ob_f4
        .enqueue_v1(
            cdir,
            digest,
            &signer,
            EnqueueRequest {
                kind: 0x05,
                barrier_key: [0; 16],
                subject_key: [0; 16],
                payload: b"first".to_vec(),
                coalesce: false,
                bypass_admission: false,
            },
            T0,
        )
        .unwrap();
    let old = ob_f4.write_coupled(&cdir, T0, 1, 1, |_| true, 1);
    ob_f4.remove_direction(&cdir);
    ob_f4
        .enqueue_v1(
            cdir,
            digest,
            &signer,
            EnqueueRequest {
                kind: 0x05,
                barrier_key: [0; 16],
                subject_key: [0; 16],
                payload: b"replacement".to_vec(),
                coalesce: false,
                bypass_admission: false,
            },
            T0 + 1,
        )
        .unwrap();
    ob_f4.acknowledge_receipt(&old.receipt, T0 + 2);
    let repl = ob_f4.write_coupled(&cdir, T0 + 3, 1, 1, |_| true, 2);
    assert_eq!(
        repl.notices.len(),
        1,
        "RT-F4: stale receipt must not ack replacement"
    );
    assert_eq!(repl.contents.len(), 1);

    // RT F6: expire_v1 with None for own-device must not strip V2 entries before expire_v2.
    let mut ob_f6 = StreamOutbox::new();
    ob_f6
        .enqueue_v2(
            &[sib],
            &identity_pk,
            &sender_id,
            &signer,
            EnqueueRequest {
                kind: 0x05,
                barrier_key: [0; 16],
                subject_key: [0; 16],
                payload: vec![5; 16],
                coalesce: false,
                bypass_admission: false,
            },
            T0,
        )
        .unwrap();
    let v1_exp = ob_f6.expire_v1(t_exp, &|_| None);
    assert!(
        v1_exp.is_empty(),
        "RT-F6: expire_v1 leaves V2 own-device entry for expire_v2"
    );
    let v2_exp = ob_f6.expire_v2(t_exp, &identity_pk, &sender_id, &signer);
    assert_eq!(v2_exp.len(), 1);
    assert!(ob_f6.has_low_advance(&sib_dir));

    // Review F8: normal session writer (`write_within`) still enforces 96-cap on StreamAck.
    let (mut ack_sender, _) = open_directions(&[0x71; 32], &s_ex, r_ex.public_key(), T0);
    for i in 0..96u64 {
        ack_sender.queue_stream_message([i as u8; 32], [i as u8; 31], true);
        assert_eq!(ack_sender.write_within(T0 + i, 0, 1).len(), 1);
        ack_sender.acknowledge();
    }
    ack_sender.queue_stream_ack(10, 0);
    assert!(
        ack_sender.write_within(T0 + 200, 1, 0).is_empty(),
        "F8: StreamAck must not consume positions 97..128 under normal session writer"
    );
}
