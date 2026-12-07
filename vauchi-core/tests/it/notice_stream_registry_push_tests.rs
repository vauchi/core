// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Stream slice 1b acceptance tests: registry push (`kind = 0x05`, 1..=3 parts
//! with part-0 barrier), K5 no-echo registry acknowledgement (`kind = 0x06`),
//! cohort runtime stream wiring, and exactly-once contact delivery across
//! duplicates and restarts (vauchi/private#1375; ordered-messages design
//! sections 3.4, 3.6 & 8.3 K5).

use vauchi_core::clock::Clock as _;
use vauchi_core::crypto::{SigningKeyPair, X25519KeyPair};
use vauchi_core::identity::{
    DeviceInfo, DeviceNumber, DeviceRegistry, Identity, RegistryBroadcast,
};
use vauchi_core::notice::stream::{
    KIND_REGISTRY_ACK, KIND_REGISTRY_PUSH, MAX_REGISTRY_PUSH_PARTS, RegistryPartAssembler,
    RegistryPushPart, RegistryStreamError, StreamDelivery, StreamDirectionId, StreamEnvelopeV1,
    StreamOutbox, StreamRegistryAck, StreamWindow, direction_label_digest, enqueue_registry_ack_v1,
    enqueue_registry_push_v1, registry_subject_key, split_registry_push,
};
use vauchi_core::sync::registry_activation::ActivationState;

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

    // Oversized > 8,192 B fails closed.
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

    // Alice links a second cohort device (registry version advances) and queues a push.
    let alice_dev2 = add_cohort_device_to_profile(&alice, 1, now);
    assert_eq!(
        bob.notice_peer_devices(&alice_id).unwrap().len(),
        1,
        "Bob starts pinning only Alice's device 0"
    );

    assert_eq!(alice.queue_registry_pushes().unwrap(), 1);
    // Run enough fast ticks for Alice's 0x05 push (up to 3 content records) + card to land.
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

    // Grow Alice's registry to 10 active cohort devices (> 3,860 B -> 2..=3 stream parts!).
    let mut expected_devices = vec![*alice.identity().unwrap().device_id()];
    for i in 1..10u32 {
        expected_devices.push(add_cohort_device_to_profile(&alice, i, now));
    }

    assert_eq!(alice.queue_registry_pushes().unwrap(), 1);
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
