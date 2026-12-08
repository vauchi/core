// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::{OWN_DEVICE, World};
use crate::crypto::SymmetricKey;
use crate::storage::{MaskTransfer, Storage, StorageError};

fn seed_runtime(storage: &Storage) {
    let observed = storage.notices().runtime_snapshot(&OWN_DEVICE).unwrap();
    storage
        .notices()
        .save_runtime_many(&observed, b"prepared-plan", &[])
        .unwrap();
}

fn assert_runtime(storage: &Storage, expected: Option<&[u8]>) {
    let observed = storage.notices().runtime_snapshot(&OWN_DEVICE).unwrap();
    assert_eq!(observed.state(), expected);
}

// @internal
#[test]
fn runtime_lifecycle_storage_rekey_preserves_state_and_refuses_the_old_observation() {
    let world = World::new();
    let mut storage = world.open();
    seed_runtime(&storage);
    let before = storage.notices().runtime_snapshot(&OWN_DEVICE).unwrap();
    let replacement = SymmetricKey::generate();
    storage.rekey(replacement.clone()).unwrap();
    assert_runtime(&storage, Some(b"prepared-plan"));
    let refused = storage.notices().save_runtime_many(&before, b"stale", &[]);
    assert!(matches!(refused, Err(StorageError::NoticeMoved)));
    drop(storage);
    let reopened = Storage::open(world.directory.path().join("profile.db"), replacement).unwrap();
    assert_runtime(&reopened, Some(b"prepared-plan"));
}

// @internal
#[test]
fn runtime_lifecycle_failed_rekey_preserves_the_old_key_and_checkpoint() {
    let world = World::new();
    let mut storage = world.open();
    seed_runtime(&storage);
    let before = storage.notices().runtime_snapshot(&OWN_DEVICE).unwrap();
    let replacement = SymmetricKey::generate();
    storage.arm_commit_fault();
    let error = storage.rekey(replacement.clone()).unwrap_err();
    assert!(matches!(
        error,
        StorageError::Database(rusqlite::Error::QueryReturnedNoRows)
    ));
    assert_runtime(&storage, Some(b"prepared-plan"));
    assert_runtime(&world.open(), Some(b"prepared-plan"));
    storage
        .notices()
        .save_runtime_many(&before, b"post-rollback", &[])
        .unwrap();
    storage.rekey(replacement.clone()).unwrap();
    drop(storage);
    let reopened = Storage::open(world.directory.path().join("profile.db"), replacement).unwrap();
    assert_runtime(&reopened, Some(b"post-rollback"));
}

// @internal
#[test]
fn runtime_lifecycle_receive_key_enrollment_invalidates_the_old_observation() {
    let world = World::new();
    let mut storage = world.open();
    seed_runtime(&storage);
    let before = storage.notices().runtime_snapshot(&OWN_DEVICE).unwrap();
    storage.set_receive_key(SymmetricKey::generate()).unwrap();
    let refused = storage.notices().save_runtime_many(&before, b"stale", &[]);
    assert!(matches!(refused, Err(StorageError::NoticeMoved)));
    assert_runtime(&storage, Some(b"prepared-plan"));
}

// @internal
#[test]
fn runtime_lifecycle_failed_receive_key_commit_rolls_back_and_allows_retry() {
    let world = World::new();
    let mut storage = world.open();
    seed_runtime(&storage);
    let before = storage.notices().runtime_snapshot(&OWN_DEVICE).unwrap();
    let receive = SymmetricKey::generate();
    storage.arm_commit_fault();
    let error = storage.set_receive_key(receive.clone()).unwrap_err();
    assert!(matches!(
        error,
        StorageError::Database(rusqlite::Error::QueryReturnedNoRows)
    ));
    assert!(!storage.has_receive_key());
    assert_runtime(&storage, Some(b"prepared-plan"));
    storage.set_receive_key(receive).unwrap();
    assert_runtime(&storage, Some(b"prepared-plan"));
    let refused = storage.notices().save_runtime_many(&before, b"stale", &[]);
    assert!(matches!(refused, Err(StorageError::NoticeMoved)));
}

