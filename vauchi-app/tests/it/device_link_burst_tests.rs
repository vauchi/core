// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Post-Ack picture burst end-to-end tests and 50-picture measurements
//! (vauchi/private#1486 / #1528, Slice 9e: T67, T54, Consult F3/F5).

#![cfg(all(feature = "network-http", feature = "storage"))]

use std::sync::{Arc, Mutex};
use std::time::Instant;

use vauchi_app::orchestrator::device_link_burst::{
    BurstStep, HostPictureBurst, JoinerPictureBurst,
};
use vauchi_app::orchestrator::device_link_machine::{
    DeviceLinkInitiatorMachine, DeviceLinkPersistence, InitiatorEvent,
};
use vauchi_app::orchestrator::device_link_relay::DeviceLinkBroker;
use vauchi_app::orchestrator::device_link_responder_machine::{
    DeviceLinkResponderMachine, ResponderEvent,
};
use vauchi_app::orchestrator::local_rendezvous::{LocalDeviceLinkBroker, SingleCeremonyRendezvous};
use vauchi_core::api::{
    AuthMode, AuthSession, DeviceSyncOrchestrator, LinkAdoptOutcome, Vauchi, VauchiConfig,
};
use vauchi_core::avatar::generate_initials_avatar;
use vauchi_core::contact::{Contact, ImportSource};
use vauchi_core::contact_card::{ContactCard, ContactField, FieldType, MAX_AVATAR_SIZE};
use vauchi_core::crypto::SymmetricKey;
use vauchi_core::network::NetworkError;
use vauchi_core::sync::SyncItem;

use crate::common::relay_like_broker::RelayLikeBroker;
use crate::device_link_size_tests::{TIMEOUT_SECS, now};

/// Deterministic valid WebP avatar of exact size `MAX_AVATAR_SIZE` (8,192 B),
/// unique per `index` (distinct pixel RGB + JUNK chunk payload).
fn unique_max_webp(index: usize) -> Vec<u8> {
    let rgb = [
        ((index * 53 + 29) % 251) as u8,
        ((index * 97 + 61) % 251) as u8,
        ((index * 131 + 17) % 251) as u8,
    ];
    let mut bytes = generate_initials_avatar(rgb, 32);
    let padding = MAX_AVATAR_SIZE - bytes.len() - 8;
    bytes.extend_from_slice(b"JUNK");
    bytes.extend_from_slice(&(padding as u32).to_le_bytes());
    let base_len = bytes.len();
    bytes.resize(MAX_AVATAR_SIZE, 0);
    // Fill JUNK payload with deterministic index-derived bytes so every picture
    // has a distinct SHA-256 and realistic incompressible entropy.
    for (i, slot) in bytes[base_len..].iter_mut().enumerate() {
        *slot = ((index.wrapping_mul(31) ^ i.wrapping_mul(17) ^ (i >> 3)) & 0xFF) as u8;
    }
    let riff_len = (MAX_AVATAR_SIZE - 8) as u32;
    bytes[4..8].copy_from_slice(&riff_len.to_le_bytes());
    bytes
}

fn with_exact_avatar(card: ContactCard, raw: Vec<u8>) -> ContactCard {
    let mut json = serde_json::to_value(&card).expect("card json");
    json["avatar"] = serde_json::json!(raw);
    serde_json::from_value(json).expect("validated card avatar")
}

fn small_webp(index: usize) -> Vec<u8> {
    generate_initials_avatar(
        [
            ((index * 67 + 20) % 240) as u8,
            ((index * 41 + 90) % 240) as u8,
            ((index * 89 + 40) % 240) as u8,
        ],
        32,
    )
}

#[derive(Default)]
struct BrokerMetrics {
    live_slots: usize,
    peak_live_slots: usize,
    requests: usize,
    offer_bytes: usize,
    claim_bytes: usize,
    complete_bytes: usize,
    burst_claims: usize,
    fail_after_burst_claims: Option<usize>,
}

/// Instrumented broker wrapping [`RelayLikeBroker`] that tracks peak live
/// broker slots, request counts, bytes each way, and optional mid-burst cut.
struct MeteredBroker {
    inner: RelayLikeBroker,
    metrics: Arc<Mutex<BrokerMetrics>>,
}

impl MeteredBroker {
    fn new() -> Self {
        Self {
            inner: RelayLikeBroker::new(),
            metrics: Arc::new(Mutex::new(BrokerMetrics::default())),
        }
    }

    fn reset_burst_counters(&self) {
        let mut m = self.metrics.lock().unwrap();
        m.requests = 0;
        m.offer_bytes = 0;
        m.claim_bytes = 0;
        m.complete_bytes = 0;
        m.burst_claims = 0;
    }

    fn cut_after_burst_claims(&self, limit: usize) {
        self.metrics.lock().unwrap().fail_after_burst_claims = Some(limit);
    }

    fn snapshot(&self) -> (usize, usize, usize, usize, usize) {
        let m = self.metrics.lock().unwrap();
        (
            m.peak_live_slots,
            m.requests,
            m.offer_bytes,
            m.claim_bytes,
            m.complete_bytes,
        )
    }
}

