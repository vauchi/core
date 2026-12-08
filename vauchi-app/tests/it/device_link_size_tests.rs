// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! How much a device link can carry (vauchi/private#1528).
//!
//! The link response holds the owner's whole state as of the link, and both
//! paths cap what one exchange may carry: the relay at
//! `MAX_EXCHANGE_PAYLOAD_BYTES` (`relay/src/exchange_broker.rs:48`), the
//! local socket at `local_wire::MAX_PAYLOAD_BYTES`, which mirrors it. Each
//! test drives the real host and joiner machines, the host with a phone's
//! real storage, and states the behaviour wanted; the ignored ones are red
//! today. The host saves the new device before it sends the response
//! (`device_link_machine.rs`, `finalize`), so a response that cannot be
//! sent leaves a device on the phone that never joined.

#![cfg(feature = "network-http")]

use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use vauchi_app::orchestrator::device_link_machine::{
    DeviceLinkInitiatorMachine, DeviceLinkPersistence, InitiatorEvent,
};
use vauchi_app::orchestrator::device_link_relay::DeviceLinkBroker;
use vauchi_app::orchestrator::device_link_responder_machine::{
    DeviceLinkResponderMachine, ResponderEvent,
};
use vauchi_app::orchestrator::local_client::RemoteRendezvousBroker;
use vauchi_app::orchestrator::local_listener::{ListenerRuntime, LocalRendezvousListener};
use vauchi_app::orchestrator::local_rendezvous::{LocalDeviceLinkBroker, SingleCeremonyRendezvous};
use vauchi_app::orchestrator::local_wire::{
    LocalRequest, LocalResponse, encode_request, encode_response,
};
use vauchi_core::api::{AuthMode, Vauchi, VauchiConfig};
use vauchi_core::contact::Contact;
use vauchi_core::contact_card::{ContactCard, ContactField, FieldType, MAX_AVATAR_SIZE};
use vauchi_core::crypto::SymmetricKey;
use vauchi_core::exchange::DeviceLinkResponse;
use vauchi_core::limits::MAX_PERSONAL_NOTE_CHARS;
use vauchi_core::monotonic::SystemMonotonicClock;
use vauchi_core::network::NetworkError;
use vauchi_core::rng::OsSecureRng;
use vauchi_core::sleeper::SystemSleeper;

use crate::common::device_sync::full_sync_json_of;
use crate::common::relay_like_broker::{RELAY_MAX_EXCHANGE_PAYLOAD_BYTES, RelayLikeBroker};

pub(crate) const TIMEOUT_SECS: u64 = 300;
/// Generous socket timeout for tests asserting successful local-socket ceremonies
/// (not timeout behaviour): loaded CI runners routinely pause loopback threads
/// past 200-500 ms during concurrent Argon2id tests (vauchi/private#1527).
pub(crate) const HOST_ANSWERS_TIMEOUT: Duration = Duration::from_secs(10);
/// No relay runs in these tests; this address refuses any connection.
const NO_RELAY: &str = "http://127.0.0.1:9";
const APP_PIN: &str = "real-pin-2468";
const DURESS_PIN: &str = "135791";

/// What each contact on the phone holds.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Shape {
    pub(crate) fields: usize,
    pub(crate) field_notes: bool,
    pub(crate) personal_note: bool,
    pub(crate) avatar: bool,
}

/// One phone number and a short name, nothing else.
pub(crate) const ORDINARY: Shape = Shape {
    fields: 1,
    field_notes: false,
    personal_note: false,
    avatar: false,
};
/// One field, with the longest field note and personal note the store takes.
const LONGEST_NOTES: Shape = Shape {
    field_notes: true,
    personal_note: true,
    ..ORDINARY
};
/// One field and a picture at its cap.
pub(crate) const AVATAR: Shape = Shape {
    avatar: true,
    ..ORDINARY
};
/// The red team's F1: thirteen fields, the longest note on each.
const THIRTEEN_NOTED_FIELDS: Shape = Shape {
    fields: 13,
    field_notes: true,
    ..ORDINARY
};

