// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Candidate encodings for slices 9a and 9c, measured beside today's.
//!
//! Each candidate is a stand-in built here by re-encoding today's
//! serialized structures; the app writes none of them. The signatures in a
//! device list cover the decoded fields, not the JSON text
//! (`identity/device.rs`, `signing_data`), so a re-encoding keeps them
//! valid.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::Value;
use vauchi_core::sync::device_sync::{GroupedStamps, StampingDevice};
use vauchi_core::sync::{ContactDeviceRegistrySyncData, FieldStamp};

use crate::address_book::{Devices, Notes, Stamps, stamps};
use crate::{
    Book, CONTACTS, Measured, PART_POSTED, PLANNED_PART_CAP, TOMBSTONES, UPPER_BOUND,
    largest_within,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Encoding {
    /// What today's link sends: every contact, the stamps in Core's
    /// grouped form, no picture references (`Book::todays_link`).
    TodaysLink,
    /// Today's serialization, with the stamp map and the picture
    /// references M1 appends.
    Today,
    /// (e1) Keys, device ids, signatures and hashes as base64 strings in
    /// the contact device lists, the stamp map and the picture references.
    Base64,
    /// (e2) As `Base64`, and each stamp names its device by its index in
    /// the owner's device list, or by its base64 id when the list does
    /// not hold it.
    Base64DeviceIndex,
    /// (e2g) As `Base64DeviceIndex`, and the stamps grouped per contact,
    /// each contact id once: the plan's "grouped per contact" (10.1).
    /// Keys with no contact id sit whole in a group of their own.
    GroupedDeviceIndex,
}

/// `value` with every array of 16 or more byte values, and every hex
/// `signature` or `sha256`, written as one base64 string.
pub fn compact(value: Value) -> Value {
    match value {
        Value::Array(items) if is_bytes(&items) => {
            let bytes: Vec<u8> = items
                .iter()
                .filter_map(Value::as_u64)
                .map(|n| n as u8)
                .collect();
            Value::String(STANDARD.encode(bytes))
        }
        Value::Array(items) => Value::Array(items.into_iter().map(compact).collect()),
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(key, value)| {
                    let value = match (key.as_str(), value) {
                        ("signature" | "sha256", Value::String(text)) => match hex::decode(&text) {
                            Ok(bytes) => Value::String(STANDARD.encode(bytes)),
                            Err(_) => Value::String(text),
                        },
                        (_, value) => compact(value),
                    };
                    (key, value)
                })
                .collect(),
        ),
        other => other,
    }
}

/// Whether `value` still holds an array that `compact` would rewrite.
fn holds_bytes(value: &Value) -> bool {
    match value {
        Value::Array(items) => is_bytes(items) || items.iter().any(holds_bytes),
        Value::Object(map) => map.values().any(holds_bytes),
        _ => false,
    }
}

/// The candidate pieces of `book`'s first 20 contacts in `encoding`, and
/// each contact's broadcast inside its device list, hold no byte array.
fn assert_compacted(book: &Book, encoding: Encoding) {
    let sample: Value =
        serde_json::from_str(&book.encoded(20, None, encoding)).expect("snapshot JSON");
    for field in ["contact_device_registries", "field_timestamps", "pictures"] {
        assert!(
            sample[field].is_array() || sample[field].is_object(),
            "{encoding:?}: {field} is in the snapshot"
        );
        assert!(
            !holds_bytes(&sample[field]),
            "{encoding:?}: {field} still holds a byte array"
        );
    }
    for list in sample["contact_device_registries"]
        .as_array()
        .expect("lists")
    {
        let broadcast: Value =
            serde_json::from_str(list["broadcast_json"].as_str().expect("a string"))
                .expect("broadcast JSON");
        assert!(
            !holds_bytes(&broadcast),
            "{encoding:?}: a broadcast still holds a byte array"
        );
    }
}

fn is_bytes(items: &[Value]) -> bool {
    items.len() >= 16 && items.iter().all(|v| v.as_u64().is_some_and(|n| n <= 255))
}

