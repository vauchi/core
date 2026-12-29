// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Reachability test for `GuardianHealthEngine` (ADR-089, vauchi/private#1664).

use std::collections::HashMap;

use vauchi_app::ui::testing::assert_reachability;
use vauchi_app::ui::{
    GUARDIAN_HELP_RELEASE_ACTION_ID, GUARDIAN_SETUP_ACTION_ID, GUARDIAN_START_RECOVERY_ACTION_ID,
    GuardianHealthEngine, WorkflowEngine,
};
use vauchi_core::recovery::root_delegated_guardians::{
    GuardianHealthSummary, GuardianRecoveryReadiness,
};

// @internal
#[test]
fn guardian_health_screen_is_reachable() {
    let summary = GuardianHealthSummary {
        overall_readiness: GuardianRecoveryReadiness::NotConfigured,
        slots: Vec::new(),
    };
    let engine = GuardianHealthEngine::new(summary, HashMap::new());
    assert_eq!(engine.current_screen().screen_id, "guardian_health");
    assert_reachability(
        &engine,
        &[
            GUARDIAN_SETUP_ACTION_ID,
            GUARDIAN_START_RECOVERY_ACTION_ID,
            GUARDIAN_HELP_RELEASE_ACTION_ID,
        ],
    );
}
