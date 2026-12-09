// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! Regression tests for MC-10 automated crypto re-review findings on Core `9c11e27a4`
//! (vauchi/private#1486 closeout).

use std::time::Duration;

use vauchi_core::clock::Clock;
use vauchi_core::crypto::{PublicKey, SigningKeyPair, X25519KeyPair};
use vauchi_core::notice::chain::PERIOD_SECONDS;
use vauchi_core::notice::direction::Sender;
use vauchi_core::notice::own_pairing::{OwnDeviceAuth, open_own_directions};
use vauchi_core::notice::stream::{
    EnqueueRequest, KIND_REGISTRY_PUSH, OutboxError, STREAM_RETENTION_SECONDS, StreamDirectionId,
    StreamEnvelopeV2, StreamOutbox, StreamPending, direction_label_digest,
};
use vauchi_core::storage::NoticeStateKind;
use vauchi_core::sync::registry_activation::{ActivationState, ActivationTracker};
use vauchi_core::sync::{ContactSyncData, SyncItem};
use vauchi_core::{ContactField, ExchangeTransport, FieldType};
use vauchi_core_testkit::relay_installs::{Install, Relays};

use crate::common::cohort_relay::cohort_meet;
use crate::common::own_devices::{device_id, linked_then_met, orchestrator, publish};

const T0: u64 = 1_780_000_000;

fn auth<'a>(
    id_pk: [u8; 32],
    sender: [u8; 32],
    receiver: [u8; 32],
    own: Option<&'a SigningKeyPair>,
    peer: PublicKey,
) -> OwnDeviceAuth<'a> {
    OwnDeviceAuth {
        identity_public: id_pk,
        sender_device_id: sender,
        receiver_device_id: receiver,
        own_signing: own,
        peer_signing: peer,
    }
}

/// MC-10 M1 (Codex A1 F2 + Claude A1 F1): when a seal-once `format = 2` body
/// was already published for sibling A in an earlier tick of the SAME week, a
/// late sibling B exiting Rule E must receive BOTH its kind-3 notice AND
/// record 0 in the same batch, and `is_entry_published(B)` must stay `false`
/// until that batch's relay receipt confirms record 0.
// @internal
#[test]
fn mc10_m1_seal_once_late_sibling_gets_record0_in_same_batch() {
    let identity_pk = [0x11; 32];
    let sender_id = [0x01; 32];
    let r1_id = [0x02; 32];
    let r2_id = [0x03; 32];
    let signer = SigningKeyPair::generate();
    let d1 = StreamDirectionId::OwnDevice(r1_id);
    let d2 = StreamDirectionId::OwnDevice(r2_id);

    let mut outbox = StreamOutbox::new();
    let out = outbox
        .enqueue_v2(
            &[r1_id, r2_id],
            &identity_pk,
            &sender_id,
            &signer,
            EnqueueRequest {
                kind: 0x10,
                subject_key: [0xAA; 16],
                barrier_key: [0; 16],
                payload: b"self-removal-revocation-payload".to_vec(),
                coalesce: false,
                bypass_admission: true,
            },
            T0,
        )
        .expect("enqueue v2");
    let r1_seq = out.accepted.iter().find(|(id, _)| *id == r1_id).unwrap().1;
    let r2_seq = out.accepted.iter().find(|(id, _)| *id == r2_id).unwrap().1;

    // Tick 10 (week w): only R1 is eligible (R2 still in epoch 0).
    let w1 = outbox.write_coupled(&d1, T0 + 10, 4, 2, |_| true, 10);
    assert_eq!(w1.notices.len(), 1);
    assert_eq!(w1.contents.len(), 1);
    outbox.acknowledge_receipt(&w1.receipt, T0 + 10);
    assert!(outbox.is_entry_published(&d1, r1_seq));
    assert!(!outbox.is_entry_published(&d2, r2_seq));

    // Tick 15 (SAME week w, 5 minutes later): R2's cursor already passed tick 10.
    // Kimi F5: with 0 content slots available, candidate count must be 0 so notice
    // grants are never wasted on a late sibling that needs record 0.
    assert_eq!(
        outbox.coupled_notice_candidates(&d2, T0 + 310, 0, |_| true),
        0,
        "late sibling needing record 0 must not count as emit-ready with 0 content slots"
    );
    assert_eq!(
        outbox.coupled_notice_candidates(&d2, T0 + 310, 1, |_| true),
        1,
        "late sibling must count as emit-ready once 1 content slot is available"
    );
    // Now R2 exits Rule E. R2 MUST get BOTH its notice AND record 0 in tick 15.
    let w2 = outbox.write_coupled(&d2, T0 + 310, 4, 2, |_| true, 15);
    assert_eq!(w2.notices.len(), 1, "R2 must receive its kind-3 notice");
    assert_eq!(
        w2.contents.len(),
        1,
        "R2 must receive record 0 in the same batch as its notice (not wait for week rollover)"
    );
    // Before relay ACK of tick 15, R2 is NOT yet published.
    assert!(!outbox.is_entry_published(&d2, r2_seq));

    // R2 assembles the body using ONLY tick 15's content records.
    let mut pending = StreamPending::new();
    pending.note(
        &w2.notices[0].message_key,
        &w2.notices[0].commitment,
        T0 + 311,
    );
    let bodies = pending.read(&w2.contents, T0 + 311);
    assert_eq!(
        bodies.len(),
        1,
        "R2 must complete the body from tick 15 alone"
    );
    let opened = StreamEnvelopeV2::decode_and_verify(
        &bodies[0],
        &identity_pk,
        &sender_id,
        &r2_id,
        &signer.public_key(),
    )
    .expect("verify format=2 body for R2");
    assert_eq!(opened.envelope.payload, b"self-removal-revocation-payload");

    // Once tick 15 is relay-ACKed, R2 is published.
    outbox.acknowledge_receipt(&w2.receipt, T0 + 310);
    assert!(outbox.is_entry_published(&d2, r2_seq));
}

