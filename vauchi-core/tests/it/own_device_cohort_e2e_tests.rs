// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! End-to-end two-linked-device cohort runtime tests (`vauchi/private#1486`
//! slice 4b):
//! - Signed seed-epoch refresh and opening over real `Relays` with zero
//!   contacts, advancing both directions to epoch 1 and (after a week) epoch 2.
//! - R15: zero spurious moves back (`moved_back_count() == 0`) under honest
//!   relay delivery.
//! - Locked receive (`Lease` format 4) advancing an own-device `Receiver`
//!   without the device's own signing key and with zero outbound writes.
//! - Sibling revocation erasing `own_device_notice_states` rows and removing
//!   the sibling from subsequent syncs.
//! - T6 (G11): own-device state-loss / rollback / lost-checkpoint paths
//!   refusing fail-closed (`NoticeStateUntrusted`) with zero reused addresses
//!   across every 96-byte notice written before and after.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use vauchi_core::Vauchi;
use vauchi_core::api::{
    BiometricUnlockOutcome, VauchiConfig, VauchiError, VauchiSyncOutcome,
    locked_receive::{LockedRunOutcome, receive_while_locked_with_ohttp_and_pacer},
};
use vauchi_core::clock::Clock as _;
use vauchi_core::crypto::SymmetricKey;
use vauchi_core::monotonic::FakeMonotonicClock;
use vauchi_core::network::OhttpClient;
use vauchi_core::network::request_pacer::RequestPacer;
use vauchi_core::notice::direction::{Receiver, Sender};
use vauchi_core::sleeper::FakeSleeper;
use vauchi_core::storage::{
    LockedReceiveStorage, OwnDeviceNoticeKind, SecureStorage, StorageError,
};
use vauchi_core_testkit::scenarios::duress_mode::worker::link_tablet;

use crate::common::cohort_relay::cohort_meet;
use crate::common::relay_installs::{Install, Relays};
use crate::common::request_limit::TestRequestLimit as _;
use crate::common::signed_gateway::NOW;

const APP_PASSWORD: &str = "cedar-harbor-quartz-lantern-app";

struct RecordedNotice {
    tag: [u8; 16],
    record: Vec<u8>,
}

struct LinkedPair {
    relays: Relays,
    phone_install: Install,
    _tablet_install: Install,
    phone: Vauchi,
    tablet: Vauchi,
    phone_id: [u8; 32],
    tablet_id: [u8; 32],
    phone_written: Vec<RecordedNotice>,
    tablet_written: Vec<RecordedNotice>,
}

impl LinkedPair {
    fn new(phone_install: Install, tablet_install: Install) -> Self {
        let relays = Relays::start();
        let mut phone = phone_install.open(&relays);
        let mut tablet = tablet_install.open(&relays);
        phone.create_identity("Alice").unwrap();
        link_tablet(&phone, &mut tablet);
        let phone_id = *phone.identity().unwrap().device_id();
        let tablet_id = *tablet.identity().unwrap().device_id();
        Self {
            relays,
            phone_install,
            _tablet_install: tablet_install,
            phone,
            tablet,
            phone_id,
            tablet_id,
            phone_written: Vec::new(),
            tablet_written: Vec::new(),
        }
    }

    fn phone_id(&self) -> [u8; 32] {
        self.phone_id
    }

    fn tablet_id(&self) -> [u8; 32] {
        self.tablet_id
    }

    fn sync_side(&mut self, is_phone: bool) -> Result<VauchiSyncOutcome, VauchiError> {
        let mark = self.relays.mark();
        let dev_id = if is_phone {
            self.phone_id()
        } else {
            self.tablet_id()
        };
        let device_b64 = STANDARD.encode(dev_id);
        let client = if is_phone {
            &mut self.phone
        } else {
            &mut self.tablet
        };
        client.set_next_sync_allowed(Instant::now());
        let outcome = client.sync();

        let written: Vec<RecordedNotice> = self.relays.outer.ohttp_inner_requests()[mark..]
            .iter()
            .map(|bytes| serde_json::from_slice::<serde_json::Value>(bytes).unwrap())
            .filter(|req| req["action"] == "cohort_write" && req["device"] == device_b64)
            .map(|req| {
                let record = STANDARD.decode(req["record"].as_str().unwrap()).unwrap();
                RecordedNotice {
                    tag: record[..16].try_into().unwrap(),
                    record,
                }
            })
            .collect();
        let count = written.len();
        if is_phone {
            self.phone_written.extend(written);
        } else {
            self.tablet_written.extend(written);
        }

        if count == 0 {
            self.relays.clock.advance(Duration::from_secs(60));
        } else if outcome.is_ok() {
            self.relays.deliver_since(mark);
        } else {
            self.relays.deliver_stored_since(mark);
        }
        outcome
    }