#[derive(Clone, Copy, Debug)]
pub(crate) enum Path {
    Relay,
    Socket,
}

/// The calls one machine made on its broker and the bytes they carried:
/// on a socket the request and reply frames as written to the wire, a
/// pending poll included; on the relay and on the host's in-process
/// rendezvous the payload and code strings each call carries, without the
/// HTTP request or anything around them.
#[derive(Debug, Default, Clone)]
pub(crate) struct Traffic {
    pub(crate) requests: usize,
    pub(crate) up: usize,
    pub(crate) down: usize,
    pub(crate) claims: Vec<usize>,
}

/// What one link left on each side.
#[derive(Debug)]
pub(crate) struct Link {
    pub(crate) host: InitiatorEvent,
    pub(crate) joiner: ResponderEvent,
    /// Contacts the tablet holds after adopting, or why adopting failed;
    /// `None` when the joiner never received a response.
    pub(crate) adopted: Option<Result<usize, String>>,
    pub(crate) phone_devices: Vec<String>,
    pub(crate) host_traffic: Traffic,
    pub(crate) joiner_traffic: Traffic,
}

impl Link {
    pub(crate) fn joined(&self) -> bool {
        matches!(self.adopted, Some(Ok(_)))
    }

    /// The link response as the host posted it: base64 of the ciphertext.
    fn posted(&self) -> Option<usize> {
        self.host_traffic.claims.last().copied()
    }

    /// Both sides tell the same story, and the phone lists only a device
    /// that joined.
    pub(crate) fn agrees(&self) -> bool {
        let completed = matches!(self.host, InitiatorEvent::Completed { .. });
        completed == self.joined() && self.phone_devices.len() == 1 + usize::from(self.joined())
    }
}

pub(crate) struct Phone {
    _dir: tempfile::TempDir,
    pub(crate) vauchi: Vauchi,
    pub(crate) persistence: DeviceLinkPersistence,
}

pub(crate) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("after 1970")
        .as_secs()
}

pub(crate) fn open(path: &std::path::Path, key: &SymmetricKey) -> Vauchi {
    Vauchi::new(
        VauchiConfig::with_storage_path(path)
            .with_storage_key(key.clone())
            .with_relay_url(NO_RELAY),
    )
    .expect("engine opens")
}

pub(crate) fn phone_with(shape: Shape, contacts: usize) -> Phone {
    let dir = tempfile::tempdir().expect("temp dir");
    let storage_path = dir.path().join("phone.db");
    let storage_key = SymmetricKey::generate();
    let mut vauchi = open(&storage_path, &storage_key);
    vauchi.create_identity("Alice").expect("identity");
    for n in 0..contacts {
        add_contact(&vauchi, shape, n);
    }
    Phone {
        _dir: dir,
        vauchi,
        persistence: DeviceLinkPersistence {
            storage_path,
            storage_key,
        },
    }
}

pub(crate) fn clone_phone(phone: &Phone) -> Phone {
    let dir = tempfile::tempdir().expect("temp dir");
    let storage_path = dir.path().join("phone.db");
    std::fs::copy(&phone.persistence.storage_path, &storage_path).expect("copy db");
    // SQLite runs in WAL mode: copy sibling -wal/-shm files so recent writes
    // not yet checkpointed into the main file travel with the copy.
    for suffix in ["-wal", "-shm"] {
        let src = std::path::PathBuf::from(format!(
            "{}{suffix}",
            phone.persistence.storage_path.display()
        ));
        if src.exists() {
            let dst = std::path::PathBuf::from(format!("{}{suffix}", storage_path.display()));
            std::fs::copy(&src, &dst).expect("copy sqlite wal/shm");
        }
    }
    let storage_key = phone.persistence.storage_key.clone();
    let vauchi = open(&storage_path, &storage_key);
    Phone {
        _dir: dir,
        vauchi,
        persistence: DeviceLinkPersistence {
            storage_path,
            storage_key,
        },
    }
}

