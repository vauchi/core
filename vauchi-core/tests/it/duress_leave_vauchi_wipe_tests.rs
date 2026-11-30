// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Leave Vauchi with the wipe choice (#916) and duress, in both
//! directions (ADR-080; vauchi/private#1117 goal 4):
//!
//! - Left on the tablet, it wipes a phone in duress: the coercer sees the
//!   app wipe itself, and no profile survives on the phone.
//! - Left on a phone in duress, it tells no other device to wipe: a duress
//!   wipe is of the current device only (owner, 2026-11-29).

#![cfg(all(feature = "network-http", feature = "testing"))]

use crate::common::relay_installs::{Install, Relays, sync};
use crate::common::signed_gateway::NOW;
use vauchi_core::api::sync::DeviceSyncOrchestrator;
use vauchi_core::api::{AuthMode, DeletionChoice, Vauchi};
use vauchi_core::exchange::{DeviceLinkQR, DeviceLinkResponder, ProximityProof};
use vauchi_core_testkit::scenarios::duress_mode::worker as duress_worker;

const APP_PIN: &str = "real-pin-2468";
const DURESS_PIN: &str = "135791";

const LEAVE_AND_WIPE: DeletionChoice = DeletionChoice {
    erase_guardian_set: false,
    wipe_other_devices: true,
};

/// Links a fresh install to `phone`'s identity the way the app does: the
/// phone confirms the link and saves the new registry
/// (`device_link_machine.rs`), the tablet adopts the response.
fn link_tablet(phone: &Vauchi, tablet: &mut Vauchi) {
    let initiator = phone.device_link_initiator().unwrap();
    let qr = DeviceLinkQR::from_data_string(&initiator.qr().to_data_string()).unwrap();
    let mut responder = DeviceLinkResponder::from_qr(qr, "Tablet".into(), NOW).unwrap();
    let encrypted_request = responder.create_request(NOW).unwrap();
    let (confirmation, request) = initiator.prepare_confirmation(&encrypted_request).unwrap();
    let proof = ProximityProof::manual_confirmation(
        initiator.qr().link_key(),
        &confirmation.confirmation_code,
        NOW,
    );
    let (encrypted_response, registry, _tablet_info) =
        initiator.confirm_link(&request, &proof, NOW).unwrap();
    DeviceSyncOrchestrator::persist_device_registry_change(
        phone.storage(),
        phone.identity().unwrap(),
        &registry,
        NOW,
    )
    .unwrap();
    let response = responder.process_response(&encrypted_response).unwrap();
    tablet
        .adopt_device_link_response(&response, "Tablet".into())
        .unwrap();
}

/// Alice's phone and tablet on file-backed installs, linked; the phone has
/// an app password and a duress PIN.
struct Alice {
    relays: Relays,
    phone_install: Install,
    phone: Vauchi,
    _tablet_install: Install,
    tablet: Vauchi,
}

impl Alice {
    /// Whether the tablet was told it was wiped, and whether it still holds
    /// the identity.
    fn tablet(&self) -> (bool, bool) {
        (
            self.tablet.was_wiped_by_another_device(),
            self.tablet.has_identity(),
        )
    }
}

fn alice_with_the_phone_unlocked(credential: &str, expected_mode: AuthMode) -> Alice {
    let relays = Relays::start();
    let phone_install = Install::new();
    let mut phone = phone_install.open(&relays);
    phone.create_identity("Alice").unwrap();
    let tablet_install = Install::new();
    let mut tablet = tablet_install.open(&relays);
    link_tablet(&phone, &mut tablet);
    phone.setup_app_password(APP_PIN).unwrap();
    phone
        .setup_duress_pin_with_biometric_unlock(DURESS_PIN)
        .unwrap();
    assert_eq!(phone.authenticate(credential).unwrap(), expected_mode);
    Alice {
        relays,
        phone_install,
        phone,
        _tablet_install: tablet_install,
        tablet,
    }
}

