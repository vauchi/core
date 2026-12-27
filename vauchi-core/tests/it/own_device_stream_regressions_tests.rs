// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Slice 5b Codex review (`r26120723535733853`) and redteam (`r26120723541334055`)
//! regression tests for own-device ordered-stream sync carriage (vauchi/private#1486).

#![cfg(all(feature = "network-http", feature = "testing"))]

use std::time::Duration;

use vauchi_core::clock::Clock as _;
use vauchi_core::contact::Contact;
use vauchi_core::contact_card::{ContactCard, ContactField, FieldType};
use vauchi_core::crypto::SymmetricKey;
use vauchi_core::notice::stream::{
    EnqueueRequest, KIND_SYNC_ITEM, KIND_SYNC_ITEM_PART, MAX_CONCURRENT_INBOUND_TRANSFERS,
    MAX_OUTBOUND_TRANSFERS, MAX_SYNC_ITEM_BYTES, MAX_SYNC_ITEM_PARTS, StreamDirectionId,
    SyncPartAssembler, build_sync_item_part, sync_item_part_count,
};
use vauchi_core::sync::device_sync::{ContactCardRevisionSyncData, DeviceSyncPayload};
use vauchi_core::sync::{ContactSyncData, GroupSyncData, SyncItem};
use vauchi_core::{Identity, Vauchi};
use vauchi_core_testkit::scenarios::duress_mode::worker::{
    link_device_named, link_tablet, link_tablet_with_the_phone_s_state,
};

use crate::common::own_devices::{
    carry, device_id, linked_then_met, met_then_linked, own_devices, publish,
};
use crate::common::relay_installs::{Install, Relays, sync};
use crate::common::signed_gateway::NOW;

struct ThreeWarmDevices {
    relays: Relays,
    _installs: [Install; 3],
    devices: [Vauchi; 3],
}

fn three_warm_devices(name_b: &str, name_c: &str) -> ThreeWarmDevices {
    let relays = Relays::start();
    let installs = [Install::new(), Install::new(), Install::new()];
    let [mut d0, mut d1, mut d2] = installs.each_ref().map(|i| i.open(&relays));
    d0.create_identity("Alice").expect("Alice");
    link_device_named(&d0, &mut d1, name_b);
    link_device_named(&d0, &mut d2, name_c);
    let reg = d0
        .storage()
        .device()
        .load_device_registry_if_own(d0.identity().expect("id"))
        .expect("reg")
        .expect("own reg");
    d1.storage()
        .device()
        .save_device_registry(&reg)
        .expect("d1 reg");
    d2.storage()
        .device()
        .save_device_registry(&reg)
        .expect("d2 reg");
    for _ in 0..8 {
        publish(&relays, &mut d0);
        publish(&relays, &mut d1);
        publish(&relays, &mut d2);
    }
    ThreeWarmDevices {
        relays,
        _installs: installs,
        devices: [d0, d1, d2],
    }
}

/// Review F1 regression: when a third sibling is revoked on device 1 and
/// device 2 receives the signed `DeviceRegistryChanged`, `save_device_registry`
/// increments `notice_runtime.row_version` inside the `prepare_runtime`
/// transaction; the transaction must commit both the revoked registry and the
/// advanced cursor instead of rolling back with `NoticeMoved`.
// @internal
#[test]
fn review_f1_revoking_third_sibling_commits_registry_and_cursor_on_receiver() {
    let mut trio = three_warm_devices("Tablet", "Laptop");
    let d2_id = device_id(&trio.devices[2]);
    trio.devices[0].revoke_device(2).expect("revoke d2");
    for _ in 0..8 {
        publish(&trio.relays, &mut trio.devices[0]);
        publish(&trio.relays, &mut trio.devices[1]);
        let d1_reg = trio.devices[1]
            .storage()
            .device()
            .load_device_registry_if_own(trio.devices[1].identity().expect("id"))
            .expect("d1 reg")
            .expect("reg");
        if !d1_reg.active_devices().iter().any(|d| d.device_id == d2_id) {
            return;
        }
    }
    panic!("d1 failed to commit d2 revocation over own-device stream");
}

