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
use vauchi_core::sync::ContactDeviceRegistrySyncData;

use crate::address_book::{Devices, Notes, Stamps};
use crate::{Book, CONTACTS, Measured, PART_POSTED, PLANNED_PART_CAP, UPPER_BOUND, largest_within};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Encoding {
    /// Today's serialization, with the stamp map and the picture
    /// references M1 appends.
    Today,
    /// (e1) Keys, device ids, signatures and hashes as base64 strings in
    /// the contact device lists, the stamp map and the picture references.
    Base64,
    /// (e2) As `Base64`, and each stamp names its device by its index in
    /// the owner's device list.
    Base64DeviceIndex,
    /// (e2g) As `Base64DeviceIndex`, and the stamps grouped per contact,
    /// each contact id once: the plan's "grouped per contact" (10.1).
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
        "encoding | contacts | snapshot bytes | deflated bytes | ratio | parts of 49,000 | \
         up from phone, padded | down to tablet, padded | largest realistic in 32 parts"
    );
    let rows = [
        (
            "(b) today's format, mixed device lists",
            mixed,
            Encoding::Today,
        ),
        (
            "(b1) today's format, one device a contact",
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
    let mut deflated = Vec::new();
    for (name, book, encoding) in rows {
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
        deflated.push(measured.deflated);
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
    for encoding in [
        Encoding::Base64,
        Encoding::Base64DeviceIndex,
        Encoding::GroupedDeviceIndex,
    ] {
        assert_compacted(mixed, encoding);
    }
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
/// `Base64DeviceIndex`, as its index in `devices`.
pub fn stamp_map(stamps: &Stamps, devices: &[[u8; 32]], encoding: Encoding) -> String {
    if encoding == Encoding::GroupedDeviceIndex {
        return grouped_stamp_map(stamps, devices);
    }
    let mut out = String::from("{");
    for (n, (key, stamp)) in stamps.iter().enumerate() {
        if n > 0 {
            out.push(',');
        }
        let device = match encoding {
            Encoding::Base64DeviceIndex => {
                let index = devices.iter().position(|d| *d == stamp.device_id);
                format!("\"device\":{}", index.expect("one of the owner's devices"))
            }
            _ => format!("\"device_id\":\"{}\"", STANDARD.encode(stamp.device_id)),
        };
        out.push_str(&serde_json::to_string(key).expect("a string"));
        out.push_str(&format!(":{{\"timestamp\":{},{device}}}", stamp.timestamp));
    }
    out.push('}');
    out
}

/// The stamps grouped per contact, each contact id written once:
/// `{"<id>":{"<kind>":[timestamp,device index],...},...}`. A key with a
/// second part (`visibility:<id>:<field>`) keeps it in its kind.
fn grouped_stamp_map(stamps: &Stamps, devices: &[[u8; 32]]) -> String {
    let mut order: Vec<&str> = Vec::new();
    let mut groups: std::collections::HashMap<&str, Vec<String>> = std::collections::HashMap::new();
    for (key, stamp) in stamps {
        let (kind, rest) = key.split_once(':').expect("kind:id");
        let (id, kind) = match rest.split_once(':') {
            Some((id, field)) => (id, format!("{kind}:{field}")),
            None => (rest, kind.to_string()),
        };
        let index = devices
            .iter()
            .position(|d| *d == stamp.device_id)
            .expect("one of the owner's devices");
        let entry = format!(
            "{}:[{},{index}]",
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
