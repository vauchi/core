// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Slice 7 acceptance & regression tests for the signed pending-device mark
//! (`vauchi/private#1486` slice 7, Consult F1–F6, R13).

#![cfg(all(feature = "network-http", feature = "testing"))]

use std::sync::Arc;
use std::time::Duration;

use vauchi_core::api::{
    BiometricUnlockOutcome, Vauchi, VauchiConfig, VauchiSyncOutcome,
    locked_receive::{LockedRunOutcome, receive_while_locked_with_ohttp_and_pacer},
};
use vauchi_core::contact_card::{ContactField, FieldType};
use vauchi_core::crypto::{SigningKeyPair, SymmetricKey};
use vauchi_core::identity::{
    DeviceError, DeviceInfo, DeviceNumber, DeviceRegistry, Identity, PinnedDeviceKeys, Reconciled,
    RegisteredDevice, RegistryBroadcast,
};
use vauchi_core::monotonic::FakeMonotonicClock;
use vauchi_core::network::OhttpClient;
use vauchi_core::network::request_pacer::RequestPacer;
use vauchi_core::notice::own_pairing::{OwnDeviceAuth, open_own_directions};
use vauchi_core::notice::stream::StreamDirectionId;
use vauchi_core::sleeper::FakeSleeper;
use vauchi_core::storage::{LockedReceiveStorage, SecureStorage as _};
use vauchi_core_testkit::request_limit::TestRequestLimit as _;
use vauchi_core_testkit::scenarios::duress_mode::worker::{
    APP_PIN, DURESS_PIN, link_tablet, link_tablet_with_the_phone_s_state,
};

use crate::common::cohort_relay::cohort_meet;
use crate::common::own_devices::{device_id, met_then_linked_unwarmed, publish};
use crate::common::relay_installs::{Install, Relays, sync};
use crate::common::signed_gateway::NOW;

fn cohort_device(seed: &[u8; 32], idx: u32, name: &str, pending: bool) -> RegisteredDevice {
    let info = DeviceInfo::derive(seed, DeviceNumber::from_u32(idx), name.into(), NOW);
    let mut entry = info
        .to_registered(seed)
        .with_signing_key(*SigningKeyPair::generate().public_key().as_bytes())
        .with_pending(pending);
    entry.notice_cohort = Some(1);
    entry.notice_capability_version = 1;
    entry
}

fn own_registry(device: &Vauchi) -> DeviceRegistry {
    device
        .storage()
        .device()
        .load_own_device_registry(device.identity().expect("identity"))
        .expect("registry")
        .expect("own registry")
}

fn publish_registry(relays: &Relays, device: &mut Vauchi) {
    for _ in 0..3 {
        publish(relays, device);
    }
}

// @internal
#[test]
fn pending_flag_is_signed_under_registry_v4_and_tampering_fails_verification() {
    let identity = Identity::create("Alice", NOW);
    let seed = *identity.master_seed();
    let phone = cohort_device(&seed, 0, "Phone", false);
    let tablet = cohort_device(&seed, 1, "Tablet", true);
    let mut registry = DeviceRegistry::new(phone, identity.signing_keypair());
    registry
        .add_device(tablet.clone(), identity.signing_keypair())
        .expect("add pending tablet");
    let pk = identity.signing_keypair().public_key();
    assert!(registry.verify(&pk), "signed REGISTRY-V4 must verify");

    // Tamper pending: true -> false via JSON roundtrip without re-signing.
    let tampered_false_json = registry
        .to_json()
        .replace("\"pending\":true", "\"pending\":false");
    let tampered_false = DeviceRegistry::from_json(&tampered_false_json).expect("parse");
    assert!(
        !tampered_false.verify(&pk),
        "flipping pending true->false without re-signing must fail verification"
    );

    // Activate properly -> pending becomes false and verifies under REGISTRY-V3.
    let changed = registry
        .activate_device(&tablet.device_id, identity.signing_keypair())
        .expect("activate");
    assert!(changed);
    assert!(registry.verify(&pk));
    assert!(
        !registry.to_json().contains("\"pending\""),
        "false pending flag should be omitted from JSON"
    );

    // Tamper pending: false -> true on an active V3 registry without re-signing.
    let mut v: serde_json::Value = serde_json::from_str(&registry.to_json()).expect("json");
    v["devices"][1]["pending"] = serde_json::Value::Bool(true);
    let tampered_true =
        DeviceRegistry::from_json(&serde_json::to_string(&v).expect("ser")).expect("parse");
    assert!(
        !tampered_true.verify(&pk),
        "flipping pending false->true without re-signing must fail verification"
    );
}

