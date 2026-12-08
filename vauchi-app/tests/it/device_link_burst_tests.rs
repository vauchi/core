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
// @scenario: device_management :: Post-Ack burst delivers pictures and falls back on interruption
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
