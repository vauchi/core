// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Device-sync orchestrator arrange helpers.
//!
//! In-memory storage, a derived device, its signed single-device registry,
//! and an exchanged contact — the shared arrange phase of the
//! `DeviceSyncOrchestrator` test files.

use vauchi_core::api::sync::DeviceSyncOrchestrator;
use vauchi_core::contact::Contact;
use vauchi_core::contact_card::ContactCard;
use vauchi_core::crypto::{SigningKeyPair, SymmetricKey};
use vauchi_core::identity::{
    DeviceInfo, DeviceNumber, DeviceRegistry, Identity, RegistryBroadcast,
};
use vauchi_core::sync::device_sync::DeviceLinkIntent;
use vauchi_core::sync::{DeviceSyncError, DeviceSyncPayload, SyncItem};
use vauchi_core::{Storage, Vauchi};

pub fn create_test_storage() -> Storage {
    let key = SymmetricKey::generate();
    Storage::in_memory(key).unwrap()
}

pub fn create_test_device(master_seed: &[u8; 32], number: DeviceNumber, name: &str) -> DeviceInfo {
    DeviceInfo::derive(master_seed, number, name.to_string(), 0)
}

pub fn create_test_registry(master_seed: &[u8; 32], device: &DeviceInfo) -> DeviceRegistry {
    let signing_key = SigningKeyPair::from_seed(master_seed);
    DeviceRegistry::new(device.to_registered(master_seed), &signing_key)
}

/// Device A, the identity's first device, and device B, in a registry the
/// identity of `master_seed` signed.
pub fn two_devices(master_seed: &[u8; 32]) -> (DeviceInfo, DeviceInfo, DeviceRegistry) {
    let device_a = create_test_device(master_seed, DeviceNumber::first_device(), "Device A");
    let device_b = create_test_device(master_seed, DeviceNumber::from_u32(1), "Device B");
    let mut registry = create_test_registry(master_seed, &device_a);
    registry
        .add_device(
            device_b.to_registered(master_seed),
            &SigningKeyPair::from_seed(master_seed),
        )
        .unwrap();
    (device_a, device_b, registry)
}

pub fn create_test_contact(name: &str) -> Contact {
    let public_key = [0x42u8; 32];
    let card = ContactCard::new(name);
    let shared_key = SymmetricKey::generate();
    Contact::from_exchange(public_key, card, shared_key, 0)
}

/// Registers a "tablet" sibling beside the current device, so mutations
/// on `vauchi` journal sync items for it. The registry is the one a real
/// link saves: this identity's, naming the current device and the tablet,
/// signed by the identity.
pub fn link_tablet(vauchi: &Vauchi) -> (DeviceRegistry, [u8; 32]) {
    let identity = vauchi.identity().expect("link_tablet needs an identity");
    let seed = *identity.master_seed();
    let mut registry = identity.initial_device_registry();
    let tablet = DeviceInfo::derive(&seed, DeviceNumber::from_u32(1), "tablet".into(), 0);
    let tablet_id = *tablet.device_id();
    registry
        .add_device(tablet.to_registered(&seed), identity.signing_keypair())
        .unwrap();
    vauchi
        .storage()
        .device()
        .save_device_registry(&registry)
        .unwrap();
    (registry, tablet_id)
}

/// The sync items journaled for the sibling registered by `link_tablet`.
pub fn journal_for_tablet(
    vauchi: &Vauchi,
    registry: DeviceRegistry,
    tablet_id: &[u8; 32],
) -> Vec<SyncItem> {
    DeviceSyncOrchestrator::load(
        vauchi.storage(),
        vauchi.identity().unwrap().create_device_info(0),
        registry,
    )
    .unwrap()
    .pending_for_device(tablet_id)
    .to_vec()
}

/// The phone's device and its signed single-device registry.
fn phone_and_registry(phone: &Vauchi) -> (DeviceInfo, DeviceRegistry) {
    let identity = phone.identity().unwrap();
    let phone_device = identity.create_device_info(phone.storage().clock().unix_seconds());
    let registry = DeviceRegistry::new(
        phone_device.to_registered(identity.master_seed()),
        identity.signing_keypair(),
    );
    (phone_device, registry)
}