// @internal
#[test]
fn activate_device_transitions_pending_to_active_is_idempotent_and_refuses_revoked() {
    let identity = Identity::create("Alice", NOW);
    let seed = *identity.master_seed();
    let phone = cohort_device(&seed, 0, "Phone", false);
    let tablet = cohort_device(&seed, 1, "Tablet", true);
    let laptop = cohort_device(&seed, 2, "Laptop", true);
    let mut registry = DeviceRegistry::new(phone, identity.signing_keypair());
    registry
        .add_device(tablet.clone(), identity.signing_keypair())
        .expect("add tablet");
    registry
        .add_device(laptop.clone(), identity.signing_keypair())
        .expect("add laptop");

    let v_before = registry.version();
    assert_eq!(
        registry.activate_device(&tablet.device_id, identity.signing_keypair()),
        Ok(true)
    );
    assert_eq!(registry.version(), v_before + 1);
    assert!(!registry.find_device(&tablet.device_id).unwrap().pending);

    // Idempotent second call leaves version untouched.
    assert_eq!(
        registry.activate_device(&tablet.device_id, identity.signing_keypair()),
        Ok(false)
    );
    assert_eq!(registry.version(), v_before + 1);

    // Revoking a pending device clears pending and refuses subsequent activation.
    registry
        .revoke_device(&laptop.device_id, identity.signing_keypair(), NOW + 10)
        .expect("revoke pending laptop");
    let revoked_laptop = registry.find_device(&laptop.device_id).unwrap();
    assert!(revoked_laptop.revoked && !revoked_laptop.pending);
    assert_eq!(
        registry.activate_device(&laptop.device_id, identity.signing_keypair()),
        Err(DeviceError::SignerNotActive)
    );
    assert_eq!(
        registry.activate_device(&[0xEE; 32], identity.signing_keypair()),
        Err(DeviceError::DeviceNotFound)
    );
}

// @internal
#[test]
fn reconcile_pending_is_monotone_and_order_independent_with_activation_and_revocation() {
    let identity = Identity::create("Alice", NOW);
    let seed = *identity.master_seed();
    let phone = cohort_device(&seed, 0, "Phone", false);
    let tablet = cohort_device(&seed, 1, "Tablet", true);
    let mut base = DeviceRegistry::new(phone, identity.signing_keypair());
    base.add_device(tablet.clone(), identity.signing_keypair())
        .expect("add tablet");

    // Case 1: concurrent activation vs still-pending converges to active in both orders.
    let mut activated = base.clone();
    activated
        .activate_device(&tablet.device_id, identity.signing_keypair())
        .expect("activate");
    let ab = base
        .reconcile(&activated, identity.signing_keypair())
        .expect("base <- activated");
    assert!(matches!(ab, Reconciled::Adopt));
    let ba = activated
        .reconcile(&base, identity.signing_keypair())
        .expect("activated <- base");
    assert!(matches!(ba, Reconciled::Keep));

    // Case 2: concurrent activation vs revocation at equal version converges to revoked & !pending.
    let mut revoked = base.clone();
    revoked
        .revoke_device(&tablet.device_id, identity.signing_keypair(), NOW + 5)
        .expect("revoke");
    assert_eq!(activated.version(), revoked.version());

    let merged_ar = match activated
        .reconcile(&revoked, identity.signing_keypair())
        .expect("activated <- revoked")
    {
        Reconciled::Publish(r) => r,
        other => panic!("expected Publish when activated sees revocation, got {other:?}"),
    };
    // `revoked` already has `(revoked: true, pending: false)` at equal version,
    // so reconciling `activated` into `revoked` keeps `revoked` unchanged, and
    // adopting `merged_ar` converges both sides to the exact same device list.
    assert!(matches!(
        revoked
            .reconcile(&activated, identity.signing_keypair())
            .expect("revoked <- activated"),
        Reconciled::Keep
    ));
    assert!(matches!(
        revoked
            .reconcile(&merged_ar, identity.signing_keypair())
            .expect("revoked adopts merged"),
        Reconciled::Adopt
    ));
    let entry = merged_ar.find_device(&tablet.device_id).unwrap();
    assert!(entry.revoked && !entry.pending);
}

