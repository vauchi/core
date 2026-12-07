// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What reading a cohort costs one device (vauchi/private#1489, the pilot's
//! chunk-size spike), measured through Core's own sync against the kit's
//! store, which serves batches and chunks as relay `src/cohort.rs` does.
//!
//! The reader R and one real writer W (its edits check delivery) are two
//! of the cohort's devices; the store fills each fast period with the
//! slots of the other devices open in it, 40 notices and 2 contents each,
//! records nobody can open (`opaque_records`). Nothing writes the
//! background tier (Core writes only fast slots), so its batches are
//! empty. Byte counts are what the transport receives: the encapsulated
//! OHTTP response bodies (padding and base64 inside; no TLS, no HTTP
//! headers), then the inner JSON, then the decoded chunk bytes.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, UNIX_EPOCH};

use vauchi_core::api::{Vauchi, VauchiConfig, VauchiError, VauchiResult, VauchiSyncOutcome};
use vauchi_core::card::{ContactField, FieldType};
use vauchi_core::clock::{Clock as _, FakeClock};
use vauchi_core::crypto::SymmetricKey;
use vauchi_core::monotonic::FakeMonotonicClock;
use vauchi_core::network::OhttpClient;
use vauchi_core::notice::direction::{Receiver, Sender};
use vauchi_core::rng::DeterministicRng;
use vauchi_core::sleeper::FakeSleeper;
use vauchi_core::storage::{NoticeStateKind, SecureStorage};
use vauchi_core_testkit::cohort_store::{
    CHUNK_BYTES, CONTENT_BYTES, FAST_SLOTS, NOTICE_BYTES, ReadMeter, opaque_records, testers_open,
};
use vauchi_core_testkit::keychain::Keychain;
use vauchi_core_testkit::scenarios::duress_mode::worker::{
    link_tablet, link_tablet_with_the_phone_s_state,
};
use vauchi_protocol::ohttp_key::window_of;

use crate::common::cohort_relay::{Met, cohort_meet};
use crate::common::mock_relay::MockRelay;
use crate::common::request_limit::TestRequestLimit as _;
use crate::common::signed_gateway::{NOW, SignedGateway};

const HOUR: u64 = 3_600;
const DAY: u64 = 24 * HOUR;
pub(super) const EDIT: &str = "w-0@example.invalid";
/// Fast ticks R reads in the steady-state measurement.
const TICKS: u64 = 10;
/// The most chunks one sync downloads: 4 MiB (maintainer, 2026-12-03,
/// vauchi/private#1489: read everything since the cursor in bounded
/// steps). Every period looked at costs at least one.
pub(super) const STEP_CHUNKS: usize = 65;
/// Batch requests one step may cost: two classes a period, every period
/// costing at least one chunk of the budget, plus the newest period
/// refused "not yet" and a background period.
pub(super) const STEP_BATCH_REQUESTS: usize = 2 * (STEP_CHUNKS + 2);
/// The alpha's testers (vauchi/private#1489).
const TESTERS: usize = 48;

/// A chunk served: tier, class, period and index.
pub(super) type Served = (String, String, u64, u64);
/// How many devices other than R and W write in a fast period.
type Occupancy = Box<dyn Fn(u64) -> usize + Send>;

pub(super) struct Cohort {
    outer: MockRelay,
    application: MockRelay,
    clock: Arc<FakeClock>,
    monotonic: Arc<FakeMonotonicClock>,
    pub(super) reader: Vauchi,
    pub(super) writer: Vauchi,
    pub(super) sleeper: Arc<FakeSleeper>,
    met: Met,
    peers: Vec<Vauchi>,
    reader_config: VauchiConfig,
    reader_dir: PathBuf,
    shown: Vec<(String, String)>,
    dirs: Vec<tempfile::TempDir>,
    /// R's and W's secure storage when guarded, kept apart from the files.
    keychains: Option<[Arc<Keychain>; 2]>,
    /// R2, a second reader W has met, shown what R is shown, so that it
    /// shares R's group (vauchi/private#1489, heal on return).
    second: Option<(Vauchi, Met)>,
}

/// What one sync of one client cost.
pub(super) struct Cost {
    pub(super) outcome: VauchiResult<VauchiSyncOutcome>,
    pub(super) read: ReadMeter,
    pub(super) chunks: Vec<Served>,
    pub(super) batches: Vec<(String, String, u64)>,
    pub(super) took: Duration,
}

