// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Device linking speaks version 2: the QR, the request and the response
//! each name it, the response carries the device number in a 16-byte
//! field, and an input of another version, cut short or followed by more
//! bytes is refused at the parse boundary (vauchi/private#1500, #1501).

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use vauchi_core::Identity;
use vauchi_core::crypto::SymmetricKey;
use vauchi_core::crypto::{SigningKeyPair, encrypt};
use vauchi_core::exchange::{
    DeviceLinkInitiator, DeviceLinkQR, DeviceLinkRequest, DeviceLinkResponse, ExchangeError,
};
use vauchi_core::identity::{DeviceInfo, DeviceNumber, DeviceRegistry};

const SEED: [u8; 32] = [0x5e; 32];
const NOW: u64 = 1_700_000_000;

fn alice() -> Identity {
    Identity::from_device_link(
        SEED,
        "Alice".into(),
        DeviceNumber::first_device(),
        "Phone".into(),
        0,
    )
}

/// A link QR as version 1 wrote it, signed by Alice's identity key.
fn version_1_qr() -> String {
    let identity = alice();
    let signed = [
        &[1u8][..],
        identity.signing_public_key(),
        &[0x77; 32],
        &NOW.to_be_bytes(),
    ]
    .concat();
    let signature = identity.sign(&signed);
    BASE64.encode([b"WBDL".as_slice(), &signed, signature.as_bytes()].concat())
}

fn request() -> DeviceLinkRequest {
    DeviceLinkRequest {
        device_name: "Tablet".into(),
        nonce: [0x11; 32],
        device_signing_public_key: [0x22; 32],
        timestamp: 0x0102_0304_0506_0708,
    }
}

/// `version || name_len || name || nonce || device key || timestamp`
fn request_bytes() -> Vec<u8> {
    [
        &[2u8][..],
        &[6, 0, 0, 0],
        b"Tablet",
        &[0x11; 32],
        &[0x22; 32],
        &[8, 7, 6, 5, 4, 3, 2, 1],
    ]
    .concat()
}

fn registry() -> DeviceRegistry {
    DeviceRegistry::new(
        DeviceInfo::derive(&SEED, DeviceNumber::first_device(), "Phone".into(), 1_000)
            .to_registered(&SEED),
        &SigningKeyPair::from_seed(&SEED),
    )
}

