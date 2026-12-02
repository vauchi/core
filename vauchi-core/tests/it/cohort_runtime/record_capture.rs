// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The arrange phase of MC-5 (vauchi/private#1485): writer A, who met B and
//! C, writes a cohort tick every minute through card updates, epoch
//! openings and retries of unacknowledged writes, and every record, request
//! and served batch is kept for the scans in `record_secrecy.rs`.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use vauchi_core::Vauchi;
use vauchi_core::card::{ContactField, FieldType};
use vauchi_core::clock::Clock as _;
use vauchi_core::notice::direction::{Receiver, Sender};
use vauchi_core::storage::NoticeStateKind;
use vauchi_protocol::cohort::CHUNK_BYTES;

use crate::common::cohort_relay::cohort_meet;
use crate::common::relay_installs::{Install, Relays, sync};
use crate::common::signed_gateway::NOW;

pub(super) const MINUTES: u64 = 10;
/// Card edits land in three different minutes, so A's updates span
/// three periods.
const EDITS: [u64; 3] = [1, 4, 7];
/// A write answered `unknown` and retried in the same minute.
const RETRIED_IN_ITS_MINUTE: u64 = 2;
/// A write answered `unknown` whose retry comes only in the next minute.
const RETRIED_NEXT_MINUTE: u64 = 5;

/// One `cohort_write` as the gateway decapsulated it.
pub(super) struct Written {
    pub(super) minute: u64,
    pub(super) request: Vec<u8>,
    pub(super) class: String,
    pub(super) slot: u64,
    pub(super) record: Vec<u8>,
}

pub(super) struct Captured {
    /// Every write A sent, in order, retries included.
    pub(super) a_writes: Vec<Written>,
    /// Every record any of the three wrote.
    pub(super) records: Vec<Vec<u8>>,
    /// Every inner request any of the three sent.
    pub(super) requests: Vec<Vec<u8>>,
    /// Every chunk served to a member, as downloaded.
    pub(super) batches: Vec<Vec<u8>>,
    /// Ratchet DH keys of A toward B and C and of B and C toward A, as
    /// sampled after every minute, and the identity and exchange keys.
    pub(super) keys: Vec<(String, Vec<u8>)>,
}

fn device_of(client: &Vauchi) -> String {
    STANDARD.encode(client.identity().unwrap().device_id())
}

/// The DH keys of `client`'s ratchet states toward `peer`, the shared one
/// and the one for the peer's device: its own and the peer's current key.
/// Sampled every minute, so a key replaced during the run is kept too.
fn ratchet_keys(
    (owner, client): (&str, &Vauchi),
    (peer, peer_client): (&str, &Vauchi),
    contact: &str,
) -> Vec<(String, Vec<u8>)> {
    let ratchets = client.storage().ratchets();
    let peer_device = *peer_client.identity().unwrap().device_id();
    let mut found = Vec::new();
    let states = [
        ratchets.load_ratchet_state(contact).unwrap(),
        ratchets
            .load_ratchet_state_for_device(contact, &peer_device)
            .unwrap(),
    ];
    for (state, _) in states.into_iter().flatten() {
        found.push((
            format!("{owner}->{peer} ratchet own"),
            state.our_public_key().to_vec(),
        ));
        if let Some(theirs) = state.serialize().their_dh {
            found.push((format!("{owner}->{peer} ratchet theirs"), theirs.to_vec()));
        }
    }
    found
}

fn identity_keys(name: &str, client: &Vauchi) -> Vec<(String, Vec<u8>)> {
    let identity = client.identity().unwrap();
    let signing = client
        .storage()
        .device()
        .load_or_create_device_signing_key(identity)
        .unwrap()
        .public_key()
        .as_bytes()
        .to_vec();
    vec![
        (
            format!("{name} identity signing"),
            identity.signing_public_key().to_vec(),
        ),
        (
            format!("{name} identity exchange"),
            identity.exchange_public_key().to_vec(),
        ),
        (
            format!("{name} device exchange"),
            identity.device_info().exchange_public_key().to_vec(),
        ),
        (format!("{name} device signing"), signing),
    ]
}