pub(crate) fn add_contact(vauchi: &Vauchi, shape: Shape, n: usize) {
    let at = now();
    let mut card = ContactCard::new(&format!("Contact {n:03}"));
    let mut field_ids = Vec::new();
    for f in 0..shape.fields {
        let label = match f {
            0 => "Mobile".to_string(),
            _ => format!("Phone {f}"),
        };
        let field = ContactField::new(FieldType::Phone, &label, "+41791234567", at);
        field_ids.push(field.id().to_string());
        card.add_field(field).expect("field");
    }
    if shape.avatar {
        card = with_avatar_at_cap(card);
    }
    let mut public_key = [0xC0; 32];
    public_key[..8].copy_from_slice(&(n as u64).to_be_bytes());
    let contact = Contact::from_exchange(public_key, card, SymmetricKey::generate(), at);
    let id = contact.id().to_string();
    vauchi.add_contact(contact).expect("contact");
    let note = longest_note();
    if shape.personal_note {
        vauchi
            .save_personal_notes(&id, note.as_bytes())
            .expect("the store takes the longest personal note");
    }
    for field_id in field_ids.iter().filter(|_| shape.field_notes) {
        vauchi
            .save_contact_field_note(&id, field_id, note.as_bytes())
            .expect("the store takes the longest field note");
    }
}

/// The note that serializes largest: U+0001 is escaped to six JSON bytes
/// (review R-F8), and the store counts characters.
fn longest_note() -> String {
    "\u{1}".repeat(MAX_PERSONAL_NOTE_CHARS)
}

/// A card as it arrives from a contact: the picture is validated, not
/// re-encoded, so it can sit at the cap.
fn with_avatar_at_cap(card: ContactCard) -> ContactCard {
    let mut json = serde_json::to_value(&card).expect("card JSON");
    json["avatar"] = serde_json::json!(avatar_at_cap());
    let card: ContactCard =
        serde_json::from_value(json).expect("a received card takes the picture");
    assert_eq!(card.avatar().map(<[u8]>::len), Some(MAX_AVATAR_SIZE));
    card
}

/// A valid WebP of exactly `MAX_AVATAR_SIZE` bytes. The padding chunk is
/// byte noise rather than zeros: a lossy photo's bytes look like noise,
/// and the card serializes each byte as a decimal number.
fn avatar_at_cap() -> Vec<u8> {
    let mut bytes = vauchi_core::avatar::generate_initials_avatar([90, 140, 200], 32);
    let chunk = MAX_AVATAR_SIZE - bytes.len() - 8;
    bytes.extend_from_slice(b"JUNK");
    bytes.extend_from_slice(&(chunk as u32).to_le_bytes());
    let mut x: u32 = 0x9E37_79B9;
    bytes.extend((0..chunk).map(|_| {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        x.to_le_bytes()[0]
    }));
    let riff = (bytes.len() - 8) as u32;
    bytes[4..8].copy_from_slice(&riff.to_le_bytes());
    bytes
}

/// Passes every call through and counts what crossed.
pub(crate) struct Counted<'a> {
    inner: &'a dyn DeviceLinkBroker,
    /// Count the socket's frames rather than the strings.
    framed: bool,
    traffic: Mutex<Traffic>,
}

impl<'a> Counted<'a> {
    pub(crate) fn new(inner: &'a dyn DeviceLinkBroker) -> Self {
        Self {
            inner,
            framed: false,
            traffic: Mutex::default(),
        }
    }

    /// For a joiner on a socket: each call is one request frame up and one
    /// reply frame down, both written by `local_wire`'s encoders, which
    /// the client and the listener use.
    pub(crate) fn framed(inner: &'a dyn DeviceLinkBroker) -> Self {
        Self {
            framed: true,
            ..Self::new(inner)
        }
    }

    /// Bytes up and down for `request`, answered by `reply` (`None` when
    /// no reply frame arrived), or the strings' lengths when not framed.
    fn crossed(
        &self,
        request: LocalRequest,
        reply: Option<LocalResponse>,
        strings: (usize, usize),
    ) -> (usize, usize) {
        match self.framed {
            true => (
                encode_request(&request).len(),
                reply.map_or(0, |reply| encode_response(&reply).len()),
            ),
            false => strings,
        }
    }

