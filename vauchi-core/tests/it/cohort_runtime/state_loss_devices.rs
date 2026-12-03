// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Paths on main that give two writers, or one writer twice, the same
//! device keys while a contact's shared key stays (vauchi/private#1492):
//! linking from two devices of one identity, re-linking a revoked device,
//! and a profile rolled back to an older copy of its files.

use std::time::{Duration, Instant};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use vauchi_core::Vauchi;
use vauchi_core::api::sync::DeviceSyncOrchestrator;
use vauchi_core::exchange::{DeviceLinkQR, DeviceLinkResponder, ProximityProof};
use vauchi_core::notice::direction::week;
use vauchi_core::sync::DeviceLinkIntent;

use super::state_loss::warmed;
use super::state_loss_reuse::{exchange_key, repeats, reused_addresses, seed_addresses};
use super::state_loss_world::{ALICE, BOB};
use crate::common::cohort_relay::cohort_meet;
use crate::common::relay_installs::{Install, Relays};
use crate::common::signed_gateway::NOW;

/// Minutes each linked device syncs in the link test.
const LINKED_MINUTES: usize = 4;

/// `from` links `new` under `name`, carrying its state, as the testkit's
/// `link_tablet_with_the_phone_s_state` does for one name.
fn link(from: &Vauchi, new: &mut Vauchi, name: &str) {
    let identity = from.identity().unwrap();
    let registry = from
        .storage()
        .device()
        .load_device_registry_if_own(identity)
        .unwrap()
        .unwrap();
    let state =
        DeviceSyncOrchestrator::new(from.storage(), identity.create_device_info(NOW), registry)
            .create_full_sync_payload(DeviceLinkIntent::AddDevice)
            .unwrap()
            .to_json();
    let initiator = from.device_link_initiator().unwrap();
    let qr = DeviceLinkQR::from_data_string(&initiator.qr().to_data_string()).unwrap();
    let mut responder = DeviceLinkResponder::from_qr(qr, name.into(), NOW).unwrap();
    let request = responder.create_request(NOW).unwrap();
    let (confirmation, request) = initiator.prepare_confirmation(&request).unwrap();
    let proof = ProximityProof::manual_confirmation(
        initiator.qr().link_key(),
        &confirmation.confirmation_code,
        NOW,
    );
    let (response, registry, _) = initiator
        .confirm_link_with_sync(&request, &state, &proof, NOW)
        .unwrap();
    DeviceSyncOrchestrator::persist_device_registry_change(
        from.storage(),
        identity,
        &registry,
        NOW,
    )
    .unwrap();
    let response = responder.process_response(&response).unwrap();
    new.adopt_device_link_response(&response, name.into())
        .unwrap();
}

/// A record as written: its clear 16 bytes and the whole record.
type Record = ([u8; 16], Vec<u8>);

/// `client` syncs once; its result and the records it wrote.
fn sync_and_capture(relays: &Relays, client: &mut Vauchi) -> (String, Vec<Record>) {
    let mark = relays.mark();
    client.set_next_sync_allowed(Instant::now());
    let result = format!("{:?}", client.sync().map(|_| ()));
    let device = STANDARD.encode(client.identity().unwrap().device_id());
    let writes = relays.outer.ohttp_inner_requests()[mark..]
        .iter()
        .map(|bytes| serde_json::from_slice::<serde_json::Value>(bytes).unwrap())
        .filter(|request| request["action"] == "cohort_write" && request["device"] == device)
        .map(|request| {
            let record = STANDARD
                .decode(request["record"].as_str().unwrap())
                .unwrap();
            (record[..16].try_into().unwrap(), record)
        })
        .collect();
    (result, writes)
}

fn opened(relays: &Relays, name: &str) -> (Install, Vauchi) {
    let install = Install::new();
    let mut client = install.open(relays);
    if !name.is_empty() {
        client.create_identity(name).unwrap();
    }
    (install, client)
}