/// Serves every write since `mark` as this minute's batches, one record a
/// device slot as the relay keeps it, and returns the chunks served.
fn serve_minute(relays: &Relays, minute: u64, mark: usize) -> Vec<Vec<u8>> {
    let mut kept = BTreeSet::new();
    let mut served = Vec::new();
    let writes: Vec<serde_json::Value> = relays.outer.ohttp_inner_requests()[mark..]
        .iter()
        .map(|bytes| serde_json::from_slice::<serde_json::Value>(bytes).unwrap())
        .filter(|request| request["action"] == "cohort_write")
        .filter(|request| {
            kept.insert((
                request["device"].to_string(),
                request["class"].to_string(),
                request["slot"].as_u64(),
            ))
        })
        .collect();
    for (class, size) in [("notice", 96), ("content", 576)] {
        let mut chunk = Vec::new();
        for request in writes.iter().filter(|request| request["class"] == class) {
            chunk.extend(
                STANDARD
                    .decode(request["record"].as_str().unwrap())
                    .unwrap(),
            );
        }
        let records = chunk.len() / size;
        assert!(chunk.len() <= CHUNK_BYTES, "one chunk a class and minute");
        chunk.resize(CHUNK_BYTES, 0);
        relays.outer.answer_ohttp_request(
            serde_json::json!({"version":2, "compat_version":vauchi_core::version::APP_COMPAT_VERSION, "action":"cohort_batch", "cohort":1, "tier":"fast", "class":class, "at":minute * 60}),
            serde_json::json!({"status":"ok", "period":minute, "records":records, "chunks":1}),
        );
        relays.outer.answer_ohttp_request(
            serde_json::json!({"version":2, "compat_version":vauchi_core::version::APP_COMPAT_VERSION, "action":"cohort_chunk", "cohort":1, "tier":"fast", "class":class, "period":minute, "index":0}),
            serde_json::json!({"status":"ok", "chunk":STANDARD.encode(&chunk)}),
        );
        served.push(chunk);
    }
    served
}

/// A's tick with its eighth write answered `unknown`, as a relay that
/// cannot say whether it stored it: the sync fails and the plan stays.
fn fail_after_seven(relays: &Relays, a: &mut Vauchi) {
    for _ in 0..7 {
        relays.outer.queue_ohttp_action(
            "cohort_write",
            serde_json::json!({"status":"ok","written":"stored"}),
        );
    }
    relays.outer.queue_ohttp_action(
        "cohort_write",
        serde_json::json!({"status":"ok","written":"unknown"}),
    );
    a.set_next_sync_allowed(Instant::now());
    assert!(a.sync().is_err(), "an unknown write must fail the tick");
}

fn edit(a: &Vauchi, contacts: &[&str], minute: u64) {
    let mut card = a.own_card().unwrap().unwrap();
    let value = format!("a-{minute}@example.invalid");
    match card.fields().first().map(|field| field.id().to_owned()) {
        Some(id) => card
            .update_field_value(&id, &value, NOW + minute * 60)
            .unwrap(),
        None => {
            let field = ContactField::new(FieldType::Email, "Email", &value, NOW);
            let id = field.id().to_owned();
            card.add_field(field).unwrap();
            a.update_own_card(&card).unwrap();
            for contact in contacts {
                a.set_contact_visibility_override(contact, &id, true)
                    .unwrap();
            }
            return;
        }
    }
    a.update_own_card(&card).unwrap();
}

