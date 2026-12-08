// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Slice 4a (#1486): own-device notice state stored once, one `FORMAT_VERSION`
//! bump, revocation erasure in the registry transaction, rekey/BRK coverage,
//! lost-checkpoint refusal when only own-device rows exist, and context digest
//! coverage of own sibling devices.

use crate::common::cohort_relay::cohort_meet;
use crate::common::relay_installs::{Install, Relays};
use crate::common::signed_gateway::NOW;
use vauchi_core::ContactCard;
use vauchi_core::api::{VauchiError, VauchiSyncOutcome};
use vauchi_core::crypto::hkdf::HKDF;
use vauchi_core::crypto::{SymmetricKey, X25519KeyPair, decrypt, encrypt};
use vauchi_core::identity::{DeviceRegistry, RegisteredDevice};
use vauchi_core::storage::{OwnDeviceNoticeKind, OwnDeviceNoticeWrite, Storage, StorageError};
use vauchi_core::sync::SyncItem;

fn sibling_device(seed: u8, name: &str, now: u64) -> RegisteredDevice {
    let exchange = X25519KeyPair::from_bytes([seed; 32]);
    let mut device = RegisteredDevice {
        device_id: [seed; 32],
        exchange_public_key: *exchange.public_key(),
        device_name: name.to_string(),
        created_at: now,
        revoked: false,
        revoked_at: None,
        last_sync_at: None,
        signing_public_key: Some([seed.wrapping_add(100); 32]),
        notice_cohort: Some(1),
        notice_capability_version: 1,
        pending: false,
    };
    if seed == 0 {
        device.device_id[0] = 1;
    }
    device
}

fn open_file_storage() -> (tempfile::TempDir, std::path::PathBuf, SymmetricKey, Storage) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("profile.db");
    let key = SymmetricKey::generate();
    let storage = Storage::open(&path, key.clone()).unwrap();
    (dir, path, key, storage)
}

fn seed_sibling_rows(storage: &Storage, peer: &[u8; 32], tag: &[u8]) {
    let store = storage.own_device_notices();
    let mut sender = b"sender:".to_vec();
    sender.extend_from_slice(tag);
    let mut receiver = b"receiver:".to_vec();
    receiver.extend_from_slice(tag);
    let mut pending = b"pending:".to_vec();
    pending.extend_from_slice(tag);
    store
        .save(peer, OwnDeviceNoticeKind::Sender, &sender)
        .unwrap();
    store
        .save(peer, OwnDeviceNoticeKind::Receiver, &receiver)
        .unwrap();
    store
        .save(peer, OwnDeviceNoticeKind::Pending, &pending)
        .unwrap();
}

