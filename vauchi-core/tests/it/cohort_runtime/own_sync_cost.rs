// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Slice 5b traffic and backlog measurements (vauchi/private#1486, sections
//! 3.8 & 3.9, OQ11):
//!
//! 1. Per received card at 2, 3, and 10 own devices (all pinned by the contact):
//!    bodies published, content records published, kind-3 notices published &
//!    read, and applies/discards per device, plus wrapped `ContactCardUpdated`
//!    size & part count for typical and near-max card-path cards.
//! 2. Large items (largest valid contact, 8 KiB full picture carried as raw
//!    bytes, 10-device registry, 100-member group, 1,000-char note): exact
//!    wire bytes, part count, total content records, open ticks (`FAST`), and
//!    background sessions (`BACKGROUND`).
//! 3. Background-only tablet clearing 200 weekly-editing contacts: background
//!    sessions needed and share of weekly content slots.

use vauchi_core::api::sync::DeviceSyncOrchestrator;
use vauchi_core::card::{ContactCard, ContactField, FieldType, MAX_CARD_SIZE_BYTES};
use vauchi_core::clock::Clock as _;
use vauchi_core::contact::Contact;
use vauchi_core::crypto::{SigningKeyPair, SymmetricKey};
use vauchi_core::exchange::{DeviceLinkQR, DeviceLinkResponder, ProximityProof};
use vauchi_core::identity::MAX_DEVICES;
use vauchi_core::notice::card::SignedCard;
use vauchi_core::notice::content::{MAX_BODY_BYTES, record_count};
use vauchi_core::notice::session::{BACKGROUND, FAST};
use vauchi_core::notice::stream::{
    KIND_SYNC_ITEM, KIND_SYNC_ITEM_PART, RecipientSlot, StreamEnvelopeV2, build_sync_item_part,
    encode_sync_item, max_v2_payload_bytes, recipient_tag, sync_item_part_count,
};
use vauchi_core::sync::{ContactSyncData, DeviceLinkIntent, GroupSyncData, SyncItem};
use vauchi_core::{Identity, Vauchi};

use crate::common::avatars::max_size_avatar;
use crate::common::cohort_relay::cohort_meet;
use crate::common::own_devices::{device_id, device_of, orchestrator, publish};
use crate::common::relay_installs::{Install, Relays};

/// Measures exact V2-sealed bodies, content records, and kind-3 notices for one
/// `SyncItem` sent to `siblings` other own devices (`N - 1`).
fn seal_once_cost(item: &SyncItem, siblings: usize) -> (usize, usize, usize, usize, usize) {
    let wire = item.encode_for_stream().expect("encode_for_stream");
    let single_cap = max_v2_payload_bytes(siblings).expect("cap");
    let sender = [0x11u8; 32];
    let identity_pub = [0x22u8; 32];
    let signing = SigningKeyPair::from_seed(&[0x33u8; 32]);
    let mut recips: Vec<RecipientSlot> = (0..siblings)
        .map(|i| {
            let mut id = [0u8; 32];
            id[0] = (i + 1) as u8;
            RecipientSlot {
                recipient_tag: recipient_tag(&identity_pub, &id),
                sequence: 1,
                low: 1,
            }
        })
        .collect();
    recips.sort_by_key(|r| r.recipient_tag);

    let single_wire = 8 + wire.len();
    if single_wire <= single_cap {
        let payload = encode_sync_item(1, &wire).expect("encode_sync_item");
        let body = StreamEnvelopeV2 {
            kind: KIND_SYNC_ITEM,
            barrier_key: [0; 16],
            subject_key: [0; 16],
            recipients: recips,
            payload,
        }
        .encode_signed(&identity_pub, &sender, &signing)
        .expect("seal single");
        let records = record_count(body.len()).expect("record_count") as usize;
        return (wire.len(), 1, body.len(), records, siblings);
    }

    let parts = sync_item_part_count(wire.len()).expect("part_count") as usize;
    let mut total_body_bytes = 0usize;
    let mut total_records = 0usize;
    for idx in 0..parts {
        let part = build_sync_item_part([0xAA; 16], 1, &wire, idx as u16).expect("part");
        let payload = part.encode().expect("encode part");
        let body = StreamEnvelopeV2 {
            kind: KIND_SYNC_ITEM_PART,
            barrier_key: [0; 16],
            subject_key: [0; 16],
            recipients: recips.clone(),
            payload,
        }
        .encode_signed(&identity_pub, &sender, &signing)
        .expect("seal part");
        total_body_bytes += body.len();
        total_records += record_count(body.len()).expect("record_count") as usize;
    }
    (
        wire.len(),
        parts,
        total_body_bytes,
        total_records,
        parts * siblings,
    )
}

