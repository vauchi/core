// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A profile with an app password stays sealed until the real unlock
//! (vauchi/private#1503): the foreground holds a closed stand-in, so
//! nothing reached through it, the raw handles included, holds anything of
//! the profile.

#![cfg(all(feature = "network-http", feature = "testing"))]

use vauchi_core::api::{AuthMode, Vauchi};
use vauchi_core::clock::Clock as _;
use vauchi_core::sync::SyncItem;

use crate::common::cohort_relay::cohort_meet;
use crate::common::relay_installs::{Install, Relays, sync};

pub(crate) const APP_PASSWORD: &str = "correct-horse-battery-staple-seal";
pub(crate) const ALICE: &str = "Alice Sealmarker";
pub(crate) const BOB: &str = "Bob Sealcontact";
pub(crate) const DURESS_PIN: &str = "481516";

/// Alice on a file-backed install, met with Bob, with an app password,
/// opened again as the app opens her after a restart.
pub(crate) struct Reopened {
    pub(crate) relays: Relays,
    pub(crate) install: Install,
    pub(crate) alice: Vauchi,
    pub(crate) public_id: String,
    pub(crate) bob_at_alice: String,
    _bob_install: Install,
}

pub(crate) fn reopened() -> Reopened {
    reopened_after(|alice| alice.setup_app_password(APP_PASSWORD).unwrap())
}

/// As [`reopened`], with `secure` setting the credentials before the restart.
pub(crate) fn reopened_after(secure: impl FnOnce(&mut Vauchi)) -> Reopened {
    let relays = Relays::start();
    let install = Install::new();
    let bob_install = Install::new();
    let mut alice = install.open(&relays);
    alice.create_identity(ALICE).unwrap();
    let mut bob = bob_install.open(&relays);
    bob.create_identity(BOB).unwrap();
    let bob_at_alice = cohort_meet(&alice, &bob, relays.clock.unix_seconds()).b_at_a;
    secure(&mut alice);
    let public_id = alice.public_id().unwrap();
    drop(alice);
    Reopened {
        alice: install.open(&relays),
        relays,
        install,
        public_id,
        bob_at_alice,
        _bob_install: bob_install,
    }
}

/// What the raw handles reach: the identity, the stored identity, the own
/// card, the contacts, the password, the database file, the keychain and
/// the storage key.
fn raw_handles(alice: &Vauchi) -> (Option<String>, bool, bool, usize, bool, bool, bool, bool) {
    let storage = alice.storage();
    (
        alice
            .identity()
            .map(|identity| identity.display_name().to_owned()),
        matches!(storage.identity().load_identity(), Ok(Some(_))),
        matches!(storage.contacts().load_own_card(), Ok(Some(_))),
        storage.contacts().list_contacts().map_or(0, |c| c.len()),
        matches!(storage.identity().load_password_config(), Ok(Some(_))),
        storage.db_path().is_some(),
        alice.secure_storage().is_some(),
        alice.config().storage_key.is_some(),
    )
}

// @internal
#[test]
fn the_raw_handles_of_a_sealed_profile_reach_nothing_of_it() {
    let reopened = reopened();

    assert_eq!(
        raw_handles(&reopened.alice),
        (None, false, false, 0, false, false, false, false)
    );
}

// @internal
#[test]
fn the_real_unlock_opens_the_raw_handles_to_the_profile() {
    let mut reopened = reopened();
    let alice = &mut reopened.alice;

    alice.authenticate(APP_PASSWORD).unwrap();

    assert_eq!(
        (
            raw_handles(alice),
            alice.public_id().unwrap(),
            alice.get_contact(&reopened.bob_at_alice).unwrap().is_some()
        ),
        (
            (
                Some(ALICE.to_owned()),
                true,
                true,
                1,
                true,
                true,
                true,
                true
            ),
            reopened.public_id,
            true
        )
    );
}

