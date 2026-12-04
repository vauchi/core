// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A full backup is snapshot version 8 and a guardian backup version 9:
//! both carry the device number in its 16-byte field, written in their JSON
//! as 32 lower-case hex digits (vauchi/private#1500).

use vauchi_core::Vauchi;
use vauchi_core::backup::{FullBackupIdentityData, GuardianBackupMetadata, export_guardian_backup};
use vauchi_core::crypto::SymmetricKey;
use vauchi_core::identity::DeviceNumber;

use crate::device_number_format_pins_tests::opened_snapshot_json;

const PASSWORD: &str = "correct horse battery staple";

// @internal
#[test]
fn a_full_backup_leads_with_version_8_and_writes_the_number_in_hex() {
    let mut vauchi = Vauchi::in_memory().unwrap();
    vauchi.create_identity("Alice").unwrap();

    let backup = hex::decode(vauchi.export_full_backup(PASSWORD).unwrap()).unwrap();

    assert_eq!(backup[0], 8);
    let json = opened_snapshot_json(&backup);
    assert!(
        json.contains(r#""device_number":"00000000000000000000000000000000""#),
        "{json}"
    );
}

// @internal
#[test]
fn a_guardian_backup_leads_with_version_9() {
    let identity = FullBackupIdentityData {
        display_name: "Alice".into(),
        master_seed: [0x5e; 32],
        device_number: DeviceNumber::first_device(),
        device_name: "Phone".into(),
    };
    let key = SymmetricKey::from_bytes([7; 32]);
    let metadata = GuardianBackupMetadata::new(2, 4, [0x24; 16]).unwrap();

    let backup = export_guardian_backup(&identity, &[], None, &[], &key, metadata, 1).unwrap();

    assert_eq!(backup[0], 9);
}
