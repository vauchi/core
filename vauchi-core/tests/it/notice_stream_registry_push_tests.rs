// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Stream slice 1b acceptance tests: registry push (`kind = 0x05`, 1..=3 parts
//! with part-0 barrier), K5 no-echo registry acknowledgement (`kind = 0x06`),
//! cohort runtime stream wiring, and exactly-once contact delivery across
//! duplicates and restarts (vauchi/private#1375; ordered-messages design
//! sections 3.4, 3.6 & 8.3 K5).

use std::time::Duration;

use vauchi_core::clock::Clock as _;
use vauchi_core::crypto::{SigningKeyPair, X25519KeyPair};
use vauchi_core::identity::{
    DeviceInfo, DeviceNumber, DeviceRegistry, Identity, RegistryBroadcast,
};
use vauchi_core::notice::content::{commitment, seal_record};
use vauchi_core::notice::direction::week;
use vauchi_core::notice::pairing::open_directions;
use vauchi_core::notice::session::{FAST, Session, StreamSchedule};
use vauchi_core::notice::stream::{
    EnqueueRequest, KIND_REGISTRY_ACK, KIND_REGISTRY_PUSH, MAX_REGISTRY_BROADCAST_BYTES,
    MAX_REGISTRY_PUSH_PARTS, RegistryPartAssembler, RegistryPushPart, RegistryStreamError,
    SMALL_BUDGET_PER_DIRECTION, StreamDelivery, StreamDirectionId, StreamEnvelopeV1, StreamOutbox,
    StreamPending, StreamRegistryAck, StreamWindow, direction_label_digest,
    enqueue_registry_ack_v1, enqueue_registry_push_v1, registry_subject_key, split_registry_push,
};
use vauchi_core::sync::registry_activation::{ActivationState, MAX_BROADCAST_JSON_BYTES};

use crate::common::cohort_relay::cohort_meet;
use crate::common::relay_installs::{Install, Relays, sync};

const T0: u64 = 1_780_000_000;

fn build_n_device_broadcast(identity: &Identity, count: u32, now: u64) -> RegistryBroadcast {
    let seed = *identity.master_seed();
    let root = identity.device_info().to_registered(&seed);
    let mut reg = DeviceRegistry::new(root, identity.signing_keypair());
    for i in 1..count {
        let dev = DeviceInfo::derive(&seed, DeviceNumber::from_u32(i), format!("Device {i}"), now);
        let mut registered = dev.to_registered(&seed);
        registered.notice_cohort = Some(1);
        registered.notice_capability_version = 1;
        registered.signing_public_key = Some(*SigningKeyPair::generate().public_key().as_bytes());
        reg.add_device(registered, identity.signing_keypair())
            .expect("add device");
    }
    RegistryBroadcast::new(&reg, identity.signing_keypair(), now)
}

fn add_cohort_device_to_profile(profile: &vauchi_core::Vauchi, index: u32, now: u64) -> [u8; 32] {
    let identity = profile.identity().expect("identity");
    let seed = *identity.master_seed();
    let mut reg = profile
        .storage()
        .device()
        .load_own_device_registry(identity)
        .unwrap()
        .expect("own registry");
    let dev = DeviceInfo::derive(
        &seed,
        DeviceNumber::from_u32(index),
        format!("Sibling {index}"),
        now,
    );
    let mut registered = dev.to_registered(&seed);
    registered.notice_cohort = Some(1);
    registered.notice_capability_version = 1;
    registered.signing_public_key = Some(*SigningKeyPair::generate().public_key().as_bytes());
    let new_id = registered.device_id;
    reg.add_device(registered, identity.signing_keypair())
        .expect("add sibling device");
    profile
        .storage()
        .device()
        .save_device_registry(&reg)
        .expect("save updated registry");
    new_id
}

struct CohortPairFixture {
    relays: Relays,
    _alice_install: Install,
    bob_install: Install,
    alice: vauchi_core::Vauchi,
    bob: vauchi_core::Vauchi,
    alice_id: String,
    bob_id: String,
    now: u64,
}

impl CohortPairFixture {
    fn new() -> Self {
        let relays = Relays::start();
        let alice_install = Install::new();
        let bob_install = Install::new();
        let mut alice = alice_install.open(&relays);
        let mut bob = bob_install.open(&relays);
        alice.create_identity("Alice").unwrap();
        bob.create_identity("Bob").unwrap();
        let now = relays.clock.unix_seconds();
        cohort_meet(&alice, &bob, now);
        let alice_id = hex::encode(alice.identity().unwrap().signing_public_key());
        let bob_id = hex::encode(bob.identity().unwrap().signing_public_key());
        Self {
            relays,
            _alice_install: alice_install,
            bob_install,
            alice,
            bob,
            alice_id,
            bob_id,
            now,
        }
    }
}

fn tick_and_deliver(relays: &Relays, sender: &mut vauchi_core::Vauchi) {
    let mark = relays.mark();
    sync(sender);
    relays.deliver_since(mark);
}

