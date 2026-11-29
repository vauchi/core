// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What a scanned exchange QR may not get away with: a flags bit the
//! signature does not cover, and a timestamp from the future, which would
//! outlive the five-minute expiry (vauchi/private#949, SC-22).

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;

use vauchi_core::clock::{Clock, FakeClock};
use vauchi_core::contact_card::ContactCard;
use vauchi_core::crypto::X25519KeyPair;
use vauchi_core::exchange::{ExchangeEvent, ExchangeQR, ExchangeSession, MockProximityVerifier};
use vauchi_core::identity::Identity;

const T0: u64 = 1_700_000_000;
/// The fixed fields before the display name, its two length bytes included.
const BYTES_BEFORE_THE_NAME: usize = 127;

fn named(error: impl std::fmt::Debug) -> String {
    format!("{error:?}")
}

fn qr_dated(name: &str, timestamp: u64) -> ExchangeQR {
    ExchangeQR::generate_with_timestamp(
        &Identity::create(name, 0),
        &X25519KeyPair::generate(),
        timestamp,
    )
}

/// Whether a scan of `data` parses and its signature verifies.
fn scans_as_signed(data: &str) -> Result<bool, String> {
    ExchangeQR::from_data_string(data)
        .map(|qr| qr.verify_signature())
        .map_err(named)
}

// @internal
#[test]
fn qr_flags_byte_is_signed() {
    let shown = qr_dated("Bob", T0).to_data_string();
    let flags_at = BYTES_BEFORE_THE_NAME + "Bob".len();
    let mut refused = Vec::new();
    for reserved_bit in 1..8 {
        let mut bytes = BASE64.decode(&shown).unwrap();
        bytes[flags_at] ^= 1 << reserved_bit;
        refused.push(scans_as_signed(&BASE64.encode(&bytes)));
    }

    assert_eq!(
        (scans_as_signed(&shown), refused),
        (Ok(true), vec![Err("InvalidQRFormat".to_string()); 7])
    );
}

/// What a session whose clock reads `T0` answers to a QR dated `timestamp`.
fn scanned_at_t0(timestamp: u64) -> Result<(), String> {
    let clock: Arc<dyn Clock> =
        FakeClock::new(SystemTime::UNIX_EPOCH + Duration::from_secs(T0)).shared();
    let mut alice = ExchangeSession::new_qr(
        Identity::create("Alice", 0),
        ContactCard::new("Alice"),
        MockProximityVerifier::success(),
        clock,
    );
    alice.apply(ExchangeEvent::StartQR).unwrap();
    alice
        .apply(ExchangeEvent::ProcessQR(qr_dated("Bob", timestamp)))
        .map(|_| ())
        .map_err(named)
}

// @internal
#[test]
fn a_future_dated_exchange_qr_is_refused() {
    let within_clock_drift = scanned_at_t0(T0 + 30);
    let from_the_future = scanned_at_t0(T0 + 31);

    assert_eq!(
        (within_clock_drift, from_the_future),
        (Ok(()), Err("ClockDrift(-31)".to_string()))
    );
}
