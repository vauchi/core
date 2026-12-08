// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Removing my identity from this device: the device revokes itself, sends
//! that to my other devices in one sync outside the timing gate, then wipes
//! (vauchi/private#915, maintainer decisions 2026-10-29). Offline it stops
//! before wiping, so the user can try again or erase anyway; in duress
//! mode it is the emergency wipe and sends nothing.

use std::collections::BTreeSet;
use std::time::Duration;

use vauchi_core::api::{DeviceRemoval, Vauchi, VauchiConfig};
use vauchi_core::clock::Clock;
use vauchi_core::contact_card::{ContactField, FieldType};
use vauchi_core::crypto::SymmetricKey;
use vauchi_core::identity::{DeviceInfo, DeviceNumber, DeviceRegistry, Identity};
use vauchi_core::network::OhttpClient;
use vauchi_core::notice::stream::max_v2_payload_bytes;
use vauchi_core::storage::{SelfRemovalState, Storage};
use vauchi_core::sync::{FieldStamp, OwedPictureRef, PictureTarget, SyncItem};
use vauchi_protocol::ohttp_key::window_of;

use crate::common::mock_relay::MockRelay;
use crate::common::own_devices::{device_id, orchestrator, own_devices, publish};
use crate::common::relay_installs::{Install, Relays, sync};
use crate::common::request_limit::TestRequestLimit as _;
use crate::common::signed_gateway::{NOW, SignedGateway};
use vauchi_core_testkit::scenarios::duress_mode::worker::{link_device_named, link_tablet};

struct Phone {
    vauchi: Vauchi,
    _dir: tempfile::TempDir,
    outer: MockRelay,
}

/// My phone with a tablet linked to the same identity, reaching the relay
/// through `outer` when `online`.
fn phone_with_a_tablet(online: bool) -> Phone {
    phone_with_a_tablet_opts(online, false)
}

