// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The notice core's saved state at rest (vauchi/private#1375, step 1): one
//! sealed row per contact, kind and peer device, encrypted under a key of
//! that contact, versioned so that two connections cannot both advance a
//! direction (a reused chain position would make the receiver alarm), and
//! erased with the contact.
#![cfg(feature = "notice-core")]

use vauchi_core::contact::Contact;
use vauchi_core::contact_card::ContactCard;
use vauchi_core::crypto::SymmetricKey;
use vauchi_core::identity::Identity;
use vauchi_core::storage::{NoticeStateKind, Storage, StorageError};

const DEVICE_A: [u8; 32] = [0xA1; 32];
const DEVICE_B: [u8; 32] = [0xB2; 32];
const MARKER: &[u8] = b"notice-state-plaintext-marker";

struct World {
    dir: tempfile::TempDir,
    key: SymmetricKey,
    contact: String,
}

impl World {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let key = SymmetricKey::generate();
        let storage = Storage::open(dir.path().join("vauchi.db"), key.clone()).unwrap();
        let peer = Identity::create("Bob", 0);
        let contact = Contact::from_exchange(
            *peer.signing_public_key(),
            ContactCard::new("Bob"),
            SymmetricKey::generate(),
            0,
        );
        storage.contacts().save_contact(&contact).unwrap();
        Self {
            dir,
            key,
            contact: contact.id().to_string(),
        }
    }

    fn open(&self) -> Storage {
        Storage::open(self.dir.path().join("vauchi.db"), self.key.clone()).unwrap()
    }
}

fn state(byte: u8) -> Vec<u8> {
    let mut bytes = MARKER.to_vec();
    bytes.extend_from_slice(&[byte; 64]);
    bytes
}

// @internal
#[test]
fn a_saved_notice_state_loads_back_for_its_contact_kind_and_device() {
    let world = World::new();
    let storage = world.open();
    let notices = storage.notices();
    notices
        .save(
            &world.contact,
            NoticeStateKind::Sender,
            &DEVICE_A,
            &state(1),
        )
        .unwrap();
    notices
        .save(
            &world.contact,
            NoticeStateKind::Receiver,
            &DEVICE_A,
            &state(2),
        )
        .unwrap();
    notices
        .save(
            &world.contact,
            NoticeStateKind::Sender,
            &DEVICE_B,
            &state(3),
        )
        .unwrap();

    let load = |kind, device| {
        notices
            .load(&world.contact, kind, device)
            .unwrap()
            .map(|bytes| bytes.to_vec())
    };
    assert_eq!(load(NoticeStateKind::Sender, &DEVICE_A), Some(state(1)));
    assert_eq!(load(NoticeStateKind::Receiver, &DEVICE_A), Some(state(2)));
    assert_eq!(load(NoticeStateKind::Sender, &DEVICE_B), Some(state(3)));
    assert_eq!(load(NoticeStateKind::Receiver, &DEVICE_B), None);
}

// ADR-015: secrets at rest are encrypted; a notice state holds chain keys.
// @internal
#[test]
fn a_notice_state_is_not_readable_at_rest() {
    let world = World::new();
    world
        .open()
        .notices()
        .save(
            &world.contact,
            NoticeStateKind::Sender,
            &DEVICE_A,
            &state(1),
        )
        .unwrap();
    drop(world.open());

    let raw = std::fs::read(world.dir.path().join("vauchi.db")).unwrap();
    let wal = std::fs::read(world.dir.path().join("vauchi.db-wal")).unwrap_or_default();
    for bytes in [&raw, &wal] {
        assert!(
            !bytes.windows(MARKER.len()).any(|window| window == MARKER),
            "the plaintext reached the database file"
        );
    }
}

// Two connections (the unlocked app and a background run) must not both
// advance one direction: a save from a connection that read the state
// before another saved it is refused.
// @internal
#[test]
fn a_save_of_a_notice_state_another_connection_moved_is_refused() {
    let world = World::new();
    let first = world.open();
    first
        .notices()
        .save(
            &world.contact,
            NoticeStateKind::Sender,
            &DEVICE_A,
            &state(1),
        )
        .unwrap();
    let read_before = first
        .notices()
        .load(&world.contact, NoticeStateKind::Sender, &DEVICE_A)
        .unwrap();
    assert_eq!(read_before.unwrap().as_slice(), state(1).as_slice());

    let second = world.open();
    second
        .notices()
        .load(&world.contact, NoticeStateKind::Sender, &DEVICE_A)
        .unwrap();
    second
        .notices()
        .save(
            &world.contact,
            NoticeStateKind::Sender,
            &DEVICE_A,
            &state(2),
        )
        .unwrap();

    let stale = first.notices().save(
        &world.contact,
        NoticeStateKind::Sender,
        &DEVICE_A,
        &state(3),
    );
    assert!(matches!(stale, Err(StorageError::NoticeMoved)), "{stale:?}");
    let kept = world
        .open()
        .notices()
        .load(&world.contact, NoticeStateKind::Sender, &DEVICE_A)
        .unwrap()
        .map(|bytes| bytes.to_vec());
    assert_eq!(kept, Some(state(2)), "the second connection's state stays");
}

