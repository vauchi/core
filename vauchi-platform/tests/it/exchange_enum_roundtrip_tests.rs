// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Roundtrip tests for the `MobileCommand` / `MobileEvent` UniFFI mirror
//! enums (ADR-031). These exercise the public `From` conversions between
//! the mobile-facing enums and `vauchi_core::{Command, Event}` — the
//! command/event bridge that survived the slice-32m cycle-thread
//! retirement. Public API, so they live in `tests/` rather than inline.

use vauchi_core::{Command, Event};
use vauchi_platform::{MobileCommand, MobileEvent};

// @internal
#[test]
fn prepared_ble_advertising_keeps_its_legacy_mobile_variant_and_payload() {
    let payload = vec![1, 2, 3];
    let command = Command::BleStartAdvertising {
        service_uuid: vauchi_core::exchange::VAUCHI_BLE_SERVICE_UUID.into(),
        prepared: Some(vauchi_core::exchange::prepare_ble_peripheral(&payload).unwrap()),
        payload: payload.clone(),
    };
    match MobileCommand::from(command) {
        MobileCommand::BleStartAdvertising {
            service_uuid,
            payload: actual,
        } => {
            assert_eq!(service_uuid, vauchi_core::exchange::VAUCHI_BLE_SERVICE_UUID);
            assert_eq!(actual, payload);
        }
        other => panic!("prepared advertising mapped to the wrong mobile variant: {other:?}"),
    }
}

// @internal
#[test]
fn prepared_ble_connect_keeps_its_legacy_mobile_variant_and_peer() {
    let command = Command::BleConnect {
        device_id: "peer".into(),
        prepared: Some(vauchi_core::exchange::prepare_ble_central().unwrap()),
    };
    match MobileCommand::from(command) {
        MobileCommand::BleConnect { device_id } => assert_eq!(device_id, "peer"),
        other => panic!("prepared connect mapped to the wrong mobile variant: {other:?}"),
    }
}

// @internal
#[test]
fn direct_send_roundtrips_through_mobile_enum() {
    let cmd = Command::DirectSend {
        payload: vec![1, 2, 3],
        is_initiator: true,
        endpoint: vauchi_core::DirectEndpoint::default(),
    };
    let mobile: MobileCommand = cmd.into();
    match mobile {
        MobileCommand::DirectSend {
            payload,
            is_initiator,
        } => {
            assert_eq!(payload, vec![1, 2, 3]);
            assert!(is_initiator);
        }
        other => panic!("expected DirectSend, got {other:?}"),
    }
}

// @internal
#[test]
fn direct_payload_received_roundtrips_through_mobile_enum() {
    let evt = MobileEvent::DirectPayloadReceived {
        data: vec![4, 5, 6],
    };
    let core: Event = evt.into();
    match core {
        Event::DirectPayloadReceived { data } => {
            assert_eq!(data, vec![4, 5, 6]);
        }
        other => panic!("expected DirectPayloadReceived, got {other:?}"),
    }
}

// @internal
#[test]
fn location_result_roundtrips_through_mobile_enum() {
    let evt = MobileEvent::LocationResult {
        latitude: 47.37,
        longitude: 8.54,
        accuracy_meters: Some(12.0),
    };
    let core: Event = evt.into();
    match core {
        Event::LocationResult {
            latitude,
            longitude,
            accuracy_meters,
        } => {
            assert!((latitude - 47.37).abs() < 1e-9);
            assert!((longitude - 8.54).abs() < 1e-9);
            assert_eq!(accuracy_meters, Some(12.0));
        }
        other => panic!("expected LocationResult, got {other:?}"),
    }
}

// @internal
#[test]
fn hardware_event_json_emits_the_canonical_envelope() {
    // ADR-066 admits one public dispatch path. The codec must produce JSON
    // the canonical reader accepts, carrying the same event the typed
    // conversion produces — byte-bearing payloads included.
    let mobile = MobileEvent::BleCharacteristicNotified {
        device_id: "peer-1".into(),
        direction: vauchi_platform::MobileBleLinkDirection::Outbound,
        uuid: "a1b2c3d4-e5f6-7890-abcd-ef1234567897".into(),
        data: vec![0xde, 0xad, 0xbe, 0xef],
    };
    let expected: Event = mobile.clone().into();

    let json = vauchi_platform::hardware_event_json(mobile);
    let parsed =
        vauchi_core::event_from_json(&json).expect("canonical reader accepts codec output");

    assert_eq!(
        serde_json::to_value(&parsed).expect("serialize parsed"),
        serde_json::to_value(&expected).expect("serialize expected"),
        "codec must carry the identical event through the canonical envelope",
    );
}