/// `version || seed || name_len || name || number[16] || registry_len ||
/// registry || sync_len || sync`, the number 0x1234_5678 zero-extended.
fn response_bytes(registry_json: &str) -> Vec<u8> {
    [
        &[2u8][..],
        &SEED,
        &[5, 0, 0, 0],
        b"Alice",
        &[0x78, 0x56, 0x34, 0x12, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        &(registry_json.len() as u32).to_le_bytes(),
        registry_json.as_bytes(),
        &[2, 0, 0, 0],
        b"{}",
    ]
    .concat()
}

// @internal
#[test]
fn a_link_qr_names_version_2() {
    let qr = DeviceLinkQR::generate(&alice(), NOW).to_data_string();
    let bytes = BASE64.decode(&qr).unwrap();

    assert_eq!((&bytes[..4], bytes[4], bytes.len()), (&b"WBDL"[..], 2, 141));
    assert_eq!(qr.len(), 188);
}

// @internal
#[test]
fn a_version_1_link_qr_is_refused_as_another_version() {
    let result = DeviceLinkQR::from_data_string(&version_1_qr());

    assert!(
        matches!(result, Err(ExchangeError::InvalidProtocolVersion)),
        "{result:?}"
    );
}

// @internal
#[test]
fn a_link_request_leads_with_its_version() {
    assert_eq!(request().to_bytes(), request_bytes());
    let read = DeviceLinkRequest::from_bytes(&request_bytes()).unwrap();
    assert_eq!(
        (read.device_name, read.nonce, read.timestamp),
        ("Tablet".to_string(), [0x11; 32], 0x0102_0304_0506_0708)
    );
}

// @internal
#[test]
fn a_link_request_of_another_version_is_refused() {
    let unversioned = request_bytes()[1..].to_vec();
    for (case, bytes) in [
        ("version 1", [&[1u8][..], &request_bytes()[1..]].concat()),
        ("version 3", [&[3u8][..], &request_bytes()[1..]].concat()),
        ("unversioned, as version 1 wrote it", unversioned),
    ] {
        let result = DeviceLinkRequest::from_bytes(&bytes);
        assert!(
            matches!(result, Err(ExchangeError::InvalidProtocolVersion)),
            "{case}: {result:?}"
        );
    }
}

// @internal
#[test]
fn a_link_request_cut_short_or_followed_by_more_bytes_is_refused() {
    let whole = request_bytes();
    let mut longer = whole.clone();
    longer.push(0);

    for cut in 0..whole.len() {
        let result = DeviceLinkRequest::from_bytes(&whole[..cut]);
        assert!(
            matches!(result, Err(ExchangeError::InvalidQRFormat)),
            "{cut} bytes: {result:?}"
        );
    }
    let result = DeviceLinkRequest::from_bytes(&longer);
    assert!(
        matches!(result, Err(ExchangeError::InvalidQRFormat)),
        "trailing byte: {result:?}"
    );
}

// @internal
#[test]
fn the_linking_device_refuses_a_request_as_version_1_wrote_it() {
    let alice = alice();
    let initiator = DeviceLinkInitiator::new(SEED, &alice, registry(), NOW);
    let key = SymmetricKey::from_bytes(*initiator.qr().link_key());
    let unversioned = encrypt(&key, &request_bytes()[1..]).unwrap();

    let result = initiator.prepare_confirmation(&unversioned);

    assert!(
        matches!(result, Err(ExchangeError::InvalidProtocolVersion)),
        "{:?}",
        result.err()
    );
}

// @internal
#[test]
fn a_link_response_of_another_version_is_refused() {
    let whole = response_bytes(&registry().to_json());
    for (case, bytes) in [
        ("version 1", [&[1u8][..], &whole[1..]].concat()),
        ("version 3", [&[3u8][..], &whole[1..]].concat()),
    ] {
        let result = DeviceLinkResponse::from_bytes(&bytes);
        assert!(
            matches!(result, Err(ExchangeError::InvalidProtocolVersion)),
            "{case}: {:?}",
            result.err()
        );
    }
}

// @internal
#[test]
fn a_link_response_cut_short_or_followed_by_more_bytes_is_refused() {
    let whole = response_bytes(&registry().to_json());
    let mut longer = whole.clone();
    longer.extend_from_slice(b" ");

    for cut in 0..whole.len() {
        let result = DeviceLinkResponse::from_bytes(&whole[..cut]);
        assert!(
            matches!(result, Err(ExchangeError::InvalidQRFormat)),
            "{cut} of {} bytes: {:?}",
            whole.len(),
            result.err()
        );
    }
    let result = DeviceLinkResponse::from_bytes(&longer);
    assert!(
        matches!(result, Err(ExchangeError::InvalidQRFormat)),
        "trailing byte: {:?}",
        result.err()
    );
}

// @internal
#[test]
fn a_link_response_whose_number_needs_more_than_32_bits_is_refused() {
    let whole = response_bytes(&registry().to_json());
    let number_at = 1 + 32 + 4 + "Alice".len();
    for upper in 4..16 {
        let mut wider = whole.clone();
        wider[number_at + upper] = 1;
        let result = DeviceLinkResponse::from_bytes(&wider);
        assert!(
            matches!(result, Err(ExchangeError::UnsupportedDeviceNumber)),
            "byte {upper}: {:?}",
            result.err()
        );
    }
}

// @internal
#[test]
fn the_joining_device_refuses_a_number_wider_than_32_bits() {
    let qr = DeviceLinkQR::generate(&alice(), NOW);
    let key = SymmetricKey::from_bytes(*qr.link_key());
    let responder =
        vauchi_core::exchange::DeviceLinkResponder::from_qr(qr, "Tablet".into(), NOW).unwrap();
    let mut wider = response_bytes(&registry().to_json());
    wider[1 + 32 + 4 + "Alice".len() + 15] = 0x80;

    let result = responder.process_response(&encrypt(&key, &wider).unwrap());

    assert!(
        matches!(result, Err(ExchangeError::UnsupportedDeviceNumber)),
        "{:?}",
        result.err()
    );
}