/// Review F2 regression: `WipeThisDevice` bypasses a full 32-item unacked small
/// outbox so Leave Vauchi publishes the wipe even when the sibling queue is full;
/// and if the sibling is still in epoch 0 (unable to emit), `tell_other_devices_to_wipe`
/// returns `false` instead of reporting success before publication.
// @internal
#[test]
fn review_f2_wipe_bypasses_full_small_outbox_and_reports_false_if_unpublished() {
    let relays = Relays::start();
    let installs = [Install::new(), Install::new()];
    let [mut phone, mut tablet] = installs.each_ref().map(|i| i.open(&relays));
    phone.create_identity("Alice").expect("Alice");
    link_tablet(&phone, &mut tablet);
    phone
        .schedule_identity_deletion(vauchi_core::api::DeletionChoice {
            erase_guardian_set: false,
            wipe_other_devices: true,
        })
        .expect("schedule");
    assert!(
        !phone.tell_other_devices_to_wipe().expect("tell"),
        "unpublished WipeThisDevice on an epoch-0 sibling must return false"
    );

    let mut alice = linked_then_met();
    let tablet_id = device_id(&alice.tablet);
    let identity = alice.phone.identity().expect("id");
    let mut snap = alice
        .phone
        .storage()
        .stream()
        .load_outbox_snapshot()
        .expect("outbox");
    let dir = StreamDirectionId::OwnDevice(tablet_id);
    for i in 0..32u32 {
        let mut subj = [0u8; 16];
        subj[0..4].copy_from_slice(&(i + 1).to_be_bytes());
        let outcome = snap
            .outbox
            .enqueue_v2(
                &[tablet_id],
                identity.signing_public_key(),
                identity.device_id(),
                identity.signing_keypair(),
                EnqueueRequest {
                    kind: KIND_SYNC_ITEM,
                    barrier_key: [0; 16],
                    subject_key: subj,
                    payload: vec![b'a'; 32],
                    coalesce: false,
                    bypass_admission: false,
                },
                NOW,
            )
            .expect("fill small slot");
        assert_eq!(outcome.accepted.len(), 1);
    }
    assert_eq!(snap.outbox.len_for(&dir), 32);
    alice
        .phone
        .storage()
        .stream()
        .save_outbox_cas(&snap)
        .expect("save");
    for _ in 0..20 {
        publish(&alice.relays, &mut alice.phone);
    }
    alice.relays.clock.advance(Duration::from_secs(60));
    alice
        .phone
        .schedule_identity_deletion(vauchi_core::api::DeletionChoice {
            erase_guardian_set: false,
            wipe_other_devices: true,
        })
        .expect("schedule");
    let before = alice.relays.mark();
    let sent = alice.phone.tell_other_devices_to_wipe().expect("tell");
    assert!(
        sent,
        "WipeThisDevice must bypass the 32-item small cap and publish"
    );
    alice.relays.deliver_since(before);
    sync(&mut alice.tablet);
    assert!(
        alice.tablet.was_wiped_by_another_device(),
        "tablet must wipe after receiving the urgent bypass WipeThisDevice"
    );
}

/// Review F3 & F4 regression: removing a contact with persisted cohort
/// direction state on one device commits cleanly on the sibling (dropping its
/// direction rows without `NoticeMoved`).
// @internal
#[test]
fn review_f3_f4_contact_removed_commits_without_notice_moved() {
    let mut alice = met_then_linked(link_tablet_with_the_phone_s_state);
    let bob_id = alice.met.b_at_a.clone();
    for _ in 0..4 {
        publish(&alice.relays, &mut alice.bob);
        publish(&alice.relays, &mut alice.phone);
        publish(&alice.relays, &mut alice.tablet);
    }
    assert!(alice.tablet.get_contact(&bob_id).expect("get").is_some());

    alice.phone.remove_contact(&bob_id).expect("remove Bob");
    for _ in 0..6 {
        publish(&alice.relays, &mut alice.phone);
        publish(&alice.relays, &mut alice.tablet);
        if alice.tablet.get_contact(&bob_id).expect("get").is_none() {
            break;
        }
    }
    assert!(
        alice.tablet.get_contact(&bob_id).expect("get").is_none(),
        "tablet must commit ContactRemoved even with established cohort directions"
    );
}