/// Builds a card right below the single-body card-path limit (`MAX_BODY_BYTES`)
/// as `SignedCard` carries it on the cohort card path.
fn max_card_path_card() -> ContactCard {
    let mut card = ContactCard::new("Bob");
    let identity = Identity::create("Bob", 0);
    let signing = SigningKeyPair::from_seed(&[0x44u8; 32]);
    for n in 0..20 {
        let field = ContactField::new(FieldType::Custom, &format!("f{n:02}"), &"x".repeat(200), 0);
        let mut candidate = card.clone();
        candidate.add_field(field.clone()).expect("field");
        let signed = SignedCard::sign(&candidate, &identity, &signing, [0x55; 16], 1);
        if signed.map(|b| b.len()).unwrap_or(usize::MAX) > MAX_BODY_BYTES {
            break;
        }
        card = candidate;
    }
    card
}

/// Builds the largest valid contact card at `MAX_CARD_SIZE_BYTES` with an exact
/// 8,192-byte WebP avatar and maximum fields.
fn largest_valid_card_with_full_webp() -> ContactCard {
    let base = ContactCard::new("Carol");
    let mut val = serde_json::to_value(&base).expect("val");
    val["avatar"] = serde_json::to_value(max_size_avatar()).expect("avatar");
    let mut card: ContactCard = serde_json::from_value(val).expect("card");
    for n in 0.. {
        let field =
            |value: &str| ContactField::new(FieldType::Custom, &format!("{n:064}"), value, 0);
        card.add_field(field(&"v".repeat(1_000))).expect("field");
        if card.validate_size().is_ok() {
            continue;
        }
        let over = serde_json::to_vec(&card).expect("json").len() - MAX_CARD_SIZE_BYTES;
        let last = card.fields().last().expect("field").id().to_string();
        card.remove_field(&last).expect("removed");
        if let Some(left) = 1_000usize.checked_sub(over) {
            card.add_field(field(&"v".repeat(left))).expect("field");
        }
        break;
    }
    card
}

fn link_named_with_state(phone: &Vauchi, sibling: &mut Vauchi, name: &str, now: u64) {
    let identity = phone.identity().expect("identity");
    let registry = phone
        .storage()
        .device()
        .load_device_registry_if_own(identity)
        .expect("reg")
        .expect("own reg");
    let state =
        DeviceSyncOrchestrator::new(phone.storage(), identity.create_device_info(now), registry)
            .create_full_sync_payload(DeviceLinkIntent::AddDevice)
            .expect("full sync")
            .to_json();
    let initiator = phone.device_link_initiator().expect("initiator");
    let qr = DeviceLinkQR::from_data_string(&initiator.qr().to_data_string()).expect("qr");
    let mut responder = DeviceLinkResponder::from_qr(qr, name.into(), now).expect("responder");
    let request = responder.create_request(now).expect("request");
    let (confirm, parsed) = initiator.prepare_confirmation(&request).expect("confirm");
    let proof = ProximityProof::manual_confirmation(
        initiator.qr().link_key(),
        &confirm.confirmation_code,
        now,
    );
    let (response, new_registry, _) = initiator
        .confirm_link_with_sync(&parsed, &state, &proof, now)
        .expect("confirm link");
    DeviceSyncOrchestrator::persist_device_registry_change(
        phone.storage(),
        identity,
        &new_registry,
        now,
    )
    .expect("persist reg");
    let completed = responder
        .process_response(&response)
        .expect("process response");
    sibling
        .adopt_device_link_response(&completed, name.into())
        .expect("adopt link");
}

