// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Auth-session token invariants across mode transitions, seal/unseal,
//! emergency wipe, and instance replacement (vauchi/private#1538, ADR-080).

use vauchi_core::api::{AuthMode, Vauchi, VauchiConfig};
use vauchi_core::crypto::SymmetricKey;

const APP_PIN: &str = "real-pin-2468";
const DURESS_PIN: &str = "135791";

fn guarded_vauchi() -> (Vauchi, tempfile::TempDir) {
    let dir = tempfile::tempdir().expect("tempdir");
    let config = VauchiConfig::with_profile_directory(dir.path().to_path_buf())
        .with_storage_key(SymmetricKey::generate());
    let mut vauchi = Vauchi::new(config).expect("vauchi");
    vauchi.create_identity("Alice").expect("identity");
    vauchi.setup_app_password(APP_PIN).expect("app pin");
    vauchi
        .setup_duress_pin_with_biometric_unlock(DURESS_PIN)
        .expect("duress pin");
    assert_eq!(
        vauchi.authenticate(APP_PIN).expect("normal unlock"),
        AuthMode::Normal
    );
    (vauchi, dir)
}

// @internal
#[test]
fn normal_duress_normal_produces_strictly_distinct_auth_sessions() {
    let (mut vauchi, _dir) = guarded_vauchi();
    let first_normal = vauchi.auth_session();
    assert_eq!(first_normal.mode(), AuthMode::Normal);

    assert_eq!(
        vauchi.authenticate(DURESS_PIN).expect("duress unlock"),
        AuthMode::Duress
    );
    let duress = vauchi.auth_session();
    assert_eq!(duress.mode(), AuthMode::Duress);
    assert_ne!(duress, first_normal);

    assert_eq!(
        vauchi.authenticate(APP_PIN).expect("second normal unlock"),
        AuthMode::Normal
    );
    let second_normal = vauchi.auth_session();
    assert_eq!(second_normal.mode(), AuthMode::Normal);
    assert_ne!(
        second_normal, first_normal,
        "returning to Normal after Duress must never reproduce the pre-duress AuthSession"
    );
    assert_ne!(second_normal, duress);
}

// @internal
#[test]
fn seal_and_unlock_produces_distinct_auth_sessions_and_failed_unlock_stays_sealed() {
    let (mut vauchi, _dir) = guarded_vauchi();
    let before_seal = vauchi.auth_session();

    vauchi.seal().expect("seal");
    let while_sealed = vauchi.auth_session();
    assert_eq!(while_sealed.mode(), AuthMode::Unauthenticated);
    assert_ne!(while_sealed, before_seal);

    // A wrong password while sealed leaves the stand-in unchanged.
    assert!(vauchi.authenticate("wrong-pin").is_err());
    assert_eq!(vauchi.auth_session(), while_sealed);

    // Unlocking back to Normal produces a brand-new session token.
    assert_eq!(
        vauchi.authenticate(APP_PIN).expect("unlock after seal"),
        AuthMode::Normal
    );
    let after_unlock = vauchi.auth_session();
    assert_eq!(after_unlock.mode(), AuthMode::Normal);
    assert_ne!(after_unlock, before_seal);
    assert_ne!(after_unlock, while_sealed);
}

// @internal
#[test]
fn confirm_session_password_does_not_invalidate_the_active_auth_session() {
    let (vauchi, _dir) = guarded_vauchi();
    let before = vauchi.auth_session();

    assert!(vauchi.confirm_session_password(APP_PIN).expect("confirm"));
    assert_eq!(
        vauchi.auth_session(),
        before,
        "in-session PIN re-confirmation must not rotate AuthSession"
    );
}

// @internal
#[test]
fn failed_unlock_from_duress_never_collides_with_prior_sessions() {
    let (mut vauchi, _dir) = guarded_vauchi();
    let first_normal = vauchi.auth_session();

    assert_eq!(
        vauchi.authenticate(DURESS_PIN).expect("duress"),
        AuthMode::Duress
    );
    let duress = vauchi.auth_session();

    assert!(vauchi.authenticate("wrong-pin").is_err());
    let after_failed = vauchi.auth_session();
    assert_ne!(after_failed, first_normal);
    assert_ne!(after_failed, duress);
}

// @internal
#[test]
fn emergency_wipe_and_instance_replacement_invalidate_auth_session() {
    let (mut vauchi, _dir) = guarded_vauchi();
    let before_wipe = vauchi.auth_session();

    vauchi.perform_emergency_wipe(true).expect("wipe");
    let after_wipe = vauchi.auth_session();
    assert_eq!(after_wipe.mode(), AuthMode::Unauthenticated);
    assert_ne!(after_wipe, before_wipe);

    let (replacement, _dir2) = guarded_vauchi();
    assert_ne!(
        replacement.auth_session(),
        before_wipe,
        "a freshly constructed Vauchi instance must carry a distinct AuthSession"
    );
}

// @internal
#[test]
fn in_memory_and_unauthenticated_emergency_wipes_rotate_auth_session() {
    // Review F2: in-memory wipe must rotate AuthSession.
    let mut mem = Vauchi::in_memory().expect("in-memory vauchi");
    mem.create_identity("Alice").expect("identity");
    let mem_before = mem.auth_session();
    assert_eq!(mem_before.mode(), AuthMode::Unauthenticated);
    mem.perform_emergency_wipe(true).expect("in-memory wipe");
    assert_ne!(
        mem.auth_session(),
        mem_before,
        "in-memory wipe starting in Unauthenticated mode must still rotate AuthSession"
    );

    // RT-F6: file-backed wipe starting in Unauthenticated mode must rotate
    // generation (not pass merely because mode changed from Normal).
    let dir = tempfile::tempdir().expect("tempdir");
    let config = VauchiConfig::with_profile_directory(dir.path().to_path_buf())
        .with_storage_key(SymmetricKey::generate());
    let mut file_vauchi = Vauchi::new(config).expect("file vauchi");
    file_vauchi.create_identity("Alice").expect("identity");
    let file_before = file_vauchi.auth_session();
    assert_eq!(file_before.mode(), AuthMode::Unauthenticated);
    file_vauchi.perform_emergency_wipe(true).expect("file wipe");
    assert_ne!(
        file_vauchi.auth_session(),
        file_before,
        "file-backed wipe starting in Unauthenticated mode must rotate AuthSession generation"
    );
}