/// What a wipe from the tablet left on Alice's phone, unlocked with
/// `credential`: whether the app was told to return to setup, whether the
/// foreground still holds an identity, whether the profile directory is
/// still on disk, and whether the install holds an identity once opened
/// again.
#[derive(Debug, PartialEq)]
struct AfterAWipeFromTheTablet {
    app_told_it_was_wiped: bool,
    foreground_holds_an_identity: bool,
    profile_directory_on_disk: bool,
    reopened_install_holds_an_identity: bool,
}

impl AfterAWipeFromTheTablet {
    fn nothing_left() -> Self {
        AfterAWipeFromTheTablet {
            app_told_it_was_wiped: true,
            foreground_holds_an_identity: false,
            profile_directory_on_disk: false,
            reopened_install_holds_an_identity: false,
        }
    }
}

fn wiped_from_the_tablet(credential: &str, expected_mode: AuthMode) -> AfterAWipeFromTheTablet {
    let Alice {
        relays,
        phone_install,
        mut phone,
        mut tablet,
        ..
    } = alice_with_the_phone_unlocked(credential, expected_mode);

    tablet.schedule_identity_deletion(LEAVE_AND_WIPE).unwrap();
    assert!(tablet.tell_other_devices_to_wipe().unwrap());
    sync(&mut phone);

    let app_told_it_was_wiped = phone.was_wiped_by_another_device();
    let foreground_holds_an_identity = phone.has_identity();
    drop(phone);
    // Read before the reopen, which creates the directory again.
    let profile_directory_on_disk = phone_install.dir.path().exists();
    AfterAWipeFromTheTablet {
        app_told_it_was_wiped,
        foreground_holds_an_identity,
        profile_directory_on_disk,
        reopened_install_holds_an_identity: phone_install.open(&relays).has_identity(),
    }
}

// @internal
#[test]
fn a_wipe_from_the_tablet_after_a_normal_unlock_leaves_nothing() {
    let after = wiped_from_the_tablet(APP_PIN, AuthMode::Normal);

    assert_eq!(after, AfterAWipeFromTheTablet::nothing_left());
}

// @scenario: duress_mode :: Leaving Vauchi on another device with the wipe choice wipes a phone in duress
#[test]
fn a_wipe_from_the_tablet_under_duress_leaves_no_profile_and_tells_the_app() {
    let after = duress_worker::leave_vauchi_on_the_tablet_and_wipe(
        duress_worker::phone_in_duress_with_a_linked_tablet(),
    );

    duress_worker::assert_the_real_profile_in_the_background_applied_the_wipe(&after);
    duress_worker::assert_every_profile_on_the_device_was_destroyed(&after);
}

/// Alice after her phone, unlocked with `credential`, left Vauchi with the
/// wipe choice and the tablet synced once.
fn the_phone_left(credential: &str, expected_mode: AuthMode) -> Alice {
    let mut alice = alice_with_the_phone_unlocked(credential, expected_mode);

    alice
        .phone
        .schedule_identity_deletion(LEAVE_AND_WIPE)
        .unwrap();
    alice.phone.tell_other_devices_to_wipe().unwrap();
    sync(&mut alice.tablet);
    alice
}

// @internal
#[test]
fn leaving_with_the_wipe_choice_after_a_normal_unlock_wipes_the_tablet() {
    assert_eq!(
        the_phone_left(APP_PIN, AuthMode::Normal).tablet(),
        (true, false)
    );
}

// @internal
#[test]
fn leaving_with_the_wipe_choice_under_duress_leaves_the_tablet_untouched() {
    assert_eq!(
        the_phone_left(DURESS_PIN, AuthMode::Duress).tablet(),
        (false, true)
    );
}

// @internal
#[test]
fn no_later_sync_of_the_phone_delivers_a_wipe_it_asked_for_under_duress() {
    let mut alice = the_phone_left(DURESS_PIN, AuthMode::Duress);

    sync(&mut alice.phone);
    sync(&mut alice.tablet);
    let after_the_duress_sync = alice.tablet();
    assert_eq!(alice.phone.authenticate(APP_PIN).unwrap(), AuthMode::Normal);
    sync(&mut alice.phone);
    sync(&mut alice.tablet);

    assert_eq!(
        (after_the_duress_sync, alice.tablet()),
        ((false, true), (false, true))
    );
}
