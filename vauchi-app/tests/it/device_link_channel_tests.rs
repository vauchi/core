// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Multi-part pulled device-link channel acceptance tests
//! (vauchi/private#1528, Slice 9a: T41–T43, T62, T63, T66, rate-limit pacing).

#![cfg(all(feature = "network-http", feature = "storage"))]

use std::io::Write;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use flate2::Compression;
use flate2::write::DeflateEncoder;
use vauchi_app::orchestrator::device_link_machine::{DeviceLinkInitiatorMachine, InitiatorEvent};
use vauchi_app::orchestrator::device_link_relay::DeviceLinkBroker;
use vauchi_app::orchestrator::device_link_responder_machine::{
    DeviceLinkResponderMachine, ResponderEvent,
};
use vauchi_app::orchestrator::local_client::RemoteRendezvousBroker;
use vauchi_app::orchestrator::local_rendezvous::{LocalDeviceLinkBroker, SingleCeremonyRendezvous};
use vauchi_core::contact::Contact;
use vauchi_core::contact_card::{ContactCard, ContactField, FieldType};
use vauchi_core::crypto::{SigningKeyPair, SymmetricKey};
use vauchi_core::exchange::{
    DeviceLinkInitiator, DeviceLinkQR, DeviceLinkRequest, DeviceLinkResponder, ExchangeError,
    LINK_PART_CIPHERTEXT_BYTES, LinkSnapshotManifest, MAX_DEVICE_NAME_BYTES, MAX_DEVICE_NAME_CHARS,
    MAX_LINK_PARTS, MAX_SNAPSHOT_UNCOMPRESSED_BYTES, PreparedSnapshotParts, ProximityProof,
    bounded_inflate, open_pull_window, seal_part_chunk,
};
use vauchi_core::identity::{DeviceInfo, DeviceNumber, DeviceRegistry, Identity};
use vauchi_core::network::NetworkError;
use vauchi_core::sync::DeviceSyncPayload;
use zeroize::Zeroizing;

use crate::common::device_sync::full_sync_json_of;
use crate::common::relay_like_broker::{RELAY_MAX_EXCHANGE_PAYLOAD_BYTES, RelayLikeBroker};
use crate::device_link_size_tests::{
    Counted, HOST_ANSWERS_TIMEOUT, Link, ORDINARY, Path, Phone, TIMEOUT_SECS, adopt, clone_phone,
    device_names, host_listener, link, now, phone_with,
};

pub(crate) const PADDED_PART_B64_LEN: usize = LINK_PART_CIPHERTEXT_BYTES.div_ceil(3) * 4;

/// Builds deterministic high-entropy ASCII text (base64 alphabet) so `flate2`
/// cannot deduplicate or compress snapshot text across contacts (since Slice 9e
/// strips avatars out of snapshot parts into references + post-Ack burst).
fn incompressible_text(seed: usize, len: usize) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut x: u32 = ((seed as u32).wrapping_add(1)).wrapping_mul(0x9E37_79B9) ^ 0xA5A5_5A5A;
    if x == 0 {
        x = 0x9E37_79B9;
    }
    let mut out = String::with_capacity(len);
    for _ in 0..len {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        out.push(ALPHABET[(x as usize) & 63] as char);
    }
    out
}

fn add_unique_avatar_contact(vauchi: &vauchi_core::api::Vauchi, n: usize, at: u64) {
    let mut card = ContactCard::new(&format!("Contact {n:04}"));
    card.add_field(ContactField::new(
        FieldType::Phone,
        "Mobile",
        "+41791234567",
        at,
    ))
    .expect("field");
    // 10 × 940 chars of 6-bit entropy ≈ 7.5 KiB compressed per contact
    // (matches the ~7.5 KiB compressed footprint avatars used before Slice 9e).
    for f in 0..10usize {
        let seed = n.wrapping_mul(31).wrapping_add(f);
        card.add_field(ContactField::new(
            FieldType::Custom,
            &format!("Data{f}"),
            &incompressible_text(seed, 940),
            at,
        ))
        .expect("entropy field");
    }
    let mut pk = [0xC0u8; 32];
    pk[..8].copy_from_slice(&(n as u64).to_be_bytes());
    let contact = Contact::from_exchange(pk, card, SymmetricKey::generate(), at);
    vauchi.add_contact(contact).expect("add contact");
}

pub(crate) fn phone_with_unique_avatars(contacts: usize) -> Phone {
    let phone = phone_with(ORDINARY, 0);
    let at = now();
    for n in 0..contacts {
        add_unique_avatar_contact(&phone.vauchi, n, at);
    }
    phone
}

