// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Feature: sync_updates.feature — a build cannot select the retired carrier.

use vauchi_core::api::{Vauchi, VauchiConfig, VauchiSyncOutcome};
use vauchi_core::crypto::SymmetricKey;

fn profile() -> (Vauchi, tempfile::TempDir) {
    let directory = tempfile::tempdir().unwrap();
    let config = VauchiConfig::with_storage_path(directory.path().join("profile.db"))
        .with_storage_key(SymmetricKey::generate());
    (Vauchi::new(config).unwrap(), directory)
}

// @internal
#[test]
fn a_build_without_an_identity_still_returns_no_identity() {
    let (mut profile, _directory) = profile();
    assert!(matches!(
        profile.sync().unwrap(),
        VauchiSyncOutcome::NoIdentity
    ));
}

#[cfg(not(feature = "cohort"))]
// @internal
#[test]
fn a_build_without_cohort_support_refuses_sync_explicitly() {
    let (mut profile, _directory) = profile();
    profile.create_identity("No legacy fallback").unwrap();
    let outcome = profile.sync();
    assert!(
        matches!(
            &outcome,
            Err(vauchi_core::api::VauchiError::InvalidState(message))
                if message == "cohort sync is unavailable in this build"
        ),
        "{outcome:?}"
    );
}

#[cfg(feature = "cohort")]
// @internal
#[test]
fn a_cohort_build_without_a_gateway_key_still_returns_not_connected() {
    let (mut profile, _directory) = profile();
    profile.create_identity("Cohort enabled").unwrap();
    assert!(matches!(
        profile.sync().unwrap(),
        VauchiSyncOutcome::NotConnected
    ));
}
