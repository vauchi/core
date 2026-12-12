// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The envelope outline is the structure of a command batch with every
//! text replaced by its length: what a shell receives (node kinds, ids,
//! roles, tones, order), without what the user typed. Two shells' outlines
//! of the same surface are diffed to tell a Core difference from a shell
//! one (vauchi/private#1206, UI/UX clarity addendum step 2). It must never
//! carry a name, a number or a card value, so a dev build may log it.

use std::collections::BTreeMap;

use vauchi_app::ui::{ScreenCatalogFixture, command_outline};

fn catalog() -> ScreenCatalogFixture {
    serde_json::from_str(vauchi_app::ui::screen_catalog_fixture_json())
        .expect("checked-in screen catalog parses")
}

fn entry(code_id: &str) -> vauchi_app::ui::ScreenCatalogEntry {
    catalog()
        .screens
        .into_iter()
        .find(|s| s.code_id == code_id)
        .unwrap_or_else(|| panic!("catalog has {code_id}"))
}

// @scenario: contact_exchange.feature :: Discover nearby Vauchi users via BLE
#[test]
fn prepared_ble_outline_redacts_peripheral_tokens_but_keeps_native_structure() {
    use serde_json::json;
    use vauchi_core::exchange::prepare_ble_peripheral;

    for length in [0, 1, 32, 512] {
        let payload = vec![0xab; length];
        let command = vauchi_core::Command::BleStartAdvertising {
            service_uuid: "a1b2c3d4-e5f6-7890-abcd-ef1234567890".to_owned(),
            prepared: prepare_ble_peripheral(&payload),
            payload,
        };
        let outline = command_outline(&[command]);
        let prepared = &outline[0]["BleStartAdvertising"]["prepared"];
        assert_eq!(
            prepared["advertisement"]["service_uuids"][0]["Uuid128"],
            json!("bytes:16")
        );
        assert_eq!(
            prepared["advertisement"]["service_uuids"][1]["Uuid16"],
            json!("bytes:2")
        );
        assert_eq!(
            prepared["service"]["characteristics"][0]["initial_value"],
            json!(format!("bytes:{length}"))
        );
        assert_eq!(
            prepared["service"]["characteristics"][0]["descriptors"][0]["value"],
            json!("bytes:0")
        );
        assert_eq!(
            prepared["readiness_conditions"][0]["value_prefix"],
            json!("bytes:1")
        );
        assert_eq!(
            prepared["advertisement"]["parameters"]["connectable"],
            json!(true)
        );
        assert_eq!(
            prepared["service"]["characteristics"]
                .as_array()
                .unwrap()
                .len(),
            7
        );
    }
}

// @scenario: contact_exchange.feature :: Discover nearby Vauchi users via BLE
#[test]
fn prepared_ble_outline_redacts_subscription_bytes_and_keeps_retry_budgets() {
    use serde_json::json;
    use vauchi_core::exchange::prepare_ble_central;

    let outline = command_outline(&[vauchi_core::Command::BleConnect {
        device_id: "peer".to_owned(),
        prepared: prepare_ble_central(),
    }]);
    let prepared = &outline[0]["BleConnect"]["prepared"];
    assert_eq!(prepared["subscriptions"][0]["value"], json!("bytes:2"));
    assert_eq!(prepared["subscriptions"].as_array().unwrap().len(), 5);
    assert_eq!(prepared["requested_mtu"], json!(247));
    assert_eq!(prepared["retry"]["operation_timeout_millis"], json!(1500));
}

// @scenario: contact_exchange.feature :: Discover nearby Vauchi users via BLE
#[test]
fn ble_discovery_event_outline_hides_the_legacy_token_and_native_address() {
    let outline: serde_json::Value = serde_json::from_str(&vauchi_app::ui::event_outline_json(
        &vauchi_core::Event::BleDeviceDiscovered {
            id: "AA:BB:CC:DD:EE:FF".to_owned(),
            rssi: -42,
            adv_data: vec![0xab; 32],
        },
    ))
    .unwrap();
    assert_eq!(
        outline,
        serde_json::json!({"BleDeviceDiscovered": {
            "id": "len:17", "rssi": -42, "adv_data": "bytes:32"
        }})
    );
}

