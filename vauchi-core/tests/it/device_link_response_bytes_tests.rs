// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A device-link response is read through bounds-checked lengths, so one
//! cut short or claiming more than it holds is refused rather than read
//! past its end (vauchi/private#522). Since device linking version 2 the
//! sync payload is always there, so a response cut inside it is refused
//! too (vauchi/private#1500).

use vauchi_core::crypto::SigningKeyPair;
use vauchi_core::exchange::{DeviceLinkResponse, ExchangeError};
use vauchi_core::identity::{DeviceInfo, DeviceNumber, DeviceRegistry};

const SEED: [u8; 32] = [9u8; 32];

fn response(sync_payload: &str) -> DeviceLinkResponse {
    let registry = DeviceRegistry::new(
        DeviceInfo::derive(&SEED, DeviceNumber::first_device(), "phone".into(), 0)
            .to_registered(&SEED),
        &SigningKeyPair::from_seed(&SEED),
    );
    DeviceLinkResponse::with_sync_payload(
        SEED,
        "Alice".into(),
        DeviceNumber::from_u32(1),
        registry,
        sync_payload.into(),
    )
}

// @internal
#[test]
fn a_whole_sync_payload_round_trips() {
    let bytes = response(r#"{"contacts":[]}"#).to_bytes();

    let decoded = DeviceLinkResponse::from_bytes(&bytes).unwrap();

    assert_eq!(decoded.sync_payload_json(), r#"{"contacts":[]}"#);
}

// @internal
#[test]
fn a_sync_payload_cut_short_is_refused() {
    let bytes = response(r#"{"contacts":[]}"#).to_bytes();

    for cut in [1, 5] {
        assert!(
            matches!(
                DeviceLinkResponse::from_bytes(&bytes[..bytes.len() - cut]),
                Err(ExchangeError::InvalidQRFormat)
            ),
            "cut {cut} bytes"
        );
    }
}

// @internal
#[test]
fn every_prefix_is_refused_without_panicking() {
    let bytes = response(r#"{"contacts":[]}"#).to_bytes();

    for n in 0..bytes.len() {
        let outcome = std::panic::catch_unwind(|| DeviceLinkResponse::from_bytes(&bytes[..n]));
        let decoded =
            outcome.unwrap_or_else(|_| panic!("from_bytes panicked on a {n}-byte prefix"));
        assert!(
            matches!(decoded, Err(ExchangeError::InvalidQRFormat)),
            "a {n}-byte prefix is refused"
        );
    }
}

// @internal
#[test]
fn lengths_claiming_more_than_is_there_are_refused() {
    let bytes = response("").to_bytes();
    let name_len = u32::from_le_bytes(bytes[33..37].try_into().unwrap()) as usize;
    let registry_len_at = 37 + name_len + 16;

    let mut long_name = bytes.clone();
    long_name[33..37].copy_from_slice(&(name_len as u32 + 1000).to_le_bytes());
    let mut long_registry = bytes.clone();
    long_registry[registry_len_at..registry_len_at + 4].copy_from_slice(&100_000u32.to_le_bytes());

    for tampered in [long_name, long_registry] {
        let outcome = std::panic::catch_unwind(|| DeviceLinkResponse::from_bytes(&tampered));
        assert!(matches!(outcome, Ok(Err(_))), "refused, not panicked");
    }
}