impl DeviceLinkBroker for MeteredBroker {
    fn exchange_offer(
        &self,
        payload_b64: &str,
        expires_secs: Option<u64>,
    ) -> Result<String, NetworkError> {
        {
            let mut m = self.metrics.lock().unwrap();
            m.requests += 1;
            m.offer_bytes += payload_b64.len();
            if let Some(limit) = m.fail_after_burst_claims
                && m.burst_claims >= limit
            {
                return Err(NetworkError::ConnectionFailed("cut_short".into()));
            }
        }
        let code = self.inner.exchange_offer(payload_b64, expires_secs)?;
        let mut m = self.metrics.lock().unwrap();
        m.live_slots += 1;
        m.peak_live_slots = m.peak_live_slots.max(m.live_slots);
        Ok(code)
    }

    fn exchange_claim(&self, code: &str, response_b64: &str) -> Result<String, NetworkError> {
        {
            let mut m = self.metrics.lock().unwrap();
            m.requests += 1;
            m.claim_bytes += response_b64.len();
            if response_b64.len() == 65_536 {
                m.burst_claims += 1;
            }
            if let Some(limit) = m.fail_after_burst_claims
                && m.burst_claims > limit
            {
                return Err(NetworkError::ConnectionFailed("cut_short".into()));
            }
        }
        self.inner.exchange_claim(code, response_b64)
    }

    fn exchange_complete(&self, code: &str) -> Result<Option<String>, NetworkError> {
        {
            let mut m = self.metrics.lock().unwrap();
            m.requests += 1;
        }
        let res = self.inner.exchange_complete(code)?;
        if let Some(ref body) = res {
            let mut m = self.metrics.lock().unwrap();
            m.live_slots = m.live_slots.saturating_sub(1);
            m.complete_bytes += body.len();
        }
        Ok(res)
    }
}

struct HostFixture {
    _dir: tempfile::TempDir,
    vauchi: Vauchi,
    persistence: DeviceLinkPersistence,
    expected_own: Option<Vec<u8>>,
    expected_groups: Vec<(String, Vec<u8>)>,
    expected_contacts: Vec<(String, Vec<u8>)>,
    expected_imported: Vec<(String, Vec<u8>)>,
}

impl HostFixture {
    fn build(
        group_count: usize,
        contact_count: usize,
        imported_count: usize,
        max_size_avatars: bool,
    ) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("host.db");
        let key = SymmetricKey::generate();
        let config = VauchiConfig::with_storage_path(&path).with_storage_key(key.clone());
        let mut vauchi = Vauchi::new(config).expect("vauchi");
        vauchi.create_identity("Alice").expect("alice");
        let t = now();

        let make_pic = |idx: usize| {
            if max_size_avatars {
                unique_max_webp(idx)
            } else {
                small_webp(idx)
            }
        };

        let mut pic_idx = 0usize;
        let own_raw = make_pic(pic_idx);
        pic_idx += 1;
        vauchi.set_own_avatar(&own_raw).expect("own avatar");
        let expected_own = vauchi
            .own_card()
            .expect("own")
            .expect("card")
            .avatar()
            .map(<[u8]>::to_vec);

        let mut expected_groups = Vec::with_capacity(group_count);
        for g in 0..group_count {
            let group = vauchi.create_group(&format!("Group-{g}")).expect("group");
            let gid = group.id().to_string();
            let raw = make_pic(pic_idx);
            pic_idx += 1;
            vauchi
                .set_group_avatar_override(&gid, Some(raw.as_slice()))
                .expect("group avatar");
            let saved = vauchi
                .get_group(&gid)
                .expect("load group")
                .avatar_override()
                .expect("saved group avatar")
                .to_vec();
            expected_groups.push((gid, saved));
        }

        let mut expected_contacts = Vec::with_capacity(contact_count);
        for c in 0..contact_count {
            let mut pk = [0u8; 32];
            pk[0..8].copy_from_slice(&(c as u64 + 1).to_le_bytes());
            pk[8] = 0xCC;
            let mut card = ContactCard::new(&format!("Contact-{c}"));
            card.add_field(ContactField::new(
                FieldType::Phone,
                "Mobile",
                &format!("+4179000{c:04}"),
                t,
            ))
            .expect("field");
            let raw = make_pic(pic_idx);
            pic_idx += 1;
            let card = with_exact_avatar(card, raw.clone());
            let contact = Contact::from_exchange(pk, card, SymmetricKey::generate(), t);
            let cid = contact.id().to_string();
            vauchi.add_contact(contact).expect("add contact");
            expected_contacts.push((cid, raw));
        }

        let mut expected_imported = Vec::with_capacity(imported_count);
        for i in 0..imported_count {
            let card = ContactCard::new(&format!("Imported-{i}"));
            let raw = make_pic(pic_idx);
            pic_idx += 1;
            let card = with_exact_avatar(card, raw.clone());
            let id = format!("imp-burst-{i}");
            let contact = Contact::from_import(
                id.clone(),
                card,
                ImportSource::VcardFile,
                Some(format!("uid-{i}")),
                t,
            );
            vauchi
                .storage()
                .contacts()
                .save_contact(&contact)
                .expect("save imported");
            expected_imported.push((id, raw));
        }

        Self {
            _dir: dir,
            vauchi,
            persistence: DeviceLinkPersistence {
                storage_path: path,
                storage_key: key,
            },
            expected_own,
            expected_groups,
            expected_contacts,
            expected_imported,
        }
    }

    fn total_pictures(&self) -> usize {
        usize::from(self.expected_own.is_some())
            + self.expected_groups.len()
            + self.expected_contacts.len()
            + self.expected_imported.len()
    }
}