// @internal
#[test]
fn older_build_contact_accepts_unrelated_revocation_while_third_device_is_pending() {
    // R13 / Consult Option B: Bob knows [Phone, Tablet]; Alice links a pending
    // Laptop and revokes Tablet while Laptop is still pending. The broadcast
    // stays BROADCAST-V3 without Laptop, so Bob accepts the revocation cleanly
    // and never sees or pins the pending Laptop.
    let identity = Identity::create("Alice", NOW);
    let seed = *identity.master_seed();
    let phone_key = SigningKeyPair::generate();
    let mut phone = cohort_device(&seed, 0, "Phone", false);
    phone.signing_public_key = Some(*phone_key.public_key().as_bytes());
    let tablet = cohort_device(&seed, 1, "Tablet", false);
    let laptop = cohort_device(&seed, 2, "Laptop", true);

    let mut reg = DeviceRegistry::new(phone.clone(), identity.signing_keypair());
    reg.add_device(tablet.clone(), identity.signing_keypair())
        .expect("add active tablet");

    let initial_broadcast = RegistryBroadcast::signed_by_device(
        &reg,
        identity.signing_keypair(),
        phone.device_id,
        &phone_key,
        NOW,
    );
    let mut bob_pins = PinnedDeviceKeys::default();
    bob_pins
        .accept(&identity.signing_keypair().public_key(), &initial_broadcast)
        .expect("Bob accepts [Phone, Tablet]");
    assert!(bob_pins.pinned(&tablet.device_id).is_some());

    // Alice adds pending Laptop and revokes Tablet.
    reg.add_device(laptop.clone(), identity.signing_keypair())
        .expect("add pending laptop");
    reg.revoke_device(&tablet.device_id, identity.signing_keypair(), NOW + 60)
        .expect("revoke tablet");

    let next_broadcast = RegistryBroadcast::signed_by_device(
        &reg,
        identity.signing_keypair(),
        phone.device_id,
        &phone_key,
        NOW + 60,
    );
    let roundtripped = RegistryBroadcast::from_json(&next_broadcast.to_json()).expect("parse");
    bob_pins
        .accept(&identity.signing_keypair().public_key(), &roundtripped)
        .expect("Bob accepts revocation while third device is pending");
    assert!(roundtripped.contains_device(&phone.device_id));
    assert!(!roundtripped.contains_device(&tablet.device_id));
    assert!(!roundtripped.contains_device(&laptop.device_id));
    assert_eq!(bob_pins.pinned(&laptop.device_id), None);
}