/// MC-10 M2 (Claude A2 F1): a single malformed own-device sync item whose apply
/// returns `Err` must NOT roll back the entire `prepare_runtime` transaction
/// and cursors; subsequent valid edits must still arrive on the sibling.
// @internal
#[test]
fn mc10_m2_bad_own_device_item_does_not_stall_cohort_sync() {
    let mut w = linked_then_met();
    let bad_contact = ContactSyncData {
        id: "bad-contact-id".into(),
        public_key: [0x55; 32].into(),
        display_name: "Bad".into(),
        card_json: "not-valid-json".into(),
        shared_key: [0x66; 32],
        visibility_rules_json: "{invalid-json".into(),
        exchange_timestamp: w.relays.clock.unix_seconds(),
        fingerprint_verified: false,
        blocked: false,
        hidden: false,
        recovery_trusted: false,
        favorite: false,
        ignored_at: None,
        archived_at: None,
        exchange_transport: ExchangeTransport::Qr,
    };
    let bad_item = SyncItem::ContactAdded {
        contact_data: bad_contact,
        timestamp: w.relays.clock.unix_seconds(),
    };
    let mut orch = orchestrator(&w.phone);
    orch.record_local_change(bad_item).expect("stage bad item");

    // Queue a valid card edit after the malformed item.
    w.phone
        .add_own_field(ContactField::new(
            FieldType::Email,
            "Work",
            "after-bad@example.test",
            w.relays.clock.unix_seconds(),
        ))
        .expect("add valid field");

    w.relays.clock.advance(Duration::from_secs(60));
    publish(&w.relays, &mut w.phone);
    w.relays.clock.advance(Duration::from_secs(60));
    publish(&w.relays, &mut w.phone);

    // Tablet must sync cleanly without stalling or returning Err, and must apply the valid edit.
    for _ in 0..4 {
        w.relays.clock.advance(Duration::from_secs(60));
        publish(&w.relays, &mut w.tablet);
        if w.tablet.own_card().expect("card").is_some_and(|c| {
            c.fields()
                .iter()
                .any(|f| f.value() == "after-bad@example.test")
        }) {
            return;
        }
        w.relays.clock.advance(Duration::from_secs(60));
        publish(&w.relays, &mut w.phone);
    }
    let fields: Vec<String> = w
        .tablet
        .own_card()
        .expect("card")
        .unwrap()
        .fields()
        .iter()
        .map(|f| f.value().to_string())
        .collect();
    assert!(
        fields.iter().any(|v| v == "after-bad@example.test"),
        "valid edit must arrive despite preceding bad item; got {fields:?}"
    );
}

