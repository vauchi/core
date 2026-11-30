// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Shared bodies for the Duress Mode scenarios (vauchi/private#1448): each
//! one is called by its Gherkin step and by the annotated proof test.

pub mod at_rest;
pub mod backup;
pub mod conceal;
pub mod cover;
pub mod decoy_use;
pub mod decoys;
pub mod edits;
pub mod keys;
pub mod session;
pub mod setup;
pub mod worker;

use vauchi_core::Vauchi;

pub use super::duress::{APP_PIN, DURESS_PIN};

/// What a duress scenario carries from one step to the next beyond the
/// profile in the world.
#[derive(Default)]
pub struct DuressNotes {
    pub device_has_biometrics: Option<bool>,
    pub app_password: Option<String>,
    pub seen_text: Vec<String>,
    pub real_footprint: Option<edits::Footprint>,
    pub setup_read: Option<conceal::SetupAsRead>,
    pub pins_tried: Vec<PinTried>,
    pub landing_screen: Option<String>,
    pub installs: Option<Box<at_rest::TwoInstalls>>,
    pub sent: Option<worker::SentByTheSameEdit>,
    pub journaled: Option<cover::JournaledAfterTheSameEdits>,
    pub update: Option<Box<worker::UpdateUnderDuress>>,
    pub phone: Option<Box<worker::PhoneInDuress>>,
    pub backup: Option<Box<backup::BackupMade>>,
    pub after_wipe: Option<worker::AfterAWipeFromTheTablet>,
    pub real_public_id: Option<String>,
    pub duress_behind_biometrics: bool,
}

pub struct PinTried {
    pub pin: String,
    pub why: &'static str,
    pub refusal: Option<String>,
}

pub fn is_duress_enabled(vauchi: &Vauchi) -> bool {
    vauchi.is_duress_enabled().expect("duress state loads")
}