// @internal
#[test]
fn revoked_pending_device_is_never_learned_or_pinned_by_contacts() {
    let mut alice = met_then_linked_unwarmed(link_tablet);
    let tablet_id = device_id(&alice.tablet);
    let devices = alice.phone.list_devices().expect("devices");
    let tablet_idx = devices.iter().position(|d| !d.is_current).expect("tablet");
    assert!(devices[tablet_idx].is_pending);

    alice
        .phone
        .revoke_device(tablet_idx)
        .expect("revoke pending tablet before it ever starts");
    publish_registry(&alice.relays, &mut alice.phone);
    sync(&mut alice.bob);

    let bob_reg = alice
        .bob
        .storage()
        .device()
        .load_contact_device_registry(&alice.met.a_at_b)
        .expect("load")
        .expect("Bob holds registry");
    let bob_pins = alice
        .bob
        .storage()
        .device()
        .load_contact_device_pins(&alice.met.a_at_b)
        .expect("pins")
        .expect("Bob pins");
    assert!(!bob_reg.contains_device(&tablet_id));
    assert_eq!(bob_pins.pinned(&tablet_id), None);
}

// @internal
#[test]
fn pending_mark_survives_restart_until_first_signed_own_device_notice() {
    let relays = Relays::start();
    let phone_install = Install::new();
    let tablet_install = Install::new();
    let bob_install = Install::new();

    let (a_at_b, tablet_id) = {
        let mut phone = phone_install.open(&relays);
        let mut bob = bob_install.open(&relays);
        phone.create_identity("Alice").expect("alice");
        bob.create_identity("Bob").expect("bob");
        let met = cohort_meet(&phone, &bob, NOW);
        let mut tablet = tablet_install.open(&relays);
        link_tablet(&phone, &mut tablet);
        (met.a_at_b, device_id(&tablet))
    };

    // Reopen every install from disk: pending mark must persist across restarts.
    let mut phone = phone_install.open(&relays);
    let mut tablet = tablet_install.open(&relays);
    let mut bob = bob_install.open(&relays);

    assert!(
        own_registry(&phone)
            .find_device(&tablet_id)
            .unwrap()
            .pending,
        "phone must keep tablet pending across restart"
    );
    assert!(
        own_registry(&tablet)
            .find_device(&tablet_id)
            .unwrap()
            .pending,
        "tablet must keep itself pending across restart"
    );
    assert!(
        phone
            .list_devices()
            .expect("devices")
            .iter()
            .any(|d| !d.is_current && d.is_pending)
    );

    // Tablet publishes its first signed Rule E refresh -> phone activates it -> Bob pins it.
    publish(&relays, &mut tablet);
    publish_registry(&relays, &mut phone);
    sync(&mut bob);

    assert!(
        !own_registry(&phone)
            .find_device(&tablet_id)
            .unwrap()
            .pending
    );
    assert!(
        bob.notice_peer_devices(&a_at_b)
            .expect("peers")
            .contains(&tablet_id)
    );
}

// @internal
#[test]
fn forged_seed_holder_refresh_cannot_activate_pending_device() {
    let identity = Identity::create("Alice", NOW);
    let seed = *identity.master_seed();
    let phone_info = DeviceInfo::derive(&seed, DeviceNumber::from_u32(0), "Phone".into(), NOW);
    let tablet_info = DeviceInfo::derive(&seed, DeviceNumber::from_u32(1), "Tablet".into(), NOW);
    let phone_sign = SigningKeyPair::generate();
    let tablet_sign = SigningKeyPair::generate();
    let forger_sign = SigningKeyPair::generate();

    let (mut phone_sender, _) = open_own_directions(
        identity.signing_public_key(),
        phone_info.device_id(),
        phone_info.exchange_keypair(),
        tablet_info.device_id(),
        tablet_info.exchange_public_key(),
        NOW,
    )
    .expect("phone own dirs");
    let (_, mut forger_receiver) = open_own_directions(
        identity.signing_public_key(),
        tablet_info.device_id(),
        tablet_info.exchange_keypair(),
        phone_info.device_id(),
        phone_info.exchange_public_key(),
        NOW,
    )
    .expect("forger own dirs");

    // Seed holder produces a refresh signed by a forged key, not tablet_sign.
    let forger_auth = OwnDeviceAuth {
        identity_public: *identity.signing_public_key(),
        sender_device_id: *phone_info.device_id(),
        receiver_device_id: *tablet_info.device_id(),
        own_signing: Some(&forger_sign),
        peer_signing: phone_sign.public_key(),
    };
    let forged_notices = forger_receiver.write_own(NOW, &forger_auth);
    assert_eq!(forged_notices.len(), 2);

    let phone_auth = OwnDeviceAuth {
        identity_public: *identity.signing_public_key(),
        sender_device_id: *phone_info.device_id(),
        receiver_device_id: *tablet_info.device_id(),
        own_signing: Some(&phone_sign),
        peer_signing: tablet_sign.public_key(),
    };
    phone_sender.read_own(&forged_notices, NOW, &phone_auth);
    assert!(
        !phone_sender.kept_numbers().contains(&1),
        "forged refresh must not open epoch 1"
    );
}