/// What a sealed profile answers of itself: that it is sealed, has an
/// identity and an app password, is not unlocked, and nothing else.
fn answers(alice: &Vauchi) -> String {
    format!(
        "{:?}",
        (
            alice.is_sealed(),
            alice.has_identity(),
            alice.is_password_enabled(),
            alice.auth_mode(),
            alice.is_duress_enabled(),
            alice.duress_unlock(),
            alice.own_card(),
            alice.list_contacts().map(|contacts| contacts.len()),
            alice.public_id(),
            raw_handles(alice),
        )
    )
}

// @internal
#[test]
fn a_sealed_profile_answers_only_that_it_exists_and_is_locked() {
    let reopened = reopened();
    let alice = &reopened.alice;

    assert_eq!(
        (
            alice.is_sealed(),
            alice.has_identity(),
            alice.is_password_enabled().unwrap(),
            alice.auth_mode(),
            alice.is_duress_enabled().unwrap(),
            alice.own_card().unwrap().is_none(),
            alice.list_contacts().unwrap().len(),
            alice.public_id().map_err(|error| error.to_string()),
        ),
        (
            true,
            true,
            true,
            AuthMode::Unauthenticated,
            false,
            true,
            0,
            Err("identity not initialized".to_owned())
        )
    );
}

// @internal
#[test]
fn a_wrong_password_leaves_the_profile_sealed() {
    let mut reopened = reopened();
    let before = answers(&reopened.alice);

    let wrong = reopened.alice.authenticate("not-the-app-password-at-all");

    assert_eq!(
        (wrong.is_err(), answers(&reopened.alice)),
        (true, before),
        "{wrong:?}"
    );
}

// @internal
#[test]
fn locking_again_after_a_duress_session_answers_as_before_any_unlock() {
    let mut reopened = reopened_after(|alice| {
        alice.setup_app_password(APP_PASSWORD).unwrap();
        alice
            .setup_duress_pin_with_biometric_unlock(DURESS_PIN)
            .unwrap();
    });
    let alice = &mut reopened.alice;
    let before = answers(alice);

    let duress = alice.authenticate(DURESS_PIN).unwrap();
    let in_the_session = (alice.is_sealed(), alice.list_contacts().unwrap().len());
    alice.seal().unwrap();
    let locked_again = answers(alice);
    let real = alice.authenticate(APP_PASSWORD).unwrap();

    assert_eq!(
        (
            duress,
            in_the_session,
            locked_again == before,
            real,
            alice.get_contact(&reopened.bob_at_alice).unwrap().is_some()
        ),
        (AuthMode::Duress, (false, 0), true, AuthMode::Normal, true),
        "before: {before}\nlocked again: {locked_again}"
    );
}

// @internal
#[test]
fn sealing_after_the_real_unlock_closes_the_raw_handles_again() {
    let mut reopened = reopened();
    let alice = &mut reopened.alice;
    alice.authenticate(APP_PASSWORD).unwrap();

    alice.seal().unwrap();

    assert_eq!(
        (alice.is_sealed(), raw_handles(alice)),
        (true, (None, false, false, 0, false, false, false, false))
    );
}

// @internal
#[test]
fn a_profile_without_an_app_password_is_not_sealed() {
    let mut reopened = reopened_after(|_| {});
    let alice = &mut reopened.alice;

    alice.seal().unwrap();

    assert_eq!(
        (
            alice.is_sealed(),
            raw_handles(alice),
            alice.public_id().unwrap()
        ),
        (
            false,
            (
                Some(ALICE.to_owned()),
                true,
                true,
                1,
                false,
                true,
                true,
                true
            ),
            reopened.public_id
        )
    );
}

// @internal
#[test]
fn an_emergency_wipe_of_a_sealed_profile_wipes_its_files_not_the_stand_in() {
    let mut reopened = reopened();
    let refused = reopened.alice.perform_emergency_wipe(false).is_err();
    let sealed_after_refusal = reopened.alice.is_sealed();

    reopened.alice.perform_emergency_wipe(true).unwrap();

    let alice = &reopened.alice;
    let after = (alice.is_sealed(), alice.has_identity());
    let directory_left = reopened.install.dir.path().exists();
    drop(reopened.alice);
    assert_eq!(
        (
            refused,
            sealed_after_refusal,
            after,
            directory_left,
            reopened.install.open(&reopened.relays).has_identity()
        ),
        (true, true, (false, false), false, false)
    );
}

