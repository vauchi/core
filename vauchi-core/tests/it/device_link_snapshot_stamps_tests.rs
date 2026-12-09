// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The stamps a link snapshot carries name the devices that wrote them
//! after adoption too, whatever the phone's stored device list did between
//! showing the QR and taking the snapshot (vauchi/private#1528). The host
//! takes the snapshot against the stored list (`full_sync_payload` in
//! `device_link_machine.rs`) while the response carries the list the QR's
//! initiator held, with the tablet appended.

use std::collections::{BTreeMap, HashMap};

use vauchi_core::Vauchi;
use vauchi_core::contact::Contact;
use vauchi_core::contact_card::ContactCard;
use vauchi_core::crypto::SymmetricKey;
use vauchi_core::exchange::{DeviceLinkQR, DeviceLinkResponder, ProximityProof};
use vauchi_core::sync::{DeviceLinkIntent, FieldStamp, SyncItem};

use crate::common::device_sync::tablet_joined_by_full_sync;
use crate::common::helpers::{create_vauchi_with_identity, offline};
use crate::common::own_devices::{device_id, device_of, list_together, orchestrator};

/// Alice's phone, her laptop and her desk computer, none listed yet.
fn three_devices() -> [Vauchi; 3] {
    let phone = create_vauchi_with_identity("Alice");
    let sibling = |number| {
        let mut device = offline(Vauchi::in_memory().expect("install"));
        device
            .set_identity(device_of(&phone, number))
            .expect("the sibling holds the identity");
        device
    };
    let (laptop, desk) = (sibling(2), sibling(3));
    [phone, laptop, desk]
}

/// One stamp by each of `devices`, under keys of its own.
fn stamps_by(devices: &[&Vauchi]) -> HashMap<String, FieldStamp> {
    (devices.iter().enumerate())
        .map(|(n, device)| {
            (
                format!("personal_note:contact-{n}"),
                FieldStamp {
                    timestamp: 1_780_000_000 + n as u64,
                    device_id: device_id(device),
                },
            )
        })
        .collect()
}

/// The phone links a tablet as its host does; `between` runs after the
/// QR was shown and before the snapshot is taken. The phone's registry is
/// not saved: the tablet's adoption is what is read here.
fn tablet_linked_after(phone: &Vauchi, between: impl FnOnce()) -> Vauchi {
    let now = phone.storage().clock().unix_seconds();
    let initiator = phone.device_link_initiator().expect("initiator");
    let qr = DeviceLinkQR::from_data_string(&initiator.qr().to_data_string()).expect("QR");
    let mut responder = DeviceLinkResponder::from_qr(qr, "Tablet".into(), now).expect("scan");
    let (confirmation, request) = initiator
        .prepare_confirmation(&responder.create_request(now).expect("request"))
        .expect("confirmation");
    let proof = ProximityProof::manual_confirmation(
        initiator.qr().link_key(),
        &confirmation.confirmation_code,
        now,
    );
    between();
    let snapshot = (orchestrator(phone).create_full_sync_payload(DeviceLinkIntent::AddDevice))
        .expect("snapshot")
        .to_json();
    let (response, _, _) = initiator
        .confirm_link_with_sync(&request, &snapshot, &proof, now)
        .expect("confirmed");
    let mut tablet = offline(Vauchi::in_memory().expect("install"));
    tablet
        .adopt_device_link_response(
            &responder.process_response(&response).expect("response"),
            "Tablet".into(),
        )
        .expect("adopted");
    tablet
}

/// Each stamp `device` holds, by the name of the device it names.
fn stamped_by<'a>(device: &Vauchi, names: &[(&'a str, &Vauchi)]) -> BTreeMap<String, &'a str> {
    let stamps = device.storage().sync().load_field_timestamps();
    (stamps.expect("stamps").into_iter())
        .map(|(key, stamp)| {
            let name = names
                .iter()
                .find(|(_, named)| device_id(named) == stamp.device_id)
                .map_or("no device of Alice's", |(name, _)| *name);
            (key, name)
        })
        .collect()
}

// A sibling listed after the QR was shown: the snapshot's list is one
// device longer than the list the response carries, where the tablet
// takes the new device's place.
// @internal
#[test]
fn a_sibling_listed_after_the_qr_keeps_its_stamps_on_the_tablet() {
    let [phone, laptop, desk] = three_devices();
    list_together(&[&phone, &laptop]);
    let stamps = stamps_by(&[&phone, &laptop, &desk]);
    phone
        .storage()
        .sync()
        .save_field_timestamps(&stamps)
        .expect("stamps");

    let tablet = tablet_linked_after(&phone, || list_together(&[&phone, &laptop, &desk]));

    let names = [
        ("phone", &phone),
        ("laptop", &laptop),
        ("desk", &desk),
        ("tablet", &tablet),
    ];
    assert_eq!(stamped_by(&tablet, &names), stamped_by(&phone, &names));
}

// The stored list holding the same devices in another order than the
// initiator's.
// @internal
#[test]
fn a_list_reordered_after_the_qr_keeps_every_stamp_on_its_device() {
    let [phone, laptop, desk] = three_devices();
    list_together(&[&phone, &laptop, &desk]);
    let stamps = stamps_by(&[&phone, &laptop, &desk]);
    phone
        .storage()
        .sync()
        .save_field_timestamps(&stamps)
        .expect("stamps");

    let tablet = tablet_linked_after(&phone, || list_together(&[&phone, &desk, &laptop]));

    let names = [
        ("phone", &phone),
        ("laptop", &laptop),
        ("desk", &desk),
        ("tablet", &tablet),
    ];
    assert_eq!(stamped_by(&tablet, &names), stamped_by(&phone, &names));
}

