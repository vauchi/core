// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Slice 5s acceptance tests: seal-once stream envelope `format = 2`,
//! independent Python test vectors, shared-body multi-recipient outbox,
//! offline sibling isolation, and Rule E interaction (vauchi/private#1486,
//! own-device carriage design section 3.3).

use serde_json::Value;
use vauchi_core::crypto::{PublicKey, SigningKeyPair, SymmetricKey, X25519KeyPair};
use vauchi_core::identity::{DeviceInfo, DeviceNumber, DeviceRegistry, Identity};
use vauchi_core::notice::chain::PERIOD_SECONDS;
use vauchi_core::notice::content::{CHUNK_BYTES, record_count};
use vauchi_core::notice::direction::{Receiver, Sender};
use vauchi_core::notice::own_pairing::{OwnDeviceAuth, open_own_directions};
use vauchi_core::notice::stream::{
    ENVELOPE_V2_FIXED_OVERHEAD, ENVELOPE_V2_PER_RECIPIENT, EnqueueRequest, KIND_LOW_ADVANCE,
    MAX_STREAM_RECIPIENTS, OutboxError, RecipientSlot, SMALL_BUDGET_PER_DIRECTION,
    STREAM_RETENTION_SECONDS, StreamDelivery, StreamDirectionId, StreamEnvelopeError,
    StreamEnvelopeV1, StreamEnvelopeV2, StreamOutbox, StreamPending, StreamWindow,
    direction_label_digest, envelope_v2_overhead, max_v2_payload_bytes, max_v2_small_payload_bytes,
    recipient_tag,
};
use vauchi_core::storage::Storage;

const VECTORS_JSON: &str = include_str!("../fixtures/test-vectors/notice-stream-vectors-v1.json");
const T0: u64 = 1_780_000_000;

fn unhex(s: &str) -> Vec<u8> {
    assert_eq!(s.len() % 2, 0, "hex string must have even length");
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("valid hex"))
        .collect()
}

fn unhex_arr<const N: usize>(s: &str) -> [u8; N] {
    let bytes = unhex(s);
    bytes.try_into().expect("expected exact array length")
}

fn json_str<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key)
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("missing string field {key}"))
}

fn make_own_pair(
    identity_pk: [u8; 32],
    sender_id: [u8; 32],
    receiver_id: [u8; 32],
    now: u64,
) -> (Sender, Receiver, Sender, Receiver) {
    let s_ex = X25519KeyPair::generate();
    let r_ex = X25519KeyPair::generate();
    let (s_to_r, r_from_r_ignored) = open_own_directions(
        &identity_pk,
        &sender_id,
        &s_ex,
        &receiver_id,
        r_ex.public_key(),
        now,
    )
    .expect("open sender side");
    let (r_to_s, r_from_s) = open_own_directions(
        &identity_pk,
        &receiver_id,
        &r_ex,
        &sender_id,
        s_ex.public_key(),
        now,
    )
    .expect("open receiver side");
    (s_to_r, r_from_s, r_to_s, r_from_r_ignored)
}

fn make_own_auth<'a>(
    identity_public: [u8; 32],
    sender_device_id: [u8; 32],
    receiver_device_id: [u8; 32],
    own_signing: &'a SigningKeyPair,
    peer_signing: &SigningKeyPair,
) -> OwnDeviceAuth<'a> {
    OwnDeviceAuth {
        identity_public,
        sender_device_id,
        receiver_device_id,
        own_signing: Some(own_signing),
        peer_signing: peer_signing.public_key(),
    }
}

/// Completes the two-refresh own-device handshake (`t_start` -> `t_start + PERIOD_SECONDS`)
/// so `s_to_r` switches `writes_in` from seed epoch 0 to epoch 1.
fn open_epoch_1_own_pair(
    s_to_r: &mut Sender,
    r_from_s: &mut Receiver,
    auth_s: &OwnDeviceAuth<'_>,
    auth_r: &OwnDeviceAuth<'_>,
    t_start: u64,
) -> u64 {
    let refresh_0 = r_from_s.write_own(t_start, auth_r);
    r_from_s.acknowledge();
    s_to_r.read_own(&refresh_0, t_start, auth_s);
    let opening_notices = s_to_r.write_within_own(t_start, 4, 0, auth_s);
    assert!(
        !opening_notices.is_empty(),
        "sender should emit signed opening after reading receiver refresh"
    );
    s_to_r.acknowledge();

    let _ = r_from_s.read_own_stream(&opening_notices, t_start, auth_r);
    let t_epoch1 = t_start + PERIOD_SECONDS;
    let confirm_refresh = r_from_s.write_own(t_epoch1, auth_r);
    r_from_s.acknowledge();
    assert!(
        !confirm_refresh.is_empty(),
        "receiver emits epoch-1 confirmation refresh"
    );
    s_to_r.read_own(&confirm_refresh, t_epoch1, auth_s);
    t_epoch1
}