pub(crate) fn drive_pair(
    phone: &mut Phone,
    host_broker: &dyn DeviceLinkBroker,
    joiner_broker: &dyn DeviceLinkBroker,
    at: u64,
) -> (
    InitiatorEvent,
    ResponderEvent,
    Option<Result<usize, String>>,
) {
    let initiator = phone.vauchi.device_link_initiator().expect("initiator");
    let mut host = DeviceLinkInitiatorMachine::new(
        initiator,
        "alice".to_string(),
        TIMEOUT_SECS,
        Some(phone.persistence.clone()),
        phone.vauchi.auth_session(),
    );
    let offered = host.advance(host_broker, at, phone.vauchi.auth_session());
    assert!(
        matches!(offered, InitiatorEvent::QrReady { .. }),
        "{offered:?}"
    );
    let invitation = host.join_invitation().expect("invitation");
    let mut joiner = DeviceLinkResponderMachine::new(invitation, "Tablet".into(), TIMEOUT_SECS)
        .expect("invitation parses");

    // Allow the joiner to retry if its request claim answer is lost (T62).
    let mut confirmation_code = None;
    for _ in 0..8 {
        match joiner.advance(joiner_broker, at) {
            ResponderEvent::RequestPosted {
                confirmation_code: code,
            } => {
                confirmation_code = Some(code);
                break;
            }
            ResponderEvent::None => continue,
            other => panic!("unexpected joiner event while posting request: {other:?}"),
        }
    }
    let confirmation_code = confirmation_code.expect("joiner posted request");

    let asked = host.advance(host_broker, at, phone.vauchi.auth_session());
    assert!(
        matches!(asked, InitiatorEvent::ConfirmationRequired { .. }),
        "{asked:?}"
    );
    let _ = host.confirm_manual(
        host_broker,
        confirmation_code,
        at,
        phone.vauchi.auth_session(),
    );

    let mut host_event = InitiatorEvent::None;
    let mut joiner_event = ResponderEvent::None;
    let mut adopted = None;
    for _ in 0..600 {
        if matches!(host_event, InitiatorEvent::None) {
            host_event = host.advance(host_broker, at, phone.vauchi.auth_session());
        }
        if matches!(joiner_event, ResponderEvent::None) {
            joiner_event = joiner.advance(joiner_broker, at);
            if joiner_event == ResponderEvent::ResponseReady
                && let Some(r) = joiner.take_response()
            {
                let res = adopt(&r);
                if res.is_ok() {
                    joiner.confirm_adopted(vauchi_core::api::LinkAdoptOutcome::Adopted);
                } else {
                    joiner.report_adopt_failed(false, "adopt_failed".into());
                }
                adopted = Some(res);
            }
        } else if joiner_event == ResponderEvent::ResponseReady
            && !matches!(
                joiner.phase(),
                vauchi_app::orchestrator::device_link_responder_machine::ResponderPhase::Completed
                    | vauchi_app::orchestrator::device_link_responder_machine::ResponderPhase::Failed
            )
        {
            let _ = joiner.advance(joiner_broker, at);
        }
        if !matches!(host_event, InitiatorEvent::None)
            && !matches!(joiner_event, ResponderEvent::None)
        {
            break;
        }
    }
    if adopted.is_none() {
        adopted = joiner.take_response().map(|r| adopt(&r));
    }
    (host_event, joiner_event, adopted)
}

/// T41: a phone whose compact deflated snapshot exceeds the 40-part ceiling is
/// refused on both paths BEFORE the phone persists the tablet in its registry.
// @internal
#[test]
fn a_phone_over_the_link_ceiling_is_refused_before_it_lists_the_tablet() {
    // 270 contacts with unique 8,192 B incompressible WebPs exceed 40 * 49,000 B.
    let base = phone_with_unique_avatars(270);
    for path in [Path::Relay, Path::Socket] {
        let mut phone = clone_phone(&base);
        let outcome = link(&mut phone, path);

        assert_eq!(
            outcome.host,
            InitiatorEvent::Failed {
                reason: "snapshot_too_large".to_string()
            },
            "{path:?}: host must fail with snapshot_too_large; {outcome:#?}"
        );
        assert_eq!(
            outcome.joiner,
            ResponderEvent::Failed {
                reason: "snapshot_too_large".to_string()
            },
            "{path:?}: joiner must learn snapshot_too_large; {outcome:#?}"
        );
        assert!(outcome.adopted.is_none(), "{path:?}: tablet adopts nothing");
        assert_eq!(
            outcome.phone_devices.len(),
            1,
            "{path:?}: phone must not list the tablet when over the link ceiling"
        );
        assert!(outcome.agrees());
    }
}

#[derive(Clone)]
enum PartTamper {
    AlterSecondPartBit,
    SwapFirstTwoParts,
    ReplayForeignPart0(String),
}

struct TamperingBroker<'a> {
    inner: &'a dyn DeviceLinkBroker,
    mode: PartTamper,
    seen_parts: Mutex<Vec<(String, String)>>,
    swapped_first: Mutex<Option<(String, String)>>,
}