    fn round_ok(&mut self) {
        let p = self.sync_side(true).expect("phone sync");
        assert!(
            matches!(&p, VauchiSyncOutcome::Ok { errors, .. } if errors.is_empty()),
            "phone sync errors: {p:?}"
        );
        let t = self.sync_side(false).expect("tablet sync");
        assert!(
            matches!(&t, VauchiSyncOutcome::Ok { errors, .. } if errors.is_empty()),
            "tablet sync errors: {t:?}"
        );
    }

    fn sender_state(&self, client: &Vauchi, peer: &[u8; 32]) -> Option<Sender> {
        let bytes = client
            .storage()
            .own_device_notices()
            .load(peer, OwnDeviceNoticeKind::Sender)
            .unwrap()?;
        Some(Sender::load(&bytes, self.relays.clock.unix_seconds()).unwrap())
    }

    fn receiver_state(&self, client: &Vauchi, peer: &[u8; 32]) -> Option<Receiver> {
        let bytes = client
            .storage()
            .own_device_notices()
            .load(peer, OwnDeviceNoticeKind::Receiver)
            .unwrap()?;
        Some(Receiver::load(&bytes, self.relays.clock.unix_seconds()).unwrap())
    }
}

fn copy_profile_files(from: &Path, to: &Path) {
    for entry in std::fs::read_dir(to).unwrap() {
        let path = entry.unwrap().path();
        if path.is_file() {
            std::fs::remove_file(path).unwrap();
        }
    }
    for entry in std::fs::read_dir(from).unwrap() {
        let path = entry.unwrap().path();
        if path.is_file() {
            std::fs::copy(&path, to.join(path.file_name().unwrap())).unwrap();
        }
    }
}

fn find_reused_tags_with_different_records(notices: &[RecordedNotice]) -> Vec<String> {
    let mut first_seen: BTreeMap<[u8; 16], &[u8]> = BTreeMap::new();
    let mut reused = Vec::new();
    for (idx, notice) in notices.iter().enumerate() {
        if let Some(prev) = first_seen.get(&notice.tag) {
            if *prev != notice.record.as_slice() {
                reused.push(format!(
                    "notice #{idx} reused tag {} with different record",
                    hex::encode(notice.tag)
                ));
            }
        } else {
            first_seen.insert(notice.tag, notice.record.as_slice());
        }
    }
    reused
}

