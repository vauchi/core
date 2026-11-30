// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Shared bodies for the Duress Mode scenarios (vauchi/private#1448): each
//! one is called by its Gherkin step and by the annotated proof test.

pub mod decoys;
pub mod session;
pub mod setup;

use vauchi_core::Vauchi;

pub use super::duress::{APP_PIN, DURESS_PIN};

/// What a duress scenario carries from one step to the next beyond the
/// profile in the world.
#[derive(Default)]
pub struct DuressNotes {
    pub device_has_biometrics: Option<bool>,
    pub app_password: Option<String>,
    pub seen_text: Vec<String>,
    pub pins_tried: Vec<PinTried>,
    pub weak_app_password: Option<String>,
}

pub struct PinTried {
    pub pin: String,
    pub why: &'static str,
    pub refusal: Option<String>,
}

pub fn is_duress_enabled(vauchi: &Vauchi) -> bool {
    vauchi.is_duress_enabled().expect("duress state loads")
}