// @internal
#[test]
fn stream_vectors_v1_format_1_and_format_2_match_independent_python_reference() {
    let root: Value = serde_json::from_str(VECTORS_JSON).expect("valid vectors json");

    // --- Format 1 ---
    let f1 = &root["format_1"];
    let sender_ex = unhex_arr::<32>(json_str(f1, "sender_exchange_pk"));
    let receiver_ex = unhex_arr::<32>(json_str(f1, "receiver_exchange_pk"));
    let expected_digest = unhex_arr::<16>(json_str(f1, "direction_label_digest"));
    assert_eq!(
        direction_label_digest(&sender_ex, &receiver_ex),
        expected_digest
    );

    let v1_signer = SigningKeyPair::from_seed(&unhex_arr::<32>(json_str(f1, "signer_seed")));
    let v1_pub = PublicKey::from_bytes(unhex_arr::<32>(json_str(f1, "signer_public")));
    assert_eq!(v1_signer.public_key(), v1_pub);

    for case_name in ["valid_small", "valid_low_advance"] {
        let case = &f1[case_name];
        let env = StreamEnvelopeV1 {
            direction_label_digest: expected_digest,
            sequence: case["sequence"].as_u64().unwrap() as u32,
            low: case["low"].as_u64().unwrap() as u32,
            kind: case["kind"].as_u64().unwrap() as u8,
            barrier_key: unhex_arr::<16>(json_str(case, "barrier_key")),
            subject_key: unhex_arr::<16>(json_str(case, "subject_key")),
            payload: unhex(json_str(case, "payload")),
        };
        let wire = env.encode_signed(&v1_signer).expect("v1 encode");
        assert_eq!(
            wire,
            unhex(json_str(case, "wire")),
            "v1 {case_name} wire must match Python vector byte-for-byte"
        );
        let decoded =
            StreamEnvelopeV1::decode_and_verify(&wire, &expected_digest, &v1_pub).expect("decode");
        assert_eq!(decoded, env);
    }

    let f1_adv = &f1["adversarial"];
    assert_eq!(
        StreamEnvelopeV1::decode_and_verify(
            &unhex(json_str(f1_adv, "wrong_format")),
            &expected_digest,
            &v1_pub,
        ),
        Err(StreamEnvelopeError::UnknownFormat)
    );
    assert_eq!(
        StreamEnvelopeV1::decode_and_verify(
            &unhex(json_str(f1_adv, "bad_signature")),
            &expected_digest,
            &v1_pub,
        ),
        Err(StreamEnvelopeError::InvalidSignature)
    );
    assert_eq!(
        StreamEnvelopeV1::decode_and_verify(
            &unhex(json_str(f1_adv, "trailing_byte")),
            &expected_digest,
            &v1_pub,
        ),
        Err(StreamEnvelopeError::LengthMismatch)
    );
    assert_eq!(
        StreamEnvelopeV1::decode_and_verify(
            &unhex(json_str(f1_adv, "truncated")),
            &expected_digest,
            &v1_pub,
        ),
        Err(StreamEnvelopeError::LengthMismatch)
    );

    // --- Format 2 ---
    let f2 = &root["format_2"];
    let identity_pk = unhex_arr::<32>(json_str(f2, "identity_public"));
    let sender_dev_id = unhex_arr::<32>(json_str(f2, "sender_device_id"));
    let expected_sender_tag = unhex_arr::<16>(json_str(f2, "sender_tag"));
    assert_eq!(
        recipient_tag(&identity_pk, &sender_dev_id),
        expected_sender_tag
    );

    let v2_signer = SigningKeyPair::from_seed(&unhex_arr::<32>(json_str(f2, "signer_seed")));
    let v2_pub = PublicKey::from_bytes(unhex_arr::<32>(json_str(f2, "signer_public")));
    assert_eq!(v2_signer.public_key(), v2_pub);

    let siblings: Vec<([u8; 32], [u8; 16])> = f2["siblings_sorted"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| {
            let dev = unhex_arr::<32>(json_str(s, "device_id"));
            let tag = unhex_arr::<16>(json_str(s, "recipient_tag"));
            assert_eq!(recipient_tag(&identity_pk, &dev), tag);
            (dev, tag)
        })
        .collect();
    let unlisted_dev = unhex_arr::<32>(json_str(f2, "unlisted_device_id"));
    assert_eq!(
        recipient_tag(&identity_pk, &unlisted_dev),
        unhex_arr::<16>(json_str(f2, "unlisted_tag"))
    );

    for case_name in [
        "valid_1_recipient",
        "valid_4_recipients",
        "valid_9_recipients_max_small",
        "valid_low_advance",
    ] {
        let case = &f2[case_name];
        let recipients: Vec<RecipientSlot> = case["recipients"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| RecipientSlot {
                recipient_tag: unhex_arr::<16>(json_str(r, "recipient_tag")),
                sequence: r["sequence"].as_u64().unwrap() as u32,
                low: r["low"].as_u64().unwrap() as u32,
            })
            .collect();
        let env = StreamEnvelopeV2 {
            kind: case["kind"].as_u64().unwrap() as u8,
            barrier_key: unhex_arr::<16>(json_str(case, "barrier_key")),
            subject_key: unhex_arr::<16>(json_str(case, "subject_key")),
            recipients: recipients.clone(),
            payload: unhex(json_str(case, "payload")),
        };
        let wire = env
            .encode_signed(&identity_pk, &sender_dev_id, &v2_signer)
            .expect("v2 encode");
        assert_eq!(
            wire,
            unhex(json_str(case, "wire")),
            "v2 {case_name} wire must match Python vector byte-for-byte"
        );
        assert_eq!(wire.len(), case["wire_len"].as_u64().unwrap() as usize);

        // Every listed sibling decodes and gets its exact (sequence, low).
        for (idx, slot) in recipients.iter().enumerate() {
            let (dev_id, _) = siblings[idx];
            let opened = StreamEnvelopeV2::decode_and_verify(
                &wire,
                &identity_pk,
                &sender_dev_id,
                &dev_id,
                &v2_pub,
            )
            .expect("listed sibling decodes");
            assert_eq!(opened.envelope, env);
            assert_eq!(opened.my_sequence, slot.sequence);
            assert_eq!(opened.my_low, slot.low);
        }

        // Unlisted sibling is refused before signature check (even with bogus pubkey).
        let wrong_pub = SigningKeyPair::from_seed(&[0xEE; 32]).public_key();
        assert_eq!(
            StreamEnvelopeV2::decode_and_verify(
                &wire,
                &identity_pk,
                &sender_dev_id,
                &unlisted_dev,
                &wrong_pub,
            ),
            Err(StreamEnvelopeError::RecipientNotFound)
        );
    }

    // Wrong identity or wrong sender device fails signature check (domain-bound transcript).
    let valid_1_wire = unhex(json_str(&f2["valid_1_recipient"], "wire"));
    let wrong_identity = [0x99; 32];
    let wrong_sender = [0x88; 32];
    // Changing identity changes recipient_tag so RecipientNotFound triggers first;
    // changing sender_dev_id keeps recipient_tag matching and fails signature check.
    assert_eq!(
        StreamEnvelopeV2::decode_and_verify(
            &valid_1_wire,
            &wrong_identity,
            &sender_dev_id,
            &siblings[0].0,
            &v2_pub,
        ),
        Err(StreamEnvelopeError::RecipientNotFound)
    );
    assert_eq!(
        StreamEnvelopeV2::decode_and_verify(
            &valid_1_wire,
            &identity_pk,
            &wrong_sender,
            &siblings[0].0,
            &v2_pub,
        ),
        Err(StreamEnvelopeError::InvalidSignature)
    );

    // DC-01 adversarial vectors: pass a WRONG verifying key to prove structural
    // rejections fire BEFORE signature verification!
    let wrong_pub = SigningKeyPair::from_seed(&[0xAB; 32]).public_key();
    let f2_adv = &f2["adversarial"];
    let dc01_cases = [
        (
            "recipient_count_zero",
            StreamEnvelopeError::InvalidRecipientCount,
        ),
        (
            "recipient_count_ten",
            StreamEnvelopeError::InvalidRecipientCount,
        ),
        (
            "unsorted_recipients",
            StreamEnvelopeError::UnsortedOrDuplicateRecipients,
        ),
        (
            "duplicate_recipient_tag",
            StreamEnvelopeError::UnsortedOrDuplicateRecipients,
        ),
        (
            "sender_in_recipients",
            StreamEnvelopeError::SenderInRecipients,
        ),
        ("zero_sequence", StreamEnvelopeError::ZeroSequence),
        (
            "low_exceeds_sequence",
            StreamEnvelopeError::LowExceedsSequence,
        ),
        (
            "non_empty_low_advance",
            StreamEnvelopeError::NonEmptyLowAdvance,
        ),
        ("trailing_byte", StreamEnvelopeError::LengthMismatch),
        ("truncated", StreamEnvelopeError::LengthMismatch),
    ];
    for (name, expected_err) in dc01_cases {
        let bytes = unhex(json_str(f2_adv, name));
        assert_eq!(
            StreamEnvelopeV2::decode_and_verify(
                &bytes,
                &identity_pk,
                &sender_dev_id,
                &siblings[0].0,
                &wrong_pub,
            ),
            Err(expected_err),
            "DC-01 case {name} must fail structurally before signature verify"
        );
    }
    assert_eq!(
        StreamEnvelopeV2::decode_and_verify(
            &unhex(json_str(f2_adv, "bad_signature")),
            &identity_pk,
            &sender_dev_id,
            &siblings[0].0,
            &v2_pub,
        ),
        Err(StreamEnvelopeError::InvalidSignature)
    );
}

