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

use std::time::Duration;

use crate::common::relay_installs::{Install, Relays, sync};
use duress_worker::{APP_PIN, DURESS_PIN, LEAVE_AND_WIPE, link_tablet};
use vauchi_core::api::{AuthMode, Vauchi};
use vauchi_core_testkit::scenarios::duress_mode::worker as duress_worker;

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
    let before = relays.mark();
    assert!(tablet.tell_other_devices_to_wipe().unwrap());
    relays.deliver_since(before);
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
#[ignore = "private#1375: no own-device carrier yet, so other devices are never told; release gate in the cohort retirement map"]
fn a_wipe_from_the_tablet_after_a_normal_unlock_leaves_nothing() {
    let after = wiped_from_the_tablet(APP_PIN, AuthMode::Normal);

    assert_eq!(after, AfterAWipeFromTheTablet::nothing_left());
}

// @scenario: duress_mode :: Leaving Vauchi on another device with the wipe choice wipes a phone in duress
#[test]
#[ignore = "private#1375: no own-device carrier yet, so other devices are never told; release gate in the cohort retirement map"]
fn a_wipe_from_the_tablet_under_duress_leaves_no_profile_and_tells_the_app() {
    let after = duress_worker::leave_vauchi_on_the_tablet_and_wipe(
        duress_worker::phone_in_duress_with_a_linked_tablet(),
    );

    duress_worker::assert_the_real_profile_in_the_background_applied_the_wipe(&after);
    duress_worker::assert_every_profile_on_the_device_was_destroyed(&after);
}

impl Alice {
    /// The phone leaves Vauchi with the wipe choice; the tick it wrote, if
    /// any, is delivered and the tablet syncs once.
    fn leave_on_the_phone(&mut self) {
        self.phone
            .schedule_identity_deletion(LEAVE_AND_WIPE)
            .unwrap();
        let before = self.relays.mark();
        self.phone.tell_other_devices_to_wipe().unwrap();
        // Under duress the leave runs on the mask, which wrote no tick in
        // the private#1486 baseline (2026-12-02); then the minute only passes.
        if self.wrote_since(before) {
            self.relays.deliver_since(before);
        } else {
            self.relays.clock.advance(Duration::from_secs(60));
        }
        sync(&mut self.tablet);
    }

    fn wrote_since(&self, mark: usize) -> bool {
        self.relays
            .outer
            .ohttp_inner_requests()
            .iter()
            .skip(mark)
            .filter_map(|body| serde_json::from_slice::<serde_json::Value>(body).ok())
            .any(|request| request["action"] == "cohort_write")
    }

    /// The phone syncs, its tick is delivered, and the tablet syncs.
    fn sync_the_phone_then_the_tablet(&mut self) {
        let before = self.relays.mark();
        sync(&mut self.phone);
        self.relays.deliver_since(before);
        sync(&mut self.tablet);
    }
}

/// Alice after her phone, unlocked with `credential`, left Vauchi with the
/// wipe choice and the tablet synced once.
fn the_phone_left(credential: &str, expected_mode: AuthMode) -> Alice {
    let mut alice = alice_with_the_phone_unlocked(credential, expected_mode);
    alice.leave_on_the_phone();
    alice
}

// @internal
#[test]
#[ignore = "private#1486: no own-device carrier (sibling carriage) yet, so a linked device is never told; device-link bootstrap gate in the cohort retirement map"]
fn leaving_with_the_wipe_choice_after_a_normal_unlock_wipes_the_tablet() {
    assert_eq!(
        the_phone_left(APP_PIN, AuthMode::Normal).tablet(),
        (true, false)
    );
}

// @internal
#[test]
#[ignore = "private#1486: no own-device carrier (sibling carriage) yet, so a linked device is never told; device-link bootstrap gate in the cohort retirement map"]
fn leaving_with_the_wipe_choice_under_duress_leaves_the_tablet_untouched() {
    let mut alice = the_phone_left(DURESS_PIN, AuthMode::Duress);
    let after_the_duress_leave = alice.tablet();
    // Positive control: in the same world the real profile's own leave
    // reaches the tablet, so the untouched tablet above is not one that
    // nothing can reach.
    assert_eq!(alice.phone.authenticate(APP_PIN).unwrap(), AuthMode::Normal);
    alice.leave_on_the_phone();

    assert_eq!(
        (after_the_duress_leave, alice.tablet()),
        ((false, true), (true, false))
    );
}

// @internal
#[test]
#[ignore = "private#1486: no own-device carrier (sibling carriage) yet, so a linked device is never told; device-link bootstrap gate in the cohort retirement map"]
fn no_later_sync_of_the_phone_delivers_a_wipe_it_asked_for_under_duress() {
    let mut alice = the_phone_left(DURESS_PIN, AuthMode::Duress);

    alice.sync_the_phone_then_the_tablet();
    let after_the_duress_sync = alice.tablet();
    assert_eq!(alice.phone.authenticate(APP_PIN).unwrap(), AuthMode::Normal);
    alice.sync_the_phone_then_the_tablet();
    let after_the_real_sync = alice.tablet();
    // Positive control: the real profile's own leave then reaches the
    // tablet the same way, so no wipe above is not merely no delivery.
    alice.leave_on_the_phone();

    assert_eq!(
        (after_the_duress_sync, after_the_real_sync, alice.tablet()),
        ((false, true), (false, true), (true, false))
    );
}
