// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What reading a cohort costs one device (vauchi/private#1489, the pilot's
//! chunk-size spike), measured through Core's own sync against the kit's
//! store, which serves batches and chunks as relay `src/cohort.rs` does.
//!
//! A cohort has `open` devices writing every fast tick: the reader R, one
//! real writer W (its edit checks delivery) and `open - 2` devices whose
//! fast slots the store fills with records nobody can open
//! (`opaque_records`), 40 notices and 2 contents each a tick, as the
//! alpha's slot limits fix them. Nothing writes the background tier
//! (Core writes only fast slots), so its batches are empty. R holds
//! `contacts` cohort contacts: W and peers met at the start that never
//! sync. Byte counts are what the transport receives: the encapsulated
//! OHTTP response bodies (padding and base64 inside; no TLS, no HTTP
//! headers), then the inner JSON, then the decoded chunk bytes.

use std::sync::Arc;
use std::time::{Duration, Instant, UNIX_EPOCH};

use vauchi_core::api::{Vauchi, VauchiConfig, VauchiError, VauchiResult, VauchiSyncOutcome};
use vauchi_core::card::{ContactField, FieldType};
use vauchi_core::clock::{Clock as _, FakeClock};
use vauchi_core::crypto::SymmetricKey;
use vauchi_core::monotonic::FakeMonotonicClock;
use vauchi_core::network::OhttpClient;
use vauchi_core::rng::DeterministicRng;
use vauchi_core::sleeper::FakeSleeper;
use vauchi_core_testkit::cohort_store::{
    CONTENT_BYTES, FAST_SLOTS, NOTICE_BYTES, ReadMeter, opaque_records,
};
use vauchi_protocol::ohttp_key::window_of;

use crate::common::cohort_relay::{Met, cohort_meet};
use crate::common::mock_relay::MockRelay;
use crate::common::signed_gateway::{NOW, SignedGateway};

const HOUR: u64 = 3_600;
const DAY: u64 = 24 * HOUR;
pub(super) const EDIT: &str = "w-0@example.invalid";
/// Fast ticks R reads in the steady-state measurement.
const TICKS: u64 = 10;

pub(super) struct Cohort {
    outer: MockRelay,
    _application: MockRelay,
    clock: Arc<FakeClock>,
    monotonic: Arc<FakeMonotonicClock>,
    pub(super) reader: Vauchi,
    pub(super) writer: Vauchi,
    pub(super) sleeper: Arc<FakeSleeper>,
    met: Met,
    _peers: Vec<Vauchi>,
    reader_config: VauchiConfig,
    _dirs: Vec<tempfile::TempDir>,
}

/// What one sync of one client cost.
pub(super) struct Cost {
    pub(super) outcome: VauchiResult<VauchiSyncOutcome>,
    pub(super) read: ReadMeter,
    pub(super) took: Duration,
}

impl Cost {
    pub(super) fn ok(&self) -> bool {
        matches!(self.outcome, Ok(VauchiSyncOutcome::Ok { .. }))
    }
}

fn minus(after: ReadMeter, before: ReadMeter) -> ReadMeter {
    ReadMeter {
        batch_requests: after.batch_requests - before.batch_requests,
        chunk_requests: after.chunk_requests - before.chunk_requests,
        write_requests: after.write_requests - before.write_requests,
        body_bytes: after.body_bytes - before.body_bytes,
        json_bytes: after.json_bytes - before.json_bytes,
        chunk_bytes: after.chunk_bytes - before.chunk_bytes,
    }
}

fn plus(left: ReadMeter, right: ReadMeter) -> ReadMeter {
    ReadMeter {
        batch_requests: left.batch_requests + right.batch_requests,
        chunk_requests: left.chunk_requests + right.chunk_requests,
        write_requests: left.write_requests + right.write_requests,
        body_bytes: left.body_bytes + right.body_bytes,
        json_bytes: left.json_bytes + right.json_bytes,
        chunk_bytes: left.chunk_bytes + right.chunk_bytes,
    }
}

impl Cohort {
    /// `open` devices write each fast tick; R has `contacts` contacts.
    pub(super) fn new(open: usize, contacts: usize) -> Self {
        Self::met_at(open, contacts, NOW, 0)
    }

    /// Both read at `NOW`; W edits a minute later and syncs.
    pub(super) fn read_then_edited() -> Self {
        let mut cohort = Self::new(2, 1);
        cohort.advance_to(NOW);
        for reader in [false, true] {
            assert!(matches!(
                cohort.sync(reader).outcome,
                Ok(VauchiSyncOutcome::Ok { .. })
            ));
        }
        cohort.advance_to(NOW + 60);
        cohort.edit();
        assert!(matches!(
            cohort.sync(false).outcome,
            Ok(VauchiSyncOutcome::Ok { .. })
        ));
        cohort
    }

