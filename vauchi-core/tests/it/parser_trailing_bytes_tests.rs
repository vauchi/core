// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A parser of untrusted bytes refuses input that goes on after the
//! message it read (vauchi/private#949, SC-22). Each test first shows the
//! unchanged bytes parse, so a refusal is the suffix's doing.

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;

use vauchi_core::crypto::{decrypt, derive_key_argon2id, encrypt};
use vauchi_core::exchange::{BleCardPayload, BleHandshakeSession, DeviceLinkQR};
use vauchi_core::identity::{Identity, IdentityBackup};
use vauchi_core::sync::delta::CekWrappedPayload;

/// An error by its variant name: Core's errors do not compare.
fn named(error: impl std::fmt::Debug) -> String {
    format!("{error:?}")
}

const T0: u64 = 1_700_000_000;
const PASSWORD: &str = "SecureP@ssw0rd!2024";

/// `backup` with `suffix` appended to its plaintext and sealed again under
/// the same password and salt: bytes the AEAD authenticates.
fn backup_with_plaintext_suffix(backup: &IdentityBackup, suffix: &[u8]) -> IdentityBackup {
    let bytes = backup.as_bytes();
    let (version_and_salt, ciphertext) = bytes.split_at(17);
    let salt: [u8; 16] = version_and_salt[1..].try_into().unwrap();
    let key = derive_key_argon2id(PASSWORD.as_bytes(), &salt).unwrap();
    let mut plaintext = decrypt(&key, ciphertext).unwrap();
    plaintext.extend_from_slice(suffix);
    let mut sealed = version_and_salt.to_vec();
    sealed.extend_from_slice(&encrypt(&key, &plaintext).unwrap());
    IdentityBackup::new(sealed)
}

// @internal
#[test]
fn trailing_bytes_after_a_v2_backup_are_refused() {
    let backup = Identity::create("Alice", 0)
        .export_backup(PASSWORD)
        .unwrap();

    let unchanged =
        Identity::import_backup(&backup_with_plaintext_suffix(&backup, &[]), PASSWORD, 0)
            .map(|identity| identity.display_name().to_string())
            .map_err(named);
    let with_suffix =
        Identity::import_backup(&backup_with_plaintext_suffix(&backup, &[0]), PASSWORD, 0)
            .map(|identity| identity.display_name().to_string())
            .map_err(named);

    assert_eq!(
        (unchanged, with_suffix),
        (Ok("Alice".to_string()), Err("RestoreFailed".to_string()))
    );
}

// @internal
#[test]
fn trailing_bytes_after_a_device_link_qr_are_refused() {
    let shown =
        DeviceLinkQR::generate_with_timestamp(&Identity::create("Alice", 0), T0).to_data_string();
    let mut longer = BASE64.decode(&shown).unwrap();
    longer.push(0);

    let unchanged = DeviceLinkQR::from_data_string(&shown)
        .map(|qr| qr.to_data_string())
        .map_err(named);
    let with_suffix = DeviceLinkQR::from_data_string(&BASE64.encode(&longer))
        .map(|qr| qr.to_data_string())
        .map_err(named);

    assert_eq!(
        (unchanged, with_suffix),
        (Ok(shown), Err("InvalidQRFormat".to_string()))
    );
}

fn ble_card(identity: &Identity, name: &str) -> BleCardPayload {
    BleCardPayload::new(
        *identity.signing_public_key(),
        name.to_string(),
        *identity.exchange_keypair().public_key(),
        vec![("email".into(), "test@example.com".into())],
        None,
    )
}

/// Whether a fresh responder accepts `offer`.
fn responder_accepts(offer: &[u8]) -> Result<(), String> {
    let bob = Identity::create("Bob", 0);
    BleHandshakeSession::new_responder(&bob, ble_card(&bob, "Bob"), T0)
        .process_key_offer(offer, T0)
        .map(|_| ())
        .map_err(named)
}

// @internal
#[test]
fn trailing_bytes_after_a_key_offer_are_refused() {
    let alice = Identity::create("Alice", 0);
    let offer = BleHandshakeSession::new_initiator(&alice, ble_card(&alice, "Alice"), T0)
        .create_key_offer()
        .unwrap();
    let mut longer = offer.clone();
    longer.push(0);

    assert_eq!(
        (responder_accepts(&offer), responder_accepts(&longer)),
        (Ok(()), Err("InvalidBleFormat".to_string()))
    );
}

// @internal
#[test]
fn trailing_bytes_after_a_cek_ciphertext_are_refused() {
    let payload = CekWrappedPayload {
        cek: [1; 32],
        cek_ciphertext: vec![2; 41],
        signature: [3; 64],
        nonce: [4; 32],
    };
    let encoded = payload.encode();
    let mut longer = encoded.clone();
    longer.push(0);

    let unchanged = CekWrappedPayload::decode(&encoded).map(|decoded| decoded.encode());
    let with_suffix = CekWrappedPayload::decode(&longer).map(|decoded| decoded.encode());

    assert_eq!((unchanged.ok(), with_suffix.ok()), (Some(encoded), None));
}