/// MC-10 M3 (Claude A2 F2): duress `SyncItem::Cover` items must NOT consume
/// `received_sequences` or `field_timestamps` slots on the receiving sibling.
// @internal
#[test]
fn mc10_m3_duress_cover_does_not_consume_ordering_slots() {
    let w = linked_then_met();
    let phone_id = device_id(&w.phone);
    let mut orch = orchestrator(&w.tablet);
    let now = w.relays.clock.unix_seconds();
    // 10,005 distinct cover items would overflow MAX_RECEIVED_SEQUENCE_KEYS (10,000)
    // if Cover consumed ordering slots.
    let covers: Vec<(SyncItem, Option<u64>)> = (1..=10_005u64)
        .map(|i| {
            (
                SyncItem::Cover {
                    filler: format!("random-filler-{i:06}"),
                    timestamp: now,
                },
                Some(i),
            )
        })
        .collect();
    let accepted = orch
        .process_ordered_items_for_testing(covers, &phone_id)
        .expect("cover items must never exhaust ordering key limit");
    assert!(
        accepted.is_empty(),
        "cover items are no-ops and should not be returned for apply"
    );
    let stamps = w
        .tablet
        .storage()
        .sync()
        .load_field_timestamps()
        .expect("load stamps");
    assert!(
        !stamps.keys().any(|k| k.starts_with("cover:")),
        "cover items must not populate field_timestamps"
    );

    // Kimi F1: fill `received_sequences` to its 10,000-key cap, confirm a normal
    // new key is rejected, then confirm security-critical WipeThisDevice still passes.
    let initial_batch: Vec<(SyncItem, Option<u64>)> = (1..=9_990u64)
        .map(|i| {
            (
                SyncItem::VisibilityChanged {
                    contact_id: w.met.b_at_a.clone(),
                    field_id: format!("f{i}"),
                    is_visible: true,
                    timestamp: now,
                },
                Some(i),
            )
        })
        .collect();
    orch.process_ordered_items_for_testing(initial_batch, &phone_id)
        .expect("fill 9,990 ordering keys");
    let mut seq = 9_991u64;
    while orch
        .process_ordered_items_for_testing(
            vec![(
                SyncItem::VisibilityChanged {
                    contact_id: w.met.b_at_a.clone(),
                    field_id: format!("f{seq}"),
                    is_visible: true,
                    timestamp: now,
                },
                Some(seq),
            )],
            &phone_id,
        )
        .is_ok()
    {
        seq += 1;
        assert!(seq <= 10_020, "ordering cap must trigger at 10,000 keys");
    }
    let wipe = SyncItem::WipeThisDevice { timestamp: now };
    let wipe_accepted = orch
        .process_ordered_items_for_testing(vec![(wipe, Some(seq + 1))], &phone_id)
        .expect("WipeThisDevice must bypass 10,000 ordering key cap");
    assert_eq!(wipe_accepted.len(), 1);
}