// @scenario: contact_exchange.feature :: Discover nearby Vauchi users via BLE
#[test]
fn ble_discovery_event_outline_hides_observed_uuid_bytes_but_keeps_their_widths() {
    use vauchi_core::platform::{BleAdvertisementObservation, BleServiceUuid};

    let observation = BleAdvertisementObservation::new(
        "AA:BB:CC:DD:EE:FF".to_owned(),
        -42,
        vec![
            BleServiceUuid::Uuid16([0xab; 2]),
            BleServiceUuid::Uuid32([0xab; 4]),
            BleServiceUuid::Uuid128([0xab; 16]),
            BleServiceUuid::Normalized([0xab; 16]),
        ],
    )
    .unwrap();
    let outline: serde_json::Value = serde_json::from_str(&vauchi_app::ui::event_outline_json(
        &vauchi_core::Event::BleAdvertisementObserved(observation),
    ))
    .unwrap();
    assert_eq!(
        outline,
        serde_json::json!({"BleAdvertisementObserved": {
            "id": "len:17", "rssi": -42, "service_uuids": [
                {"Uuid16": "bytes:2"}, {"Uuid32": "bytes:4"},
                {"Uuid128": "bytes:16"}, {"Normalized": "bytes:16"}
            ]
        }})
    );
}

fn flatten(value: &serde_json::Value, path: &str, out: &mut Vec<(String, String)>) {
    match value {
        serde_json::Value::Object(map) => {
            for (k, v) in map {
                flatten(v, &format!("{path}/{k}"), out);
            }
        }
        serde_json::Value::Array(items) => {
            for (i, v) in items.iter().enumerate() {
                flatten(v, &format!("{path}[{i}]"), out);
            }
        }
        serde_json::Value::String(s) => out.push((path.to_owned(), s.clone())),
        other => out.push((path.to_owned(), other.to_string())),
    }
}

// @scenario: generic_presentation_protocol :: Every shell renders the same prepared presentation
// @internal
#[test]
fn an_outline_keeps_the_structure_and_replaces_every_text_with_its_length() {
    let my_info = entry("my_info");
    let outline = command_outline(&my_info.commands);

    let mut leaves = Vec::new();
    flatten(&outline, "", &mut leaves);
    let titles: Vec<&(String, String)> = leaves
        .iter()
        .filter(|(path, _)| path.ends_with("/title"))
        .collect();
    assert!(!titles.is_empty(), "the surface and its rows carry titles");
    for (path, value) in &titles {
        assert!(
            value.starts_with("len:"),
            "{path} should be a length marker, was {value:?}"
        );
    }
    let surface_ids: Vec<&(String, String)> = leaves
        .iter()
        .filter(|(path, _)| path.ends_with("/surface_id"))
        .collect();
    assert_eq!(
        surface_ids.first().map(|(_, v)| v.as_str()),
        Some("my_info"),
        "ids stay verbatim: the diff is keyed on them"
    );
    assert!(
        leaves
            .iter()
            .any(|(path, _)| path.contains("/ReplaceSurface/")),
        "command variants stay as object keys"
    );
    assert!(
        leaves.iter().any(|(path, _)| path.contains("/List/rows[")),
        "node kinds and row order stay"
    );
}

// @internal
#[test]
fn an_outline_of_the_whole_catalog_carries_no_seeded_name_or_value() {
    let fixture = catalog();
    let seeded = [
        "Ada Lovelace",
        "Grace Hopper",
        "Alan Turing",
        "7946",
        "analytical.example.org",
        "St James",
    ];
    for screen in &fixture.screens {
        let text = command_outline(&screen.commands).to_string();
        for needle in seeded {
            assert!(
                !text.contains(needle),
                "{} outline leaks {needle:?}",
                screen.code_id
            );
        }
    }
}

