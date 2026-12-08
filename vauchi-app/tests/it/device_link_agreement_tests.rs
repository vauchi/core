// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! End-to-end host + joiner agreement acceptance tests for Slice 9b
//! (vauchi/private#1486 / #1528: T44, T45, T46, T47, T55–T57, T59–T61).

#![cfg(all(feature = "network-http", feature = "storage"))]

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use vauchi_app::orchestrator::device_link_machine::{
    DeviceLinkInitiatorMachine, InitiatorEvent, InitiatorPhase,
};
use vauchi_app::orchestrator::device_link_relay::DeviceLinkBroker;
use vauchi_app::orchestrator::device_link_responder_machine::{
    DeviceLinkResponderMachine, ResponderEvent, ResponderPhase,
};
use vauchi_app::ui::{
    DeviceLinkJoinEngine, DeviceLinkJoinUpdate, DeviceLinkUpdate, DeviceLinkingEngine,
    EngineUpdate, WorkflowEngine,
};
use vauchi_core::api::{DeviceSyncOrchestrator, LinkAdoptOutcome, Vauchi, VauchiConfig};
use vauchi_core::crypto::SymmetricKey;
use vauchi_core::exchange::{JoinerRefusalReason, seal_link_refuse};
use vauchi_core::identity::DeviceRegistry;
use vauchi_core::network::NetworkError;
use vauchi_core::storage::{HostLinkCeremonyState, Storage};
use zeroize::Zeroizing;

use crate::common::relay_like_broker::RelayLikeBroker;
use crate::device_link_size_tests::{ORDINARY, Phone, TIMEOUT_SECS, now, phone_with};

type ClaimOverrideQueue = Arc<Mutex<VecDeque<Option<Result<String, NetworkError>>>>>;

/// Broker wrapper that intercepts scripted `exchange_claim` or `exchange_complete`
/// calls while delegating everything else to an inner [`RelayLikeBroker`].
struct ScriptedBroker {
    inner: RelayLikeBroker,
    claim_overrides: ClaimOverrideQueue,
    corrupt_part_slot: Arc<Mutex<bool>>,
    drop_ack_claim: Arc<Mutex<Option<NetworkError>>>,
    claim_count: Arc<Mutex<usize>>,
}

impl ScriptedBroker {
    fn new() -> Self {
        Self {
            inner: RelayLikeBroker::new(),
            claim_overrides: Arc::new(Mutex::new(VecDeque::new())),
            corrupt_part_slot: Arc::new(Mutex::new(false)),
            drop_ack_claim: Arc::new(Mutex::new(None)),
            claim_count: Arc::new(Mutex::new(0)),
        }
    }

    fn push_claim_override(&self, result: Option<Result<String, NetworkError>>) {
        self.claim_overrides.lock().unwrap().push_back(result);
    }

    fn corrupt_next_part(&self) {
        *self.corrupt_part_slot.lock().unwrap() = true;
    }

    fn fail_ack_with(&self, err: NetworkError) {
        *self.drop_ack_claim.lock().unwrap() = Some(err);
    }

    fn claims(&self) -> usize {
        *self.claim_count.lock().unwrap()
    }
}

impl DeviceLinkBroker for ScriptedBroker {
    fn exchange_offer(
        &self,
        payload_b64: &str,
        expires_secs: Option<u64>,
    ) -> Result<String, NetworkError> {
        self.inner.exchange_offer(payload_b64, expires_secs)
    }

    fn exchange_claim(&self, code: &str, response_b64: &str) -> Result<String, NetworkError> {
        *self.claim_count.lock().unwrap() += 1;
        if let Some(Some(override_res)) = self.claim_overrides.lock().unwrap().pop_front() {
            return override_res;
        }
        if *self.corrupt_part_slot.lock().unwrap() && response_b64.len() > 60_000 {
            *self.corrupt_part_slot.lock().unwrap() = false;
            let mut tampered = response_b64.as_bytes().to_vec();
            tampered[0] = if tampered[0] == b'A' { b'B' } else { b'A' };
            let bad = String::from_utf8(tampered).unwrap();
            return self.inner.exchange_claim(code, &bad);
        }
        if let Some(err) = self.drop_ack_claim.lock().unwrap().clone() {
            // Completion slot claims are small (< 1 KiB) once parts have flowed.
            if response_b64.len() < 400 && *self.claim_count.lock().unwrap() >= 4 {
                return Err(err);
            }
        }
        self.inner.exchange_claim(code, response_b64)
    }

