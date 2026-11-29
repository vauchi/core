// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

use crate::crypto::SymmetricKey;
use crate::storage::Storage;

const OWN_DEVICE: [u8; 32] = [0xA7; 32];

// @internal
#[test]
fn runtime_checkpoint_keeps_exact_prepared_bytes_across_reopen_and_seals_them() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("profile.db");
    let key = SymmetricKey::generate();
    let prepared = b"persisted-slot-bytes-must-not-be-plaintext";
    {
        let storage = Storage::open(&path, key.clone()).unwrap();
        let notices = storage.notices();
        let observed = notices.runtime_snapshot(&OWN_DEVICE).unwrap();
        assert_eq!(observed.state(), None);
        notices.save_runtime_many(&observed, prepared, &[]).unwrap();
    }
    let disk = std::fs::read(&path).unwrap();
    assert!(
        !disk
            .windows(prepared.len())
            .any(|window| window == prepared)
    );
    let reopened = Storage::open(&path, key).unwrap();
    let checkpoint = reopened.notices().runtime_snapshot(&OWN_DEVICE).unwrap();
    assert_eq!(checkpoint.state(), Some(prepared.as_slice()));
}