impl Cost {
    pub(super) fn ok(&self) -> bool {
        matches!(self.outcome, Ok(VauchiSyncOutcome::Ok { .. }))
    }

    /// Where this sync broke the step bound, if it did.
    pub(super) fn over_the_bound(&self) -> Option<String> {
        (self.read.chunk_requests > STEP_CHUNKS
            || self.read.chunk_bytes > STEP_CHUNKS * CHUNK_BYTES
            || self.read.batch_requests > STEP_BATCH_REQUESTS)
            .then(|| format!("{:?}", self.read))
    }

    /// The sync asked for the fast period that ended last at `at`.
    pub(super) fn reached(&self, at: u64) -> bool {
        self.batches
            .iter()
            .any(|(tier, _, period)| tier == "fast" && *period + 1 == at / 60)
    }
}

/// A catch-up: R syncing as the app does, at Core's deadline and at least
/// a second apart, until a sync reads the newest fast period.
pub(super) struct CatchUp {
    pub(super) syncs: usize,
    pub(super) read: ReadMeter,
    pub(super) chunks: Vec<Served>,
    pub(super) wrong: Vec<String>,
    pub(super) took: Duration,
    pub(super) seconds: u64,
}

fn minus(after: ReadMeter, before: ReadMeter) -> ReadMeter {
    ReadMeter {
        batch_requests: after.batch_requests - before.batch_requests,
        chunk_requests: after.chunk_requests - before.chunk_requests,
        write_requests: after.write_requests - before.write_requests,
        body_bytes: after.body_bytes - before.body_bytes,
        json_bytes: after.json_bytes - before.json_bytes,
        chunk_bytes: after.chunk_bytes - before.chunk_bytes,
        expired_answers: after.expired_answers - before.expired_answers,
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
        expired_answers: left.expired_answers + right.expired_answers,
    }
}

/// The chunks in `chunks` served more than once.
pub(super) fn read_twice(chunks: &[Served]) -> Vec<Served> {
    let mut seen = BTreeSet::new();
    chunks
        .iter()
        .filter(|chunk| !seen.insert((*chunk).clone()))
        .cloned()
        .collect()
}

/// A client on its own database, with an identity unless `name` is empty:
/// the outer and the application relay, the wall and the monotonic clock,
/// where its directory is kept, and its seed and name.
fn client(
    (outer, application): (&MockRelay, &MockRelay),
    (clock, monotonic): (&Arc<FakeClock>, &Arc<FakeMonotonicClock>),
    dirs: &mut Vec<tempfile::TempDir>,
    (seed, name): (u64, &str),
    (sleeper, keychain): (Arc<FakeSleeper>, Option<&Arc<Keychain>>),
) -> (Vauchi, VauchiConfig) {
    let dir = tempfile::tempdir().unwrap();
    let config = VauchiConfig::with_storage_path(dir.path().join("vauchi.db"))
        .with_storage_key(SymmetricKey::generate())
        .with_relay_url(application.url())
        .with_ohttp_relay_url(outer.url())
        .with_test_request_limit();
    let mut client = Vauchi::new_with(
        config.clone(),
        clock.clone(),
        DeterministicRng::shared(seed),
        keychain.map(|keychain| keychain.clone() as Arc<dyn SecureStorage>),
    )
    .unwrap()
    .with_monotonic(monotonic.clone())
    .with_sleeper(sleeper);
    client.set_ohttp_key_for_testing(OhttpClient::new(outer.ohttp_key_config()).unwrap());
    if !name.is_empty() {
        client.create_identity(name).unwrap();
    }
    dirs.push(dir);
    (client, config)
}

fn copy_files(from: &std::path::Path, to: &std::path::Path) {
    for entry in std::fs::read_dir(to).unwrap() {
        std::fs::remove_file(entry.unwrap().path()).unwrap();
    }
    for entry in std::fs::read_dir(from).unwrap() {
        let path = entry.unwrap().path();
        std::fs::copy(&path, to.join(path.file_name().unwrap())).unwrap();
    }
}

impl Cohort {
    /// `open` devices write each fast tick; R has `contacts` contacts.
    pub(super) fn new(open: usize, contacts: usize) -> Self {
        Self::met_at(open, contacts, NOW, 0)
    }