/// MC-10 M4 (Codex A1 F4): when kind-4 transport ACK erases a contact's
/// `0x05` registry push entry while the separate `0x06` registry ACK is lost,
/// the sender must re-arm and retry after the cooldown instead of stalling in
/// `Pushed` forever.
// @internal
#[test]
fn mc10_m4_registry_activation_rearms_after_kind4_ack_when_0x06_lost() {
    let relays = Relays::start();
    let installs = [Install::new(), Install::new()];
    let [mut alice, mut bob] = installs.each_ref().map(|i| i.open(&relays));
    alice.create_identity("Alice").expect("alice");
    bob.create_identity("Bob").expect("bob");
    let met = cohort_meet(&alice, &bob, relays.clock.unix_seconds());
    let bob_id = met.b_at_a;

    // Converge both Alice and Bob to Active so Bob is completely quiet on subsequent ticks.
    for _ in 0..6 {
        relays.clock.advance(Duration::from_secs(60));
        publish(&relays, &mut alice);
        relays.clock.advance(Duration::from_secs(60));
        publish(&relays, &mut bob);
    }

    // Force tracker into the exact F4 stuck state: Pushed for current own_version
    // with repush_allowed = false and no KIND_REGISTRY_PUSH left in StreamOutbox
    // (as if kind-4 transport ACK erased the push while Bob's `0x06` app ACK was lost).
    let own_version = alice
        .storage()
        .device()
        .load_own_device_registry(alice.identity().unwrap())
        .expect("reg")
        .unwrap()
        .version();
    let mut tracker = ActivationTracker::new();
    tracker.record_push_sent([0x42; 32], own_version);
    assert_eq!(tracker.state(), ActivationState::Pushed);
    assert!(!tracker.may_push(own_version));
    alice
        .storage()
        .registry_activation()
        .save_activation(&bob_id, &tracker)
        .expect("save stuck tracker");
    // Verify outbox has no KIND_REGISTRY_PUSH left (settled by kind-4 during convergence),
    // while keeping Alice's real monotonic `next_sequence` intact.
    let bob_dev = *bob.identity().unwrap().device_id();
    let outbox = alice.storage().stream().load_outbox().expect("load outbox");
    assert!(
        !outbox.has_active_kind(&StreamDirectionId::Contact(bob_dev), KIND_REGISTRY_PUSH),
        "precondition: kind-4 transport ACK already cleared the push entry"
    );

    // Advance past the 4h (1 background period) unacked push retry cooldown
    // with zero traffic from Bob, then catch up Bob's cursor across the idle
    // window and exchange ticks so Alice's re-push and Bob's `0x06` settle.
    relays.clock.advance(Duration::from_secs(14_400));
    for _ in 0..8 {
        relays.clock.advance(Duration::from_secs(60));
        publish(&relays, &mut alice);
        relays.clock.advance(Duration::from_secs(60));
        publish(&relays, &mut bob);
    }
    relays.clock.advance(Duration::from_secs(60));
    publish(&relays, &mut alice);

    let after = alice
        .storage()
        .registry_activation()
        .load_activation(&bob_id)
        .expect("load tracker")
        .expect("tracker exists");
    assert_eq!(
        after.state(),
        ActivationState::Active,
        "registry activation must re-arm and reach Active after cooldown when 0x06 was lost"
    );
}

/// MC-10 M5 (Codex A1 F5): archiving a contact, running a cohort tick, and
/// unarchiving must NOT permanently strand the contact's direction against `spent`.
// @internal
#[test]
fn mc10_m5_archive_tick_unarchive_preserves_contact_direction() {
    let relays = Relays::start();
    let installs = [Install::new(), Install::new()];
    let [mut alice, mut bob] = installs.each_ref().map(|i| i.open(&relays));
    alice.create_identity("Alice").expect("alice");
    bob.create_identity("Bob").expect("bob");
    let met = cohort_meet(&alice, &bob, relays.clock.unix_seconds());

    relays.clock.advance(Duration::from_secs(60));
    publish(&relays, &mut alice);
    relays.clock.advance(Duration::from_secs(60));
    publish(&relays, &mut bob);

    // Archive Bob, run a cohort tick, then unarchive Bob.
    alice.archive_contact(&met.b_at_a).expect("archive bob");
    relays.clock.advance(Duration::from_secs(60));
    publish(&relays, &mut alice);
    alice.unarchive_contact(&met.b_at_a).expect("unarchive bob");

    // Edit Alice's card (making the field visible) and sync; Bob must receive the update.
    let field = ContactField::new(
        FieldType::Email,
        "Unarchived",
        "back@example.test",
        relays.clock.unix_seconds(),
    );
    let field_id = field.id().to_owned();
    alice.add_own_field(field).expect("add field");
    alice
        .set_own_field_public(&field_id)
        .expect("set field public");
    for _ in 0..3 {
        relays.clock.advance(Duration::from_secs(60));
        publish(&relays, &mut alice);
        relays.clock.advance(Duration::from_secs(60));
        publish(&relays, &mut bob);
    }

    let contact = bob
        .get_contact(&met.a_at_b)
        .expect("load alice")
        .expect("alice exists");
    assert!(
        contact
            .card()
            .fields()
            .iter()
            .any(|f| f.value() == "back@example.test"),
        "contact direction must resume after archive -> tick -> unarchive"
    );
}

