// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! While guardian pieces do not travel, a sync, an exchange, a change of
//! the recovery passphrase and taking a guardian out of the set send the
//! guardians nothing (vauchi/private#1509). Since mailbox cohorts a sync
//! carries cards only: a refreshed backup piled up in the unsent queue each
//! day it changed, and a guardian recorded a hand-back the new phone never
//! received. Core's guardian API keeps its behaviour, so the sync and
//! exchange tests end by calling it directly to show what was held back.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use vauchi_core::api::{Vauchi, VauchiConfig, VauchiError, VauchiSyncOutcome};
use vauchi_core::card::{ContactField, FieldType};
use vauchi_core::clock::FakeClock;
use vauchi_core::crypto::SymmetricKey;
use vauchi_core::rng::OsSecureRng;

use crate::common::helpers::create_vauchi_with_identity;
use crate::common::lost_phone::{designate_guardians, lost};
use crate::common::meeting::{deliver, meet, signing_pk};
use crate::common::mock_relay::MockRelay;
use crate::common::request_limit::{TEST_REQUEST_LIMIT_MS, TestRequestLimit as _};
use crate::common::two_recipient::{Recipient, add_recipient, receive};

const NOW: u64 = 1_700_000_000;
const PASSPHRASE: &str = "the owl flies at noon";
const DAY: Duration = Duration::from_secs(86_400);

/// Local relays an engine is pointed at, so a sync that is not offline
/// reaches no other host.
struct Relays {
    application: MockRelay,
    outer: MockRelay,
}

impl Relays {
    fn start() -> Self {
        Self {
            application: MockRelay::start(),
            outer: MockRelay::start(),
        }
    }

    fn config(&self, db: &Path, key: &SymmetricKey) -> VauchiConfig {
        VauchiConfig::with_storage_path(db)
            .with_storage_key(key.clone())
            .with_relay_url(self.application.url())
            .with_ohttp_relay_url(self.outer.url())
            .with_test_request_limit()
    }

    /// Takes `engine` out of the test kit's offline mode, onto these relays.
    fn serve(&self, engine: &mut Vauchi) {
        let config = engine.config_mut();
        config.offline = false;
        config.relay.server_url = self.application.url();
        config.relay.ohttp_relay_url = Some(self.outer.url());
        config.relay.connect_timeout_ms = TEST_REQUEST_LIMIT_MS;
    }

    fn requests(&self) -> usize {
        self.application.received().len() + self.outer.received().len()
    }
}

fn open(relays: &Relays, db: &Path, key: &SymmetricKey, clock: &Arc<FakeClock>) -> Vauchi {
    Vauchi::new_with(
        relays.config(db, key),
        clock.clone(),
        OsSecureRng::shared(),
        None,
    )
    .unwrap()
}

/// What Alice's install shows of her guardian backup: the unsent queue's
/// length and the last backup recorded as sent.
/// `count` guardians the owner designated, each holding what was queued
/// for it then, as on an install from before designation was hidden.
fn guardians_of(alice: &Vauchi, count: usize) -> Vec<Recipient> {
    let alice_pk = signing_pk(alice);
    let mut guardians: Vec<Recipient> = (0..count)
        .map(|index| add_recipient(alice, &alice_pk, &format!("G{index}")))
        .collect();
    designate_guardians(alice, &guardians);
    for guardian in &mut guardians {
        receive(alice, guardian);
    }
    guardians
}

fn unsent(alice: &Vauchi) -> usize {
    alice
        .storage()
        .pending()
        .count_all_pending_updates()
        .unwrap()
}

fn queue_and_last_send(alice: &Vauchi) -> (usize, Option<([u8; 32], u64)>) {
    (
        alice
            .storage()
            .pending()
            .count_all_pending_updates()
            .unwrap(),
        alice.storage().guardian_backups().last_sent().unwrap(),
    )
}

// @internal
#[test]
fn a_sync_past_the_refresh_interval_sends_a_changed_backup_to_no_guardian_even_after_a_reopen() {
    let relays = Relays::start();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("vauchi.db");
    let key = SymmetricKey::generate();
    let clock = Arc::new(FakeClock::new(UNIX_EPOCH + Duration::from_secs(NOW)));
    let mut alice = open(&relays, &db, &key, &clock);
    alice.create_identity("Alice").unwrap();
    guardians_of(&alice, 3);
    add_recipient(&alice, &signing_pk(&alice), "Carol");
    clock.advance(DAY * 2);
    let before = queue_and_last_send(&alice);

    let first = alice.sync().unwrap();
    let after_sync = queue_and_last_send(&alice);
    drop(alice);
    let mut alice = open(&relays, &db, &key, &clock);
    let reopened_with_identity = alice.identity().is_some();
    let second = alice.sync().unwrap();
    let after_reopen = queue_and_last_send(&alice);

    assert!(
        matches!(first, VauchiSyncOutcome::NotConnected),
        "{first:?}"
    );
    assert!(
        matches!(second, VauchiSyncOutcome::NotConnected),
        "{second:?}"
    );
    assert_eq!(
        (
            after_sync,
            reopened_with_identity,
            after_reopen,
            relays.requests()
        ),
        (before, true, before, 0)
    );
    assert!(
        alice.refresh_guardian_backup_if_stale().unwrap(),
        "the backup was due; asked directly, Core still sends it"
    );
}