// @internal
#[test]
fn pending_device_suppresses_outbound_contact_pushes_until_sibling_activates_it() {
    let mut alice = met_then_linked_unwarmed(link_tablet_with_the_phone_s_state);
    let tablet_id = device_id(&alice.tablet);

    // Tick 1 on pending tablet: tablet has Bob in contacts, must suppress
    // outbound `0x05` pushes while own.pending == true (Consult F2).
    publish(&alice.relays, &mut alice.tablet);
    assert!(
        own_registry(&alice.tablet)
            .find_device(&tablet_id)
            .unwrap()
            .pending
    );
    let outbox = alice
        .tablet
        .storage()
        .stream()
        .load_outbox()
        .expect("outbox");
    assert_eq!(
        outbox.len_for(&StreamDirectionId::Contact(device_id(&alice.bob))),
        0,
        "pending tablet must not enqueue outbound 0x05 contact pushes before activation"
    );

    // Phone reads tablet's Rule E refresh, activates tablet, and writes Rule E opening.
    publish(&alice.relays, &mut alice.phone);
    assert!(
        !own_registry(&alice.phone)
            .find_device(&tablet_id)
            .unwrap()
            .pending
    );

    // Tick 2 on tablet: tablet reads phone's verified Rule E opening, clears its
    // own pending flag, and can now push a valid broadcast naming itself.
    publish(&alice.relays, &mut alice.tablet);
    assert!(
        !own_registry(&alice.tablet)
            .find_device(&tablet_id)
            .unwrap()
            .pending,
        "tablet clears own pending flag upon verified sibling Rule E opening"
    );
    let broadcast = alice
        .tablet
        .own_registry_broadcast(alice.tablet.identity().expect("identity"))
        .expect("tablet broadcast");
    broadcast
        .verify_device_signed(
            &alice
                .tablet
                .identity()
                .unwrap()
                .signing_keypair()
                .public_key(),
        )
        .expect("activated tablet broadcast must pass verify_device_signed");
}