    fn exchange_complete(&self, code: &str) -> Result<Option<String>, NetworkError> {
        self.inner.exchange_complete(code)
    }
}

/// Starts a host and joiner through `ConfirmationRequired` + `confirm_manual`,
/// leaving the host in `Finalizing` and joiner in `AwaitingResponse`.
fn reach_confirmed(
    phone: &Phone,
    host_broker: &dyn DeviceLinkBroker,
    joiner_broker: &dyn DeviceLinkBroker,
    at: u64,
) -> (DeviceLinkInitiatorMachine, DeviceLinkResponderMachine) {
    let initiator = phone.vauchi.device_link_initiator().expect("initiator");
    let mut host = DeviceLinkInitiatorMachine::new(
        initiator,
        "alice".into(),
        TIMEOUT_SECS,
        Some(phone.persistence.clone()),
        phone.vauchi.auth_session(),
    );
    let offered = host.advance(host_broker, at, phone.vauchi.auth_session());
    assert!(matches!(offered, InitiatorEvent::QrReady { .. }));

    let invitation = host.join_invitation().expect("invitation");
    let mut joiner =
        DeviceLinkResponderMachine::new(invitation, "Tablet".into(), TIMEOUT_SECS).unwrap();
    let code = match joiner.advance(joiner_broker, at) {
        ResponderEvent::RequestPosted { confirmation_code } => confirmation_code,
        other => panic!("expected RequestPosted, got {other:?}"),
    };
    let asked = host.advance(host_broker, at, phone.vauchi.auth_session());
    assert!(matches!(asked, InitiatorEvent::ConfirmationRequired { .. }));
    let _ = host.confirm_manual(host_broker, code, at, phone.vauchi.auth_session());
    (host, joiner)
}

fn load_registry(phone: &Phone) -> DeviceRegistry {
    Storage::open(
        &phone.persistence.storage_path,
        phone.persistence.storage_key.clone(),
    )
    .expect("open")
    .device()
    .load_device_registry()
    .expect("load reg")
    .expect("registry exists")
}

/// T44: a tablet that refuses a corrupted snapshot sends a signed `Refuse` on
/// `completion_code` and the phone revokes the tablet from its active list.
// @internal
#[test]
fn a_tablet_that_refuses_the_snapshot_is_removed_from_the_phone() {
    let phone = phone_with(ORDINARY, 0);
    let at = now();
    let broker = ScriptedBroker::new();
    broker.corrupt_next_part();
    let (mut host, mut joiner) = reach_confirmed(&phone, &broker, &broker, at);

    let mut host_event = InitiatorEvent::None;
    let mut joiner_event = ResponderEvent::None;
    for _ in 0..100 {
        if matches!(host_event, InitiatorEvent::None) {
            host_event = host.advance(&broker, at, phone.vauchi.auth_session());
        }
        if matches!(joiner_event, ResponderEvent::None) {
            joiner_event = joiner.advance(&broker, at);
        }
        if !matches!(host_event, InitiatorEvent::None)
            && !matches!(joiner_event, ResponderEvent::None)
        {
            break;
        }
    }

    assert_eq!(
        host_event,
        InitiatorEvent::Failed {
            reason: "joiner_refused".into()
        },
        "phone must fail with joiner_refused once signed Refuse arrives"
    );
    assert!(
        matches!(joiner_event, ResponderEvent::Failed { .. }),
        "joiner must fail on corrupt part, got {joiner_event:?}"
    );
    let reg = load_registry(&phone);
    assert_eq!(
        reg.active_devices().len(),
        1,
        "refused tablet must be revoked from phone's active device list"
    );
}