// @internal
#[test]
fn registry_push_codec_splits_1_to_3_parts_with_part_0_barrier_and_k5_no_echo_ack() {
    let identity = Identity::create("Alice", T0);
    let signer = SigningKeyPair::generate();
    let s_ex = X25519KeyPair::generate();
    let r_ex = X25519KeyPair::generate();
    let digest = direction_label_digest(s_ex.public_key(), r_ex.public_key());
    let subject = registry_subject_key(identity.signing_public_key());

    // 1-device registry fits in 1 part; 10-device registry splits into 2..=3 parts.
    let b1 = build_n_device_broadcast(&identity, 1, T0);
    let b1_json = b1.to_json().into_bytes();
    let p1 = split_registry_push(b1.version(), [0x11; 32], &b1_json).expect("1-dev split");
    assert_eq!(p1.len(), 1);

    let b10 = build_n_device_broadcast(&identity, 10, T0);
    let b10_json = b10.to_json().into_bytes();
    let p10 = split_registry_push(b10.version(), [0x22; 32], &b10_json).expect("10-dev split");
    assert!(
        p10.len() >= 2 && p10.len() <= usize::from(MAX_REGISTRY_PUSH_PARTS),
        "10-device registry ({} B) should split into 2..=3 parts, got {}",
        b10_json.len(),
        p10.len()
    );

    // Oversized > 8,192 B fails closed (and stays aligned with sync::registry_activation).
    assert_eq!(MAX_REGISTRY_BROADCAST_BYTES, MAX_BROADCAST_JSON_BYTES);
    assert_eq!(
        split_registry_push(99, [0x33; 32], &vec![b'x'; 8_193]),
        Err(RegistryStreamError::PayloadTooLarge)
    );

    // Enqueue older 1-part push then newer 10-device push: unwritten older push coalesces away,
    // part 0 carries barrier_key = subject, parts 1..N carry barrier_key = [0; 16].
    let dir = StreamDirectionId::Contact([0xAB; 32]);
    let mut ob = StreamOutbox::new();
    let old_seqs = enqueue_registry_push_v1(
        &mut ob,
        dir,
        digest,
        identity.signing_public_key(),
        &signer,
        b1.version(),
        [0x11; 32],
        &b1_json,
        T0,
    )
    .expect("enqueue v1 push");
    assert_eq!(old_seqs.len(), 1);

    let new_seqs = enqueue_registry_push_v1(
        &mut ob,
        dir,
        digest,
        identity.signing_public_key(),
        &signer,
        b10.version(),
        [0x22; 32],
        &b10_json,
        T0 + 1,
    )
    .expect("enqueue 10-dev push");
    assert_eq!(new_seqs.len(), p10.len());
    assert_eq!(
        ob.len_for(&dir),
        p10.len(),
        "unwritten older registry push parts coalesce away"
    );

    // Decode all parts and verify out-of-order arrival [last .. 0] does NOT drop part 0!
    let mut envs: Vec<StreamEnvelopeV1> = new_seqs
        .iter()
        .map(|&seq| {
            let wire = ob.encoded_body(&dir, seq).expect("wire present");
            StreamEnvelopeV1::decode_and_verify(wire, &digest, &signer.public_key()).expect("v1")
        })
        .collect();
    assert_eq!(envs[0].kind, KIND_REGISTRY_PUSH);
    assert_eq!(envs[0].barrier_key, subject, "part 0 carries barrier_key");
    assert_eq!(envs[0].subject_key, subject);
    for env in &envs[1..] {
        assert_eq!(env.barrier_key, [0; 16], "parts 1..N must NOT set barrier");
        assert_eq!(env.subject_key, subject);
    }

    // Reverse delivery order (part N-1 first, part 0 last): every part delivers & reassembles!
    envs.reverse();
    let mut win = StreamWindow::new();
    let mut asm = RegistryPartAssembler::default();
    let mut completed = None;
    for env in &envs {
        assert_eq!(
            win.check_and_settle(
                env.sequence,
                env.low,
                env.kind,
                env.barrier_key,
                env.subject_key
            ),
            StreamDelivery::Deliver
        );
        let part = RegistryPushPart::decode(&env.payload).expect("decode part");
        if let Some(done) = asm.insert_part(part, T0 + 2) {
            completed = Some(done);
        }
    }
    let done = completed.expect("all parts reassembled");
    assert_eq!(done.version, b10.version());
    assert_eq!(done.push_nonce, [0x22; 32]);
    assert_eq!(done.broadcast_json, b10_json);
    asm.mark_applied(done.version);

    // Stale lower-version part is ignored by assembler after newer version applied.
    let stale_part = p1[0].clone();
    assert!(asm.insert_part(stale_part, T0 + 3).is_none());

    // K5 no-echo StreamRegistryAck: exact 41 bytes, rejects echo_flag != 0 or trailing bytes.
    let ack = StreamRegistryAck {
        push_nonce: [0x55; 32],
        acked_version: 7,
    };
    let ack_bytes = ack.encode();
    assert_eq!(ack_bytes.len(), 41);
    assert_eq!(ack_bytes[40], 0x00);
    assert_eq!(StreamRegistryAck::decode(&ack_bytes), Ok(ack));
    let mut with_echo = ack_bytes.to_vec();
    with_echo[40] = 0x01;
    with_echo.extend_from_slice(b"{}");
    assert_eq!(
        StreamRegistryAck::decode(&with_echo),
        Err(RegistryStreamError::UnexpectedEcho)
    );

    let ack_seq = enqueue_registry_ack_v1(&mut ob, dir, digest, &signer, ack, T0 + 4)
        .expect("enqueue k5 ack");
    let ack_env = StreamEnvelopeV1::decode_and_verify(
        ob.encoded_body(&dir, ack_seq).unwrap(),
        &digest,
        &signer.public_key(),
    )
    .unwrap();
    assert_eq!(ack_env.kind, KIND_REGISTRY_ACK);
    assert!(ack_env.is_small());
}

// @internal
#[test]
fn k5_registry_ack_without_echo_activates_sender_and_responder_enqueues_own_push() {
    let CohortPairFixture {
        relays,
        _alice_install,
        bob_install,
        mut alice,
        mut bob,
        alice_id,
        bob_id,
        now,
    } = CohortPairFixture::new();

    // Alice links a second cohort device (registry version advances) and queues a push.
    let alice_dev2 = add_cohort_device_to_profile(&alice, 1, now);
    assert_eq!(
        bob.notice_peer_devices(&alice_id).unwrap().len(),
        1,
        "Bob starts pinning only Alice's device 0"
    );

    // Run enough fast ticks for Alice's 0x05 push (reconciled automatically by
    // `maintain_contact_outbox`, up to 3 content records) + card to land.
    for _ in 0..4 {
        tick_and_deliver(&relays, &mut alice);
    }

    // Bob syncs: receives Alice's 0x05 push, pins Alice's new device 2, sends K5 0x06 ack
    // (no echo!) AND enqueues Bob's own separate 0x05 push (since Bob had none outstanding).
    for _ in 0..4 {
        tick_and_deliver(&relays, &mut bob);
    }

    let bob_peers = bob.notice_peer_devices(&alice_id).unwrap();
    assert!(
        bob_peers.contains(&alice_dev2),
        "Bob must pin Alice's newly linked device from her 0x05 stream registry push"
    );

    // Alice syncs: receives Bob's K5 no-echo 0x06 ack -> Alice becomes Active!
    // Also receives Bob's separate 0x05 push -> Alice sends her 0x06 ack back to Bob.
    for _ in 0..4 {
        tick_and_deliver(&relays, &mut alice);
    }
    let alice_tracker = alice
        .storage()
        .registry_activation()
        .load_activation(&bob_id)
        .unwrap()
        .expect("alice tracker");
    assert_eq!(
        alice_tracker.state(),
        ActivationState::Active,
        "K5: Alice activates from Bob's echo-less 0x06 stream ack"
    );

    // Bob receives Alice's 0x06 ack -> Bob ALSO becomes Active!
    for _ in 0..3 {
        tick_and_deliver(&relays, &mut bob);
    }
    let bob_tracker = bob
        .storage()
        .registry_activation()
        .load_activation(&alice_id)
        .unwrap()
        .expect("bob tracker");
    assert_eq!(
        bob_tracker.state(),
        ActivationState::Active,
        "K5: Bob's separate 0x05 push is acked by Alice, activating Bob"
    );

    // Exactly-once across restart + duplicate replay: reopen Bob from disk, replay
    // another sync tick, verify Bob's stream window remains settled and pins intact.
    drop(bob);
    let mut bob_reopened = bob_install.open(&relays);
    tick_and_deliver(&relays, &mut bob_reopened);
    let bob_peers_after = bob_reopened.notice_peer_devices(&alice_id).unwrap();
    assert!(bob_peers_after.contains(&alice_dev2));
    let alice_dev0 = *alice.identity().unwrap().device_id();
    let bob_win = bob_reopened
        .storage()
        .stream()
        .load_window(&StreamDirectionId::Contact(alice_dev0))
        .unwrap();
    assert!(
        bob_win.floor() > 1,
        "Bob's stream receive window floor stays advanced across restart"
    );
}

