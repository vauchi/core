// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Hover refuses before its first frame when this phone cannot start a
//! cohort exchange, and the failure screen says why in words, never by the
//! error's name: the other phone's FAIL frame carries no reason
//! (vauchi/private#1585).

use super::hover_engines::{engine_on_hover_with_profile, own_qr_data};
use super::sibling_not_set_up::alice_with_a_sibling_not_set_up;
use vauchi_app::ui::{AppEngine, Component, WorkflowEngine};
use vauchi_core::api::Vauchi;
use vauchi_core::identity::{DeviceNumber, Identity};

const OWN_DEVICES: &str = "Your card could not be prepared because one of your devices is not fully set up. Open Vauchi on each of your devices, then try again.";
const GENERIC: &str = "Something went wrong during the exchange. Please try again.";

/// The detail line of the failure status, and whether this phone shows a QR.
fn shown(engine: &AppEngine) -> (Option<String>, bool) {
    let detail =
        engine
            .current_screen()
            .components
            .into_iter()
            .find_map(|component| match component {
                Component::StatusIndicator { detail, .. } => detail,
                _ => None,
            });
    (detail, own_qr_data(engine).is_some())
}

// @internal
#[test]
fn a_phone_listing_a_device_not_set_up_is_told_so_before_its_first_frame() {
    let engine = engine_on_hover_with_profile(alice_with_a_sibling_not_set_up());

    assert_eq!(shown(&engine), (Some(OWN_DEVICES.to_owned()), false));
}

// An identity that is set but not stored cannot make a device key, so the
// cohort exchange cannot start; that reason has no sentence of its own.
// @internal
#[test]
fn a_refusal_without_words_of_its_own_shows_the_generic_sentence() {
    let mut vauchi = Vauchi::in_memory().unwrap();
    vauchi
        .set_identity(Identity::from_device_link(
            [7; 32],
            "Alice".into(),
            DeviceNumber::from_u32(0),
            "phone".into(),
            0,
        ))
        .unwrap();

    let engine = engine_on_hover_with_profile(vauchi);

    assert_eq!(shown(&engine), (Some(GENERIC.to_owned()), false));
}