/// The full payload the phone hands a device it links, in the wire form
/// the link response carries.
pub fn full_sync_json_of(phone: &Vauchi) -> String {
    let (phone_device, registry) = phone_and_registry(phone);
    DeviceSyncOrchestrator::new(phone.storage(), phone_device, registry)
        .create_full_sync_payload(DeviceLinkIntent::AddDevice)
        .unwrap()
        .to_json()
}

/// A tablet of the phone's identity that applied `payload_json` as its
/// link snapshot, and what the apply returned.
pub fn tablet_given_full_sync(
    phone: &Vauchi,
    payload_json: &str,
) -> (Vauchi, Result<(), DeviceSyncError>) {
    let identity = phone.identity().unwrap();
    let now = phone.storage().clock().unix_seconds();
    let mut tablet = crate::helpers::offline(Vauchi::in_memory().unwrap());
    tablet
        .set_identity(Identity::from_device_link(
            *identity.master_seed(),
            "Alice".into(),
            DeviceNumber::from_u32(1),
            "Alice tablet".into(),
            now,
        ))
        .unwrap();
    let applied = apply_link_snapshot(phone, &tablet, payload_json);
    (tablet, applied)
}

/// `tablet`, a device of the phone's identity, applies `payload_json` as a
/// link snapshot on the storage it already holds.
pub fn apply_link_snapshot(
    phone: &Vauchi,
    tablet: &Vauchi,
    payload_json: &str,
) -> Result<(), DeviceSyncError> {
    let (_, registry) = phone_and_registry(phone);
    let payload = DeviceSyncPayload::from_json(payload_json).unwrap();
    let now = phone.storage().clock().unix_seconds();
    let tablet_device = tablet.identity().unwrap().create_device_info(now);
    DeviceSyncOrchestrator::new(tablet.storage(), tablet_device, registry).apply_full_sync(payload)
}

/// A tablet of the phone's identity, joined by the full payload a device
/// link carries.
pub fn tablet_joined_by_full_sync(phone: &Vauchi) -> Vauchi {
    let (tablet, applied) = tablet_given_full_sync(phone, &full_sync_json_of(phone));
    applied.unwrap();
    tablet
}

/// The registry broadcast this identity's device sends to contacts, built
/// by the production producer so tests follow it when it changes how it
/// signs (vauchi/private#970).
pub fn device_signed_broadcast(vauchi: &Vauchi) -> RegistryBroadcast {
    let identity = vauchi.identity().expect("identity");
    vauchi
        .own_registry_broadcast(identity)
        .expect("own registry broadcast")
}

/// A broadcast for an identity that has no `Vauchi` behind it: its single
/// device named with a fresh key and signed by that key, the way a real
/// device signs (vauchi/private#970). The key comes back so a test can sign
/// more broadcasts as that device.
pub fn device_signed_broadcast_for(
    identity: &Identity,
    now: u64,
) -> (RegistryBroadcast, SigningKeyPair) {
    let device_key = SigningKeyPair::generate();
    let registry = identity.initial_device_registry_naming(*device_key.public_key().as_bytes());
    let broadcast = RegistryBroadcast::signed_by_device(
        &registry,
        identity.signing_keypair(),
        *identity.device_id(),
        &device_key,
        now,
    );
    (broadcast, device_key)
}

/// A broadcast of `registry` signed by `device_id`, whose entry must name
/// `device_key`'s public key.
pub fn device_signed_broadcast_of(
    registry: &DeviceRegistry,
    identity: &Identity,
    device_id: [u8; 32],
    device_key: &SigningKeyPair,
    now: u64,
) -> RegistryBroadcast {
    RegistryBroadcast::signed_by_device(
        registry,
        identity.signing_keypair(),
        device_id,
        device_key,
        now,
    )
}