    /// [`Self::new`] with one linked sibling device on R's identity
    /// (`vauchi/private#1486` slice 4b).
    pub(super) fn with_linked_sibling(mut self) -> Self {
        let (mut sibling, _) = client(
            (&self.outer, &self.application),
            (&self.clock, &self.monotonic),
            &mut self.dirs,
            (0x1486_0001, ""),
            (Arc::new(FakeSleeper::new()), None),
        );
        link_tablet(&self.reader, &mut sibling);
        self.peers.push(sibling);
        self
    }

    /// [`Self::with_linked_sibling`] carrying R's contacts in the link snapshot
    /// so passed-on cards from W apply at the sibling (slice 5b).
    pub(super) fn with_linked_sibling_state(mut self) -> Self {
        let (mut sibling, _) = client(
            (&self.outer, &self.application),
            (&self.clock, &self.monotonic),
            &mut self.dirs,
            (0x1486_0001, ""),
            (Arc::new(FakeSleeper::new()), None),
        );
        link_tablet_with_the_phone_s_state(&self.reader, &mut sibling);
        self.peers.push(sibling);
        self
    }

    /// [`Self::new`] with R and W each guarded by a keychain, as an install
    /// with secure storage is (vauchi/private#1492).
    pub(super) fn guarded(open: usize, contacts: usize) -> Self {
        let others = open.saturating_sub(2);
        Self::with_occupancy(
            Box::new(move |_| others),
            contacts,
            NOW,
            (
                0,
                Some([Arc::new(Keychain::new()), Arc::new(Keychain::new())]),
            ),
        )
    }

    /// R's (`reader`) or W's keychain, when guarded.
    pub(super) fn keychain(&self, reader: bool) -> Option<&Arc<Keychain>> {
        self.keychains
            .as_ref()
            .map(|[r, w]| if reader { r } else { w })
    }

    /// Both read at `NOW`; W edits a minute later and syncs.
    pub(super) fn read_then_edited() -> Self {
        let mut cohort = Self::new(2, 1);
        cohort.advance_to(NOW);
        assert!(cohort.sync(false).ok());
        assert!(cohort.sync(true).ok());
        cohort.advance_to(NOW + 60);
        cohort.edit();
        assert!(cohort.sync(false).ok());
        cohort
    }

    /// W as R holds it.
    pub(super) fn writer_at_reader(&self) -> &str {
        &self.met.a_at_b
    }

    /// R as W holds it.
    pub(super) fn reader_at_writer(&self) -> &str {
        &self.met.b_at_a
    }

    /// [`Self::new`], R and W meeting with `exchanged_at` recorded as the
    /// exchange time, on a relay whose clock runs `behind_secs` behind the
    /// clients' (negative: ahead).
    pub(super) fn met_at(
        open: usize,
        contacts: usize,
        exchanged_at: u64,
        behind_secs: i64,
    ) -> Self {
        let others = open.saturating_sub(2);
        Self::with_occupancy(
            Box::new(move |_| others),
            contacts,
            exchanged_at,
            (behind_secs, None),
        )
    }

    /// The tester profile: [`TESTERS`] devices, R and W among them.
    pub(super) fn testers(contacts: usize) -> Self {
        Self::with_occupancy(
            Box::new(|period| testers_open(TESTERS - 2, period)),
            contacts,
            NOW,
            (0, None),
        )
    }

