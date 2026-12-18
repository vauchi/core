// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Device Linking Protocol
//!
//! Enables linking multiple devices to the same identity via QR code scanning.
//! The existing device generates a QR containing a link key, the new device
//! scans it and receives the encrypted master seed to derive identical keys.

#[cfg(feature = "storage")]
mod burst;
mod channel;
mod completion;
mod identity_factory;
mod initiator;
mod invitation;
mod qr;
mod refusal;
mod request;
mod responder;
mod response;
mod types;

#[cfg(feature = "storage")]
pub use burst::{
    BURST_OFFER_TTL_SECS, BurstPictureItem, LinkBurstPullWindow, MAX_BURST_APPLIED_PER_WINDOW,
    MAX_BURST_DURATION_SECS, MAX_BURST_ITEMS_PER_PART, MAX_BURST_PARTS, OpenedBurstPart,
    count_burst_items_for_part, open_burst_part, open_burst_pull_window, seal_burst_part,
    seal_burst_pull_window,
};
pub use channel::{
    DeviceLinkControlResponse, LINK_PART_CIPHERTEXT_BYTES, LINK_PART_PAYLOAD_BYTES,
    LINK_PULL_WINDOW, LinkPullWindow, LinkSnapshotManifest, MAX_DEVICE_NAME_BYTES,
    MAX_DEVICE_NAME_CHARS, MAX_LINK_CODE_BYTES, MAX_LINK_PARTS, MAX_SNAPSHOT_UNCOMPRESSED_BYTES,
    PreparedSnapshotParts, bounded_inflate, open_part, open_pull_window, reassemble_snapshot,
    seal_part_chunk, seal_pull_window,
};
pub use completion::{
    JoinerRefusalReason, LinkCompletionMessage, open_link_completion, seal_link_ack,
    seal_link_ack_for_snapshot, seal_link_ack_with_burst, seal_link_refuse,
};
pub use initiator::{DeviceLinkInitiator, DeviceLinkInitiatorRestored};
pub use invitation::{DeviceLinkJoinInvitation, JoinInvitationError};
pub use qr::DeviceLinkQR;
pub use refusal::DeviceLinkRefusalReason;
pub use request::DeviceLinkRequest;
pub use responder::DeviceLinkResponder;
pub use response::DeviceLinkResponse;
pub use types::{
    DeviceLinkConfirmation, ProximityProof, compute_confirmation_mac, generate_numeric_code,
};

// INLINE_TEST_REQUIRED: Tests private DEVICE_LINK_VERSION, DEVICE_LINK_MAGIC, BASE64 constants and version field
#[cfg(test)]
mod tests {
    use super::*;

