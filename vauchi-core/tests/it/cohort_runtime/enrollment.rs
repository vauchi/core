// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::*;

#[test]
fn a_new_identity_persists_its_authenticated_cohort_before_any_exchange() {
    let directory = tempfile::tempdir().unwrap();
    let config = VauchiConfig::with_storage_path(directory.path().join("profile.db"))
        .with_storage_key(SymmetricKey::generate());
    let mut profile = Vauchi::new(config.clone()).unwrap();
    profile.create_identity("Alice").unwrap();
    let identity = profile.identity().unwrap();
    let saved = profile
        .storage()
        .device()
        .load_own_device_registry(identity)
        .unwrap();
    let own = saved
        .as_ref()
        .and_then(|registry| registry.find_device(identity.device_id()));
    assert_eq!(own.map(|device| device.notice_cohort), Some(Some(1)));
    assert!(own.unwrap().notice_capability_version > 0);
    let signing = profile
        .storage()
        .device()
        .load_or_create_device_signing_key(identity)
        .unwrap();
    assert_eq!(
        own.unwrap().signing_public_key,
        Some(*signing.public_key().as_bytes())
    );
    assert_eq!(
        saved
            .as_ref()
            .unwrap()
            .verify(&vauchi_core::crypto::PublicKey::from_bytes(
                *identity.signing_public_key()
            )),
        true
    );
    let encoded = serde_json::to_vec(saved.as_ref().unwrap()).unwrap();
    drop(profile);

    let reopened = Vauchi::new(config).unwrap();
    let saved = reopened
        .storage()
        .device()
        .load_own_device_registry(reopened.identity().unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(serde_json::to_vec(&saved).unwrap(), encoded);
}