// @internal
#[test]
fn ten_device_multipart_registry_push_delivers_over_cohort_stream_and_pins_all_devices() {
    let CohortPairFixture {
        relays,
        _alice_install,
        bob_install,
        mut alice,
        mut bob,
        alice_id,
        now,
        ..
    } = CohortPairFixture::new();

    // Grow Alice's registry to 10 active cohort devices (> 3,860 B -> 2..=3 stream parts!).
    let mut expected_devices = vec![*alice.identity().unwrap().device_id()];
    for i in 1..10u32 {
        expected_devices.push(add_cohort_device_to_profile(&alice, i, now));
    }

    // Enough FAST ticks (2 content records/tick) for card + multi-part 10-device push.
    for _ in 0..10 {
        tick_and_deliver(&relays, &mut alice);
    }

    // Bob syncs (with a restart halfway through to prove RegistryPartAssembler persists!).
    tick_and_deliver(&relays, &mut bob);
    drop(bob);
    let mut bob = bob_install.open(&relays);
    for _ in 0..6 {
        tick_and_deliver(&relays, &mut bob);
    }

    let bob_peers = bob.notice_peer_devices(&alice_id).unwrap();
    assert_eq!(
        bob_peers.len(),
        10,
        "Bob must reassemble multi-part 0x05 push and pin all 10 of Alice's devices"
    );
    for dev_id in expected_devices {
        assert!(bob_peers.contains(&dev_id));
    }
}

// ============================================================================
// Regression tests for Stream slice 1b Codex review & redteam findings
// ============================================================================

// @internal
#[test]
fn rev_f1_stream_outbox_decodes_legacy_v124_positional_postcard_blobs() {
    // Legacy v124 empty StreamOutbox serialized with positional postcard is
    // `[0x00, 0x00]` (0 directions, 0 written_history), without the v2 magic
    // or trailing shared_bodies/next_body_id fields.
    let empty = StreamOutbox::decode_compat(&[0x00, 0x00])
        .expect("empty v124 outbox blob must decode cleanly");
    assert_eq!(empty.total_entries(), 0);

    // Non-empty v124 blob: construct exact v124 positional postcard bytes
    // (no `OUTBOX_V2_MAGIC`, no `shared_body_id` on entries, no `shared_bodies`
    // or `next_body_id` on the outbox).
    #[derive(serde::Serialize)]
    struct EntryV124 {
        sequence: u32,
        envelope_low: u32,
        kind: u8,
        subject_key: [u8; 16],
        is_small: bool,
        payload_bytes: usize,
        message_key: [u8; 32],
        commitment: [u8; 31],
        encoded_body: Vec<u8>,
        records_total: u16,
        enqueued_at: u64,
        notice_written: bool,
        notice_acked: bool,
        notice_batch_pub_order: Option<u64>,
        pub_week: Option<u32>,
        next_transmission: Vec<u8>,
        acked_records: Vec<bool>,
    }
    #[derive(serde::Serialize)]
    struct DirV124 {
        next_sequence: u32,
        low: u32,
        last_acked_floor: u32,
        entries: Vec<EntryV124>,
    }
    #[derive(serde::Serialize)]
    struct OutboxV124 {
        directions: std::collections::BTreeMap<StreamDirectionId, DirV124>,
        written_history: std::collections::VecDeque<(u64, u16)>,
    }

    let dir = StreamDirectionId::Contact([0x42; 32]);
    let mut dirs = std::collections::BTreeMap::new();
    dirs.insert(
        dir,
        DirV124 {
            next_sequence: 2,
            low: 1,
            last_acked_floor: 1,
            entries: vec![EntryV124 {
                sequence: 1,
                envelope_low: 1,
                kind: 0x01,
                subject_key: [0; 16],
                is_small: true,
                payload_bytes: 10,
                message_key: [0x11; 32],
                commitment: [0x22; 31],
                encoded_body: b"v124-entry".to_vec(),
                records_total: 1,
                enqueued_at: T0,
                notice_written: false,
                notice_acked: false,
                notice_batch_pub_order: None,
                pub_week: None,
                next_transmission: vec![0],
                acked_records: vec![false],
            }],
        },
    );
    let legacy_v124_bytes = postcard::to_allocvec(&OutboxV124 {
        directions: dirs,
        written_history: std::collections::VecDeque::new(),
    })
    .expect("encode v124");

    let decoded =
        StreamOutbox::decode_compat(&legacy_v124_bytes).expect("non-empty v124 blob must decode");
    assert_eq!(decoded.len_for(&dir), 1);
    assert_eq!(
        decoded.encoded_body(&dir, 1),
        Some(b"v124-entry".as_slice())
    );

    // Re-encoding upgrades to versioned format and round-trips identically.
    let reencoded = decoded.encode_versioned().expect("re-encode");
    assert_eq!(&reencoded[..2], &[0x53, 0x02], "versioned v2 magic prefix");
    let roundtrip = StreamOutbox::decode_compat(&reencoded).expect("roundtrip");
    assert_eq!(roundtrip.len_for(&dir), 1);
    assert_eq!(
        roundtrip.encoded_body(&dir, 1),
        Some(b"v124-entry".as_slice())
    );
}