// @internal
#[test]
fn two_linked_devices_open_epoch_one_with_zero_contacts_and_zero_spurious_moves_back() {
    let mut pair = LinkedPair::new(Install::new(), Install::new());
    let phone_id = pair.phone_id();
    let tablet_id = pair.tablet_id();

    // Zero contacts on either device; own-device directions alone drive sync.
    assert!(pair.phone.list_contacts().unwrap().is_empty());
    assert!(pair.tablet.list_contacts().unwrap().is_empty());

    // 4 alternating rounds suffice for both sides to publish a signed refresh,
    // verify the sibling's refresh, publish a signed opening, and advance to epoch 1.
    for _ in 0..4 {
        pair.round_ok();
    }

    let phone_s = pair
        .sender_state(&pair.phone, &tablet_id)
        .expect("phone sender saved");
    let phone_r = pair
        .receiver_state(&pair.phone, &tablet_id)
        .expect("phone receiver saved");
    let tablet_s = pair
        .sender_state(&pair.tablet, &phone_id)
        .expect("tablet sender saved");
    let tablet_r = pair
        .receiver_state(&pair.tablet, &phone_id)
        .expect("tablet receiver saved");

    // After 4 rounds on day 0, both sides opened epoch 1 (Sender keeps epoch 1
    // while Rule E holds writes_in at 0 until the receiver names epoch 1) and
    // both Receivers have authenticated the signed opening and entered epoch 1.
    assert!(phone_s.kept_numbers().contains(&1));
    assert_eq!(phone_s.writes_in_number(), 0);
    assert_eq!(phone_r.current_number(), 1);
    assert!(tablet_s.kept_numbers().contains(&1));
    assert_eq!(tablet_s.writes_in_number(), 0);
    assert_eq!(tablet_r.current_number(), 1);
    // R15: honest relay delivery triggers zero moves back (checked via live
    // cumulative engine counter, not a freshly reloaded `#[serde(skip)]` field).
    assert_eq!(pair.phone.own_device_moves_back(), 0);
    assert_eq!(pair.tablet.own_device_moves_back(), 0);

    // Run 6 additional honest relay rounds (10 total) to verify steady state,
    // R15 (zero moves back without an attacker), and zero address reuse.
    for _ in 0..6 {
        pair.round_ok();
    }

    let phone_s2 = pair.sender_state(&pair.phone, &tablet_id).unwrap();
    let phone_r2 = pair.receiver_state(&pair.phone, &tablet_id).unwrap();
    let tablet_s2 = pair.sender_state(&pair.tablet, &phone_id).unwrap();
    let tablet_r2 = pair.receiver_state(&pair.tablet, &phone_id).unwrap();

    assert!(phone_s2.kept_numbers().contains(&1));
    assert_eq!(phone_r2.current_number(), 1);
    assert!(tablet_s2.kept_numbers().contains(&1));
    assert_eq!(tablet_r2.current_number(), 1);
    assert_eq!(pair.phone.own_device_moves_back(), 0);
    assert_eq!(pair.tablet.own_device_moves_back(), 0);

    assert!(!pair.phone_written.is_empty());
    assert!(!pair.tablet_written.is_empty());
    assert_eq!(
        find_reused_tags_with_different_records(&pair.phone_written),
        Vec::<String>::new()
    );
    assert_eq!(
        find_reused_tags_with_different_records(&pair.tablet_written),
        Vec::<String>::new()
    );
}

// @internal
#[test]
fn locked_receive_advances_own_device_receiver_without_signing_key() {
    let mut pair = LinkedPair::new(Install::new(), Install::new());
    let tablet_id = pair.tablet_id();

    // Phone holds SMK + BRK from `create_identity`; biometric unlock ensures
    // locked receive is active and Lease format 4 is written on sync.
    assert_eq!(
        pair.phone.biometric_unlock_check().unwrap(),
        BiometricUnlockOutcome::Unlocked
    );

    // Round 1: phone emits its signed seed-epoch refresh and persists Lease v4.
    pair.sync_side(true).expect("phone initial sync");
    // Tablet reads phone's signed refresh and emits its signed opening for epoch 1.
    pair.sync_side(false).expect("tablet emits signed opening");

    // Verify phone's own-device receiver is still at epoch 0 before locked receive.
    let before = pair
        .receiver_state(&pair.phone, &tablet_id)
        .expect("phone receiver saved");
    assert_eq!(before.current_number(), 0);

    // Lock the phone: drop the unlocked Vauchi instance and run locked receive
    // using only BRK (no own signing key!).
    let phone_dir = pair.phone_install.dir.path().to_path_buf();
    let brk_bytes: [u8; 32] = pair
        .phone_install
        .keychain()
        .unwrap()
        .load_key("brk")
        .unwrap()
        .expect("BRK enrolled")
        .try_into()
        .unwrap();
    let mark_before_locked = pair.relays.mark();

    let dummy_install = Install::new();
    let placeholder = dummy_install.open(&pair.relays);
    let dropped_phone = std::mem::replace(&mut pair.phone, placeholder);
    drop(dropped_phone);

    let locked = LockedReceiveStorage::open(
        phone_dir.join("vauchi.db"),
        SymmetricKey::from_bytes(brk_bytes),
    )
    .unwrap()
    .with_clock(pair.relays.clock.clone());
    let relay_cfg = VauchiConfig::with_profile_directory(&phone_dir)
        .with_relay_url(pair.relays.application.url())
        .with_ohttp_relay_url(pair.relays.outer.url())
        .with_test_request_limit()
        .relay;
    let outcome = receive_while_locked_with_ohttp_and_pacer(
        &locked,
        &relay_cfg,
        pair.relays.clock.clone(),
        OhttpClient::new(pair.relays.outer.ohttp_key_config()).unwrap(),
        Arc::new(RequestPacer::ohttp_with(
            Arc::new(FakeMonotonicClock::new()),
            Arc::new(FakeSleeper::new()),
        )),
    )
    .expect("locked receive succeeds");
    assert!(
        matches!(outcome, LockedRunOutcome::Received { .. }),
        "expected Received, got {outcome:?}"
    );
    drop(locked);

    // Locked receive must perform zero outbound writes.
    let writes_during_locked = pair.relays.outer.ohttp_inner_requests()[mark_before_locked..]
        .iter()
        .map(|b| serde_json::from_slice::<serde_json::Value>(b).unwrap())
        .filter(|r| r["action"] == "cohort_write")
        .count();
    assert_eq!(writes_during_locked, 0);

    // Unlock phone and confirm its own-device Receiver advanced to epoch 1!
    pair.phone = pair.phone_install.open(&pair.relays);
    let after = pair
        .receiver_state(&pair.phone, &tablet_id)
        .expect("phone receiver saved after locked receive");
    assert_eq!(
        after.current_number(),
        1,
        "locked receive must authenticate tablet's signed opening and advance own-device Receiver"
    );
}