/// A wipe another of the identity's devices sends arrives in a sync
/// (#916). No device carrier delivers one yet (private#1375), so the test
/// hands the received item to the sealed engine, where a sync would apply
/// it, and the sealed sync then acts on it. What the seal heard before the
/// wipe belonged to the wiped profile: the database in its place logs
/// none of it (critic r26120416102143929 codex F2).
// @internal
#[test]
fn a_wipe_from_another_device_in_a_sealed_sync_wipes_the_real_profile() {
    let mut reopened = reopened();
    let now = reopened.relays.clock.unix_seconds();
    let sealed = reopened.alice.sealed_engine_for_testing().unwrap();
    sealed.dispatch_event(vauchi_core::api::VauchiEvent::IncomingUpdate {
        contact_id: "a-contact-of-the-wiped-profile".into(),
    });
    sealed
        .apply_sync_items(vec![SyncItem::WipeThisDevice { timestamp: now }])
        .unwrap();

    sync(&mut reopened.alice);

    let alice = &reopened.alice;
    let after = (
        alice.was_wiped_by_another_device(),
        alice.is_sealed(),
        alice.has_identity(),
        alice
            .activity_log_poll(0, reopened.relays.clock.unix_seconds())
            .unwrap()
            .len(),
    );
    let directory_left = reopened.install.dir.path().exists();
    drop(reopened.alice);
    assert_eq!(
        (
            after,
            directory_left,
            reopened.install.open(&reopened.relays).has_identity()
        ),
        ((true, false, false, 0), false, false)
    );
}

/// A sealed poll announces nothing the activity log no longer retains: an
/// alert logged and left unannounced for eight days is pruned before the
/// poll claims, as the open collector prunes (critic r26120416102143929
/// codex F6, r26120416103544471 codex F6, r26120416261757625 kimi F2).
// @internal
#[test]
fn a_sealed_poll_announces_nothing_past_the_retention() {
    let mut reopened = reopened();
    let sealed = reopened.alice.sealed_engine_for_testing().unwrap();
    sealed.dispatch_event(vauchi_core::api::VauchiEvent::EmergencyAlertReceived {
        contact_id: reopened.bob_at_alice.clone(),
        message: "help me".into(),
        timestamp: reopened.relays.clock.unix_seconds(),
        location: None,
        alert_nonce: [5; 32],
    });
    sync(&mut reopened.alice);
    let logged = reopened
        .alice
        .sealed_engine_for_testing()
        .unwrap()
        .activity_log_poll(0, reopened.relays.clock.unix_seconds())
        .unwrap()
        .len();
    reopened
        .relays
        .clock
        .advance(std::time::Duration::from_secs(8 * 24 * 3600));

    let arrivals = reopened.alice.take_arrivals_while_sealed();

    assert_eq!(
        (logged, arrivals.something, arrivals.emergency_alert),
        (1, false, false)
    );
}

