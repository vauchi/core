// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

use vauchi_core::Identity;
use vauchi_core::exchange::{BLE_PAYLOAD_SIZE, ExchangeBle, X25519KeyPair};

pub struct BlePayloadScenario {
    identity_exchange_key: [u8; 32],
    ephemeral: X25519KeyPair,
    payload: ExchangeBle,
    roundtrip: Option<ExchangeBle>,
}

impl BlePayloadScenario {
    pub fn generate(identity: &Identity) -> Self {
        let ephemeral = X25519KeyPair::generate();
        let payload = ExchangeBle::generate(
            identity,
            &ephemeral,
            vauchi_core::clock::SystemClock::shared().unix_seconds(),
        );
        Self {
            identity_exchange_key: *identity.exchange_keypair().public_key(),
            ephemeral,
            payload,
            roundtrip: None,
        }
    }

    pub fn assert_identity_key(&self, identity: &Identity) {
        assert_eq!(self.payload.identity_key(), identity.signing_public_key());
    }

    pub fn assert_exchange_key(&self) {
        assert_eq!(self.payload.exchange_key(), self.ephemeral.public_key());
    }

    pub fn assert_not_expired(&self) {
        assert!(
            !self
                .payload
                .is_expired(vauchi_core::clock::SystemClock::shared().unix_seconds(),)
        );
    }

    pub fn assert_signature(&self) {
        assert!(self.payload.verify_signature());
    }

    pub fn serialize_and_deserialize(&mut self) {
        let bytes = self.payload.to_bytes();
        assert_eq!(bytes.len(), BLE_PAYLOAD_SIZE);
        assert_eq!(&bytes[0..4], b"VBLE");
        self.roundtrip = Some(ExchangeBle::from_bytes(&bytes).expect("Should parse valid payload"));
    }

    pub fn assert_roundtrip(&self) {
        let parsed = self.roundtrip.as_ref().expect("payload was roundtripped");
        assert_eq!(parsed.identity_key(), self.payload.identity_key());
        assert_eq!(parsed.exchange_key(), self.payload.exchange_key());
        assert_eq!(parsed.token(), self.payload.token());
        assert_eq!(parsed.timestamp(), self.payload.timestamp());
        assert!(parsed.verify_signature());
    }

    pub fn assert_size(&self) {
        assert_eq!(BLE_PAYLOAD_SIZE, 174, "BLE payload should be 174 bytes");
        assert_eq!(self.payload.to_bytes().len(), 174);
    }

    pub fn assert_ephemeral_differs(&self, identity: &Identity) {
        self.assert_exchange_key();
        assert_ne!(self.payload.exchange_key(), identity.signing_public_key());
        assert_ne!(
            self.ephemeral.public_key(),
            &self.identity_exchange_key,
            "BLE ephemeral should be different from identity exchange key",
        );
    }
}