/// End-to-end measurement with `n_devices` linked own devices (all pinned by
/// Bob): Bob edits once, all `n_devices` receive directly and pass on
/// `ContactCardUpdated` to every other own device until idle.
fn measure_n_devices_pass_on(n_devices: usize) {
    assert!(n_devices >= 2);
    let relays = Relays::start();
    let installs: Vec<Install> = (0..=n_devices).map(|_| Install::new()).collect();
    let mut bob = installs[0].open(&relays);
    let mut devices: Vec<Vauchi> = installs[1..].iter().map(|i| i.open(&relays)).collect();
    bob.create_identity("Bob").expect("Bob");
    devices[0].create_identity("Alice").expect("Alice");

    let now = relays.clock.unix_seconds();
    let met = cohort_meet(&devices[0], &bob, now);

    // Link N - 1 sibling devices from device 0 with distinct names + Bob's contact.
    for i in 1..n_devices {
        let (left, right) = devices.split_at_mut(i);
        link_named_with_state(&left[0], &mut right[0], &format!("Device {i}"), now);
    }
    // Give every device the final N-device registry and have Bob pin all N.
    let alice_id = devices[0].identity().expect("Alice identity");
    let final_reg = devices[0]
        .storage()
        .device()
        .load_device_registry_if_own(alice_id)
        .expect("reg")
        .expect("own reg");
    let broadcast = devices[0]
        .own_registry_broadcast(alice_id)
        .expect("broadcast");
    for dev in &devices[1..] {
        dev.storage()
            .device()
            .save_device_registry(&final_reg)
            .expect("save final reg");
    }
    bob.storage()
        .device()
        .save_contact_device_registry(&met.a_at_b, &broadcast, alice_id.signing_public_key(), now)
        .expect("Bob pins all N Alice devices");

    // Warm up all pairwise own-device epoch-1 directions + contact directions
    // until every device's pending table and stream outbox are completely empty.
    for _ in 0..20 {
        publish(&relays, &mut bob);
        for dev in &mut devices {
            publish(&relays, dev);
        }
        let all_idle = devices.iter().all(|d| {
            orchestrator(d).devices_with_pending().is_empty()
                && d.storage()
                    .stream()
                    .load_outbox_snapshot()
                    .expect("outbox")
                    .outbox
                    .total_entries()
                    == 0
        });
        if all_idle {
            break;
        }
    }

    // Bob makes ONE card edit visible to Alice and publishes it.
    let marker = format!("pass-on-{n_devices}@example.invalid");
    let mut card = bob.own_card().expect("card").expect("Bob own card");
    let field = ContactField::new(FieldType::Email, "Email", &marker, 0);
    let field_id = field.id().to_string();
    card.add_field(field).expect("field");
    bob.update_own_card(&card).expect("Bob edit");
    bob.set_contact_visibility_override(&met.a_at_b, &field_id, true)
        .expect("Bob shows field to Alice");
    publish(&relays, &mut bob);
    publish(&relays, &mut bob);

    // Count exact stream outbox admissions (bodies & notices) produced across
    // all N own devices during the settle phase.
    let device_ids: Vec<[u8; 32]> = devices.iter().map(device_id).collect();
    let mut total_bodies = 0usize;
    let mut total_records = 0usize;
    let mut total_notices_sent = 0usize;
    let mut saw_own_admit: Vec<bool> = vec![false; n_devices];
    let mut rounds = 0usize;

    for round in 1..=25 {
        rounds = round;
        for (idx, dev) in devices.iter_mut().enumerate() {
            publish(&relays, dev);
            if !saw_own_admit[idx] {
                let snap = dev
                    .storage()
                    .stream()
                    .load_outbox_snapshot()
                    .expect("outbox");
                if snap.outbox.total_entries() > 0 {
                    // Find the V2 body in outbox (all N-1 siblings share 1 body).
                    let my_id = device_ids[idx];
                    let mut counted_body = false;
                    let mut notices_here = 0usize;
                    for &peer_id in &device_ids {
                        if peer_id == my_id {
                            continue;
                        }
                        let dir =
                            vauchi_core::notice::stream::StreamDirectionId::OwnDevice(peer_id);
                        if let Some(body) = snap
                            .outbox
                            .encoded_body(&dir, 1)
                            .or_else(|| (1..=64u32).find_map(|s| snap.outbox.encoded_body(&dir, s)))
                        {
                            notices_here += 1;
                            if !counted_body {
                                total_bodies += 1;
                                total_records += record_count(body.len()).expect("rc") as usize;
                                counted_body = true;
                            }
                        }
                    }
                    if counted_body {
                        total_notices_sent += notices_here;
                        saw_own_admit[idx] = true;
                    }
                }
            }
        }
        let all_have_edit = devices.iter().all(|d| {
            d.get_contact(&met.b_at_a)
                .ok()
                .flatten()
                .is_some_and(|c| c.card().fields().iter().any(|f| f.value() == marker))
        });
        let all_idle = devices.iter().all(|d| {
            orchestrator(d).devices_with_pending().is_empty()
                && d.storage()
                    .stream()
                    .load_outbox_snapshot()
                    .expect("outbox")
                    .outbox
                    .total_entries()
                    == 0
        });
        if all_have_edit && all_idle && saw_own_admit.iter().all(|&b| b) {
            break;
        }
    }

    assert!(
        devices.iter().all(|d| {
            d.get_contact(&met.b_at_a)
                .ok()
                .flatten()
                .is_some_and(|c| c.card().fields().iter().any(|f| f.value() == marker))
        }),
        "all {n_devices} devices must hold Bob's edit"
    );

    // Also measure wrapped ContactCardUpdated size for Bob's exact received card.
    let card_json = serde_json::to_string(
        devices[0]
            .get_contact(&met.b_at_a)
            .expect("get")
            .expect("Bob")
            .card(),
    )
    .expect("card json");
    let typical_item = SyncItem::ContactCardUpdated {
        contact_id: met.b_at_a.clone(),
        card_json,
        timestamp: relays.clock.unix_seconds(),
        source_device: Some(device_id(&bob)),
        revision: Some(2),
    };
    let (typ_wire, typ_parts, typ_body, typ_rec, typ_notices) =
        seal_once_cost(&typical_item, n_devices - 1);

    let max_card = max_card_path_card();
    let max_item = SyncItem::ContactCardUpdated {
        contact_id: met.b_at_a.clone(),
        card_json: serde_json::to_string(&max_card).expect("max json"),
        timestamp: relays.clock.unix_seconds(),
        source_device: Some(device_id(&bob)),
        revision: Some(2),
    };
    let (max_wire, max_parts, max_body, max_rec, max_notices) =
        seal_once_cost(&max_item, n_devices - 1);

    eprintln!(
        "N={n_devices} | e2e bodies={total_bodies} ({}/dev) | e2e records={total_records} ({}/dev) | e2e notices_sent={total_notices_sent} ({}/dev) | notices_read/dev={} | applies/dev=1 direct + {} passed-on discards | settled_rounds={rounds}",
        total_bodies / n_devices,
        total_records / n_devices,
        total_notices_sent / n_devices,
        n_devices - 1,
        n_devices - 1,
    );
    eprintln!(
        "  typical ContactCardUpdated (N={n_devices}): wire={typ_wire}B parts={typ_parts} body={typ_body}B records={typ_rec}/dev ({} all) notices={typ_notices}/dev ({} all)",
        typ_rec * n_devices,
        typ_notices * n_devices,
    );
    eprintln!(
        "  max-card-path ContactCardUpdated (N={n_devices}): wire={max_wire}B parts={max_parts} body={max_body}B records={max_rec}/dev ({} all) notices={max_notices}/dev ({} all)",
        max_rec * n_devices,
        max_notices * n_devices,
    );
}