impl<'a> TamperingBroker<'a> {
    fn new(inner: &'a dyn DeviceLinkBroker, mode: PartTamper) -> Self {
        Self {
            inner,
            mode,
            seen_parts: Mutex::new(Vec::new()),
            swapped_first: Mutex::new(None),
        }
    }
}

impl DeviceLinkBroker for TamperingBroker<'_> {
    fn exchange_offer(&self, payload: &str, expires: Option<u64>) -> Result<String, NetworkError> {
        self.inner.exchange_offer(payload, expires)
    }

    fn exchange_claim(&self, code: &str, response: &str) -> Result<String, NetworkError> {
        if response.len() != PADDED_PART_B64_LEN {
            return self.inner.exchange_claim(code, response);
        }
        let mut seen = self.seen_parts.lock().expect("uncontended");
        let idx = seen.len();
        seen.push((code.to_string(), response.to_string()));
        drop(seen);

        match &self.mode {
            PartTamper::AlterSecondPartBit if idx == 1 => {
                let mut bytes = BASE64.decode(response).expect("part b64");
                bytes[50] ^= 0x01;
                self.inner.exchange_claim(code, &BASE64.encode(bytes))
            }
            PartTamper::SwapFirstTwoParts if idx == 0 => {
                *self.swapped_first.lock().expect("uncontended") =
                    Some((code.to_string(), response.to_string()));
                Ok(String::new())
            }
            PartTamper::SwapFirstTwoParts if idx == 1 => {
                let (code0, part0) = self
                    .swapped_first
                    .lock()
                    .expect("uncontended")
                    .take()
                    .expect("part 0 held");
                // Deposit part 1 into slot 0 and part 0 into slot 1.
                self.inner.exchange_claim(&code0, response)?;
                self.inner.exchange_claim(code, &part0)
            }
            PartTamper::ReplayForeignPart0(foreign) if idx == 0 => {
                self.inner.exchange_claim(code, foreign)
            }
            _ => self.inner.exchange_claim(code, response),
        }
    }

    fn exchange_complete(&self, code: &str) -> Result<Option<String>, NetworkError> {
        self.inner.exchange_complete(code)
    }
}

/// T42: altering a part's ciphertext, swapping two parts within a link, or
/// replaying a valid part from another ceremony leaves the tablet with nothing.
// @internal
#[test]
fn a_link_part_altered_swapped_or_replayed_leaves_the_tablet_with_nothing() {
    let at = now();

    // Ceremony A: capture a genuine encrypted part 0 from a separate identity/link.
    let mut foreign_phone = phone_with_unique_avatars(15);
    let foreign_relay = RelayLikeBroker::new();
    let capture = TamperingBroker::new(&foreign_relay, PartTamper::AlterSecondPartBit);
    // Run without tampering by letting capture record part 0 before part 1 is altered.
    let _ = drive_pair(&mut foreign_phone, &capture, &foreign_relay, at);
    let foreign_part_0 = capture
        .seen_parts
        .lock()
        .expect("uncontended")
        .first()
        .expect("ceremony A produced part 0")
        .1
        .clone();

    let base_phone = phone_with_unique_avatars(15);
    for (label, mode) in [
        ("altered", PartTamper::AlterSecondPartBit),
        ("swapped", PartTamper::SwapFirstTwoParts),
        ("replayed", PartTamper::ReplayForeignPart0(foreign_part_0)),
    ] {
        let mut phone = clone_phone(&base_phone);
        let relay = RelayLikeBroker::new();
        let tampered = TamperingBroker::new(&relay, mode);
        let (_host_event, joiner_event, adopted) = drive_pair(&mut phone, &tampered, &relay, at);

        assert!(
            matches!(
                &joiner_event,
                ResponderEvent::Failed { reason }
                    if reason == "decrypt_error" || reason == "invalid_qr"
            ),
            "{label}: joiner must refuse tampered part, got {joiner_event:?}"
        );
        assert!(
            adopted.is_none(),
            "{label}: tablet must hold nothing when a part fails authentication"
        );
    }
}