/// MC-10 M6 (Codex A1 F6): blocking a contact must scrub any persisted
/// `GroupUpdate` keys from the blocked contact's `Sender` row when the group
/// rotates, so a later copy of S cannot read superseded group keys.
// @internal
#[test]
fn mc10_m6_blocking_contact_scrubs_superseded_group_key_from_sender() {
    let relays = Relays::start();
    let installs = [Install::new(), Install::new(), Install::new()];
    let [mut alice, mut bob, mut carol] = installs.each_ref().map(|i| i.open(&relays));
    alice.create_identity("Alice").expect("alice");
    bob.create_identity("Bob").expect("bob");
    carol.create_identity("Carol").expect("carol");
    let met_bob = cohort_meet(&alice, &bob, relays.clock.unix_seconds());
    let _met_carol = cohort_meet(&alice, &carol, relays.clock.unix_seconds());

    relays.clock.advance(Duration::from_secs(60));
    publish(&relays, &mut alice);

    let bob_dev = *bob.identity().unwrap().device_id();
    let before_snap = alice
        .storage()
        .notices()
        .snapshot(&met_bob.b_at_a, NoticeStateKind::Sender, &bob_dev)
        .expect("snapshot before");
    let before_sender = Sender::load(
        before_snap.state().expect("sender saved"),
        relays.clock.unix_seconds(),
    )
    .expect("load sender");
    assert!(
        before_sender.groups().next().is_some(),
        "precondition: Bob's Sender row holds a group key before blocking"
    );

    alice.block_contact(&met_bob.b_at_a).expect("block bob");
    // Claude F7 / Kimi F2: archiving a blocked contact must NOT skip group-key scrubbing.
    alice
        .archive_contact(&met_bob.b_at_a)
        .expect("archive blocked bob");
    alice
        .add_own_field(ContactField::new(
            FieldType::Email,
            "AfterBlock",
            "carol-only@example.test",
            relays.clock.unix_seconds(),
        ))
        .expect("edit");
    relays.clock.advance(Duration::from_secs(60));
    publish(&relays, &mut alice);

    let after_snap = alice
        .storage()
        .notices()
        .snapshot(&met_bob.b_at_a, NoticeStateKind::Sender, &bob_dev)
        .expect("snapshot after");
    let after_sender = Sender::load(
        after_snap.state().expect("sender saved"),
        relays.clock.unix_seconds(),
    )
    .expect("load sender");
    assert_eq!(
        after_sender.groups().count(),
        0,
        "blocked contact's persisted Sender row must not retain superseded group keys"
    );
}

/// MC-10 M7 (Codex A1 F8): expiring the last held above-window plaintext in a
/// `StreamPending` that has zero pending keys must report `changed = true` /
/// non-empty so the runtime persists the deletion.
// @internal
#[test]
fn mc10_m7_expired_held_stream_plaintext_is_reported_and_persisted() {
    let mut pending = StreamPending::new();
    pending.hold_above_window(100, zeroize::Zeroizing::new(b"secret-body".to_vec()), T0);
    assert!(
        !pending.is_empty(),
        "StreamPending with a held body must not report is_empty() == true"
    );
    let (_, changed) = pending.read_with_progress(&[], T0 + STREAM_RETENTION_SECONDS + 1);
    assert!(
        changed,
        "expiring the last held body must report changed = true so storage persists erasure"
    );
    assert_eq!(pending.held_len(), 0);
    assert!(pending.is_empty());

    // Claude F6: end-to-end runtime storage persistence when expiring a held-only
    // StreamPending across a quiet cohort sync past the 21-day retention window.
    let mut w = linked_then_met();
    let phone_dir = StreamDirectionId::OwnDevice(device_id(&w.phone));
    let mut stored_pending = StreamPending::new();
    stored_pending.hold_above_window(
        500,
        zeroize::Zeroizing::new(b"stale-held-plaintext".to_vec()),
        w.relays.clock.unix_seconds(),
    );
    w.tablet
        .storage()
        .stream()
        .save_pending(&phone_dir, &stored_pending)
        .expect("save held-only pending");
    w.relays
        .clock
        .advance(Duration::from_secs(STREAM_RETENTION_SECONDS + 120));
    publish(&w.relays, &mut w.tablet);
    let reloaded = w
        .tablet
        .storage()
        .stream()
        .load_pending(&phone_dir)
        .expect("reload pending");
    assert_eq!(
        reloaded.held_len(),
        0,
        "quiet cohort session must persist expiry of the last held plaintext"
    );
}