// @internal
#[test]
fn deleting_a_contact_erases_its_notice_state() {
    let world = World::new();
    let storage = world.open();
    storage
        .notices()
        .save(
            &world.contact,
            NoticeStateKind::Sender,
            &DEVICE_A,
            &state(1),
        )
        .unwrap();
    storage
        .notices()
        .save(
            &world.contact,
            NoticeStateKind::Receiver,
            &DEVICE_B,
            &state(2),
        )
        .unwrap();

    storage.delete_contact(&world.contact).unwrap();

    for (kind, device) in [
        (NoticeStateKind::Sender, &DEVICE_A),
        (NoticeStateKind::Receiver, &DEVICE_B),
    ] {
        assert!(
            storage
                .notices()
                .load(&world.contact, kind, device)
                .unwrap()
                .is_none(),
            "{kind:?}"
        );
    }
}

// A locked background run holds only the receive key, so notice state saved
// before the storage had it moves under it, as ratchet state does.
// @internal
#[test]
fn notice_state_saved_before_the_receive_key_moves_under_it() {
    let world = World::new();
    world
        .open()
        .notices()
        .save(
            &world.contact,
            NoticeStateKind::Receiver,
            &DEVICE_A,
            &state(1),
        )
        .unwrap();

    let mut storage = world.open();
    storage.set_receive_key(SymmetricKey::generate()).unwrap();
    drop(storage);

    let conn = rusqlite::Connection::open(world.dir.path().join("vauchi.db")).unwrap();
    let under_receive_key: i64 = conn
        .query_row(
            "SELECT sealed_with_receive_key FROM notice_states WHERE contact_id = ?1",
            [&world.contact],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(under_receive_key, 1);
}

// @internal
#[test]
fn the_background_key_opens_receive_state_but_never_outgoing_state() {
    for enroll_first in [false, true] {
        let world = World::new();
        let mut storage = world.open();
        let receive = SymmetricKey::generate();
        if enroll_first {
            storage.set_receive_key(receive.clone()).unwrap();
        }
        for kind in [
            NoticeStateKind::Sender,
            NoticeStateKind::Receiver,
            NoticeStateKind::Publisher,
            NoticeStateKind::Pending,
        ] {
            storage
                .notices()
                .save(&world.contact, kind, &DEVICE_A, MARKER)
                .unwrap();
        }
        if !enroll_first {
            storage.set_receive_key(receive.clone()).unwrap();
        }
        let disk = rusqlite::Connection::open(world.dir.path().join("vauchi.db")).unwrap();
        let mut info = b"vauchi-notice-receive-key-v1:".to_vec();
        info.extend_from_slice(world.contact.as_bytes());
        let attack_key = SymmetricKey::from_bytes(*vauchi_core::crypto::HKDF::derive_key(
            None,
            receive.as_bytes(),
            &info,
        ));
        for (code, kind) in [
            NoticeStateKind::Sender,
            NoticeStateKind::Receiver,
            NoticeStateKind::Publisher,
            NoticeStateKind::Pending,
        ]
        .into_iter()
        .enumerate()
        {
            let encrypted: Vec<u8> = disk
                .query_row(
                    "SELECT state_encrypted FROM notice_states WHERE contact_id = ?1 AND kind = ?2",
                    rusqlite::params![world.contact, code + 1],
                    |row| row.get(0),
                )
                .unwrap();
            let result = vauchi_core::crypto::decrypt(&attack_key, &encrypted);
            if matches!(kind, NoticeStateKind::Receiver | NoticeStateKind::Pending) {
                assert_eq!(result.unwrap(), MARKER);
            } else {
                assert!(matches!(
                    result,
                    Err(vauchi_core::crypto::encryption::EncryptionError::DecryptionFailed)
                ));
            }
        }
    }
}

// Gate 16 (Claude; checked: storage runs WAL with synchronous=NORMAL): a
// save a power loss undoes after its notices were uploaded would seal new
// plaintexts under used keys (ADR-019 amendment 2026-11-24), so the notice
// save commits at FULL, and other writes stay at NORMAL.
// @internal
#[test]
fn a_notice_save_commits_at_full_sync_and_other_writes_stay_normal() {
    let world = World::new();
    let storage = world.open();
    let observer = rusqlite::Connection::open(world.dir.path().join("vauchi.db")).unwrap();
    observer
        .execute_batch(
            "CREATE TABLE observed_sync (written TEXT, level INTEGER);
             CREATE TRIGGER notice_sync AFTER INSERT ON notice_states BEGIN
                 INSERT INTO observed_sync SELECT 'notice', synchronous FROM pragma_synchronous;
             END;
             CREATE TRIGGER contact_sync AFTER INSERT ON contacts BEGIN
                 INSERT INTO observed_sync SELECT 'contact', synchronous FROM pragma_synchronous;
             END;",
        )
        .unwrap();

    storage
        .notices()
        .save(
            &world.contact,
            NoticeStateKind::Sender,
            &DEVICE_A,
            &state(1),
        )
        .unwrap();
    let another = Contact::from_exchange(
        *Identity::create("Carol", 0).signing_public_key(),
        ContactCard::new("Carol"),
        SymmetricKey::generate(),
        0,
    );
    storage.contacts().save_contact(&another).unwrap();

    let observed: Vec<(String, i64)> = observer
        .prepare("SELECT written, level FROM observed_sync ORDER BY rowid")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(
        observed,
        vec![("notice".to_string(), 2), ("contact".to_string(), 1)]
    );
}