// @internal
#[test]
fn rev_f2_same_tick_registry_removal_excludes_removed_device_from_outbound_writes() {
    let CohortPairFixture {
        relays,
        _alice_install,
        bob_install: _bob_install,
        mut alice,
        mut bob,
        alice_id,
        now,
        ..
    } = CohortPairFixture::new();

    // Step 1: Alice adds a second cohort device A2 and pushes so Bob pins [A1, A2].
    let alice_dev2 = add_cohort_device_to_profile(&alice, 1, now);
    for _ in 0..4 {
        tick_and_deliver(&relays, &mut alice);
    }
    for _ in 0..4 {
        tick_and_deliver(&relays, &mut bob);
    }
    assert_eq!(bob.notice_peer_devices(&alice_id).unwrap().len(), 2);

    // Step 2: Alice revokes A2 in her registry and sends the revocation push.
    {
        let identity = alice.identity().unwrap();
        let mut reg = alice
            .storage()
            .device()
            .load_own_device_registry(identity)
            .unwrap()
            .unwrap();
        reg.revoke_device(
            &alice_dev2,
            identity.signing_keypair(),
            relays.clock.unix_seconds(),
        )
        .expect("revoke A2");
        alice.storage().device().save_device_registry(&reg).unwrap();
    }
    // Ensure Alice's push transmits completely onto the relay before Bob syncs.
    for _ in 0..4 {
        tick_and_deliver(&relays, &mut alice);
    }

    // Step 3: Before Bob syncs this tick, snapshot A2's sender state and edit
    // Bob's card (with everyone visibility) so Bob has a fresh card update on
    // the exact tick he receives Alice's revocation.
    let a2_sender_before = bob
        .storage()
        .notices()
        .snapshot(
            &alice_id,
            vauchi_core::storage::NoticeStateKind::Sender,
            &alice_dev2,
        )
        .unwrap()
        .state()
        .map(|s| s.to_vec());
    let mut card = bob.own_card().unwrap().expect("bob own card");
    let field = vauchi_core::contact_card::ContactField::new(
        vauchi_core::contact_card::FieldType::Email,
        "Work",
        "bob-after-revoke@example.invalid",
        relays.clock.unix_seconds(),
    );
    let field_id = field.id().to_owned();
    card.add_field(field).unwrap();
    card.field_visibility_mut().set_everyone(&field_id);
    bob.update_own_card(&card).expect("edit bob card");

    // On this single tick Bob receives Alice's revocation push AND schedules
    // his card update; A2 must be excluded on THIS tick (sender state untouched).
    tick_and_deliver(&relays, &mut bob);
    let a2_sender_after = bob
        .storage()
        .notices()
        .snapshot(
            &alice_id,
            vauchi_core::storage::NoticeStateKind::Sender,
            &alice_dev2,
        )
        .unwrap()
        .state()
        .map(|s| s.to_vec());
    assert_eq!(
        a2_sender_after, a2_sender_before,
        "revoked A2 sender direction must receive ZERO writes on the revocation tick"
    );
    let bob_peers_after = bob.notice_peer_devices(&alice_id).unwrap();
    assert_eq!(
        bob_peers_after.len(),
        1,
        "Bob must drop revoked A2 on the same tick"
    );
    assert!(
        !bob_peers_after.contains(&alice_dev2),
        "revoked A2 must no longer be pinned"
    );

    // Surviving A1 receives Bob's updated card cleanly.
    for _ in 0..3 {
        tick_and_deliver(&relays, &mut bob);
    }
    for _ in 0..3 {
        tick_and_deliver(&relays, &mut alice);
    }
    let bob_id = hex::encode(bob.identity().unwrap().signing_public_key());
    let bob_on_alice = alice
        .get_contact(&bob_id)
        .unwrap()
        .expect("bob contact on alice");
    assert!(
        bob_on_alice
            .card()
            .fields()
            .iter()
            .any(|f| f.value() == "bob-after-revoke@example.invalid"),
        "surviving A1 must still receive Bob's card update"
    );
}

// @internal
#[test]
fn rev_f3_blocked_contact_omitted_from_roster_emits_no_stream_follow_up_records() {
    let shared = [0x33; 32];
    let own_ex = X25519KeyPair::generate();
    let peer_a_ex = X25519KeyPair::generate();
    let peer_b_ex = X25519KeyPair::generate();
    let signer = SigningKeyPair::generate();

    let (mut s_a, mut r_a) = open_directions(&shared, &own_ex, peer_a_ex.public_key(), T0);
    let (mut s_b, mut r_b) = open_directions(&shared, &own_ex, peer_b_ex.public_key(), T0);
    let dir_a = StreamDirectionId::Contact([0xA1; 32]);
    let dir_b = StreamDirectionId::Contact([0xB2; 32]);

    let mut outbox = StreamOutbox::new();
    // Enqueue a multi-record bulk message (2,200 B -> 3 content records) for BOTH A and B.
    let big_payload = vec![0x5Au8; 2_200];
    let seq_a = outbox
        .enqueue_v1(
            dir_a,
            [0x11; 16],
            &signer,
            EnqueueRequest {
                kind: 0x05,
                barrier_key: [0; 16],
                subject_key: [0; 16],
                payload: big_payload.clone(),
                coalesce: false,
                bypass_admission: true,
            },
            T0,
        )
        .expect("enqueue A");
    let seq_b = outbox
        .enqueue_v1(
            dir_b,
            [0x22; 16],
            &signer,
            EnqueueRequest {
                kind: 0x05,
                barrier_key: [0; 16],
                subject_key: [0; 16],
                payload: big_payload,
                coalesce: false,
                bypass_admission: true,
            },
            T0,
        )
        .expect("enqueue B");

    // Tick 1: both A and B are active; FAST has 2 content slots -> record 0 for A and B.
    let mut session = Session::default();
    let dirs_both = [dir_a, dir_b];
    let (_, receipt1) = {
        let mut senders = [(&mut s_a, None), (&mut s_b, None)];
        let mut receivers = [(&mut r_a, None), (&mut r_b, None)];
        session.write_with_own_auth_and_stream(
            &mut senders,
            &mut receivers,
            &mut [],
            FAST,
            T0,
            Some(StreamSchedule {
                outbox: &mut outbox,
                directions: &dirs_both,
                batch_pub_order: 1,
                urgent_subject_key: None,
            }),
        )
    };
    outbox.acknowledge_receipt(&receipt1, T0);
    // Acknowledge session so senders advance cleanly.
    {
        let mut senders = [&mut s_a, &mut s_b];
        let mut receivers = [&mut r_a, &mut r_b];
        Session::acknowledge(&mut senders, &mut receivers, &mut [], T0);
    }

    // Tick 2: B is now blocked -> omitted from active roster (`dirs_only_a`).
    // B still has unwritten follow-up records (1..3) in `outbox`, which MUST NOT be emitted!
    let mut session2 = Session::default();
    let dirs_only_a = [dir_a];
    let (_, receipt2) = {
        let mut senders = [(&mut s_a, None)];
        let mut receivers = [(&mut r_a, None)];
        session2.write_with_own_auth_and_stream(
            &mut senders,
            &mut receivers,
            &mut [],
            FAST,
            T0 + 60,
            Some(StreamSchedule {
                outbox: &mut outbox,
                directions: &dirs_only_a,
                batch_pub_order: 2,
                urgent_subject_key: None,
            }),
        )
    };
    assert!(
        !receipt2.is_empty(),
        "active direction A must still emit its follow-up records"
    );
    outbox.acknowledge_receipt(&receipt2, T0 + 60);
    // Verify dir_b's follow-up records were NOT marked written (2,200 B + 84 B
    // envelope spans 5 content records -> 4 follow-up records 1..=4 all still pending):
    let b_followups =
        outbox.write_follow_up_records_for(T0 + 120, 10, 3, &|d: &StreamDirectionId| *d == dir_b);
    assert_eq!(
        b_followups.contents.len(),
        4,
        "blocked contact B must still have all 4 follow-up records (1..=4) unwritten after tick 2"
    );
    let _ = (seq_a, seq_b);
}