// @internal
#[test]
fn format_2_overhead_and_small_message_budget_at_2_5_and_10_devices() {
    assert_eq!(ENVELOPE_V2_FIXED_OVERHEAD, 101);
    assert_eq!(ENVELOPE_V2_PER_RECIPIENT, 24);
    assert_eq!(MAX_STREAM_RECIPIENTS, 9);

    assert_eq!(envelope_v2_overhead(0), None);
    assert_eq!(envelope_v2_overhead(10), None);
    assert_eq!(envelope_v2_overhead(1), Some(125));
    assert_eq!(envelope_v2_overhead(4), Some(197));
    assert_eq!(envelope_v2_overhead(9), Some(317));

    assert_eq!(max_v2_small_payload_bytes(1), Some(387));
    assert_eq!(max_v2_small_payload_bytes(4), Some(315));
    assert_eq!(max_v2_small_payload_bytes(9), Some(195));

    assert_eq!(max_v2_payload_bytes(1), Some(3_859));
    assert_eq!(max_v2_payload_bytes(4), Some(3_787));
    assert_eq!(max_v2_payload_bytes(9), Some(3_667));

    // At 10 devices (9 siblings), 195 B payload fits in one 512 B content record!
    let identity_pk = [0x11; 32];
    let sender_id = [0x01; 32];
    let signer = SigningKeyPair::from_seed(&[0x22; 32]);
    let mut slots: Vec<RecipientSlot> = (2u8..=10)
        .map(|i| RecipientSlot {
            recipient_tag: recipient_tag(&identity_pk, &[i; 32]),
            sequence: u32::from(i),
            low: 1,
        })
        .collect();
    slots.sort_by_key(|s| s.recipient_tag);

    let small_env = StreamEnvelopeV2 {
        kind: 0x05,
        barrier_key: [0; 16],
        subject_key: [0; 16],
        recipients: slots.clone(),
        payload: vec![0x42; 195],
    };
    assert!(small_env.is_small());
    let wire_small = small_env
        .encode_signed(&identity_pk, &sender_id, &signer)
        .expect("195 B payload at 10 devices");
    assert_eq!(wire_small.len(), CHUNK_BYTES);
    assert_eq!(record_count(wire_small.len()), Ok(1));

    let bulk_env = StreamEnvelopeV2 {
        payload: vec![0x42; 196],
        ..small_env.clone()
    };
    assert!(!bulk_env.is_small());
    let wire_bulk = bulk_env
        .encode_signed(&identity_pk, &sender_id, &signer)
        .expect("196 B payload at 10 devices");
    assert_eq!(record_count(wire_bulk.len()), Ok(2));

    let max_env = StreamEnvelopeV2 {
        payload: vec![0x42; 3_667],
        ..small_env.clone()
    };
    assert!(
        max_env
            .encode_signed(&identity_pk, &sender_id, &signer)
            .is_ok()
    );
    let over_max = StreamEnvelopeV2 {
        payload: vec![0x42; 3_668],
        ..small_env
    };
    assert_eq!(
        over_max.encode_signed(&identity_pk, &sender_id, &signer),
        Err(StreamEnvelopeError::TooLong)
    );
}