// @internal
#[test]
fn pending_activation_during_read_on_catchup_persists_and_pushes_next_minute() {
    // Consult F4: phone goes offline > 65 minutes (STEP_CHUNKS), tablet publishes
    // its first Rule E refresh at the end of that gap, phone's first sync spends
    // minute M's tick on the first 65 empty periods, then a same-minute `read_on`
    // catch-up activates tablet durably and the next minute pushes it to Bob.
    let mut alice = met_then_linked_unwarmed(link_tablet);
    let tablet_id = device_id(&alice.tablet);

    // Phone sets initial cursors while tablet is still pending.
    publish(&alice.relays, &mut alice.phone);
    assert!(
        own_registry(&alice.phone)
            .find_device(&tablet_id)
            .unwrap()
            .pending
    );

    // Advance 70 minutes (> STEP_CHUNKS = 65), then tablet publishes its refresh.
    alice.relays.clock.advance(Duration::from_secs(70 * 60));
    publish(&alice.relays, &mut alice.tablet);

    // First sync in minute M reads the first 65 empty periods (tablet still pending)
    // and spends minute M's write tick.
    sync(&mut alice.phone);
    assert!(
        own_registry(&alice.phone)
            .find_device(&tablet_id)
            .unwrap()
            .pending,
        "first step only covered the 65 empty periods before tablet's refresh"
    );

    // Advance 2 seconds (still SAME minute M): second sync runs `prepare::read_on`
    // (no write tick!), reads tablet's Rule E refresh, and activates tablet durably.
    alice.relays.clock.advance(Duration::from_secs(2));
    sync(&mut alice.phone);
    assert!(
        !own_registry(&alice.phone)
            .find_device(&tablet_id)
            .unwrap()
            .pending,
        "read_on must activate pending tablet durably without NoticeMoved"
    );

    // Next minute: phone pushes the activated registry to Bob; Bob was also
    // offline > 65 minutes so Bob needs two sync calls (initial + read_on) to
    // catch up past the 65 empty periods and read phone's push.
    alice.relays.clock.advance(Duration::from_secs(60));
    publish_registry(&alice.relays, &mut alice.phone);
    sync(&mut alice.bob);
    alice.relays.clock.advance(Duration::from_secs(2));
    sync(&mut alice.bob);
    assert!(
        alice
            .bob
            .notice_peer_devices(&alice.met.a_at_b)
            .expect("peers")
            .contains(&tablet_id),
        "Bob must pin tablet after phone pushes activated registry on the next minute"
    );
}

// @internal
#[test]
fn duress_mode_never_exposes_is_pending_on_linked_device() {
    let relays = Relays::start();
    let phone_install = Install::new();
    let tablet_install = Install::new();
    let mut phone = phone_install.open(&relays);
    phone.create_identity("Alice").expect("alice");
    let mut tablet = tablet_install.open(&relays);
    link_tablet(&phone, &mut tablet);

    // Before duress: tablet knows it is pending.
    let normal_list = tablet.list_devices().expect("normal devices");
    assert!(normal_list.iter().any(|d| d.is_current && d.is_pending));

    // Configure duress PIN on the pending tablet and authenticate under duress.
    tablet.setup_app_password(APP_PIN).expect("app pin");
    tablet
        .setup_duress_pin_with_biometric_unlock(DURESS_PIN)
        .expect("duress pin");
    tablet.authenticate(DURESS_PIN).expect("duress auth");

    let duress_list = tablet.list_devices().expect("duress devices");
    assert_eq!(duress_list.len(), 1);
    assert!(duress_list[0].is_current);
    assert!(
        !duress_list[0].is_pending,
        "duress mode must never reveal pending linked-device state (Consult F6)"
    );
}

// @internal
#[test]
fn review_f1_pending_tablet_cannot_revoke_only_active_sibling() {
    let alice = met_then_linked_unwarmed(link_tablet);
    let phone_idx = alice
        .tablet
        .list_devices()
        .expect("devices")
        .iter()
        .position(|d| !d.is_current)
        .expect("phone entry on tablet");

    let err = alice
        .tablet
        .revoke_device(phone_idx)
        .expect_err("pending tablet must not revoke the only active device able to activate it");
    assert!(
        err.to_string().contains("CannotRemoveLastDevice"),
        "expected CannotRemoveLastDevice, got {err}"
    );
    assert!(
        !own_registry(&alice.tablet)
            .find_device(&device_id(&alice.phone))
            .unwrap()
            .revoked
    );
}

