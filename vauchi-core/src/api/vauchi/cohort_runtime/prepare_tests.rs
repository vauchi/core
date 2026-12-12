// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The tick's choice for one view (vauchi/private#1618): signed, held, or
//! the tick ends.

use super::*;
use crate::api::VauchiError;

// @internal
#[test]
fn a_view_the_measure_refuses_is_held_without_signing() {
    let mut signed = false;
    let held = signed_or_held(false, || {
        signed = true;
        Ok::<_, GroupsError>(())
    });
    assert_eq!((held.ok(), signed), (Some(None), false));
}

// @internal
#[test]
fn a_view_that_fits_and_signs_is_published() {
    assert_eq!(
        signed_or_held(true, || Ok::<_, GroupsError>("body")).ok(),
        Some(Some("body"))
    );
}

/// The measure is the guard, signing is the truth: a view the measure
/// accepts and signing refuses for its size is held like one the measure
/// refuses, not a tick that fails for every contact.
// @internal
#[test]
fn a_view_signing_refuses_for_its_size_is_held() {
    assert_eq!(
        signed_or_held(true, || Err::<(), _>(GroupsError::BodySize)).ok(),
        Some(None)
    );
}

// @internal
#[test]
fn any_other_signing_failure_ends_the_tick() {
    for error in [
        GroupsError::Encoding,
        GroupsError::DuplicateContact,
        GroupsError::InconsistentView,
        GroupsError::Exhausted,
    ] {
        let failed = signed_or_held(true, || Err::<(), _>(error));
        assert!(
            matches!(&failed, Err(VauchiError::InvalidState(reason)) if reason == "cohort session state unavailable"),
            "{error:?}: {failed:?}"
        );
    }
}