// @internal
#[test]
fn hardware_event_json_qr_scan_uses_the_canonical_tag() {
    let json = vauchi_platform::hardware_event_json(MobileEvent::QrScanned {
        data: "vauchi://link?token=abc123".into(),
    });
    assert_eq!(
        json, r#"{"QrScanned":{"data":"vauchi://link?token=abc123"}}"#,
        "shells must be able to feed codec output straight to dispatch_json",
    );
}

// @internal
#[test]
fn nfc_activate_carries_framed_apdus_through_mobile_enum() {
    let cmd = Command::NfcActivate {
        payload: vec![0xAA],
        apdus: vec![vec![0x00, 0xA4], vec![0x00, 0xE0]],
    };
    let mobile: MobileCommand = cmd.into();
    match mobile {
        MobileCommand::NfcActivate { payload, apdus } => {
            assert_eq!(payload, vec![0xAA]);
            assert_eq!(apdus, vec![vec![0x00, 0xA4], vec![0x00, 0xE0]]);
        }
        other => panic!("expected NfcActivate, got {other:?}"),
    }
}

// @internal
#[test]
fn nfc_send_apdu_carries_framed_apdus_through_mobile_enum() {
    let cmd = Command::NfcSendApdu {
        data: vec![0x90, 0x00],
        apdus: vec![vec![0x90, 0x00]],
    };
    let mobile: MobileCommand = cmd.into();
    match mobile {
        MobileCommand::NfcSendApdu { data, apdus } => {
            assert_eq!(data, vec![0x90, 0x00]);
            assert_eq!(apdus, vec![vec![0x90, 0x00]]);
        }
        other => panic!("expected NfcSendApdu, got {other:?}"),
    }
}

// The mapping's catch-all turns an unlisted command into QrRequestScan, so a
// stop the app cannot name would open the scanner instead (private#770).
// @internal
#[test]
fn ble_stop_advertising_reaches_the_app_as_a_stop() {
    let mobile: MobileCommand = Command::BleStopAdvertising.into();
    assert!(
        matches!(mobile, MobileCommand::BleStopAdvertising),
        "expected BleStopAdvertising, got {mobile:?}"
    );
}

// @internal
#[test]
fn nfc_apdu_received_roundtrips_through_mobile_enum() {
    let evt = MobileEvent::NfcApduReceived {
        bytes: vec![0x6A, 0x82],
    };
    let core: Event = evt.into();
    assert_eq!(
        core,
        Event::NfcApduReceived {
            bytes: vec![0x6A, 0x82]
        }
    );
}

// @internal
#[test]
fn nfc_failed_roundtrips_through_mobile_enum() {
    let evt = MobileEvent::NfcFailed {
        reason: "tag lost".into(),
    };
    let core: Event = evt.into();
    assert_eq!(
        core,
        Event::NfcFailed {
            reason: "tag lost".into()
        }
    );
}

// @internal
#[test]
fn network_cost_changed_roundtrips_through_mobile_enum() {
    use vauchi_core::settings::NetworkCost;
    use vauchi_platform::MobileNetworkCost;
    for (mobile, core) in [
        (MobileNetworkCost::Unmetered, NetworkCost::Unmetered),
        (MobileNetworkCost::Metered, NetworkCost::Metered),
        (MobileNetworkCost::Unknown, NetworkCost::Unknown),
    ] {
        let event: Event = MobileEvent::NetworkCostChanged { cost: mobile }.into();
        assert_eq!(event, Event::NetworkCostChanged { cost: core });
    }
}