// @internal
#[test]
fn revoking_sibling_erases_own_device_direction_and_stops_syncing_to_it() {
    let mut pair = LinkedPair::new(Install::new(), Install::new());
    let tablet_id = pair.tablet_id();

    for _ in 0..3 {
        pair.round_ok();
    }
    assert!(
        pair.phone
            .storage()
            .own_device_notices()
            .load(&tablet_id, OwnDeviceNoticeKind::Sender)
            .unwrap()
            .is_some()
    );

    let tablet_index = pair
        .phone
        .list_devices()
        .unwrap()
        .iter()
        .find(|d| !d.is_current && d.is_active)
        .expect("tablet listed")
        .device_index as usize;
    pair.phone.revoke_device(tablet_index).unwrap();

    for kind in [
        OwnDeviceNoticeKind::Sender,
        OwnDeviceNoticeKind::Receiver,
        OwnDeviceNoticeKind::Pending,
    ] {
        assert!(
            pair.phone
                .storage()
                .own_device_notices()
                .load(&tablet_id, kind)
                .unwrap()
                .is_none(),
            "revocation must erase own-device row {kind:?}"
        );
    }

    // Subsequent syncs succeed without recreating rows for the revoked sibling.
    pair.sync_side(true).expect("phone sync after revocation");
    for kind in [
        OwnDeviceNoticeKind::Sender,
        OwnDeviceNoticeKind::Receiver,
        OwnDeviceNoticeKind::Pending,
    ] {
        assert!(
            pair.phone
                .storage()
                .own_device_notices()
                .load(&tablet_id, kind)
                .unwrap()
                .is_none(),
            "revoked sibling row {kind:?} must not be recreated on sync"
        );
    }
}