/// A write of what the seal heard that fails part way is tried again
/// later; an update its first try logged is not logged a second time
/// (critic r26120416102143929 codex F7, r26120416103544471 codex F5).
// @internal
#[test]
fn a_retried_write_of_what_the_seal_heard_logs_each_arrival_once() {
    let mut reopened = reopened();
    let sealed = reopened.alice.sealed_engine_for_testing().unwrap();
    let refuse_alerts = "CREATE TRIGGER refuse_alerts BEFORE INSERT ON activity_log
         WHEN NEW.category = 'emergency_alert_received'
         BEGIN SELECT RAISE(ABORT, 'refused'); END;";
    sealed
        .storage()
        .connection()
        .execute_batch(refuse_alerts)
        .unwrap();
    sealed.dispatch_event(vauchi_core::api::VauchiEvent::IncomingUpdate {
        contact_id: reopened.bob_at_alice.clone(),
    });
    sealed.dispatch_event(vauchi_core::api::VauchiEvent::EmergencyAlertReceived {
        contact_id: reopened.bob_at_alice.clone(),
        message: "help me".into(),
        timestamp: reopened.relays.clock.unix_seconds(),
        location: None,
        alert_nonce: [6; 32],
    });
    let refused = reopened.alice.take_arrivals_while_sealed();
    reopened
        .relays
        .clock
        .advance(std::time::Duration::from_secs(1));
    let sealed = reopened.alice.sealed_engine_for_testing().unwrap();
    sealed
        .storage()
        .connection()
        .execute_batch("DROP TRIGGER refuse_alerts;")
        .unwrap();

    let retried = reopened.alice.take_arrivals_while_sealed();

    let mut logged: Vec<String> = reopened
        .alice
        .sealed_engine_for_testing()
        .unwrap()
        .activity_log_poll(0, reopened.relays.clock.unix_seconds())
        .unwrap()
        .into_iter()
        .map(|row| row.category)
        .collect();
    logged.sort();
    assert_eq!(
        (
            (refused.something, refused.emergency_alert),
            (retried.something, retried.emergency_alert),
            logged
        ),
        (
            (true, false),
            (true, true),
            vec![
                "card_update_received".to_owned(),
                "emergency_alert_received".to_owned()
            ]
        )
    );
}

/// The host notes a scheduler run that found storage locked when it opens
/// the engine, before any unlock (#1093); the note outlives the seal.
// @internal
#[test]
fn a_missed_background_run_noted_while_sealed_shows_after_the_unlock() {
    let mut reopened = reopened();
    let missed_at = reopened.relays.clock.unix_seconds();
    reopened.alice.note_missed_background_run(missed_at);
    let while_sealed = reopened.alice.missed_background_run();

    reopened.alice.authenticate(APP_PASSWORD).unwrap();

    assert_eq!(
        (while_sealed, reopened.alice.missed_background_run()),
        (None, Some(missed_at))
    );
}

/// The notice writer's lock file beside `install`'s database, held as a
/// background sync in another process holds it.
fn notice_writer_held_elsewhere(install: &Install) -> std::fs::File {
    let database = install.dir.path().join("vauchi.db").canonicalize().unwrap();
    let mut path = database.into_os_string();
    path.push(".notice-writer");
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .unwrap();
    rustix::fs::flock(&file, rustix::fs::FlockOperation::NonBlockingLockExclusive).unwrap();
    file
}

/// The right password opens the profile even when merging the cohort inbox
/// fails, here because a background sync holds the notice writer: the
/// error is returned and the profile stays open, as before the seal.
// @internal
#[test]
fn a_real_unlock_whose_inbox_merge_fails_leaves_the_profile_open() {
    let mut reopened = reopened();
    let _held = notice_writer_held_elsewhere(&reopened.install);

    let unlocked = reopened
        .alice
        .authenticate(APP_PASSWORD)
        .map_err(|error| error.to_string());

    let alice = &reopened.alice;
    assert_eq!(
        (
            unlocked,
            alice.is_sealed(),
            alice.auth_mode(),
            alice
                .own_card()
                .unwrap()
                .map(|card| card.display_name().to_owned())
        ),
        (
            Err("storage error: Invalid data: cohort receiver is busy".to_owned()),
            false,
            AuthMode::Normal,
            Some(ALICE.to_owned())
        )
    );
}

/// The stand-in refuses every write (the design: a storage that refuses
/// every statement), so nothing written while sealed is silently lost at
/// the unlock.
// @internal
#[test]
fn a_write_to_a_sealed_profile_is_refused_not_lost() {
    let mut reopened = reopened();
    let alice = &mut reopened.alice;

    let card_refused = alice
        .storage()
        .contacts()
        .save_own_card(&vauchi_core::ContactCard::new("Mallory"))
        .is_err();
    let written = (card_refused, alice.create_identity("Mallory").is_err());
    alice.authenticate(APP_PASSWORD).unwrap();

    assert_eq!(
        (
            written,
            alice.own_card().unwrap().unwrap().display_name().to_owned()
        ),
        ((true, true), ALICE.to_owned())
    );
}