/// T43: a snapshot whose manifest exceeds the uncompressed ceiling or whose
/// deflate stream expands past its declared length is refused before allocation.
// @internal
#[test]
fn a_snapshot_that_expands_past_its_bound_is_refused_before_allocation() {
    // 1. Over-cap declared length is refused before any Vec allocation.
    let over_cap = MAX_SNAPSHOT_UNCOMPRESSED_BYTES + 1;
    assert!(matches!(
        bounded_inflate(&[], over_cap),
        Err(ExchangeError::SnapshotTooLarge)
    ));
    let bad_manifest = LinkSnapshotManifest {
        part_count: 1,
        snapshot_uncompressed_len: over_cap as u32,
        snapshot_compressed_len: 100,
        snapshot_sha256: [0x11; 32],
        picture_count: 0,
        channel_key: Zeroizing::new([0x22; 32]),
        initial_pull_code: "100001".to_string(),
        completion_code: String::new(),
    };
    assert!(matches!(
        bad_manifest.validate(),
        Err(ExchangeError::SnapshotTooLarge)
    ));

    // 2. Deflate bomb: >16 MiB of zeros compresses to ~16 KiB (fits 1 link part).
    let mut enc = DeflateEncoder::new(Vec::new(), Compression::best());
    let zeros = vec![0u8; 64 * 1024];
    let total_chunks = (MAX_SNAPSHOT_UNCOMPRESSED_BYTES / zeros.len()) + 1;
    for _ in 0..total_chunks {
        enc.write_all(&zeros).expect("deflate");
    }
    let bomb = enc.finish().expect("finish deflate");
    assert!(
        bomb.len() < 49_000,
        "bomb ({} B) must fit inside a single link part",
        bomb.len()
    );
    assert!(matches!(
        bounded_inflate(&bomb, 1024),
        Err(ExchangeError::SnapshotTooLarge)
    ));
    assert!(matches!(
        bounded_inflate(&bomb, MAX_SNAPSHOT_UNCOMPRESSED_BYTES),
        Err(ExchangeError::SnapshotTooLarge)
    ));

    // 3. End-to-end through DeviceLinkResponderMachine: malicious host sends
    //    valid control response claiming 1,024 uncompressed bytes, then serves `bomb`.
    let at = now();
    let master_seed = [0x55u8; 32];
    let identity = Identity::from_device_link(
        master_seed,
        "Alice".into(),
        DeviceNumber::first_device(),
        "Phone".into(),
        at,
    );
    let registry = DeviceRegistry::new(
        identity.device_info().to_registered(&master_seed),
        identity.signing_keypair(),
    );
    let initiator = DeviceLinkInitiator::new(master_seed, &identity, registry, at);
    let relay = RelayLikeBroker::new();
    let qr_code = relay.exchange_offer("alice", Some(TIMEOUT_SECS)).unwrap();
    let invitation = vauchi_core::exchange::DeviceLinkJoinInvitation {
        qr_data: initiator.qr().to_data_string(),
        broker_code: qr_code.clone(),
        relay_url: None,
        local_rendezvous: None,
    };
    let mut joiner =
        DeviceLinkResponderMachine::new(invitation, "Tablet".into(), TIMEOUT_SECS).unwrap();
    let ResponderEvent::RequestPosted { confirmation_code } = joiner.advance(&relay, at) else {
        panic!("joiner posts request");
    };
    let claim_b64 = relay.exchange_complete(&qr_code).unwrap().unwrap();
    let claim_val: serde_json::Value =
        serde_json::from_slice(&BASE64.decode(claim_b64).unwrap()).unwrap();
    let req_bytes: Vec<u8> = serde_json::from_value(claim_val["request"].clone()).unwrap();
    let response_code = claim_val["response_code"].as_str().unwrap().to_string();

    let (_conf, request) = initiator.prepare_confirmation(&req_bytes).unwrap();
    let proof =
        ProximityProof::manual_confirmation(initiator.qr().link_key(), &confirmation_code, at);
    let m0 = relay.exchange_offer("", Some(TIMEOUT_SECS)).unwrap();
    let manifest = LinkSnapshotManifest {
        part_count: 1,
        snapshot_uncompressed_len: 1024,
        snapshot_compressed_len: bomb.len() as u32,
        snapshot_sha256: [0xAA; 32],
        picture_count: 0,
        channel_key: Zeroizing::new([0x77; 32]),
        initial_pull_code: m0.clone(),
        completion_code: String::new(),
    };
    let (encrypted_control, _, _) = initiator
        .confirm_link_control(&request, manifest.clone(), &proof, at)
        .unwrap();
    relay
        .exchange_claim(&response_code, &BASE64.encode(encrypted_control))
        .unwrap();

    // Advance joiner until it posts its pull window on m0, then serve `bomb`.
    let mut joiner_event = ResponderEvent::None;
    let mut served_bomb = false;
    for _ in 0..16 {
        joiner_event = joiner.advance(&relay, at);
        if !matches!(joiner_event, ResponderEvent::None) {
            break;
        }
        if !served_bomb && let Ok(Some(win_b64)) = relay.exchange_complete(&m0) {
            let window = open_pull_window(&manifest, 0, &BASE64.decode(win_b64).unwrap()).unwrap();
            let part_ct = seal_part_chunk(&manifest, 0, &bomb, None).unwrap();
            relay
                .exchange_claim(&window.slots[0].1, &BASE64.encode(part_ct))
                .unwrap();
            served_bomb = true;
        }
    }
    assert!(served_bomb, "host served the bomb part");
    assert_eq!(
        joiner_event,
        ResponderEvent::Failed {
            reason: "snapshot_too_large".to_string()
        }
    );
    assert!(joiner.take_response().is_none());
}