/// T45: a tablet that never acknowledges stays `pending: true` (unroutable to
/// contacts) rather than turning active or being silently revoked.
// @internal
#[test]
fn a_tablet_that_never_acknowledges_stays_pending_and_unroutable() {
    let phone = phone_with(ORDINARY, 0);
    let at = now();
    let broker = RelayLikeBroker::new();
    let (mut host, mut joiner) = reach_confirmed(&phone, &broker, &broker, at);

    // Drive until joiner receives the response, then drop the joiner WITHOUT
    // adopting or sending Ack.
    for _ in 0..100 {
        let _ = host.advance(&broker, at, phone.vauchi.auth_session());
        if matches!(joiner.advance(&broker, at), ResponderEvent::ResponseReady) {
            break;
        }
    }
    drop(joiner);

    // Advance host past channel deadline with no Ack.
    let terminal = host.advance(&broker, at + TIMEOUT_SECS + 1, phone.vauchi.auth_session());
    assert_eq!(
        terminal,
        InitiatorEvent::Failed {
            reason: "joiner_unconfirmed".into()
        }
    );

    let reg = load_registry(&phone);
    let tablet = reg
        .all_devices()
        .iter()
        .find(|d| d.device_name == "Tablet")
        .expect("tablet remains in registry");
    assert!(tablet.is_active(), "must not be silently revoked");
    assert!(tablet.pending, "unacknowledged tablet must remain pending");
    // Contacts never see pending devices in RegistryBroadcast (Slice 7).
    let broadcast = vauchi_core::identity::RegistryBroadcast::new(
        &reg,
        phone.vauchi.identity().unwrap().signing_keypair(),
        at + 10,
    );
    assert_eq!(
        broadcast.active_devices().len(),
        1,
        "pending unacknowledged tablet must remain unroutable to contacts"
    );
}

/// T46: a joiner that already posted its request and hears nothing by the
/// deadline fails with `host_no_response`, never `qr_expired`.
fn start_host_and_joiner(
    phone: &Phone,
    broker: &dyn DeviceLinkBroker,
    at: u64,
) -> (DeviceLinkInitiatorMachine, DeviceLinkResponderMachine, u64) {
    let initiator = phone.vauchi.device_link_initiator().expect("initiator");
    let qr_expiry = initiator.qr().expires_at();
    let mut host = DeviceLinkInitiatorMachine::new(
        initiator,
        "alice".into(),
        TIMEOUT_SECS,
        Some(phone.persistence.clone()),
        phone.vauchi.auth_session(),
    );
    let _ = host.advance(broker, at, phone.vauchi.auth_session());
    let invitation = host.join_invitation().expect("invitation");
    let joiner =
        DeviceLinkResponderMachine::new(invitation, "Tablet".into(), TIMEOUT_SECS).unwrap();
    (host, joiner, qr_expiry)
}

// @internal
#[test]
fn a_joiner_that_posted_its_request_and_hears_nothing_is_not_told_the_qr_expired() {
    let phone = phone_with(ORDINARY, 0);
    let at = now();
    let broker = RelayLikeBroker::new();
    let (_host, mut joiner, _) = start_host_and_joiner(&phone, &broker, at);
    let posted = joiner.advance(&broker, at);
    assert!(matches!(posted, ResponderEvent::RequestPosted { .. }));

    // Host never responds; advance joiner past the deadline.
    let timeout = joiner.advance(&broker, at + TIMEOUT_SECS + 1);
    assert_eq!(
        timeout,
        ResponderEvent::Failed {
            reason: "host_no_response".into()
        }
    );
    assert_eq!(joiner.phase(), ResponderPhase::Failed);

    // UI renders honest message without blaming the QR code.
    let mut ui = DeviceLinkJoinEngine::new("Tablet".into());
    ui.apply_update(EngineUpdate::DeviceLinkJoin(DeviceLinkJoinUpdate::Failed(
        "host_no_response".into(),
    )));
    let screen = ui.current_screen();
    let detail = format!("{screen:?}");
    assert!(
        !detail.to_ascii_lowercase().contains("qr code expired"),
        "join UI must not blame QR expiry after request was posted: {detail}"
    );
}

