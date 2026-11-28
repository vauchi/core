// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

use proptest::prelude::*;
use vauchi_core::exchange::{prepare_ble_central, prepare_ble_peripheral};
use vauchi_core::platform::{
    BleAdvertisedUuid, BleGattPermissions, BleGattProperties, BleWriteMode,
};

fn uuid(last: u8) -> [u8; 16] {
    uuid::Uuid::parse_str(&format!("a1b2c3d4-e5f6-7890-abcd-ef12345678{last:02x}"))
        .unwrap()
        .into_bytes()
}

fn ccc() -> [u8; 16] {
    uuid::Uuid::parse_str("00002902-0000-1000-8000-00805f9b34fb")
        .unwrap()
        .into_bytes()
}

// @scenario: contact_exchange.feature :: Discover nearby Vauchi users via BLE
#[test]
fn prepared_ble_peripheral_keeps_all_seven_legacy_characteristic_contracts() {
    let payload = vec![0x42; 32];
    let prepared = prepare_ble_peripheral(&payload).unwrap();
    let expected = [
        (0x91, true, false, false, true),
        (0x92, false, true, false, true),
        (0x93, false, true, false, true),
        (0x94, false, true, false, false),
        (0x95, false, true, false, true),
        (0x96, false, false, true, false),
        (0x97, false, false, false, true),
    ];
    assert_eq!(prepared.service.characteristics().len(), expected.len());
    for (characteristic, (last, read, write, write_without_response, notify)) in
        prepared.service.characteristics().iter().zip(expected)
    {
        assert_eq!(characteristic.uuid, uuid(last));
        assert_eq!(
            characteristic.properties,
            BleGattProperties {
                read,
                write,
                write_without_response,
                notify,
                indicate: false,
            }
        );
        assert_eq!(
            characteristic.permissions,
            BleGattPermissions {
                read: read || notify,
                write: write || write_without_response,
            }
        );
        assert_eq!(
            characteristic.initial_value.as_bytes(),
            if read { payload.as_slice() } else { &[] }
        );
        assert_eq!(characteristic.descriptors().len(), usize::from(notify));
        for descriptor in characteristic.descriptors() {
            assert_eq!(descriptor.uuid, ccc());
            assert_eq!(
                descriptor.permissions,
                BleGattPermissions {
                    read: true,
                    write: true
                }
            );
            assert_eq!(descriptor.value.as_bytes(), b"");
        }
    }
    let readiness = prepared.readiness_conditions();
    assert_eq!(readiness.len(), 1);
    assert_eq!(readiness[0].characteristic_uuid, uuid(0x97));
    assert_eq!(readiness[0].descriptor_uuid, ccc());
    assert_eq!(readiness[0].value_prefix.as_bytes(), &[1]);
}

// @scenario: contact_exchange.feature :: Discover nearby Vauchi users via BLE
#[test]
fn prepared_ble_central_supplies_the_notification_profile_and_both_write_modes() {
    let prepared = prepare_ble_central().unwrap();
    let subscriptions = prepared.subscriptions();
    assert_eq!(subscriptions.len(), 5);
    for (subscription, last) in subscriptions.iter().zip([0x91, 0x92, 0x93, 0x95, 0x97]) {
        assert_eq!(subscription.characteristic_uuid, uuid(last));
        assert_eq!(subscription.descriptor_uuid, ccc());
        assert_eq!(subscription.value.as_bytes(), &[1, 0]);
    }
    let writes = prepared.write_modes();
    assert_eq!(writes.len(), 5);
    for (write, last) in writes.iter().zip([0x92, 0x93, 0x94, 0x95, 0x96]) {
        assert_eq!(write.characteristic_uuid, uuid(last));
        assert_eq!(
            write.mode,
            if last == 0x96 {
                BleWriteMode::WithoutResponse
            } else {
                BleWriteMode::WithResponse
            }
        );
    }
}

// @scenario: generic_presentation_protocol.feature :: Invalid boundary input fails safely
#[test]
fn prepared_ble_payload_limit_is_exact_and_excess_data_is_not_truncated() {
    let maximum = prepare_ble_peripheral(&vec![7; 512]).unwrap();
    assert_eq!(
        maximum.service.characteristics()[0]
            .initial_value
            .as_bytes(),
        &[7; 512]
    );
    assert_eq!(prepare_ble_peripheral(&vec![7; 513]), None);
    assert_eq!(prepare_ble_peripheral(&vec![7; 1024 * 1024]), None);
}

proptest! {
    // @scenario: contact_exchange.feature :: Discover nearby Vauchi users via BLE
    #[test]
    fn prepared_ble_carrier_and_read_value_preserve_arbitrary_bounded_tokens(
        payload in proptest::collection::vec(any::<u8>(), 0..=512)
    ) {
        let prepared = prepare_ble_peripheral(&payload).unwrap();
        let expected_carrier = [payload.first().copied().unwrap_or(0), payload.get(1).copied().unwrap_or(0)];
        prop_assert_eq!(prepared.advertisement.service_uuids(), &[
            BleAdvertisedUuid::Uuid128(uuid(0x90)), BleAdvertisedUuid::Uuid16(expected_carrier),
        ]);
        prop_assert_eq!(prepared.service.characteristics()[0].initial_value.as_bytes(), payload.as_slice());
    }
}