// @internal
#[test]
fn rev_f4_stream_pending_marks_dirty_on_intermediate_chunk_across_ticks() {
    let key = [0x77u8; 32];
    let body = vec![0xABu8; 1_200]; // 3 content records (512 B chunks)
    let comm = commitment(&key, &body);
    let w = week(T0);
    let r0 = seal_record(&key, &body, w, 0, 0, &[1u8; 24]).expect("r0");
    let r1 = seal_record(&key, &body, w, 1, 0, &[2u8; 24]).expect("r1");
    let r2 = seal_record(&key, &body, w, 2, 0, &[3u8; 24]).expect("r2");

    let mut pending = StreamPending::new();
    assert!(pending.note(&key, &comm, T0));
    assert_eq!(pending.len(), 1);

    // Tick 1: chunk 0 arrives -> incomplete, pending.len() is STILL 1, but progressed == true!
    let (bodies0, progressed0) = pending.read_with_progress(&[r0], T0);
    assert!(bodies0.is_empty());
    assert!(
        progressed0,
        "receiving chunk 0 of a 3-record message must report progressed = true"
    );
    assert_eq!(pending.len(), 1);

    // Persist & reload (simulating tick boundary / process restart).
    let saved0 = postcard::to_allocvec(&pending).expect("save0");
    let mut pending: StreamPending = postcard::from_bytes(&saved0).expect("load0");

    // Tick 2: chunk 1 arrives -> still incomplete, progressed == true!
    let (bodies1, progressed1) = pending.read_with_progress(&[r1], T0 + 60);
    assert!(bodies1.is_empty());
    assert!(
        progressed1,
        "receiving chunk 1 of a 3-record message must report progressed = true"
    );

    // Duplicate chunk 1 on a later tick reports progressed == false (no unnecessary write).
    let (bodies1_dup, progressed1_dup) = pending.read_with_progress(&[r1], T0 + 61);
    assert!(bodies1_dup.is_empty());
    assert!(!progressed1_dup, "duplicate chunk must not report progress");

    // Persist & reload again.
    let saved1 = postcard::to_allocvec(&pending).expect("save1");
    let mut pending: StreamPending = postcard::from_bytes(&saved1).expect("load1");

    // Tick 3: chunk 2 arrives -> completes and returns exact original body!
    let (bodies2, progressed2) = pending.read_with_progress(&[r2], T0 + 120);
    assert!(progressed2);
    assert_eq!(bodies2.len(), 1);
    assert_eq!(bodies2[0].as_slice(), body.as_slice());
    assert!(pending.is_empty());
}

// @internal
#[test]
fn rev_f6_ninety_five_position_boundary_never_acks_unemitted_stream_notice() {
    let shared = [0x44; 32];
    let own_ex = X25519KeyPair::generate();
    let peer_ex = X25519KeyPair::generate();
    let signer = SigningKeyPair::generate();
    let (mut sender, mut receiver) = open_directions(&shared, &own_ex, peer_ex.public_key(), T0);
    let (_peer_sender, mut peer_receiver) =
        open_directions(&shared, &peer_ex, own_ex.public_key(), T0);
    let dir = StreamDirectionId::Contact([0x95; 32]);

    // Advance sender to 95 recent positions (1 bulk position remaining before
    // E10's 96-position bulk boundary) and keep peer_receiver in lockstep.
    for i in 0..95u32 {
        let ts = T0 + u64::from(i) * 60;
        sender.queue_stream_ack(i + 1, 0);
        let written = sender.write_within(ts, 40, 40);
        assert_eq!(written.len(), 1);
        sender.acknowledge();
        let _ = peer_receiver.read_stream(&written, ts);
    }
    let t95 = T0 + 95 * 60;
    assert!(
        sender.can_take_stream_position(t95, false, false, 0),
        "bulk stream message should see exactly 1 free position at 95/96"
    );
    assert!(
        !sender.can_take_stream_position(t95, false, false, 1),
        "second bulk position must not fit at 95/96"
    );

    // Queue BOTH a kind-4 transport ACK AND a bulk stream message (> 1,000 B).
    // Before Rev F6 / RT F3, the kind-4 ACK took slot 96 first, starving the
    // bulk message while `stream_receipt` still marked the bulk notice written!
    sender.queue_stream_ack(96, 0);
    let mut outbox = StreamOutbox::new();
    let _seq = outbox
        .enqueue_v1(
            dir,
            [0x55; 16],
            &signer,
            EnqueueRequest {
                kind: 0x05,
                barrier_key: [0; 16],
                subject_key: [0; 16],
                payload: vec![0x42; 1_200],
                coalesce: false,
                bypass_admission: true,
            },
            t95,
        )
        .expect("enqueue bulk");

    let mut session = Session::default();
    let dirs = [dir];
    let (write, receipt) = {
        let mut senders = [(&mut sender, None)];
        let mut receivers = [(&mut receiver, None)];
        session.write_with_own_auth_and_stream(
            &mut senders,
            &mut receivers,
            &mut [],
            FAST,
            t95,
            Some(StreamSchedule {
                outbox: &mut outbox,
                directions: &dirs,
                batch_pub_order: 96,
                urgent_subject_key: None,
            }),
        )
    };
    let read = peer_receiver.read_stream(&write.notices, t95);
    assert_eq!(
        read.message_keys.len(),
        1,
        "coupled bulk stream notice must emit at slot 96 instead of being starved by kind-4 ACK"
    );
    assert_eq!(
        read.stream_acks.len(),
        0,
        "kind-4 transport ACK defers once slot 96 is taken so E10's 32-position small reserve stays intact"
    );
    assert!(
        !receipt.is_empty(),
        "receipt records the emitted bulk notice and content record 0"
    );
    outbox.acknowledge_receipt(&receipt, t95);
}

