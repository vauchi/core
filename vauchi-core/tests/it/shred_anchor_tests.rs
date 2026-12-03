// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A shred's verification names the notice rollback anchor
//! (vauchi/private#1492): an anchor left behind would refuse the next
//! profile made on the install, so a shred that leaves it is not all clear.

use vauchi_core::Identity;
use vauchi_core::api::shred::{ShredManager, ShredVerification};
use vauchi_core::crypto::SymmetricKey;
use vauchi_core::notice::rollback_guard::Anchor;
use vauchi_core::storage::{SecureStorage, Storage};

use crate::common::keychain::Keychain;

const ANCHOR: &str = "notice_anchor";

/// A profile with its keys and an anchor in `keys`, shredded; the report's
/// key flag and the verification.
fn shredded(keys: &Keychain) -> (bool, ShredVerification) {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("profile");
    std::fs::create_dir_all(&data_dir).unwrap();
    let storage = Storage::open(data_dir.join("vauchi.db"), SymmetricKey::generate()).unwrap();
    keys.save_key("smk", &[0x42; 32]).unwrap();
    keys.save_key("storage_bootstrap", &[7; 32]).unwrap();
    keys.save_key(ANCHOR, &Anchor::State([5; 16]).to_bytes())
        .unwrap();
    let me = Identity::create("Me", 0);
    let shred = ShredManager::new(&storage, keys, &me, &data_dir);
    let report = shred.panic_shred().unwrap();
    (report.smk_destroyed, shred.verify_shred())
}

// @internal
#[test]
fn a_shred_that_deletes_the_anchor_is_all_clear() {
    let (keys_destroyed, verified) = shredded(&Keychain::new());
    assert_eq!(
        (
            keys_destroyed,
            verified.notice_anchor_absent,
            verified.all_clear
        ),
        (true, true, true)
    );
}

// @internal
#[test]
fn a_shred_that_leaves_the_anchor_is_not_all_clear() {
    let keys = Keychain::new();
    keys.refuse_next_delete_of(ANCHOR);
    let (keys_destroyed, verified) = shredded(&keys);
    assert_eq!(
        (
            keys_destroyed,
            verified.smk_absent,
            verified.notice_anchor_absent,
            verified.all_clear
        ),
        (false, true, false, false)
    );
}