struct DropNthClaimAnswer<'a> {
    inner: &'a dyn DeviceLinkBroker,
    target: usize,
    seen: AtomicUsize,
    dropped: AtomicUsize,
}

impl<'a> DropNthClaimAnswer<'a> {
    fn new(inner: &'a dyn DeviceLinkBroker, target: usize) -> Self {
        Self {
            inner,
            target,
            seen: AtomicUsize::new(0),
            dropped: AtomicUsize::new(0),
        }
    }
}

impl DeviceLinkBroker for DropNthClaimAnswer<'_> {
    fn exchange_offer(&self, payload: &str, expires: Option<u64>) -> Result<String, NetworkError> {
        self.inner.exchange_offer(payload, expires)
    }

    fn exchange_claim(&self, code: &str, response: &str) -> Result<String, NetworkError> {
        let idx = self.seen.fetch_add(1, Ordering::Relaxed);
        let result = self.inner.exchange_claim(code, response);
        if idx == self.target && result.is_ok() {
            self.dropped.fetch_add(1, Ordering::Relaxed);
            return Err(NetworkError::ReceiveFailed(
                "simulated lost claim answer".into(),
            ));
        }
        result
    }

    fn exchange_complete(&self, code: &str) -> Result<Option<String>, NetworkError> {
        self.inner.exchange_complete(code)
    }
}

pub(crate) fn build_exact_40_part_phone() -> (Phone, usize) {
    let at = now();
    let mut n = 250usize;
    let phone = phone_with_unique_avatars(n);
    loop {
        let payload =
            DeviceSyncPayload::from_json(&full_sync_json_of(&phone.vauchi)).expect("payload");
        let prepared = PreparedSnapshotParts::from_payload(&payload, "M0".into())
            .expect("must not overshoot 40 parts while building fixture");
        if usize::from(prepared.part_count()) == MAX_LINK_PARTS {
            return (phone, n);
        }
        add_unique_avatar_contact(&phone.vauchi, n, at);
        n += 1;
        assert!(n < 275, "failed to hit exact 40 parts");
    }
}

#[derive(Clone, Copy)]
enum DropTarget {
    TabletQr,
    PhoneReturnChannel,
    PhonePart,
}

fn run_t62_case(
    phone: &Phone,
    n_contacts: usize,
    at: u64,
    path: Path,
    label: &str,
    target: DropTarget,
) -> (usize, usize) {
    // Fresh phone copy for each run so device_name "Tablet" is untaken.
    let mut run_phone = clone_phone(phone);

    let relay = RelayLikeBroker::new();
    let rendezvous = Arc::new(SingleCeremonyRendezvous::new());
    let local = LocalDeviceLinkBroker::new("100001".to_string(), Arc::clone(&rendezvous));
    let listener = matches!(path, Path::Socket).then(|| host_listener(&rendezvous));
    let remote = listener
        .as_ref()
        .map(|l| RemoteRendezvousBroker::new(l.addr(), HOST_ANSWERS_TIMEOUT, HOST_ANSWERS_TIMEOUT));
    let (host_base, joiner_base): (&dyn DeviceLinkBroker, &dyn DeviceLinkBroker) = match &remote {
        Some(remote) => (&local, remote),
        None => (&relay, &relay),
    };

    let host_drop = match target {
        DropTarget::PhoneReturnChannel => Some(DropNthClaimAnswer::new(host_base, 0)),
        DropTarget::PhonePart => Some(DropNthClaimAnswer::new(host_base, 5)),
        DropTarget::TabletQr => None,
    };
    let joiner_drop = match target {
        DropTarget::TabletQr => Some(DropNthClaimAnswer::new(joiner_base, 0)),
        _ => None,
    };
    let host_counted = Counted::new(
        host_drop
            .as_ref()
            .map_or(host_base, |d| d as &dyn DeviceLinkBroker),
    );
    let joiner_counted = match path {
        Path::Relay => Counted::new(
            joiner_drop
                .as_ref()
                .map_or(joiner_base, |d| d as &dyn DeviceLinkBroker),
        ),
        Path::Socket => Counted::framed(
            joiner_drop
                .as_ref()
                .map_or(joiner_base, |d| d as &dyn DeviceLinkBroker),
        ),
    };

    let started = Instant::now();
    let (host_event, joiner_event, adopted) =
        drive_pair(&mut run_phone, &host_counted, &joiner_counted, at);
    let elapsed = started.elapsed();

    let outcome = Link {
        host: host_event,
        joiner: joiner_event,
        adopted,
        phone_devices: device_names(&run_phone.vauchi),
        host_traffic: host_counted.traffic(),
        joiner_traffic: joiner_counted.traffic(),
    };
    let dropped = host_drop.map_or(0, |d| d.dropped.load(Ordering::Relaxed))
        + joiner_drop.map_or(0, |d| d.dropped.load(Ordering::Relaxed));

    println!(
        "T62 {path:?} {label}: elapsed={elapsed:?} host_reqs={} joiner_reqs={} host_claims={}",
        outcome.host_traffic.requests,
        outcome.joiner_traffic.requests,
        outcome.host_traffic.claims.len(),
    );
    assert!(
        outcome.agrees() && outcome.adopted == Some(Ok(n_contacts)),
        "{path:?} {label}: 40-part link must complete despite lost claim answer; {outcome:#?}"
    );
    (dropped, outcome.host_traffic.claims.len())
}

