// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::ble::{
    CHAR_CARD_EXCHANGE, CHAR_CHALLENGE, CHAR_DATA_NOTIFY, CHAR_DATA_WRITE, CHAR_EXCHANGE_PAYLOAD,
    CHAR_HANDSHAKE_NOTIFY, CHAR_HANDSHAKE_WRITE, VAUCHI_BLE_SERVICE_UUID,
};
use crate::platform::{
    BleAdvertisedUuid, BleAdvertisementSpec, BleAdvertisingMode, BleAdvertisingParameters,
    BleAdvertisingTxPower, BleAttributeValue, BleCentralSpec, BleCharacteristicWriteSpec,
    BleDescriptorWriteCondition, BleGattCharacteristicSpec, BleGattDescriptorSpec,
    BleGattPermissions, BleGattProperties, BleGattRetrySpec, BleGattServiceSpec, BlePeripheralSpec,
    BleSubscriptionSpec, BleWriteMode,
};
use uuid::Uuid;

const CCC: &str = "00002902-0000-1000-8000-00805f9b34fb";
const CHARACTERISTICS: [&str; 7] = [
    CHAR_EXCHANGE_PAYLOAD,
    CHAR_CARD_EXCHANGE,
    CHAR_CHALLENGE,
    CHAR_HANDSHAKE_WRITE,
    CHAR_HANDSHAKE_NOTIFY,
    CHAR_DATA_WRITE,
    CHAR_DATA_NOTIFY,
];
const NOTIFICATIONS: [&str; 5] = [
    CHAR_EXCHANGE_PAYLOAD,
    CHAR_CARD_EXCHANGE,
    CHAR_CHALLENGE,
    CHAR_HANDSHAKE_NOTIFY,
    CHAR_DATA_NOTIFY,
];
const RESPONSE_WRITES: [&str; 4] = [
    CHAR_CARD_EXCHANGE,
    CHAR_CHALLENGE,
    CHAR_HANDSHAKE_WRITE,
    CHAR_HANDSHAKE_NOTIFY,
];

fn uuid(value: &str) -> Option<[u8; 16]> {
    Uuid::parse_str(value).ok().map(Uuid::into_bytes)
}

fn bytes(value: &[u8]) -> Option<BleAttributeValue> {
    if value.len() > BleAttributeValue::MAX_BYTES {
        return None;
    }
    BleAttributeValue::new(value.to_vec()).ok()
}

fn characteristic(id: &str, payload: &[u8]) -> Option<BleGattCharacteristicSpec> {
    let read = id == CHAR_EXCHANGE_PAYLOAD;
    let write = RESPONSE_WRITES.contains(&id);
    let write_without_response = id == CHAR_DATA_WRITE;
    let notify = NOTIFICATIONS.contains(&id);
    let descriptors = if notify {
        vec![BleGattDescriptorSpec {
            uuid: uuid(CCC)?,
            permissions: BleGattPermissions {
                read: true,
                write: true,
            },
            value: bytes(&[])?,
        }]
    } else {
        vec![]
    };
    BleGattCharacteristicSpec::new(
        uuid(id)?,
        BleGattProperties {
            read,
            write,
            write_without_response,
            notify,
            indicate: false,
        },
        BleGattPermissions {
            read: read || notify,
            write: write || write_without_response,
        },
        bytes(if read { payload } else { &[] })?,
        descriptors,
    )
    .ok()
}

/// Prepare the legacy BLE peripheral profile from its attempt token.
/// Values exceeding the contract bounds return no preparation; prepared-data
/// executors reject absence instead of reconstructing a legacy operation.
pub fn prepare_ble_peripheral(payload: &[u8]) -> Option<BlePeripheralSpec> {
    if payload.len() > BleAttributeValue::MAX_BYTES {
        return None;
    }
    let service_uuid = uuid(VAUCHI_BLE_SERVICE_UUID)?;
    let carrier = [
        payload.first().copied().unwrap_or(0),
        payload.get(1).copied().unwrap_or(0),
    ];
    let advertisement = BleAdvertisementSpec::new(
        vec![
            BleAdvertisedUuid::Uuid128(service_uuid),
            BleAdvertisedUuid::Uuid16(carrier),
        ],
        BleAdvertisingParameters {
            mode: BleAdvertisingMode::LowLatency,
            tx_power: BleAdvertisingTxPower::Medium,
            connectable: true,
            include_device_name: false,
            timeout_millis: 0,
        },
    )
    .ok()?;
    let characteristics = CHARACTERISTICS
        .iter()
        .map(|id| characteristic(id, payload))
        .collect::<Option<Vec<_>>>()?;
    let service = BleGattServiceSpec::new(service_uuid, true, characteristics).ok()?;
    BlePeripheralSpec::new(
        advertisement,
        service,
        vec![BleDescriptorWriteCondition {
            characteristic_uuid: uuid(CHAR_DATA_NOTIFY)?,
            descriptor_uuid: uuid(CCC)?,
            value_prefix: bytes(&[1])?,
        }],
    )
    .ok()
}

/// Prepare central discovery, subscriptions and retries for legacy BLE peers.
pub fn prepare_ble_central() -> Option<BleCentralSpec> {
    let subscriptions = NOTIFICATIONS
        .iter()
        .map(|id| {
            Some(BleSubscriptionSpec {
                characteristic_uuid: uuid(id)?,
                descriptor_uuid: uuid(CCC)?,
                value: bytes(&[1, 0])?,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    let write_modes = RESPONSE_WRITES
        .iter()
        .map(|id| {
            Some(BleCharacteristicWriteSpec {
                characteristic_uuid: uuid(id)?,
                mode: BleWriteMode::WithResponse,
            })
        })
        .chain(std::iter::once(Some(BleCharacteristicWriteSpec {
            characteristic_uuid: uuid(CHAR_DATA_WRITE)?,
            mode: BleWriteMode::WithoutResponse,
        })))
        .collect::<Option<Vec<_>>>()?;
    BleCentralSpec::new(
        uuid(VAUCHI_BLE_SERVICE_UUID)?,
        247,
        vec![uuid(CHAR_HANDSHAKE_WRITE)?],
        subscriptions,
        write_modes,
        BleGattRetrySpec::new(vec![400; 15], vec![150; 30], vec![150; 8], 1500).ok()?,
    )
    .ok()
}