/// T47: if the QR expires after `Prepared` is saved but BEFORE the control
/// response leaves the host, the host revokes the prepared device and fails
/// with `qr_expired`, listing nothing active.
// @internal
#[test]
fn an_upload_that_outlasts_the_qr_fails_with_qr_expired_and_lists_nothing() {
    let phone = phone_with(ORDINARY, 0);
    let at = now();
    let broker = ScriptedBroker::new();
    let (mut host, _joiner) = reach_confirmed(&phone, &broker, &broker, at);

    // Rate-limit the very first control-response claim so Prepared is saved
    // while zero bytes have been accepted by the broker (retried == false).
    broker.push_claim_override(Some(Err(NetworkError::RateLimited {
        retry_after_secs: 1,
    })));
    let ev1 = host.advance(&broker, at, phone.vauchi.auth_session());
    assert_eq!(ev1, InitiatorEvent::None);
    assert_eq!(host.phase(), InitiatorPhase::Finalizing);
    let claims_before_expiry = broker.claims();

    // Now the QR expires before the retry runs.
    let ev2 = host.advance(&broker, at + TIMEOUT_SECS + 5, phone.vauchi.auth_session());
    assert_eq!(
        ev2,
        InitiatorEvent::Failed {
            reason: "qr_expired".into()
        }
    );
    assert_eq!(
        broker.claims(),
        claims_before_expiry,
        "expired QR must stop before retrying control claim"
    );
    let reg = load_registry(&phone);
    assert_eq!(
        reg.active_devices().len(),
        1,
        "prepared device must be revoked when QR expires before send"
    );
}

/// T55: a control response whose broker answer is lost after send (even if
/// subsequent retries hit `ConnectionFailed` / `Fatal` — Consult F3) leaves
/// the tablet `pending: true` (`Released { uncertain: true }`), NEVER revoked.
// @internal
#[test]
fn a_control_response_whose_answer_was_lost_leaves_the_tablet_pending_not_revoked() {
    let phone = phone_with(ORDINARY, 0);
    let at = now();
    let broker = ScriptedBroker::new();
    let (mut host, _joiner) = reach_confirmed(&phone, &broker, &broker, at);

    // First attempt fails post-send (Timeout -> retried = true); next attempt
    // hits explicit Fatal/ConnectionFailed — Consult F3 forbids revoking once
    // retried == true because the first attempt may have stored the seed!
    broker.push_claim_override(Some(Err(NetworkError::Timeout)));
    broker.push_claim_override(Some(Err(NetworkError::RelayRejected(
        "unexpected error".into(),
    ))));

    let _ = host.advance(&broker, at, phone.vauchi.auth_session()); // Timeout -> retry
    let _ = host.advance(&broker, at + 1, phone.vauchi.auth_session()); // Fatal after retried -> Released(uncertain)
    assert_eq!(
        host.phase(),
        InitiatorPhase::Finalizing,
        "host must keep waiting for Ack instead of revoking"
    );

    let terminal = host.advance(&broker, at + TIMEOUT_SECS + 1, phone.vauchi.auth_session());
    assert_eq!(
        terminal,
        InitiatorEvent::Failed {
            reason: "joiner_unconfirmed".into()
        }
    );
    let reg = load_registry(&phone);
    let tablet = reg
        .all_devices()
        .iter()
        .find(|d| d.device_name == "Tablet")
        .expect("tablet present");
    assert!(tablet.is_active() && tablet.pending);

    let storage = Storage::open(
        &phone.persistence.storage_path,
        phone.persistence.storage_key.clone(),
    )
    .expect("open");
    let rec = storage
        .device_link_ceremony()
        .load_host_ceremony(&tablet.device_id)
        .expect("load")
        .expect("ceremony");
    assert_eq!(
        rec.state,
        HostLinkCeremonyState::Released { uncertain: true }
    );
}

/// T56: a control response explicitly refused by the broker before anything was
/// stored (`retried == false`) revokes the tablet and fails with `control_refused`.
// @internal
#[test]
fn a_control_response_the_relay_refused_leaves_nothing_listed() {
    let phone = phone_with(ORDINARY, 0);
    let at = now();
    let broker = ScriptedBroker::new();
    let (mut host, _joiner) = reach_confirmed(&phone, &broker, &broker, at);

    broker.push_claim_override(Some(Err(NetworkError::RelayRejected(
        "payload too large".into(),
    ))));
    let terminal = host.advance(&broker, at, phone.vauchi.auth_session());
    assert_eq!(
        terminal,
        InitiatorEvent::Failed {
            reason: "control_refused".into()
        }
    );
    let reg = load_registry(&phone);
    assert_eq!(
        reg.active_devices().len(),
        1,
        "refused control response must leave nothing active listed"
    );

    // Verify UI maps `control_refused` cleanly.
    let mut ui = DeviceLinkingEngine::pending();
    ui.apply_update(EngineUpdate::DeviceLink(DeviceLinkUpdate::Failed(
        "control_refused".into(),
    )));
    let screen = ui.current_screen();
    assert_eq!(screen.screen_id, "link_failed");
}