// @internal
#[test]
fn rev_f7_remove_unwritten_by_subject_never_reuses_selectively_acked_sequence() {
    let identity = Identity::create("Alice", T0);
    let signer = SigningKeyPair::generate();
    let digest = [0x7Au8; 16];
    let dir = StreamDirectionId::Contact([0xF7; 32]);

    // Build a 10-device registry push that splits into 3 parts (sequences 1, 2, 3).
    let b10 = build_n_device_broadcast(&identity, 10, T0);
    let b10_json = b10.to_json().into_bytes();
    let mut ob = StreamOutbox::new();
    let seqs = enqueue_registry_push_v1(
        &mut ob,
        dir,
        digest,
        identity.signing_public_key(),
        &signer,
        b10.version(),
        [0x11; 32],
        &b10_json,
        T0,
    )
    .expect("enqueue 3-part push");
    assert!(
        seqs.len() >= 2,
        "need at least 2 parts to test selective ack"
    );
    let acked_seq = seqs[1];

    // Peer selectively bitmap-acks `acked_seq` (bit `seq - floor` = bit 1 for
    // seq=2 when floor=1): seq 1 stays unacked, seq 2 is erased by bitmap ack!
    let erased = ob.apply_ack(&dir, 1, 1u64 << (acked_seq - 1));
    assert_eq!(erased, 1);

    // Enqueue a replacement push with the same subject_key (triggers
    // `remove_unwritten_by_subject`): replacement MUST NOT reuse `acked_seq`!
    let b10_v2 = build_n_device_broadcast(&identity, 10, T0 + 60);
    let b10_v2_json = b10_v2.to_json().into_bytes();
    let new_seqs = enqueue_registry_push_v1(
        &mut ob,
        dir,
        digest,
        identity.signing_public_key(),
        &signer,
        b10_v2.version() + 1,
        [0x22; 32],
        &b10_v2_json,
        T0 + 60,
    )
    .expect("enqueue replacement push");
    assert!(
        new_seqs.iter().all(|&s| s > acked_seq),
        "replacement sequences {new_seqs:?} must all be strictly above selectively-acked sequence {acked_seq}"
    );
}

// @internal
#[test]
fn rev_f8_full_small_outbox_defers_k5_ack_durably_and_retries_once_space_frees() {
    let CohortPairFixture {
        relays,
        _alice_install,
        bob_install: _bob_install,
        mut alice,
        mut bob,
        alice_id,
        bob_id,
        now,
    } = CohortPairFixture::new();
    let alice_dev0 = *alice.identity().unwrap().device_id();
    let alice_dir = StreamDirectionId::Contact(alice_dev0);

    // Fill Bob's small-message outbox toward Alice to the exact 32-entry cap.
    {
        let bob_signer = SigningKeyPair::generate();
        let mut snap = bob.storage().stream().load_outbox_snapshot().unwrap();
        for i in 0..SMALL_BUDGET_PER_DIRECTION {
            snap.outbox
                .enqueue_v1(
                    alice_dir,
                    [0x99; 16],
                    &bob_signer,
                    EnqueueRequest {
                        kind: 0x01,
                        barrier_key: [0; 16],
                        subject_key: [0; 16],
                        payload: vec![i as u8; 16],
                        coalesce: false,
                        bypass_admission: true,
                    },
                    now,
                )
                .expect("fill small outbox");
        }
        bob.storage().stream().save_outbox_cas(&snap).unwrap();
    }

    // Alice adds device 2 and sends her 0x05 push.
    let alice_dev2 = add_cohort_device_to_profile(&alice, 1, now);
    for _ in 0..4 {
        tick_and_deliver(&relays, &mut alice);
    }

    // Bob receives Alice's 0x05 push while his small outbox is completely full:
    // Bob pins Alice's device 2 AND durably stores the deferred K5 0x06 ack!
    for _ in 0..3 {
        tick_and_deliver(&relays, &mut bob);
    }
    assert!(
        bob.notice_peer_devices(&alice_id)
            .unwrap()
            .contains(&alice_dev2)
    );
    let asm = bob
        .storage()
        .stream()
        .load_registry_parts(&alice_dir)
        .unwrap();
    assert!(
        asm.pending_ack().is_some(),
        "deferred K5 0x06 ack must be persisted in RegistryPartAssembler when outbox is full"
    );

    // Free space in Bob's outbox (simulating prior small messages being acked).
    {
        let mut snap = bob.storage().stream().load_outbox_snapshot().unwrap();
        snap.outbox
            .apply_ack(&alice_dir, (SMALL_BUDGET_PER_DIRECTION + 1) as u32, 0);
        bob.storage().stream().save_outbox_cas(&snap).unwrap();
    }

    // Bob syncs -> `maintain_contact_outbox` retries and enqueues the deferred 0x06 ack!
    for _ in 0..4 {
        tick_and_deliver(&relays, &mut bob);
    }
    let asm_after = bob
        .storage()
        .stream()
        .load_registry_parts(&alice_dir)
        .unwrap();
    assert!(
        asm_after.pending_ack().is_none(),
        "pending K5 0x06 ack must clear once enqueued onto outbox"
    );

    // Alice receives Bob's retried K5 0x06 ack and activates!
    for _ in 0..4 {
        tick_and_deliver(&relays, &mut alice);
    }
    let alice_tracker = alice
        .storage()
        .registry_activation()
        .load_activation(&bob_id)
        .unwrap()
        .expect("alice tracker");
    assert_eq!(
        alice_tracker.state(),
        ActivationState::Active,
        "Alice must activate once Bob's deferred K5 0x06 ack is retried"
    );
}

