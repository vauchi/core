// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The recovered owner's linked devices share the rekey (vauchi/private#796,
//! D26): a device linked while contacts still wait gets the waiting list,
//! each offer's exchange key, the proof and the old seed, so it can offer,
//! complete and sign continuations as the phone does; a rekey one device
//! completes reaches the others with the new shared key.

use std::sync::Arc;
use std::time::SystemTime;

use vauchi_core::api::RekeyAnswerTaken;
use vauchi_core::api::sync::DeviceSyncOrchestrator;
use vauchi_core::clock::FakeClock;
use vauchi_core::identity::{DeviceNumber, DeviceRegistry};
use vauchi_core::sync::device_sync::{
    DeviceLinkIntent, RecoveryRekeySyncData, RekeySettledSyncData, RekeyWaitingSyncData, SyncItem,
};
use vauchi_core::{Identity, Vauchi};

use crate::common::device_sync::{
    apply_link_snapshot, full_sync_json_of, journal_for_tablet, link_tablet,
    tablet_joined_by_full_sync,
};
use crate::common::recovered_phone::{World, recovered};

/// Alice's restored phone, its offers made, before anyone answered.
fn restored_and_offered() -> World {
    let clock = Arc::new(FakeClock::new(SystemTime::now()));
    let mut phone = Vauchi::in_memory_with_clock(clock).unwrap();
    phone.create_identity("Alice, new phone").unwrap();
    let world = recovered(phone, None, 3);
    world.phone.restore_from_returned_backups(None).unwrap();
    world.phone.rekey_offer_deliveries().unwrap();
    world
}

fn offer_blobs(device: &Vauchi) -> Vec<(String, Vec<u8>)> {
    device
        .rekey_offer_deliveries()
        .unwrap()
        .into_iter()
        .map(|delivery| (delivery.contact_id, delivery.blob))
        .collect()
}

fn offer_to_dave(world: &World) -> Vec<u8> {
    offer_blobs(&world.phone)
        .into_iter()
        .find(|(contact_id, _)| contact_id == &world.dave_id)
        .unwrap()
        .1
}

// @internal
#[test]
fn a_device_linked_while_contacts_wait_makes_the_phones_offers() {
    let world = restored_and_offered();

    let tablet = tablet_joined_by_full_sync(&world.phone);

    assert_eq!(
        tablet.rekey_waiting().unwrap(),
        world.phone.rekey_waiting().unwrap()
    );
    assert_eq!(offer_blobs(&tablet), offer_blobs(&world.phone));
}

// @internal
#[test]
fn a_device_linked_while_contacts_wait_never_gets_the_old_seed() {
    let world = restored_and_offered();
    assert!(
        world
            .phone
            .storage()
            .recovery()
            .load_old_identity_seed()
            .unwrap()
            .is_some()
    );

    let tablet = tablet_joined_by_full_sync(&world.phone);

    assert!(
        tablet
            .storage()
            .recovery()
            .load_old_identity_seed()
            .unwrap()
            .is_none(),
        "the old key stays on the device that restored it (owner decision 2026-11-03)"
    );
}

// @internal
#[test]
fn the_linked_device_completes_with_an_answer_the_phone_did_not_fetch() {
    let world = restored_and_offered();
    let tablet = tablet_joined_by_full_sync(&world.phone);
    let offer = offer_to_dave(&world);
    let dave = world.dave.vauchi();
    world.dave_takes_as_authorized(&offer);
    let answer = dave.rekey_answer_deliveries().unwrap()[0].blob.clone();

    let taken = tablet.take_rekey_answer(&answer).unwrap();

    assert_eq!(
        taken,
        RekeyAnswerTaken::Completed {
            contact_id: world.dave_id.clone()
        }
    );
}

// @internal
#[test]
fn a_rekey_one_device_completes_reaches_the_others_with_the_new_shared_key() {
    let world = restored_and_offered();
    let tablet = tablet_joined_by_full_sync(&world.phone);
    let (registry, tablet_id) = link_tablet(&world.phone);
    let offer = offer_to_dave(&world);
    let dave = world.dave.vauchi();
    world.dave_takes_as_authorized(&offer);
    let answer = dave.rekey_answer_deliveries().unwrap()[0].blob.clone();
    world.phone.take_rekey_answer(&answer).unwrap();
    let journal = journal_for_tablet(&world.phone, registry, &tablet_id);

    tablet.apply_sync_items(journal).unwrap();

    let at_phone = world.phone.get_contact(&world.dave_id).unwrap().unwrap();
    let at_tablet = tablet.get_contact(&world.dave_id).unwrap().unwrap();
    assert_eq!(
        at_tablet.shared_key().unwrap().as_bytes(),
        at_phone.shared_key().unwrap().as_bytes()
    );
    assert!(
        !tablet
            .rekey_pending_contacts()
            .unwrap()
            .contains(&world.dave_id)
    );
    assert!(
        offer_blobs(&tablet)
            .iter()
            .all(|(contact_id, _)| contact_id != &world.dave_id),
        "no more offers to a contact already moved"
    );
}