/// T62: a 40-part link completes on both LAN and the relay stand-in despite a
/// lost claim answer on (1) the tablet's claim of the QR code, (2) the phone's
/// claim of R, and (3) a data part's claim. Prints elapsed time and requests.
// @internal
#[test]
fn forty_parts_link_on_lan_and_through_the_relay_stand_in_despite_a_lost_claim_answer() {
    let (phone, n_contacts) = build_exact_40_part_phone();
    let at = now();

    for path in [Path::Relay, Path::Socket] {
        for (label, target) in [
            ("tablet_qr_claim", DropTarget::TabletQr),
            ("phone_return_R", DropTarget::PhoneReturnChannel),
            ("phone_part_claim", DropTarget::PhonePart),
        ] {
            let (dropped, claims) = run_t62_case(&phone, n_contacts, at, path, label, target);
            assert_eq!(dropped, 1, "{path:?} {label}: fault must have fired once");
            assert!(
                claims > MAX_LINK_PARTS,
                "{path:?} {label}: expected control + 40 part claims, got {claims}"
            );
        }
    }
}

/// T63: a control response with 10 active devices, all carrying the longest
/// admitted UTF-8 device names, fits well inside one 64 KiB return channel,
/// and over-long or control-character names are refused at `prepare_confirmation`.
// @internal
#[test]
fn the_control_response_with_ten_devices_and_the_longest_names_fits_one_return_channel() {
    let at = now();
    let master_seed = [0x33u8; 32];
    let make_max_name = |idx: u32| -> String {
        // 63 three-byte UTF-8 chars (189 B) + 1 three-byte suffix = 64 chars, 192 B.
        let suffix = char::from_u32('あ' as u32 + idx).expect("valid char");
        let mut s = "あ".repeat(MAX_DEVICE_NAME_CHARS - 1);
        s.push(suffix);
        assert_eq!(s.chars().count(), MAX_DEVICE_NAME_CHARS);
        assert_eq!(s.len(), MAX_DEVICE_NAME_BYTES);
        s
    };

    let identity = Identity::from_device_link(
        master_seed,
        "Alice".into(),
        DeviceNumber::first_device(),
        make_max_name(0),
        at,
    );
    let signing_key = SigningKeyPair::from_seed(&master_seed);
    let mut registry = DeviceRegistry::new(
        identity.device_info().to_registered(&master_seed),
        &signing_key,
    );
    // Add 8 more active devices (devices 2..=9) with max-length UTF-8 names.
    for i in 1u32..9 {
        let info = DeviceInfo::derive(
            &master_seed,
            DeviceNumber::from_u32(i),
            make_max_name(i),
            at + u64::from(i),
        );
        let dev_seed = [0x10u8.wrapping_add(i as u8); 32];
        let dev_pk = *SigningKeyPair::from_seed(&dev_seed).public_key().as_bytes();
        registry
            .add_device(
                info.to_registered(&master_seed).with_signing_key(dev_pk),
                &signing_key,
            )
            .expect("add device");
    }
    assert_eq!(registry.active_devices().len(), 9);

    let initiator = DeviceLinkInitiator::new(master_seed, &identity, registry, at);
    let qr = DeviceLinkQR::from_data_string(&initiator.qr().to_data_string()).unwrap();
    let mut responder = DeviceLinkResponder::from_qr(qr, make_max_name(9), at).unwrap();
    let encrypted_request = responder.create_request(at).unwrap();
    let (confirmation, request) = initiator.prepare_confirmation(&encrypted_request).unwrap();
    let proof = ProximityProof::manual_confirmation(
        initiator.qr().link_key(),
        &confirmation.confirmation_code,
        at,
    );
    let manifest = LinkSnapshotManifest {
        part_count: MAX_LINK_PARTS as u16,
        snapshot_uncompressed_len: MAX_SNAPSHOT_UNCOMPRESSED_BYTES as u32,
        snapshot_compressed_len: (MAX_LINK_PARTS * 49_000) as u32,
        snapshot_sha256: [0x99; 32],
        picture_count: 2_000,
        channel_key: Zeroizing::new([0x44; 32]),
        initial_pull_code: "a".repeat(64),
        completion_code: "b".repeat(64),
    };
    let (encrypted_control, updated_registry, _) = initiator
        .confirm_link_control(&request, manifest, &proof, at)
        .expect("10 max-name devices fit the broadcast registry cap");

    assert_eq!(updated_registry.active_devices().len(), 10);
    let control_b64 = BASE64.encode(&encrypted_control);
    assert!(
        control_b64.len() <= RELAY_MAX_EXCHANGE_PAYLOAD_BYTES,
        "10-device control response ({} B base64) must fit one 64 KiB return channel",
        control_b64.len()
    );
    let decoded = responder
        .process_control_response(&encrypted_control)
        .expect("responder verifies 10-device control response");
    assert_eq!(decoded.registry().active_devices().len(), 10);

    // Over-long char count, over-long UTF-8 byte count, and control chars are refused.
    for bad_name in [
        "a".repeat(MAX_DEVICE_NAME_CHARS + 1),
        "😀".repeat(MAX_DEVICE_NAME_CHARS), // 64 chars, 256 bytes > 192
        "Tablet\nSpoof".to_string(),
    ] {
        let bad_req = DeviceLinkRequest::new(bad_name, [0x77; 32], at);
        let enc = bad_req.encrypt(initiator.qr().link_key()).unwrap();
        assert!(
            matches!(
                initiator.prepare_confirmation(&enc),
                Err(ExchangeError::InvalidQRFormat)
            ),
            "invalid device name must be refused at prepare_confirmation"
        );
    }
}