// @internal
#[test]
fn the_same_batch_has_the_same_outline_every_time() {
    let my_info = entry("my_info");
    let first = command_outline(&my_info.commands);
    let second = command_outline(&my_info.commands);
    assert_eq!(first, second);
    assert_ne!(
        command_outline(&entry("my_info-empty").commands),
        first,
        "a different batch has a different outline"
    );
}

/// The Core side of the two-shell diff: one outline per catalog screen,
/// written on demand like the catalog itself.
// @internal
#[test]
#[ignore = "writes fixtures/journeys/screen_outline_v1.json from the checked-in catalog"]
fn regenerate_outline_fixture() {
    let fixture = catalog();
    let outlines: BTreeMap<String, serde_json::Value> = fixture
        .screens
        .iter()
        .map(|s| (s.code_id.clone(), command_outline(&s.commands)))
        .collect();
    let path = std::path::PathBuf::from(
        std::env::var("CARGO_MANIFEST_DIR")
            .expect("CARGO_MANIFEST_DIR is set by cargo test and cargo nextest"),
    )
    .join("fixtures/journeys/screen_outline_v1.json");
    let json = serde_json::to_string_pretty(&outlines).expect("outlines serialize");
    std::fs::write(path, format!("{json}\n")).expect("outline fixture written");
}

// @internal
#[test]
fn the_checked_in_outline_fixture_matches_the_checked_in_catalog() {
    let checked_in: BTreeMap<String, serde_json::Value> =
        serde_json::from_str(include_str!("../fixtures/journeys/screen_outline_v1.json"))
            .expect("outline fixture parses");
    let fixture = catalog();
    let fresh: BTreeMap<String, serde_json::Value> = fixture
        .screens
        .iter()
        .map(|s| (s.code_id.clone(), command_outline(&s.commands)))
        .collect();
    let drifted: Vec<&String> = fresh
        .iter()
        .filter(|(id, outline)| checked_in.get(*id) != Some(outline))
        .map(|(id, _)| id)
        .collect();
    assert!(
        drifted.is_empty(),
        "outline fixture drifted for {drifted:?}; run the ignored regenerate_outline_fixture test"
    );
}

// An event's outline names the variant and the ids Core minted, so a dev
// log can say which event reached Core after a page changed, without what
// the person typed (vauchi/private#1339).
// @internal
#[test]
fn an_event_outline_keeps_the_variant_and_ids_and_replaces_a_typed_value_with_its_length() {
    let event = vauchi_core::Event::ValueChanged {
        surface_id: vauchi_core::SurfaceId::new("onboarding").unwrap(),
        binding_id: vauchi_core::BindingId::new("surface.2.display_name").unwrap(),
        value: vauchi_core::InputValue::Text("Carol".to_owned()),
    };

    let outline = vauchi_app::ui::event_outline_json(&event);

    assert_eq!(
        outline,
        r#"{"ValueChanged":{"binding_id":"surface.2.display_name","surface_id":"onboarding","value":{"text":"len:5"}}}"#
    );
    assert!(!outline.contains("Carol"));
}

// @internal
#[test]
fn an_event_outline_of_a_tap_keeps_its_interaction_id() {
    let event = vauchi_core::Event::ActionActivated {
        surface_id: vauchi_core::SurfaceId::new("onboarding").unwrap(),
        interaction_id: vauchi_core::InteractionId::new(
            "surface.2.context.presentation.navigation.onboarding",
        )
        .unwrap(),
    };

    assert_eq!(
        vauchi_app::ui::event_outline_json(&event),
        r#"{"ActionActivated":{"interaction_id":"surface.2.context.presentation.navigation.onboarding","surface_id":"onboarding"}}"#
    );
}

// An event with no fields serializes as its bare name, which is
// structure, not content (vauchi/private#1339: `"len:23"` hid
// `PresentationInvalidated` in the first log).
// @internal
#[test]
fn an_event_outline_of_an_event_without_fields_is_its_name() {
    assert_eq!(
        vauchi_app::ui::event_outline_json(&vauchi_core::Event::PresentationInvalidated),
        r#""PresentationInvalidated""#
    );
}