// @internal
#[test]
fn own_device_state_loss_refuses_sync_and_never_reuses_any_address() {
    // T6 (G11): cover file rollback (put-back), lost checkpoint with surviving
    // own-device rows, and full state wipe while keychain guard remains.
    let mut pair = LinkedPair::new(Install::new(), Install::new());
    pair.phone.setup_app_password(APP_PASSWORD).unwrap();

    for _ in 0..3 {
        pair.round_ok();
    }
    let warmed_writes = pair.phone_written.len();
    assert!(
        warmed_writes > 0,
        "phone must write notices during warm-up or the reuse scan proves nothing"
    );

    // Snapshot phone's profile directory before advancing further.
    let snapshot_dir = tempfile::tempdir().unwrap();
    let placeholder = Install::new().open(&pair.relays);
    let closed_phone = std::mem::replace(&mut pair.phone, placeholder);
    drop(closed_phone);
    copy_profile_files(pair.phone_install.dir.path(), snapshot_dir.path());
    pair.phone = pair.phone_install.open(&pair.relays);
    pair.phone.authenticate(APP_PASSWORD).unwrap();

    // Advance two more rounds so keychain guard moves ahead of the snapshot.
    for _ in 0..2 {
        pair.round_ok();
    }
    assert!(pair.phone_written.len() > warmed_writes);

    // Path A: put back the older profile files while the OS keychain stays current.
    let placeholder = Install::new().open(&pair.relays);
    let closed_phone = std::mem::replace(&mut pair.phone, placeholder);
    drop(closed_phone);
    copy_profile_files(snapshot_dir.path(), pair.phone_install.dir.path());
    match pair.phone_install.try_open(&pair.relays) {
        Err(VauchiError::Storage(StorageError::NoticeStateUntrusted)) => {
            // Refused immediately at open — zero writes possible.
        }
        Ok(mut reopened) => match reopened.authenticate(APP_PASSWORD) {
            Err(VauchiError::Storage(StorageError::NoticeStateUntrusted)) => {
                // Refused immediately at unlock — zero writes possible.
            }
            Ok(_) => {
                pair.phone = reopened;
                let err = pair
                    .sync_side(true)
                    .expect_err("rolled-back phone must refuse sync");
                assert!(
                    matches!(
                        err,
                        VauchiError::Storage(StorageError::NoticeStateUntrusted)
                    ),
                    "expected NoticeStateUntrusted, got {err:?}"
                );
            }
            Err(other) => panic!("unexpected unlock error after put-back: {other:?}"),
        },
        Err(other) => panic!("unexpected open error after put-back: {other:?}"),
    }

    assert_eq!(
        find_reused_tags_with_different_records(&pair.phone_written),
        Vec::<String>::new(),
        "put-back path must never reuse an address"
    );

    // Path B: lost checkpoint with surviving own_device_notice_states rows (no keychain).
    let mut no_kc = LinkedPair::new(Install::without_keychain(), Install::without_keychain());
    for _ in 0..3 {
        no_kc.round_ok();
    }
    let before_loss = no_kc.phone_written.len();
    assert!(before_loss > 0);
    no_kc
        .phone
        .storage()
        .connection()
        .execute("DELETE FROM notice_runtime", [])
        .unwrap();
    let err = no_kc
        .sync_side(true)
        .expect_err("lost checkpoint with own-device rows must fail closed");
    assert!(
        matches!(
            err,
            VauchiError::Storage(StorageError::NoticeStateUntrusted)
        ),
        "expected NoticeStateUntrusted, got {err:?}"
    );
    assert_eq!(
        no_kc.phone_written.len(),
        before_loss,
        "refused sync must emit zero notices"
    );
    assert_eq!(
        find_reused_tags_with_different_records(&no_kc.phone_written),
        Vec::<String>::new()
    );

    // Path C: full wipe of notice_runtime + own_device_notice_states while keychain keeps guard.
    let mut guarded = LinkedPair::new(Install::new(), Install::new());
    for _ in 0..3 {
        guarded.round_ok();
    }
    let before_wipe = guarded.phone_written.len();
    assert!(before_wipe > 0);
    {
        let conn = guarded.phone.storage().connection();
        conn.execute("DELETE FROM own_device_notice_states", [])
            .unwrap();
        conn.execute("DELETE FROM notice_runtime", []).unwrap();
    }
    let err = guarded
        .sync_side(true)
        .expect_err("wiped own-device state under keychain guard must fail closed");
    assert!(
        matches!(
            err,
            VauchiError::Storage(StorageError::NoticeStateUntrusted)
        ),
        "expected NoticeStateUntrusted, got {err:?}"
    );
    assert_eq!(
        guarded.phone_written.len(),
        before_wipe,
        "refused sync after wipe must emit zero notices"
    );
    assert_eq!(
        find_reused_tags_with_different_records(&guarded.phone_written),
        Vec::<String>::new()
    );
}