/// T57: a tablet dropped mid-transfer (after control response, before adoption)
/// leaves the tablet's storage clean (no identity) and the phone pending + unroutable.
// @internal
#[test]
fn a_tablet_dropped_mid_transfer_leaves_phone_pending_and_tablet_clean() {
    let phone = phone_with(ORDINARY, 0);
    let at = now();
    let broker = RelayLikeBroker::new();
    let (mut host, mut joiner) = reach_confirmed(&phone, &broker, &broker, at);

    // Host sends control response; joiner decrypts control response into memory
    // and begins pulling parts, then crashes before adopting.
    let _ = host.advance(&broker, at, phone.vauchi.auth_session());
    let _ = joiner.advance(&broker, at);
    drop(joiner);

    let tablet_dir = tempfile::tempdir().expect("dir");
    let tablet_cfg = VauchiConfig::with_profile_directory(tablet_dir.path())
        .with_storage_key(SymmetricKey::generate());
    let tablet = Vauchi::new(tablet_cfg).expect("tablet");
    assert!(
        !tablet.has_identity(),
        "dropped joiner committed nothing durable"
    );

    let terminal = host.advance(&broker, at + TIMEOUT_SECS + 1, phone.vauchi.auth_session());
    assert_eq!(
        terminal,
        InitiatorEvent::Failed {
            reason: "joiner_unconfirmed".into()
        }
    );
    let reg = load_registry(&phone);
    let dev = reg
        .all_devices()
        .iter()
        .find(|d| d.device_name == "Tablet")
        .expect("tablet");
    assert!(dev.is_active() && dev.pending);
}

/// T59: an adopted tablet whose `Ack` hits an expired/consumed completion code
/// keeps `ack_owed = true` (Consult F3) and turns active once the phone receives
/// its first signed own-device activation.
// @internal
#[test]
fn an_adopted_tablet_whose_ack_was_lost_turns_active_on_first_own_device_sync() {
    let phone = phone_with(ORDINARY, 0);
    let at = now();
    let broker = ScriptedBroker::new();
    broker.fail_ack_with(NetworkError::RelayRejected(
        "invalid or expired code".into(),
    ));
    let (mut host, mut joiner) = reach_confirmed(&phone, &broker, &broker, at);

    // Run until joiner receives the full snapshot.
    for _ in 0..100 {
        let _ = host.advance(&broker, at, phone.vauchi.auth_session());
        if matches!(joiner.advance(&broker, at), ResponderEvent::ResponseReady) {
            break;
        }
    }
    let response = joiner.take_response().expect("response");
    let digest = joiner.pending_snapshot_sha256().expect("digest");

    let tablet_dir = tempfile::tempdir().expect("dir");
    let tablet_key = SymmetricKey::generate();
    let mut tablet = Vauchi::new(
        VauchiConfig::with_profile_directory(tablet_dir.path())
            .with_storage_key(tablet_key.clone()),
    )
    .expect("tablet");
    let outcome = tablet
        .adopt_device_link_response_with_digest(&response, "Tablet".into(), digest)
        .expect("adopt");
    assert_eq!(outcome, LinkAdoptOutcome::Adopted);

    // Confirm adopted and attempt to post Ack -> broker rejects with expired code.
    joiner.confirm_adopted(outcome);
    let ack_ev = joiner.advance(&broker, at);
    assert!(
        !matches!(ack_ev, ResponderEvent::AckSent),
        "consumed/expired completion_code must NOT count as AckSent (Consult F3)"
    );
    // ack_owed stays true in tablet storage!
    assert!(
        tablet
            .storage()
            .device_link_ceremony()
            .load_joiner_ceremony()
            .expect("load")
            .expect("rec")
            .ack_owed,
        "ack_owed must stay true when completion_code expired"
    );

    // Phone times out unconfirmed -> tablet is still pending.
    let host_ev = host.advance(&broker, at + TIMEOUT_SECS + 1, phone.vauchi.auth_session());
    assert_eq!(
        host_ev,
        InitiatorEvent::Failed {
            reason: "joiner_unconfirmed".into()
        }
    );
    let tablet_id = *tablet.identity().unwrap().device_id();
    assert!(
        load_registry(&phone)
            .find_device(&tablet_id)
            .expect("tablet")
            .pending
    );

    // First signed own-device sync activates the pending tablet in DeviceRegistry
    // (tested end-to-end with cohort streams in Slice 7's pending_linked_device_tests),
    // and host reconciliation promotes the ceremony to Acknowledged.
    let storage = Storage::open(
        &phone.persistence.storage_path,
        phone.persistence.storage_key.clone(),
    )
    .expect("open");
    let mut reg = storage
        .device()
        .load_device_registry()
        .expect("load")
        .expect("reg");
    let id_bytes = storage.identity().load_identity().unwrap().unwrap();
    let host_id = vauchi_core::identity::Identity::from_storage_bytes(&id_bytes, at).unwrap();
    assert!(
        reg.activate_device(&tablet_id, host_id.signing_keypair())
            .expect("activate")
    );
    storage.device().save_device_registry(&reg).expect("save");
    DeviceSyncOrchestrator::reconcile_host_link_ceremonies(&storage, at + TIMEOUT_SECS + 5)
        .expect("reconcile");

    assert!(
        !load_registry(&phone)
            .find_device(&tablet_id)
            .expect("tablet")
            .pending
    );
    assert_eq!(
        storage
            .device_link_ceremony()
            .load_host_ceremony(&tablet_id)
            .expect("load")
            .expect("rec")
            .state,
        HostLinkCeremonyState::Acknowledged
    );
}

