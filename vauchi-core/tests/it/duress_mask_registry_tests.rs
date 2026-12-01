// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Under duress the mask profile holds a device registry as a freshly
//! created install does, so every registry read shows the same in both
//! (ADR-080; maintainer decision 2026-12-01, vauchi/private#1375). The
//! registry is the mask's own: local state that writes nothing to the
//! relay, advertises no cohort, and holds nothing of the real profile.

#![cfg(all(feature = "network-http", feature = "testing"))]

use crate::common::relay_installs::{Install, Relays};
use vauchi_core::api::{AuthMode, Vauchi};
use vauchi_core::identity::DeviceRegistry;
use vauchi_core_testkit::scenarios::duress_mode::worker::{APP_PIN, DURESS_PIN};

fn fresh_install(relays: &Relays) -> (Install, Vauchi) {
    let install = Install::new();
    let mut alice = install.open(relays);
    alice.create_identity("Alice").unwrap();
    (install, alice)
}

fn with_a_duress_pin(alice: &mut Vauchi) {
    alice.setup_app_password(APP_PIN).unwrap();
    alice
        .setup_duress_pin_with_biometric_unlock(DURESS_PIN)
        .unwrap();
}

/// What the registry reads show: the device list without its ids, whether
/// another device holds the identity, and how many devices are registered.
fn registry_reads(alice: &Vauchi) -> (Vec<(String, bool, bool)>, bool, Option<usize>) {
    let devices = alice
        .list_devices()
        .unwrap()
        .into_iter()
        .map(|device| (device.device_name, device.is_current, device.is_active))
        .collect();
    let linked = alice.loss_safeguards().unwrap().linked_device;
    let registered = alice
        .storage()
        .device()
        .load_device_registry()
        .unwrap()
        .map(|registry| registry.device_count());
    (devices, linked, registered)
}

fn the_mask_s_registry(alice: &Vauchi) -> DeviceRegistry {
    alice
        .storage()
        .device()
        .load_device_registry()
        .unwrap()
        .expect("the mask profile holds no device registry")
}

// @scenario: duress_mode :: Duress mode looks identical to normal mode
#[test]
fn the_mask_profile_shows_the_device_registry_a_fresh_install_shows() {
    let relays = Relays::start();
    let (_ordinary_install, ordinary) = fresh_install(&relays);
    let (_install, mut alice) = fresh_install(&relays);
    with_a_duress_pin(&mut alice);

    assert_eq!(alice.authenticate(DURESS_PIN).unwrap(), AuthMode::Duress);

    assert_eq!(registry_reads(&alice), registry_reads(&ordinary));
}

// @scenario: duress_mode :: A duress unlock sends nothing
#[test]
fn the_mask_s_registry_writes_nothing_to_the_relay_and_advertises_no_cohort() {
    let relays = Relays::start();
    let (_install, mut alice) = fresh_install(&relays);
    with_a_duress_pin(&mut alice);
    let seen = relays.outer.ohttp_inner_requests().len();

    assert_eq!(alice.authenticate(DURESS_PIN).unwrap(), AuthMode::Duress);
    let registry = the_mask_s_registry(&alice);

    assert_eq!(relays.outer.ohttp_inner_requests().len(), seen);
    assert_eq!(relays.application.received().len(), 0);
    assert_eq!(
        alice
            .storage()
            .pending()
            .count_all_pending_updates()
            .unwrap(),
        0
    );
    let mask = alice.identity().unwrap();
    let own = registry
        .find_device(mask.device_id())
        .expect("the mask's registry names the mask's device");
    assert_eq!(
        (own.notice_cohort, own.notice_capability_version),
        (None, 0)
    );
}

// @scenario: duress_mode :: Real keys never loaded in duress mode
#[test]
fn the_mask_s_registry_holds_nothing_of_the_real_profile() {
    let relays = Relays::start();
    let (_install, mut alice) = fresh_install(&relays);
    let real = alice.identity().unwrap();
    let real_owner = real.signing_keypair().public_key();
    let real_device = *real.device_id();
    let real_device_key = *alice
        .storage()
        .device()
        .load_or_create_device_signing_key(real)
        .unwrap()
        .public_key()
        .as_bytes();
    with_a_duress_pin(&mut alice);

    assert_eq!(alice.authenticate(DURESS_PIN).unwrap(), AuthMode::Duress);
    let registry = the_mask_s_registry(&alice);

    assert!(!registry.verify(&real_owner));
    assert!(registry.verify(&alice.identity().unwrap().signing_keypair().public_key()));
    for device in registry.all_devices() {
        assert_ne!(device.device_id, real_device);
        assert_ne!(device.signing_public_key, Some(real_device_key));
    }
}
