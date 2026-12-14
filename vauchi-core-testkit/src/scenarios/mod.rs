// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Scenario phases shared by integration tests and executable Gherkin steps.

pub mod ble_payload;
pub mod card_fields;
pub mod contact_actions;
pub mod contact_fingerprint;
pub mod contacts_management;
pub mod crypto_choices;
pub mod duress;
pub mod duress_mode;
pub mod emergency_shred;
pub mod emergency_wipe;
pub mod full_backup;
pub mod guardian_backup;
pub mod identity_backup;
pub mod identity_restore;
pub mod offline_backup;
pub mod own_card;
pub mod presentation;
pub mod restored_install;
pub mod secure_channel;
pub mod security_log;
pub mod stored_card;
pub mod unverified_relay;
pub mod visibility_labels;