/// Runs the full Slice 9a/9b/9e link ceremony between `host` and a fresh
/// `tablet` over `broker` up to `Completed` + `AckSent`, returning the adopted
/// tablet, tablet `device_id`, and both post-Ack picture burst machines.
fn complete_link_up_to_ack(
    host: &HostFixture,
    broker: &dyn DeviceLinkBroker,
    t: u64,
) -> (
    Vauchi,
    [u8; 32],
    Option<HostPictureBurst>,
    Option<JoinerPictureBurst>,
    AuthSession,
) {
    let initiator = host.vauchi.device_link_initiator().expect("initiator");
    let identity_id = host.vauchi.identity().expect("id").public_id();
    let session = host.vauchi.auth_session();
    let mut host_machine = DeviceLinkInitiatorMachine::new(
        initiator,
        identity_id,
        TIMEOUT_SECS,
        Some(host.persistence.clone()),
        session,
    );

    let ev = host_machine.advance(broker, t, session);
    assert!(matches!(ev, InitiatorEvent::QrReady { .. }));
    let invitation = host_machine.join_invitation().expect("invitation");

    let mut joiner_machine =
        DeviceLinkResponderMachine::new(invitation, "Tablet".into(), TIMEOUT_SECS)
            .expect("responder");
    let ev = joiner_machine.advance(broker, t);
    let code = match ev {
        ResponderEvent::RequestPosted { confirmation_code } => confirmation_code,
        other => panic!("expected RequestPosted, got {other:?}"),
    };

    let ev = host_machine.advance(broker, t, session);
    assert!(matches!(ev, InitiatorEvent::ConfirmationRequired { .. }));
    let _ = host_machine.confirm_manual(broker, code, t, session);

    let mut tablet = Vauchi::in_memory().expect("tablet");
    let mut host_completed = false;
    let mut joiner_acked = false;

    for _ in 0..400 {
        if !host_completed {
            match host_machine.advance(broker, t, session) {
                InitiatorEvent::Completed { .. } => host_completed = true,
                InitiatorEvent::Failed { reason } => panic!("host failed: {reason}"),
                _ => {}
            }
        }
        if !joiner_acked {
            match joiner_machine.advance(broker, t) {
                ResponderEvent::ResponseReady => {
                    let digest = joiner_machine
                        .pending_snapshot_sha256()
                        .unwrap_or([0u8; 32]);
                    let resp = joiner_machine.take_response().expect("response");
                    let outcome = tablet
                        .adopt_device_link_response_with_digest(&resp, "Tablet".into(), digest)
                        .expect("adopt");
                    assert_eq!(outcome, LinkAdoptOutcome::Adopted);
                    joiner_machine.confirm_adopted(outcome);
                }
                ResponderEvent::AckSent => joiner_acked = true,
                ResponderEvent::Failed { reason } => panic!("joiner failed: {reason}"),
                _ => {}
            }
        }
        if host_completed && joiner_acked {
            break;
        }
    }
    assert!(host_completed, "host must reach Completed");
    assert!(joiner_acked, "joiner must reach AckSent");

    let tablet_id = *tablet.identity().expect("tablet id").device_id();
    (
        tablet,
        tablet_id,
        host_machine.take_picture_burst(),
        joiner_machine.take_picture_burst(),
        session,
    )
}

fn drive_burst_to_completion(
    host_burst: &mut HostPictureBurst,
    joiner_burst: &mut JoinerPictureBurst,
    broker: &dyn DeviceLinkBroker,
    tablet: &Vauchi,
    t: u64,
    session: AuthSession,
) -> (BurstStep, BurstStep) {
    let mut h_step = BurstStep::Pending;
    let mut j_step = BurstStep::Pending;
    for _ in 0..500 {
        if h_step == BurstStep::Pending {
            h_step = host_burst.advance(broker, t, session);
        }
        if j_step == BurstStep::Pending {
            j_step = joiner_burst.advance(broker, tablet, t);
        }
        if h_step != BurstStep::Pending && j_step != BurstStep::Pending {
            break;
        }
    }
    (h_step, j_step)
}

