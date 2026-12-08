// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Enrolment at link (vauchi/private#1486; maintainer, 2026-12-01): the
//! root records a linked device's cohort in the registry it signs, so the
//! new device is enrolled exactly as a created identity's first device is,
//! and syncs over cohorts from its first tick.

#![cfg(all(feature = "network-http", feature = "testing"))]

use base64::{Engine as _, engine::general_purpose::STANDARD};
use vauchi_core::api::Vauchi;
use vauchi_core::exchange::{DeviceLinkQR, DeviceLinkResponder, ProximityProof};
use vauchi_core::identity::DeviceRegistry;
use vauchi_core_testkit::scenarios::duress_mode::worker::{bob_shares_an_email, link_tablet};

use crate::common::cohort_relay::cohort_meet;
use crate::common::relay_installs::{Install, Relays, sync};
use crate::common::signed_gateway::NOW;

/// Alice's phone, created here, and a tablet linked to it.
struct Alice {
    relays: Relays,
    _phone_install: Install,
    phone: Vauchi,
    _tablet_install: Install,
    tablet: Vauchi,
}

fn alice_with_a_linked_tablet() -> Alice {
    let relays = Relays::start();
    let phone_install = Install::new();
    let mut phone = phone_install.open(&relays);
    phone.create_identity("Alice").expect("identity");
    let tablet_install = Install::new();
    let mut tablet = tablet_install.open(&relays);
    link_tablet(&phone, &mut tablet);
    Alice {
        relays,
        _phone_install: phone_install,
        phone,
        _tablet_install: tablet_install,
        tablet,
    }
}

fn device_id(vauchi: &Vauchi) -> [u8; 32] {
    *vauchi.identity().expect("identity").device_id()
}

fn own_registry(vauchi: &Vauchi) -> DeviceRegistry {
    vauchi
        .storage()
        .device()
        .load_own_device_registry(vauchi.identity().expect("identity"))
        .expect("registry read")
        .expect("own registry")
}

/// The cohort and capability revision `registry` records for `device`.
fn enrolment(registry: &DeviceRegistry, device: &[u8; 32]) -> (Option<u32>, u64) {
    let entry = registry
        .find_device(device)
        .expect("the device is in the registry");
    (entry.notice_cohort, entry.notice_capability_version)
}

// @internal
#[test]
fn a_linked_device_is_enrolled_as_the_first_device_was() {
    let alice = alice_with_a_linked_tablet();

    let registry = own_registry(&alice.tablet);

    assert_eq!(
        (
            enrolment(&registry, &device_id(&alice.phone)),
            enrolment(&registry, &device_id(&alice.tablet))
        ),
        ((Some(1), 1), (Some(1), 1))
    );
}

// @internal
#[test]
fn both_link_builders_sign_the_new_device_into_the_cohort() {
    let relays = Relays::start();
    let install = Install::new();
    let mut phone = install.open(&relays);
    phone.create_identity("Alice").expect("identity");
    let initiator = phone.device_link_initiator().expect("initiator");
    let saved_qr = DeviceLinkQR::from_data_string(&initiator.qr().to_data_string()).expect("qr");
    let restored = phone
        .identity()
        .expect("identity")
        .restore_device_link_initiator(own_registry(&phone), saved_qr);
    let scanned = DeviceLinkQR::from_data_string(&initiator.qr().to_data_string()).expect("qr");
    let mut responder =
        DeviceLinkResponder::from_qr(scanned, "Tablet".into(), NOW).expect("responder");
    let encrypted_request = responder.create_request(NOW).expect("request");
    let (confirmation, request) = initiator
        .prepare_confirmation(&encrypted_request)
        .expect("confirmation");
    let proof = ProximityProof::manual_confirmation(
        initiator.qr().link_key(),
        &confirmation.confirmation_code,
        NOW,
    );

    let (_, from_the_initiator, tablet) = initiator
        .confirm_link(&request, &proof, NOW)
        .expect("the initiator confirms");
    let (_, from_the_restored_initiator, restored_tablet) = restored
        .confirm_link(&request, &proof, NOW)
        .expect("the restored initiator confirms");

    assert_eq!(
        (
            enrolment(&from_the_initiator, tablet.device_id()),
            enrolment(&from_the_restored_initiator, restored_tablet.device_id())
        ),
        ((Some(1), 1), (Some(1), 1))
    );
}

/// The cohort registrations the gateway took after the first `mark` inner
/// requests, as (cohort, device id).
fn registrations_since(relays: &Relays, mark: usize) -> Vec<(u64, String)> {
    relays
        .outer
        .ohttp_inner_requests()
        .iter()
        .skip(mark)
        .filter_map(|body| serde_json::from_slice::<serde_json::Value>(body).ok())
        .filter(|request| request["action"] == "cohort_register")
        .map(|request| {
            (
                request["cohort"].as_u64().unwrap_or_default(),
                request["device"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect()
}

// @internal
#[test]
fn a_linked_device_registers_and_writes_its_first_tick() {
    let mut alice = alice_with_a_linked_tablet();
    let before = alice.relays.mark();

    sync(&mut alice.tablet);

    assert_eq!(
        registrations_since(&alice.relays, before),
        [(1, STANDARD.encode(device_id(&alice.tablet)))]
    );
    // Exactly one tick of slots was written since the mark.
    alice.relays.deliver_since(before);
}

// @internal
#[test]
fn a_contact_met_after_the_link_pins_the_linked_device_and_reaches_the_phone() {
    let mut alice = alice_with_a_linked_tablet();
    // Slice 7: the linked tablet starts (publishes its first signed Rule E
    // refresh) and the phone activates it before meeting Bob, so Bob learns
    // both devices at the exchange.
    crate::common::own_devices::publish(&alice.relays, &mut alice.tablet);
    crate::common::own_devices::publish(&alice.relays, &mut alice.phone);
    let bob_install = Install::new();
    let mut bob = bob_install.open(&alice.relays);
    bob.create_identity("Bob").expect("identity");
    let met = cohort_meet(&alice.phone, &bob, NOW);

    bob_shares_an_email(&mut bob, &met.a_at_b, &alice.relays);
    sync(&mut alice.phone);
    sync(&mut alice.tablet);

    let tablet = device_id(&alice.tablet);
    let tablet_key = own_registry(&alice.tablet)
        .find_device(&tablet)
        .and_then(|entry| entry.signing_public_key)
        .expect("the tablet's entry names its key");
    let alice_at_bob = bob
        .storage()
        .device()
        .load_contact_device_registry(&met.a_at_b)
        .expect("registry read")
        .expect("Bob holds Alice's registry");
    let pinned = bob
        .storage()
        .device()
        .load_contact_device_pins(&met.a_at_b)
        .expect("pins read")
        .expect("Bob pinned Alice's devices")
        .pinned(&tablet);
    let bob_s_card_on_the_phone: Vec<String> = alice
        .phone
        .get_contact(&met.b_at_a)
        .expect("lookup")
        .expect("Bob is the phone's contact")
        .card()
        .fields()
        .iter()
        .map(|field| field.value().to_string())
        .collect();
    assert_eq!(
        (
            alice_at_bob
                .active_devices()
                .iter()
                .find(|device| device.device_id == tablet)
                .map(|device| (device.notice_cohort, device.notice_capability_version)),
            pinned,
            bob_s_card_on_the_phone
        ),
        (
            Some((Some(1), 1)),
            Some(tablet_key),
            vec!["bob@example.invalid".to_string()]
        )
    );
}