/// T66: 2,000 realistic ordinary contacts (including 10% archived, notes, and
/// multiple fields) link on both the relay stand-in and a local socket within
/// the 40-part ceiling (G24).
// @internal
#[test]
fn two_thousand_ordinary_contacts_link_on_both_paths() {
    let at = now();
    let total = 2_000usize;
    let archived_target = 200usize;

    let build_2k_phone = || -> Phone {
        let phone = phone_with(ORDINARY, 0);
        let contacts_store = phone.vauchi.storage().contacts();
        for n in 0..total {
            let mut card = ContactCard::new(&format!("Contact {n:04}"));
            card.add_field(ContactField::new(
                FieldType::Phone,
                "Mobile",
                &format!("+4179{:07}", n),
                at,
            ))
            .expect("phone field");
            if n % 2 == 0 {
                card.add_field(ContactField::new(
                    FieldType::Email,
                    "Email",
                    &format!("user{n}@example.org"),
                    at,
                ))
                .expect("email field");
            }
            let mut pk = [0xA0u8; 32];
            pk[..8].copy_from_slice(&(n as u64).to_be_bytes());
            let mut contact = Contact::from_exchange(pk, card, SymmetricKey::generate(), at);
            if n < archived_target {
                contact.archive(at);
            }
            let id = contact.id().to_string();
            contacts_store.save_contact(&contact).expect("save contact");
            if n % 3 == 0 {
                let note =
                    format!("Met contact {n} in Zurich at the annual cryptography workshop.");
                contacts_store
                    .save_personal_notes(&id, note.as_bytes())
                    .expect("save note");
            }
        }
        drop(contacts_store);
        phone
    };

    let base_phone = build_2k_phone();
    for path in [Path::Relay, Path::Socket] {
        let mut phone = clone_phone(&base_phone);

        let outcome = link(&mut phone, path);
        let part_claims = outcome
            .host_traffic
            .claims
            .iter()
            .filter(|&&len| len == PADDED_PART_B64_LEN)
            .count();
        assert!(
            outcome.agrees() && outcome.adopted == Some(Ok(total)),
            "{path:?}: 2,000 contacts must link completely; {outcome:#?}"
        );
        assert!(
            part_claims > 0 && part_claims <= MAX_LINK_PARTS,
            "{path:?}: expected 1..={MAX_LINK_PARTS} parts for 2,000 contacts, got {part_claims}"
        );
    }
}

struct RateLimitOnceBroker<'a> {
    inner: &'a dyn DeviceLinkBroker,
    offer_limited: AtomicUsize,
    claim_limited: AtomicUsize,
    complete_limited: AtomicUsize,
    total_calls: AtomicUsize,
}

impl<'a> RateLimitOnceBroker<'a> {
    fn new(inner: &'a dyn DeviceLinkBroker) -> Self {
        Self {
            inner,
            offer_limited: AtomicUsize::new(0),
            claim_limited: AtomicUsize::new(0),
            complete_limited: AtomicUsize::new(0),
            total_calls: AtomicUsize::new(0),
        }
    }
}

