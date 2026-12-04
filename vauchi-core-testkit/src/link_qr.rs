// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A device-link QR as a host on version 1 shows it, signed as that host
//! signs it, for tests that a version 2 joiner refuses it
//! (vauchi/private#1500).

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use vauchi_core::Identity;

/// `"WBDL" || 0x01 || identity key || link_key || timestamp (BE) ||
/// signature`, the signature by `identity` over everything after the magic.
pub fn version_1_link_qr(identity: &Identity, link_key: [u8; 32], timestamp: u64) -> String {
    let signed = [
        &[1u8][..],
        identity.signing_public_key(),
        &link_key,
        &timestamp.to_be_bytes(),
    ]
    .concat();
    let signature = identity.sign(&signed);
    BASE64.encode([b"WBDL".as_slice(), &signed, signature.as_bytes()].concat())
}
