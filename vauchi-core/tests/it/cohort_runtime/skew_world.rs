// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The arrange phase of the clock-skew measurement (vauchi/private#1478):
//! writer W and reader R, met by cohort exchange, on a test relay that
//! publishes a cohort period only once it has ended by its own clock,
//! `skew` seconds behind the clients' (negative: ahead). Each write is
//! filed under the relay's minute when it arrives, as the relay files it.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use vauchi_core::api::{Vauchi, VauchiConfig, VauchiError, VauchiSyncOutcome};
use vauchi_core::card::{ContactField, FieldType};
use vauchi_core::clock::{Clock as _, FakeClock};
use vauchi_core::crypto::SymmetricKey;
use vauchi_core::monotonic::FakeMonotonicClock;
use vauchi_core::network::OhttpClient;
use vauchi_core::notice::session::FAST;
use vauchi_core::rng::DeterministicRng;
use vauchi_core::sleeper::FakeSleeper;
use vauchi_core::storage::SecureStorage;
use vauchi_protocol::cohort::CHUNK_BYTES;
use vauchi_protocol::ohttp_key::window_of;

use crate::common::cohort_relay::{Met, accept_cohort_writes, cohort_meet};
use crate::common::keychain::Keychain;
use crate::common::mock_relay::MockRelay;
use crate::common::signed_gateway::{NOW, SignedGateway};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Shape {
    /// `periodic_sync_tick` at the deadline Core sets: the next wall
    /// minute after a tick, and one second after a failure, the shortest
    /// wakeup AppEngine schedules when a sync is already due.
    Foreground,
    /// `background_sync_tick` at the drawn gap, and after a failure at a
    /// fresh draw, as AppEngine's `next_background_gap` does.
    Background,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Who {
    Writer,
    Reader,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Attempt {
    /// `read`: the sync downloaded at least one chunk.
    Ok {
        read: bool,
    },
    TooSoon,
    /// `TooSoon` while the relay answered `not_published` during the sync:
    /// the period is not published yet and Core asks again later.
    NotYet,
    /// "cohort session state unavailable" while the relay answered
    /// `not_published` during the sync.
    NotPublished,
    Failed(String),
}

pub(super) struct World {
    outer: MockRelay,
    _application: MockRelay,
    clock: Arc<FakeClock>,
    monotonic: Arc<FakeMonotonicClock>,
    skew: i64,
    writer: Vauchi,
    reader: Vauchi,
    met: Met,
    field: Option<String>,
    filed: BTreeMap<u64, Vec<serde_json::Value>>,
    slots: BTreeSet<(String, String, u64, u64)>,
    consumed: usize,
    received: [usize; 2],
    /// Each batch a sync that returned `Ok` asked for: what was applied.
    read: Vec<(Who, String)>,
    _dirs: [tempfile::TempDir; 2],
    /// Each device's keychain, writer's first, when the world is guarded.
    keychains: Option<[Arc<Keychain>; 2]>,
}

fn slot(who: Who) -> usize {
    match who {
        Who::Writer => 0,
        Who::Reader => 1,
    }
}

fn client(
    outer: &MockRelay,
    application: &MockRelay,
    (clock, monotonic): (&Arc<FakeClock>, &Arc<FakeMonotonicClock>),
    seed: u64,
    name: &str,
    keychain: Option<Arc<Keychain>>,
) -> (Vauchi, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let config = VauchiConfig::with_storage_path(dir.path().join("vauchi.db"))
        .with_storage_key(SymmetricKey::generate())
        .with_relay_url(application.url())
        .with_ohttp_relay_url(outer.url());
    let keychain = keychain.map(|keychain| keychain as Arc<dyn SecureStorage>);
    let mut client = Vauchi::new_with(
        config,
        clock.clone(),
        DeterministicRng::shared(seed),
        keychain,
    )
    .unwrap()
    .with_monotonic(monotonic.clone())
    .with_sleeper(Arc::new(FakeSleeper::new()));
    client.set_ohttp_key_for_testing(OhttpClient::new(outer.ohttp_key_config()).unwrap());
    client.create_identity(name).unwrap();
    (client, dir)
}

impl World {
    /// `None` leaves the test relay's default: every period served at once.
    pub(super) fn new(publication_skew: Option<i64>) -> Self {
        Self::with_older(publication_skew, None)
    }

    /// `older`: that device was created the given seconds before the
    /// other, which is created at `NOW` and meets it at once.
    pub(super) fn with_older(publication_skew: Option<i64>, older: Option<(Who, u64)>) -> Self {
        Self::build(publication_skew, older, true, None)
    }

    /// W and R not met yet: R is enrolled in the cohort, so it can sync
    /// with no contact, and meets W at [`Self::meet`].
    pub(super) fn unmet(publication_skew: i64) -> Self {
        Self::build(Some(publication_skew), None, false, None)
    }

    /// [`Self::new`] with a keychain on each device, so the notice rollback
    /// guard runs on every round (vauchi/private#1492).
    pub(super) fn guarded(publication_skew: Option<i64>) -> Self {
        Self::build(
            publication_skew,
            None,
            true,
            Some([Arc::new(Keychain::new()), Arc::new(Keychain::new())]),
        )
    }

    /// How many times `who`'s keychain named a state, the genesis id with it.
    pub(super) fn anchor_writes(&self, who: Who) -> usize {
        self.keychains
            .as_ref()
            .map_or(0, |keychains| keychains[slot(who)].writes("notice_anchor"))
    }

    /// How many sessions of fast slots `who` wrote, a committed plan each.
    pub(super) fn plans_sent(&self, who: Who) -> usize {
        let device = STANDARD.encode(self.client_ref(who).identity().unwrap().device_id());
        let writes = self
            .outer
            .ohttp_inner_requests()
            .iter()
            .filter_map(|bytes| serde_json::from_slice::<serde_json::Value>(bytes).ok())
            .filter(|request| request["action"] == "cohort_write" && request["device"] == device)
            .count();
        writes / (FAST.notices + FAST.contents)
    }

    fn client_ref(&self, who: Who) -> &Vauchi {
        match who {
            Who::Writer => &self.writer,
            Who::Reader => &self.reader,
        }
    }

    /// W and R meet now.
    pub(super) fn meet(&mut self) {
        self.met = cohort_meet(&self.writer, &self.reader, self.now());
    }

    fn build(
        publication_skew: Option<i64>,
        older: Option<(Who, u64)>,
        meet: bool,
        keychains: Option<[Arc<Keychain>; 2]>,
    ) -> Self {
        let outer = MockRelay::start();
        outer.enable_ohttp_gateway(&SignedGateway::new(0x78), window_of(NOW));
        accept_cohort_writes(&outer);
        let application = MockRelay::start();
        let age = older.map_or(0, |(_, age)| age);
        let clock = Arc::new(FakeClock::new(UNIX_EPOCH + Duration::from_secs(NOW - age)));
        if let Some(skew) = publication_skew {
            outer.publish_cohort_periods_by(clock.clone(), skew);
        }
        let skew = publication_skew.unwrap_or(0);
        let monotonic = Arc::new(FakeMonotonicClock::new());
        let clocks = (&clock, &monotonic);
        let make = |who: Who| match who {
            Who::Writer => client(
                &outer,
                &application,
                clocks,
                0x1478_0001,
                "W",
                keychains.as_ref().map(|keys| keys[0].clone()),
            ),
            Who::Reader => client(
                &outer,
                &application,
                clocks,
                0x1478_0002,
                "R",
                keychains.as_ref().map(|keys| keys[1].clone()),
            ),
        };
        let first = older.map_or(Who::Writer, |(who, _)| who);
        let made_first = make(first);
        clock.advance(Duration::from_secs(age));
        monotonic.advance(Duration::from_secs(age));
        let made_second = make(match first {
            Who::Writer => Who::Reader,
            Who::Reader => Who::Writer,
        });
        let ((writer, writer_dir), (reader, reader_dir)) = match first {
            Who::Writer => (made_first, made_second),
            Who::Reader => (made_second, made_first),
        };
        let met = if meet {
            cohort_meet(&writer, &reader, NOW)
        } else {
            reader
                .cohort_exchange_session(&reader.own_card().unwrap().unwrap())
                .unwrap();
            Met {
                b_at_a: String::new(),
                a_at_b: String::new(),
            }
        };
        World {
            outer,
            _application: application,
            clock,
            monotonic,
            skew,
            writer,
            reader,
            met,
            field: None,
            filed: BTreeMap::new(),
            slots: BTreeSet::new(),
            consumed: 0,
            received: [0, 0],
            read: Vec::new(),
            _dirs: [writer_dir, reader_dir],
            keychains,
        }
    }

    pub(super) fn now(&self) -> u64 {
        self.clock.unix_seconds()
    }

    pub(super) fn advance_to(&self, at: u64) {
        let step = Duration::from_secs(at - self.now());
        self.clock.advance(step);
        self.monotonic.advance(step);
    }

    fn client(&mut self, who: Who) -> &mut Vauchi {
        match who {
            Who::Writer => &mut self.writer,
            Who::Reader => &mut self.reader,
        }
    }

    /// W edits the one field it shows R; the first edit adds it.
    pub(super) fn edit(&mut self, value: &str) {
        let now = self.now();
        let mut card = self.writer.own_card().unwrap().unwrap();
        match &self.field {
            Some(id) => card.update_field_value(id, value, now).unwrap(),
            None => {
                let field = ContactField::new(FieldType::Email, "Email", value, now);
                let id = field.id().to_owned();
                card.add_field(field).unwrap();
                self.writer
                    .set_contact_visibility_override(&self.met.b_at_a, &id, true)
                    .unwrap();
                self.field = Some(id);
            }
        }
        self.writer.update_own_card(&card).unwrap();
    }

    /// The values of W's card as R holds it.
    pub(super) fn reader_view(&self) -> Vec<String> {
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

    pub(super) fn attempt(&mut self, who: Who, shape: Shape) -> Attempt {
        let refused = self.outer.not_published_answers();
        let mark = self.outer.ohttp_inner_requests().len();
        let client = self.client(who);
        let result = match shape {
            Shape::Foreground => client.periodic_sync_tick(),
            Shape::Background => client.background_sync_tick(None),
        };
        self.file();
        let requests: Vec<serde_json::Value> = self.outer.ohttp_inner_requests()[mark..]
            .iter()
            .map(|bytes| serde_json::from_slice(bytes).unwrap())
            .collect();
        let read = requests
            .iter()
            .any(|request| request["action"] == "cohort_chunk");
        let refused = self.outer.not_published_answers() > refused;
        match result {
            Ok(VauchiSyncOutcome::Ok { received, .. }) => {
                self.received[slot(who)] += received;
                self.read.extend(
                    requests
                        .iter()
                        .filter(|request| request["action"] == "cohort_batch")
                        .map(|request| {
                            let batch = format!(
                                "{}/{}/{}",
                                request["tier"], request["class"], request["at"]
                            );
                            (who, batch)
                        }),
                );
                Attempt::Ok { read }
            }
            Ok(VauchiSyncOutcome::TooSoon { .. }) if refused => Attempt::NotYet,
            Ok(VauchiSyncOutcome::TooSoon { .. }) => Attempt::TooSoon,
            Err(VauchiError::InvalidState(message))
                if message == "cohort session state unavailable" && refused =>
            {
                Attempt::NotPublished
            }
            other => Attempt::Failed(format!("{other:?}")),
        }
    }

    /// Card updates this client's syncs reported received.
    pub(super) fn received(&self, who: Who) -> usize {
        self.received[slot(who)]
    }

    /// The batches this client's successful syncs read, in order.
    pub(super) fn batches_read(&self, who: Who) -> Vec<String> {
        self.read
            .iter()
            .filter(|(by, _)| *by == who)
            .map(|(_, batch)| batch.clone())
            .collect()
    }

    /// The relay minute the first write was filed under.
    pub(super) fn earliest_filed_minute(&self) -> Option<u64> {
        self.filed.keys().next().copied()
    }

    /// The relay minutes `who`'s writes were filed under.
    pub(super) fn filed_minutes(&self, who: Who) -> Vec<u64> {
        let client = match who {
            Who::Writer => &self.writer,
            Who::Reader => &self.reader,
        };
        let device = serde_json::json!(STANDARD.encode(client.identity().unwrap().device_id()));
        self.filed
            .iter()
            .filter(|(_, writes)| writes.iter().any(|write| write["device"] == device))
            .map(|(minute, _)| *minute)
            .collect()
    }

    /// When the shell wakes this client next, in wall seconds.
    pub(super) fn next_wake(&mut self, who: Who, shape: Shape) -> u64 {
        let now = self.now();
        let client = self.client(who);
        let until = client.time_until_sync_due().unwrap();
        let seconds =
            |duration: Duration| u64::try_from(duration.as_millis().div_ceil(1000)).unwrap();
        now + match (shape, seconds(until)) {
            (Shape::Foreground, due) => due.max(1),
            (Shape::Background, 0) => seconds(client.draw_background_sync_gap(None)).max(1),
            (Shape::Background, due) => due,
        }
    }

    /// Files the writes since the last call under the relay's current
    /// minute, one record a device slot and minute, and serves that
    /// minute's batches with all it holds.
    fn file(&mut self) {
        let requests = self.outer.ohttp_inner_requests();
        let minute = u64::try_from(i64::try_from(self.now()).unwrap() - self.skew).unwrap() / 60;
        let mut touched = false;
        for bytes in &requests[self.consumed..] {
            let request: serde_json::Value = serde_json::from_slice(bytes).unwrap();
            if request["action"] != "cohort_write" {
                continue;
            }
            let slot = (
                request["device"].to_string(),
                request["class"].to_string(),
                request["slot"].as_u64().unwrap(),
                minute,
            );
            if self.slots.insert(slot) {
                self.filed.entry(minute).or_default().push(request);
                touched = true;
            }
        }
        self.consumed = requests.len();
        if touched {
            self.serve(minute);
        }
    }

    fn serve(&self, minute: u64) {
        let compat = vauchi_core::version::APP_COMPAT_VERSION;
        for (class, size) in [("notice", 96), ("content", 576)] {
            let mut chunk = Vec::new();
            for request in self.filed[&minute]
                .iter()
                .filter(|request| request["class"] == class)
            {
                chunk.extend(
                    STANDARD
                        .decode(request["record"].as_str().unwrap())
                        .unwrap(),
                );
            }
            let records = chunk.len() / size;
            let chunks = usize::from(records > 0);
            chunk.resize(CHUNK_BYTES, 0);
            self.outer.answer_ohttp_request(
                serde_json::json!({"version":2, "compat_version":compat, "action":"cohort_batch", "cohort":1, "tier":"fast", "class":class, "at":minute * 60}),
                serde_json::json!({"status":"ok", "period":minute, "records":records, "chunks":chunks}),
            );
            self.outer.answer_ohttp_request(
                serde_json::json!({"version":2, "compat_version":compat, "action":"cohort_chunk", "cohort":1, "tier":"fast", "class":class, "period":minute, "index":0}),
                serde_json::json!({"status":"ok", "chunk":STANDARD.encode(&chunk)}),
            );
        }
    }
}