// T67 + T54 + Consult F3:
// (A) Post-Ack burst delivers own, group, contact, and imported pictures
//     leaving 0 owed pictures and 0 leftover stream items, with peak live
//     broker slots <= 4.
// (B) A cut-short burst mid-way keeps already-delivered pictures and drains
//     the remainder into per-device `PictureDelivered` stream items.
// (C) Host crash mid-burst recovers via `reconcile_host_link_ceremonies`.
// (D) Duress unlock mid-burst stops cleanly without draining real debt.
// @scenario: device_management :: New device receives full state
#[test]
fn the_burst_after_the_acknowledgement_delivers_every_picture_and_a_cut_short_one_falls_back_to_the_stream()
 {
    // --- Part A: Happy path ---
    let host = HostFixture::build(2, 5, 2, false);
    assert_eq!(host.total_pictures(), 10);
    let broker = MeteredBroker::new();
    let t = now();

    let (tablet, tablet_id, host_burst, joiner_burst, session) =
        complete_link_up_to_ack(&host, &broker, t);
    // Link completed & Ack sent BEFORE any picture arrived on the tablet.
    assert_eq!(tablet.list_owed_pictures().expect("owed").len(), 10);
    let mut host_burst = host_burst.expect("host burst must start");
    let mut joiner_burst = joiner_burst.expect("joiner burst must start");

    let (h_step, j_step) = drive_burst_to_completion(
        &mut host_burst,
        &mut joiner_burst,
        &broker,
        &tablet,
        t,
        session,
    );
    assert_eq!(h_step, BurstStep::Completed);
    assert_eq!(j_step, BurstStep::Completed);

    // Every picture is now shown on Tablet with exact bytes.
    assert!(tablet.list_owed_pictures().expect("owed").is_empty());
    assert_eq!(
        tablet.own_card().expect("own").expect("card").avatar(),
        host.expected_own.as_deref()
    );
    for (gid, expected) in &host.expected_groups {
        assert_eq!(
            tablet.get_group(gid).expect("group").avatar_override(),
            Some(expected.as_slice())
        );
    }
    for (cid, expected) in &host.expected_contacts {
        assert_eq!(
            tablet
                .get_contact(cid)
                .expect("contact")
                .expect("exists")
                .card()
                .avatar(),
            Some(expected.as_slice())
        );
    }
    for (iid, expected) in &host.expected_imported {
        assert_eq!(
            tablet
                .get_contact(iid)
                .expect("imported")
                .expect("exists")
                .card()
                .avatar(),
            Some(expected.as_slice())
        );
    }

    // Host retired all burst debt and queued ZERO leftover PictureDelivered items.
    assert!(
        host.vauchi
            .storage()
            .owed_pictures()
            .list_active_host_owed(&tablet_id)
            .expect("host owed")
            .is_empty()
    );
    let pending = host
        .vauchi
        .storage()
        .sync()
        .load_all_pending_items()
        .expect("pending");
    let pic_items = pending
        .get(&tablet_id)
        .map(|rows| {
            rows.iter()
                .filter(|(_, item, _)| matches!(item, SyncItem::PictureDelivered { .. }))
                .count()
        })
        .unwrap_or(0);
    assert_eq!(
        pic_items, 0,
        "happy-path burst leaves 0 stream picture items"
    );

    let (peak_slots, _, _, _, _) = broker.snapshot();
    assert!(
        peak_slots <= 4,
        "Consult F3: peak live broker slots ({peak_slots}) must stay <= 4"
    );

    // --- Part B: Cut-short burst mid-way drains remainder to stream ---
    let host_cut = HostFixture::build(1, 10, 0, true);
    assert_eq!(host_cut.total_pictures(), 12);
    let broker_cut = MeteredBroker::new();
    let (tablet_cut, tablet_cut_id, hb_cut, jb_cut, session_cut) =
        complete_link_up_to_ack(&host_cut, &broker_cut, t);
    broker_cut.reset_burst_counters();
    // Allow 1 full 65,536-byte burst part (holding ~5-6 max-size pictures),
    // then cut the broker so remaining pictures must drain to the stream.
    broker_cut.cut_after_burst_claims(1);
    let mut hb_cut = hb_cut.expect("host burst");
    let mut jb_cut = jb_cut.expect("joiner burst");

    let (h_cut_step, _j_cut_step) = drive_burst_to_completion(
        &mut hb_cut,
        &mut jb_cut,
        &broker_cut,
        &tablet_cut,
        t,
        session_cut,
    );
    assert_eq!(h_cut_step, BurstStep::Stopped);
    let remaining_owed = tablet_cut.list_owed_pictures().expect("owed").len();
    assert!(
        remaining_owed > 0 && remaining_owed < 12,
        "part 0 must already have delivered some pictures while remainder ({remaining_owed}) falls back"
    );
    assert!(
        host_cut
            .vauchi
            .storage()
            .owed_pictures()
            .list_active_host_owed(&tablet_cut_id)
            .expect("host owed")
            .is_empty(),
        "host must clear host_link_owed_pictures after draining remainder"
    );
    let drained_rows = host_cut
        .vauchi
        .storage()
        .sync()
        .load_all_pending_items()
        .expect("pending");
    let drained_pics = drained_rows
        .get(&tablet_cut_id)
        .map(|rows| {
            rows.iter()
                .filter(|(_, item, _)| matches!(item, SyncItem::PictureDelivered { .. }))
                .count()
        })
        .unwrap_or(0);
    assert!(
        drained_pics >= remaining_owed,
        "host must drain at least every undelivered picture ({remaining_owed}) to stream (got {drained_pics})"
    );

    // --- Part C: Host crash mid-burst recovers via reconcile_host_link_ceremonies ---
    let host_crash = HostFixture::build(1, 3, 0, false);
    let broker_crash = MeteredBroker::new();
    let (_tab_c, tab_c_id, hb_c, _jb_c, _sess_c) =
        complete_link_up_to_ack(&host_crash, &broker_crash, t);
    drop(hb_c); // Simulate host crash right after Ack before burst runs.
    let recovered =
        DeviceSyncOrchestrator::reconcile_host_link_ceremonies(host_crash.vauchi.storage(), t + 5)
            .expect("reconcile");
    assert!(recovered >= 1);
    let crash_pending = host_crash
        .vauchi
        .storage()
        .sync()
        .load_all_pending_items()
        .expect("pending");
    let crash_pics = crash_pending
        .get(&tab_c_id)
        .map(|rows| {
            rows.iter()
                .filter(|(_, item, _)| matches!(item, SyncItem::PictureDelivered { .. }))
                .count()
        })
        .unwrap_or(0);
    assert_eq!(crash_pics, 5);

    // --- Part D: T54 Duress unlock mid-burst stops without draining ---
    let host_duress = HostFixture::build(1, 2, 0, false);
    let broker_duress = MeteredBroker::new();
    let (_tab_d, tab_d_id, hb_d, _jb_d, _sess_d) =
        complete_link_up_to_ack(&host_duress, &broker_duress, t);
    let mut hb_d = hb_d.expect("host burst");
    // Advance with a duress AuthSession (simulating duress unlock).
    let other_session = AuthSession::fresh(AuthMode::Duress);
    assert_eq!(
        hb_d.advance(&broker_duress, t + 1, other_session),
        BurstStep::Stopped
    );
    assert_eq!(
        host_duress
            .vauchi
            .storage()
            .owed_pictures()
            .list_active_host_owed(&tab_d_id)
            .expect("debt intact")
            .len(),
        4,
        "T54: duress stop must never drain or erase real host_link_owed_pictures"
    );
    let duress_pending = host_duress
        .vauchi
        .storage()
        .sync()
        .load_all_pending_items()
        .expect("pending");
    let duress_pics = duress_pending
        .get(&tab_d_id)
        .map(|rows| {
            rows.iter()
                .filter(|(_, item, _)| matches!(item, SyncItem::PictureDelivered { .. }))
                .count()
        })
        .unwrap_or(0);
    assert_eq!(duress_pics, 0, "T54: duress stop must queue 0 stream items");
}