// @internal
#[test]
fn shared_body_outbox_seals_once_and_delivers_to_all_siblings_including_newly_linked() {
    let identity_pk = [0xA0; 32];
    let sender_id = [0x01; 32];
    let r1 = [0x11; 32];
    let r2 = [0x22; 32];
    let r_new = [0x33; 32];
    let unlisted = [0x44; 32];
    let signer = SigningKeyPair::from_seed(&[0x55; 32]);
    let mut outbox = StreamOutbox::new();

    // Advance R1 to sequence 500 via prior acked single-sibling sends, and R2 to 12.
    for _ in 0..499 {
        let res = outbox
            .enqueue_v2(
                &[r1],
                &identity_pk,
                &sender_id,
                &signer,
                EnqueueRequest {
                    kind: 0x05,
                    barrier_key: [0; 16],
                    subject_key: [0; 16],
                    payload: vec![1; 16],
                    coalesce: false,
                    bypass_admission: true,
                },
                T0,
            )
            .unwrap();
        let seq = res.accepted[0].1;
        outbox.apply_ack(&StreamDirectionId::OwnDevice(r1), seq + 1, 0);
    }
    for _ in 0..11 {
        let res = outbox
            .enqueue_v2(
                &[r2],
                &identity_pk,
                &sender_id,
                &signer,
                EnqueueRequest {
                    kind: 0x05,
                    barrier_key: [0; 16],
                    subject_key: [0; 16],
                    payload: vec![2; 16],
                    coalesce: false,
                    bypass_admission: true,
                },
                T0,
            )
            .unwrap();
        let seq = res.accepted[0].1;
        outbox.apply_ack(&StreamDirectionId::OwnDevice(r2), seq + 1, 0);
    }
    assert_eq!(outbox.shared_body_count(), 0);

    // Seal ONE bulk body (~700 B = 2 content records) for {R1 (seq=500), R2 (seq=12), R_new (seq=1)}.
    let payload = vec![0x7E; 700];
    let outcome = outbox
        .enqueue_v2(
            &[r1, r2, r_new],
            &identity_pk,
            &sender_id,
            &signer,
            EnqueueRequest {
                kind: 0x07,
                barrier_key: [0xBB; 16],
                subject_key: [0xBB; 16],
                payload: payload.clone(),
                coalesce: false,
                bypass_admission: false,
            },
            T0 + 10,
        )
        .expect("enqueue_v2 succeeds for all 3 siblings");
    assert_eq!(outcome.accepted.len(), 3);
    assert!(outcome.deferred.is_empty());
    assert_eq!(outbox.shared_body_count(), 1);

    let seq_r1 = outcome.accepted.iter().find(|(d, _)| *d == r1).unwrap().1;
    let seq_r2 = outcome.accepted.iter().find(|(d, _)| *d == r2).unwrap().1;
    let seq_new = outcome
        .accepted
        .iter()
        .find(|(d, _)| *d == r_new)
        .unwrap()
        .1;
    assert_eq!(seq_r1, 500);
    assert_eq!(seq_r2, 12);
    assert_eq!(seq_new, 1);

    // Scheduling R1 writes record 0 + R1's kind-3 notice.
    let w1 = outbox.write_coupled(
        &StreamDirectionId::OwnDevice(r1),
        T0 + 10,
        4,
        4,
        |_| true,
        1,
    );
    assert_eq!(w1.notices.len(), 1);
    assert_eq!(w1.contents.len(), 1, "first sibling uploads record 0 once");
    outbox.acknowledge_receipt(&w1.receipt, T0 + 10);

    // Scheduling R2 and R_new reuses the already-acked record 0 (0 extra record-0 uploads!).
    let w2 = outbox.write_coupled(
        &StreamDirectionId::OwnDevice(r2),
        T0 + 10,
        4,
        4,
        |_| true,
        1,
    );
    assert_eq!(w2.notices.len(), 1);
    assert_eq!(
        w2.contents.len(),
        0,
        "record 0 already live on relay for this week"
    );
    assert_eq!(
        w2.notices[0].message_key.as_slice(),
        w1.notices[0].message_key.as_slice()
    );
    outbox.acknowledge_receipt(&w2.receipt, T0 + 10);

    let w3 = outbox.write_coupled(
        &StreamDirectionId::OwnDevice(r_new),
        T0 + 10,
        4,
        4,
        |_| true,
        1,
    );
    assert_eq!(w3.notices.len(), 1);
    assert_eq!(w3.contents.len(), 0);
    outbox.acknowledge_receipt(&w3.receipt, T0 + 10);

    // Follow-up record 1 is written ONCE across all 3 recipients (not 3 times!) and respects E9.
    let f_early = outbox.write_follow_up_records(T0 + 10, 8, 0);
    assert!(
        f_early.contents.is_empty(),
        "E9 blocks follow-up before notice batch"
    );
    let f_ok = outbox.write_follow_up_records(T0 + 10, 8, 1);
    assert_eq!(
        f_ok.contents.len(),
        1,
        "shared body writes record 1 only once"
    );
    outbox.acknowledge_receipt(&f_ok.receipt, T0 + 10);

    // Reassemble the sealed body from record 0 + record 1 using StreamPending and the single shared key.
    let mut pending = StreamPending::new();
    assert!(pending.note(
        &w1.notices[0].message_key,
        &w1.notices[0].commitment,
        T0 + 10
    ));
    let mut records = w1.contents.clone();
    records.extend(f_ok.contents.clone());
    let completed = pending.read(&records, T0 + 10);
    assert_eq!(
        completed.len(),
        1,
        "2-record shared body reassembles cleanly"
    );
    let reassembled = &completed[0];

    // Every listed sibling opens the single sealed body with its own sequence & delivers into its window.
    for (dev_id, expected_seq, initial_floor) in [(r1, 500, 500), (r2, 12, 12), (r_new, 1, 1)] {
        let opened = StreamEnvelopeV2::decode_and_verify(
            reassembled,
            &identity_pk,
            &sender_id,
            &dev_id,
            &signer.public_key(),
        )
        .expect("sibling opens shared body");
        assert_eq!(opened.my_sequence, expected_seq);
        assert_eq!(opened.envelope.payload, payload);

        let mut win = StreamWindow::new();
        if initial_floor > 1 {
            assert_eq!(
                win.check_and_settle(
                    initial_floor - 1,
                    initial_floor,
                    KIND_LOW_ADVANCE,
                    [0; 16],
                    [0; 16],
                ),
                StreamDelivery::Replay
            );
        }
        assert_eq!(
            win.check_and_settle(
                opened.my_sequence,
                opened.my_low,
                opened.envelope.kind,
                opened.envelope.barrier_key,
                opened.envelope.subject_key,
            ),
            StreamDelivery::Deliver
        );
    }

    // Unlisted device is refused.
    assert_eq!(
        StreamEnvelopeV2::decode_and_verify(
            reassembled,
            &identity_pk,
            &sender_id,
            &unlisted,
            &signer.public_key(),
        ),
        Err(StreamEnvelopeError::RecipientNotFound)
    );

    // P2 shared-body key erasure: stays alive until ALL 3 recipients ack or revoke.
    outbox.apply_ack(&StreamDirectionId::OwnDevice(r1), 501, 0);
    assert_eq!(outbox.shared_body_count(), 1);
    outbox.remove_direction(&StreamDirectionId::OwnDevice(r2));
    assert_eq!(outbox.shared_body_count(), 1);
    outbox.apply_ack(&StreamDirectionId::OwnDevice(r_new), 2, 0);
    assert_eq!(
        outbox.shared_body_count(),
        0,
        "shared body and message key erased once last recipient acks/revokes"
    );
}