/// The contacts' device lists with their broadcasts and pins compacted;
/// each broadcast stays a JSON string inside the snapshot, as today.
pub fn device_lists<'a>(lists: impl Iterator<Item = &'a ContactDeviceRegistrySyncData>) -> String {
    let lists: Vec<Value> = lists
        .map(|list| {
            let broadcast: Value =
                serde_json::from_str(&list.broadcast_json).expect("today's broadcast JSON");
            let mut value = compact(serde_json::to_value(list).expect("plain data"));
            value["broadcast_json"] = Value::String(compact(broadcast).to_string());
            value
        })
        .collect();
    serde_json::to_string(&lists).expect("plain JSON")
}

/// Prints the realistic shape (b) under today's format and each candidate,
/// with mixed and with single-device contact lists. `mixed` holds
/// `UPPER_BOUND` realistic contacts with mixed device lists.
pub fn table(mixed: &Book) {
    let one = Book::with_devices(UPPER_BOUND, Notes::Realistic, Devices::One);
    for (name, book) in [("mixed", mixed), ("one device", &one)] {
        println!("contact device lists, {name}: {}", device_list_shape(book));
    }
    println!(
        "encoding | contacts in the book | snapshot bytes | deflated bytes | ratio | parts of 49,000 | \
         up from phone, padded | down to tablet, padded | largest realistic in 32 parts"
    );
    let rows = [
        (
            "(b) planned, today's serialization, mixed device lists",
            mixed,
            Encoding::Today,
        ),
        (
            "(b1) planned, today's serialization, one device a contact",
            &one,
            Encoding::Today,
        ),
        (
            "(e1) candidate: base64, mixed device lists",
            mixed,
            Encoding::Base64,
        ),
        (
            "(e1, one device) candidate e1, one device a contact",
            &one,
            Encoding::Base64,
        ),
        (
            "(e2) candidate: base64, stamps name a device index, mixed device lists",
            mixed,
            Encoding::Base64DeviceIndex,
        ),
        (
            "(e2, one device) candidate e2, one device a contact",
            &one,
            Encoding::Base64DeviceIndex,
        ),
        (
            "(e2g) candidate: e2 with stamps grouped per contact, mixed device lists",
            mixed,
            Encoding::GroupedDeviceIndex,
        ),
        (
            "(e2g, one device) candidate e2g, one device a contact",
            &one,
            Encoding::GroupedDeviceIndex,
        ),
    ];
    let todays_link = Measured::encoded(mixed, CONTACTS, Encoding::TodaysLink);
    let mut deflated = Vec::new();
    let today_row = (
        "(t) today's link: all 2,000, grouped stamps with their device table, no picture references",
        mixed,
        Encoding::TodaysLink,
    );
    for (name, book, encoding) in std::iter::once(today_row).chain(rows) {
        let measured = Measured::encoded(book, CONTACTS, encoding);
        let posted = measured.parts() * PART_POSTED;
        println!(
            "{name} | {} | {} | {} | {:.2} | {} | {posted} | {posted} | {}",
            measured.contacts,
            measured.json,
            measured.deflated,
            measured.json as f64 / measured.deflated as f64,
            measured.parts(),
            largest_within(book, PLANNED_PART_CAP, encoding),
        );
        if encoding != Encoding::TodaysLink {
            deflated.push(measured.deflated);
        }
    }
    println!(
        "(e3) not measured: no binary serializer is a dependency the test can reach \
         (postcard is vauchi-core's own and not re-exported)"
    );
    let today: Value =
        serde_json::from_str(&mixed.encoded(20, None, Encoding::Today)).expect("snapshot JSON");
    assert!(
        holds_bytes(&today["contact_device_registries"]) && holds_bytes(&today["field_timestamps"]),
        "today's device lists and stamps write byte arrays, which the candidates rewrite"
    );
    let stamps = stamps(&mixed.people[..CONTACTS], &mixed.device_ids, TOMBSTONES);
    for encoding in [
        Encoding::Base64,
        Encoding::Base64DeviceIndex,
        Encoding::GroupedDeviceIndex,
    ] {
        assert_compacted(mixed, encoding);
        let written = stamp_map(&stamps, &mixed.device_ids, encoding);
        assert!(
            read_stamps(&written, &mixed.device_ids, encoding) == stamps,
            "{encoding:?} must carry all {} stamps of the realistic book",
            stamps.len()
        );
    }
    assert!(
        todays_link.deflated < deflated[0],
        "today's link leaves out what the planned snapshot adds: {} and {}",
        todays_link.deflated,
        deflated[0]
    );
    assert!(
        deflated[2] < deflated[0] && deflated[4] < deflated[2] && deflated[6] < deflated[4],
        "each candidate must be smaller than the one before it: {deflated:?}"
    );
}