    /// W as R holds it.
    pub(super) fn writer_at_reader(&self) -> &str {
        &self.met.a_at_b
    }

    /// [`Self::new`], R and W meeting with `exchanged_at` recorded as the
    /// exchange time, on a relay whose clock runs `behind_secs` behind.
    pub(super) fn met_at(
        open: usize,
        contacts: usize,
        exchanged_at: u64,
        behind_secs: i64,
    ) -> Self {
        let outer = MockRelay::start();
        outer.enable_ohttp_gateway(&SignedGateway::new(0x89), window_of(NOW));
        let application = MockRelay::start();
        let clock = Arc::new(FakeClock::new(UNIX_EPOCH + Duration::from_secs(NOW)));
        outer.serve_cohort_reads_as_the_relay(clock.clone(), behind_secs);
        let others = open.saturating_sub(2);
        outer.fill_cohort_periods(Box::new(move |tier, class, period| {
            let (size, slots) = match class {
                "notice" => (NOTICE_BYTES, FAST_SLOTS[0]),
                _ => (CONTENT_BYTES, FAST_SLOTS[1]),
            };
            if tier != "fast" {
                return Vec::new();
            }
            opaque_records(class, period, size, others * usize::from(slots))
        }));
        let monotonic = Arc::new(FakeMonotonicClock::new());
        let sleeper = Arc::new(FakeSleeper::new());
        let mut dirs = Vec::new();
        let mut configs = Vec::new();
        let mut make = |seed: u64, name: &str, sleeper: Arc<FakeSleeper>| {
            let dir = tempfile::tempdir().unwrap();
            let config = VauchiConfig::with_storage_path(dir.path().join("vauchi.db"))
                .with_storage_key(SymmetricKey::generate())
                .with_relay_url(application.url())
                .with_ohttp_relay_url(outer.url());
            configs.push(config.clone());
            let mut client =
                Vauchi::new_with(config, clock.clone(), DeterministicRng::shared(seed), None)
                    .unwrap()
                    .with_monotonic(monotonic.clone())
                    .with_sleeper(sleeper);
            client.set_ohttp_key_for_testing(OhttpClient::new(outer.ohttp_key_config()).unwrap());
            client.create_identity(name).unwrap();
            dirs.push(dir);
            client
        };
        let reader = make(0x1489_0001, "R", sleeper.clone());
        let writer = make(0x1489_0002, "W", Arc::new(FakeSleeper::new()));
        let met = cohort_meet(&writer, &reader, exchanged_at);
        let peers: Vec<Vauchi> = (1..contacts)
            .map(|index| {
                let peer = make(
                    0x1489_1000 + index as u64,
                    &format!("P{index}"),
                    Arc::new(FakeSleeper::new()),
                );
                cohort_meet(&peer, &reader, NOW);
                peer
            })
            .collect();
        Cohort {
            outer,
            _application: application,
            clock,
            monotonic,
            reader,
            writer,
            sleeper,
            met,
            _peers: peers,
            reader_config: configs.swap_remove(0),
            _dirs: dirs,
        }
    }

    /// R's app restarts: a new instance on the same database.
    pub(super) fn reopen_reader(&mut self) {
        let mut reader = Vauchi::new_with(
            self.reader_config.clone(),
            self.clock.clone(),
            DeterministicRng::shared(0x1489_0003),
            None,
        )
        .unwrap()
        .with_monotonic(self.monotonic.clone())
        .with_sleeper(self.sleeper.clone());
        reader.set_ohttp_key_for_testing(OhttpClient::new(self.outer.ohttp_key_config()).unwrap());
        self.reader = reader;
    }

    pub(super) fn relay(&self) -> &MockRelay {
        &self.outer
    }

    /// R meets a new contact now, one that never syncs.
    pub(super) fn meet_new_contact(&mut self) {
        let dir = tempfile::tempdir().unwrap();
        let config = VauchiConfig::with_storage_path(dir.path().join("vauchi.db"))
            .with_storage_key(SymmetricKey::generate())
            .with_relay_url(self._application.url())
            .with_ohttp_relay_url(self.outer.url());
        let seed = 0x1489_2000 + self._peers.len() as u64;
        let mut peer = Vauchi::new_with(
            config,
            self.clock.clone(),
            DeterministicRng::shared(seed),
            None,
        )
        .unwrap()
        .with_monotonic(self.monotonic.clone())
        .with_sleeper(Arc::new(FakeSleeper::new()));
        peer.set_ohttp_key_for_testing(OhttpClient::new(self.outer.ohttp_key_config()).unwrap());
        peer.create_identity("X").unwrap();
        cohort_meet(&peer, &self.reader, self.clock.unix_seconds());
        self._peers.push(peer);
        self._dirs.push(dir);
    }

