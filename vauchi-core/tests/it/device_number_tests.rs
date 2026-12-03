// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A device's number names the keys it derives from the master seed, so it
//! is never printed, and each format reads back the number it wrote
//! (vauchi/private#1500).

use vauchi_core::Identity;
use vauchi_core::identity::DeviceNumber;

/// Decimal 2596069105. The number's own Debug must print no digit at all;
/// a holder's Debug must hold neither the decimal spelling nor a four-digit
/// run of the hexadecimal one.
const DISTINCTIVE: u32 = 0x9abc_def1;

// @internal
#[test]
fn debug_prints_nothing_of_the_number() {
    let number = DeviceNumber::from_u32(DISTINCTIVE);
    let printed = format!("{number:?} {number:#?}");
    let exported = format!(
        "{:?}",
        vauchi_core::api::gdpr::GdprDevice {
            device_name: "Phone".into(),
            device_index: number,
            created_at: 7,
        }
    );

    assert!(!printed.chars().any(|c| c.is_ascii_digit()), "{printed}");
    for text in [&printed, &exported] {
        for spelling in ["9abc", "9ABC", "def1", "DEF1", "2596069105"] {
            assert!(!text.contains(spelling), "{text}");
        }
    }
}

// @internal
#[test]
fn the_first_device_is_the_stored_form_of_zero() {
    assert_eq!(
        DeviceNumber::first_device(),
        DeviceNumber::from_le_bytes([0; 4])
    );
    assert_eq!(DeviceNumber::first_device().to_le_bytes(), [0; 4]);
    assert_eq!(
        serde_json::to_string(&DeviceNumber::first_device()).unwrap(),
        "0"
    );
    assert_eq!(
        Identity::create("Alice", 0).device_number(),
        DeviceNumber::first_device()
    );
}

// @internal
#[test]
fn the_number_round_trips_through_each_format() {
    let number = DeviceNumber::from_u32(DISTINCTIVE);

    assert_eq!(number.to_le_bytes(), [0xf1, 0xde, 0xbc, 0x9a]);
    assert_eq!(DeviceNumber::from_le_bytes(number.to_le_bytes()), number);
    let json = serde_json::to_string(&number).unwrap();
    assert_eq!(json, "2596069105");
    assert_eq!(serde_json::from_str::<DeviceNumber>(&json).unwrap(), number);
    assert_eq!(DeviceNumber::from_u32(number.to_u32()), number);
    assert_ne!(number, DeviceNumber::first_device());
}

// @internal
#[test]
fn a_json_number_outside_32_bits_is_refused() {
    for text in ["4294967296", "-1", "\"1\"", "1.5"] {
        assert!(
            serde_json::from_str::<DeviceNumber>(text).is_err(),
            "{text}"
        );
    }
}