// 50-picture burst measurement (plan §10.1) + ADR-070 SingleCeremonyRendezvous
// strict 4-slot LAN capacity verification (Consult F3).
// @internal
#[test]
fn fifty_picture_burst_measurements_and_four_slot_lan_rendezvous() {
    let t = now();

    // 1. Measure 50 max-size (8,192 B) unique WebP pictures over MeteredBroker.
    //    1 own + 4 groups + 40 exchanged contacts + 5 imported contacts = 50.
    let host50 = HostFixture::build(4, 40, 5, true);
    assert_eq!(host50.total_pictures(), 50);
    let broker50 = MeteredBroker::new();

    let (tablet50, tablet50_id, hb50, jb50, sess50) =
        complete_link_up_to_ack(&host50, &broker50, t);
    assert_eq!(tablet50.list_owed_pictures().expect("owed").len(), 50);
    broker50.reset_burst_counters();

    let mut hb50 = hb50.expect("host burst");
    let mut jb50 = jb50.expect("joiner burst");
    let started = Instant::now();
    let (h_step, j_step) =
        drive_burst_to_completion(&mut hb50, &mut jb50, &broker50, &tablet50, t, sess50);
    let elapsed_ms = started.elapsed().as_millis();

    assert_eq!(h_step, BurstStep::Completed);
    assert_eq!(j_step, BurstStep::Completed);
    assert!(tablet50.list_owed_pictures().expect("owed").is_empty());
    assert!(
        host50
            .vauchi
            .storage()
            .owed_pictures()
            .list_active_host_owed(&tablet50_id)
            .expect("host owed")
            .is_empty()
    );

    let (peak_slots, requests, offer_bytes, claim_bytes, complete_bytes) = broker50.snapshot();
    eprintln!(
        "Slice 9e 50-picture burst measurement: parts={}, elapsed={}ms, requests={}, offer_bytes={}, claim_bytes={}, complete_bytes={}, peak_live_slots={}",
        hb50.parts_sent(),
        elapsed_ms,
        requests,
        offer_bytes,
        claim_bytes,
        complete_bytes,
        peak_slots
    );
    assert_eq!(hb50.parts_sent(), jb50.parts_received());
    assert!(
        hb50.parts_sent() <= 10,
        "50 max-size 8 KiB pictures must pack into <= 10 burst parts (got {})",
        hb50.parts_sent()
    );
    assert!(
        peak_slots <= 4,
        "50-picture burst peak live slots ({peak_slots}) must stay <= 4"
    );

    // 2. Real SingleCeremonyRendezvous (strict 4-slot LAN broker, Consult F3).
    let host_lan = HostFixture::build(2, 9, 0, true);
    assert_eq!(host_lan.total_pictures(), 12);
    let rendezvous = Arc::new(SingleCeremonyRendezvous::new());
    let lan_broker = LocalDeviceLinkBroker::new("654321".to_string(), rendezvous);

    let (tablet_lan, tablet_lan_id, hb_lan, jb_lan, sess_lan) =
        complete_link_up_to_ack(&host_lan, &lan_broker, t);
    let mut hb_lan = hb_lan.expect("lan host burst");
    let mut jb_lan = jb_lan.expect("lan joiner burst");

    let (lh, lj) = drive_burst_to_completion(
        &mut hb_lan,
        &mut jb_lan,
        &lan_broker,
        &tablet_lan,
        t,
        sess_lan,
    );
    assert_eq!(lh, BurstStep::Completed);
    assert_eq!(lj, BurstStep::Completed);
    assert!(tablet_lan.list_owed_pictures().expect("owed").is_empty());
    assert!(
        host_lan
            .vauchi
            .storage()
            .owed_pictures()
            .list_active_host_owed(&tablet_lan_id)
            .expect("host owed")
            .is_empty()
    );
}