    /// W stops showing R the field it added.
    pub(super) fn revoke(&mut self) {
        let card = self.writer.own_card().unwrap().unwrap();
        let id = card.fields()[0].id().to_owned();
        self.writer
            .set_contact_visibility_override(&self.met.b_at_a, &id, false)
            .unwrap();
        self.writer.update_own_card(&card).unwrap();
    }

    pub(super) fn advance_to(&self, at: u64) {
        let step = Duration::from_secs(at - self.clock.unix_seconds());
        self.clock.advance(step);
        self.monotonic.advance(step);
    }

    pub(super) fn sync(&mut self, reader: bool) -> Cost {
        let before = self.outer.cohort_read_meter();
        let started = Instant::now();
        let client = if reader {
            &mut self.reader
        } else {
            &mut self.writer
        };
        let outcome = client.periodic_sync_tick();
        let took = started.elapsed();
        Cost {
            outcome,
            read: minus(self.outer.cohort_read_meter(), before),
            took,
        }
    }

    /// W shows R a new email field.
    pub(super) fn edit(&mut self) {
        let mut card = self.writer.own_card().unwrap().unwrap();
        let field = ContactField::new(FieldType::Email, "Email", EDIT, self.clock.unix_seconds());
        let id = field.id().to_owned();
        card.add_field(field).unwrap();
        self.writer
            .set_contact_visibility_override(&self.met.b_at_a, &id, true)
            .unwrap();
        self.writer.update_own_card(&card).unwrap();
    }

    /// The values of W's card as R holds it.
    pub(super) fn reader_values(&self) -> Vec<String> {
        self.reader
            .get_contact(&self.met.a_at_b)
            .unwrap()
            .unwrap()
            .card()
            .fields()
            .iter()
            .map(|field| field.value().to_owned())
            .collect()
    }

    pub(super) fn reader_holds_the_edit(&self) -> bool {
        self.reader
            .get_contact(&self.met.a_at_b)
            .unwrap()
            .unwrap()
            .card()
            .fields()
            .iter()
            .any(|field| field.value() == EDIT)
    }
}

fn kib(bytes: usize) -> String {
    format!("{:.1}", bytes as f64 / 1024.0)
}

fn mib(bytes: f64) -> String {
    format!("{:.1}", bytes / (1024.0 * 1024.0))
}

fn outcome(cost: &Cost) -> String {
    match &cost.outcome {
        Ok(VauchiSyncOutcome::Ok { .. }) => "ok".into(),
        Ok(other) => format!("{other:?}"),
        Err(VauchiError::InvalidState(message)) => format!("error: {message}"),
        Err(other) => format!("error: {other:?}"),
    }
}

/// Both sync at `NOW`; W edits before the first measured tick; both sync
/// at each of the next [`TICKS`] wall minutes. R's costs, summed, and
/// whether R holds W's edit at the end.
fn steady(open: usize, contacts: usize) -> (String, bool) {
    let mut cohort = Cohort::new(open, contacts);
    cohort.advance_to(NOW);
    cohort.sync(false);
    cohort.sync(true);
    let mut read = ReadMeter::default();
    let mut times = Vec::new();
    for tick in 1..=TICKS {
        cohort.advance_to(NOW + tick * 60);
        if tick == 1 {
            cohort.edit();
        }
        assert!(matches!(
            cohort.sync(false).outcome,
            Ok(VauchiSyncOutcome::Ok { .. })
        ));
        let cost = cohort.sync(true);
        assert_eq!(outcome(&cost), "ok", "open {open}, contacts {contacts}");
        read = plus(read, cost.read);
        times.push(cost.took);
    }
    let ticks = TICKS as f64;
    let per_day = |value: usize| value as f64 / ticks * 1_440.0;
    let mean = times.iter().sum::<Duration>() / u32::try_from(times.len()).unwrap();
    let row = format!(
        "{open} | {contacts} | {} | {} | {} | {:.0} | {:.0} | {} | {} | {} | {mean:.1?} | {:.1?}\n",
        kib(read.body_bytes / TICKS as usize),
        kib(read.json_bytes / TICKS as usize),
        kib(read.chunk_bytes / TICKS as usize),
        (read.batch_requests + read.chunk_requests) as f64 / ticks,
        per_day(read.batch_requests + read.chunk_requests),
        mib(per_day(read.body_bytes)),
        mib(per_day(read.json_bytes)),
        mib(per_day(read.chunk_bytes)),
        times.iter().max().unwrap(),
    );
    (row, cohort.reader_holds_the_edit())
}