    use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};

    use super::types::{DEVICE_LINK_MAGIC, DEVICE_LINK_VERSION};
    use crate::crypto::SymmetricKey;
    use crate::identity::{DeviceInfo, DeviceNumber, DeviceRegistry, Identity};

    use super::super::ExchangeError;

    fn alice_first_device(master_seed: [u8; 32]) -> Identity {
        Identity::from_device_link(
            master_seed,
            "Alice".into(),
            DeviceNumber::first_device(),
            "Primary Device".into(),
            0,
        )
    }

    fn create_test_identity() -> Identity {
        Identity::create("Test User", 0)
    }

    fn create_test_registry(identity: &Identity) -> DeviceRegistry {
        let device_info = identity.device_info();
        let master_seed = [0x42u8; 32]; // Test seed
        DeviceRegistry::new(
            device_info.to_registered(&master_seed),
            identity.signing_keypair(),
        )
    }

    /// The manual-confirmation proof a user produces by confirming the code
    /// both screens show for this request.
    fn create_valid_proof(qr: &DeviceLinkQR, request: &DeviceLinkRequest) -> ProximityProof {
        let link_key = qr.link_key();
        let code = super::types::derive_confirmation_code(
            link_key,
            &request.nonce,
            &request.device_signing_public_key,
        );
        ProximityProof::manual_confirmation(link_key, &code, 0u64)
    }

    #[test]
    fn test_device_link_qr_generation() {
        let identity = create_test_identity();
        let qr = DeviceLinkQR::generate(&identity, 0u64);

        assert_eq!(qr.version, DEVICE_LINK_VERSION);
        assert_eq!(qr.identity_public_key(), identity.signing_public_key());
        assert!(!qr.is_expired(0u64));
    }

    #[test]
    fn test_device_link_qr_signature_valid() {
        let identity = create_test_identity();
        let qr = DeviceLinkQR::generate(&identity, 0u64);

        assert!(qr.verify_signature());
    }

    #[test]
    fn test_device_link_qr_roundtrip() {
        let identity = create_test_identity();
        let qr = DeviceLinkQR::generate(&identity, 0u64);

        let data_string = qr.to_data_string();
        let restored = DeviceLinkQR::from_data_string(&data_string).unwrap();

        assert_eq!(restored.identity_public_key(), qr.identity_public_key());
        assert_eq!(restored.link_key(), qr.link_key());
        assert_eq!(restored.timestamp(), qr.timestamp());
    }

    // @scenario: identity_management :: Generate device linking QR code
    #[test]
    fn test_device_link_qr_expired() {
        let identity = create_test_identity();
        // QR generated at t=0; observe expiry from t=1200 (20 min later),
        // past `LINK_QR_EXPIRY_SECONDS` (5 min per ADR-035).
        let qr = DeviceLinkQR::generate_with_timestamp(&identity, 0);
        assert!(qr.is_expired(1200));
    }

    #[test]
    fn test_device_link_request_roundtrip() {
        let request = DeviceLinkRequest::new("My New Phone".to_string(), [0x07; 32], 0u64);
        let bytes = request.to_bytes();
        let restored = DeviceLinkRequest::from_bytes(&bytes).unwrap();

        assert_eq!(restored.device_name, request.device_name);
        assert_eq!(restored.nonce, request.nonce);
        assert_eq!(restored.timestamp, request.timestamp);
    }

    #[test]
    fn test_device_link_request_encryption() {
        let request = DeviceLinkRequest::new("My New Phone".to_string(), [0x07; 32], 0u64);
        let link_key = [0x42u8; 32];

        let encrypted = request.encrypt(&link_key).unwrap();
        let decrypted = DeviceLinkRequest::decrypt(&encrypted, &link_key).unwrap();

        assert_eq!(decrypted.device_name, request.device_name);
    }

    #[test]
    fn test_device_link_response_roundtrip() {
        let master_seed = [0x42u8; 32];
        let identity = alice_first_device(master_seed);
        let registry = create_test_registry(&identity);

        let response = DeviceLinkResponse::new(
            master_seed,
            "Alice".to_string(),
            DeviceNumber::from_u32(1),
            registry.clone(),
        );

        let bytes = response.to_bytes();
        let restored = DeviceLinkResponse::from_bytes(&bytes).unwrap();

        assert_eq!(restored.master_seed(), &master_seed);
        assert_eq!(restored.display_name(), "Alice");
        assert_eq!(restored.device_number(), DeviceNumber::from_u32(1));
    }

    #[test]
    fn test_device_link_response_encryption() {
        let master_seed = [0x42u8; 32];
        let identity = alice_first_device(master_seed);
        let registry = create_test_registry(&identity);

        let response = DeviceLinkResponse::new(
            master_seed,
            "Alice".to_string(),
            DeviceNumber::from_u32(1),
            registry,
        );

        let link_key = [0x55u8; 32];
        let encrypted = response.encrypt(&link_key).unwrap();
        let decrypted = DeviceLinkResponse::decrypt(&encrypted, &link_key).unwrap();

        assert_eq!(decrypted.master_seed(), &master_seed);
        assert_eq!(decrypted.display_name(), "Alice");
        assert_eq!(decrypted.device_number(), DeviceNumber::from_u32(1));
    }

    // @scenario: identity_management :: Generate device linking QR code
    #[test]
    fn test_device_link_full_flow() {
        let master_seed_a = [0x42u8; 32];
        let identity_a = alice_first_device(master_seed_a);
        let registry_a = create_test_registry(&identity_a);

        let initiator = DeviceLinkInitiator::new(master_seed_a, &identity_a, registry_a, 0u64);
        let qr = initiator.qr();

        let qr_string = qr.to_data_string();
        let scanned_qr = DeviceLinkQR::from_data_string(&qr_string).unwrap();
        let mut responder =
            DeviceLinkResponder::from_qr(scanned_qr, "My Phone".to_string(), 0u64).unwrap();

        let encrypted_request = responder.create_request(0u64).unwrap();

        let (_, request) = initiator.prepare_confirmation(&encrypted_request).unwrap();
        let (encrypted_response, updated_registry, new_device) = initiator
            .confirm_link(
                &request,
                &create_valid_proof(initiator.qr(), &request),
                0u64,
            )
            .unwrap();

        let response = responder.process_response(&encrypted_response).unwrap();

        assert_eq!(response.master_seed(), &master_seed_a);
        assert_eq!(response.display_name(), "Alice");
        assert_eq!(response.device_number(), new_device.device_number());
        assert!(
            crate::identity::LINKED_DEVICE_INDEXES.contains(&new_device.device_number().to_u32())
        );

        assert_eq!(new_device.device_name(), "My Phone");
        assert!(
            updated_registry
                .find_device(new_device.device_id())
                .is_some()
        );

        assert_eq!(updated_registry.device_count(), 2);
    }

    /// Enrolment at link (private#1486) exists only with `notice-core`;
    /// without it the new entry is the one it always was. Only this unit
    /// build shows the second half: the `it` suite needs `testing`, which
    /// turns `notice-core` on.
    /// "My Phone" asks to join Alice's first device, which confirms: the
    /// request it sent, and the registry and device the confirmation made.
    fn my_phone_linked() -> (DeviceLinkRequest, DeviceRegistry, DeviceInfo) {
        let master_seed = [0x42u8; 32];
        let identity = alice_first_device(master_seed);
        let registry = create_test_registry(&identity);
        let initiator = DeviceLinkInitiator::new(master_seed, &identity, registry, 0u64);
        let scanned = DeviceLinkQR::from_data_string(&initiator.qr().to_data_string()).unwrap();
        let mut responder =
            DeviceLinkResponder::from_qr(scanned, "My Phone".to_string(), 0u64).unwrap();
        let encrypted_request = responder.create_request(0u64).unwrap();
        let (_, request) = initiator.prepare_confirmation(&encrypted_request).unwrap();
        let proof = create_valid_proof(initiator.qr(), &request);
        let (_, registry, new_device) = initiator.confirm_link(&request, &proof, 0u64).unwrap();
        (request, registry, new_device)
    }

    // @internal
    #[test]
    fn a_linked_device_is_signed_into_the_cohort_only_with_notice_core() {
        let (_, registry, new_device) = my_phone_linked();

        let entry = registry.find_device(new_device.device_id()).unwrap();
        let expected = if cfg!(feature = "notice-core") {
            (Some(1), 1)
        } else {
            (None, 0)
        };
        assert_eq!(
            (entry.notice_cohort, entry.notice_capability_version),
            expected
        );
    }

    /// Pins today's mixed-build behaviour (private#1486): the request holds
    /// only its version, the joiner's name, nonce, signing key and timestamp, so the
    /// initiator's own build alone decides enrolment, and a joiner built
    /// without `notice-core` is signed in all the same. Letting the joiner
    /// state its capability changes the request format and fails this first.
    // @internal
    #[test]
    fn the_initiator_s_build_alone_decides_enrolment() {
        let (request, registry, new_device) = my_phone_linked();

        let version_and_name_length = 1 + 4;
        let nonce_key_and_timestamp = 32 + 32 + 8;
        assert_eq!(
            (
                request.to_bytes().len(),
                registry
                    .find_device(new_device.device_id())
                    .unwrap()
                    .notice_cohort
                    .is_some()
            ),
            (
                version_and_name_length + "My Phone".len() + nonce_key_and_timestamp,
                cfg!(feature = "notice-core")
            )
        );
    }

    #[test]
    fn test_device_link_qr_wrong_magic() {
        let data = BASE64.encode(b"XXXX01\x00\x00\x00");
        let result = DeviceLinkQR::from_data_string(&data);
        assert!(matches!(result, Err(ExchangeError::InvalidQRFormat)));
    }

    #[test]
    fn test_device_link_request_wrong_key() {
        let request = DeviceLinkRequest::new("My Phone".to_string(), [0x07; 32], 0u64);
        let correct_key = [0x42u8; 32];
        let wrong_key = [0x99u8; 32];

        let encrypted = request.encrypt(&correct_key).unwrap();
        let result = DeviceLinkRequest::decrypt(&encrypted, &wrong_key);

        assert!(result.is_err(), "expected error");
    }

    // CC-14 adversarial: `link_key` is parsed from a peer-scanned QR, so an
    // all-zeros key is attacker-reachable. It must surface as an error, never
    // a panic (ADR-002: no panic at a trust boundary; W4).
    // @internal
    #[test]
    fn test_device_link_request_all_zeros_key_errors_not_panics() {
        let zero_key = [0u8; 32];
        let request = DeviceLinkRequest::new("dev".to_string(), [0x07; 32], 1);
        assert!(
            matches!(request.encrypt(&zero_key), Err(ExchangeError::CryptoError)),
            "all-zeros key must error on encrypt, not panic"
        );
        assert!(
            matches!(
                DeviceLinkRequest::decrypt(b"ciphertext", &zero_key),
                Err(ExchangeError::CryptoError)
            ),
            "all-zeros key must error on decrypt, not panic"
        );
    }

    // W-3: the confirmation code is HKDF-domain-separated off the link key,
    // yet still deterministic so initiator and responder agree on it.
    // @internal
    #[test]
    fn test_confirmation_code_is_deterministic() {
        let link_key = [0x42u8; 32];
        let nonce = [0x07u8; 32];
        let device_key = [0x09u8; 32];
        let a = super::types::derive_confirmation_code(&link_key, &nonce, &device_key);
        let b = super::types::derive_confirmation_code(&link_key, &nonce, &device_key);
        assert_eq!(a, b, "same (link_key, nonce) must yield the same code");
        assert_eq!(a.len(), 7, "code is formatted XXX-XXX");
        assert_eq!(a.as_bytes()[3], b'-');
    }

    #[test]
    fn test_device_link_response_with_sync_payload() {
        let master_seed = [0x42u8; 32];
        let identity = alice_first_device(master_seed);
        let registry = create_test_registry(&identity);

        let sync_payload = r#"{"contacts":[],"own_card_json":"{}","version":1}"#;
        let response = DeviceLinkResponse::with_sync_payload(
            master_seed,
            "Alice".to_string(),
            DeviceNumber::from_u32(1),
            registry.clone(),
            sync_payload.to_string(),
        );

        assert_eq!(response.sync_payload_json(), sync_payload);

        let bytes = response.to_bytes();
        let restored = DeviceLinkResponse::from_bytes(&bytes).unwrap();
        assert_eq!(restored.sync_payload_json(), sync_payload);
    }

    #[test]
    fn test_device_link_response_encryption_with_sync_payload() {
        let master_seed = [0x42u8; 32];
        let identity = alice_first_device(master_seed);
        let registry = create_test_registry(&identity);

        let sync_payload = r#"{"contacts":[{"id":"test"}]}"#;
        let response = DeviceLinkResponse::with_sync_payload(
            master_seed,
            "Alice".to_string(),
            DeviceNumber::from_u32(1),
            registry,
            sync_payload.to_string(),
        );

        let link_key = [0x55u8; 32];
        let encrypted = response.encrypt(&link_key).unwrap();
        let decrypted = DeviceLinkResponse::decrypt(&encrypted, &link_key).unwrap();

        assert_eq!(decrypted.sync_payload_json(), sync_payload);
    }

    #[test]
    fn test_device_link_responder_expired_qr() {
        let identity = create_test_identity();
        // QR generated at t=0; responder constructed at t=1200 (20 min later)
        // observes expiry past `LINK_QR_EXPIRY_SECONDS` (5 min per ADR-035).
        let qr = DeviceLinkQR::generate_with_timestamp(&identity, 0);
        let result = DeviceLinkResponder::from_qr(qr, "My Phone".to_string(), 1200);

        assert!(matches!(result, Err(ExchangeError::TokenExpired)));
    }

    #[test]
    fn test_device_link_qr_invalid_base64() {
        let result = DeviceLinkQR::from_data_string("not valid base64!!!");
        assert!(matches!(result, Err(ExchangeError::InvalidQRFormat)));
    }

    #[test]
    fn test_device_link_qr_invalid_version() {
        let mut data = Vec::new();
        data.extend_from_slice(DEVICE_LINK_MAGIC);
        data.push(99); // Wrong version
        data.extend_from_slice(&[0u8; 32]); // identity_key
        data.extend_from_slice(&[0u8; 32]); // link_key
        data.extend_from_slice(&0u64.to_be_bytes()); // timestamp
        data.extend_from_slice(&[0u8; 64]); // signature

        let encoded = BASE64.encode(&data);
        let result = DeviceLinkQR::from_data_string(&encoded);

        assert!(matches!(result, Err(ExchangeError::InvalidProtocolVersion)));
    }

    #[test]
    fn test_device_link_qr_truncated_data() {
        let data = BASE64.encode(b"WBDL\x01short");
        let result = DeviceLinkQR::from_data_string(&data);

        assert!(matches!(result, Err(ExchangeError::InvalidQRFormat)));
    }

    #[test]
    fn test_device_link_qr_invalid_signature() {
        let identity = create_test_identity();
        let qr = DeviceLinkQR::generate(&identity, 0u64);

        let mut data = Vec::new();
        data.extend_from_slice(DEVICE_LINK_MAGIC);
        data.push(qr.version);
        data.extend_from_slice(qr.identity_public_key());
        data.extend_from_slice(qr.link_key());
        data.extend_from_slice(&qr.timestamp().to_be_bytes());
        data.extend_from_slice(&[0xFFu8; 64]); // Invalid signature

        let encoded = BASE64.encode(&data);
        let result = DeviceLinkQR::from_data_string(&encoded);

        assert!(matches!(result, Err(ExchangeError::InvalidSignature)));
    }

    #[test]
    fn test_device_link_prepare_confirmation_empty_device_name() {
        let master_seed = [0x42u8; 32];
        let identity = alice_first_device(master_seed);
        let registry = create_test_registry(&identity);
        let initiator = DeviceLinkInitiator::new(master_seed, &identity, registry, 0u64);

        let request = DeviceLinkRequest {
            device_name: "".to_string(),
            nonce: [0u8; 32],
            device_signing_public_key: [0x07; 32],
            timestamp: 0u64, /* test now */
        };
        let encrypted = request.encrypt(initiator.qr().link_key()).unwrap();

        let result = initiator.prepare_confirmation(&encrypted);
        assert!(matches!(result, Err(ExchangeError::InvalidQRFormat)));
    }

    #[test]
    fn test_device_link_request_truncated_bytes() {
        let result =
            DeviceLinkRequest::from_bytes(&[DEVICE_LINK_VERSION, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert!(matches!(result, Err(ExchangeError::InvalidQRFormat)));
    }

    #[test]
    fn test_device_link_response_truncated_bytes() {
        let result =
            DeviceLinkResponse::from_bytes(&[DEVICE_LINK_VERSION, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert!(matches!(result, Err(ExchangeError::InvalidQRFormat)));
    }

    #[test]
    fn test_device_link_response_wrong_key() {
        let master_seed = [0x42u8; 32];
        let identity = alice_first_device(master_seed);
        let registry = create_test_registry(&identity);

        let response = DeviceLinkResponse::new(
            master_seed,
            "Alice".to_string(),
            DeviceNumber::from_u32(1),
            registry,
        );

        let correct_key = [0x42u8; 32];
        let wrong_key = [0x99u8; 32];

        let encrypted = response.encrypt(&correct_key).unwrap();
        let result = DeviceLinkResponse::decrypt(&encrypted, &wrong_key);

        assert!(result.is_err(), "expected error");
    }

    #[test]
    fn test_device_link_qr_to_qr_image_string() {
        let identity = create_test_identity();
        let qr = DeviceLinkQR::generate(&identity, 0u64);

        let image_string = qr.to_qr_image_string();

        assert!(!image_string.is_empty());
        assert!(image_string.contains('█') || image_string.contains(' '));
    }

    #[test]
    fn test_device_link_responder_identity_public_key() {
        let identity = create_test_identity();
        let qr = DeviceLinkQR::generate(&identity, 0u64);
        let responder = DeviceLinkResponder::from_qr(qr, "My Phone".to_string(), 0u64).unwrap();

        assert_eq!(
            responder.identity_public_key(),
            identity.signing_public_key()
        );
    }

    #[test]
    fn test_device_link_initiator_qr_accessor() {
        let master_seed = [0x42u8; 32];
        let identity = alice_first_device(master_seed);
        let registry = create_test_registry(&identity);
        let initiator = DeviceLinkInitiator::new(master_seed, &identity, registry, 0u64);

        let qr = initiator.qr();
        assert_eq!(qr.identity_public_key(), identity.signing_public_key());
        assert!(!qr.is_expired(0u64));
    }

    use crate::DeviceSyncOrchestrator;
    use crate::card::ContactCard;
    use crate::contact::Contact;
    use crate::storage::Storage;
    use crate::sync::DeviceSyncPayload;

    fn create_test_storage() -> Storage {
        Storage::in_memory(SymmetricKey::generate()).unwrap()
    }

    /// The full-sync payload the first device sends a device it links.
    fn full_sync_json(
        storage: &Storage,
        master_seed: [u8; 32],
        registry: &DeviceRegistry,
    ) -> String {
        let device_a = DeviceInfo::derive(
            &master_seed,
            DeviceNumber::first_device(),
            "Device A".to_string(),
            0,
        );
        let orchestrator = DeviceSyncOrchestrator::new(storage, device_a, registry.clone());
        let sync_payload = orchestrator
            .create_full_sync_payload(crate::sync::DeviceLinkIntent::AddDevice)
            .unwrap();
        serde_json::to_string(&sync_payload).unwrap()
    }

    fn create_test_contact(name: &str) -> Contact {
        let public_key = [0x42u8; 32];
        let card = ContactCard::new(name);
        let shared_key = SymmetricKey::generate();
        Contact::from_exchange(public_key, card, shared_key, 0)
    }

    #[test]
    fn test_device_link_with_full_sync_payload() {
        let master_seed = [0x42u8; 32];
        let identity = alice_first_device(master_seed);
        let registry = create_test_registry(&identity);
        let storage = create_test_storage();

        let contact = create_test_contact("Bob");
        storage.contacts().save_contact(&contact).unwrap();

        let mut own_card = ContactCard::new("Alice");
        // Test setup: ignore field-add result (test focuses on sync below)
        #[allow(clippy::let_underscore_must_use)]
        let _ = own_card.add_field(crate::card::ContactField::new(
            crate::card::FieldType::Email,
            "email",
            "alice@example.com",
            0,
        ));
        storage.contacts().save_own_card(&own_card).unwrap();

        let sync_json = full_sync_json(&storage, master_seed, &registry);

        let initiator = DeviceLinkInitiator::new(master_seed, &identity, registry.clone(), 0u64);

        let qr_string = initiator.qr().to_data_string();
        let scanned_qr = DeviceLinkQR::from_data_string(&qr_string).unwrap();
        let mut responder =
            DeviceLinkResponder::from_qr(scanned_qr, "My Phone".to_string(), 0u64).unwrap();

        let encrypted_request = responder.create_request(0u64).unwrap();

        let (_, request) = initiator.prepare_confirmation(&encrypted_request).unwrap();
        let (encrypted_response, _updated_registry, _new_device) = initiator
            .confirm_link_with_sync(
                &request,
                &sync_json,
                &create_valid_proof(initiator.qr(), &request),
                0u64,
            )
            .unwrap();

        let response = responder.process_response(&encrypted_response).unwrap();

        assert!(!response.sync_payload_json().is_empty());

        let received_payload: DeviceSyncPayload =
            serde_json::from_str(response.sync_payload_json()).unwrap();
        assert_eq!(received_payload.contact_count(), 1);
        assert!(!received_payload.own_card_json.is_empty());
    }

    #[test]
    fn test_new_device_applies_full_state() {
        let contact = create_test_contact("Bob");
        let own_card = ContactCard::new("Alice");
        let payload = DeviceSyncPayload::new(&[contact], &own_card, 1);
        let payload_json = serde_json::to_string(&payload).unwrap();

        let received: DeviceSyncPayload = serde_json::from_str(&payload_json).unwrap();

        assert_eq!(received.contact_count(), 1);
        assert_eq!(received.version, 1);
    }

    #[test]
    fn test_device_link_initiator_restored_flow() {
        let master_seed = [0x42u8; 32];
        let identity = alice_first_device(master_seed);
        let registry = create_test_registry(&identity);

        let initiator = DeviceLinkInitiator::new(master_seed, &identity, registry.clone(), 0u64);
        let qr = initiator.qr();
        let qr_string = qr.to_data_string();

        let restored_qr = DeviceLinkQR::from_data_string(&qr_string).unwrap();
        let restored_initiator =
            DeviceLinkInitiatorRestored::new(master_seed, &identity, registry, restored_qr);

        let scanned_qr = DeviceLinkQR::from_data_string(&qr_string).unwrap();
        let mut responder =
            DeviceLinkResponder::from_qr(scanned_qr, "My Phone".to_string(), 0u64).unwrap();
        let encrypted_request = responder.create_request(0u64).unwrap();

        let (_, request) = restored_initiator
            .prepare_confirmation(&encrypted_request)
            .unwrap();
        let (encrypted_response, updated_registry, new_device) = restored_initiator
            .confirm_link(
                &request,
                &create_valid_proof(restored_initiator.qr(), &request),
                0u64,
            )
            .unwrap();

        let response = responder.process_response(&encrypted_response).unwrap();

        assert_eq!(response.master_seed(), &master_seed);
        assert_eq!(response.display_name(), "Alice");
        assert_eq!(response.device_number(), new_device.device_number());
        assert_eq!(new_device.device_name(), "My Phone");
        assert_eq!(updated_registry.device_count(), 2);
    }

    #[test]
    fn test_identity_device_link_helper_methods() {
        let identity = Identity::create("Alice", 0);

        let registry = identity.initial_device_registry();
        assert_eq!(registry.device_count(), 1);

        let initiator = identity.create_device_link_initiator(registry.clone(), 0u64);
        assert!(!initiator.qr().is_expired(0u64));
        assert_eq!(
            initiator.qr().identity_public_key(),
            identity.signing_public_key()
        );

        let qr_string = initiator.qr().to_data_string();
        let restored_qr = DeviceLinkQR::from_data_string(&qr_string).unwrap();
        let _restored = identity.restore_device_link_initiator(registry, restored_qr);
    }

    #[test]
    fn test_confirmation_code_matches_both_sides() {
        let master_seed = [0x42u8; 32];
        let identity = alice_first_device(master_seed);
        let registry = create_test_registry(&identity);

        let initiator = DeviceLinkInitiator::new(master_seed, &identity, registry, 0u64);

        let qr_string = initiator.qr().to_data_string();
        let scanned_qr = DeviceLinkQR::from_data_string(&qr_string).unwrap();
        let mut responder =
            DeviceLinkResponder::from_qr(scanned_qr, "My Phone".to_string(), 0u64).unwrap();

        let encrypted_request = responder.create_request(0u64).unwrap();

        let (confirmation, _request) = initiator.prepare_confirmation(&encrypted_request).unwrap();

        let responder_code = responder.compute_confirmation_code().unwrap();

        assert_eq!(confirmation.confirmation_code, responder_code);
        assert_eq!(confirmation.device_name, "My Phone");

        assert_eq!(confirmation.confirmation_code.len(), 7);
        assert_eq!(&confirmation.confirmation_code[3..4], "-");
    }

    #[test]
    fn test_prepare_and_confirm_flow() {
        let master_seed = [0x42u8; 32];
        let identity = alice_first_device(master_seed);
        let registry = create_test_registry(&identity);

        let initiator = DeviceLinkInitiator::new(master_seed, &identity, registry, 0u64);

        let qr_string = initiator.qr().to_data_string();
        let scanned_qr = DeviceLinkQR::from_data_string(&qr_string).unwrap();
        let mut responder =
            DeviceLinkResponder::from_qr(scanned_qr, "My Phone".to_string(), 0u64).unwrap();

        let encrypted_request = responder.create_request(0u64).unwrap();

        let (confirmation, request) = initiator.prepare_confirmation(&encrypted_request).unwrap();
        assert_eq!(confirmation.device_name, "My Phone");

        let (encrypted_response, updated_registry, new_device) = initiator
            .confirm_link(
                &request,
                &create_valid_proof(initiator.qr(), &request),
                0u64,
            )
            .unwrap();

        let response = responder.process_response(&encrypted_response).unwrap();

        assert_eq!(response.master_seed(), &master_seed);
        assert_eq!(response.display_name(), "Alice");
        assert_eq!(response.device_number(), new_device.device_number());
        assert_eq!(new_device.device_name(), "My Phone");
        assert_eq!(updated_registry.device_count(), 2);
    }

    #[test]
    fn test_prepare_and_confirm_with_sync_flow() {
        let master_seed = [0x42u8; 32];
        let identity = alice_first_device(master_seed);
        let registry = create_test_registry(&identity);
        let storage = create_test_storage();

        let contact = create_test_contact("Bob");
        storage.contacts().save_contact(&contact).unwrap();

        let sync_json = full_sync_json(&storage, master_seed, &registry);

        let initiator = DeviceLinkInitiator::new(master_seed, &identity, registry, 0u64);

        let qr_string = initiator.qr().to_data_string();
        let scanned_qr = DeviceLinkQR::from_data_string(&qr_string).unwrap();
        let mut responder =
            DeviceLinkResponder::from_qr(scanned_qr, "My Phone".to_string(), 0u64).unwrap();

        let encrypted_request = responder.create_request(0u64).unwrap();

        let (_confirmation, request) = initiator.prepare_confirmation(&encrypted_request).unwrap();

        let (encrypted_response, _updated_registry, _new_device) = initiator
            .confirm_link_with_sync(
                &request,
                &sync_json,
                &create_valid_proof(initiator.qr(), &request),
                0u64,
            )
            .unwrap();

        let response = responder.process_response(&encrypted_response).unwrap();
        assert!(!response.sync_payload_json().is_empty());

        let received_payload: DeviceSyncPayload =
            serde_json::from_str(response.sync_payload_json()).unwrap();
        assert_eq!(received_payload.contact_count(), 1);
    }

    #[test]
    fn test_confirmation_code_without_create_request_fails() {
        let identity = create_test_identity();
        let qr = DeviceLinkQR::generate(&identity, 0u64);
        let responder = DeviceLinkResponder::from_qr(qr, "My Phone".to_string(), 0u64).unwrap();

        // Should fail because create_request() was never called
        let result = responder.compute_confirmation_code();
        assert!(result.is_err(), "expected error");
    }

    #[test]
    fn test_identity_fingerprint_format() {
        let identity = create_test_identity();
        let qr = DeviceLinkQR::generate(&identity, 0u64);

        let fingerprint = qr.identity_fingerprint();

        // Format: XXXX-XXXX-XXXX-XXXX (4 groups of 4 hex chars)
        let parts: Vec<&str> = fingerprint.split('-').collect();
        assert_eq!(
            parts.len(),
            4,
            "Fingerprint should have 4 groups: {}",
            fingerprint
        );
        for part in &parts {
            assert_eq!(part.len(), 4, "Each group should be 4 hex chars: {}", part);
            assert!(part.chars().all(|c| c.is_ascii_hexdigit()));
        }
    }

    // @scenario: device_management :: Verify device during linking
    #[test]
    fn test_identity_fingerprint_matches_both_sides() {
        let master_seed = [0x42u8; 32];
        let identity = alice_first_device(master_seed);
        let registry = create_test_registry(&identity);

        let initiator = DeviceLinkInitiator::new(master_seed, &identity, registry, 0u64);

        let qr_string = initiator.qr().to_data_string();
        let scanned_qr = DeviceLinkQR::from_data_string(&qr_string).unwrap();
        let mut responder =
            DeviceLinkResponder::from_qr(scanned_qr, "My Phone".to_string(), 0u64).unwrap();

        let encrypted_request = responder.create_request(0u64).unwrap();

        let (confirmation, _request) = initiator.prepare_confirmation(&encrypted_request).unwrap();

        let responder_fingerprint = responder.identity_fingerprint();

        assert_eq!(confirmation.identity_fingerprint, responder_fingerprint);
    }

    #[test]
    fn test_deprecated_process_request_still_works() {
        let master_seed = [0x42u8; 32];
        let identity = alice_first_device(master_seed);
        let registry = create_test_registry(&identity);

        let initiator = DeviceLinkInitiator::new(master_seed, &identity, registry, 0u64);

        let qr_string = initiator.qr().to_data_string();
        let scanned_qr = DeviceLinkQR::from_data_string(&qr_string).unwrap();
        let mut responder =
            DeviceLinkResponder::from_qr(scanned_qr, "My Phone".to_string(), 0u64).unwrap();

        let encrypted_request = responder.create_request(0u64).unwrap();

        let (_, request) = initiator.prepare_confirmation(&encrypted_request).unwrap();
        let (encrypted_response, updated_registry, new_device) = initiator
            .confirm_link(
                &request,
                &create_valid_proof(initiator.qr(), &request),
                0u64,
            )
            .unwrap();

        let response = responder.process_response(&encrypted_response).unwrap();

        assert_eq!(response.master_seed(), &master_seed);
        assert_eq!(new_device.device_name(), "My Phone");
        assert_eq!(updated_registry.device_count(), 2);
    }

    #[test]
    fn test_restored_initiator_confirmation_flow() {
        let master_seed = [0x42u8; 32];
        let identity = alice_first_device(master_seed);
        let registry = create_test_registry(&identity);

        let initiator = DeviceLinkInitiator::new(master_seed, &identity, registry.clone(), 0u64);
        let qr_string = initiator.qr().to_data_string();

        let restored_qr = DeviceLinkQR::from_data_string(&qr_string).unwrap();
        let restored_initiator =
            DeviceLinkInitiatorRestored::new(master_seed, &identity, registry, restored_qr);

        let scanned_qr = DeviceLinkQR::from_data_string(&qr_string).unwrap();
        let mut responder =
            DeviceLinkResponder::from_qr(scanned_qr, "My Phone".to_string(), 0u64).unwrap();

        let encrypted_request = responder.create_request(0u64).unwrap();

        let (confirmation, request) = restored_initiator
            .prepare_confirmation(&encrypted_request)
            .unwrap();

        let responder_code = responder.compute_confirmation_code().unwrap();
        assert_eq!(confirmation.confirmation_code, responder_code);

        let (encrypted_response, updated_registry, new_device) = restored_initiator
            .confirm_link(
                &request,
                &create_valid_proof(restored_initiator.qr(), &request),
                0u64,
            )
            .unwrap();

        let response = responder.process_response(&encrypted_response).unwrap();
        assert_eq!(response.master_seed(), &master_seed);
        assert_eq!(new_device.device_name(), "My Phone");
        assert_eq!(updated_registry.device_count(), 2);
    }
}