    fn with_occupancy(
        occupancy: Occupancy,
        contacts: usize,
        exchanged_at: u64,
        (behind_secs, keychains): (i64, Option<[Arc<Keychain>; 2]>),
    ) -> Self {
        let outer = MockRelay::start();
        outer.enable_ohttp_gateway(&SignedGateway::new(0x89), window_of(NOW));
        let application = MockRelay::start();
        let clock = Arc::new(FakeClock::new(UNIX_EPOCH + Duration::from_secs(NOW)));
        outer.serve_cohort_reads_as_the_relay(clock.clone(), behind_secs);
        outer.fill_cohort_periods(Box::new(move |tier, class, period| {
            let (size, slots) = match class {
                "notice" => (NOTICE_BYTES, FAST_SLOTS[0]),
                _ => (CONTENT_BYTES, FAST_SLOTS[1]),
            };
            if tier != "fast" {
                return Vec::new();
            }
            opaque_records(class, period, size, occupancy(period) * usize::from(slots))
        }));
        let monotonic = Arc::new(FakeMonotonicClock::new());
        let sleeper = Arc::new(FakeSleeper::new());
        let mut dirs = Vec::new();
        let relays = (&outer, &application);
        let clocks = (&clock, &monotonic);
        let (reader, reader_config) = client(
            relays,
            clocks,
            &mut dirs,
            (0x1489_0001, "R"),
            (
                sleeper.clone(),
                keychains.as_ref().map(|[reader, _]| reader),
            ),
        );
        let reader_dir = dirs[0].path().to_path_buf();
        let (writer, _) = client(
            relays,
            clocks,
            &mut dirs,
            (0x1489_0002, "W"),
            (
                Arc::new(FakeSleeper::new()),
                keychains.as_ref().map(|[_, writer]| writer),
            ),
        );
        let met = cohort_meet(&writer, &reader, exchanged_at);
        let peers = (1..contacts)
            .map(|index| {
                let name = format!("P{index}");
                let (peer, _) = client(
                    relays,
                    clocks,
                    &mut dirs,
                    (0x1489_1000 + index as u64, &name),
                    (Arc::new(FakeSleeper::new()), None),
                );
                cohort_meet(&peer, &reader, NOW);
                peer
            })
            .collect();
        Cohort {
            outer,
            application,
            clock,
            monotonic,
            reader,
            writer,
            sleeper,
            met,
            peers,
            reader_config,
            reader_dir,
            shown: Vec::new(),
            dirs,
            keychains,
            second: None,
        }
    }

    pub(super) fn now(&self) -> u64 {
        self.clock.unix_seconds()
    }

    pub(super) fn advance_to(&self, at: u64) {
        let step = Duration::from_secs(at - self.clock.unix_seconds());
        self.clock.advance(step);
        self.monotonic.advance(step);
    }