fn phone_with_a_tablet_opts(online: bool, offline_config: bool) -> Phone {
    let outer = MockRelay::start();
    outer.enable_ohttp_gateway(&SignedGateway::new(0x41), window_of(NOW));
    let application = MockRelay::start();
    let dir = tempfile::tempdir().expect("temp dir");
    let outer_url = if online {
        outer.url()
    } else {
        "http://127.0.0.1:9".into()
    };
    let mut config = VauchiConfig::with_profile_directory(dir.path())
        .with_storage_key(SymmetricKey::generate())
        .with_relay_url(application.url())
        .with_ohttp_relay_url(outer_url)
        .with_test_request_limit();
    config.offline = offline_config;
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
    // Activate the newly linked tablet and open the own-device epoch-1
    // channel (Slice 7 refuses removing the last active non-pending device,
    // and Rule E holds stream items until epoch 1 opens).
    for _ in 0..2 {
        let mark = relays.mark();
        sync(&mut tablet);
        relays.deliver_since(mark);
        let mark = relays.mark();
        sync(&mut phone);
        relays.deliver_since(mark);
    }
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

// @internal
#[test]
fn self_removal_state_survives_storage_rekey() {
    let old_key = SymmetricKey::generate();
    let new_key = SymmetricKey::generate();
    let mut storage = Storage::in_memory(old_key).expect("storage");
    let state = SelfRemovalState {
        revoked_registry_json: "{\"version\":2}".into(),
        revoked_version: 2,
        pending_seq: 7,
        target_siblings: vec![[0x42; 32]],
        relay_accepted: false,
        acked_siblings: BTreeSet::new(),
        forced_tick: Some(100),
        created_at: NOW,
    };
    storage
        .self_removal()
        .save(&state, NOW)
        .expect("save self_removal_state");
    storage.rekey(new_key).expect("rekey");
    let reloaded = storage
        .self_removal()
        .load()
        .expect("load after rekey")
        .expect("state present after rekey");
    assert_eq!(reloaded, state);
}

// @internal
#[test]
fn self_removal_in_already_used_tick_defers_without_overwriting_and_tells_next_tick() {
    let mut alice = phone_and_a_linked_tablet();
    let phone = this_device(&alice.phone);

    // Spend the current minute's normal cohort tick without advancing the clock.
    sync(&mut alice.phone);
    let before_same_min = alice.relays.mark();

    let before_ts = alice.relays.clock.unix_seconds();
    // MC-10 M12 (owner decision A2): self-removal in an already-used minute must
    // NOT issue a second gateway-visible batch or overwrite Plan 1's relay slots.
    let same_minute = alice
        .phone
        .remove_identity_from_this_device(false)
        .expect("same-minute self-removal returns OtherDevicesNotTold");
    assert_eq!(same_minute, DeviceRemoval::OtherDevicesNotTold);
    assert!(
        alice.phone.identity().is_some(),
        "phone must not wipe before the relay accepts its revocation"
    );
    // `deliver_stored_since` verifies 0 cohort writes and advances the clock by one 60s tick.
    assert_eq!(
        alice.relays.deliver_stored_since(before_same_min),
        [0, 0],
        "same-minute removal must emit zero extra cohort writes"
    );
    assert_eq!(
        alice.relays.clock.unix_seconds() - before_ts,
        60,
        "next removal attempt must run on the immediately following 60s tick"
    );

    // On the immediately following 60s tick, removal tells the sibling and wipes cleanly.
    let before_next_min = alice.relays.mark();
    let removal = alice
        .phone
        .remove_identity_from_this_device(false)
        .expect("next-minute self-removal");
    assert_eq!(removal, DeviceRemoval::OtherDevicesTold);
    assert!(alice.phone.identity().is_none(), "phone must be wiped");

    alice.relays.deliver_since(before_next_min);
    sync(&mut alice.tablet);
    assert_eq!(
        listed_active(&alice.tablet, &phone),
        Some(false),
        "tablet must learn of self-removal from the next minute's tick"
    );
}

// @internal
#[test]
fn self_removal_crash_recovery_resumes_after_offline_and_finishes_after_relay_accept() {
    let mut alice = phone_and_a_linked_tablet();
    let phone_prefix = this_device(&alice.phone);

    // 1. Simulate relay refusal (offline): removal stays durable and does not wipe.
    alice.relays.outer.queue_ohttp_action(
        "cohort_write",
        serde_json::json!({"status": "error", "error": "refused"}),
    );
    let offline = alice
        .phone
        .remove_identity_from_this_device(false)
        .expect("offline removal");
    assert_eq!(offline, DeviceRemoval::OtherDevicesNotTold);
    assert!(alice.phone.identity().is_some(), "phone kept while offline");
    assert!(
        alice
            .phone
            .has_pending_self_removal()
            .expect("pending check"),
        "pending self-removal must be durable"
    );

    // Reopen from disk to simulate app restart after offline stop.
    drop(alice.phone);
    alice.relays.clock.advance(Duration::from_secs(60));
    let mut reopened = alice._phone_install.open(&alice.relays);
    assert!(
        reopened
            .has_pending_self_removal()
            .expect("persisted across restart")
    );
    let before = alice.relays.mark();
    let resumed = reopened
        .resume_pending_self_removal(false)
        .expect("resume")
        .expect("had pending");
    assert_eq!(resumed, DeviceRemoval::OtherDevicesTold);
    assert!(reopened.identity().is_none(), "phone wiped on resume");
    alice.relays.deliver_since(before);
    sync(&mut alice.tablet);
    assert_eq!(listed_active(&alice.tablet, &phone_prefix), Some(false));

    // 2. Crash AFTER relay acceptance before local wipe: ordinary launch
    //    completes the wipe automatically without writing to the relay
    //    (Codex Review F5 / Redteam F5).
    let alice2 = phone_and_a_linked_tablet();
    let sr = SelfRemovalState {
        revoked_registry_json: alice2
            .phone
            .storage()
            .device()
            .load_device_registry()
            .expect("reg")
            .expect("present")
            .to_json(),
        revoked_version: 99,
        pending_seq: 1,
        target_siblings: vec![device_id(&alice2.tablet)],
        relay_accepted: true,
        acked_siblings: BTreeSet::new(),
        forced_tick: None,
        created_at: NOW,
    };
    alice2
        .phone
        .storage()
        .self_removal()
        .save(&sr, NOW)
        .expect("seed accepted crash state");
    let before_writes = alice2.relays.outer.ohttp_inner_requests().len();
    drop(alice2.phone);
    let reopened2 = alice2._phone_install.open(&alice2.relays);
    assert!(
        reopened2.identity().is_none(),
        "ordinary launch after relay_accepted=true must complete the wipe automatically"
    );
    assert_eq!(
        alice2.relays.outer.ohttp_inner_requests().len(),
        before_writes,
        "post-accept launch recovery must wipe without extra relay writes"
    );
}

// @internal
#[test]
fn self_removal_stated_limit_sibling_offline_past_relay_retention_does_not_learn() {
    // Stated limit (OQ4 / F6): `OtherDevicesTold` means the relay accepted the
    // revocation. A sibling offline past relay retention (21+ days) whose
    // period expired before it synced does not learn of the removal.
    let mut alice = phone_and_a_linked_tablet();
    let phone_prefix = this_device(&alice.phone);

    let removal = alice
        .phone
        .remove_identity_from_this_device(false)
        .expect("removal");
    assert_eq!(removal, DeviceRemoval::OtherDevicesTold);
    assert!(alice.phone.identity().is_none(), "phone is wiped");

    // Advance past 21-day relay retention without delivering the expired period.
    alice
        .relays
        .clock
        .advance(Duration::from_secs(22 * 24 * 3600));
    sync(&mut alice.tablet);
    assert_eq!(
        listed_active(&alice.tablet, &phone_prefix),
        Some(true),
        "sibling offline past relay retention does not learn of expired revocation"
    );
}

// @internal
#[test]
fn self_removal_reconciles_against_concurrent_registry_change_and_guards_last_device() {
    // Part A: phone fails offline while tablet revokes itself -> on retry phone
    // learns it is now the last active device and refuses with CannotRemoveLastDevice.
    let mut alice = phone_and_a_linked_tablet();
    alice.relays.outer.queue_ohttp_action(
        "cohort_write",
        serde_json::json!({"status": "error", "error": "refused"}),
    );
    assert_eq!(
        alice
            .phone
            .remove_identity_from_this_device(false)
            .expect("offline stop"),
        DeviceRemoval::OtherDevicesNotTold
    );
    alice.relays.clock.advance(Duration::from_secs(60));

    // Meanwhile tablet removes itself cleanly.
    let tablet_mark = alice.relays.mark();
    assert_eq!(
        alice
            .tablet
            .remove_identity_from_this_device(false)
            .expect("tablet removes itself"),
        DeviceRemoval::OtherDevicesTold
    );
    alice.relays.deliver_since(tablet_mark);

    // Phone retries: during sync it learns tablet left -> must NOT wipe last device!
    let err = alice
        .phone
        .remove_identity_from_this_device(false)
        .expect_err("must refuse removing the identity's last active device");
    assert!(
        err.to_string().contains("CannotRemoveLastDevice"),
        "expected CannotRemoveLastDevice, got {err}"
    );
    assert!(
        alice.phone.identity().is_some(),
        "last active device must stay alive"
    );

    // Part B: phone fails offline while tablet links a third device (laptop) ->
    // phone reconciles so laptop survives and is told too.
    let mut alice2 = phone_and_a_linked_tablet();
    let phone_prefix = this_device(&alice2.phone);
    alice2.relays.outer.queue_ohttp_action(
        "cohort_write",
        serde_json::json!({"status": "error", "error": "refused"}),
    );
    assert_eq!(
        alice2
            .phone
            .remove_identity_from_this_device(false)
            .expect("offline stop"),
        DeviceRemoval::OtherDevicesNotTold
    );
    alice2.relays.clock.advance(Duration::from_secs(60));

    let laptop_install = Install::new();
    let mut laptop = laptop_install.open(&alice2.relays);
    link_device_named(&alice2.tablet, &mut laptop, "Laptop");
    // Tablet shares the 3-device list with phone first, then laptop publishes
    // its first signed Rule E refresh so both tablet and phone activate laptop
    // and open epoch 1 toward it.
    publish(&alice2.relays, &mut alice2.tablet);
    publish(&alice2.relays, &mut alice2.phone);
    publish(&alice2.relays, &mut laptop);
    publish(&alice2.relays, &mut alice2.tablet);
    publish(&alice2.relays, &mut alice2.phone);
    publish(&alice2.relays, &mut laptop);

    let mark = alice2.relays.mark();
    let removal = alice2
        .phone
        .remove_identity_from_this_device(false)
        .expect("reconciled self-removal");
    assert_eq!(removal, DeviceRemoval::OtherDevicesTold);
    alice2.relays.deliver_since(mark);
    sync(&mut laptop);
    sync(&mut alice2.tablet);
    assert_eq!(
        listed_active(&laptop, &phone_prefix),
        Some(false),
        "concurrently linked laptop must survive and learn of phone's removal"
    );
    assert_eq!(listed_active(&alice2.tablet, &phone_prefix), Some(false));
}

// @internal
#[test]
fn compact_device_registry_changed_wire_fits_single_fast_record_for_two_devices_and_single_part_for_ten()
 {
    let identity = Identity::create("Alice", NOW);
    let seed = *identity.master_seed();
    let make_registry = |count: u32| {
        let mut reg = identity.initial_device_registry();
        for idx in 1..count {
            let mut entry = DeviceInfo::derive(
                &seed,
                DeviceNumber::from_u32(idx),
                format!("Device {idx}"),
                NOW,
            )
            .to_registered(&seed)
            .with_signing_key([idx as u8; 32]);
            entry.notice_cohort = Some(1);
            entry.notice_capability_version = 1;
            reg.add_device(entry, identity.signing_keypair())
                .expect("add");
        }
        reg
    };

    for (count, max_bytes) in [(2, 360usize), (5, 760usize), (10, 1_450usize)] {
        let reg = make_registry(count);
        let item = SyncItem::DeviceRegistryChanged {
            registry_json: reg.to_json(),
            version: reg.version(),
        };
        let encoded = item.encode_for_stream().expect("compact encode");
        assert!(
            encoded.len() <= max_bytes,
            "{count}-device compact wire must be <= {max_bytes} B, got {} B",
            encoded.len()
        );
        if count == 10 {
            let max_single = max_v2_payload_bytes(9).expect("cap");
            assert!(
                encoded.len() + 8 <= max_single,
                "10-device registry must fit a single-part V2 stream message"
            );
        }
        let decoded = SyncItem::decode_from_stream(&encoded).expect("compact decode");
        let SyncItem::DeviceRegistryChanged {
            registry_json,
            version,
        } = decoded
        else {
            panic!("expected DeviceRegistryChanged");
        };
        assert_eq!(version, reg.version());
        let roundtripped = DeviceRegistry::from_json(&registry_json).expect("json");
        assert!(
            roundtripped.verify(&identity.signing_keypair().public_key()),
            "roundtripped {count}-device registry signature must verify"
        );
    }

    // Legacy plain JSON DeviceRegistryChanged still decodes cleanly.
    let reg2 = make_registry(2);
    let legacy = SyncItem::DeviceRegistryChanged {
        registry_json: reg2.to_json(),
        version: reg2.version(),
    };
    let legacy_json = serde_json::to_vec(&legacy).expect("legacy json");
    let decoded_legacy = SyncItem::decode_from_stream(&legacy_json).expect("legacy decode");
    assert!(matches!(
        decoded_legacy,
        SyncItem::DeviceRegistryChanged { .. }
    ));
}

fn assert_device_keyed_state_pruned(host: &Vauchi, target: &[u8; 32], ctx: &str) {
    assert!(
        host.storage()
            .sync()
            .load_device_sync_state(target)
            .expect("state")
            .is_none(),
        "{ctx}: must delete device_sync_state"
    );
    assert!(
        host.storage()
            .sync()
            .load_pending_items_for_device(target)
            .expect("pending")
            .is_empty(),
        "{ctx}: must delete device_sync_pending"
    );
    assert!(
        host.storage()
            .sync()
            .load_sync_checkpoint(target)
            .expect("cp")
            .is_none(),
        "{ctx}: must delete device_sync_checkpoints"
    );
    assert!(
        host.storage()
            .owed_pictures()
            .list_active_host_owed(target)
            .expect("owed")
            .is_empty(),
        "{ctx}: must delete host_link_owed_pictures"
    );
    assert!(
        !host
            .storage()
            .stream()
            .load_outbox_snapshot()
            .expect("outbox")
            .outbox
            .own_device_directions()
            .contains(target),
        "{ctx}: must purge StreamOutbox own-device direction"
    );
    assert!(
        !host
            .storage()
            .stream()
            .load_own_sync_sender()
            .expect("sender")
            .singles
            .contains_key(target),
        "{ctx}: must prune OwnSyncSenderState peer"
    );
}

// @internal
#[test]
fn revoking_sibling_prunes_all_device_keyed_state_locally_and_on_sibling_adoption() {
    let devices = own_devices(2);
    let (phone, tablet, laptop) = (&devices[0], &devices[1], &devices[2]);
    let tablet_id = device_id(tablet);
    let laptop_id = device_id(laptop);

    // Seed per-device state across all device-keyed tables on both phone & laptop.
    for host in [phone, laptop] {
        host.add_own_field(ContactField::new(
            FieldType::Phone,
            "Phone",
            "+41 79 111 22 33",
            0,
        ))
        .expect("field");
        let owed = OwedPictureRef::from_bytes(
            PictureTarget::OwnCard,
            b"RIFF\x10\x00\x00\x00WEBPfake",
            FieldStamp {
                timestamp: NOW,
                device_id: tablet_id,
            },
        )
        .expect("owed ref");
        host.storage()
            .owed_pictures()
            .stage_host_owed(&tablet_id, &[owed], NOW)
            .expect("stage owed");
        host.storage()
            .owed_pictures()
            .activate_host_owed(&tablet_id, NOW)
            .expect("activate owed");
        host.storage()
            .sync()
            .save_sync_checkpoint(&tablet_id, &[], 0)
            .expect("checkpoint");
    }

    // 1. Local revocation on phone prunes all device-keyed state for tablet.
    phone.revoke_device(1).expect("phone revokes tablet");
    assert_device_keyed_state_pruned(phone, &tablet_id, "local revoke");
    assert!(
        !phone
            .storage()
            .sync()
            .load_pending_items_for_device(&laptop_id)
            .expect("laptop pending")
            .is_empty(),
        "active sibling laptop must retain its queued revocation item"
    );

    // 2. Sibling adoption (`Reconciled::Adopt`) on laptop prunes tablet's rows too.
    let updated_reg = phone
        .storage()
        .device()
        .load_device_registry()
        .expect("reg")
        .expect("present");
    laptop
        .apply_sync_items(vec![SyncItem::DeviceRegistryChanged {
            registry_json: updated_reg.to_json(),
            version: updated_reg.version(),
        }])
        .expect("laptop adopts revocation");
    assert_device_keyed_state_pruned(laptop, &tablet_id, "sibling adoption");
}

// @internal
#[test]
fn review_f2_redteam_f1_refused_write_still_enforces_last_device_guard_with_wipe_anyway() {
    let mut alice = phone_and_a_linked_tablet();
    let tablet_mark = alice.relays.mark();
    assert_eq!(
        alice
            .tablet
            .remove_identity_from_this_device(false)
            .expect("tablet leaves"),
        DeviceRemoval::OtherDevicesTold
    );
    alice.relays.deliver_since(tablet_mark);

    // Refuse phone's outbound write while phone still receives tablet's
    // departure during the read phase; wipe_if_not_told=true must NOT wipe the
    // last active device.
    alice.relays.outer.queue_ohttp_action(
        "cohort_write",
        serde_json::json!({"status": "error", "error": "refused"}),
    );
    let err = alice
        .phone
        .remove_identity_from_this_device(true)
        .expect_err("must refuse wiping last active device even on send failure");
    assert!(
        err.to_string().contains("CannotRemoveLastDevice"),
        "expected CannotRemoveLastDevice, got {err}"
    );
    assert!(
        alice.phone.identity().is_some(),
        "last active device must survive"
    );
}

// @internal
#[test]
fn review_f3_same_minute_retry_never_overwrites_already_written_revocation_records() {
    // Part A (Codex Review F3): offline stage -> ordinary sync publishes it in
    // minute M -> same-minute resume wipes without overwriting minute M's slots.
    let mut alice = phone_and_a_linked_tablet();
    let phone_prefix = this_device(&alice.phone);
    alice.relays.outer.queue_ohttp_action(
        "cohort_write",
        serde_json::json!({"status": "error", "error": "refused"}),
    );
    assert_eq!(
        alice
            .phone
            .remove_identity_from_this_device(false)
            .expect("offline stage"),
        DeviceRemoval::OtherDevicesNotTold
    );
    alice.relays.clock.advance(Duration::from_secs(60));
    let before_ordinary = alice.relays.mark();
    sync(&mut alice.phone);
    let after_ordinary = alice.relays.outer.ohttp_inner_requests().len();

    let resumed = alice
        .phone
        .resume_pending_self_removal(false)
        .expect("resume")
        .expect("pending");
    assert_eq!(resumed, DeviceRemoval::OtherDevicesTold);
    assert!(alice.phone.identity().is_none(), "phone wiped");
    assert_eq!(
        alice.relays.outer.ohttp_inner_requests().len(),
        after_ordinary,
        "must not issue a replacement batch over already-published revocation slots"
    );
    alice.relays.deliver_since(before_ordinary);
    sync(&mut alice.tablet);
    assert_eq!(listed_active(&alice.tablet, &phone_prefix), Some(false));

    // Part B (Codex Redteam F3 / Review F8): a 3-record revocation (8 revoked
    // historical entries + 2 active) writes records 0 & 1 on tick 1
    // (OtherDevicesNotTold); a same-minute retry MUST defer (0 writes) rather
    // than replacing tick 1's slots, and the next minute finishes record 2.
    let mut alice2 = phone_and_a_linked_tablet();
    let phone2_prefix = this_device(&alice2.phone);
    let identity2 = alice2.phone.identity().expect("identity");
    let seed2 = *identity2.master_seed();
    let mut reg2 = alice2
        .phone
        .storage()
        .device()
        .load_own_device_registry(identity2)
        .expect("reg")
        .expect("present");
    for idx in 2..10u32 {
        let mut entry = DeviceInfo::derive(
            &seed2,
            DeviceNumber::from_u32(idx),
            format!("Historical Device Number {idx:02} With Long Name"),
            NOW,
        )
        .to_registered(&seed2)
        .with_signing_key([idx as u8; 32]);
        entry.notice_cohort = Some(1);
        entry.notice_capability_version = 1;
        let id = entry.device_id;
        reg2.add_device(entry, identity2.signing_keypair())
            .expect("add");
        reg2.revoke_device(&id, identity2.signing_keypair(), NOW + 1)
            .expect("revoke historical");
    }
    alice2
        .phone
        .storage()
        .device()
        .save_device_registry(&reg2)
        .expect("save 10-entry registry");
    alice2
        .tablet
        .storage()
        .device()
        .save_device_registry(&reg2)
        .expect("save 10-entry registry on tablet");

    let tick1_mark = alice2.relays.mark();
    let first = alice2
        .phone
        .remove_identity_from_this_device(false)
        .expect("tick 1 of 3-record revocation");
    assert_eq!(
        first,
        DeviceRemoval::OtherDevicesNotTold,
        "3-record revocation needs 2 FAST ticks; tick 1 must not falsely claim told"
    );
    let after_tick1 = alice2.relays.outer.ohttp_inner_requests().len();

    // Same-minute retry MUST defer (0 new writes) so records 0 & 1 survive!
    let same_min_retry = alice2
        .phone
        .remove_identity_from_this_device(false)
        .expect("same-minute retry");
    assert_eq!(same_min_retry, DeviceRemoval::OtherDevicesNotTold);
    assert_eq!(
        alice2.relays.outer.ohttp_inner_requests().len(),
        after_tick1,
        "same-minute retry must not replace tick 1's partial revocation records"
    );

    // Deliver tick 1 (advances 1 minute), then tick 2 finishes record 2 and wipes.
    alice2.relays.deliver_since(tick1_mark);
    let tick2_mark = alice2.relays.mark();
    let second = alice2
        .phone
        .remove_identity_from_this_device(false)
        .expect("tick 2 completes 3-record revocation");
    assert_eq!(second, DeviceRemoval::OtherDevicesTold);
    assert!(alice2.phone.identity().is_none(), "phone wiped on tick 2");
    alice2.relays.deliver_since(tick2_mark);
    sync(&mut alice2.tablet);
    assert_eq!(
        listed_active(&alice2.tablet, &phone2_prefix),
        Some(false),
        "tablet must reassemble the 2-tick 3-record revocation cleanly"
    );
}

// @internal
#[test]
fn review_f6_remote_wipe_during_failed_self_removal_sync_still_wipes() {
    let mut alice = phone_and_a_linked_tablet();
    // Tablet queues WipeThisDevice and delivers it on the relay.
    alice
        .tablet
        .schedule_identity_deletion(vauchi_core::api::DeletionChoice {
            erase_guardian_set: false,
            wipe_other_devices: true,
        })
        .expect("schedule deletion");
    let mark = alice.relays.mark();
    assert!(
        alice
            .tablet
            .tell_other_devices_to_wipe()
            .expect("tablet tells phone to wipe")
    );
    alice.relays.deliver_since(mark);

    // Phone refuses outbound cohort write, then tries self-removal with
    // wipe_if_not_told=false: received WipeThisDevice must still wipe immediately.
    alice.relays.outer.queue_ohttp_action(
        "cohort_write",
        serde_json::json!({"status": "error", "error": "refused"}),
    );
    let outcome = alice
        .phone
        .remove_identity_from_this_device(false)
        .expect("remote wipe applies during removal sync");
    assert_eq!(outcome, DeviceRemoval::Wiped);
    assert!(alice.phone.identity().is_none(), "phone must be wiped");
    assert!(alice.phone.was_wiped_by_another_device());
}

// @internal
#[test]
fn review_f7_redteam_f6_stale_orchestrator_handle_cannot_recreate_revoked_queue() {
    let devices = own_devices(2);
    let (phone, tablet, laptop) = (&devices[0], &devices[1], &devices[2]);
    let tablet_id = device_id(tablet);
    let laptop_id = device_id(laptop);

    // Retain an orchestrator handle loaded BEFORE revocation.
    let mut stale_orch = orchestrator(phone);
    phone.revoke_device(1).expect("revoke tablet");

    // Recording a new change through the pre-revocation handle must NOT
    // recreate `device_sync_pending` rows for the revoked tablet.
    stale_orch
        .record_local_change(SyncItem::OwnDisplayNameChanged {
            display_name: "Alice Renamed".into(),
            timestamp: NOW + 10,
        })
        .expect("record change via stale handle");
    assert!(
        phone
            .storage()
            .sync()
            .load_pending_items_for_device(&tablet_id)
            .expect("tablet pending")
            .is_empty(),
        "revoked tablet's persisted queue must stay empty after stale-handle edit"
    );
    assert!(
        phone
            .storage()
            .sync()
            .load_pending_items_for_device(&laptop_id)
            .expect("laptop pending")
            .iter()
            .any(|(_, item, _)| matches!(item, SyncItem::OwnDisplayNameChanged { .. })),
        "active laptop must still receive the edit"
    );
}

// @internal
#[test]
fn review_kimi_f6_offline_config_refuses_network_even_with_cached_ohttp_key() {
    let mut phone = phone_with_a_tablet_opts(true, true);
    let before = phone.outer.received().len();
    let outcome = phone
        .vauchi
        .remove_identity_from_this_device(false)
        .expect("offline removal");
    assert_eq!(outcome, DeviceRemoval::OtherDevicesNotTold);
    assert_eq!(
        phone.outer.received().len(),
        before,
        "offline config must make zero relay requests even with a cached OHTTP key"
    );
    assert!(phone.vauchi.identity().is_some());
}