// @internal
#[test]
fn offline_sibling_for_21_days_never_stalls_active_siblings_and_recovers_via_low_advance() {
    let identity_pk = [0xB1; 32];
    let sender_id = [0x01; 32];
    let r_online = [0x11; 32];
    let r_offline = [0x22; 32];
    let signer = SigningKeyPair::from_seed(&[0x66; 32]);
    let mut outbox = StreamOutbox::new();
    let mut online_window = StreamWindow::new();
    let mut offline_window = StreamWindow::new();

    // Send 70 small updates over 20 days while r_offline is completely offline.
    // r_online stays active, delivers every item, and acknowledges; r_offline's
    // small budget (32) fills up on item 33 and gets deferred, NEVER blocking r_online!
    let mut deferred_count = 0usize;
    for i in 0..70u64 {
        let now = T0 + i * 20_000; // 70 * 20,000s = ~16.2 days (< 21 days)
        let outcome = outbox
            .enqueue_v2(
                &[r_online, r_offline],
                &identity_pk,
                &sender_id,
                &signer,
                EnqueueRequest {
                    kind: 0x05,
                    barrier_key: [0; 16],
                    subject_key: [0; 16],
                    payload: vec![(i % 251) as u8; 24],
                    coalesce: false,
                    bypass_admission: false,
                },
                now,
            )
            .expect("online sibling must NEVER be blocked by full offline sibling");

        assert!(
            outcome.accepted.iter().any(|(d, _)| *d == r_online),
            "r_online accepted on iteration {i}"
        );
        if i < SMALL_BUDGET_PER_DIRECTION as u64 {
            assert!(outcome.deferred.is_empty());
        } else {
            assert_eq!(outcome.deferred, vec![r_offline]);
            deferred_count += 1;
        }

        // Write & deliver to r_online and ack immediately.
        let seq_online = outcome
            .accepted
            .iter()
            .find(|(d, _)| *d == r_online)
            .unwrap()
            .1;
        let w = outbox.write_coupled(
            &StreamDirectionId::OwnDevice(r_online),
            now,
            4,
            4,
            |_| true,
            i + 1,
        );
        outbox.acknowledge_receipt(&w.receipt, now);
        let body = outbox
            .encoded_body(&StreamDirectionId::OwnDevice(r_online), seq_online)
            .unwrap();
        let opened = StreamEnvelopeV2::decode_and_verify(
            body,
            &identity_pk,
            &sender_id,
            &r_online,
            &signer.public_key(),
        )
        .unwrap();
        assert_eq!(
            online_window.check_and_settle(
                opened.my_sequence,
                opened.my_low,
                opened.envelope.kind,
                opened.envelope.barrier_key,
                opened.envelope.subject_key,
            ),
            StreamDelivery::Deliver
        );
        outbox.apply_ack(
            &StreamDirectionId::OwnDevice(r_online),
            online_window.floor(),
            online_window.bitmap(),
        );
    }

    assert_eq!(deferred_count, 70 - SMALL_BUDGET_PER_DIRECTION);
    assert_eq!(
        online_window.floor(),
        71,
        "r_online delivered all 70 items cleanly"
    );
    assert_eq!(
        outbox.len_for(&StreamDirectionId::OwnDevice(r_offline)),
        SMALL_BUDGET_PER_DIRECTION
    );

    // Advance past 21 days from the newest entry: expire_v2 clears r_offline's
    // expired entries, erases all old shared bodies, advances low, and enqueues
    // one kind-0x00 format=2 low-advance for r_offline.
    let after_21d = T0 + 70 * 20_000 + STREAM_RETENTION_SECONDS + 1;
    let expired = outbox.expire_v2(after_21d, &identity_pk, &sender_id, &signer);
    assert_eq!(expired.len(), SMALL_BUDGET_PER_DIRECTION);
    assert!(outbox.has_low_advance(&StreamDirectionId::OwnDevice(r_offline)));
    assert_eq!(
        outbox.shared_body_count(),
        1,
        "only the single kind-0x00 low-advance shared body remains"
    );

    // r_offline returns, receives the kind-0x00 low-advance, and then a fresh
    // current-state rebuild message delivers cleanly!
    let low_seq = outbox.low_for(&StreamDirectionId::OwnDevice(r_offline));
    let low_body = outbox
        .encoded_body(&StreamDirectionId::OwnDevice(r_offline), low_seq)
        .expect("kind-0x00 body present");
    let low_opened = StreamEnvelopeV2::decode_and_verify(
        low_body,
        &identity_pk,
        &sender_id,
        &r_offline,
        &signer.public_key(),
    )
    .expect("r_offline opens format=2 kind-0x00 low-advance");
    assert_eq!(low_opened.envelope.kind, KIND_LOW_ADVANCE);
    assert_eq!(
        offline_window.check_and_settle(
            low_opened.my_sequence,
            low_opened.my_low,
            low_opened.envelope.kind,
            low_opened.envelope.barrier_key,
            low_opened.envelope.subject_key,
        ),
        StreamDelivery::SettledNoOp
    );
    outbox.apply_ack(
        &StreamDirectionId::OwnDevice(r_offline),
        offline_window.floor(),
        offline_window.bitmap(),
    );
    assert_eq!(outbox.shared_body_count(), 0);

    // Rebuild current durable state for r_offline.
    let rebuild = outbox
        .enqueue_v2(
            &[r_offline],
            &identity_pk,
            &sender_id,
            &signer,
            EnqueueRequest {
                kind: 0x08,
                barrier_key: [0; 16],
                subject_key: [0; 16],
                payload: b"rebuilt-current-registry-and-cards".to_vec(),
                coalesce: false,
                bypass_admission: false,
            },
            after_21d + 10,
        )
        .expect("r_offline accepts rebuilt state");
    let r_seq = rebuild.accepted[0].1;
    let r_body = outbox
        .encoded_body(&StreamDirectionId::OwnDevice(r_offline), r_seq)
        .unwrap();
    let r_opened = StreamEnvelopeV2::decode_and_verify(
        r_body,
        &identity_pk,
        &sender_id,
        &r_offline,
        &signer.public_key(),
    )
    .unwrap();
    assert_eq!(
        offline_window.check_and_settle(
            r_opened.my_sequence,
            r_opened.my_low,
            r_opened.envelope.kind,
            r_opened.envelope.barrier_key,
            r_opened.envelope.subject_key,
        ),
        StreamDelivery::Deliver
    );
}

