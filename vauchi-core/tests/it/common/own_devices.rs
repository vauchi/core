// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! One person's own devices on in-memory installs, and the carriage of their
//! sync items in process: what a sibling accepts and applies when a batch
//! arrives, without the carrier that does not exist yet
//! (vauchi/private#1486).

use vauchi_core::api::sync::DeviceSyncOrchestrator;
use vauchi_core::identity::{DeviceNumber, DeviceRegistry};
use vauchi_core::sync::SyncItem;
use vauchi_core::{Identity, Vauchi};

use super::helpers::{create_vauchi_with_identity, offline};

/// Alice's phone, device 0, and `siblings` devices joined to its identity,
/// each holding the one registry the identity signed that lists them all.
pub fn own_devices(siblings: u32) -> Vec<Vauchi> {
    let mut devices = vec![create_vauchi_with_identity("Alice")];
    for number in 1..=siblings {
        let mut joined = offline(Vauchi::in_memory().expect("install"));
        joined
            .set_identity(device_of(&devices[0], number))
            .expect("the sibling holds the identity");
        devices.push(joined);
    }
    list_together(&devices.iter().collect::<Vec<_>>());
    devices
}

/// Device `number` of `phone`'s identity, as a link gives it.
pub fn device_of(phone: &Vauchi, number: u32) -> Identity {
    let identity = phone.identity().expect("identity");
    Identity::from_device_link(
        *identity.master_seed(),
        "Alice".into(),
        DeviceNumber::from_u32(number),
        format!("device {number}"),
        0,
    )
}

/// Every one of `devices` holds the registry, signed by their identity,
/// that lists them all, the first one first.
pub fn list_together(devices: &[&Vauchi]) {
    let registry = registry_listing(devices);
    for device in devices {
        device
            .storage()
            .device()
            .save_device_registry(&registry)
            .expect("the registry is saved");
    }
}

fn registry_listing(devices: &[&Vauchi]) -> DeviceRegistry {
    let identity = devices[0].identity().expect("identity");
    let mut registry = identity.initial_device_registry();
    for device in &devices[1..] {
        let entry = device
            .identity()
            .expect("identity")
            .device_info()
            .to_registered(identity.master_seed());
        registry
            .add_device(entry, identity.signing_keypair())
            .expect("the device is listed");
    }
    registry
}

pub fn device_id(device: &Vauchi) -> [u8; 32] {
    *device.identity().expect("identity").device_id()
}

/// `device`'s orchestrator over the registry it holds.
pub fn orchestrator(device: &Vauchi) -> DeviceSyncOrchestrator<'_> {
    let identity = device.identity().expect("identity");
    let registry = device
        .storage()
        .device()
        .load_device_registry_if_own(identity)
        .expect("registry")
        .expect("the device holds its registry");
    DeviceSyncOrchestrator::load(device.storage(), identity.create_device_info(0), registry)
        .expect("orchestrator")
}

/// The items `from` journaled for `to` since the last take, marked carried.
pub fn take_journal(from: &Vauchi, to: &Vauchi) -> Vec<SyncItem> {
    let mut sender = orchestrator(from);
    let items = sender.pending_for_device(&device_id(to)).to_vec();
    let version = sender.version_vector().get(&device_id(from));
    sender
        .mark_synced(&device_id(to), version)
        .expect("marked carried");
    items
}

/// The items of `items` that pass `to`'s ordering as a batch from `from`,
/// their stamps recorded, ready to apply.
pub fn accept(from: &Vauchi, to: &Vauchi, items: Vec<SyncItem>) -> Vec<SyncItem> {
    orchestrator(to)
        .process_incoming(items, &device_id(from))
        .expect("accepted")
}

/// `to` accepts and applies `items` from `from`; how many it applied.
pub fn carry(from: &Vauchi, to: &Vauchi, items: Vec<SyncItem>) -> usize {
    let accepted = accept(from, to, items);
    to.apply_sync_items(accepted).expect("applied")
}