// @internal
#[test]
fn an_owed_hand_back_stays_owed_across_a_sync() {
    let relays = Relays::start();
    let mut owner = lost();
    let phone = create_vauchi_with_identity("Alice, new phone");
    let claim = phone
        .create_recovery_claim_hex_b64(&hex::encode(signing_pk(&owner.alice)))
        .unwrap();
    let mut guardian = owner.guardians.remove(0).into_vauchi();
    guardian.create_voucher_from_claim_b64(&claim).unwrap();
    let (phone_at_g, g_at_phone) = meet(&guardian, &phone, false);
    let field = ContactField::new(FieldType::Email, "Email", "alice@example.invalid", 0);
    let field_id = field.id().to_owned();
    phone.add_own_field(field).unwrap();
    phone.set_own_field_public(&field_id).unwrap();
    phone.queue_initial_card_for_contact(&g_at_phone).unwrap();
    deliver(&phone, &g_at_phone, &guardian, &phone_at_g);
    relays.serve(&mut guardian);
    let queued_for_phone = |g: &Vauchi| {
        g.storage()
            .pending()
            .get_pending_updates(&phone_at_g)
            .unwrap()
            .len()
    };
    let before = queued_for_phone(&guardian);

    let outcome = guardian.sync().unwrap();

    assert!(
        matches!(outcome, VauchiSyncOutcome::NotConnected),
        "{outcome:?}"
    );
    assert_eq!(
        (queued_for_phone(&guardian), relays.requests()),
        (before, 0)
    );
    assert_eq!(
        guardian.hand_back_owed().unwrap(),
        1,
        "still owed, so asked directly Core hands it back"
    );
}

// @internal
#[test]
fn the_meetings_exchange_queues_no_hand_back_and_leaves_it_owed() {
    let mut owner = lost();
    let phone = create_vauchi_with_identity("Alice, new phone");
    let claim = phone
        .create_recovery_claim_hex_b64(&hex::encode(signing_pk(&owner.alice)))
        .unwrap();
    let guardian = owner.guardians.remove(0).into_vauchi();
    guardian.create_voucher_from_claim_b64(&claim).unwrap();

    let (phone_at_g, _) = meet(&guardian, &phone, true);

    assert_eq!(
        guardian
            .storage()
            .pending()
            .get_pending_updates(&phone_at_g)
            .unwrap()
            .len(),
        0
    );
    assert_eq!(
        guardian.hand_back_owed().unwrap(),
        1,
        "still owed, so asked directly Core hands it back"
    );
}

// @internal
#[test]
fn setting_the_recovery_passphrase_keeps_it_and_queues_the_guardians_nothing() {
    let alice = create_vauchi_with_identity("Alice");
    guardians_of(&alice, 3);
    let before = unsent(&alice);

    alice.set_recovery_passphrase(PASSPHRASE).unwrap();

    assert_eq!(
        (alice.has_recovery_passphrase().unwrap(), unsent(&alice)),
        (true, before)
    );
}

// @internal
#[test]
fn a_profile_without_an_identity_is_refused_a_recovery_passphrase_and_keeps_none() {
    let nobody = Vauchi::in_memory().unwrap();

    let refused = nobody.set_recovery_passphrase(PASSPHRASE);

    assert!(
        matches!(refused, Err(VauchiError::IdentityNotInitialized))
            && !nobody.has_recovery_passphrase().unwrap(),
        "{refused:?}"
    );
}

// @internal
#[test]
fn clearing_the_recovery_passphrase_forgets_it_and_queues_the_guardians_nothing() {
    let alice = create_vauchi_with_identity("Alice");
    guardians_of(&alice, 3);
    alice.set_recovery_passphrase(PASSPHRASE).unwrap();
    let before = unsent(&alice);

    alice.clear_recovery_passphrase().unwrap();

    assert_eq!(
        (alice.has_recovery_passphrase().unwrap(), unsent(&alice)),
        (false, before)
    );
}

// @internal
#[test]
fn taking_a_guardian_out_of_the_set_drops_its_mark_and_group_and_queues_nothing() {
    let alice = create_vauchi_with_identity("Alice");
    // Four, so the three left still make a backup to hold back.
    let guardians = guardians_of(&alice, 4);
    let taken_out = &guardians[3].id_at_sharer;
    let before = unsent(&alice);

    let still_trusted = alice.toggle_recovery_trust(taken_out).unwrap();

    let groups = alice.guardian_groups().unwrap();
    assert_eq!(
        (
            still_trusted,
            alice
                .get_contact(taken_out)
                .unwrap()
                .unwrap()
                .is_recovery_trusted(),
            groups
                .iter()
                .any(|(_, members)| members.contains(taken_out)),
            groups.len(),
            unsent(&alice),
        ),
        (false, false, false, 3, before)
    );
}
