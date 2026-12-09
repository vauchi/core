// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Under duress the foreground holds no real secret (ADR-080). These are the
//! acceptance tests for ADR-080 step 3: the duress foreground is the mask
//! profile's engine, and neither the real seed, contacts nor emergency
//! config are reachable from it (vauchi/private#1117).

use vauchi_core::{AuthMode, Vauchi};

use vauchi_core_testkit::scenarios::duress::{
    APP_PIN, DuressSession, configured_profile, duress_session, unlock,
};

const BACKUP_PASSWORD: &str = "correct-horse-battery-staple-mask-9";
const REAL_ALERT: &str = "REAL-DISTRESS-MARKER";

fn restore_full(backup: &str) -> Vauchi {
    let mut restored = Vauchi::in_memory().expect("fresh install");
    restored
        .import_full_backup(backup, BACKUP_PASSWORD)
        .expect("a duress backup restores");
    restored
}

/// A duress session over a real profile whose one contact is a guardian.
fn duress_session_over_a_real_guardian() -> DuressSession {
    let mut session = configured_profile();
    designate(&session.vauchi, &session.real_contact_id);
    unlock(&mut session.vauchi);
    session
}

/// Only a contact verified in person can be a guardian.
fn designate(vauchi: &Vauchi, contact_id: &str) {
    vauchi
        .verify_contact_fingerprint(contact_id)
        .expect("verified in person");
    assert!(
        vauchi
            .toggle_recovery_trust(contact_id)
            .expect("the contact becomes a guardian")
    );
}

fn guardian_ids(vauchi: &Vauchi) -> Vec<String> {
    vauchi
        .list_contacts()
        .expect("contacts")
        .iter()
        .filter(|c| c.is_recovery_trusted())
        .map(|c| c.id().to_string())
        .collect()
}

// The guardian screens read these three (vauchi/private#1550): the
// contact's flag, the readiness count and the groups.
// @scenario: duress_mode :: Cannot access real contacts from duress mode
#[test]
fn the_real_guardians_are_not_readable_under_duress() {
    let session = duress_session_over_a_real_guardian();

    assert_eq!(guardian_ids(&session.vauchi), Vec::<String>::new());
    assert_eq!(
        session
            .vauchi
            .get_recovery_readiness()
            .expect("readiness")
            .trusted_count,
        0
    );
    assert_eq!(session.vauchi.guardian_groups().expect("groups"), vec![]);
}

// @scenario: duress_mode :: Decoy profile functions normally
#[test]
fn a_guardian_designated_under_duress_leaves_the_real_guardians_as_they_were() {
    let mut session = duress_session_over_a_real_guardian();
    let decoy_id = session.vauchi.list_contacts().expect("contacts")[0]
        .id()
        .to_string();

    designate(&session.vauchi, &decoy_id);
    assert_eq!(guardian_ids(&session.vauchi), vec![decoy_id]);

    assert_eq!(
        session.vauchi.authenticate(APP_PIN).expect("unlock"),
        AuthMode::Normal
    );
    assert_eq!(
        guardian_ids(&session.vauchi),
        vec![session.real_contact_id.clone()]
    );
}

// @scenario: duress_mode :: Cannot access real contacts from duress mode
#[test]
fn a_full_backup_made_under_duress_restores_the_decoys_not_the_real_identity() {
    let session = duress_session();

    let backup = session
        .vauchi
        .export_full_backup(BACKUP_PASSWORD)
        .expect("a duress export looks like it works");
    let restored = restore_full(&backup);

    assert_ne!(restored.public_id().expect("id"), session.real_public_id);
    assert!(
        restored
            .get_contact(&session.real_contact_id)
            .expect("lookup")
            .is_none()
    );
    let names: Vec<String> = restored
        .list_contacts()
        .expect("contacts")
        .iter()
        .map(|c| c.display_name().to_string())
        .collect();
    assert_eq!(names, vec!["Decoy Dana".to_string()]);
}

// @scenario: duress_mode :: Real keys never loaded in duress mode
#[test]
fn an_identity_backup_made_under_duress_does_not_hold_the_real_seed() {
    let session = duress_session();

    let backup = session
        .vauchi
        .export_backup(BACKUP_PASSWORD)
        .expect("a duress export looks like it works");
    let mut restored = Vauchi::in_memory().expect("fresh install");
    restored
        .import_backup(&backup, BACKUP_PASSWORD)
        .expect("a duress backup restores");

    assert_ne!(restored.public_id().expect("id"), session.real_public_id);
}

// @scenario: duress_mode :: Settings reflect decoy state
// @scenario: duress_mode :: Real database cryptographically inaccessible in duress mode
#[test]
fn the_real_emergency_message_is_not_readable_under_duress() {
    let session = duress_session();

    let config = session.vauchi.load_emergency_config().expect("load");

    assert!(config.is_none_or(|c| c.message != REAL_ALERT));
}

// @scenario: duress_mode :: Decoy profile functions normally
#[test]
fn a_contact_listed_under_duress_can_be_archived() {
    let session = duress_session();
    let listed = session.vauchi.list_contacts().expect("contacts");
    let decoy_id = listed[0].id().to_string();

    session
        .vauchi
        .archive_contact(&decoy_id)
        .expect("archiving a listed contact works");

    assert!(
        session
            .vauchi
            .list_contacts()
            .expect("contacts")
            .iter()
            .all(|c| c.id() != decoy_id)
    );
}
