// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Common Test Utilities
//!
//! The shared arrange helpers live in `vauchi-core-testkit` (its crate docs
//! hold the idiom-to-helper table); they are re-exported here so every
//! `common::` path in this test crate stays as it was (vauchi/private#1230).

#[allow(unused_imports)]
pub use vauchi_core_testkit::{
    card_update, checked_locales_dir, cohort_relay, device_sync, field_validation_helpers,
    fixtures, helpers, keychain, linked_peer, locales_dir, lost_phone, meeting, mock_relay,
    per_device, qr_sessions, recovered_phone, relay_installs, request_limit, signed_gateway,
    strategies, two_recipient, verifiers,
};

pub mod annotated_profile;
pub mod avatars;
#[cfg(feature = "notice-core")]
pub mod cohort_pair;
#[cfg(feature = "notice-core")]
pub mod cohort_peer;
pub mod direct_engine;
#[cfg(feature = "notice-core")]
pub mod link_payload;
pub mod notice_pair;
pub mod own_devices;
pub mod picture_fleet;
pub mod ratcheted_pair;