/// One sample of every `MobileEvent` variant. The exhaustive match in
/// `variant_name` has no wildcard arm, so a new variant does not compile
/// until it has a sample here.
fn every_mobile_event() -> Vec<MobileEvent> {
    use vauchi_platform::MobileBleLinkDirection::{Inbound, Outbound};
    vec![
        MobileEvent::QrScanned {
            data: "vauchi://q".into(),
        },
        MobileEvent::LocalNetworkAddressChanged {
            address: Some("192.0.2.7".into()),
        },
        MobileEvent::LocalNetworkAddressChanged { address: None },
        MobileEvent::NetworkCostChanged {
            cost: vauchi_platform::MobileNetworkCost::Unmetered,
        },
        MobileEvent::BleDeviceDiscovered {
            id: "d1".into(),
            rssi: -61,
            adv_data: vec![0, 255, 7],
        },
        MobileEvent::BleMtuNegotiated {
            device_id: "dev-1".into(),
            mtu: 247,
        },
        MobileEvent::BleGattReady {
            device_id: "dev-1".into(),
        },
        MobileEvent::BleConnected {
            device_id: "d1".into(),
            direction: Outbound,
        },
        MobileEvent::BleCharacteristicRead {
            device_id: "d1".into(),
            direction: Inbound,
            uuid: "a1b2c3d4-e5f6-7890-abcd-ef1234567890".into(),
            data: vec![1, 2, 3],
        },
        MobileEvent::BleCharacteristicNotified {
            device_id: "d1".into(),
            direction: Outbound,
            uuid: "a1b2c3d4-e5f6-7890-abcd-ef1234567891".into(),
            data: vec![],
        },
        MobileEvent::BleDisconnected {
            device_id: "d1".into(),
            direction: Inbound,
            reason: "gone".into(),
        },
        MobileEvent::NfcDataReceived {
            data: vec![0xca, 0xfe],
        },
        MobileEvent::NfcApduReceived {
            bytes: vec![0x00, 0xa4, 0x04, 0x00],
        },
        MobileEvent::NfcFailed {
            reason: "tag lost".into(),
        },
        MobileEvent::AudioSamplesRecorded {
            samples: vec![0.0, -0.5, 0.25],
            sample_rate: 44_100,
        },
        MobileEvent::AccelerometerData {
            timestamp_ms: 1_700_000_000_000,
            x_milli_g: -12,
            y_milli_g: 980,
            z_milli_g: 3,
        },
        MobileEvent::ImpactDetected {
            timestamp_ms: 42,
            magnitude_milli_g: 2_500,
        },
        MobileEvent::RelayEscrowReady {
            gate_hash: vec![9; 32],
        },
        MobileEvent::RelayEscrowBlobReceived {
            gate_hash: vec![8; 32],
            blob: vec![1, 0, 1],
        },
        MobileEvent::RelayEscrowFailed {
            gate_hash: vec![7; 32],
            reason: "timeout".into(),
        },
        MobileEvent::LinkShared,
        MobileEvent::LinkOpened {
            peer_public_key: vec![5; 32],
        },
        MobileEvent::DirectPayloadReceived { data: vec![4, 4] },
        MobileEvent::DirectCardReceived {
            ciphertext: vec![3, 3, 3],
        },
        MobileEvent::ImageReceived {
            data: vec![0x52, 0x49, 0x46, 0x46],
        },
        MobileEvent::ImagePickCancelled,
        MobileEvent::FilePickedFromUser {
            bytes: vec![0x7b, 0x7d],
            filename: "backup.vauchi".into(),
        },
        MobileEvent::FilePickCancelledByUser,
        MobileEvent::BiometricUnlockSucceeded,
        MobileEvent::UserPresenceSecretCreated {
            secret: vec![7; 32],
        },
        MobileEvent::UserPresenceSecretRevealed {
            secret: vec![9; 32],
        },
        MobileEvent::UserPresenceCheckCancelled,
        MobileEvent::UserPresenceSecretMissing,
        MobileEvent::HardwareError {
            transport: "ble".into(),
            error: "radio off".into(),
        },
        MobileEvent::HardwareUnavailable {
            transport: "nfc".into(),
        },
        MobileEvent::PermissionDenied {
            transport: "camera".into(),
        },
        MobileEvent::LocationResult {
            latitude: 47.3769,
            longitude: 8.5417,
            accuracy_meters: Some(12.5),
        },
        MobileEvent::LocationResult {
            latitude: -33.9,
            longitude: 151.2,
            accuracy_meters: None,
        },
    ]
}