    fn count(&self, up: usize, down: usize) {
        let mut traffic = self.traffic.lock().expect("uncontended");
        traffic.requests += 1;
        traffic.up += up;
        traffic.down += down;
    }

    pub(crate) fn traffic(&self) -> Traffic {
        self.traffic.lock().expect("uncontended").clone()
    }
}

/// The reply frame behind an `Err` from the socket client: a refusal is
/// one `Error` frame (`local_wire`, `refusal`); any other error read no
/// frame this test can rebuild.
fn refusal_frame(error: &NetworkError) -> Option<LocalResponse> {
    match error {
        NetworkError::InvalidMessage(m) if m == "rendezvous refused the request" => {
            Some(LocalResponse::Error {
                error: "refused".into(),
            })
        }
        _ => None,
    }
}

impl DeviceLinkBroker for Counted<'_> {
    fn exchange_offer(&self, payload: &str, expires: Option<u64>) -> Result<String, NetworkError> {
        let answer = self.inner.exchange_offer(payload, expires);
        let (up, down) = self.crossed(
            LocalRequest::ExchangeOffer {
                payload: payload.into(),
            },
            match &answer {
                Ok(code) => Some(LocalResponse::Offered { code: code.clone() }),
                Err(e) => refusal_frame(e),
            },
            (payload.len(), answer.as_ref().map_or(0, String::len)),
        );
        self.count(up, down);
        answer
    }

    fn exchange_claim(&self, code: &str, response: &str) -> Result<String, NetworkError> {
        self.traffic
            .lock()
            .expect("uncontended")
            .claims
            .push(response.len());
        let answer = self.inner.exchange_claim(code, response);
        let (up, down) = self.crossed(
            LocalRequest::ExchangeClaim {
                code: code.into(),
                response: response.into(),
            },
            match &answer {
                Ok(payload) => Some(LocalResponse::Claimed {
                    payload: payload.clone(),
                }),
                Err(e) => refusal_frame(e),
            },
            (
                code.len() + response.len(),
                answer.as_ref().map_or(0, String::len),
            ),
        );
        self.count(up, down);
        answer
    }

    fn exchange_complete(&self, code: &str) -> Result<Option<String>, NetworkError> {
        let answer = self.inner.exchange_complete(code);
        let returned = answer.as_ref().ok().and_then(Option::as_ref);
        let (up, down) = self.crossed(
            LocalRequest::ExchangeComplete { code: code.into() },
            match &answer {
                Ok(response) => Some(LocalResponse::Polled {
                    response: response.clone(),
                }),
                Err(e) => refusal_frame(e),
            },
            (code.len(), returned.map_or(0, String::len)),
        );
        self.count(up, down);
        answer
    }
}

pub(crate) fn host_listener(rendezvous: &Arc<SingleCeremonyRendezvous>) -> LocalRendezvousListener {
    let runtime = ListenerRuntime {
        rng: OsSecureRng::shared(),
        clock: SystemMonotonicClock::shared(),
        sleeper: SystemSleeper::shared(),
    };
    let window = Duration::from_secs(120);
    LocalRendezvousListener::bind(
        Arc::clone(rendezvous),
        runtime,
        window,
        HOST_ANSWERS_TIMEOUT,
    )
    .expect("the host listens")
}

pub(crate) fn link(phone: &mut Phone, path: Path) -> Link {
    link_switching(phone, path, |_| {})
}