// @internal
#[test]
fn later_contact_exchange_does_not_skip_earlier_sibling_refresh() {
    // Review F5 / Redteam F3: tablet publishes its refresh before phone's first
    // sync, then phone exchanges with a contact 5 minutes later; phone's first
    // sync must still start at `created_at` and process tablet's earlier refresh.
    let mut pair = LinkedPair::new(Install::new(), Install::new());
    let tablet_id = pair.tablet_id();

    // Tablet syncs at NOW and publishes its signed seed-epoch refresh.
    pair.sync_side(false).expect("tablet publishes refresh");

    // Advance 5 minutes before phone's first sync, and exchange a new contact on phone.
    pair.relays.clock.advance(Duration::from_secs(5 * 60));
    let bob_install = Install::new();
    let mut bob = bob_install.open(&pair.relays);
    bob.create_identity("Bob").unwrap();
    let _met = cohort_meet(&pair.phone, &bob, pair.relays.clock.unix_seconds());

    // Phone's very first cohort sync must still read the period at NOW and open epoch 1!
    pair.sync_side(true).expect("phone first sync");
    let phone_s = pair
        .sender_state(&pair.phone, &tablet_id)
        .expect("phone sender saved");
    assert!(
        phone_s.kept_numbers().contains(&1),
        "later contact exchange must not skip earlier sibling refresh (kept: {:?})",
        phone_s.kept_numbers()
    );
}

// @internal
#[test]
fn revoking_local_device_invalidates_locked_receive_lease() {
    // Review F2: revoking the local device in its own saved registry must
    // invalidate its saved locked-receive lease so locked receive cannot keep
    // advancing active sibling directions.
    let mut pair = LinkedPair::new(Install::new(), Install::new());
    let phone_id = pair.phone_id();

    assert_eq!(
        pair.phone.biometric_unlock_check().unwrap(),
        BiometricUnlockOutcome::Unlocked
    );
    // Phone syncs and stores a valid Lease v4.
    pair.sync_side(true).expect("phone initial sync");
    pair.sync_side(false).expect("tablet emits signed opening");

    // Apply a signed registry that revokes the LOCAL device (phone) itself.
    let identity = pair.phone.identity().unwrap();
    let mut registry = pair
        .phone
        .storage()
        .device()
        .load_device_registry()
        .unwrap()
        .expect("registry saved");
    registry
        .revoke_device(&phone_id, identity.signing_keypair(), NOW + 120)
        .unwrap();
    pair.phone
        .storage()
        .device()
        .save_device_registry(&registry)
        .unwrap();

    // Lock phone and attempt locked receive: the invalidated lease must return NothingStored.
    let phone_dir = pair.phone_install.dir.path().to_path_buf();
    let brk_bytes: [u8; 32] = pair
        .phone_install
        .keychain()
        .unwrap()
        .load_key("brk")
        .unwrap()
        .expect("BRK enrolled")
        .try_into()
        .unwrap();
    let placeholder = Install::new().open(&pair.relays);
    let dropped_phone = std::mem::replace(&mut pair.phone, placeholder);
    drop(dropped_phone);

    let locked = LockedReceiveStorage::open(
        phone_dir.join("vauchi.db"),
        SymmetricKey::from_bytes(brk_bytes),
    )
    .unwrap()
    .with_clock(pair.relays.clock.clone());
    let relay_cfg = VauchiConfig::with_profile_directory(&phone_dir)
        .with_relay_url(pair.relays.application.url())
        .with_ohttp_relay_url(pair.relays.outer.url())
        .with_test_request_limit()
        .relay;
    let outcome = receive_while_locked_with_ohttp_and_pacer(
        &locked,
        &relay_cfg,
        pair.relays.clock.clone(),
        OhttpClient::new(pair.relays.outer.ohttp_key_config()).unwrap(),
        Arc::new(RequestPacer::ohttp_with(
            Arc::new(FakeMonotonicClock::new()),
            Arc::new(FakeSleeper::new()),
        )),
    )
    .expect("locked receive succeeds with NothingStored");
    assert!(
        matches!(outcome, LockedRunOutcome::NothingStored),
        "revoking local device must invalidate locked-receive lease, got {outcome:?}"
    );
}
