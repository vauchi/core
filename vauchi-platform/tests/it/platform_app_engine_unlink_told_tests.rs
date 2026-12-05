// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Unlinking a device from the app tells my other devices, as removing it
//! in Core does (bar line G6 of vauchi/private#1486): the app's
//! `UnlinkDevice` revokes the device in the stored list and journals
//! nothing for the devices that stay.

use std::path::Path;

use vauchi_core::crypto::SymmetricKey;
use vauchi_core::identity::DeviceNumber;
use vauchi_core::sync::SyncItem;
use vauchi_core::{Identity, Vauchi, VauchiConfig};
use vauchi_platform::PlatformAppEngine;
use vauchi_platform::PlatformAppEngineTestHelpers;
use vauchi_platform::{DomainCommand, DomainCommandResult};

use crate::support::drive_onboarding;

const RELAY: &str = "https://relay.test";

/// The profile in `dir` opened by Core itself, the way the app opens it.
fn open_in_core(dir: &Path, key: &SymmetricKey) -> Vauchi {
    Vauchi::new(
        VauchiConfig::with_profile_directory(dir)
            .with_relay_url(RELAY)
            .with_storage_key(key.clone()),
    )
    .expect("the profile opens in Core")
}

/// The profile's own identity lists a tablet and a laptop, as linking them
/// would (an app that never linked a device stores no list yet); their
/// device ids.
fn link_a_tablet_and_a_laptop(phone: &Vauchi) -> [[u8; 32]; 2] {
    let identity = phone.identity().expect("identity");
    let mut registry = phone
        .storage()
        .device()
        .load_device_registry()
        .expect("registry")
        .unwrap_or_else(|| identity.initial_device_registry());
    let ids = [1, 2].map(|number| {
        let device = Identity::from_device_link(
            *identity.master_seed(),
            "Alice".into(),
            DeviceNumber::from_u32(number),
            format!("device {number}"),
            0,
        );
        registry
            .add_device(
                device.device_info().to_registered(identity.master_seed()),
                identity.signing_keypair(),
            )
            .expect("listed");
        *device.device_id()
    });
    phone
        .storage()
        .device()
        .save_device_registry(&registry)
        .expect("saved");
    ids
}

// T10: the phone unlinks the tablet from the app; the laptop stays. The
// stored list dropping the tablet is the control that the unlink ran.
// @scenario: device_management :: Unlink a device remotely
#[test]
#[ignore = "private#1486: the app's unlink revokes and saves the list but journals nothing for the devices that stay; slice 6 (ii) routes it through Core's removal"]
fn unlinking_a_device_in_the_app_tells_the_devices_that_stay() {
    let dir = tempfile::tempdir().expect("temp dir");
    let key = SymmetricKey::generate();
    let open_app = || {
        PlatformAppEngine::open_under_shell_key(
            dir.path().to_string_lossy().to_string(),
            RELAY.into(),
            key.as_bytes().to_vec(),
        )
        .expect("the app opens")
    };
    drive_onboarding(&open_app());
    let [tablet, laptop] = link_a_tablet_and_a_laptop(&open_in_core(dir.path(), &key));

    let unlinked = open_app()
        .dispatch_domain_command(DomainCommand::UnlinkDevice { device_index: 1 })
        .expect("dispatch UnlinkDevice");

    let phone = open_in_core(dir.path(), &key);
    let registry = phone
        .storage()
        .device()
        .load_device_registry()
        .expect("registry")
        .expect("the phone's registry");
    let told = |device: &[u8; 32]| {
        phone
            .storage()
            .sync()
            .load_device_sync_state(device)
            .expect("sync state")
            .is_some_and(|state| {
                state
                    .pending_items()
                    .iter()
                    .any(|item| matches!(item, SyncItem::DeviceRegistryChanged { .. }))
            })
    };
    assert_eq!(
        (
            matches!(unlinked, DomainCommandResult::Bool { value: true }),
            registry.find_device(&tablet).map(|d| d.is_active()),
            told(&laptop)
        ),
        (true, Some(false), true)
    );
}