// @internal
#[test]
fn rule_e_holds_kind_3_for_epoch_0_sibling_while_delivering_to_epoch_1_sibling() {
    let identity_pk = [0xC2; 32];
    let sender_id = [0x01; 32];
    let r1_id = [0x11; 32];
    let r2_id = [0x22; 32];
    let sender_sign = SigningKeyPair::from_seed(&[0x31; 32]);
    let r1_sign = SigningKeyPair::from_seed(&[0x32; 32]);
    let r2_sign = SigningKeyPair::from_seed(&[0x33; 32]);

    let t_link = T0 - PERIOD_SECONDS;
    let (mut s_to_r1, mut r1_from_s, _, _) = make_own_pair(identity_pk, sender_id, r1_id, t_link);
    let (mut s_to_r2, mut r2_from_s, _, _) = make_own_pair(identity_pk, sender_id, r2_id, t_link);

    let auth_s_r1 = make_own_auth(identity_pk, sender_id, r1_id, &sender_sign, &r1_sign);
    let auth_r1 = make_own_auth(identity_pk, sender_id, r1_id, &r1_sign, &sender_sign);
    let auth_s_r2 = make_own_auth(identity_pk, sender_id, r2_id, &sender_sign, &r2_sign);
    let auth_r2 = make_own_auth(identity_pk, sender_id, r2_id, &r2_sign, &sender_sign);

    // R1 opens epoch 1 by T0; R2 remains in epoch 0.
    let t_r1_ready =
        open_epoch_1_own_pair(&mut s_to_r1, &mut r1_from_s, &auth_s_r1, &auth_r1, t_link);
    assert_eq!(t_r1_ready, T0);

    let mut outbox = StreamOutbox::new();
    let outcome = outbox
        .enqueue_v2(
            &[r1_id, r2_id],
            &identity_pk,
            &sender_id,
            &sender_sign,
            EnqueueRequest {
                kind: 0x05,
                barrier_key: [0; 16],
                subject_key: [0; 16],
                payload: b"sync-item-across-mixed-epochs".to_vec(),
                coalesce: false,
                bypass_admission: false,
            },
            T0,
        )
        .unwrap();
    assert_eq!(outcome.accepted.len(), 2);

    // Deliver kind-3 notice to R1 (epoch 1) immediately.
    let w1 = outbox.write_coupled(
        &StreamDirectionId::OwnDevice(r1_id),
        T0 + 10,
        4,
        4,
        |_| true,
        1,
    );
    assert_eq!(w1.notices.len(), 1);
    assert_eq!(w1.contents.len(), 1);
    s_to_r1.queue_stream_message(
        *w1.notices[0].message_key,
        w1.notices[0].commitment,
        w1.notices[0].is_small,
    );
    let notices_r1 = s_to_r1.write_within_own(T0 + 10, 2, 4, &auth_s_r1);
    s_to_r1.acknowledge();
    let rx_r1 = r1_from_s.read_own_stream(&notices_r1, T0 + 11, &auth_r1);
    assert_eq!(
        rx_r1.message_keys.len(),
        1,
        "epoch-1 sibling receives kind-3 immediately"
    );
    outbox.acknowledge_receipt(&w1.receipt, T0 + 10);

    // Queue kind-3 on R2 while R2 is still in epoch 0: Rule E holds kind-3!
    s_to_r2.queue_stream_message(
        *w1.notices[0].message_key,
        w1.notices[0].commitment,
        w1.notices[0].is_small,
    );
    let notices_r2_ep0 = s_to_r2.write_within_own(T0 + 10, 2, 4, &auth_s_r2);
    assert!(
        notices_r2_ep0.is_empty(),
        "Rule E holds kind-3 on epoch-0 direction"
    );

    // Two weeks later (> 1 week rollover!), R2 finally comes online and completes epoch-1 opening.
    let t_r2_start = T0 + 8 * 86_400;
    let t_late = open_epoch_1_own_pair(
        &mut s_to_r2,
        &mut r2_from_s,
        &auth_s_r2,
        &auth_r2,
        t_r2_start,
    );
    let notices_r2_ep1 = s_to_r2.write_within_own(t_late + 10, 2, 4, &auth_s_r2);
    s_to_r2.acknowledge();
    let rx_r2 = r2_from_s.read_own_stream(&notices_r2_ep1, t_late + 11, &auth_r2);
    assert_eq!(
        rx_r2.message_keys.len(),
        1,
        "R2 receives kind-3 once epoch 1 opens"
    );

    // Because pub_week rolled over by >1 week, write_coupled for R2 republishes
    // the SAME sealed body at the new pub_week so R2 can open it via StreamPending!
    let w2_late = outbox.write_coupled(
        &StreamDirectionId::OwnDevice(r2_id),
        t_late + 10,
        4,
        4,
        |_| true,
        2,
    );
    assert_eq!(
        w2_late.contents.len(),
        1,
        "pub_week rollover republishes record 0 for late sibling"
    );
    let mut pending_r2 = StreamPending::new();
    assert!(pending_r2.note(
        &rx_r2.message_keys[0].message_key,
        &rx_r2.message_keys[0].commitment,
        t_late + 11
    ));
    let bodies_r2 = pending_r2.read(&w2_late.contents, t_late + 11);
    assert_eq!(bodies_r2.len(), 1);
    let opened_r2 = StreamEnvelopeV2::decode_and_verify(
        &bodies_r2[0],
        &identity_pk,
        &sender_id,
        &r2_id,
        &sender_sign.public_key(),
    )
    .unwrap();
    assert_eq!(opened_r2.envelope.payload, b"sync-item-across-mixed-epochs");
}