// @internal
#[test]
fn own_device_notice_store_roundtrips_enforces_cas_and_seals_under_brk() {
    let (_dir, path, key, mut storage) = open_file_storage();
    let sibling_a = [0x11u8; 32];
    let sibling_b = [0x22u8; 32];

    seed_sibling_rows(&storage, &sibling_a, b"alpha");
    seed_sibling_rows(&storage, &sibling_b, b"beta");

    let store = storage.own_device_notices();
    assert_eq!(
        store
            .load(&sibling_a, OwnDeviceNoticeKind::Sender)
            .unwrap()
            .as_deref()
            .map(Vec::as_slice),
        Some(b"sender:alpha".as_slice())
    );
    assert_eq!(
        store
            .load(&sibling_b, OwnDeviceNoticeKind::Receiver)
            .unwrap()
            .as_deref()
            .map(Vec::as_slice),
        Some(b"receiver:beta".as_slice())
    );

    // Optimistic concurrency: stale snapshot cannot overwrite a newer save.
    let stale = store
        .snapshot(&sibling_a, OwnDeviceNoticeKind::Sender)
        .unwrap();
    store
        .save(&sibling_a, OwnDeviceNoticeKind::Sender, b"sender:alpha:v2")
        .unwrap();
    let write = OwnDeviceNoticeWrite::new(&stale, b"sender:stale");
    assert!(matches!(
        store.save_many(&[write]),
        Err(StorageError::NoticeMoved)
    ));
    assert_eq!(
        store
            .load(&sibling_a, OwnDeviceNoticeKind::Sender)
            .unwrap()
            .as_deref()
            .map(Vec::as_slice),
        Some(b"sender:alpha:v2".as_slice())
    );
    drop(store);

    // Enrolling a Background Receive Key seals Receiver & Pending under BRK,
    // leaving Sender under the storage key.
    let receive_key = SymmetricKey::generate();
    storage.set_receive_key(receive_key.clone()).unwrap();
    let sealed_flags: Vec<(i64, i64)> = {
        let mut stmt = storage
            .connection()
            .prepare(
                "SELECT kind, sealed_with_receive_key
                 FROM own_device_notice_states
                 WHERE peer_device_id = ?1
                 ORDER BY kind",
            )
            .unwrap();
        stmt.query_map([sibling_a.as_slice()], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    assert_eq!(sealed_flags, vec![(1, 0), (2, 1), (4, 1)]);

    // Reopen with storage key + BRK and verify all rows remain readable.
    drop(storage);
    let mut reopened = Storage::open(&path, key).unwrap();
    reopened.set_receive_key(receive_key).unwrap();
    let store = reopened.own_device_notices();
    assert_eq!(
        store
            .load(&sibling_a, OwnDeviceNoticeKind::Sender)
            .unwrap()
            .as_deref()
            .map(Vec::as_slice),
        Some(b"sender:alpha:v2".as_slice())
    );
    assert_eq!(
        store
            .load(&sibling_a, OwnDeviceNoticeKind::Receiver)
            .unwrap()
            .as_deref()
            .map(Vec::as_slice),
        Some(b"receiver:alpha".as_slice())
    );
    assert_eq!(
        store
            .load(&sibling_a, OwnDeviceNoticeKind::Pending)
            .unwrap()
            .as_deref()
            .map(Vec::as_slice),
        Some(b"pending:alpha".as_slice())
    );
}

fn seed_two_siblings(
    vauchi: &vauchi_core::Vauchi,
    seed_b: u8,
    seed_c: u8,
) -> (DeviceRegistry, RegisteredDevice, RegisteredDevice) {
    let identity = vauchi.identity().unwrap();
    let mut registry = vauchi
        .storage()
        .device()
        .own_device_registry(identity)
        .unwrap();
    let sibling_b = sibling_device(seed_b, "Tablet B", NOW);
    let sibling_c = sibling_device(seed_c, "Laptop C", NOW);
    registry
        .add_device(sibling_b.clone(), identity.signing_keypair())
        .unwrap();
    registry
        .add_device(sibling_c.clone(), identity.signing_keypair())
        .unwrap();
    vauchi
        .storage()
        .device()
        .save_device_registry(&registry)
        .unwrap();
    seed_sibling_rows(vauchi.storage(), &sibling_b.device_id, b"tablet-b");
    seed_sibling_rows(vauchi.storage(), &sibling_c.device_id, b"laptop-c");
    (registry, sibling_b, sibling_c)
}

// @internal
#[test]
fn revoking_sibling_erases_only_revoked_siblings_own_device_rows_atomically() {
    let relays = Relays::start();
    let install = Install::new();
    let mut vauchi = install.open(&relays);
    vauchi.create_identity("Alice").unwrap();
    let (_registry, sibling_b, sibling_c) = seed_two_siblings(&vauchi, 0x31, 0x42);

    // Revoke sibling B (index 1 in registry).
    let revoked_name = vauchi.revoke_device(1).unwrap();
    assert_eq!(revoked_name, "Tablet B");

    let store = vauchi.storage().own_device_notices();
    for kind in [
        OwnDeviceNoticeKind::Sender,
        OwnDeviceNoticeKind::Receiver,
        OwnDeviceNoticeKind::Pending,
    ] {
        assert!(
            store.load(&sibling_b.device_id, kind).unwrap().is_none(),
            "revoked sibling B row {kind:?} must be erased"
        );
        assert!(
            store.load(&sibling_c.device_id, kind).unwrap().is_some(),
            "active sibling C row {kind:?} must stay intact"
        );
    }
}

// @internal
#[test]
fn rekey_preserves_own_device_notice_states_under_new_storage_key() {
    let (_dir, path, _old_key, mut storage) = open_file_storage();
    let sibling = [0x55u8; 32];
    seed_sibling_rows(&storage, &sibling, b"before-rekey");

    let new_key = SymmetricKey::generate();
    storage.rekey(new_key.clone()).unwrap();
    drop(storage);

    let reopened = Storage::open(&path, new_key).unwrap();
    let store = reopened.own_device_notices();
    assert_eq!(
        store
            .load(&sibling, OwnDeviceNoticeKind::Sender)
            .unwrap()
            .as_deref()
            .map(Vec::as_slice),
        Some(b"sender:before-rekey".as_slice())
    );
    assert_eq!(
        store
            .load(&sibling, OwnDeviceNoticeKind::Receiver)
            .unwrap()
            .as_deref()
            .map(Vec::as_slice),
        Some(b"receiver:before-rekey".as_slice())
    );
    assert_eq!(
        store
            .load(&sibling, OwnDeviceNoticeKind::Pending)
            .unwrap()
            .as_deref()
            .map(Vec::as_slice),
        Some(b"pending:before-rekey".as_slice())
    );
}

// @internal
#[test]
fn rolled_back_revocation_preserves_own_device_rows_and_inbound_revocation_erases_them() {
    let relays = Relays::start();
    let install = Install::new();
    let mut vauchi = install.open(&relays);
    vauchi.create_identity("Alice").unwrap();
    let (registry, sibling_b, sibling_c) = seed_two_siblings(&vauchi, 0x33, 0x44);
    let identity = vauchi.identity().unwrap();

    // 1. A rolled-back registry revocation transaction must preserve own-device rows.
    let mut revoked_registry = registry.clone();
    revoked_registry
        .revoke_device(&sibling_b.device_id, identity.signing_keypair(), NOW + 10)
        .unwrap();
    vauchi.storage().begin_transaction().unwrap();
    vauchi
        .storage()
        .device()
        .save_device_registry(&revoked_registry)
        .unwrap();
    vauchi.storage().rollback();

    let store = vauchi.storage().own_device_notices();
    for kind in [
        OwnDeviceNoticeKind::Sender,
        OwnDeviceNoticeKind::Receiver,
        OwnDeviceNoticeKind::Pending,
    ] {
        assert!(
            store.load(&sibling_b.device_id, kind).unwrap().is_some(),
            "rolled-back revocation must preserve sibling B row {kind:?}"
        );
    }
    drop(store);

    // 2. An inbound DeviceRegistryChanged revoking sibling B erases sibling B's rows
    //    while keeping active sibling C's rows intact.
    let registry_json = revoked_registry.to_json();
    let applied = vauchi
        .apply_sync_items(vec![SyncItem::DeviceRegistryChanged {
            registry_json,
            version: revoked_registry.version(),
        }])
        .unwrap();
    assert_eq!(applied, 1);

    let store = vauchi.storage().own_device_notices();
    for kind in [
        OwnDeviceNoticeKind::Sender,
        OwnDeviceNoticeKind::Receiver,
        OwnDeviceNoticeKind::Pending,
    ] {
        assert!(
            store.load(&sibling_b.device_id, kind).unwrap().is_none(),
            "inbound revocation must erase sibling B row {kind:?}"
        );
        assert!(
            store.load(&sibling_c.device_id, kind).unwrap().is_some(),
            "inbound revocation must preserve active sibling C row {kind:?}"
        );
    }
}

// @internal
#[test]
fn lost_checkpoint_with_only_own_device_rows_stops_sync_with_and_without_keychain() {
    let relays = Relays::start();
    for (label, install) in [
        ("without_keychain", Install::without_keychain()),
        ("with_keychain", Install::new()),
    ] {
        let mut vauchi = install.open(&relays);
        vauchi.create_identity("Alice").unwrap();
        vauchi
            .cohort_exchange_session(&ContactCard::new("Alice"))
            .unwrap();

        let sibling = [0x66u8; 32];
        seed_sibling_rows(vauchi.storage(), &sibling, b"orphan-own");

        // No notice_runtime checkpoint exists, yet own_device_notice_states has rows:
        // sync must fail closed with NoticeStateUntrusted rather than starting fresh.
        let err = vauchi.sync().unwrap_err();
        assert!(
            matches!(
                err,
                VauchiError::Storage(StorageError::NoticeStateUntrusted)
            ),
            "expected NoticeStateUntrusted ({label}), got {err:?}"
        );

        // Reopening a keychain-backed install without an app password must also refuse.
        if label == "with_keychain" {
            drop(vauchi);
            let reopened = install.try_open(&relays);
            assert!(
                matches!(
                    reopened,
                    Err(VauchiError::Storage(StorageError::NoticeStateUntrusted))
                ),
                "reopening with only own-device rows and no checkpoint must refuse"
            );
        }
    }
}

// @internal
#[test]
fn v9_checkpoint_is_refused_with_notice_state_untrusted_and_keeps_receive_inbox_items() {
    let relays = Relays::start();
    let alice_install = Install::new();
    let bob_install = Install::new();
    let mut alice = alice_install.open(&relays);
    let mut bob = bob_install.open(&relays);
    alice.create_identity("Alice").unwrap();
    bob.create_identity("Bob").unwrap();
    let _met = cohort_meet(&alice, &bob, NOW);
    assert!(matches!(
        alice.sync().unwrap(),
        VauchiSyncOutcome::Ok { .. }
    ));

    // Queue an item in receive_inbox before downgrading the real checkpoint's version byte.
    alice
        .storage()
        .receive_inbox()
        .put(b"queued-cohort-update")
        .unwrap();
    assert_eq!(
        alice
            .storage()
            .receive_inbox()
            .items()
            .unwrap()
            .readable
            .len(),
        1
    );

    // Decrypt the REAL v10 checkpoint and flip ONLY byte [1] from 10 to 9 so the
    // body stays structurally valid and fails solely on FORMAT_VERSION.
    let identity = alice.identity().unwrap();
    let mut info = b"vauchi-notice-runtime-storage-v1:".to_vec();
    info.extend_from_slice(identity.device_id());
    let runtime_key = SymmetricKey::from_bytes(*HKDF::derive_key(
        None,
        alice.storage().key().as_bytes(),
        &info,
    ));
    let encrypted: Vec<u8> = alice
        .storage()
        .connection()
        .query_row(
            "SELECT state_encrypted FROM notice_runtime WHERE singleton = 1",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let mut plain = decrypt(&runtime_key, &encrypted).unwrap();
    assert_eq!(plain[1], 10, "saved checkpoint must be FORMAT_VERSION 10");
    plain[1] = 9;
    let reencrypted = encrypt(&runtime_key, &plain).unwrap();
    alice
        .storage()
        .connection()
        .execute(
            "UPDATE notice_runtime SET state_encrypted = ?1 WHERE singleton = 1",
            rusqlite::params![reencrypted],
        )
        .unwrap();

    drop(alice);
    let reopened = alice_install.try_open(&relays);
    assert!(
        matches!(
            reopened,
            Err(VauchiError::Storage(StorageError::NoticeStateUntrusted))
        ),
        "v9 checkpoint must be refused on open with NoticeStateUntrusted"
    );
    let db = rusqlite::Connection::open(alice_install.dir.path().join("vauchi.db")).unwrap();
    let queued: i64 = db
        .query_row("SELECT COUNT(*) FROM receive_inbox", [], |row| row.get(0))
        .unwrap();
    assert_eq!(
        queued, 1,
        "refusing a v9 checkpoint must not drop queued receive_inbox items"
    );
}

// @internal
#[test]
fn context_digest_defers_resumed_plan_when_own_sibling_changes() {
    let relays = Relays::start();
    let alice_install = Install::new();
    let bob_install = Install::new();
    let mut alice = alice_install.open(&relays);
    let mut bob = bob_install.open(&relays);
    alice.create_identity("Alice").unwrap();
    bob.create_identity("Bob").unwrap();
    let _met = cohort_meet(&alice, &bob, NOW);

    // Seed Alice's registry with sibling A at version V.
    let identity = alice.identity().unwrap();
    let own_reg = alice
        .storage()
        .device()
        .own_device_registry(identity)
        .unwrap();
    let own_dev = own_reg.find_device(identity.device_id()).unwrap().clone();
    let mut reg_a = DeviceRegistry::new(own_dev.clone(), identity.signing_keypair());
    reg_a
        .add_device(
            sibling_device(0x77, "Tablet A", NOW),
            identity.signing_keypair(),
        )
        .unwrap();
    alice
        .storage()
        .device()
        .save_device_registry(&reg_a)
        .unwrap();

    // Force the first tick's cohort write to fail so the plan is committed and
    // left incomplete (`state.plan.is_some()`), bypassing the completed-tick timing gate.
    relays.outer.queue_ohttp_action(
        "cohort_write",
        serde_json::json!({"status": "error", "error": "rejected"}),
    );
    assert!(alice.sync().is_err());

    // Replace sibling A with sibling B at the EXACT SAME registry.version(), so
    // ONLY `&own_peers` changes in `context.digest`.
    let signing_key = alice.identity().unwrap().signing_keypair();
    let mut reg_b = DeviceRegistry::new(own_dev, signing_key);
    reg_b
        .add_device(sibling_device(0x88, "Tablet B", NOW), signing_key)
        .unwrap();
    assert_eq!(reg_a.version(), reg_b.version());
    alice
        .storage()
        .device()
        .save_device_registry(&reg_b)
        .unwrap();

    // Reopen Alice so no in-memory Instant rate-limit window can mask the check:
    // without `&own_peers` in `context.digest`, the incomplete plan would resume
    // and succeed (`Ok`); with `&own_peers`, `prepare::draft` sees the digest
    // mismatch and defers (`TooSoon`).
    drop(alice);
    let mut alice = alice_install.open(&relays);
    let second = alice.sync().unwrap();
    assert!(
        matches!(second, VauchiSyncOutcome::TooSoon { .. }),
        "expected TooSoon when resuming incomplete plan after sibling change at same registry version, got {second:?}"
    );
}

// @internal
#[test]
fn same_connection_revocation_refuses_stale_standalone_save() {
    let relays = Relays::start();
    let install = Install::new();
    let mut vauchi = install.open(&relays);
    vauchi.create_identity("Alice").unwrap();
    let (mut registry, sibling_b, _sibling_c) = seed_two_siblings(&vauchi, 0x91, 0x92);
    let identity = vauchi.identity().unwrap();

    // Load sibling B on this connection (caching its pre-revocation observation).
    let loaded = vauchi
        .storage()
        .own_device_notices()
        .load(&sibling_b.device_id, OwnDeviceNoticeKind::Sender)
        .unwrap()
        .expect("sibling B sender present");

    // Revoke sibling B on the SAME connection.
    registry
        .revoke_device(&sibling_b.device_id, identity.signing_keypair(), NOW + 10)
        .unwrap();
    vauchi
        .storage()
        .device()
        .save_device_registry(&registry)
        .unwrap();

    // A stale standalone save using the pre-revocation observation must fail
    // with NoticeMoved and leave sibling B's row absent.
    let err = vauchi
        .storage()
        .own_device_notices()
        .save(&sibling_b.device_id, OwnDeviceNoticeKind::Sender, &loaded)
        .unwrap_err();
    assert!(
        matches!(err, StorageError::NoticeMoved),
        "expected NoticeMoved after same-connection revocation, got {err:?}"
    );
    assert!(
        vauchi
            .storage()
            .own_device_notices()
            .load(&sibling_b.device_id, OwnDeviceNoticeKind::Sender)
            .unwrap()
            .is_none()
    );
}
