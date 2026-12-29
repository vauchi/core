// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Backup import size limits sit exactly where documented, and backup
//! debug output never carries identity secrets or contact data
//! (vauchi/private#522).

use vauchi_core::identity::DeviceNumber;

// @claim: S13
// Debug output can reach logs and crash reports.
// @internal
#[test]
fn backup_debug_output_carries_no_secrets_or_contact_data() {
    use vauchi_core::backup::full_backup::{
        BackupSections, FullBackupEnvelope, IdentitySection, LabelSection,
    };

    let label = LabelSection {
        label_id: "label-id-secret".into(),
        name: "label-name-secret".into(),
        contacts: vec!["label-member-secret".into()],
        visible_fields: vec!["label-field-secret".into()],
    };
    let envelope = FullBackupEnvelope {
        version: 3,
        created_at: 1_700_000_000,
        sections: BackupSections {
            identity: IdentitySection {
                display_name: "Alice".into(),
                master_seed_b64: "seed-secret".into(),
                device_number: DeviceNumber::from_u32(4).into(),
                device_name: "Phone".into(),
            },
            contacts: vec![serde_json::json!({"name": "contact-secret"})],
            own_card: None,
            labels: vec![],
        },
    };

    let envelope_text = format!("{envelope:?}");
    let label_text = format!("{label:?}");

    for expected in [
        "version: 3",
        "created_at: 1700000000",
        "Alice",
        "device_number: DeviceNumberField([REDACTED])",
    ] {
        assert!(
            envelope_text.contains(expected),
            "{expected} in {envelope_text}"
        );
    }
    // The number and the seed give the device's exchange key
    // (vauchi/private#1500).
    assert!(
        !envelope_text.contains("04000000000000000000000000000000"),
        "{envelope_text}"
    );
    assert!(label_text.contains("[REDACTED]"), "{label_text}");
    for text in [&envelope_text, &label_text] {
        assert!(!text.contains("secret"), "{text}");
    }
}
