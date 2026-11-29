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

use std::sync::Arc;
use std::time::{Duration, Instant, UNIX_EPOCH};

use crate::common::mock_relay::MockRelay;
use crate::common::signed_gateway::{NOW, SignedGateway};
use vauchi_core::api::sync::DeviceSyncOrchestrator;
use vauchi_core::api::{AuthMode, DeletionChoice, Vauchi, VauchiConfig, VauchiSyncOutcome};
use vauchi_core::clock::FakeClock;
use vauchi_core::crypto::SymmetricKey;
use vauchi_core::exchange::{DeviceLinkQR, DeviceLinkResponder, ProximityProof};
use vauchi_core::network::OhttpClient;
use vauchi_core::rng::OsSecureRng;
use vauchi_core::sleeper::FakeSleeper;
use vauchi_protocol::ohttp_key::window_of;

const APP_PIN: &str = "real-pin-2468";
const DURESS_PIN: &str = "135791";

const LEAVE_AND_WIPE: DeletionChoice = DeletionChoice {
    erase_guardian_set: false,
    wipe_other_devices: true,
};

struct Relays {
    outer: MockRelay,
    application: MockRelay,
    clock: Arc<FakeClock>,
}

impl Relays {
    fn start() -> Self {
        let outer = MockRelay::start();
        let clock = Arc::new(FakeClock::new(UNIX_EPOCH + Duration::from_secs(NOW)));
        outer.enable_ohttp_gateway(&SignedGateway::new(0x71), window_of(NOW));
        outer.enable_gateway_mailboxes(clock.clone(), 4);
        Relays {
            outer,
            application: MockRelay::start(),
            clock,
        }
    }
}

struct Install {
    dir: tempfile::TempDir,
    key: SymmetricKey,
}

impl Install {
    fn new() -> Self {
        Install {
            dir: tempfile::tempdir().unwrap(),
            key: SymmetricKey::generate(),
        }
    }

    fn open(&self, relays: &Relays) -> Vauchi {
        let config = VauchiConfig::with_profile_directory(self.dir.path())
            .with_relay_url(relays.application.url())
            .with_ohttp_relay_url(relays.outer.url())
            .with_storage_key(self.key.clone());
        let mut client =
            Vauchi::new_with(config, relays.clock.clone(), OsSecureRng::shared(), None)
                .unwrap()
                .with_sleeper(Arc::new(FakeSleeper::new()));
        client
            .set_ohttp_key_for_testing(OhttpClient::new(relays.outer.ohttp_key_config()).unwrap());
        client
    }
}

fn sync(client: &mut Vauchi) -> VauchiSyncOutcome {
    client.set_next_sync_allowed(Instant::now());
    let outcome = client.sync().unwrap();
    assert!(
        matches!(&outcome, VauchiSyncOutcome::Ok { errors, .. } if errors.is_empty()),
        "{outcome:?}"
    );
    outcome
}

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

/// Alice's phone, unlocked with `credential`, and her tablet, after the
/// phone left Vauchi with the wipe choice and the tablet synced once.
struct AfterThePhoneLeft {
    relays: Relays,
    phone: Vauchi,
    tablet: Vauchi,
    _installs: (Install, Install),
}

impl AfterThePhoneLeft {
    /// Whether the tablet was told it was wiped, and whether it still holds
    /// the identity.
    fn tablet(&self) -> (bool, bool) {
        (
            self.tablet.was_wiped_by_another_device(),
            self.tablet.has_identity(),
        )
    }
}

fn the_phone_left(credential: &str, expected_mode: AuthMode) -> AfterThePhoneLeft {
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

    phone.schedule_identity_deletion(LEAVE_AND_WIPE).unwrap();
    phone.tell_other_devices_to_wipe().unwrap();
    sync(&mut tablet);

    AfterThePhoneLeft {
        relays,
        phone,
        tablet,
        _installs: (phone_install, tablet_install),
    }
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
    let mut after = the_phone_left(DURESS_PIN, AuthMode::Duress);

    sync(&mut after.phone);
    sync(&mut after.tablet);
    let after_the_duress_sync = after.tablet();
    assert_eq!(after.phone.authenticate(APP_PIN).unwrap(), AuthMode::Normal);
    sync(&mut after.phone);
    sync(&mut after.tablet);

    assert_eq!(
        (after_the_duress_sync, after.tablet()),
        ((false, true), (false, true))
    );
    drop(after.relays);
}

// @scenario: duress_mode :: Leaving Vauchi on another device with the wipe choice wipes a phone in duress
#[test]
fn a_wipe_from_the_tablet_under_duress_leaves_no_profile_and_tells_the_app() {
    let after = wiped_from_the_tablet(DURESS_PIN, AuthMode::Duress);

    assert_eq!(after, AfterAWipeFromTheTablet::nothing_left());
}
