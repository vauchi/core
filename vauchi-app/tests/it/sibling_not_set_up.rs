// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A profile whose own device list names a second device before it has a
//! device key: a registry the other phone refuses, as in core's
//! `ble_registry_bootstrap_tests` (vauchi/private#1572, #1585).

use vauchi_core::api::Vauchi;
use vauchi_core::identity::{DeviceNumber, Identity};

pub fn alice_with_a_sibling_not_set_up() -> Vauchi {
    let mut vauchi = Vauchi::in_memory().unwrap();
    vauchi.create_identity("Alice").unwrap();
    let identity = vauchi.identity().unwrap();
    let sibling = Identity::from_device_link(
        *identity.master_seed(),
        "Alice".into(),
        DeviceNumber::from_u32(1),
        "device 1".into(),
        0,
    );
    let mut registry = identity.initial_device_registry();
    registry
        .add_device(
            sibling.device_info().to_registered(identity.master_seed()),
            identity.signing_keypair(),
        )
        .unwrap();
    vauchi
        .storage()
        .device()
        .save_device_registry(&registry)
        .unwrap();
    vauchi
}