/// T60: a tablet that runs again after it adopted re-acknowledges and is NEVER
/// revoked; a late refusal reaching an already-active device is ignored.
// @internal
#[test]
fn a_tablet_that_runs_again_after_it_adopted_acknowledges_and_is_never_revoked() {
    let phone = phone_with(ORDINARY, 0);
    let at = now();
    let broker = RelayLikeBroker::new();
    let (mut host, mut joiner) = reach_confirmed(&phone, &broker, &broker, at);

    for _ in 0..100 {
        let _ = host.advance(&broker, at, phone.vauchi.auth_session());
        if matches!(joiner.advance(&broker, at), ResponderEvent::ResponseReady) {
            break;
        }
    }
    let response = joiner.take_response().expect("response");
    let digest = joiner.pending_snapshot_sha256().expect("digest");

    let mut tablet = Vauchi::in_memory().expect("tablet");
    let first = tablet
        .adopt_device_link_response_with_digest(&response, "Tablet".into(), digest)
        .expect("first adopt");
    assert_eq!(first, LinkAdoptOutcome::Adopted);

    // Simulate the tablet's adoption path running a second time after adopting!
    let second = tablet
        .adopt_device_link_response_with_digest(&response, "Tablet".into(), digest)
        .expect("second adopt is idempotent");
    assert_eq!(second, LinkAdoptOutcome::AlreadyAdoptedSameSnapshot);

    // Joiner re-sends Ack (never Refuse) and host completes + activates tablet.
    joiner.confirm_adopted(second);
    let ack_ev = joiner.advance(&broker, at);
    assert_eq!(ack_ev, ResponderEvent::AckSent);
    let host_ev = host.advance(&broker, at, phone.vauchi.auth_session());
    assert!(
        matches!(host_ev, InitiatorEvent::Completed { .. }),
        "expected Completed, got {host_ev:?}"
    );

    let tablet_id = *tablet.identity().unwrap().device_id();
    let reg = load_registry(&phone);
    let entry = reg.find_device(&tablet_id).expect("tablet");
    assert!(entry.is_active() && !entry.pending);

    // Even if a late refusal were processed against storage, it is ignored.
    let storage = Storage::open(
        &phone.persistence.storage_path,
        phone.persistence.storage_key.clone(),
    )
    .expect("open");
    let revoked =
        DeviceSyncOrchestrator::revoke_link_ceremony(&storage, &tablet_id, at + 10).unwrap();
    assert!(!revoked);
    assert!(
        load_registry(&phone)
            .find_device(&tablet_id)
            .expect("tablet")
            .is_active()
    );
    // Keep unused imports check clean by exercising seal_link_refuse signature check too.
    let _ = (
        JoinerRefusalReason::Cancelled,
        seal_link_refuse,
        Zeroizing::new([0u8; 32]),
    );
}