fn variant_name(event: &MobileEvent) -> &'static str {
    match event {
        MobileEvent::QrScanned { .. } => "QrScanned",
        MobileEvent::LocalNetworkAddressChanged { .. } => "LocalNetworkAddressChanged",
        MobileEvent::NetworkCostChanged { .. } => "NetworkCostChanged",
        MobileEvent::BleDeviceDiscovered { .. } => "BleDeviceDiscovered",
        MobileEvent::BleConnected { .. } => "BleConnected",
        MobileEvent::BleCharacteristicRead { .. } => "BleCharacteristicRead",
        MobileEvent::BleCharacteristicNotified { .. } => "BleCharacteristicNotified",
        MobileEvent::BleDisconnected { .. } => "BleDisconnected",
        MobileEvent::BleMtuNegotiated { .. } => "BleMtuNegotiated",
        MobileEvent::BleGattReady { .. } => "BleGattReady",
        MobileEvent::NfcDataReceived { .. } => "NfcDataReceived",
        MobileEvent::NfcApduReceived { .. } => "NfcApduReceived",
        MobileEvent::NfcFailed { .. } => "NfcFailed",
        MobileEvent::AudioSamplesRecorded { .. } => "AudioSamplesRecorded",
        MobileEvent::AccelerometerData { .. } => "AccelerometerData",
        MobileEvent::ImpactDetected { .. } => "ImpactDetected",
        MobileEvent::RelayEscrowReady { .. } => "RelayEscrowReady",
        MobileEvent::RelayEscrowBlobReceived { .. } => "RelayEscrowBlobReceived",
        MobileEvent::RelayEscrowFailed { .. } => "RelayEscrowFailed",
        MobileEvent::LinkShared => "LinkShared",
        MobileEvent::LinkOpened { .. } => "LinkOpened",
        MobileEvent::DirectPayloadReceived { .. } => "DirectPayloadReceived",
        MobileEvent::DirectCardReceived { .. } => "DirectCardReceived",
        MobileEvent::ImageReceived { .. } => "ImageReceived",
        MobileEvent::ImagePickCancelled => "ImagePickCancelled",
        MobileEvent::FilePickedFromUser { .. } => "FilePickedFromUser",
        MobileEvent::FilePickCancelledByUser => "FilePickCancelledByUser",
        MobileEvent::BiometricUnlockSucceeded => "BiometricUnlockSucceeded",
        MobileEvent::UserPresenceSecretCreated { .. } => "UserPresenceSecretCreated",
        MobileEvent::UserPresenceSecretRevealed { .. } => "UserPresenceSecretRevealed",
        MobileEvent::UserPresenceCheckCancelled => "UserPresenceCheckCancelled",
        MobileEvent::UserPresenceSecretMissing => "UserPresenceSecretMissing",
        MobileEvent::HardwareError { .. } => "HardwareError",
        MobileEvent::HardwareUnavailable { .. } => "HardwareUnavailable",
        MobileEvent::PermissionDenied { .. } => "PermissionDenied",
        MobileEvent::LocationResult { .. } => "LocationResult",
    }
}

// android, iOS and macOS hand-mirrored this JSON per variant; they move
// to `hardware_event_json` (vauchi/private#547), so the codec carries the
// contract for every variant, not a sample of two.
// @internal
#[test]
fn hardware_event_json_carries_every_mobile_event_through_the_canonical_reader() {
    let events = every_mobile_event();
    let covered: std::collections::BTreeSet<_> = events.iter().map(variant_name).collect();
    assert_eq!(
        covered.len(),
        36,
        "a sample for each MobileEvent variant: {covered:?}"
    );

    for mobile in events {
        let name = variant_name(&mobile);
        let expected: Event = mobile.clone().into();

        let json = vauchi_platform::hardware_event_json(mobile);
        let parsed = vauchi_core::event_from_json(&json)
            .unwrap_or_else(|e| panic!("{name}: canonical reader rejects {json}: {e:?}"));

        assert_eq!(
            serde_json::to_value(&parsed).expect("serialize parsed"),
            serde_json::to_value(&expected).expect("serialize expected"),
            "{name}: codec output differs from the typed conversion",
        );
    }
}

// android!735, ios!752 and macos!476 wrote these three by hand before the
// variants existed (vauchi/private#740); the codec must produce the same
// bytes so moving them onto it changes nothing Core sees.
// @internal
#[test]
fn hardware_event_json_writes_the_user_presence_events_the_shells_wrote_by_hand() {
    let cases = [
        (
            MobileEvent::UserPresenceSecretCreated {
                secret: vec![1, 2, 255],
            },
            r#"{"UserPresenceSecretCreated":{"secret":[1,2,255]}}"#,
        ),
        (
            MobileEvent::UserPresenceSecretRevealed { secret: vec![0, 9] },
            r#"{"UserPresenceSecretRevealed":{"secret":[0,9]}}"#,
        ),
        (
            MobileEvent::UserPresenceCheckCancelled,
            r#""UserPresenceCheckCancelled""#,
        ),
        (
            MobileEvent::UserPresenceSecretMissing,
            r#""UserPresenceSecretMissing""#,
        ),
    ];

    for (event, expected) in cases {
        assert_eq!(vauchi_platform::hardware_event_json(event), expected);
    }
}

// @internal — P33: without these a phone cannot tell Core its MTU or that its peer subscribed.
#[test]
fn a_phone_can_report_its_mtu_and_a_ready_link() {
    let mtu: vauchi_core::Event = MobileEvent::BleMtuNegotiated {
        device_id: "AA:BB".into(),
        mtu: 247,
    }
    .into();
    assert_eq!(
        mtu,
        vauchi_core::Event::BleMtuNegotiated {
            device_id: "AA:BB".into(),
            mtu: 247,
        }
    );

    let ready: vauchi_core::Event = MobileEvent::BleGattReady {
        device_id: "AA:BB".into(),
    }
    .into();
    assert_eq!(
        ready,
        vauchi_core::Event::BleGattReady {
            device_id: "AA:BB".into(),
        }
    );
}