/// Both sync at `NOW`; W edits and syncs at `NOW + 60` and stops; R syncs
/// again only `away` after `NOW`, then once more a minute later. The row,
/// and the outcome: whether each sync answered ok, and whether R holds
/// the edit.
fn returning(open: usize, away: u64, label: &str) -> (String, (bool, bool, bool)) {
    let mut cohort = Cohort::new(open, 10);
    cohort.advance_to(NOW);
    cohort.sync(false);
    cohort.sync(true);
    cohort.advance_to(NOW + 60);
    cohort.edit();
    assert!(matches!(
        cohort.sync(false).outcome,
        Ok(VauchiSyncOutcome::Ok { .. })
    ));
    cohort.advance_to(NOW + away);
    let first = cohort.sync(true);
    cohort.advance_to(NOW + away + 60);
    let second = cohort.sync(true);
    let holds = cohort.reader_holds_the_edit();
    let answered = (outcome(&first) == "ok", outcome(&second) == "ok", holds);
    let row = format!(
        "{open} | {label} | {} | {} | {} | {} | {} | {:.1?} | {} | {holds}\n",
        outcome(&first),
        first.read.batch_requests + first.read.chunk_requests,
        mib(first.read.body_bytes as f64),
        mib(first.read.chunk_bytes as f64),
        first.read.chunk_requests,
        first.took,
        outcome(&second),
    );
    (row, answered)
}

/// Prints the rows; whether R held W's edit in each.
fn measure_steady(open: usize) -> Vec<bool> {
    eprintln!(
        "steady state, R syncing each fast tick, fast tier only, measured over 10 ticks, per day = x144: \
         open devices | R's contacts | body KiB/tick | JSON KiB/tick | chunk KiB/tick | \
         read requests/tick | read requests/day | body MiB/day | JSON MiB/day | chunk MiB/day | \
         R sync time mean | max"
    );
    [10, 100]
        .into_iter()
        .map(|contacts| {
            let (row, held) = steady(open, contacts);
            eprint!("{row}");
            held
        })
        .collect()
}

/// Today's outcome after each absence, from 1 hour to 14 days: the first
/// sync answers ok, the second does, R holds the edit.
type Returned = [(&'static str, (bool, bool, bool)); 5];

/// Ok, ok, edit held after an hour; failed, failed, lost after longer.
const READ_AN_HOUR: Returned = [
    ("1 h", (true, true, true)),
    ("9 h", (false, false, false)),
    ("1 day", (false, false, false)),
    ("3 days", (false, false, false)),
    ("14 days", (false, false, false)),
];

/// Prints the rows; returns the outcome of each.
fn measure_returning(open: usize) -> Vec<(&'static str, (bool, bool, bool))> {
    eprintln!(
        "returning, R with 10 contacts away from its last read, one sync and one a minute later: \
         open devices | away | first sync | read requests | body MiB | chunk MiB | chunk requests | \
         time | second sync | R holds the edit W wrote a minute after R left"
    );
    [
        (HOUR, "1 h"),
        (9 * HOUR, "9 h"),
        (DAY, "1 day"),
        (3 * DAY, "3 days"),
        (14 * DAY, "14 days"),
    ]
    .into_iter()
    .map(|(away, label)| {
        let (row, answered) = returning(open, away, label);
        eprint!("{row}");
        (label, answered)
    })
    .collect()
}

// @internal
#[test]
#[ignore = "measurement (vauchi/private#1489): run with --run-ignored only --no-capture"]
fn steady_reading_is_measured_with_4_devices_open() {
    assert_eq!(measure_steady(4), [true, true]);
}

// @internal
#[test]
#[ignore = "measurement (vauchi/private#1489): run with --run-ignored only --no-capture"]
fn steady_reading_is_measured_with_30_devices_open() {
    assert_eq!(measure_steady(30), [true, true]);
}

// @internal
#[test]
#[ignore = "measurement (vauchi/private#1489): run with --run-ignored only --no-capture"]
fn steady_reading_is_measured_with_330_devices_open() {
    assert_eq!(measure_steady(330), [true, true]);
}

// @internal
#[test]
#[ignore = "measurement (vauchi/private#1489): run with --run-ignored only --no-capture"]
fn returning_is_measured_with_4_devices_open() {
    assert_eq!(measure_returning(4), READ_AN_HOUR);
}

// @internal
#[test]
#[ignore = "measurement (vauchi/private#1489): run with --run-ignored only --no-capture"]
fn returning_is_measured_with_30_devices_open() {
    assert_eq!(measure_returning(30), READ_AN_HOUR);
}

// @internal
#[test]
#[ignore = "measurement (vauchi/private#1489): run with --run-ignored only --no-capture"]
fn returning_is_measured_with_330_devices_open() {
    let mut failed = READ_AN_HOUR;
    failed[0].1 = (false, false, false);
    assert_eq!(measure_returning(330), failed);
}
