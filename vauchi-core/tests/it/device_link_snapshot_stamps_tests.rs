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
use vauchi_core::exchange::{DeviceLinkQR, DeviceLinkResponder, ProximityProof};
use vauchi_core::sync::{DeviceLinkIntent, FieldStamp};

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
#[ignore = "private#1528: stamps name a device by its index in the stored list, which the response's list need not match"]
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
#[ignore = "private#1528: stamps name a device by its index in the stored list, which the response's list need not match"]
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