/// How many contacts list one, two or three devices, and the pins.
fn device_list_shape(book: &Book) -> String {
    let mut lists = [0usize; 4];
    let mut pins = 0;
    for person in &book.people[..CONTACTS] {
        let n = person.registry.pins.pairs().count();
        lists[n.min(3)] += 1;
        pins += n;
    }
    format!(
        "{} with one device, {} with two, {} with three; {pins} pins in all",
        lists[1], lists[2], lists[3]
    )
}

/// The stamp map in its stored order, each device id as base64 or, for
/// `Base64DeviceIndex`, as its index in `devices` where it has one.
pub fn stamp_map(stamps: &Stamps, devices: &[[u8; 32]], encoding: Encoding) -> String {
    if encoding == Encoding::GroupedDeviceIndex {
        return grouped_stamp_map(stamps, devices);
    }
    let mut out = String::from("{");
    for (n, (key, stamp)) in stamps.iter().enumerate() {
        if n > 0 {
            out.push(',');
        }
        let device = match (encoding, index_of(devices, stamp)) {
            (Encoding::Base64DeviceIndex, Some(index)) => format!("\"device\":{index}"),
            _ => format!("\"device_id\":\"{}\"", STANDARD.encode(stamp.device_id)),
        };
        out.push_str(&serde_json::to_string(key).expect("a string"));
        out.push_str(&format!(":{{\"timestamp\":{},{device}}}", stamp.timestamp));
    }
    out.push('}');
    out
}

/// The stamp's device as its index in the owner's list. A stamp may name a
/// device the list does not hold: a legacy map loads with the zero id
/// (`storage/stores/sync.rs`, `load_field_timestamps`), so the index forms
/// write such a device as its base64 id instead.
fn index_of(devices: &[[u8; 32]], stamp: &FieldStamp) -> Option<usize> {
    devices.iter().position(|d| *d == stamp.device_id)
}

/// The stamps grouped per contact, each contact id written once:
/// `{"<id>":{"<kind>":[timestamp,device],...},...}`. A key with a second
/// part (`visibility:<id>:<field>`) keeps it in its kind. A key with no id
/// (`device_registry`, which Core stamps when the owner's list changes)
/// sits whole in the group `""`, which no id can be.
fn grouped_stamp_map(stamps: &Stamps, devices: &[[u8; 32]]) -> String {
    let mut order: Vec<&str> = Vec::new();
    let mut groups: std::collections::HashMap<&str, Vec<String>> = std::collections::HashMap::new();
    for (key, stamp) in stamps {
        let (id, kind) = group_of(key);
        let device = match index_of(devices, stamp) {
            Some(index) => index.to_string(),
            None => format!("\"{}\"", STANDARD.encode(stamp.device_id)),
        };
        let entry = format!(
            "{}:[{},{device}]",
            serde_json::to_string(&kind).expect("a string"),
            stamp.timestamp
        );
        groups
            .entry(id)
            .or_insert_with(|| {
                order.push(id);
                Vec::new()
            })
            .push(entry);
    }
    let body: Vec<String> = order
        .iter()
        .map(|id| format!("\"{id}\":{{{}}}", groups[id].join(",")))
        .collect();
    format!("{{{}}}", body.join(","))
}

/// The contact id a key groups under, and the rest of the key. A key with
/// a second part (`visibility:<id>:<field>`) keeps it in its kind; one
/// with no id sits whole in the group `""`.
fn group_of(key: &str) -> (&str, String) {
    match key.split_once(':') {
        Some((kind, rest)) if !rest.is_empty() && !rest.starts_with(':') => {
            match rest.split_once(':') {
                Some((id, field)) => (id, format!("{kind}:{field}")),
                None => (rest, kind.to_string()),
            }
        }
        _ => ("", key.to_string()),
    }
}