// Review Codex F6/F8, Review Kimi F2/F6/F7/F8, Redteam Kimi F4/F6:
// - Host and Joiner burst `advance` perform strictly <= 1 broker call per tick.
// - `Ok(false)` (invalid WebP) for an owed target is NOT acknowledged in `applied`.
// - A stopped burst continues returning `BurstStep::Stopped` on later ticks.
// - `abort_and_drain` drains remaining host debt to per-device stream items.
// - Drain failure reports `BurstStep::Stopped`, never `BurstStep::Completed`.
// @internal
#[test]
fn burst_single_broker_call_per_advance_and_edge_invariants() {
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD as BASE64;
    use sha2::{Digest, Sha256};
    use vauchi_core::exchange::{BurstPictureItem, open_burst_pull_window, seal_burst_part};
    use vauchi_core::sync::{FieldStamp, PictureTarget};

    let t = now();
    let host = HostFixture::build(1, 2, 0, true);
    let broker = MeteredBroker::new();
    let (tablet, tablet_id, hb, jb, session) = complete_link_up_to_ack(&host, &broker, t);
    let mut hb = hb.expect("host burst");
    let mut jb = jb.expect("joiner burst");

    // 1. Every single `advance` on host and joiner makes <= 1 broker call.
    let mut max_host_delta = 0usize;
    let mut max_joiner_delta = 0usize;
    for step in 0..200 {
        let now_step = t + 1 + step as u64;
        if !hb.is_done() {
            let before = broker.snapshot().1;
            let _ = hb.advance(&broker, now_step, session);
            let delta = broker.snapshot().1 - before;
            max_host_delta = max_host_delta.max(delta);
        }
        if !jb.is_done() {
            let before = broker.snapshot().1;
            let _ = jb.advance(&broker, &tablet, now_step);
            let delta = broker.snapshot().1 - before;
            max_joiner_delta = max_joiner_delta.max(delta);
        }
        if hb.is_done() && jb.is_done() {
            break;
        }
    }
    assert!(
        max_host_delta <= 1 && max_joiner_delta <= 1,
        "burst advance must perform <= 1 broker call per tick (host={max_host_delta}, joiner={max_joiner_delta})"
    );
    assert!(tablet.list_owed_pictures().expect("owed").is_empty());

    // 2. Stopped burst keeps returning `BurstStep::Stopped` on subsequent calls (Kimi F8),
    //    and `abort_and_drain` drains remaining host debt cleanly (Redteam Kimi F4).
    let mut host2 = HostFixture::build(1, 2, 0, true);
    let broker2 = MeteredBroker::new();
    let (tablet2, tablet2_id, hb2, jb2, sess2) = complete_link_up_to_ack(&host2, &broker2, t);
    let mut hb2 = hb2.expect("hb2");
    let _jb2 = jb2.expect("jb2");
    let _ = &tablet2;

    host2.vauchi.setup_app_password("burst-pin").expect("pw");
    host2
        .vauchi
        .setup_duress_pin_with_biometric_unlock("998877")
        .expect("duress");
    assert_eq!(
        host2.vauchi.authenticate("998877").expect("auth"),
        AuthMode::Duress
    );
    let wrong_session = host2.vauchi.auth_session();
    assert_eq!(
        hb2.advance(&broker2, t + 1, wrong_session),
        BurstStep::Stopped
    );
    assert_eq!(
        hb2.advance(&broker2, t + 2, sess2),
        BurstStep::Stopped,
        "a stopped host burst must never flip to Completed on a later advance"
    );

    // Fresh burst aborted via `abort_and_drain` drains remaining host debt.
    let host3 = HostFixture::build(1, 2, 0, true);
    let broker3 = MeteredBroker::new();
    let (_tablet3, tablet3_id, hb3, _jb3, sess3) = complete_link_up_to_ack(&host3, &broker3, t);
    let mut hb3 = hb3.expect("hb3");
    hb3.abort_and_drain(t + 5, sess3);
    assert!(
        host3
            .vauchi
            .storage()
            .owed_pictures()
            .list_active_host_owed(&tablet3_id)
            .expect("host3 owed")
            .is_empty(),
        "abort_and_drain must clear active host owed debt"
    );
    let drained_pending = host3
        .vauchi
        .storage()
        .sync()
        .load_pending_items_for_device(&tablet3_id)
        .expect("drained pending")
        .into_iter()
        .filter(|(_, item, _)| matches!(item, SyncItem::PictureDelivered { .. }))
        .count();
    assert_eq!(drained_pending, host3.total_pictures());
    let _ = tablet2_id;

    // 3. Invalid WebP delivery (`Ok(false)` while target remains owed) MUST NOT
    //    be acknowledged in the joiner's pull-window `applied` receipt (Review F6 / Kimi F2).
    let host4 = HostFixture::build(0, 0, 0, true);
    let broker4 = RelayLikeBroker::new();
    let (tablet4, _tablet4_id, _hb4, jb4, _sess4) = complete_link_up_to_ack(&host4, &broker4, t);
    let mut jb4 = jb4.expect("jb4");
    assert!(tablet4.is_own_picture_owed().expect("tablet4 owes own"));

    // Read the manifest and offer code directly by seeding a bogus WebP burst part
    // on offer 0 via a controlled JoinerPictureBurst.
    let bogus_bytes = b"not-a-valid-webp-image-payload".to_vec();
    let bogus_hash: [u8; 32] = Sha256::digest(&bogus_bytes).into();
    let offer0 = broker4.exchange_offer("", Some(300)).expect("offer0");
    let pull_code = broker4.exchange_offer("", Some(300)).expect("pull");
    let manifest = vauchi_core::exchange::LinkSnapshotManifest {
        channel_key: [7u8; 32].into(),
        snapshot_sha256: [9u8; 32],
        part_count: 1,
        snapshot_uncompressed_len: 100,
        snapshot_compressed_len: 100,
        initial_pull_code: String::new(),
        completion_code: String::new(),
        picture_count: 1,
    };
    let bad_item = BurstPictureItem {
        target: PictureTarget::OwnCard,
        hash: bogus_hash,
        stamp: FieldStamp {
            timestamp: t + 50,
            device_id: [3u8; 32],
        },
        bytes: bogus_bytes,
    };
    let ct = seal_burst_part(&manifest, 0, true, &pull_code, &[bad_item]).expect("seal bad");
    broker4
        .exchange_claim(&offer0, &BASE64.encode(ct))
        .expect("claim bad part");

    let mut bad_joiner = JoinerPictureBurst::new(manifest.clone(), vec![offer0], t);
    for step in 0..10 {
        if bad_joiner.advance(&broker4, &tablet4, t + 1 + step) != BurstStep::Pending {
            break;
        }
    }
    let window_b64 = broker4
        .exchange_complete(&pull_code)
        .expect("poll pull")
        .expect("joiner pull window");
    let window = open_burst_pull_window(&manifest, 0, &BASE64.decode(window_b64).expect("b64"))
        .expect("open window");
    assert!(
        window.applied.is_empty(),
        "invalid WebP delivery returning Ok(false) while still owed must NOT appear in `applied`"
    );
    assert!(
        tablet4.is_own_picture_owed().expect("still owed"),
        "OwnCard must still be owed after rejected invalid WebP"
    );
    let _ = &mut jb4;

    // 4. Drain failure on final window reports `BurstStep::Stopped`, NOT `Completed` (Kimi F6).
    let bad_persistence = DeviceLinkPersistence {
        storage_path: std::path::PathBuf::from("/nonexistent-dir-9e/fail.db"),
        storage_key: SymmetricKey::generate(),
    };
    let mut failing_host = HostPictureBurst::new(
        manifest.clone(),
        bad_persistence,
        [4u8; 32],
        session,
        vec!["unused".to_string()],
        t,
    );
    assert_eq!(
        failing_host.advance(&broker4, t + 1, session),
        BurstStep::Stopped,
        "host burst with unreadable storage must stop, not claim Completed"
    );
    assert_eq!(
        failing_host.advance(&broker4, t + 2, session),
        BurstStep::Stopped,
        "stopped burst remains Stopped on retry"
    );
    let _ = tablet_id;
}