/// One whole ceremony; `before_confirm` runs on the phone while the host
/// shows its confirmation code.
fn link_switching(phone: &mut Phone, path: Path, before_confirm: impl FnOnce(&mut Vauchi)) -> Link {
    let at = now();
    let relay = RelayLikeBroker::new();
    let rendezvous = Arc::new(SingleCeremonyRendezvous::new());
    let local = LocalDeviceLinkBroker::new("100001".to_string(), Arc::clone(&rendezvous));
    let listener = matches!(path, Path::Socket).then(|| host_listener(&rendezvous));
    let remote = listener.as_ref().map(|listener| {
        RemoteRendezvousBroker::new(listener.addr(), HOST_ANSWERS_TIMEOUT, HOST_ANSWERS_TIMEOUT)
    });
    let (host_side, joiner_side): (&dyn DeviceLinkBroker, &dyn DeviceLinkBroker) = match &remote {
        Some(remote) => (&local, remote),
        None => (&relay, &relay),
    };
    let host_broker = Counted::new(host_side);
    let joiner_broker = match path {
        Path::Relay => Counted::new(joiner_side),
        Path::Socket => Counted::framed(joiner_side),
    };

    let initiator = phone.vauchi.device_link_initiator().expect("initiator");
    let mut host = DeviceLinkInitiatorMachine::new(
        initiator,
        "alice".to_string(),
        TIMEOUT_SECS,
        Some(phone.persistence.clone()),
        phone.vauchi.auth_session(),
    );
    let offered = host.advance(&host_broker, at, phone.vauchi.auth_session());
    assert!(
        matches!(offered, InitiatorEvent::QrReady { .. }),
        "{offered:?}"
    );
    let invitation = host.join_invitation().expect("invitation");
    let mut joiner = DeviceLinkResponderMachine::new(invitation, "Tablet".into(), TIMEOUT_SECS)
        .expect("the invitation parses");
    let ResponderEvent::RequestPosted { confirmation_code } = joiner.advance(&joiner_broker, at)
    else {
        panic!("the joiner must post its request");
    };
    let asked = host.advance(&host_broker, at, phone.vauchi.auth_session());
    assert!(
        matches!(asked, InitiatorEvent::ConfirmationRequired { .. }),
        "{asked:?}"
    );
    before_confirm(&mut phone.vauchi);
    let _ = host.confirm_manual(
        &host_broker,
        confirmation_code,
        at,
        phone.vauchi.auth_session(),
    );
    let mut host_event = InitiatorEvent::None;
    let mut joiner_event = ResponderEvent::None;
    let mut adopted = None;
    for _ in 0..512 {
        if matches!(host_event, InitiatorEvent::None) {
            host_event = host.advance(&host_broker, at, phone.vauchi.auth_session());
        }
        if matches!(joiner_event, ResponderEvent::None) {
            joiner_event = joiner.advance(&joiner_broker, at);
            if joiner_event == ResponderEvent::ResponseReady {
                if let Some(response) = joiner.take_response() {
                    let res = adopt(&response);
                    if res.is_ok() {
                        joiner.confirm_adopted(vauchi_core::api::LinkAdoptOutcome::Adopted);
                    } else {
                        joiner.report_adopt_failed(false, "adopt_failed".into());
                    }
                    adopted = Some(res);
                }
            }
        } else if joiner_event == ResponderEvent::ResponseReady
            && joiner.phase()
                != vauchi_app::orchestrator::device_link_responder_machine::ResponderPhase::Completed
        {
            let _ = joiner.advance(&joiner_broker, at);
        }
        if !matches!(host_event, InitiatorEvent::None)
            && !matches!(joiner_event, ResponderEvent::None)
        {
            break;
        }
    }
    if joiner_event == ResponderEvent::None {
        joiner_event = joiner.advance(&joiner_broker, at + TIMEOUT_SECS);
    }
    if adopted.is_none() {
        adopted = joiner.take_response().map(|response| adopt(&response));
    }
    Link {
        host: host_event,
        joiner: joiner_event,
        adopted,
        phone_devices: device_names(&phone.vauchi),
        host_traffic: host_broker.traffic(),
        joiner_traffic: joiner_broker.traffic(),
    }
}

pub(crate) fn adopt(response: &DeviceLinkResponse) -> Result<usize, String> {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut tablet = open(&dir.path().join("tablet.db"), &SymmetricKey::generate());
    tablet
        .adopt_device_link_response(response, "Tablet".into())
        .map_err(|e| e.to_string())?;
    let active = tablet.list_contacts().expect("contacts").len();
    let archived = tablet.list_archived_contacts().expect("archived").len();
    Ok(active + archived)
}