/// The stamps as Core's link snapshot carries them: grouped per contact,
/// each stamp naming its device by its index in the section's own table.
pub fn conflict_stamps(stamps: &Stamps) -> GroupedStamps {
    let devices: Vec<[u8; 32]> = (stamps.values().map(|stamp| stamp.device_id))
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    let mut grouped = GroupedStamps {
        devices: devices.iter().copied().map(StampingDevice).collect(),
        stamps: Default::default(),
        received_sequences: Default::default(),
    };
    for (key, stamp) in stamps {
        let index = devices.binary_search(&stamp.device_id).expect("listed");
        let (id, rest) = group_of(key);
        grouped
            .stamps
            .entry(id.to_string())
            .or_default()
            .insert(rest, (stamp.timestamp, u32::try_from(index).expect("few")));
    }
    grouped
}

/// The stamps a candidate's `stamp_map` wrote, read back.
fn read_stamps(json: &str, devices: &[[u8; 32]], encoding: Encoding) -> Stamps {
    let device = |value: &Value| -> [u8; 32] {
        match (value.as_u64(), value.as_str()) {
            (Some(index), _) => devices[index as usize],
            (_, Some(text)) => STANDARD
                .decode(text)
                .expect("base64")
                .try_into()
                .expect("32 bytes"),
            _ => panic!("a device is an index or a base64 id: {value}"),
        }
    };
    let stamp = |timestamp: &Value, id: &Value| FieldStamp {
        timestamp: timestamp.as_u64().expect("a timestamp"),
        device_id: device(id),
    };
    let map: serde_json::Map<String, Value> = serde_json::from_str(json).expect("stamp JSON");
    let mut stamps = Stamps::default();
    for (key, value) in map {
        if encoding != Encoding::GroupedDeviceIndex {
            let id = value.get("device").unwrap_or(&value["device_id"]);
            stamps.insert(key, stamp(&value["timestamp"], id));
            continue;
        }
        for (kind, pair) in value.as_object().expect("a group") {
            let full = match (key.as_str(), kind.split_once(':')) {
                ("", _) => kind.clone(),
                (id, Some((kind, field))) => format!("{kind}:{id}:{field}"),
                (id, None) => format!("{kind}:{id}"),
            };
            stamps.insert(full, stamp(&pair[0], &pair[1]));
        }
    }
    stamps
}

/// Core stamps keys of no contact (`device_registry`, `deletion:state`)
/// and loads stamps of no listed device (the zero id of a legacy map,
/// `storage/stores/sync.rs`); every candidate carries both and reads back
/// what it wrote.
// @internal
#[test]
fn every_candidate_carries_stamps_of_no_contact_and_of_no_listed_device() {
    let devices = [[1; 32], [2; 32]];
    let legacy = [0; 32];
    let stamps: Stamps = [
        ("device_registry", 1_780_000_001, [1; 32]),
        ("deletion:state", 1_780_000_002, [2; 32]),
        ("contact:abc", 1_700_000_003, legacy),
        ("visibility:abc:f00d", 1_790_000_004, [2; 32]),
        ("field:", 1_790_000_005, legacy),
    ]
    .into_iter()
    .map(|(key, timestamp, device_id)| {
        (
            key.to_string(),
            FieldStamp {
                timestamp,
                device_id,
            },
        )
    })
    .collect();

    let written: Vec<(Encoding, String)> = [
        Encoding::Base64,
        Encoding::Base64DeviceIndex,
        Encoding::GroupedDeviceIndex,
    ]
    .into_iter()
    .map(|encoding| (encoding, stamp_map(&stamps, &devices, encoding)))
    .collect();

    for (encoding, json) in &written {
        assert_eq!(
            read_stamps(json, &devices, *encoding),
            stamps,
            "{encoding:?} must read back what it wrote: {json}"
        );
    }
    let grouped: Value = serde_json::from_str(&written[2].1).expect("JSON");
    assert_eq!(
        (&grouped[""]["device_registry"], &grouped["abc"]["contact"]),
        (
            &serde_json::json!([1_780_000_001u64, 0]),
            &serde_json::json!([1_700_000_003u64, STANDARD.encode(legacy)])
        ),
        "a key of no contact sits under \"\"; a device of no list is its id: {grouped}"
    );
}