// @internal
#[test]
fn runtime_lifecycle_an_enrolled_publication_checkpoint_remains_storage_key_owned() {
    let world = World::new();
    let mut storage = world.open();
    seed_runtime(&storage);
    let receive = SymmetricKey::generate();
    storage.set_receive_key(receive.clone()).unwrap();
    let replacement = SymmetricKey::generate();
    storage.rekey(replacement.clone()).unwrap();
    drop(storage);
    let mut reopened =
        Storage::open(world.directory.path().join("profile.db"), replacement).unwrap();
    assert_runtime(&reopened, Some(b"prepared-plan"));
    assert!(matches!(
        reopened.set_receive_key(SymmetricKey::generate()),
        Err(StorageError::WrongKey)
    ));
    reopened.set_receive_key(receive).unwrap();
    assert_runtime(&reopened, Some(b"prepared-plan"));
}

// @internal
#[test]
fn runtime_lifecycle_the_receive_key_cannot_decrypt_outgoing_publication_state() {
    for enroll_first in [false, true] {
        let world = World::new();
        let mut storage = world.open();
        let receive = SymmetricKey::generate();
        if enroll_first {
            storage.set_receive_key(receive.clone()).unwrap();
        }
        seed_runtime(&storage);
        if !enroll_first {
            storage.set_receive_key(receive.clone()).unwrap();
        }
        let encrypted: Vec<u8> = storage
            .conn
            .query_row(
                "SELECT state_encrypted FROM notice_runtime WHERE singleton = 1",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let mut info = b"vauchi-notice-runtime-receive-v1:".to_vec();
        info.extend_from_slice(&OWN_DEVICE);
        let derived = crate::crypto::HKDF::derive_key(None, receive.as_bytes(), &info);
        let attack_key = SymmetricKey::from_bytes(*derived);
        assert!(matches!(
            crate::crypto::decrypt(&attack_key, &encrypted),
            Err(crate::crypto::encryption::EncryptionError::DecryptionFailed)
        ));
        assert_runtime(&storage, Some(b"prepared-plan"));
    }
}

// @internal
#[test]
fn runtime_lifecycle_mask_export_removes_the_runtime_before_backup_encryption() {
    let source = Storage::in_memory(SymmetricKey::generate()).unwrap();
    source.mask_seed().ensure().unwrap();
    seed_runtime(source.mask_profile());
    let transfer = source.mask_for_backup().unwrap();
    let copy = Storage::empty_mask_profile(transfer.key.clone(), None).unwrap();
    copy.load_body(&transfer.body, &transfer.key).unwrap();
    assert_runtime(&copy, None);
    assert_runtime(source.mask_profile(), Some(b"prepared-plan"));
}

// @internal
#[test]
fn runtime_lifecycle_mask_import_rejects_carried_runtime_but_preserves_profile_identity() {
    let source = Storage::in_memory(SymmetricKey::generate()).unwrap();
    source.mask_seed().ensure().unwrap();
    let profile = source.mask_profile();
    seed_runtime(profile);
    let transfer = MaskTransfer {
        key: profile.encryption_key.clone(),
        body: profile.sealed_body().unwrap(),
    };
    let target = Storage::in_memory(SymmetricKey::generate()).unwrap();
    target.restore_mask_from_backup(&transfer).unwrap();
    assert_runtime(target.mask_profile(), None);
    let before = source.mask_seed().identity("Mask", 0).unwrap().unwrap();
    let restored = target.mask_seed().identity("Mask", 0).unwrap().unwrap();
    assert_eq!(restored.signing_public_key(), before.signing_public_key());
    assert_ne!(
        restored.device_info().device_number(),
        before.device_info().device_number()
    );
}

// @internal
#[test]
fn runtime_lifecycle_mask_transfer_clears_own_device_notice_states() {
    use crate::storage::OwnDeviceNoticeKind;
    let source = Storage::in_memory(SymmetricKey::generate()).unwrap();
    source.mask_seed().ensure().unwrap();
    let profile = source.mask_profile();
    let sibling = [0x44u8; 32];
    profile
        .own_device_notices()
        .save(&sibling, OwnDeviceNoticeKind::Sender, b"own-sender")
        .unwrap();
    profile
        .own_device_notices()
        .save(&sibling, OwnDeviceNoticeKind::Receiver, b"own-receiver")
        .unwrap();

    // Export removes own-device notice rows before backup encryption.
    let exported = source.mask_for_backup().unwrap();
    let copy = Storage::empty_mask_profile(exported.key.clone(), None).unwrap();
    copy.load_body(&exported.body, &exported.key).unwrap();
    assert!(
        copy.own_device_notices()
            .load(&sibling, OwnDeviceNoticeKind::Sender)
            .unwrap()
            .is_none()
    );

    // Import also strips any carried own-device notice rows.
    let raw_transfer = MaskTransfer {
        key: profile.encryption_key.clone(),
        body: profile.sealed_body().unwrap(),
    };
    let target = Storage::in_memory(SymmetricKey::generate()).unwrap();
    target.restore_mask_from_backup(&raw_transfer).unwrap();
    assert!(
        target
            .mask_profile()
            .own_device_notices()
            .load(&sibling, OwnDeviceNoticeKind::Sender)
            .unwrap()
            .is_none()
    );
    assert!(
        target
            .mask_profile()
            .own_device_notices()
            .load(&sibling, OwnDeviceNoticeKind::Receiver)
            .unwrap()
            .is_none()
    );
}

// @internal
#[test]
fn runtime_lifecycle_prepare_runtime_commits_own_writes_and_revocation_invalidates_observation() {
    use crate::crypto::X25519KeyPair;
    use crate::identity::{DeviceRegistry, Identity, RegisteredDevice};
    use crate::storage::{NoticeRuntimeDraft, OwnDeviceNoticeKind};
    use zeroize::Zeroizing;

    let world = World::new();
    let storage = world.open();
    let identity = Identity::create("Alice", 1_700_000_000);
    let own_dev = RegisteredDevice {
        device_id: *identity.device_id(),
        exchange_public_key: *identity.device_info().exchange_public_key(),
        device_name: "Phone".into(),
        created_at: 1_700_000_000,
        revoked: false,
        revoked_at: None,
        last_sync_at: None,
        signing_public_key: Some([1; 32]),
        notice_cohort: Some(1),
        notice_capability_version: 1,
        pending: false,
    };
    let sibling_id = [0x99u8; 32];
    let sibling_dev = RegisteredDevice {
        device_id: sibling_id,
        exchange_public_key: *X25519KeyPair::from_bytes([0x99; 32]).public_key(),
        device_name: "Tablet".into(),
        created_at: 1_700_000_000,
        revoked: false,
        revoked_at: None,
        last_sync_at: None,
        signing_public_key: Some([2; 32]),
        notice_cohort: Some(1),
        notice_capability_version: 1,
        pending: false,
    };
    let mut registry = DeviceRegistry::new(own_dev, identity.signing_keypair());
    registry
        .add_device(sibling_dev, identity.signing_keypair())
        .unwrap();
    storage.device().save_device_registry(&registry).unwrap();

    // Capture an absent Sender snapshot BEFORE creating the row (Review F1).
    let absent_sender_pre_create = storage
        .own_device_notices()
        .snapshot(&sibling_id, OwnDeviceNoticeKind::Sender)
        .unwrap();

    // Atomically commit runtime checkpoint + own-device direction row.
    storage
        .notices()
        .prepare_runtime(&OWN_DEVICE, |_| -> Result<_, StorageError> {
            let snap = storage
                .own_device_notices()
                .snapshot(&sibling_id, OwnDeviceNoticeKind::Sender)?;
            Ok(NoticeRuntimeDraft {
                state: Zeroizing::new(b"rt-v1".to_vec()),
                writes: Vec::new(),
                own_writes: vec![(snap, Zeroizing::new(b"own-sender-v1".to_vec()))],
                value: (),
            })
        })
        .unwrap();
    assert!(storage.notices().holds_direction_state().unwrap());

    let pre_revoke = storage.notices().runtime_snapshot(&OWN_DEVICE).unwrap();
    let stale_own = storage
        .own_device_notices()
        .snapshot(&sibling_id, OwnDeviceNoticeKind::Sender)
        .unwrap();
    // Capture an absent Pending snapshot while Sender exists (Redteam F2).
    let stale_absent_pending = storage
        .own_device_notices()
        .snapshot(&sibling_id, OwnDeviceNoticeKind::Pending)
        .unwrap();

    // Revoke sibling: erases own_device_notice_states row AND bumps notice_runtime.row_version.
    registry
        .revoke_device(&sibling_id, identity.signing_keypair(), 1_700_000_060)
        .unwrap();
    storage.device().save_device_registry(&registry).unwrap();

    assert!(
        storage
            .own_device_notices()
            .load(&sibling_id, OwnDeviceNoticeKind::Sender)
            .unwrap()
            .is_none()
    );
    assert!(!storage.notices().holds_direction_state().unwrap());

    // Stale pre-revocation runtime and own-device observations (present OR absent)
    // cannot commit or recreate rows.
    let refused = storage
        .notices()
        .save_runtime_many(&pre_revoke, b"stale", &[]);
    assert!(matches!(refused, Err(StorageError::NoticeMoved)));
    for stale in [&stale_own, &absent_sender_pre_create, &stale_absent_pending] {
        let stale_write = crate::storage::OwnDeviceNoticeWrite::new(stale, b"recreated");
        assert!(matches!(
            storage.own_device_notices().save_many(&[stale_write]),
            Err(StorageError::NoticeMoved)
        ));
    }

    // Re-saving the identical already-revoked registry must NOT invalidate a
    // post-revocation runtime observation (Review F6 / Redteam F5).
    let post_revoke = storage.notices().runtime_snapshot(&OWN_DEVICE).unwrap();
    storage.device().save_device_registry(&registry).unwrap();
    storage
        .notices()
        .save_runtime_many(&post_revoke, b"rt-v2", &[])
        .unwrap();
}

// @internal
#[test]
fn runtime_lifecycle_deferred_fk_failure_restores_autocommit_for_own_device_and_registry() {
    use crate::identity::{DeviceRegistry, Identity, RegisteredDevice};
    use crate::storage::{OwnDeviceNoticeKind, OwnDeviceNoticeWrite};

    let world = World::new();
    let storage = world.open();
    storage
        .connection()
        .execute_batch(
            "PRAGMA foreign_keys = ON;
             CREATE TABLE fk_parent (id INTEGER PRIMARY KEY);
             CREATE TABLE fk_child (
                 parent_id INTEGER NOT NULL REFERENCES fk_parent(id) DEFERRABLE INITIALLY DEFERRED
             );
             CREATE TRIGGER own_notice_fk_fault AFTER INSERT ON own_device_notice_states BEGIN
                 INSERT INTO fk_child VALUES (999);
             END;",
        )
        .unwrap();

    // Review F3 / Redteam F4: failed COMMIT on save_many rolls back cleanly.
    let sibling = [0x61u8; 32];
    let snap = storage
        .own_device_notices()
        .snapshot(&sibling, OwnDeviceNoticeKind::Sender)
        .unwrap();
    let err = storage
        .own_device_notices()
        .save_many(&[OwnDeviceNoticeWrite::new(&snap, b"faulty")])
        .unwrap_err();
    assert!(matches!(err, StorageError::Database(_)));
    assert!(
        storage.connection().is_autocommit(),
        "failed save_many commit must restore autocommit"
    );
    assert!(
        storage
            .own_device_notices()
            .load(&sibling, OwnDeviceNoticeKind::Sender)
            .unwrap()
            .is_none()
    );
    storage
        .connection()
        .execute_batch("DROP TRIGGER own_notice_fk_fault;")
        .unwrap();
    // Subsequent batch on the same connection succeeds.
    storage
        .own_device_notices()
        .save_many(&[OwnDeviceNoticeWrite::new(&snap, b"clean")])
        .unwrap();

    // Review F4: failed outermost RELEASE SAVEPOINT on save_device_registry restores autocommit
    // and preserves original registry and sibling rows.
    let identity = Identity::create("Alice", 1_700_000_000);
    let own_dev = RegisteredDevice {
        device_id: *identity.device_id(),
        exchange_public_key: *identity.device_info().exchange_public_key(),
        device_name: "Phone".into(),
        created_at: 1_700_000_000,
        revoked: false,
        revoked_at: None,
        last_sync_at: None,
        signing_public_key: Some([1; 32]),
        notice_cohort: Some(1),
        notice_capability_version: 1,
        pending: false,
    };
    let registry = DeviceRegistry::new(own_dev, identity.signing_keypair());
    storage.device().save_device_registry(&registry).unwrap();
    storage
        .own_device_notices()
        .save(&sibling, OwnDeviceNoticeKind::Receiver, b"keep-me")
        .unwrap();
    storage
        .connection()
        .execute_batch(
            "CREATE TRIGGER registry_fk_fault AFTER INSERT ON device_registry BEGIN
                 INSERT INTO fk_child VALUES (999);
             END;",
        )
        .unwrap();
    let reg_err = storage
        .device()
        .save_device_registry(&registry)
        .unwrap_err();
    assert!(matches!(reg_err, StorageError::Database(_)));
    assert!(
        storage.connection().is_autocommit(),
        "failed save_device_registry release must restore autocommit"
    );
    assert!(
        storage
            .own_device_notices()
            .load(&sibling, OwnDeviceNoticeKind::Receiver)
            .unwrap()
            .is_some(),
        "rolled-back registry save must preserve sibling rows"
    );
}

// @internal
#[test]
fn runtime_lifecycle_standalone_own_save_rolls_back_on_temp_cache_failure() {
    use crate::storage::OwnDeviceNoticeKind;

    // Review F5: standalone save must not commit durable state if remember_version fails.
    let world = World::new();
    let storage = world.open();
    let sibling = [0x72u8; 32];
    // Prime temp table so we can attach an aborting trigger to it.
    assert!(
        storage
            .own_device_notices()
            .load(&sibling, OwnDeviceNoticeKind::Sender)
            .unwrap()
            .is_none()
    );
    storage
        .connection()
        .execute_batch(
            "CREATE TEMP TRIGGER fail_own_cache BEFORE INSERT ON own_device_notice_versions_seen BEGIN
                 SELECT RAISE(ABORT, 'injected temp cache failure');
             END;",
        )
        .unwrap();

    let err = storage
        .own_device_notices()
        .save(&sibling, OwnDeviceNoticeKind::Sender, b"must-roll-back")
        .unwrap_err();
    assert!(matches!(err, StorageError::Database(_)));
    let count: i64 = storage
        .connection()
        .query_row("SELECT COUNT(*) FROM own_device_notice_states", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(
        count, 0,
        "failed temp cache update must roll back row write"
    );
}

// @internal
#[test]
fn runtime_lifecycle_foreground_conn_opened_before_brk_cannot_write_unsealed_own_receiver() {
    use crate::storage::{OwnDeviceNoticeKind, OwnDeviceNoticeWrite};

    // Redteam F3: connection B opened before connection A enrolls BRK must not write
    // a sealed_with_receive_key = 0 Receiver or Pending row that locked receive cannot read.
    let world = World::new();
    let mut conn_a = world.open();
    let conn_b = world.open();
    let brk = SymmetricKey::generate();
    conn_a.set_receive_key(brk).unwrap();

    let sibling = [0x83u8; 32];
    for kind in [OwnDeviceNoticeKind::Receiver, OwnDeviceNoticeKind::Pending] {
        let save_err = conn_b
            .own_device_notices()
            .save(&sibling, kind, b"unsealed-receiver")
            .unwrap_err();
        assert!(matches!(save_err, StorageError::ReceiveKeyUnavailable));

        let snap = conn_b
            .own_device_notices()
            .snapshot(&sibling, kind)
            .unwrap();
        let batch_err = conn_b
            .own_device_notices()
            .save_many(&[OwnDeviceNoticeWrite::new(&snap, b"unsealed-batch")])
            .unwrap_err();
        assert!(matches!(batch_err, StorageError::ReceiveKeyUnavailable));
    }

    // Sender rows remain storage-key protected and still succeed.
    conn_b
        .own_device_notices()
        .save(&sibling, OwnDeviceNoticeKind::Sender, b"sender-ok")
        .unwrap();
}
