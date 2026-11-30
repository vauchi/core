// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The code Device A shows for a new device to scan.

use vauchi_core::api::{DeviceLinkResult, Vauchi};
use vauchi_core::exchange::DeviceLinkQR;

pub const EXPIRY_SECONDS: u64 = 5 * 60;

pub struct LinkCode {
    shown: DeviceLinkResult,
    identity_key: [u8; 32],
    master_seed: [u8; 32],
}

impl LinkCode {
    pub fn shown_by(device_a: &Vauchi) -> Self {
        let identity = device_a.identity().expect("Device A has an identity");
        Self {
            shown: device_a.generate_device_link().unwrap(),
            identity_key: *identity.signing_public_key(),
            master_seed: *identity.master_seed(),
        }
    }

    /// Breaks one property for the tests that show an assertion refusing
    /// it: the code is made of the given parts.
    pub fn from_parts(
        qr_ascii: &str,
        data_string: &str,
        identity_key: [u8; 32],
        master_seed: [u8; 32],
    ) -> Self {
        Self {
            shown: DeviceLinkResult {
                qr_ascii: qr_ascii.to_string(),
                data_string: data_string.to_string(),
                fingerprint: String::new(),
            },
            identity_key,
            master_seed,
        }
    }

    pub fn data_string(&self) -> &str {
        &self.shown.data_string
    }

    fn parsed(&self) -> DeviceLinkQR {
        DeviceLinkQR::from_data_string(&self.shown.data_string)
            .expect("the code Device A shows does not parse as a device link")
    }

    /// The picture is there, and what it encodes is a device link.
    pub fn assert_displayed(&self) {
        assert!(
            self.shown.qr_ascii.contains(|c: char| !c.is_whitespace()),
            "the QR image is blank"
        );
        self.parsed();
    }

    /// The code carries a fresh link key, under which the linking data is
    /// sealed, signed by the identity being linked, and neither the seed
    /// nor a private key. Core's code holds the key, not the sealed data
    /// itself.
    pub fn assert_carries_the_key_for_encrypted_linking_data(&self, another: &Self) {
        let qr = self.parsed();
        assert_eq!(
            qr.identity_public_key(),
            &self.identity_key,
            "the link code is signed for another identity"
        );
        assert_ne!(qr.link_key(), &[0u8; 32], "the link key is all zeros");
        assert_ne!(
            qr.link_key(),
            another.parsed().link_key(),
            "two link codes carry the same link key"
        );
        let bytes = self.shown.data_string.as_bytes();
        let raw = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, bytes)
            .unwrap_or_else(|_| bytes.to_vec());
        assert!(
            !raw.windows(32).any(|window| window == self.master_seed),
            "the link code carries the master seed"
        );
    }

    /// The code is good until its time plus `seconds`, and not a second
    /// longer.
    pub fn assert_expires_after(&self, seconds: u64) {
        let qr = self.parsed();
        assert_eq!(
            qr.expires_at() - qr.timestamp(),
            seconds,
            "the code does not expire {seconds} seconds after it was made"
        );
        assert!(
            !qr.is_expired(qr.timestamp() + seconds),
            "the code is already expired when its time is up"
        );
        assert!(
            qr.is_expired(qr.timestamp() + seconds + 1),
            "the code still works after its time"
        );
    }
}
