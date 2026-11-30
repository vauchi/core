// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Every fingerprint and screenshot-attack assertion the Gherkin steps lean on fails when the behaviour it names is missing
//! (CC-27): each test breaks the one property an assertion names and expects
//! that assertion's own message.

mod common;

use common::assert_refuses_with;
use vauchi_core::exchange::MockProximityVerifier;
use vauchi_core_testkit::scenarios::contact_fingerprint::ContactFingerprint;
use vauchi_core_testkit::scenarios::screenshot_attack::ScreenshotAttack;

// @internal
#[test]
fn a_fingerprint_for_bob_satisfies_the_fingerprint_assertions() {
    let mut fingerprint = ContactFingerprint::bob_in_alices_contacts();
    fingerprint.view_bobs_security_details();

    fingerprint.assert_fingerprint_shown_in_groups_of_four();
    fingerprint.assert_matches_what_bobs_device_shows();
    fingerprint.mark_bob_verified();
    fingerprint.assert_bob_marked_verified();
}

// @internal
#[test]
fn a_key_that_is_not_bobs_does_not_match_what_bobs_device_shows() {
    let mut impostor = ContactFingerprint::alice_holds_an_impostors_key();
    impostor.view_bobs_security_details();

    assert_refuses_with(
        || impostor.assert_matches_what_bobs_device_shows(),
        "is not the one Bob's device shows",
    );
}

// @internal
#[test]
fn details_nobody_opened_and_marks_nobody_made_are_refused() {
    let unopened = ContactFingerprint::bob_in_alices_contacts();
    assert_refuses_with(
        || unopened.assert_fingerprint_shown_in_groups_of_four(),
        "Alice has not opened Bob's security details",
    );
    assert_refuses_with(
        || unopened.assert_bob_marked_verified(),
        "Bob is not marked verified",
    );

    unopened.mark_bob_verified();
    assert_refuses_with(
        || unopened.mark_bob_verified(),
        "Bob was verified before Alice marked him",
    );
}

fn scanned() -> ScreenshotAttack {
    let mut attack = ScreenshotAttack::alices_code_is_screenshotted();
    attack.scan_it_from_afar();
    attack
}

// @internal
#[test]
fn a_screenshot_scanned_from_afar_satisfies_the_attack_assertions() {
    let mut attack = scanned();

    attack.assert_audio_proximity_check_failed();
    attack.assert_exchange_blocked();
    attack.assert_contact_not_shared();
}

// @internal
#[test]
fn a_scanner_the_audio_check_passes_is_refused() {
    let mut attack = ScreenshotAttack::alices_code_is_screenshotted();
    attack.scan_it_with(MockProximityVerifier::success());

    assert_refuses_with(|| attack.assert_audio_proximity_check_failed(), "not Low");
}

// @internal
#[test]
fn an_exchange_that_goes_ahead_after_alice_scans_back_is_not_blocked() {
    let mut attack = scanned();
    attack.alice_scans_back();

    assert_refuses_with(
        || attack.assert_exchange_blocked(),
        "key agreement went ahead for someone Alice never scanned",
    );
}

// @internal
#[test]
fn a_completed_exchange_shares_the_contact() {
    let mut attack = scanned();
    attack.alice_scans_back_and_the_exchange_completes();

    assert_refuses_with(
        || attack.assert_contact_not_shared(),
        "the attacker holds a contact",
    );
}