/// Review F5 / Redteam F2 regression: `MAX_OUTBOUND_TRANSFERS` never exceeds
/// `MAX_CONCURRENT_INBOUND_TRANSFERS`, so interleaving the maximum outbound
/// concurrent multi-part transfers assembles 100% of items without eviction loss.
// @internal
#[test]
fn review_f5_redteam_f2_outbound_transfer_cap_never_exceeds_inbound_assembler() {
    const {
        assert!(
            MAX_OUTBOUND_TRANSFERS <= MAX_CONCURRENT_INBOUND_TRANSFERS,
            "sender concurrency cap must never exceed receiver assembler cap"
        );
    }

    let mut assembler = SyncPartAssembler::default();
    let payloads: Vec<Vec<u8>> = (0..MAX_OUTBOUND_TRANSFERS)
        .map(|i| vec![b'a' + (i as u8); 4_200])
        .collect();
    for (i, payload) in payloads.iter().enumerate() {
        let mut tid = [0u8; 16];
        tid[0] = (i + 1) as u8;
        let p0 = build_sync_item_part(tid, (i + 1) as u64, payload, 0).expect("p0");
        assert!(assembler.insert_part(p0, 1_000).is_none());
    }
    let mut completed = 0usize;
    for (i, payload) in payloads.iter().enumerate() {
        let mut tid = [0u8; 16];
        tid[0] = (i + 1) as u8;
        let p1 = build_sync_item_part(tid, (i + 1) as u64, payload, 1).expect("p1");
        let done = assembler
            .insert_part(p1, 1_010)
            .expect("must assemble without eviction");
        assert_eq!(done.payload_json, *payload);
        completed += 1;
    }
    assert_eq!(completed, MAX_OUTBOUND_TRANSFERS);
}

/// Review F6 regression: an in-memory emergency wipe clears `pending_remote_wipe`
/// in `stream_states` so recreating an identity on the same engine is not wiped.
// @internal
#[test]
fn review_f6_in_memory_emergency_wipe_clears_pending_remote_wipe() {
    let mut engine = Vauchi::in_memory().expect("in_memory");
    engine.create_identity("Alice").expect("id");
    engine
        .storage()
        .stream()
        .set_pending_remote_wipe()
        .expect("set wipe");
    assert!(engine.apply_pending_wipe().expect("apply wipe"));
    assert!(
        !engine
            .storage()
            .stream()
            .has_pending_remote_wipe()
            .expect("flag cleared"),
        "pending_remote_wipe must be cleared after in-memory wipe"
    );
    engine.create_identity("Alice2").expect("new id");
    assert!(
        !engine.apply_pending_wipe().expect("second check"),
        "recreated identity must not be wiped by stale pending_remote_wipe"
    );
}

/// Review F7 / Redteam F3 regression: version-1, version-2, and version-3
/// compact link snapshots still decode cleanly via `from_wire_bytes`, while v4
/// preserves revisions, owed pictures, and ADR-089 root-delegated pins.
// @internal
#[test]
fn review_f7_redteam_f3_v1_compact_snapshot_bytes_still_decode() {
    let empty = DeviceSyncPayload::empty();
    let v4_bytes = empty.to_compact_bytes().expect("v4 encode");
    assert_eq!(v4_bytes[0], 4);

    assert_eq!(&v4_bytes[v4_bytes.len() - 3..], &[0x00, 0x00, 0x00]);
    let mut v3_bytes = v4_bytes[..v4_bytes.len() - 1].to_vec();
    v3_bytes[0] = 3;
    let decoded_v3 = DeviceSyncPayload::from_wire_bytes(&v3_bytes).expect("v3 must decode");
    assert_eq!(decoded_v3.version, 0);
    assert!(decoded_v3.contact_card_revisions.is_empty());
    assert!(decoded_v3.owed_pictures.is_empty());
    assert!(decoded_v3.contact_root_delegated_pins.is_empty());

    let mut v2_bytes = v4_bytes[..v4_bytes.len() - 2].to_vec();
    v2_bytes[0] = 2;
    let decoded_v2 = DeviceSyncPayload::from_wire_bytes(&v2_bytes).expect("v2 must decode");
    assert_eq!(decoded_v2.version, 0);
    assert!(decoded_v2.contact_card_revisions.is_empty());
    assert!(decoded_v2.owed_pictures.is_empty());
    assert!(decoded_v2.contact_root_delegated_pins.is_empty());

    let mut v1_bytes = v4_bytes[..v4_bytes.len() - 3].to_vec();
    v1_bytes[0] = 1;
    let decoded_v1 = DeviceSyncPayload::from_wire_bytes(&v1_bytes).expect("v1 must decode");
    assert_eq!(decoded_v1.version, 0);
    assert!(decoded_v1.contact_card_revisions.is_empty());
    assert!(decoded_v1.owed_pictures.is_empty());
    assert!(decoded_v1.contact_root_delegated_pins.is_empty());

    let mut with_rev = DeviceSyncPayload::empty();
    with_rev
        .contact_card_revisions
        .push(ContactCardRevisionSyncData {
            contact_id: hex::encode([0xAB; 32]),
            source_device: [0x11; 32],
            highest_revision: 5,
            card_hash: [0x22; 32],
            is_winner: true,
        });
    let roundtrip =
        DeviceSyncPayload::from_wire_bytes(&with_rev.to_compact_bytes().expect("encode v3"))
            .expect("decode v3");
    assert_eq!(roundtrip.contact_card_revisions.len(), 1);
    assert_eq!(roundtrip.contact_card_revisions[0].highest_revision, 5);
    assert!(roundtrip.owed_pictures.is_empty());
}

