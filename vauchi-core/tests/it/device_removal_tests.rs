// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Removing my identity from this device: the device revokes itself, sends
//! that to my other devices in one sync outside the timing gate, then wipes
//! (vauchi/private#915, maintainer decisions 2026-10-29). Offline it stops
//! before wiping, so the user can try again or erase anyway; in duress
//! mode it is the emergency wipe and sends nothing.

use vauchi_core::api::{DeviceRemoval, Vauchi, VauchiConfig};
use vauchi_core::crypto::SymmetricKey;
use vauchi_core::identity::{DeviceInfo, DeviceNumber};
use vauchi_core::network::OhttpClient;
use vauchi_protocol::ohttp_key::window_of;

use crate::common::mock_relay::MockRelay;
use crate::common::relay_installs::{Install, Relays, sync};
use crate::common::request_limit::TestRequestLimit as _;
use crate::common::signed_gateway::{NOW, SignedGateway};
use vauchi_core_testkit::scenarios::duress_mode::worker::link_tablet;

struct Phone {
    vauchi: Vauchi,
    _dir: tempfile::TempDir,
    outer: MockRelay,
}

/// My phone with a tablet linked to the same identity, reaching the relay
/// through `outer` when `online`.
fn phone_with_a_tablet(online: bool) -> Phone {
    let outer = MockRelay::start();
    outer.enable_ohttp_gateway(&SignedGateway::new(0x41), window_of(NOW));
    let application = MockRelay::start();
    let dir = tempfile::tempdir().expect("temp dir");
    let outer_url = if online {
        outer.url()
    } else {
        "http://127.0.0.1:9".into()
    };
    let config = VauchiConfig::with_profile_directory(dir.path())
        .with_storage_key(SymmetricKey::generate())
        .with_relay_url(application.url())
        .with_ohttp_relay_url(outer_url)
        .with_test_request_limit();
    let mut vauchi = Vauchi::new(config).expect("create Vauchi");
    vauchi.create_identity("Alice").expect("identity");
    vauchi.set_ohttp_key_for_testing(OhttpClient::new(outer.ohttp_key_config()).expect("key"));
    let identity = vauchi.identity().unwrap();
    let seed = *identity.master_seed();
    let mut registry = identity.initial_device_registry();
    registry
        .add_device(
            DeviceInfo::derive(&seed, DeviceNumber::from_u32(1), "tablet".into(), 0)
                .to_registered(&seed),
            identity.signing_keypair(),
        )
        .unwrap();
    vauchi
        .storage()
        .device()
        .save_device_registry(&registry)
        .unwrap();
    Phone {
        vauchi,
        _dir: dir,
        outer,
    }
}

/// My phone and a tablet linked to it the way the app links one, on
/// file-backed installs that sync over cohorts.
struct PhoneAndTablet {
    relays: Relays,
    _phone_install: Install,
    phone: Vauchi,
    _tablet_install: Install,
    tablet: Vauchi,
}

fn phone_and_a_linked_tablet() -> PhoneAndTablet {
    let relays = Relays::start();
    let phone_install = Install::new();
    let mut phone = phone_install.open(&relays);
    phone.create_identity("Alice").expect("identity");
    let tablet_install = Install::new();
    let mut tablet = tablet_install.open(&relays);
    link_tablet(&phone, &mut tablet);
    PhoneAndTablet {
        relays,
        _phone_install: phone_install,
        phone,
        _tablet_install: tablet_install,
        tablet,
    }
}

/// The key prefix `vauchi` lists for its own device.
fn this_device(vauchi: &Vauchi) -> String {
    vauchi
        .list_devices()
        .expect("devices")
        .into_iter()
        .find(|device| device.is_current)
        .expect("the current device is listed")
        .public_key_prefix
}

/// Whether `vauchi` lists the device with key prefix `prefix` as active.
fn listed_active(vauchi: &Vauchi, prefix: &str) -> Option<bool> {
    vauchi
        .list_devices()
        .expect("devices")
        .into_iter()
        .find(|device| device.public_key_prefix == prefix)
        .map(|device| device.is_active)
}

// @scenario: device_management :: Unlink current device
#[test]
#[ignore = "private#1375: no own-device carrier yet, so other devices are never told; release gate in the cohort retirement map"]
fn removing_my_identity_from_this_phone_sends_once_then_wipes() {
    let mut alice = phone_and_a_linked_tablet();
    let phone = this_device(&alice.phone);
    let before = alice.relays.mark();

    let removal = alice.phone.remove_identity_from_this_device(false).unwrap();

    assert_eq!(removal, DeviceRemoval::OtherDevicesTold);
    // The removal syncs once: `deliver_since` asserts that exactly one
    // tick's slots were written since the mark.
    alice.relays.deliver_since(before);
    assert!(alice.phone.identity().is_none(), "the phone is wiped");
    sync(&mut alice.tablet);
    assert_eq!(
        listed_active(&alice.tablet, &phone),
        Some(false),
        "the tablet was not told the phone left"
    );
}

// @scenario: device_management :: Removing a device while offline stops before wiping
#[test]
fn offline_the_removal_stops_before_wiping_until_told_to_erase_anyway() {
    let mut phone = phone_with_a_tablet(false);

    let first = phone
        .vauchi
        .remove_identity_from_this_device(false)
        .unwrap();
    let kept = phone.vauchi.identity().is_some();
    let anyway = phone.vauchi.remove_identity_from_this_device(true).unwrap();

    assert_eq!(
        (first, kept, anyway, phone.vauchi.identity().is_none()),
        (
            DeviceRemoval::OtherDevicesNotTold,
            true,
            DeviceRemoval::OtherDevicesNotTold,
            true
        )
    );
}

// @scenario: device_management :: Removing a device in duress mode is the emergency wipe
#[test]
fn removing_my_identity_in_duress_mode_is_the_emergency_wipe_and_sends_nothing() {
    let mut phone = phone_with_a_tablet(true);
    phone.vauchi.setup_app_password("app-pin-1234").unwrap();
    phone
        .vauchi
        .setup_duress_pin_with_biometric_unlock("135790")
        .unwrap();
    phone.vauchi.authenticate("135790").unwrap();
    let before = phone.outer.received().len();

    let removal = phone
        .vauchi
        .remove_identity_from_this_device(false)
        .unwrap();

    assert_eq!(removal, DeviceRemoval::Wiped);
    assert_eq!(phone.outer.received().len(), before, "duress sends nothing");
    assert!(phone.vauchi.identity().is_none(), "the phone is wiped");
}