// @internal
#[test]
fn review_f2_contact_device_learned_during_read_on_still_receives_card_edits() {
    let mut alice = met_then_linked_unwarmed(link_tablet_with_the_phone_s_state);
    let tablet_id = device_id(&alice.tablet);

    // Bob establishes initial cursors, then goes offline > 65 minutes (STEP_CHUNKS).
    publish(&alice.relays, &mut alice.bob);
    alice.relays.clock.advance(Duration::from_secs(70 * 60));

    // Tablet starts, phone activates tablet and finishes pushing its v+1 registry.
    publish(&alice.relays, &mut alice.tablet);
    publish_registry(&alice.relays, &mut alice.phone);

    // Bob syncs once (reads 65 empty periods, spends this minute's tick), then
    // 2s later runs same-minute `read_on` which receives Alice's registry adding tablet.
    sync(&mut alice.bob);
    alice.relays.clock.advance(Duration::from_secs(2));
    sync(&mut alice.bob);
    assert!(
        alice
            .bob
            .notice_peer_devices(&alice.met.a_at_b)
            .expect("peers")
            .contains(&tablet_id),
        "Bob must pin tablet during read_on"
    );

    // Next minute: Bob edits his card; his writer MUST open and schedule tablet
    // (must not permanently skip tablet due to orphan rows saved during read_on).
    alice.relays.clock.advance(Duration::from_secs(60));
    let mut card = alice.bob.own_card().expect("card").expect("bob card");
    let field = ContactField::new(FieldType::Email, "Email", "bob-read-on@example.invalid", 0);
    let fid = field.id().to_string();
    card.add_field(field).expect("add field");
    alice.bob.update_own_card(&card).expect("update card");
    alice
        .bob
        .set_contact_visibility_override(&alice.met.a_at_b, &fid, true)
        .expect("visibility");

    publish(&alice.relays, &mut alice.bob);
    // Tablet reads Bob's card edit directly (phone stays offline).
    sync(&mut alice.tablet);
    let tablet_bob_values: Vec<String> = alice
        .tablet
        .get_contact(&alice.met.b_at_a)
        .expect("lookup")
        .expect("bob on tablet")
        .card()
        .fields()
        .iter()
        .map(|f| f.value().to_string())
        .collect();
    assert_eq!(
        tablet_bob_values,
        vec!["bob-read-on@example.invalid".to_string()]
    );
}

// @internal
#[test]
fn review_f4_locked_receive_opening_activates_pending_tablet_after_unlock() {
    let relays = Relays::start();
    let phone_install = Install::new();
    let tablet_install = Install::new();
    let mut phone = phone_install.open(&relays);
    phone.create_identity("Alice").expect("alice");
    let mut tablet = tablet_install.open(&relays);
    link_tablet(&phone, &mut tablet);
    let tablet_id = device_id(&tablet);
    // Reopen tablet so `attach_background_receive_key` enrolls BRK on the linked identity.
    drop(tablet);
    let mut tablet = tablet_install.open(&relays);

    assert_eq!(
        tablet.biometric_unlock_check().unwrap(),
        BiometricUnlockOutcome::Unlocked
    );
    // Tablet publishes its first signed Rule E refresh and stores a locked-receive lease.
    publish(&relays, &mut tablet);
    // Phone reads tablet's refresh, activates tablet, and publishes its Rule E opening.
    publish(&relays, &mut phone);

    // Lock the tablet and let locked receive consume phone's Rule E opening.
    drop(tablet);
    let brk: [u8; 32] = tablet_install
        .keychain()
        .unwrap()
        .load_key("brk")
        .unwrap()
        .expect("BRK enrolled")
        .try_into()
        .unwrap();
    let locked_store = LockedReceiveStorage::open(
        tablet_install.dir.path().join("vauchi.db"),
        SymmetricKey::from_bytes(brk),
    )
    .unwrap()
    .with_clock(relays.clock.clone());
    let cfg = VauchiConfig::with_profile_directory(tablet_install.dir.path())
        .with_relay_url(relays.application.url())
        .with_ohttp_relay_url(relays.outer.url())
        .with_test_request_limit()
        .relay;
    let locked_outcome = receive_while_locked_with_ohttp_and_pacer(
        &locked_store,
        &cfg,
        relays.clock.clone(),
        OhttpClient::new(relays.outer.ohttp_key_config()).unwrap(),
        Arc::new(RequestPacer::ohttp_with(
            Arc::new(FakeMonotonicClock::new()),
            Arc::new(FakeSleeper::new()),
        )),
    )
    .expect("locked receive");
    assert!(matches!(locked_outcome, LockedRunOutcome::Received { .. }));
    drop(locked_store);

    // Unlock tablet and sync once with no new sibling traffic: persisted epoch >= 1
    // must still clear tablet's own pending flag.
    let mut tablet = tablet_install.open(&relays);
    publish(&relays, &mut tablet);
    assert!(
        !own_registry(&tablet)
            .find_device(&tablet_id)
            .unwrap()
            .pending,
        "persisted Rule E opening accepted during locked receive must activate tablet on unlock"
    );
}