/// MC-10 M9 (Claude A2 F3), under rule 1 of the monotonic stamps design
/// (vauchi/private#1486, ADR-020 amendment of 2026-12-09): a far-future
/// stamp cannot lock a conflict key, and no receiver cuts one. A stamp above
/// `STAMP_CEILING` is refused, incoming or inside a picture; a stored one
/// above it reads as none; within the ceiling the higher stamp wins, and the
/// holder's next edit is stamped `F + 1`, which wins everywhere.
// @internal
#[test]
fn mc10_m9_far_future_lww_timestamp_cannot_lock_a_key() {
    let w = linked_then_met();
    let phone_id = device_id(&w.phone);
    let tablet_id = device_id(&w.tablet);
    let now = w.relays.clock.unix_seconds();
    let mut orch = orchestrator(&w.tablet);
    let visibility_key = format!("visibility:{}:Email", w.met.b_at_a);
    let above_ceiling = SyncItem::VisibilityChanged {
        contact_id: w.met.b_at_a.clone(),
        field_id: "Email".into(),
        is_visible: false,
        timestamp: u64::MAX - 1,
    };
    let refused = orch
        .process_ordered_items_for_testing(vec![(above_ceiling, Some(1))], &phone_id)
        .expect("process")
        .len();
    let stamps = || {
        w.tablet
            .storage()
            .sync()
            .load_field_timestamps()
            .expect("stamps")
    };
    let recorded_for_refused = stamps().get(&visibility_key).copied();

    // Claude F5: a far-future stamp already stored reads as none.
    let mut poisoned = stamps();
    poisoned.insert(
        "own:bio".into(),
        vauchi_core::sync::FieldStamp {
            timestamp: u64::MAX - 1,
            device_id: phone_id,
        },
    );
    w.tablet
        .storage()
        .sync()
        .save_field_timestamps(&poisoned)
        .expect("seed poisoned stamp");
    let bio = |text: &str, timestamp: u64| SyncItem::OwnBioChanged {
        bio: Some(text.into()),
        timestamp,
    };
    let mut orch2 = orchestrator(&w.tablet);
    let over_stored = orch2
        .process_ordered_items_for_testing(vec![(bio("honest", now), Some(2))], &[0xFF; 32])
        .expect("honest edit over a stored stamp above the ceiling")
        .len();

    // Within the ceiling the higher stamp wins, an honest later clock included.
    let f = now + 10_000;
    let far = orch2
        .process_ordered_items_for_testing(vec![(bio("far", f), Some(3))], &phone_id)
        .expect("far edit")
        .len();
    let later_clock = orch2
        .process_ordered_items_for_testing(
            vec![(bio("later clock", now + 300), Some(4))],
            &[0xFF; 32],
        )
        .expect("later clock")
        .len();
    let mut card = w.tablet.own_card().expect("card").expect("own card");
    card.set_bio("the holder's next edit").expect("bio");
    w.tablet.update_own_card(&card).expect("tablet edit");
    let next_edit = stamps().get("own:bio").copied();

    // Kimi F3: a picture whose own stamp is above the ceiling is refused.
    let far_pic = SyncItem::PictureDelivered {
        target: vauchi_core::sync::PictureTarget::OwnCard,
        hash: [0u8; 32],
        bytes: Vec::new(),
        stamp: vauchi_core::sync::FieldStamp {
            timestamp: u64::MAX,
            device_id: [0xFF; 32],
        },
        timestamp: now,
    };
    let picture = orch2
        .process_ordered_items_for_testing(vec![(far_pic, Some(5))], &phone_id)
        .expect("process picture item")
        .len();
    assert_eq!(
        (
            refused,
            recorded_for_refused,
            over_stored,
            far,
            later_clock,
            next_edit,
            picture
        ),
        (
            0,
            None,
            1,
            1,
            0,
            Some(vauchi_core::sync::FieldStamp {
                timestamp: f + 1,
                device_id: tablet_id
            }),
            0
        ),
        "(above-ceiling item applied, its stamp, edit over a stored stamp above the ceiling, \
         far edit, later-clock edit, holder's next stamp, above-ceiling picture applied)"
    );
}

