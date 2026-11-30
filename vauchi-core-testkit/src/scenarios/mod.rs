// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Scenario phases shared by integration tests and executable Gherkin steps.

pub mod ble_payload;
pub mod card_fields;
pub mod device_link;
pub mod duress;
pub mod emergency_shred;
pub mod emergency_wipe;
pub mod full_backup;
pub mod guardian_backup;
pub mod identity_backup;
pub mod identity_restore;
pub mod offline_backup;
pub mod presentation;
pub mod restored_install;