// @internal
#[test]
fn review_f5_pending_tablet_refuses_in_person_exchange_and_broadcast_until_activated() {
    let mut alice = met_then_linked_unwarmed(link_tablet);
    let card = alice.tablet.own_card().expect("card").expect("own card");
    let identity = alice.tablet.identity().expect("identity");

    assert!(
        alice.tablet.cohort_exchange_session(&card).is_err(),
        "pending tablet must refuse starting an in-person cohort exchange"
    );
    assert!(
        alice.tablet.own_registry_broadcast(identity).is_err(),
        "pending tablet must refuse signing a contact broadcast that omits itself"
    );

    // Once activated (tablet refresh -> phone opening -> tablet reads opening), both succeed.
    publish(&alice.relays, &mut alice.tablet);
    publish(&alice.relays, &mut alice.phone);
    publish(&alice.relays, &mut alice.tablet);

    let identity = alice.tablet.identity().expect("identity");
    alice
        .tablet
        .own_registry_broadcast(identity)
        .expect("activated tablet broadcast succeeds")
        .verify_device_signed(&identity.signing_keypair().public_key())
        .expect("activated tablet broadcast verifies");
    alice
        .tablet
        .cohort_exchange_session(&card)
        .expect("activated tablet can start an in-person cohort exchange");
}

// @internal
#[test]
fn review_f6_read_on_activation_allows_third_same_minute_catchup_batch() {
    let mut alice = met_then_linked_unwarmed(link_tablet);
    let tablet_id = device_id(&alice.tablet);

    // Phone sets initial cursors while tablet is pending.
    publish(&alice.relays, &mut alice.phone);

    // Advance 70 minutes (into batch 2), tablet publishes refresh, then advance
    // another 70 minutes so total backlog exceeds 2 * 65 = 130 periods (3 batches).
    alice.relays.clock.advance(Duration::from_secs(70 * 60));
    publish(&alice.relays, &mut alice.tablet);
    alice.relays.clock.advance(Duration::from_secs(70 * 60));

    // Sync 1 (minute M): spends tick on batch 1 (65 empty periods); tablet still pending.
    sync(&mut alice.phone);
    assert!(
        own_registry(&alice.phone)
            .find_device(&tablet_id)
            .unwrap()
            .pending
    );

    // Sync 2 (same minute M, +2s): `read_on` processes batch 2 and activates tablet.
    alice.relays.clock.advance(Duration::from_secs(2));
    sync(&mut alice.phone);
    assert!(
        !own_registry(&alice.phone)
            .find_device(&tablet_id)
            .unwrap()
            .pending,
        "batch 2 read_on must activate tablet"
    );

    // Sync 3 (still SAME minute M, +2s): must continue draining batch 3 via
    // `read_on` instead of returning TooSoon/Deferred (Review F6).
    alice.relays.clock.advance(Duration::from_secs(2));
    let third = sync(&mut alice.phone);
    assert!(
        matches!(third, VauchiSyncOutcome::Ok { .. }),
        "third same-minute catch-up batch must not defer after read_on activation: {third:?}"
    );
}
