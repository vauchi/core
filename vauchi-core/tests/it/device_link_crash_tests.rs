// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A device link stopped after any of its steps, and both apps opened
//! again from their files: the linking phone's registry and the joining
//! tablet agree on the tablet's keys, and trying again adds no second entry
//! for the one tablet (vauchi/private#1500, the consult's finding F3).
//!
//! A stop is the app ending after a step completed; a stop inside one
//! step's write is not reachable from here.

use zeroize::Zeroizing;

use crate::common::relay_installs::{Install, Relays};
use vauchi_core::Vauchi;
use vauchi_core::api::sync::DeviceSyncOrchestrator;
use vauchi_core::exchange::{DeviceLinkQR, DeviceLinkResponder, ProximityProof};
use vauchi_core::identity::{DeviceRegistry, RegisteredDevice};

/// What a link holds once the phone confirmed it: the drawn number is in
/// `registry` and `encrypted_response`, and nothing is saved yet.
struct Confirmed {
    qr_data: String,
    device_signing_seed: Zeroizing<[u8; 32]>,
    encrypted_response: Vec<u8>,
    registry: DeviceRegistry,
}

fn confirm(phone: &Vauchi) -> Result<Confirmed, vauchi_core::exchange::ExchangeError> {
    let now = phone.storage().clock().unix_seconds();
    let initiator = phone.device_link_initiator().unwrap();
    let qr_data = initiator.qr().to_data_string();
    let mut responder = DeviceLinkResponder::from_qr(
        DeviceLinkQR::from_data_string(&qr_data).unwrap(),
        "Tablet".into(),
        now,
    )?;
    let (confirmation, request) =
        initiator.prepare_confirmation(&responder.create_request(now)?)?;
    let proof = ProximityProof::manual_confirmation(
        initiator.qr().link_key(),
        &confirmation.confirmation_code,
        now,
    );
    let (encrypted_response, registry, _) = initiator.confirm_link(&request, &proof, now)?;
    Ok(Confirmed {
        qr_data,
        device_signing_seed: responder.device_signing_seed().clone(),
        encrypted_response,
        registry,
    })
}

fn save_registry(phone: &Vauchi, link: &Confirmed) {
    DeviceSyncOrchestrator::persist_device_registry_change(
        phone.storage(),
        phone.identity().unwrap(),
        &link.registry,
        phone.storage().clock().unix_seconds(),
    )
    .unwrap();
}

/// The tablet reads the response, as a joiner that kept the QR and its own
/// signing key does after a restart.
fn adopt(tablet: &mut Vauchi, link: &Confirmed) -> Result<(), String> {
    let response = DeviceLinkResponder::resume(
        DeviceLinkQR::from_data_string(&link.qr_data).unwrap(),
        "Tablet".into(),
        link.device_signing_seed.clone(),
    )
    .process_response(&link.encrypted_response)
    .map_err(|error| error.to_string())?;
    tablet
        .adopt_device_link_response(&response, "Tablet".into())
        .map_err(|error| error.to_string())
}

fn listed(phone: &Vauchi) -> Vec<RegisteredDevice> {
    phone
        .storage()
        .device()
        .load_device_registry_if_own(phone.identity().unwrap())
        .unwrap()
        .map(|registry| registry.active_devices().into_iter().cloned().collect())
        .unwrap_or_default()
}

fn tablets(phone: &Vauchi) -> Vec<RegisteredDevice> {
    listed(phone)
        .into_iter()
        .filter(|device| device.device_name == "Tablet")
        .collect()
}

/// The phone lists the tablet once, under the keys the tablet holds.
fn assert_they_agree(phone: &Vauchi, tablet: &Vauchi) {
    let device = tablet.identity().expect("the tablet holds the identity");
    let entries = tablets(phone);
    assert_eq!(entries.len(), 1, "one entry for the one tablet");
    assert_eq!(&entries[0].device_id, device.device_id());
    assert_eq!(
        &entries[0].exchange_public_key,
        device.device_info().exchange_public_key()
    );
}

struct World {
    relays: Relays,
    phone_install: Install,
    tablet_install: Install,
}

impl World {
    fn new() -> Self {
        let world = World {
            relays: Relays::start(),
            phone_install: Install::new(),
            tablet_install: Install::new(),
        };
        world.phone().create_identity("Alice").unwrap();
        world
    }

    fn phone(&self) -> Vauchi {
        self.phone_install.open(&self.relays)
    }

    fn tablet(&self) -> Vauchi {
        self.tablet_install.open(&self.relays)
    }
}

// @internal
#[test]
fn a_link_stopped_after_the_number_was_drawn_leaves_the_registry_and_links_once_on_retry() {
    let world = World::new();
    let dropped = confirm(&world.phone()).unwrap();

    let phone = world.phone();
    assert!(
        tablets(&phone).is_empty(),
        "the drawn number was never saved"
    );
    assert!(world.tablet().identity().is_none());

    let retry = confirm(&phone).unwrap();
    save_registry(&phone, &retry);
    adopt(&mut world.tablet(), &retry).unwrap();
    drop(phone);

    let (phone, tablet) = (world.phone(), world.tablet());
    assert_they_agree(&phone, &tablet);
    assert!(
        dropped
            .registry
            .active_devices()
            .iter()
            .filter(|device| device.device_name == "Tablet")
            .all(|device| device.device_id != tablets(&phone)[0].device_id),
        "the dropped number names no listed device"
    );
}

// @internal
#[test]
fn a_link_stopped_after_the_registry_was_saved_adds_no_second_entry_on_retry() {
    let world = World::new();
    let phone = world.phone();
    let stopped = confirm(&phone).unwrap();
    save_registry(&phone, &stopped);
    drop(phone);

    let phone = world.phone();
    assert_eq!(
        tablets(&phone).len(),
        1,
        "the saved entry outlives the stop"
    );
    assert!(
        world.tablet().identity().is_none(),
        "the response never left"
    );

    if let Ok(retry) = confirm(&phone) {
        save_registry(&phone, &retry);
        adopt(&mut world.tablet(), &retry).unwrap();
        assert_they_agree(&world.phone(), &world.tablet());
    }
    assert_eq!(tablets(&world.phone()).len(), 1);
}

// @internal
#[test]
fn a_link_stopped_after_the_response_was_sent_completes_when_the_tablet_reads_it_again() {
    let world = World::new();
    let phone = world.phone();
    let sent = confirm(&phone).unwrap();
    save_registry(&phone, &sent);
    drop(phone);
    assert!(
        world.tablet().identity().is_none(),
        "stopped before adopting"
    );

    adopt(&mut world.tablet(), &sent).unwrap();

    let (phone, tablet) = (world.phone(), world.tablet());
    assert_they_agree(&phone, &tablet);
    drop(tablet);
    assert!(
        adopt(&mut world.tablet(), &sent).is_err(),
        "a second read of the one response is refused"
    );
    assert_they_agree(&world.phone(), &world.tablet());
}

// @internal
#[test]
fn a_link_stopped_after_the_tablet_adopted_it_holds_the_same_keys_after_restart() {
    let world = World::new();
    let phone = world.phone();
    let link = confirm(&phone).unwrap();
    save_registry(&phone, &link);
    adopt(&mut world.tablet(), &link).unwrap();
    drop(phone);

    assert_they_agree(&world.phone(), &world.tablet());
    assert_eq!(listed(&world.phone()).len(), 2);
}
