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

use crate::common::device_sync::full_sync_json_of;
use crate::common::relay_installs::{Install, Relays};
use vauchi_core::Vauchi;
use vauchi_core::api::VauchiError;
use vauchi_core::api::sync::DeviceSyncOrchestrator;
use vauchi_core::contact::Contact;
use vauchi_core::contact_card::ContactCard;
use vauchi_core::crypto::SymmetricKey;
use vauchi_core::exchange::{DeviceLinkQR, DeviceLinkResponder, ExchangeError, ProximityProof};
use vauchi_core::identity::{DeviceRegistry, RegisteredDevice};

/// What a link holds once the phone confirmed it: the drawn number is in
/// `registry` and `encrypted_response`, and nothing is saved yet.
struct Confirmed {
    qr_data: String,
    device_signing_seed: Zeroizing<[u8; 32]>,
    encrypted_response: Vec<u8>,
    registry: DeviceRegistry,
}

fn confirm(phone: &Vauchi) -> Result<Confirmed, ExchangeError> {
    confirm_carrying(phone, None)
}

/// As `confirm`, the response carrying `snapshot` when there is one.
fn confirm_carrying(phone: &Vauchi, snapshot: Option<&str>) -> Result<Confirmed, ExchangeError> {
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
    let (encrypted_response, registry, _) = match snapshot {
        Some(snapshot) => initiator.confirm_link_with_sync(&request, snapshot, &proof, now)?,
        None => initiator.confirm_link(&request, &proof, now)?,
    };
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
    let dropped_id = dropped
        .registry
        .active_devices()
        .into_iter()
        .find(|device| device.device_name == "Tablet")
        .expect("the confirmed registry names the tablet")
        .device_id;
    assert!(
        listed(&phone)
            .iter()
            .all(|device| device.device_id != dropped_id),
        "the dropped number names no listed device"
    );
    assert_eq!(listed(&phone).len(), 1, "the phone lists itself alone");
    assert!(world.tablet().identity().is_none());

    let retry = confirm(&phone).unwrap();
    save_registry(&phone, &retry);
    adopt(&mut world.tablet(), &retry).unwrap();
    drop(phone);

    let (phone, tablet) = (world.phone(), world.tablet());
    assert_they_agree(&phone, &tablet);
    assert_eq!(listed(&phone).len(), 2, "the retry linked once");
}

/// Today's outcome, pinned so a change turns this red: the saved entry for
/// a tablet that never got its response stays, and a retry under the same
/// name is refused because an active device already has the name. Whether
/// the host should replace that entry is open: vauchi/private#1502.
// @internal
#[test]
fn a_retry_under_the_same_name_after_a_saved_but_undelivered_link_is_refused() {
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

    let retry = confirm(&phone);

    assert!(
        matches!(retry, Err(ExchangeError::SelfLinkingNotAllowed)),
        "{:?}",
        retry.err()
    );
    assert_eq!(tablets(&world.phone()).len(), 1);
    assert!(world.tablet().identity().is_none());
}

/// The tablet reads the response again with the QR and signing seed the
/// test kept. The app holds both only in memory, so an app that restarted
/// here has neither (the app-level test in `device_link_responder.rs`,
/// vauchi/private#1502); this shows only that one response, read twice,
/// gives the keys the phone lists and is not adopted twice.
// @internal
#[test]
fn a_response_read_again_with_the_retained_qr_and_seed_agrees_and_is_adopted_once() {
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
    let again = adopt(&mut world.tablet(), &sent);
    assert_eq!(
        again,
        Err(VauchiError::AlreadyInitialized.to_string()),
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

fn run(tablet: &Vauchi, sql: &str) {
    tablet.storage().connection().execute_batch(sql).unwrap();
}

/// What the tablet holds of a link: its contacts, an own card, an identity.
fn adopted(tablet: &Vauchi) -> (usize, bool, bool) {
    let storage = tablet.storage();
    (
        storage.contacts().list_contacts().unwrap().len(),
        storage.contacts().load_own_card().unwrap().is_some(),
        storage.identity().load_identity().unwrap().is_some(),
    )
}

// T58. The identity's save fails after the snapshot applied, as an app
// stopped there would leave it: the snapshot, the identity, its device key
// and the list are one transaction (consult F1), so nothing is adopted,
// and the same response adopts whole once the save goes through.
// @internal
#[test]
#[ignore = "private#1528: the snapshot commits before the identity's separate savepoint, so a failure between leaves it applied with no identity"]
fn a_crash_between_the_snapshot_and_the_identity_save_leaves_nothing_adopted() {
    let world = World::new();
    let phone = world.phone();
    phone
        .add_contact(Contact::from_exchange(
            [7; 32],
            ContactCard::new("Bob"),
            SymmetricKey::generate(),
            0,
        ))
        .unwrap();
    let link = confirm_carrying(&phone, Some(&full_sync_json_of(&phone))).unwrap();
    save_registry(&phone, &link);
    let mut tablet = world.tablet();
    run(
        &tablet,
        "CREATE TEMP TRIGGER stopped BEFORE INSERT ON identity \
         BEGIN SELECT RAISE(ABORT, 'the app stopped here'); END;",
    );

    let stopped = adopt(&mut tablet, &link).is_err();
    let left = adopted(&tablet);
    run(&tablet, "DROP TRIGGER stopped;");
    let retried = adopt(&mut tablet, &link);

    assert_eq!(
        (stopped, left, retried, adopted(&tablet)),
        (true, (0, false, false), Ok(()), (1, true, true))
    );
}