// Review F2: a tablet that inherits a sibling's sequenced write through the
// link snapshot must also inherit that sender's receive sequence floor, so an
// older sequenced write from that sibling is rejected on both phone and tablet,
// and inherits its stamp, so a newer sequence is decided by its stamp alike.
// @internal
#[test]
fn a_tablet_rejects_an_older_sequenced_write_from_a_sibling_after_linking() {
    let [phone, laptop, _] = three_devices();
    list_together(&[&phone, &laptop]);
    let bob = Contact::from_exchange(
        [7; 32],
        ContactCard::new("Bob"),
        SymmetricKey::generate(),
        0,
    );
    let bob_id = bob.id().to_string();
    phone.add_contact(bob).expect("Bob");
    let laptop_id = device_id(&laptop);

    let deliver = |target: &Vauchi, note: &str, timestamp: u64, seq: u64| {
        let item = SyncItem::PersonalNoteChanged {
            contact_id: bob_id.clone(),
            note: note.into(),
            timestamp,
        };
        let accepted = orchestrator(target)
            .process_ordered_items_for_testing(vec![(item, Some(seq))], &laptop_id)
            .expect("ordered receive");
        target.apply_sync_items(accepted).expect("applied")
    };

    assert_eq!(deliver(&phone, "newer", 200, 10), 1);
    let tablet = tablet_joined_by_full_sync(&phone);
    list_together(&[&phone, &tablet, &laptop]);

    // Older sequence (lower timestamp) AND older sequence (higher clock-skewed timestamp)
    // must both be rejected on phone and tablet alike.
    assert_eq!(deliver(&phone, "older", 100, 9), 0);
    assert_eq!(deliver(&tablet, "older", 100, 9), 0);
    assert_eq!(deliver(&phone, "skewed older", 999, 8), 0);
    assert_eq!(deliver(&tablet, "skewed older", 999, 8), 0);

    let note = |device: &Vauchi| device.read_personal_note(&bob_id).expect("note");
    assert_eq!(
        (note(&phone), note(&tablet)),
        (Some("newer".to_string()), Some("newer".to_string())),
        "both phone and tablet must keep the newer note against older sequences"
    );

    // A newer sequence orders nothing by itself: its stamp does (rule 1,
    // ADR-020 amendment of 2026-12-09). One below the stored stamp, which a
    // writer stamping max(clock, stored + 1) never sends, is refused on both;
    // one at or above it is applied on both.
    let refused = (
        deliver(&phone, "lower stamp", 150, 11),
        deliver(&tablet, "lower stamp", 150, 11),
    );
    let applied = (
        deliver(&phone, "newest", 201, 12),
        deliver(&tablet, "newest", 201, 12),
    );
    assert_eq!(
        (refused, applied, note(&phone), note(&tablet)),
        (
            (0, 0),
            (1, 1),
            Some("newest".to_string()),
            Some("newest".to_string())
        ),
        "(lower stamp applied, higher stamp applied, phone note, tablet note)"
    );
}

// DC-01 boundary checks on `conflict_stamps.received_sequences`: out-of-range
// device index, zero sequence, and duplicate sender entry all refuse the whole
// snapshot with nothing adopted.
// @internal
#[test]
fn malformed_received_sequence_floors_refuse_the_whole_snapshot() {
    use crate::common::device_sync::{full_sync_json_of, tablet_given_full_sync};
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD;

    let phone = create_vauchi_with_identity("Alice");
    let bob = Contact::from_exchange(
        [7; 32],
        ContactCard::new("Bob"),
        SymmetricKey::generate(),
        0,
    );
    phone.add_contact(bob).expect("Bob");
    let base: serde_json::Value = serde_json::from_str(&full_sync_json_of(&phone)).expect("JSON");

    let cases = [
        (
            "out-of-range device index",
            serde_json::json!({
                "devices": [STANDARD.encode([9; 32])],
                "stamps": {},
                "received_sequences": {"": {"device_registry": [[1, 5]]}}
            }),
            "a receive floor names device 1 of a table of 1",
        ),
        (
            "zero sequence",
            serde_json::json!({
                "devices": [STANDARD.encode([9; 32])],
                "stamps": {},
                "received_sequences": {"": {"device_registry": [[0, 0]]}}
            }),
            "a receive floor has sequence 0",
        ),
        (
            "duplicate sender index",
            serde_json::json!({
                "devices": [STANDARD.encode([9; 32])],
                "stamps": {},
                "received_sequences": {"": {"device_registry": [[0, 5], [0, 6]]}}
            }),
            "duplicate receive floor for the same sender and key",
        ),
    ];

    for (label, section, expected_err) in cases {
        let mut snapshot = base.clone();
        snapshot["conflict_stamps"] = section;
        let (tablet, applied) = tablet_given_full_sync(&phone, &snapshot.to_string());
        assert_eq!(
            (
                applied.map_err(|error| error.to_string()),
                tablet.list_contacts().expect("contacts").len(),
            ),
            (Err(format!("Deserialization failed: {expected_err}")), 0),
            "case: {label}"
        );
    }
}