/// MC-10 M10 (Claude A1 F2): an own-device receiver jumping directly from
/// epoch 0 to epoch 2 in one batch must still immediately issue its Rule E
/// confirmation refresh.
// @internal
#[test]
fn mc10_m10_rule_e_bootstrap_refresh_fires_on_epoch0_to_epoch2_jump() {
    let identity_pk = [0x22; 32];
    let sender_id = [0x01; 32];
    let receiver_id = [0x02; 32];
    let s_sign = SigningKeyPair::generate();
    let r_sign = SigningKeyPair::generate();
    let s_ex = X25519KeyPair::generate();
    let r_ex = X25519KeyPair::generate();

    let (mut sender, _) = open_own_directions(
        &identity_pk,
        &sender_id,
        &s_ex,
        &receiver_id,
        r_ex.public_key(),
        T0,
    )
    .expect("open sender");
    let (_, mut receiver) = open_own_directions(
        &identity_pk,
        &receiver_id,
        &r_ex,
        &sender_id,
        s_ex.public_key(),
        T0,
    )
    .expect("open receiver");

    let s_auth = auth(
        identity_pk,
        sender_id,
        receiver_id,
        Some(&s_sign),
        r_sign.public_key(),
    );
    let r_auth = auth(
        identity_pk,
        sender_id,
        receiver_id,
        Some(&r_sign),
        s_sign.public_key(),
    );

    // Receiver issues refresh 1 at T0 and refresh 2 a week later while still in epoch 0.
    let ref1 = receiver.write_own_within(T0, 4, &r_auth);
    receiver.acknowledge();
    let ref2 = receiver.write_own_within(T0 + PERIOD_SECONDS, 4, &r_auth);
    receiver.acknowledge();

    // Sender reads both refreshes and opens both epoch 1 and epoch 2.
    sender.read_own(&ref1, T0 + 1, &s_auth);
    let open1 = sender.write_own_within(T0 + 2, 4, 4, &s_auth);
    sender.acknowledge();
    sender.read_own(&ref2, T0 + PERIOD_SECONDS + 1, &s_auth);
    let open2 = sender.write_own_within(T0 + PERIOD_SECONDS + 2, 4, 4, &s_auth);
    sender.acknowledge();

    // Receiver gets BOTH openings in a single batch and jumps 0 -> 2.
    let mut both = open1;
    both.extend(open2);
    let _ = receiver.read_own(&both, T0 + PERIOD_SECONDS + 3, &r_auth);
    assert_eq!(receiver.current_number(), 2);
    assert!(
        receiver.wants_own(T0 + PERIOD_SECONDS + 4) > 0,
        "Rule E confirmation refresh must be queued immediately when jumping 0 -> 2"
    );
}