// @internal
#[test]
fn a_settled_rekey_for_a_contact_not_waiting_changes_nothing() {
    let world = restored_and_offered();
    let dave = world.dave.vauchi();
    let alice_at_dave = world.dave.sharer_id().to_string();
    let before = dave.get_contact(&alice_at_dave).unwrap().unwrap();

    let applied = dave.apply_sync_items(vec![SyncItem::RekeySettled {
        settled: RekeySettledSyncData {
            contact_id: alice_at_dave.clone(),
            shared_key: [9u8; 32],
        },
        timestamp: 1,
    }]);

    assert_eq!(applied.unwrap(), 1, "accepted, and nothing to do");
    let after = dave.get_contact(&alice_at_dave).unwrap().unwrap();
    assert_eq!(
        after.shared_key().unwrap().as_bytes(),
        before.shared_key().unwrap().as_bytes()
    );
}

// @internal
#[test]
fn a_link_whose_rekey_state_carries_a_short_exchange_key_fails_and_keeps_nothing() {
    let world = restored_and_offered();
    let identity = world.phone.identity().unwrap();
    let seed = *identity.master_seed();
    let now = world.phone.storage().clock().unix_seconds();
    let phone_device = identity.create_device_info(now);
    let registry = DeviceRegistry::new(
        phone_device.to_registered(&seed),
        identity.signing_keypair(),
    );
    let mut payload =
        DeviceSyncOrchestrator::new(world.phone.storage(), phone_device, registry.clone())
            .create_full_sync_payload(DeviceLinkIntent::AddDevice)
            .unwrap();
    let waiting = &mut payload.recovery_rekey.as_mut().unwrap().waiting;
    let offered = waiting
        .iter_mut()
        .find(|waiting| waiting.exchange_secret.is_some())
        .unwrap();
    offered.exchange_secret = Some(vec![7u8; 31]);
    let tablet = Vauchi::in_memory().unwrap();
    let tablet_device = Identity::from_device_link(
        seed,
        "Alice".into(),
        DeviceNumber::from_u32(1),
        "Alice tablet".into(),
        now,
    )
    .create_device_info(now);

    let linked = DeviceSyncOrchestrator::new(tablet.storage(), tablet_device, registry)
        .apply_full_sync(payload);

    assert!(linked.is_err());
    assert!(
        tablet
            .storage()
            .recovery()
            .rekey_pending()
            .unwrap()
            .is_empty()
    );
}

// @internal
#[test]
fn the_rekey_state_keeps_its_exchange_keys_out_of_debug_output() {
    let state = RecoveryRekeySyncData {
        waiting: vec![RekeyWaitingSyncData {
            contact_id: "c1".into(),
            restored_at: 5,
            met_again: false,
            exchange_secret: Some(vec![203u8; 32]),
            offer_sent_at: None,
        }],
        own_proof: None,
    };

    let shown = format!("{state:?}");

    assert!(!shown.contains("203"), "{shown}");
}

// Review F7 / red-team F6: a recovery rekey settled on the phone must be
// cleared on the tablet when a newer snapshot is reapplied, whether other
// contacts still wait or none remain.
// @internal
#[test]
fn reapplying_a_snapshot_clears_a_rekey_the_phone_settled() {
    let world = restored_and_offered();
    let tablet = tablet_joined_by_full_sync(&world.phone);
    assert!(
        tablet
            .rekey_pending_contacts()
            .unwrap()
            .contains(&world.dave_id)
    );

    let offer = offer_to_dave(&world);
    let dave = world.dave.vauchi();
    world.dave_takes_as_authorized(&offer);
    let answer = dave.rekey_answer_deliveries().unwrap()[0].blob.clone();
    world.phone.take_rekey_answer(&answer).unwrap();
    assert!(
        !world
            .phone
            .rekey_pending_contacts()
            .unwrap()
            .contains(&world.dave_id)
    );

    apply_link_snapshot(&world.phone, &tablet, &full_sync_json_of(&world.phone)).unwrap();

    assert_eq!(
        tablet.rekey_pending_contacts().unwrap(),
        world.phone.rekey_pending_contacts().unwrap(),
        "Dave's settled rekey must no longer be pending on the tablet"
    );
    assert!(
        offer_blobs(&tablet)
            .iter()
            .all(|(contact_id, _)| contact_id != &world.dave_id),
        "no stale offer remains for Dave after reapply"
    );

    // Also cover the `recovery_rekey: None` case when the last pending rekey settles.
    for remaining in world.phone.rekey_pending_contacts().unwrap() {
        world
            .phone
            .storage()
            .recovery()
            .clear_rekey_pending(&remaining)
            .unwrap();
    }
    assert!(world.phone.rekey_pending_contacts().unwrap().is_empty());

    apply_link_snapshot(&world.phone, &tablet, &full_sync_json_of(&world.phone)).unwrap();

    assert_eq!(
        tablet.rekey_pending_contacts().unwrap(),
        Vec::<String>::new(),
        "when no contact awaits rekey on the phone, none may remain on the tablet"
    );
}
