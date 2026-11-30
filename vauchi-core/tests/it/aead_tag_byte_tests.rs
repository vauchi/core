// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The first byte of a ciphertext says whether it was sealed with
//! associated data. It sits outside the AEAD, so it is bound by a rule:
//! associated data is never empty, and then a swapped byte cannot
//! authenticate (owner decision 2026-11-29, vauchi/private#949, SC-22).

use vauchi_core::crypto::{SymmetricKey, decrypt, decrypt_with_ad, encrypt, encrypt_with_ad};

const CONTEXT: &[u8] = b"context";

// @internal
#[test]
fn aead_tag_byte_is_bound_in_the_ad() {
    let key = SymmetricKey::generate();
    let sealed_with_ad = encrypt_with_ad(&key, b"card", CONTEXT).unwrap();
    let sealed_without = encrypt(&key, b"card").unwrap();
    let mut relabelled_as_without = sealed_with_ad.clone();
    relabelled_as_without[0] = sealed_without[0];
    let mut relabelled_as_with_ad = sealed_without.clone();
    relabelled_as_with_ad[0] = sealed_with_ad[0];

    let opens = [
        decrypt_with_ad(&key, &sealed_with_ad, CONTEXT).is_ok(),
        decrypt(&key, &sealed_without).is_ok(),
        decrypt(&key, &relabelled_as_without).is_ok(),
        decrypt_with_ad(&key, &relabelled_as_with_ad, CONTEXT).is_ok(),
        decrypt_with_ad(&key, &relabelled_as_with_ad, b"").is_ok(),
        encrypt_with_ad(&key, b"card", b"").is_ok(),
    ];

    assert_eq!(opens, [true, true, false, false, false, false]);
}