pub(crate) fn device_names(vauchi: &Vauchi) -> Vec<String> {
    vauchi
        .list_devices()
        .expect("devices")
        .into_iter()
        .map(|device| device.device_name)
        .collect()
}

// @internal
#[test]
fn a_phone_with_100_contacts_links_a_tablet_over_the_relay() {
    let mut phone = phone_with(ORDINARY, 100);

    let link = link(&mut phone, Path::Relay);

    assert_eq!(
        (&link.adopted, link.phone_devices.len()),
        (&Some(Ok(100)), 2),
        "the tablet must hold all 100 contacts and the phone list it; {link:#?}"
    );
}

// @internal
#[test]
fn a_phone_with_100_contacts_links_a_tablet_over_a_socket() {
    let mut phone = phone_with(ORDINARY, 100);

    let link = link(&mut phone, Path::Socket);

    assert_eq!(
        (&link.adopted, link.phone_devices.len()),
        (&Some(Ok(100)), 2),
        "the tablet must hold all 100 contacts and the phone list it; {link:#?}"
    );
}

// @internal
#[test]
fn a_contact_with_thirteen_noted_fields_links_alike_on_both_sides() {
    let links: Vec<(Path, Link)> = [Path::Relay, Path::Socket]
        .into_iter()
        .map(|path| (path, link(&mut phone_with(THIRTEEN_NOTED_FIELDS, 1), path)))
        .collect();

    assert!(
        links.iter().all(|(_, link)| link.agrees()),
        "host and tablet must agree, and a refused link must leave no device on the phone; \
         {links:#?}"
    );
}

// @internal
#[test]
fn a_phone_holding_a_note_over_the_limit_links_alike_on_both_sides() {
    let mut phone = phone_with(ORDINARY, 1);
    let bob = phone.vauchi.list_contacts().expect("contacts")[0]
        .id()
        .to_string();
    let over = "n".repeat(MAX_PERSONAL_NOTE_CHARS + 1);
    phone
        .vauchi
        .storage()
        .contacts()
        .save_legacy_personal_notes_for_testing(&bob, over.as_bytes())
        .expect("written around the store's check");

    let link = link(&mut phone, Path::Relay);

    assert!(
        link.agrees(),
        "host and tablet must agree, and the phone must list no device that did not join; \
         {link:#?}"
    );
}

// @internal
#[test]
fn entering_duress_while_the_host_waits_for_confirmation_sends_nothing_real() {
    let with_pins = || {
        let mut phone = phone_with(ORDINARY, 1);
        phone.vauchi.setup_app_password(APP_PIN).expect("app PIN");
        phone
            .vauchi
            .setup_duress_pin_with_biometric_unlock(DURESS_PIN)
            .expect("duress PIN");
        assert_eq!(
            phone.vauchi.authenticate(APP_PIN).expect("unlock"),
            AuthMode::Normal
        );
        phone
    };
    let normal = link(&mut with_pins(), Path::Relay);
    assert_eq!(
        normal.adopted,
        Some(Ok(1)),
        "without the switch the link completes"
    );

    let mut phone = with_pins();
    let listed_before = device_names(&phone.vauchi);
    let under_duress = link_switching(&mut phone, Path::Relay, |vauchi| {
        assert_eq!(
            vauchi.authenticate(DURESS_PIN).expect("duress unlock"),
            AuthMode::Duress
        );
    });
    phone.vauchi.authenticate(APP_PIN).expect("unlock");
    let real_profile_lists = device_names(&phone.vauchi);

    assert!(
        !matches!(under_duress.host, InitiatorEvent::Completed { .. })
            && under_duress.adopted.is_none()
            && real_profile_lists == listed_before,
        "after a duress unlock the host must not send the identity it was built with, \
         nor list on the real profile a device that did not join; the real profile lists \
         {real_profile_lists:?}, before the link {listed_before:?}; {under_duress:#?}"
    );
}