/// MC-10 M16 (Codex A1 F10): sequence allocation must refuse once `u32::MAX`
/// is reached rather than silently saturating and reusing `u32::MAX`.
// @internal
#[test]
fn mc10_m16_stream_sequence_exhaustion_refuses_u32_max_reuse() {
    let mut outbox = StreamOutbox::new();
    let signer = SigningKeyPair::generate();
    let dir = StreamDirectionId::Contact([0x99; 32]);
    let digest = direction_label_digest(&[0x11; 32], &[0x22; 32]);
    outbox.set_next_sequence_for_testing(dir, u32::MAX);
    let first = outbox.enqueue_v1(
        dir,
        digest,
        &signer,
        EnqueueRequest {
            kind: KIND_REGISTRY_PUSH,
            subject_key: [1; 16],
            barrier_key: [0; 16],
            payload: b"a".to_vec(),
            coalesce: false,
            bypass_admission: false,
        },
        T0,
    );
    assert_eq!(
        first,
        Err(OutboxError::OutboxFull),
        "direction at u32::MAX must refuse rather than saturating and reusing u32::MAX"
    );

    // Codex F5: in enqueue_v2, one exhausted sibling defers independently without
    // rejecting delivery to a healthy sibling.
    let mut v2 = StreamOutbox::new();
    let a = [0xA1; 32];
    let b = [0xB2; 32];
    v2.set_next_sequence_for_testing(StreamDirectionId::OwnDevice(a), u32::MAX);
    let outcome = v2
        .enqueue_v2(
            &[a, b],
            &[0x11; 32],
            &[0x01; 32],
            &signer,
            EnqueueRequest {
                kind: 0x10,
                subject_key: [2; 16],
                barrier_key: [0; 16],
                payload: b"healthy-sibling".to_vec(),
                coalesce: false,
                bypass_admission: false,
            },
            T0,
        )
        .expect("healthy sibling B must be accepted when A is at u32::MAX");
    assert_eq!(outcome.accepted, vec![(b, 1)]);
    assert_eq!(outcome.deferred, vec![a]);
}

/// MC-10 M18b (Kimi A2 F3): urgent duress covers (`duress_cover:device_registry`,
/// `duress_cover:deletion:wipe_this_device`) must bypass the 32-item small-message
/// budget identically to real `DeviceRegistryChanged` / `WipeThisDevice`.
// @internal
#[test]
fn mc10_m18b_urgent_duress_cover_parity_under_small_queue_backlog() {
    let mut w = linked_then_met();
    let tablet_id = device_id(&w.tablet);
    let signer = SigningKeyPair::generate();
    let identity_pk = *w.phone.identity().unwrap().signing_public_key();
    let phone_id = device_id(&w.phone);
    let now = w.relays.clock.unix_seconds();

    // Fill tablet's small-message outbox to its 32-entry cap.
    let mut outbox = w
        .phone
        .storage()
        .stream()
        .load_outbox()
        .expect("load outbox");
    for i in 0..32u8 {
        outbox
            .enqueue_v2(
                &[tablet_id],
                &phone_id,
                &identity_pk,
                &signer,
                EnqueueRequest {
                    kind: 0x10,
                    subject_key: [i + 1; 16],
                    barrier_key: [0; 16],
                    payload: vec![b'x'; 20],
                    coalesce: false,
                    bypass_admission: false,
                },
                now,
            )
            .expect("fill small cap");
    }
    w.phone
        .storage()
        .stream()
        .save_outbox(&outbox)
        .expect("save full outbox");

    // Stage a `duress_cover:device_registry` cover item in device_sync_pending.
    let cover = SyncItem::Cover {
        filler: "z".repeat(120),
        timestamp: now,
    };
    w.phone
        .storage()
        .sync()
        .upsert_pending_item(&tablet_id, "duress_cover:device_registry", 999, &cover)
        .expect("stage urgent cover");

    // Run a sync tick: maintain_own_outbox must admit the urgent cover (bypassing
    // the 32-entry small cap), so `outbox` grows beyond the 32-entry small budget.
    w.relays.clock.advance(Duration::from_secs(60));
    publish(&w.relays, &mut w.phone);
    let after_outbox = w
        .phone
        .storage()
        .stream()
        .load_outbox()
        .expect("load outbox after sync");
    let sender_state = w
        .phone
        .storage()
        .stream()
        .load_own_sync_sender()
        .expect("load sender state");
    assert!(
        sender_state.has_in_flight(&tablet_id, "duress_cover:device_registry")
            && after_outbox.len_for(&StreamDirectionId::OwnDevice(tablet_id)) > 32,
        "duress_cover:device_registry must bypass small-queue cap identically to DeviceRegistryChanged"
    );
}