// @internal
#[test]
#[ignore = "measurement (vauchi/private#1486 slice 5b): run with --ignored --nocapture"]
fn measure_received_card_pass_on_across_device_counts() {
    eprintln!("=== Slice 5b: Per received card pass-on (N = 2, 3, 10 devices) ===");
    for n in [2usize, 3, 10] {
        measure_n_devices_pass_on(n);
    }
}

// @internal
#[test]
#[ignore = "measurement (vauchi/private#1486 slice 5b): run with --ignored --nocapture"]
fn measure_large_items_and_background_backlog() {
    eprintln!(
        "=== Slice 5b: Large item & background tablet backlog (FAST.contents={}, BACKGROUND.contents={}) ===",
        FAST.contents, BACKGROUND.contents
    );

    // 1. Largest valid contact (65,536 B JSON card with full 8 KiB WebP avatar).
    let largest_card = largest_valid_card_with_full_webp();
    let carol = Contact::from_exchange(
        *Identity::create("Carol", 0).signing_public_key(),
        largest_card,
        SymmetricKey::generate(),
        0,
    );
    let largest_item = SyncItem::ContactAdded {
        contact_data: ContactSyncData::from_contact(&carol).expect("sync data"),
        timestamp: 1_000,
    };
    let largest_plain_json = serde_json::to_vec(&largest_item).expect("plain").len();

    // 2. Full 8 KiB picture contact (card with only display name + exact 8,192 B WebP).
    let base = ContactCard::new("Pic");
    let mut val = serde_json::to_value(&base).expect("val");
    val["avatar"] = serde_json::to_value(max_size_avatar()).expect("avatar");
    let pic_card: ContactCard = serde_json::from_value(val).expect("pic card");
    let pic_contact = Contact::from_exchange(
        *Identity::create("Pic", 0).signing_public_key(),
        pic_card,
        SymmetricKey::generate(),
        0,
    );
    let pic_item = SyncItem::ContactAdded {
        contact_data: ContactSyncData::from_contact(&pic_contact).expect("pic sync data"),
        timestamp: 1_000,
    };
    let pic_plain_json = serde_json::to_vec(&pic_item).expect("plain").len();

    // 3. 10-device registry.
    let relays = Relays::start();
    let inst = Install::new();
    let mut phone = inst.open(&relays);
    phone.create_identity("Alice").expect("Alice");
    let identity = phone.identity().expect("id");
    let mut reg = identity.initial_device_registry();
    for num in 1..MAX_DEVICES as u32 {
        reg.add_device(
            device_of(&phone, num)
                .device_info()
                .to_registered(identity.master_seed()),
            identity.signing_keypair(),
        )
        .expect("add");
    }
    let reg_item = SyncItem::DeviceRegistryChanged {
        registry_json: reg.to_json(),
        version: reg.version(),
    };

    // 4. 100-member group.
    let members: Vec<String> = (0..100u8).map(|i| hex::encode([i; 32])).collect();
    let group_item = SyncItem::GroupChanged {
        group_data: GroupSyncData {
            id: "g-100".into(),
            name: "Community".into(),
            contact_ids: members,
            visible_fields: vec!["email".into()],
            created_at: 1_000,
            modified_at: 1_000,
            display_name_override: None,
            bio_override: None,
            avatar_override: None,
        },
        timestamp: 1_000,
    };

    // 5. 1,000-char personal note (4-byte UTF-8 chars).
    let note_item = SyncItem::PersonalNoteChanged {
        contact_id: hex::encode([0xAB; 32]),
        note: "😀".repeat(1_000),
        timestamp: 1_000,
    };

    let cases: [(&str, &SyncItem, Option<usize>); 5] = [
        (
            "largest contact (65 KiB card + 8 KiB WebP)",
            &largest_item,
            Some(largest_plain_json),
        ),
        (
            "8 KiB full picture contact",
            &pic_item,
            Some(pic_plain_json),
        ),
        ("10-device registry", &reg_item, None),
        ("100-member group", &group_item, None),
        ("1,000 four-byte char personal note", &note_item, None),
    ];

    for (label, item, plain_json) in cases {
        for siblings in [1usize, 9] {
            let (wire, parts, body_bytes, records, notices) = seal_once_cost(item, siblings);
            let bg_sessions = records.div_ceil(BACKGROUND.contents);
            let open_ticks = records.div_ceil(FAST.contents);
            let json_note = plain_json
                .map(|j| format!(" (plain JSON {j} B)"))
                .unwrap_or_default();
            eprintln!(
                "  {label} [{siblings} sib]: wire={wire}B{json_note} | parts={parts} | sealed_bodies={body_bytes}B | records={records} | notices={notices} | bg_sessions={bg_sessions} | open_ticks={open_ticks}"
            );
        }
    }

    // 6. Background-only tablet clearing 200 contacts editing weekly.
    let mut typical_card = ContactCard::new("Contact");
    typical_card
        .add_field(ContactField::new(
            FieldType::Email,
            "Email",
            "contact@example.invalid",
            0,
        ))
        .expect("field");
    let typical_update = SyncItem::ContactCardUpdated {
        contact_id: hex::encode([0xCD; 32]),
        card_json: serde_json::to_string(&typical_card).expect("json"),
        timestamp: 1_000,
        source_device: Some([0xEF; 32]),
        revision: Some(2),
    };
    let max_card = max_card_path_card();
    let max_update = SyncItem::ContactCardUpdated {
        contact_id: hex::encode([0xCD; 32]),
        card_json: serde_json::to_string(&max_card).expect("json"),
        timestamp: 1_000,
        source_device: Some([0xEF; 32]),
        revision: Some(2),
    };

    eprintln!("=== Background-only tablet clearing 200 weekly-editing contacts ===");
    for (label, item) in [
        ("typical received card", &typical_update),
        ("near-max card-path received card", &max_update),
    ] {
        let (wire, parts, body, rec_per_card, _) = seal_once_cost(item, 1);
        let weekly_records = 200 * rec_per_card;
        let bg_sessions_needed = weekly_records.div_ceil(BACKGROUND.contents);
        eprintln!(
            "  {label}: wire={wire}B parts={parts} body={body}B records/card={rec_per_card} -> 200 cards/wk = {weekly_records} records = {bg_sessions_needed} bg sessions (at {} slots/session)",
            BACKGROUND.contents
        );
        for (cadence, sessions_per_wk) in [
            ("hourly (168/wk)", 168usize),
            ("every 2h (84/wk)", 84),
            ("every 4h (42/wk)", 42),
            ("every 6h (28/wk)", 28),
            ("daily (7/wk)", 7),
        ] {
            let weekly_slots = sessions_per_wk * BACKGROUND.contents;
            let share_pct = (weekly_records as f64 / weekly_slots as f64) * 100.0;
            eprintln!(
                "    cadence {cadence}: {weekly_slots} weekly content slots -> {share_pct:.1}% used ({bg_sessions_needed}/{sessions_per_wk} sessions)"
            );
        }
    }
}