// @internal
#[test]
fn shared_body_outbox_persists_across_encrypted_storage_roundtrip_and_revocation() {
    let storage = Storage::in_memory(SymmetricKey::generate()).expect("storage");
    let identity = Identity::create("Alice", T0);
    let master_seed = *identity.master_seed();
    let root_dev = identity.device_info().to_registered(&master_seed);
    let sib_dev = DeviceInfo::derive(&master_seed, DeviceNumber::from_u32(1), "Tablet".into(), T0);
    let sib_reg = sib_dev.to_registered(&master_seed);
    let sib_id = sib_reg.device_id;
    let mut registry = DeviceRegistry::new(root_dev.clone(), identity.signing_keypair());
    registry
        .add_device(sib_reg, identity.signing_keypair())
        .unwrap();
    storage.device().save_device_registry(&registry).unwrap();

    let mut snap = storage.stream().load_outbox_snapshot().unwrap();
    snap.outbox
        .enqueue_v2(
            &[sib_id],
            identity.signing_public_key(),
            &root_dev.device_id,
            identity.signing_keypair(),
            EnqueueRequest {
                kind: 0x05,
                barrier_key: [0; 16],
                subject_key: [0; 16],
                payload: b"persisted-seal-once".to_vec(),
                coalesce: false,
                bypass_admission: false,
            },
            T0,
        )
        .unwrap();
    assert_eq!(snap.outbox.shared_body_count(), 1);
    storage.stream().save_outbox_cas(&snap).unwrap();

    let reloaded = storage.stream().load_outbox_snapshot().unwrap();
    assert_eq!(reloaded.outbox.shared_body_count(), 1);
    assert_eq!(
        reloaded
            .outbox
            .len_for(&StreamDirectionId::OwnDevice(sib_id)),
        1
    );

    // Revoking the sibling atomically purges its direction AND garbage-collects
    // the now-unreferenced shared body & message key!
    registry
        .revoke_device(&sib_id, identity.signing_keypair(), T0 + 1)
        .unwrap();
    storage.device().save_device_registry(&registry).unwrap();

    let after_revoke = storage.stream().load_outbox_snapshot().unwrap();
    assert_eq!(
        after_revoke
            .outbox
            .len_for(&StreamDirectionId::OwnDevice(sib_id)),
        0
    );
    assert_eq!(
        after_revoke.outbox.shared_body_count(),
        0,
        "revoking last sibling erases orphaned shared body and message key"
    );

    // Calling enqueue_v2 with empty recipients returns InvalidRecipientCount.
    let mut empty_ob = StreamOutbox::new();
    assert_eq!(
        empty_ob.enqueue_v2(
            &[],
            identity.signing_public_key(),
            &root_dev.device_id,
            identity.signing_keypair(),
            EnqueueRequest {
                kind: 0x05,
                barrier_key: [0; 16],
                subject_key: [0; 16],
                payload: b"x".to_vec(),
                coalesce: false,
                bypass_admission: false,
            },
            T0,
        ),
        Err(OutboxError::Envelope(
            StreamEnvelopeError::InvalidRecipientCount
        ))
    );
}