pub(super) fn a_writes_ten_minutes() -> Captured {
    let relays = Relays::start();
    let installs = [Install::new(), Install::new(), Install::new()];
    let mut clients: Vec<Vauchi> = installs
        .iter()
        .zip(["A", "B", "C"])
        .map(|(install, name)| {
            let mut client = install.open(&relays);
            client.create_identity(name).unwrap();
            client
        })
        .collect();
    let ab = cohort_meet(&clients[0], &clients[1], NOW);
    let ac = cohort_meet(&clients[0], &clients[2], NOW);
    let a_device = device_of(&clients[0]);
    let mut keys: Vec<(String, Vec<u8>)> = ["A", "B", "C"]
        .iter()
        .zip(&clients)
        .flat_map(|(name, client)| identity_keys(name, client))
        .collect();
    let mut a_writes = Vec::new();
    let mut batches = Vec::new();
    for minute in 0..MINUTES {
        let period = relays.clock.unix_seconds() / 60;
        if EDITS.contains(&minute) {
            edit(&clients[0], &[&ab.b_at_a, &ac.b_at_a], minute);
        }
        let mark = relays.mark();
        if minute == RETRIED_IN_ITS_MINUTE {
            fail_after_seven(&relays, &mut clients[0]);
            sync(&mut clients[0]);
        } else if minute == RETRIED_NEXT_MINUTE {
            fail_after_seven(&relays, &mut clients[0]);
        } else {
            sync(&mut clients[0]);
        }
        for peer in &mut clients[1..] {
            sync(peer);
        }
        a_writes.extend(writes_of(&relays, mark, &a_device, period));
        batches.extend(serve_minute(&relays, period, mark));
        let [a, b, c] = [&clients[0], &clients[1], &clients[2]];
        keys.extend(ratchet_keys(("A", a), ("B", b), &ab.b_at_a));
        keys.extend(ratchet_keys(("A", a), ("C", c), &ac.b_at_a));
        keys.extend(ratchet_keys(("B", b), ("A", a), &ab.a_at_b));
        keys.extend(ratchet_keys(("C", c), ("A", a), &ac.a_at_b));
        relays.clock.advance(Duration::from_secs(60));
    }
    assert_scenario_ran(&clients, &ab, &ac, &a_writes);
    keys.sort();
    keys.dedup();
    let requests = relays.outer.ohttp_inner_requests();
    let records = requests
        .iter()
        .map(|bytes| serde_json::from_slice::<serde_json::Value>(bytes).unwrap())
        .filter(|request| request["action"] == "cohort_write")
        .map(|request| {
            STANDARD
                .decode(request["record"].as_str().unwrap())
                .unwrap()
        })
        .collect();
    Captured {
        a_writes,
        records,
        requests,
        batches,
        keys,
    }
}

/// The writes `device` sent since `mark`, in the minute `period`.
fn writes_of(relays: &Relays, mark: usize, device: &str, period: u64) -> Vec<Written> {
    relays.outer.ohttp_inner_requests()[mark..]
        .iter()
        .filter_map(|bytes| {
            let request: serde_json::Value = serde_json::from_slice(bytes).unwrap();
            (request["action"] == "cohort_write" && request["device"] == device).then(|| Written {
                minute: period,
                request: bytes.clone(),
                class: request["class"].as_str().unwrap().to_owned(),
                slot: request["slot"].as_u64().unwrap(),
                record: STANDARD
                    .decode(request["record"].as_str().unwrap())
                    .unwrap(),
            })
        })
        .collect()
}

/// The scenario is only evidence if it did what it claims: A opened an
/// epoch toward each peer, both peers hold A's last edit, and A sent at
/// least one same-minute retry.
fn assert_scenario_ran(
    clients: &[Vauchi],
    ab: &crate::common::cohort_relay::Met,
    ac: &crate::common::cohort_relay::Met,
    a_writes: &[Written],
) {
    let last = format!("a-{}@example.invalid", EDITS[2]);
    for (peer, met) in [(&clients[1], ab), (&clients[2], ac)] {
        let a_at_peer = peer.get_contact(&met.a_at_b).unwrap().unwrap();
        assert!(
            a_at_peer
                .card()
                .fields()
                .iter()
                .any(|field| field.value() == last),
            "A's last edit must reach the peer, or the records prove nothing"
        );
        let peer_device = *peer.identity().unwrap().device_id();
        let saved = clients[0]
            .storage()
            .notices()
            .snapshot(&met.b_at_a, NoticeStateKind::Sender, &peer_device)
            .unwrap();
        let sender = Sender::load(saved.state().unwrap(), NOW).unwrap();
        assert!(
            sender.kept_numbers().iter().any(|number| *number > 0),
            "A must have opened an epoch toward the peer: {:?}",
            sender.kept_numbers()
        );
        let a_device = *clients[0].identity().unwrap().device_id();
        let saved = peer
            .storage()
            .notices()
            .snapshot(&met.a_at_b, NoticeStateKind::Receiver, &a_device)
            .unwrap();
        let receiver = Receiver::load(saved.state().unwrap(), NOW).unwrap();
        assert!(
            receiver.current_number() > 0,
            "the peer must have read A's opening from A's records"
        );
    }
    let mut seen = BTreeSet::new();
    assert!(
        a_writes
            .iter()
            .any(|write| !seen.insert((write.minute, write.request.clone()))),
        "the run must contain a same-minute retry"
    );
}