/// Measured, not extrapolated: the response as posted for each phone, and
/// the largest phone that links on each path. Run with
/// `--run-ignored only --no-capture` to read the table.
// @internal
#[test]
#[ignore = "private#1528: measurement; prints the link-size table"]
fn link_size_table() {
    println!(
        "shape | contacts | snapshot JSON | compact deflated | parts | posted base64 | relay | socket"
    );
    let rows: [(&str, Shape, &[usize]); 4] = [
        ("ordinary", ORDINARY, &[10, 50, 70, 100, 500]),
        ("longest notes", LONGEST_NOTES, &[1, 3, 5]),
        ("avatar at cap", AVATAR, &[1]),
        ("13 noted fields", THIRTEEN_NOTED_FIELDS, &[1]),
    ];
    for (name, shape, counts) in rows {
        for &n in counts {
            let mut phone = phone_with(shape, n);
            let snapshot_json = full_sync_json_of(&phone.vauchi);
            let payload =
                vauchi_core::sync::DeviceSyncPayload::from_json(&snapshot_json).expect("payload");
            let prepared =
                vauchi_core::exchange::PreparedSnapshotParts::from_payload(&payload, "M0".into());
            let (deflated, parts) = match &prepared {
                Ok(p) => (
                    format!("{}", p.manifest().snapshot_compressed_len),
                    format!("{}", p.part_count()),
                ),
                Err(_) => ("over_cap".to_string(), ">40".to_string()),
            };
            let relay = link(&mut phone, Path::Relay);
            let socket = link(&mut phone_with(shape, n), Path::Socket);
            println!(
                "{name} | {n} | {} | {deflated} | {parts} | {:?} | {} | {}",
                snapshot_json.len(),
                relay.posted(),
                outcome(&relay),
                outcome(&socket)
            );
        }
    }

    println!("shape | path | largest N that links | posted at N | posted at N+1");
    for (name, shape, fails_at) in [("avatar at cap", AVATAR, 260)] {
        for path in [Path::Relay, Path::Socket] {
            let largest = largest_that_links(shape, path, fails_at);
            let at = link(&mut phone_with(shape, largest), path);
            let over = link(&mut phone_with(shape, largest + 1), path);
            println!(
                "{name} | {path:?} | {largest} | {:?} | {:?}",
                at.posted(),
                over.posted()
            );
            assert!(
                at.joined()
                    && !over.joined()
                    && at.posted() <= Some(RELAY_MAX_EXCHANGE_PAYLOAD_BYTES),
                "the boundary must sit at the 40-part ceiling; {at:#?} {over:#?}"
            );
        }
    }

    let baseline = link(&mut phone_with(ORDINARY, 10), Path::Relay);
    println!(
        "traffic for 10 ordinary contacts over the relay, the payload and code strings \
         without the HTTP around them: host {:?}, joiner {:?}",
        baseline.host_traffic, baseline.joiner_traffic
    );
    let baseline = link(&mut phone_with(ORDINARY, 10), Path::Socket);
    println!(
        "traffic for 10 ordinary contacts over a socket: host, in process with no wire, \
         the strings {:?}; joiner, the frames on the wire {:?}",
        baseline.host_traffic, baseline.joiner_traffic
    );
}

fn outcome(link: &Link) -> String {
    format!(
        "host {:?}, joiner {:?}, tablet {:?}, phone lists {}",
        link.host,
        link.joiner,
        link.adopted,
        link.phone_devices.len()
    )
}

/// Bisects between a count that links (none) and one that does not.
fn largest_that_links(shape: Shape, path: Path, fails_at: usize) -> usize {
    let links = |n: usize| link(&mut phone_with(shape, n), path).adopted == Some(Ok(n));
    assert!(
        !links(fails_at),
        "{fails_at} contacts were expected not to link"
    );
    let (mut good, mut bad) = (0, fails_at);
    while bad - good > 1 {
        let mid = (good + bad) / 2;
        match links(mid) {
            true => good = mid,
            false => bad = mid,
        }
    }
    good
}