/// Review F8 regression: when two `ContactCardUpdated` items arrive before
/// `ContactAdded`, parking keeps the higher signed revision (rev 8 over rev 7).
// @internal
#[test]
fn review_f8_parked_contact_card_revisions_keep_higher_revision() {
    let devices = own_devices(1);
    let (phone, tablet) = (&devices[0], &devices[1]);
    let bob = Contact::from_exchange(
        *Identity::create("Bob", 0).signing_public_key(),
        ContactCard::new("Bob"),
        SymmetricKey::generate(),
        0,
    );
    let bob_id = bob.id().to_string();

    let mut card_8 = ContactCard::new("Bob");
    card_8
        .add_field(ContactField::new(
            FieldType::Email,
            "Email",
            "rev8@bob.invalid",
            0,
        ))
        .expect("f8");
    let mut card_7 = ContactCard::new("Bob");
    card_7
        .add_field(ContactField::new(
            FieldType::Email,
            "Email",
            "rev7@bob.invalid",
            0,
        ))
        .expect("f7");

    let item_8 = SyncItem::ContactCardUpdated {
        contact_id: bob_id.clone(),
        card_json: serde_json::to_string(&card_8).expect("j8"),
        timestamp: 1_000,
        source_device: Some([0x33; 32]),
        revision: Some(8),
    };
    let item_7 = SyncItem::ContactCardUpdated {
        contact_id: bob_id.clone(),
        card_json: serde_json::to_string(&card_7).expect("j7"),
        timestamp: 2_000,
        source_device: Some([0x33; 32]),
        revision: Some(7),
    };
    tablet.apply_sync_items(vec![item_8, item_7]).expect("park");

    let add = SyncItem::ContactAdded {
        contact_data: ContactSyncData::from_contact(&bob).expect("data"),
        timestamp: 3_000,
    };
    carry(phone, tablet, vec![add]);

    let installed = tablet.get_contact(&bob_id).expect("get").expect("Bob");
    assert_eq!(installed.card().fields()[0].value(), "rev8@bob.invalid");
}