// Review Codex F2/F4, Review Kimi F3/F4, Redteam Kimi F5:
// - Malformed post-send `InvalidMessage("missing payload in response")` on
//   control claim does NOT revoke (treats as uncertain post-send delivery).
// - Auth-session switch while control claim is rate-limited stops WITHOUT
//   modifying the original profile's `Prepared` ceremony record.
// - Explicit `cancel()` while control claim is rate-limited revokes AND sends
//   `Cancelled` refusal so the joiner terminates immediately with `"cancelled"`.
// - Responder `SendingCompletion` under persistent `RateLimited` reaches
//   terminal `AckUnconfirmed` once past the timeout deadline.
// @internal
#[test]
fn host_channel_and_responder_review_redteam_regressions() {
    use vauchi_core::storage::HostLinkCeremonyState;

    struct ScriptedBroker {
        inner: RelayLikeBroker,
        claim_err: Mutex<Option<NetworkError>>,
        always_rate_limit_claims: std::sync::atomic::AtomicBool,
    }
    impl ScriptedBroker {
        fn new() -> Self {
            Self {
                inner: RelayLikeBroker::new(),
                claim_err: Mutex::new(None),
                always_rate_limit_claims: std::sync::atomic::AtomicBool::new(false),
            }
        }
    }
    impl DeviceLinkBroker for ScriptedBroker {
        fn exchange_offer(&self, payload: &str, ttl: Option<u64>) -> Result<String, NetworkError> {
            self.inner.exchange_offer(payload, ttl)
        }
        fn exchange_claim(&self, code: &str, response: &str) -> Result<String, NetworkError> {
            if self
                .always_rate_limit_claims
                .load(std::sync::atomic::Ordering::SeqCst)
            {
                return Err(NetworkError::RateLimited {
                    retry_after_secs: 1,
                });
            }
            if let Some(err) = self.claim_err.lock().unwrap().take() {
                return Err(err);
            }
            self.inner.exchange_claim(code, response)
        }
        fn exchange_complete(&self, code: &str) -> Result<Option<String>, NetworkError> {
            self.inner.exchange_complete(code)
        }
    }

    let drive_to_finalizing = |host: &HostFixture,
                               broker: &ScriptedBroker,
                               t: u64|
     -> (
        DeviceLinkInitiatorMachine,
        DeviceLinkResponderMachine,
        AuthSession,
    ) {
        let initiator = host.vauchi.device_link_initiator().expect("initiator");
        let id = host.vauchi.identity().expect("id").public_id();
        let session = host.vauchi.auth_session();
        let mut h = DeviceLinkInitiatorMachine::new(
            initiator,
            id,
            TIMEOUT_SECS,
            Some(host.persistence.clone()),
            session,
        );
        let ev = h.advance(broker, t, session);
        assert!(matches!(ev, InitiatorEvent::QrReady { .. }));
        let invitation = h.join_invitation().expect("invitation");
        let mut r = DeviceLinkResponderMachine::new(invitation, "Tablet".into(), TIMEOUT_SECS)
            .expect("responder");
        let _ = r.advance(broker, t);
        let code = match h.advance(broker, t, session) {
            InitiatorEvent::ConfirmationRequired {
                confirmation_code, ..
            } => confirmation_code,
            other => panic!("expected ConfirmationRequired, got {other:?}"),
        };
        let _ = h.confirm_manual(broker, code, t, session);
        (h, r, session)
    };

    let t = now();

    // 1. Auth-session switch during rate-limited control claim must NOT write to
    //    original profile's storage (ceremony stays `Prepared`, Review F4).
    let mut host1 = HostFixture::build(0, 0, 0, false);
    let broker1 = ScriptedBroker::new();
    let (mut h1, _r1, sess1) = drive_to_finalizing(&host1, &broker1, t);
    *broker1.claim_err.lock().unwrap() = Some(NetworkError::RateLimited {
        retry_after_secs: 5,
    });
    for _ in 0..3 {
        assert!(matches!(
            h1.advance(&broker1, t, sess1),
            InitiatorEvent::None
        ));
    }
    host1.vauchi.setup_app_password("reg-pin").expect("pw");
    host1
        .vauchi
        .setup_duress_pin_with_biometric_unlock("887766")
        .expect("duress");
    assert_eq!(
        host1.vauchi.authenticate("887766").expect("auth"),
        AuthMode::Duress
    );
    let duress_sess = host1.vauchi.auth_session();
    assert!(matches!(
        h1.advance(&broker1, t + 1, duress_sess),
        InitiatorEvent::None
    ));
    let real_storage = vauchi_core::storage::Storage::open(
        &host1.persistence.storage_path,
        host1.persistence.storage_key.clone(),
    )
    .expect("reopen real storage");
    let rec1 = real_storage
        .device_link_ceremony()
        .list_host_ceremonies()
        .expect("list")
        .into_iter()
        .next()
        .expect("ceremony");
    assert_eq!(
        rec1.state,
        HostLinkCeremonyState::Prepared,
        "auth-session change must not reopen or mutate previous profile's Prepared ceremony"
    );

    // 2. Explicit `cancel()` during rate-limited control claim revokes AND sends
    //    `Cancelled` refusal so joiner fails immediately with `"cancelled"` (Kimi F3/F5).
    let host2 = HostFixture::build(0, 0, 0, false);
    let broker2 = ScriptedBroker::new();
    let (mut h2, mut r2, sess2) = drive_to_finalizing(&host2, &broker2, t);
    *broker2.claim_err.lock().unwrap() = Some(NetworkError::RateLimited {
        retry_after_secs: 5,
    });
    for _ in 0..3 {
        assert!(matches!(
            h2.advance(&broker2, t, sess2),
            InitiatorEvent::None
        ));
    }
    let _ = h2.cancel(&broker2);
    let rec2 = host2
        .vauchi
        .storage()
        .device_link_ceremony()
        .list_host_ceremonies()
        .expect("list")
        .into_iter()
        .next()
        .expect("ceremony");
    assert_eq!(rec2.state, HostLinkCeremonyState::Revoked);
    assert_eq!(
        r2.advance(&broker2, t + 1),
        ResponderEvent::Failed {
            reason: "cancelled".to_string()
        },
        "explicit cancel of unreleased TransferringParts must deliver Cancelled refusal"
    );

    // 3. Post-send malformed `InvalidMessage("missing payload in response")` on
    //    control claim does NOT revoke (enters Released { uncertain: true }, Review F2).
    let host3 = HostFixture::build(0, 0, 0, false);
    let broker3 = ScriptedBroker::new();
    let (mut h3, _r3, sess3) = drive_to_finalizing(&host3, &broker3, t);
    for attempt in 0..8 {
        *broker3.claim_err.lock().unwrap() = Some(NetworkError::InvalidMessage(
            "missing payload in response".to_string(),
        ));
        let _ = h3.advance(&broker3, t + attempt, sess3);
    }
    let rec3 = host3
        .vauchi
        .storage()
        .device_link_ceremony()
        .list_host_ceremonies()
        .expect("list")
        .into_iter()
        .next()
        .expect("ceremony");
    assert_eq!(
        rec3.state,
        HostLinkCeremonyState::Released { uncertain: true },
        "response-decoding InvalidMessage after submission must never revoke"
    );

    // 4. Responder `SendingCompletion` under persistent `RateLimited` hits
    //    deadline and finishes with `AckUnconfirmed` (Kimi F4).
    let host4 = HostFixture::build(0, 0, 0, false);
    let broker4 = ScriptedBroker::new();
    let (mut h4, mut r4, sess4) = drive_to_finalizing(&host4, &broker4, t);
    let mut ready = false;
    for step in 0..30 {
        let _ = h4.advance(&broker4, t + step, sess4);
        if matches!(
            r4.advance(&broker4, t + step),
            ResponderEvent::ResponseReady
        ) {
            ready = true;
            break;
        }
    }
    assert!(ready, "responder must reach ResponseReady");
    r4.confirm_adopted(LinkAdoptOutcome::Adopted);
    broker4
        .always_rate_limit_claims
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let mut settled = None;
    for step in 0..=(TIMEOUT_SECS + 5) {
        let ev = r4.advance(&broker4, t + 40 + step);
        if !matches!(ev, ResponderEvent::None) {
            settled = Some(ev);
            break;
        }
    }
    assert_eq!(
        settled,
        Some(ResponderEvent::AckUnconfirmed),
        "persistent RateLimited on SendingCompletion must settle to AckUnconfirmed at deadline"
    );
}