    pub(super) fn sync(&mut self, reader: bool) -> Cost {
        let before = self.outer.cohort_read_meter();
        let served = self.outer.cohort_chunks_served().len();
        let asked = self.outer.cohort_batches_asked().len();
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
            chunks: self.outer.cohort_chunks_served()[served..].to_vec(),
            batches: self.outer.cohort_batches_asked()[asked..].to_vec(),
            took,
        }
    }

    /// R syncs from `from` as the app would until it has read the newest
    /// fast period, at most `syncs` times.
    pub(super) fn catch_up(&mut self, from: u64, syncs: usize) -> CatchUp {
        self.settle(true, from, syncs)
    }

    /// R (`reader`) or W syncs from `from` as the app would until it has
    /// read the newest fast period, at most `syncs` times.
    pub(super) fn settle(&mut self, reader: bool, from: u64, syncs: usize) -> CatchUp {
        let mut at = from;
        let mut done = CatchUp {
            syncs: 0,
            read: ReadMeter::default(),
            chunks: Vec::new(),
            wrong: Vec::new(),
            took: Duration::ZERO,
            seconds: 0,
        };
        while done.syncs < syncs {
            self.advance_to(at);
            let cost = self.sync(reader);
            done.syncs += 1;
            done.read = plus(done.read, cost.read);
            done.chunks.extend(cost.chunks.iter().cloned());
            done.took += cost.took;
            if let Some(over) = cost.over_the_bound() {
                done.wrong
                    .push(format!("sync {}: over the step bound: {over}", done.syncs));
            }
            match &cost.outcome {
                Ok(VauchiSyncOutcome::Ok { .. }) if cost.reached(at) => {
                    done.seconds = at - from;
                    return done;
                }
                Ok(VauchiSyncOutcome::Ok { .. } | VauchiSyncOutcome::TooSoon { .. }) => {}
                other => done.wrong.push(format!("sync {}: {other:?}", done.syncs)),
            }
            let client = if reader { &self.reader } else { &self.writer };
            let due = client.time_until_sync_due().unwrap_or_default();
            at += due.as_secs().max(1);
        }
        done.wrong
            .push(format!("not caught up after {syncs} syncs"));
        done
    }

    /// The path of R's database.
    pub(super) fn reader_db(&self) -> &std::path::Path {
        &self.reader_config.storage_path
    }

    /// R's app restarts: a new instance on the same database.
    pub(super) fn reopen_reader(&mut self) {
        let mut reader = Vauchi::new_with(
            self.reader_config.clone(),
            self.clock.clone(),
            DeterministicRng::shared(0x1489_0003),
            self.keychain(true)
                .map(|keychain| keychain.clone() as Arc<dyn SecureStorage>),
        )
        .unwrap()
        .with_monotonic(self.monotonic.clone())
        .with_sleeper(self.sleeper.clone());
        reader.set_ohttp_key_for_testing(OhttpClient::new(self.outer.ohttp_key_config()).unwrap());
        self.reader = reader;
    }

    /// R's database as it is now, with R closed while it is copied.
    pub(super) fn crash_point(&mut self) -> tempfile::TempDir {
        let saved = tempfile::tempdir().unwrap();
        self.close_reader();
        copy_files(&self.reader_dir.clone(), saved.path());
        self.reopen_reader();
        saved
    }

    /// R killed and its database back at `point`: whatever R saved since
    /// is lost. A guarded R keeps its keychain as it is now.
    pub(super) fn crash_back_to(&mut self, point: &tempfile::TempDir) {
        self.close_reader();
        copy_files(point.path(), &self.reader_dir.clone());
        self.reopen_reader();
    }

    fn close_reader(&mut self) {
        let (placeholder, _) = client(
            (&self.outer, &self.application),
            (&self.clock, &self.monotonic),
            &mut self.dirs,
            (0x1489_0004, ""),
            (Arc::new(FakeSleeper::new()), None),
        );
        drop(std::mem::replace(&mut self.reader, placeholder));
    }

    pub(super) fn relay(&self) -> &MockRelay {
        &self.outer
    }

    /// R meets a new contact now, one that never syncs.
    pub(super) fn meet_new_contact(&mut self) {
        let seed = 0x1489_2000 + self.peers.len() as u64;
        let (peer, _) = client(
            (&self.outer, &self.application),
            (&self.clock, &self.monotonic),
            &mut self.dirs,
            (seed, "X"),
            (Arc::new(FakeSleeper::new()), None),
        );
        cohort_meet(&peer, &self.reader, self.now());
        self.peers.push(peer);
    }

    /// W shows R a new email field holding `value`.
    pub(super) fn show(&mut self, value: &str) {
        let mut card = self.writer.own_card().unwrap().unwrap();
        let field = ContactField::new(FieldType::Email, "Email", value, self.now());
        let id = field.id().to_owned();
        card.add_field(field).unwrap();
        self.writer
            .set_contact_visibility_override(&self.met.b_at_a, &id, true)
            .unwrap();
        if let Some((_, met)) = &self.second {
            self.writer
                .set_contact_visibility_override(&met.b_at_a, &id, true)
                .unwrap();
        }
        self.writer.update_own_card(&card).unwrap();
        self.shown.push((value.to_owned(), id));
    }

    /// W meets R2 now: a second reader, shown from then on what R is shown.
    pub(super) fn meet_second_reader(&mut self) {
        let (second, _) = client(
            (&self.outer, &self.application),
            (&self.clock, &self.monotonic),
            &mut self.dirs,
            (0x1489_3001, "R2"),
            (Arc::new(FakeSleeper::new()), None),
        );
        let met = cohort_meet(&self.writer, &second, self.now());
        self.second = Some((second, met));
    }

    /// Runs `f` with R2 in R's place, so every reader helper serves R2.
    pub(super) fn with_second<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> T {
        let (mut second, mut met) = self.second.take().expect("R2 was met");
        std::mem::swap(&mut self.reader, &mut second);
        std::mem::swap(&mut self.met, &mut met);
        let value = f(self);
        std::mem::swap(&mut self.reader, &mut second);
        std::mem::swap(&mut self.met, &mut met);
        self.second = Some((second, met));
        value
    }

    /// W stops showing R the field holding `value`.
    pub(super) fn hide(&mut self, value: &str) {
        let (_, id) = self
            .shown
            .iter()
            .find(|(shown, _)| shown == value)
            .unwrap()
            .clone();
        self.writer
            .set_contact_visibility_override(&self.met.b_at_a, &id, false)
            .unwrap();
        let card = self.writer.own_card().unwrap().unwrap();
        self.writer.update_own_card(&card).unwrap();
    }

    pub(super) fn edit(&mut self) {
        self.show(EDIT);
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
        self.reader_values().iter().any(|value| value == EDIT)
    }

    /// W changes the value of the field it shows R holding `from` to `to`.
    pub(super) fn change(&mut self, from: &str, to: &str) {
        let shown = self
            .shown
            .iter_mut()
            .find(|(shown, _)| shown == from)
            .unwrap();
        let mut card = self.writer.own_card().unwrap().unwrap();
        card.update_field_value(&shown.1, to, self.clock.unix_seconds())
            .unwrap();
        shown.0 = to.to_owned();
        self.writer.update_own_card(&card).unwrap();
    }

    /// R's receiver of W's notices, as R would load it now.
    pub(super) fn reader_receiver(&self) -> Receiver {
        let device = *self.writer.identity().unwrap().device_id();
        let saved = self
            .reader
            .storage()
            .notices()
            .snapshot(&self.met.a_at_b, NoticeStateKind::Receiver, &device)
            .unwrap();
        Receiver::load(saved.state().unwrap(), self.now()).unwrap()
    }

    /// W's sender of notices to R, as W would load it now.
    pub(super) fn writer_sender(&self) -> Sender {
        let device = *self.reader.identity().unwrap().device_id();
        let saved = self
            .writer
            .storage()
            .notices()
            .snapshot(&self.met.b_at_a, NoticeStateKind::Sender, &device)
            .unwrap();
        Sender::load(saved.state().unwrap(), self.now()).unwrap()
    }

    /// Every record each device wrote, in order: its device key and the
    /// record's bytes.
    pub(super) fn written(&self) -> Vec<(String, Vec<u8>)> {
        use base64::{Engine as _, engine::general_purpose::STANDARD};
        self.outer
            .ohttp_inner_requests()
            .iter()
            .map(|bytes| serde_json::from_slice::<serde_json::Value>(bytes).unwrap())
            .filter(|request| request["action"] == "cohort_write")
            .map(|request| {
                (
                    request["device"].as_str().unwrap().to_owned(),
                    STANDARD
                        .decode(request["record"].as_str().unwrap())
                        .unwrap(),
                )
            })
            .collect()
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
/// at each of the next [`TICKS`] wall minutes. The row, and what went
/// wrong: R missing the edit, a fast period R did not read, a chunk R read
/// twice.
fn steady(open: usize, contacts: usize) -> (String, Vec<String>) {
    steady_on(Cohort::new(open, contacts), &format!("{open} | {contacts}"))
}

fn steady_on(mut cohort: Cohort, label: &str) -> (String, Vec<String>) {
    cohort.advance_to(NOW);
    cohort.sync(false);
    let mut chunks = cohort.sync(true).chunks;
    let mut read = ReadMeter::default();
    let mut times = Vec::new();
    for tick in 1..=TICKS {
        cohort.advance_to(NOW + tick * 60);
        if tick == 1 {
            cohort.edit();
        }
        assert!(cohort.sync(false).ok());
        let cost = cohort.sync(true);
        assert_eq!(outcome(&cost), "ok", "{label}");
        read = plus(read, cost.read);
        chunks.extend(cost.chunks.iter().cloned());
        times.push(cost.took);
    }
    let mut wrong = Vec::new();
    if !cohort.reader_holds_the_edit() {
        wrong.push("R misses W's edit".to_owned());
    }
    let notice_periods: BTreeSet<u64> = chunks
        .iter()
        .filter(|(tier, class, _, _)| tier == "fast" && class == "notice")
        .map(|(_, _, period, _)| *period)
        .collect();
    for period in NOW / 60 - 1..NOW / 60 + TICKS {
        if !notice_periods.contains(&period) {
            wrong.push(format!("fast period {period} not read"));
        }
    }
    for chunk in read_twice(&chunks) {
        wrong.push(format!("{chunk:?} read twice"));
    }
    let ticks = TICKS as f64;
    let per_day = |value: usize| value as f64 / ticks * 1_440.0;
    let mean = times.iter().sum::<Duration>() / u32::try_from(times.len()).unwrap();
    let row = format!(
        "{label} | {} | {} | {} | {:.0} | {:.0} | {} | {} | {} | {mean:.1?} | {:.1?}\n",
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
    (row, wrong)
}

/// R and W read at `NOW`; W edits and syncs a minute later and stops; R
/// comes back `away` after `NOW` and catches up. The row, and what went
/// wrong: a sync that failed or broke the step bound, a chunk read twice,
/// the edit missing at the end.
fn returning(mut cohort: Cohort, profile: &str, away: u64, label: &str) -> (String, Vec<String>) {
    cohort.advance_to(NOW);
    cohort.sync(false);
    cohort.sync(true);
    cohort.advance_to(NOW + 60);
    cohort.edit();
    assert!(cohort.sync(false).ok());
    let done = cohort.catch_up(NOW + away, 100_000);
    let mut wrong = done.wrong.clone();
    for chunk in read_twice(&done.chunks) {
        wrong.push(format!("{label}: {chunk:?} read twice"));
    }
    if !cohort.reader_holds_the_edit() {
        wrong.push(format!("{label}: R misses the edit"));
    }
    let row = format!(
        "{profile} | {label} | {} | {} | {} | {} | {} | {} | {} | {:.1?}\n",
        done.syncs,
        done.seconds,
        done.read.batch_requests,
        done.read.chunk_requests,
        mib(done.read.body_bytes as f64),
        mib(done.read.chunk_bytes as f64),
        done.read.expired_answers,
        done.took,
    );
    (row, wrong)
}

fn measure_steady(open: usize) -> Vec<String> {
    eprintln!(
        "steady state, R syncing each fast tick, fast tier only, measured over 10 ticks, per day = x144: \
         open devices | R's contacts | body KiB/tick | JSON KiB/tick | chunk KiB/tick | \
         read requests/tick | read requests/day | body MiB/day | JSON MiB/day | chunk MiB/day | \
         R sync time mean | max"
    );
    [10, 100]
        .into_iter()
        .flat_map(|contacts| {
            let (row, wrong) = steady(open, contacts);
            eprint!("{row}");
            wrong
        })
        .collect()
}

const ABSENCES: [(u64, &str); 5] = [
    (HOUR, "1 h"),
    (9 * HOUR, "9 h"),
    (DAY, "1 day"),
    (3 * DAY, "3 days"),
    (14 * DAY, "14 days"),
];

fn measure_returning(profile: &str, cohort: impl Fn() -> Cohort) -> Vec<String> {
    eprintln!(
        "catch-up, R with 1 contact back after `away`, syncing at Core's deadline (at least 1 s apart) \
         until it reads the newest fast period; step bound {STEP_CHUNKS} chunks: \
         profile | away | syncs | seconds of syncing | batch requests | chunk requests | body MiB | \
         chunk MiB | expired answers | wall time in the test (debug build)"
    );
    ABSENCES
        .into_iter()
        .flat_map(|(away, label)| {
            let (row, wrong) = returning(cohort(), profile, away, label);
            eprint!("{row}");
            wrong
        })
        .collect()
}

// @internal
#[test]
#[ignore = "measurement (vauchi/private#1489): run with --run-ignored only --no-capture"]
fn steady_reading_is_measured_with_4_devices_open() {
    assert_eq!(measure_steady(4), Vec::<String>::new());
}

// @internal
#[test]
#[ignore = "measurement (vauchi/private#1489): run with --run-ignored only --no-capture"]
fn steady_reading_is_measured_with_30_devices_open() {
    assert_eq!(measure_steady(30), Vec::<String>::new());
}

// @internal
#[test]
#[ignore = "measurement (vauchi/private#1489): run with --run-ignored only --no-capture"]
fn steady_reading_is_measured_with_330_devices_open() {
    assert_eq!(measure_steady(330), Vec::<String>::new());
}

// @internal
#[test]
#[ignore = "measurement (vauchi/private#1489), long: run with `cargo test -- --ignored --nocapture`"]
fn catching_up_is_measured_with_4_devices_open() {
    assert_eq!(
        measure_returning("4 open", || Cohort::new(4, 1)),
        Vec::<String>::new()
    );
}

// @internal
#[test]
#[ignore = "measurement (vauchi/private#1489), long: run with `cargo test -- --ignored --nocapture`"]
fn catching_up_is_measured_with_30_devices_open() {
    assert_eq!(
        measure_returning("30 open", || Cohort::new(30, 1)),
        Vec::<String>::new()
    );
}

// @internal
#[test]
#[ignore = "measurement (vauchi/private#1489), long: run with `cargo test -- --ignored --nocapture`"]
fn catching_up_is_measured_for_the_tester_profile() {
    assert_eq!(
        measure_returning("48 testers", || Cohort::testers(1)),
        Vec::<String>::new()
    );
}

/// What a tester's device reads in a day: every fast period of the day,
/// once, whether it syncs every minute or catches up (each period is read
/// once either way).
// @internal
#[test]
#[ignore = "measurement (vauchi/private#1489), long: run with `cargo test -- --ignored --nocapture`"]
fn a_testers_day_of_reading_is_measured() {
    let (row, wrong) = returning(Cohort::testers(1), "48 testers, one day", DAY, "24 h");
    eprintln!("per day, the tester profile: {row}");
    assert_eq!(wrong, Vec::<String>::new());
}

/// In the regular suite: a device back after 9 hours with 4 devices open
/// catches up in bounded steps, every step within the bound, nothing
/// read twice, W's edit held.
// @internal
#[test]
fn a_device_back_after_9_hours_catches_up_in_bounded_steps() {
    let (row, wrong) = returning(Cohort::new(4, 1), "4 open", 9 * HOUR, "9 h");
    assert_eq!(wrong, Vec::<String>::new(), "{row}");
}

// @internal
#[test]
#[ignore = "measurement (vauchi/private#1486): run with --run-ignored only --no-capture"]
fn steady_reading_is_measured_with_one_linked_sibling() {
    let (row, wrong) = steady_on(
        Cohort::new(4, 10).with_linked_sibling(),
        "4 open + 1 sibling | 10",
    );
    eprint!("{row}");
    assert_eq!(wrong, Vec::<String>::new(), "{row}");
}

// @internal
#[test]
#[ignore = "measurement (vauchi/private#1486 slice 5b): run with --ignored --nocapture"]
fn steady_reading_is_measured_with_one_linked_sibling_passing_on_cards() {
    let mut cohort = Cohort::new(4, 10).with_linked_sibling_state();
    // Warm up R <-> sibling epoch-1 direction before steady ticks so tick 1's
    // received card from W is actively passed on over the own-device stream.
    let mut at = NOW;
    for _ in 0..4 {
        cohort.advance_to(at);
        let _ = cohort.sync(true);
        if let Some(sibling) = cohort.peers.last_mut() {
            let _ = sibling.periodic_sync_tick();
        }
        at += 60;
    }
    let start = at;
    cohort.advance_to(start);
    let _ = cohort.sync(false);
    let mut chunks = cohort.sync(true).chunks;
    let mut read = ReadMeter::default();
    let mut times = Vec::new();
    for tick in 1..=TICKS {
        cohort.advance_to(start + tick * 60);
        if tick == 1 {
            cohort.edit();
        }
        assert!(cohort.sync(false).ok());
        let cost = cohort.sync(true);
        assert_eq!(outcome(&cost), "ok", "passed-on sibling");
        if let Some(sibling) = cohort.peers.last_mut() {
            let _ = sibling.periodic_sync_tick();
        }
        read = plus(read, cost.read);
        chunks.extend(cost.chunks.iter().cloned());
        times.push(cost.took);
    }
    assert!(cohort.reader_holds_the_edit(), "R holds W's edit");
    let sibling_holds = cohort
        .peers
        .last()
        .and_then(|s| s.get_contact(cohort.writer_at_reader()).ok().flatten())
        .is_some_and(|c| c.card().fields().iter().any(|f| f.value() == EDIT));
    assert!(
        sibling_holds,
        "linked sibling must receive W's passed-on card during steady ticks"
    );
    let ticks = TICKS as f64;
    let per_day = |value: usize| value as f64 / ticks * 1_440.0;
    let mean = times.iter().sum::<Duration>() / u32::try_from(times.len()).unwrap();
    eprintln!(
        "4 open + 1 active sibling (pass-on) | 10 | {} | {} | {} | {:.0} | {:.0} | {} | {} | {} | {mean:.1?} | {:.1?}",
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
}

// @internal
#[test]
fn a_device_with_one_linked_sibling_catches_up_in_bounded_steps() {
    let (row, wrong) = returning(
        Cohort::new(4, 1).with_linked_sibling(),
        "4 open + 1 sibling",
        9 * HOUR,
        "9 h",
    );
    assert_eq!(wrong, Vec::<String>::new(), "{row}");
}