// @internal
#[test]
fn rt_f6_read_on_catch_up_persists_kind4_transport_ack_across_restart() {
    let CohortPairFixture {
        relays,
        _alice_install,
        bob_install,
        mut alice,
        mut bob,
        ..
    } = CohortPairFixture::new();

    let alice_dev0 = *alice.identity().unwrap().device_id();
    let bob_dev0 = *bob.identity().unwrap().device_id();
    let alice_dir = StreamDirectionId::Contact(alice_dev0);
    let bob_dir = StreamDirectionId::Contact(bob_dev0);

    // Initial sync so Bob has a valid checkpoint and cursors.
    tick_and_deliver(&relays, &mut bob);

    // Bob goes offline for 70 minutes (> STEP_CHUNKS = 65), then Alice publishes
    // a 0x05 registry push at the end of those 70 minutes.
    relays.clock.advance(Duration::from_secs(70 * 60));
    let _alice_dev2 = add_cohort_device_to_profile(&alice, 1, relays.clock.unix_seconds());
    for _ in 0..4 {
        tick_and_deliver(&relays, &mut alice);
    }
    assert!(
        alice
            .storage()
            .stream()
            .load_outbox()
            .unwrap()
            .len_for(&bob_dir)
            > 0,
        "Alice's outbox holds her unacked 0x05 push"
    );

    // Bob comes back in minute M: first sync reads the first 65 empty periods and
    // sends Bob's single allowed write tick for minute M (no stream push yet).
    sync(&mut bob);
    assert_eq!(
        bob.storage()
            .stream()
            .load_window(&alice_dir)
            .unwrap()
            .floor(),
        1,
        "first step only covered the 65 empty periods before Alice's push"
    );

    // Advance 2 seconds (still SAME minute M): second sync runs `read_on`
    // catch-up (NO write tick!), receives Alice's 0x05 push, advances window,
    // and durably records `pending_transport_ack`!
    relays.clock.advance(Duration::from_secs(2));
    sync(&mut bob);
    let win_after_read_on = bob.storage().stream().load_window(&alice_dir).unwrap();
    assert!(
        win_after_read_on.floor() > 1,
        "read_on must receive and settle Alice's 0x05 push"
    );
    let asm_after_read_on = bob
        .storage()
        .stream()
        .load_registry_parts(&alice_dir)
        .unwrap();
    assert_eq!(
        asm_after_read_on.pending_transport_ack(),
        Some((win_after_read_on.floor(), win_after_read_on.bitmap())),
        "read_on must durably persist kind-4 transport ACK across process restarts"
    );

    // Process restart right after `read_on` (drops all in-memory Sender state!).
    drop(bob);
    let mut bob = bob_install.open(&relays);
    // Move into minute M+1 and sync Bob -> emits the persisted kind-4 transport ACK!
    relays.clock.advance(Duration::from_secs(60));
    tick_and_deliver(&relays, &mut bob);
    let asm_after_send = bob
        .storage()
        .stream()
        .load_registry_parts(&alice_dir)
        .unwrap();
    assert!(
        asm_after_send.pending_transport_ack().is_none(),
        "persisted transport ACK must clear once relay accepts the tick"
    );

    // Alice syncs -> receives Bob's kind-4 transport ACK and erases her acked 0x05 entry!
    tick_and_deliver(&relays, &mut alice);
    assert_eq!(
        alice
            .storage()
            .stream()
            .load_outbox()
            .unwrap()
            .len_for(&bob_dir),
        0,
        "Alice must receive Bob's post-restart kind-4 transport ACK and erase her outbox entry"
    );
}

// @internal
#[test]
fn waiting_reciprocity_converges_over_cohort_stream_without_legacy_pending_rows() {
    let CohortPairFixture {
        relays,
        _alice_install,
        bob_install: _bob_install,
        mut alice,
        mut bob,
        alice_id,
        bob_id,
        ..
    } = CohortPairFixture::new();

    for (profile, contact_id) in [(&alice, &bob_id), (&bob, &alice_id)] {
        let mut contact = profile.get_contact(contact_id).unwrap().unwrap();
        contact.set_reciprocity(vauchi_core::exchange::reciprocity::Reciprocity::Pending);
        profile.storage().contacts().save_contact(&contact).unwrap();
    }

    for _ in 0..12 {
        tick_and_deliver(&relays, &mut alice);
        tick_and_deliver(&relays, &mut bob);
        let confirmed = |profile: &vauchi_core::Vauchi, contact_id: &str| {
            profile
                .get_contact(contact_id)
                .unwrap()
                .unwrap()
                .reciprocity(relays.clock.unix_seconds())
                == vauchi_core::exchange::reciprocity::Reciprocity::Confirmed
        };
        if confirmed(&alice, &bob_id) && confirmed(&bob, &alice_id) {
            break;
        }
    }

    for (profile, contact_id) in [(&alice, &bob_id), (&bob, &alice_id)] {
        let contact = profile.get_contact(contact_id).unwrap().unwrap();
        assert_eq!(
            contact.reciprocity(relays.clock.unix_seconds()),
            vauchi_core::exchange::reciprocity::Reciprocity::Confirmed,
            "cohort sync must confirm the waiting contact"
        );
        assert_eq!(
            contact.confirmation_channel(),
            Some(vauchi_core::exchange::reciprocity::ConfirmationChannel::RelaySync)
        );
        assert_eq!(
            profile
                .storage()
                .pending()
                .count_all_pending_updates()
                .unwrap(),
            0,
            "reciprocity must not recreate the retired mailbox outbox"
        );
    }
}

// @internal
#[test]
fn direct_reciprocity_producer_uses_the_stream_outbox() {
    let CohortPairFixture {
        relays: _relays,
        _alice_install,
        bob_install: _bob_install,
        alice,
        bob,
        bob_id,
        ..
    } = CohortPairFixture::new();
    let bob_device = *bob.identity().unwrap().device_id();
    let mut contact = alice.get_contact(&bob_id).unwrap().unwrap();
    contact.set_reciprocity(vauchi_core::exchange::reciprocity::Reciprocity::Pending);
    alice.storage().contacts().save_contact(&contact).unwrap();

    assert_eq!(alice.queue_reciprocity_confirmations().unwrap(), 1);
    assert_eq!(
        alice.queue_reciprocity_confirmations().unwrap(),
        0,
        "an unacknowledged confirmation is not duplicated"
    );
    assert_eq!(
        alice
            .storage()
            .pending()
            .count_all_pending_updates()
            .unwrap(),
        0
    );
    assert!(
        alice
            .storage()
            .stream()
            .load_outbox()
            .unwrap()
            .has_active_kind(
                &StreamDirectionId::Contact(bob_device),
                vauchi_core::notice::stream::KIND_RECIPROCITY_CONFIRM,
            ),
        "the direct producer must enqueue a stream confirmation"
    );
}