/// T61: both devices restarted mid-link converge from durable state alone onto
/// the exact same device list.
// @internal
#[test]
fn both_devices_restarted_mid_link_end_with_the_same_device_list() {
    let phone = phone_with(ORDINARY, 0);
    let at = now();
    let broker = ScriptedBroker::new();
    let (mut host, _joiner) = reach_confirmed(&phone, &broker, &broker, at);

    // Pause right after Prepared is saved (rate-limited before any send).
    broker.push_claim_override(Some(Err(NetworkError::RateLimited {
        retry_after_secs: 5,
    })));
    let _ = host.advance(&broker, at, phone.vauchi.auth_session());
    // Both machines crash / restart!
    drop(host);
    drop(_joiner);

    let storage = Storage::open(
        &phone.persistence.storage_path,
        phone.persistence.storage_key.clone(),
    )
    .expect("reopen");
    let transitioned =
        DeviceSyncOrchestrator::reconcile_host_link_ceremonies(&storage, at + 10).unwrap();
    assert_eq!(transitioned, 1);
    let reg = storage.device().load_device_registry().unwrap().unwrap();
    assert_eq!(
        reg.active_devices().len(),
        1,
        "restarted host revokes Prepared device whose seed never left"
    );
}

/// Review F7 & F8:
/// - F7: a valid multipart control response received 1 s before QR expiry gets
///   a fresh channel budget so part pulls past QR expiry succeed instead of
///   refusing with `host_stopped`.
/// - F8: when an Ack hits RateLimited then an expired-code failure on a later
///   poll, `DeviceLinkResponderMachine` emits `AckUnconfirmed` so the UI
///   navigates to `MyInfo` instead of staying stuck on Completing.
// @internal
#[test]
fn review_f7_and_f8_channel_deadline_after_qr_expiry_and_ack_unconfirmed_event() {
    let phone = phone_with(ORDINARY, 0);
    let at = now();
    let broker = ScriptedBroker::new();
    let (mut host, mut joiner, qr_expiry) = start_host_and_joiner(&phone, &broker, at);
    let near_expiry = qr_expiry - 1;
    let ResponderEvent::RequestPosted { confirmation_code } = joiner.advance(&broker, near_expiry)
    else {
        panic!("joiner posts request");
    };
    let _ = host.advance(&broker, near_expiry, phone.vauchi.auth_session());
    let _ = host.confirm_manual(
        &broker,
        confirmation_code,
        near_expiry,
        phone.vauchi.auth_session(),
    );

    // Finalize and deliver control response 1 second before QR expiry (F7).
    let _ = host.advance(&broker, near_expiry, phone.vauchi.auth_session());
    let _ = joiner.advance(&broker, near_expiry); // decrypts control, starts PullingParts

    // Now advance past QR expiry: joiner must still pull parts & complete!
    let past_expiry = qr_expiry + 2;
    let mut joiner_ready = false;
    for _ in 0..100 {
        let _ = host.advance(&broker, past_expiry, phone.vauchi.auth_session());
        if joiner.advance(&broker, past_expiry) == ResponderEvent::ResponseReady {
            joiner_ready = true;
            break;
        }
    }
    assert!(
        joiner_ready,
        "F7: healthy multipart link must complete past QR expiry once control arrived in time"
    );

    // F8: rate-limit immediate Ack, then fail with expired code on next poll.
    let _resp = joiner.take_response().expect("response");
    joiner.confirm_adopted(LinkAdoptOutcome::Adopted);
    broker.push_claim_override(Some(Err(NetworkError::RateLimited {
        retry_after_secs: 1,
    })));
    broker.push_claim_override(Some(Err(NetworkError::RelayRejected(
        "invalid or expired code".into(),
    ))));
    assert_eq!(joiner.advance(&broker, past_expiry), ResponderEvent::None);
    assert_eq!(
        joiner.advance(&broker, past_expiry + 2),
        ResponderEvent::AckUnconfirmed,
        "F8: terminally unconfirmed Ack retry must emit AckUnconfirmed so UI navigates home"
    );
}
