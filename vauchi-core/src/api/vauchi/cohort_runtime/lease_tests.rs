// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Unsupported persisted grants must not be interpreted as fresh capabilities.

use super::*;
use crate::api::VauchiError;

// @internal
#[test]
fn old_or_missing_scope_grants_are_refused_instead_of_reinterpreted() {
    let lease = Lease {
        format: 4,
        generation: [1; 32],
        identity_public: [9; 32],
        device: [2; 32],
        cohort: 1,
        created_at: 86_400,
        unlocked_at: 86_460,
        cursors: Cursors::default(),
        pairs: Vec::new(),
        own_peer_signing_keys: Vec::new(),
        scope: [3; 32],
    };
    let original = lease.encode().unwrap();
    for (format, omit_scope) in [(1, false), (2, false), (3, false), (3, true), (4, true)] {
        let mut wire: serde_json::Value = serde_json::from_slice(&original).unwrap();
        wire["format"] = format.into();
        if omit_scope {
            wire.as_object_mut().unwrap().remove("scope");
        }
        let bytes = serde_json::to_vec(&wire).unwrap();
        assert!(
            matches!(Lease::decode(&bytes, 1), Err(VauchiError::InvalidState(message)) if message == "cohort session state unavailable")
        );
    }
    assert_eq!(
        Lease::decode(&original, 1)
            .unwrap()
            .encode()
            .unwrap()
            .as_slice(),
        original.as_slice()
    );
}