/// Redteam F4 regression: one sibling whose bulk budget is full (offline)
/// must not stall a multi-part transfer to a healthy sibling with free budget.
// @internal
#[test]
fn redteam_f4_full_bulk_sibling_does_not_stall_healthy_sibling_multipart() {
    let mut trio = three_warm_devices("SibB", "SibC");
    let sib_b_id = device_id(&trio.devices[1]);
    let identity = trio.devices[0].identity().expect("id");
    let mut snap = trio.devices[0]
        .storage()
        .stream()
        .load_outbox_snapshot()
        .expect("outbox");
    for _ in 0..17 {
        let outcome = snap
            .outbox
            .enqueue_v2(
                &[sib_b_id],
                identity.signing_public_key(),
                identity.device_id(),
                identity.signing_keypair(),
                EnqueueRequest {
                    kind: KIND_SYNC_ITEM_PART,
                    barrier_key: [0; 16],
                    subject_key: [0; 16],
                    payload: vec![b'z'; 3_700],
                    coalesce: false,
                    bypass_admission: true,
                },
                trio.relays.clock.unix_seconds(),
            )
            .expect("seed sib_b bulk entry");
        assert_eq!(outcome.accepted.len(), 1);
    }
    trio.devices[0]
        .storage()
        .stream()
        .save_outbox_cas(&snap)
        .expect("save");
    for _ in 0..75 {
        publish(&trio.relays, &mut trio.devices[0]);
    }

    let bob = Contact::from_exchange(
        *Identity::create("Bob", 0).signing_public_key(),
        ContactCard::new("Bob"),
        SymmetricKey::generate(),
        0,
    );
    let bob_id = bob.id().to_string();
    trio.devices[0].add_contact(bob).expect("add bob");
    let big_note = "😀".repeat(1_000);
    trio.devices[0]
        .add_personal_note(&bob_id, &big_note)
        .expect("big note");

    for _ in 0..20 {
        publish(&trio.relays, &mut trio.devices[0]);
        publish(&trio.relays, &mut trio.devices[2]);
        if matches!(trio.devices[2].read_personal_note(&bob_id), Ok(Some(ref n)) if n == &big_note)
        {
            return;
        }
    }
    panic!("healthy sibling C stalled behind offline sibling B's full bulk budget");
}

/// Redteam F5 regression: a valid 2,000-member visibility group fits within
/// `MAX_SYNC_ITEM_BYTES` and `MAX_SYNC_ITEM_PARTS`.
// @internal
#[test]
fn redteam_f5_two_thousand_member_group_fits_stream_item_ceiling() {
    let members: Vec<String> = (0..2_000u32).map(|i| format!("{i:064x}")).collect();
    let item = SyncItem::GroupChanged {
        group_data: GroupSyncData {
            id: "g-2000".into(),
            name: "Everyone".into(),
            contact_ids: members,
            visible_fields: vec!["email".into()],
            created_at: 1_000,
            modified_at: 1_000,
            display_name_override: None,
            bio_override: None,
            avatar_override: None,
            avatar_owed_ref: None,
        },
        timestamp: 1_000,
    };
    let wire = item.encode_for_stream().expect("encode");
    assert!(
        wire.len() <= MAX_SYNC_ITEM_BYTES,
        "2,000-member group ({} B) must fit MAX_SYNC_ITEM_BYTES ({MAX_SYNC_ITEM_BYTES})",
        wire.len()
    );
    let parts = sync_item_part_count(wire.len()).expect("parts");
    assert!(parts <= MAX_SYNC_ITEM_PARTS);
}

/// Redteam F6 regression: equal-revision cards from the same source device
/// converge deterministically by `card_hash` regardless of arrival order.
// @internal
#[test]
fn redteam_f6_equal_revision_same_source_converges_by_card_hash() {
    let s1 = Vauchi::in_memory().expect("s1");
    let s2 = Vauchi::in_memory().expect("s2");
    let src = [0x44; 32];
    let h1 = [0x01; 32];
    let h2 = [0x02; 32];

    assert!(
        s1.storage()
            .sync()
            .try_accept_contact_card_revision("bob", &src, 3, &h1)
            .unwrap()
    );
    assert!(
        s1.storage()
            .sync()
            .try_accept_contact_card_revision("bob", &src, 3, &h2)
            .unwrap()
    );

    assert!(
        s2.storage()
            .sync()
            .try_accept_contact_card_revision("bob", &src, 3, &h2)
            .unwrap()
    );
    assert!(
        !s2.storage()
            .sync()
            .try_accept_contact_card_revision("bob", &src, 3, &h1)
            .unwrap()
    );

    let w1 = s1
        .storage()
        .sync()
        .load_contact_card_revisions_for("bob")
        .unwrap();
    let w2 = s2
        .storage()
        .sync()
        .load_contact_card_revisions_for("bob")
        .unwrap();
    assert_eq!(w1[0].card_hash, h2);
    assert_eq!(w2[0].card_hash, h2);
}