// @internal
#[test]
fn two_devices_linked_from_different_devices_of_one_identity_seal_at_no_address_twice() {
    let relays = Relays::start();
    let (_phone_install, phone) = opened(&relays, "Alice");
    let (_bob_install, bob) = opened(&relays, "Bob");
    let met = cohort_meet(&phone, &bob, NOW);
    let (_tablet_install, mut tablet) = opened(&relays, "");
    link(&phone, &mut tablet, "Tablet");
    let (_watch_install, mut watch) = opened(&relays, "");
    link(&phone, &mut watch, "Watch");
    let (_laptop_install, mut laptop) = opened(&relays, "");
    link(&tablet, &mut laptop, "Laptop");
    let (mut by_watch, mut by_laptop) = (Vec::new(), Vec::new());
    let mut results = Vec::new();
    for _ in 0..LINKED_MINUTES {
        let (watch_result, written) = sync_and_capture(&relays, &mut watch);
        by_watch.extend(written);
        relays.clock.advance(Duration::from_secs(60));
        let (laptop_result, written) = sync_and_capture(&relays, &mut laptop);
        by_laptop.extend(written);
        relays.clock.advance(Duration::from_secs(60));
        results.push((watch_result, laptop_result));
    }
    let shared = *laptop
        .get_contact(&met.b_at_a)
        .unwrap()
        .unwrap()
        .shared_key()
        .unwrap()
        .as_bytes();
    let named = seed_addresses(
        &shared,
        &exchange_key(&laptop),
        &exchange_key(&bob),
        week(NOW)..=week(NOW),
    );
    let all_synced = results
        .iter()
        .all(|(watch, laptop)| watch == "Ok(())" && laptop == "Ok(())");
    assert!(
        all_synced && !by_watch.is_empty() && !by_laptop.is_empty(),
        "both linked devices must sync and write, or the scan proves nothing: records written by the watch {}, by the laptop {}; syncs {results:?}",
        by_watch.len(),
        by_laptop.len()
    );
    let early: Vec<_> = by_watch.iter().map(|(t, r)| (t, r.as_slice())).collect();
    let late: Vec<_> = by_laptop.iter().map(|(t, r)| (t, r.as_slice())).collect();
    assert_eq!(
        repeats(&named, &early, &late),
        Vec::<String>::new(),
        "watch and laptop share a device id: {}; syncs {results:?}",
        watch.identity().unwrap().device_id() == laptop.identity().unwrap().device_id()
    );
}

// @internal
#[test]
fn a_device_linked_again_after_its_revocation_is_a_new_device_with_new_seed_epochs() {
    let relays = Relays::start();
    let (_phone_install, phone) = opened(&relays, "Alice");
    let (_bob_install, bob) = opened(&relays, "Bob");
    cohort_meet(&phone, &bob, NOW);
    let (_first_install, mut first) = opened(&relays, "");
    link(&phone, &mut first, "Tablet");
    let revoked = (*first.identity().unwrap().device_id(), exchange_key(&first));
    phone.revoke_device(1).unwrap();
    let (_again_install, mut again) = opened(&relays, "");
    link(&phone, &mut again, "Tablet");
    assert_ne!(
        (*again.identity().unwrap().device_id(), exchange_key(&again)),
        revoked
    );
}

/// Copies the files of the profile directory `from` into `to`.
fn copy_files(from: &std::path::Path, to: &std::path::Path) {
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_file() {
            std::fs::copy(entry.path(), to.join(entry.file_name())).unwrap();
        }
    }
}

/// Replaces the files of the profile directory `dir` with those in `saved`.
fn put_back(saved: &std::path::Path, dir: &std::path::Path) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_file() {
            std::fs::remove_file(entry.path()).unwrap();
        }
    }
    copy_files(saved, dir);
}

/// Alice's files are put back to a copy taken three rounds earlier, as
/// restoring an older backup of the app's files would; her keychain stays as
/// it was, as it does on a phone.
// @internal
#[test]
#[ignore = "vauchi/private#1492: SECURITY, single-use keys used twice: a profile whose files are put back to a copy taken three rounds earlier, its keychain kept, goes on syncing: every sync of Alice after her files were put back must be refused: [Ok(()), Ok(()), Ok(()), Ok(()), Ok(()), Ok(())] (3 of 3 runs); without that check her scan finds seed epoch chain position 4 (a different record)"]
fn a_profile_put_back_to_an_older_copy_of_its_files_seals_at_no_address_twice() {
    let mut world = warmed();
    let saved = tempfile::tempdir().unwrap();
    world.with_closed(ALICE, |dir| copy_files(dir, saved.path()));
    let from = [world.written[ALICE].len(), world.written[BOB].len()];
    world.edit(ALICE);
    world.edit(BOB);
    for _ in 0..3 {
        let [alice, bob] = world.round();
        alice.unwrap();
        bob.unwrap();
    }
    world.with_closed(ALICE, |dir| put_back(saved.path(), dir));
    let put_back_at = [world.written[ALICE].len(), world.written[BOB].len()];
    let mut alice = Vec::new();
    for round in 0..6 {
        if round % 3 == 0 {
            world.edit(ALICE);
            world.edit(BOB);
        }
        let [alice_result, bob_result] = world.round();
        alice.push(alice_result.map(|_| ()));
        bob_result.unwrap();
    }
    // TODO(vauchi/private#1492): name the typed refusal once slice 2 adds it.
    assert!(
        alice.iter().all(Result::is_err),
        "every sync of Alice after her files were put back must be refused: {alice:?}"
    );
    assert_eq!(
        world.wrote_since(ALICE, put_back_at[ALICE]),
        0,
        "Alice must write nothing once refused"
    );
    assert!(
        world.wrote_since(BOB, put_back_at[BOB]) > 0,
        "Bob must go on writing, or the scan of his records proves nothing"
    );
    assert_eq!(
        [
            reused_addresses(&world, ALICE, from[ALICE]),
            reused_addresses(&world, BOB, from[BOB])
        ],
        [Vec::<String>::new(), Vec::new()]
    );
}