impl DeviceLinkBroker for RateLimitOnceBroker<'_> {
    fn exchange_offer(&self, payload: &str, expires: Option<u64>) -> Result<String, NetworkError> {
        self.total_calls.fetch_add(1, Ordering::Relaxed);
        if self.offer_limited.fetch_add(1, Ordering::Relaxed) == 0 {
            return Err(NetworkError::RateLimited {
                retry_after_secs: 5,
            });
        }
        self.inner.exchange_offer(payload, expires)
    }

    fn exchange_claim(&self, code: &str, response: &str) -> Result<String, NetworkError> {
        self.total_calls.fetch_add(1, Ordering::Relaxed);
        if self.claim_limited.fetch_add(1, Ordering::Relaxed) == 0 {
            return Err(NetworkError::RateLimited {
                retry_after_secs: 5,
            });
        }
        self.inner.exchange_claim(code, response)
    }

    fn exchange_complete(&self, code: &str) -> Result<Option<String>, NetworkError> {
        self.total_calls.fetch_add(1, Ordering::Relaxed);
        if self.complete_limited.fetch_add(1, Ordering::Relaxed) == 0 {
            return Err(NetworkError::RateLimited {
                retry_after_secs: 5,
            });
        }
        self.inner.exchange_complete(code)
    }
}

/// Both machines honor `NetworkError::RateLimited { retry_after_secs }` by
/// pausing broker calls until `now >= retry_not_before` and then completing.
// @internal
#[test]
fn rate_limited_answers_pause_both_machines_without_failing() {
    let phone = phone_with(ORDINARY, 10);
    let relay = RelayLikeBroker::new();
    let host_broker = RateLimitOnceBroker::new(&relay);
    let joiner_broker = RateLimitOnceBroker::new(&relay);
    let mut clock = now();

    let initiator = phone.vauchi.device_link_initiator().expect("initiator");
    let mut host = DeviceLinkInitiatorMachine::new(
        initiator,
        "alice".to_string(),
        TIMEOUT_SECS,
        Some(phone.persistence.clone()),
        phone.vauchi.auth_session(),
    );

    // First offer hits RateLimited(5): must return None and make zero calls during backoff.
    assert_eq!(
        host.advance(&host_broker, clock, phone.vauchi.auth_session()),
        InitiatorEvent::None
    );
    let calls_after_limit = host_broker.total_calls.load(Ordering::Relaxed);
    for tick in 1..5 {
        assert_eq!(
            host.advance(&host_broker, clock + tick, phone.vauchi.auth_session()),
            InitiatorEvent::None
        );
    }
    assert_eq!(
        host_broker.total_calls.load(Ordering::Relaxed),
        calls_after_limit,
        "host must not call broker while rate-limit backoff is active"
    );
    clock += 5;
    assert!(matches!(
        host.advance(&host_broker, clock, phone.vauchi.auth_session()),
        InitiatorEvent::QrReady { .. }
    ));

    let invitation = host.join_invitation().expect("invitation");
    let mut joiner =
        DeviceLinkResponderMachine::new(invitation, "Tablet".into(), TIMEOUT_SECS).unwrap();

    // Advance both machines with simulated 1-second ticks until both finish.
    let mut confirmation_code = None;
    let mut host_done = None;
    let mut joiner_done = None;
    let mut adopted_contacts = None;
    for _ in 0..200 {
        clock += 1;
        if confirmation_code.is_none() {
            match joiner.advance(&joiner_broker, clock) {
                ResponderEvent::RequestPosted {
                    confirmation_code: code,
                } => confirmation_code = Some(code),
                ResponderEvent::None => {}
                other => panic!("unexpected joiner event: {other:?}"),
            }
        } else if joiner_done.is_none() {
            let ev = joiner.advance(&joiner_broker, clock);
            if !matches!(ev, ResponderEvent::None) {
                if ev == ResponderEvent::ResponseReady {
                    let response = joiner.take_response().expect("response ready");
                    adopted_contacts = Some(adopt(&response));
                    joiner.confirm_adopted(vauchi_core::api::LinkAdoptOutcome::Adopted);
                }
                joiner_done = Some(ev);
            }
        } else if joiner.phase()
            != vauchi_app::orchestrator::device_link_responder_machine::ResponderPhase::Completed
        {
            let _ = joiner.advance(&joiner_broker, clock);
        }
        if host_done.is_none() {
            match host.advance(&host_broker, clock, phone.vauchi.auth_session()) {
                InitiatorEvent::ConfirmationRequired { .. } => {
                    let code = confirmation_code.clone().expect("code posted");
                    let _ =
                        host.confirm_manual(&host_broker, code, clock, phone.vauchi.auth_session());
                }
                InitiatorEvent::None => {}
                other => host_done = Some(other),
            }
        }
        if host_done.is_some() && joiner_done.is_some() {
            break;
        }
    }

    assert!(
        matches!(host_done, Some(InitiatorEvent::Completed { .. })),
        "host must complete after rate limits: {host_done:?}"
    );
    assert_eq!(joiner_done, Some(ResponderEvent::ResponseReady));
    assert_eq!(adopted_contacts, Some(Ok(10)));
}