// @internal
#[test]
fn resync_request_uses_the_stream_and_is_honored_by_the_contact() {
    let CohortPairFixture {
        relays,
        _alice_install,
        bob_install: _bob_install,
        mut alice,
        mut bob,
        alice_id,
        ..
    } = CohortPairFixture::new();
    let bob_device = *bob.identity().unwrap().device_id();

    assert_eq!(alice.request_card_resync().unwrap(), 1);
    assert_eq!(
        alice
            .storage()
            .pending()
            .count_all_pending_updates()
            .unwrap(),
        0,
        "resync must not use the retired mailbox outbox"
    );
    assert!(
        alice
            .storage()
            .stream()
            .load_outbox()
            .unwrap()
            .has_active_kind(
                &StreamDirectionId::Contact(bob_device),
                vauchi_core::notice::stream::KIND_RESYNC_REQUEST,
            ),
        "the request must wait in the durable stream outbox"
    );

    for _ in 0..3 {
        tick_and_deliver(&relays, &mut alice);
    }
    for _ in 0..6 {
        tick_and_deliver(&relays, &mut bob);
    }
    assert_eq!(
        bob.storage()
            .sync()
            .load_resync_honored_day(&alice_id)
            .unwrap(),
        Some(vauchi_core::network::mailbox_token::current_day_epoch(
            relays.clock.unix_seconds(),
        )),
        "Bob must honor Alice's resync request once on this day"
    );
}

// @internal
#[test]
fn contact_stream_control_kinds_do_not_collide() {
    use vauchi_core::notice::stream::{
        KIND_IDENTITY_REVOKED, KIND_RECIPROCITY_ANSWER, KIND_RECIPROCITY_CONFIRM,
        KIND_RESYNC_REQUEST,
    };

    assert_eq!(KIND_RECIPROCITY_CONFIRM, 0x03);
    assert_eq!(KIND_RECIPROCITY_ANSWER, 0x07);
    assert_eq!(KIND_RESYNC_REQUEST, 0x0a);
    assert_eq!(KIND_IDENTITY_REVOKED, 0x14);
    let mut kinds = [
        KIND_RECIPROCITY_CONFIRM,
        KIND_RECIPROCITY_ANSWER,
        KIND_RESYNC_REQUEST,
        KIND_IDENTITY_REVOKED,
    ];
    kinds.sort_unstable();
    assert!(kinds.windows(2).all(|pair| pair[0] != pair[1]));
}

// @internal
#[test]
fn a_confirmed_contact_answers_a_waiting_peer_over_the_cohort_stream() {
    let CohortPairFixture {
        relays,
        _alice_install,
        bob_install: _bob_install,
        mut alice,
        mut bob,
        alice_id,
        bob_id,
        ..
    } = CohortPairFixture::new();

    let mut alice_of_bob = alice.get_contact(&bob_id).unwrap().unwrap();
    alice_of_bob.set_reciprocity(vauchi_core::exchange::reciprocity::Reciprocity::Confirmed);
    alice
        .storage()
        .contacts()
        .save_contact(&alice_of_bob)
        .unwrap();
    let mut bob_of_alice = bob.get_contact(&alice_id).unwrap().unwrap();
    bob_of_alice.set_reciprocity(vauchi_core::exchange::reciprocity::Reciprocity::Pending);
    bob.storage()
        .contacts()
        .save_contact(&bob_of_alice)
        .unwrap();

    for _ in 0..12 {
        tick_and_deliver(&relays, &mut bob);
        tick_and_deliver(&relays, &mut alice);
        if bob
            .get_contact(&alice_id)
            .unwrap()
            .unwrap()
            .reciprocity(relays.clock.unix_seconds())
            == vauchi_core::exchange::reciprocity::Reciprocity::Confirmed
        {
            break;
        }
    }

    let confirmed = bob.get_contact(&alice_id).unwrap().unwrap();
    assert_eq!(
        confirmed.reciprocity(relays.clock.unix_seconds()),
        vauchi_core::exchange::reciprocity::Reciprocity::Confirmed,
        "Alice's answer must confirm Bob"
    );
    assert_eq!(
        confirmed.confirmation_channel(),
        Some(vauchi_core::exchange::reciprocity::ConfirmationChannel::RelaySync)
    );
    assert_eq!(
        alice
            .get_contact(&bob_id)
            .unwrap()
            .unwrap()
            .reciprocity(relays.clock.unix_seconds()),
        vauchi_core::exchange::reciprocity::Reciprocity::Confirmed,
        "Alice remains confirmed and never needs another answer"
    );
    assert_eq!(
        bob.queue_reciprocity_confirmations().unwrap(),
        0,
        "a confirmed peer stops producing confirmations"
    );
}

// @internal
#[test]
fn resync_request_defers_explicitly_when_the_stream_outbox_is_full() {
    let CohortPairFixture {
        relays: _relays,
        _alice_install,
        bob_install: _bob_install,
        alice,
        bob,
        ..
    } = CohortPairFixture::new();
    let direction = StreamDirectionId::Contact(*bob.identity().unwrap().device_id());
    let signer = SigningKeyPair::generate();
    let now = alice.storage().clock().unix_seconds();
    let mut snapshot = alice.storage().stream().load_outbox_snapshot().unwrap();
    for i in 0..SMALL_BUDGET_PER_DIRECTION {
        snapshot
            .outbox
            .enqueue_v1(
                direction,
                [0x99; 16],
                &signer,
                EnqueueRequest {
                    kind: 0x01,
                    barrier_key: [0; 16],
                    subject_key: [0; 16],
                    payload: vec![i as u8; 16],
                    coalesce: false,
                    bypass_admission: true,
                },
                now,
            )
            .expect("fill the small-message outbox");
    }
    alice.storage().stream().save_outbox_cas(&snapshot).unwrap();

    assert!(matches!(
        alice.request_card_resync(),
        Err(vauchi_core::VauchiError::SendDeferred)
    ));
}
