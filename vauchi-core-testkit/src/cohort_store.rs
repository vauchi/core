// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The relay's cohort store as the mock gateway serves it under
//! [`crate::mock_relay::MockRelay::serve_cohort_reads_as_the_relay`]
//! (vauchi/private#1489): writes filed under the relay's minute, batches
//! and chunks shaped and refused as relay `src/cohort.rs` and
//! `src/cohort_api.rs` do. Not modelled: cohort membership, the device
//! cap, and the background tier's writer (Core writes only fast slots).

use std::collections::BTreeMap;
use std::sync::Arc;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha256};
use vauchi_core::clock::Clock;

/// Relay `CHUNK_BYTES`.
pub const CHUNK_BYTES: usize = 576 * 112;
/// Relay `RETENTION_SECONDS`.
pub const RETENTION_SECONDS: u64 = 120 * 86_400;
/// Relay `CohortLimits::alpha()`.
pub const FAST_PERIOD_SECONDS: u64 = 60;
pub const BACKGROUND_PERIOD_SECONDS: u64 = 4 * 3_600;
pub const FAST_SLOTS: [u16; 2] = [40, 2];
pub const BACKGROUND_SLOTS: [u16; 2] = [80, 5];
pub const COHORT_DEVICES: usize = 330;
/// Relay `SizeClass::record_bytes`.
pub const NOTICE_BYTES: usize = 96;
pub const CONTENT_BYTES: usize = 576;
/// Relay `refused_name`.
pub const NOT_PUBLISHED: &str = "not_published";
pub const EXPIRED: &str = "expired";
pub const NO_SUCH_CHUNK: &str = "no_such_chunk";
pub const NO_SUCH_SLOT: &str = "no_such_slot";
pub const WRONG_SIZE: &str = "wrong_size";
pub const SLOT_USED: &str = "slot_used";
pub const BAD_REQUEST: &str = "bad_request";

/// Records of a period nobody wrote through the gateway, by tier name,
/// class name and period: what other devices of the cohort wrote.
pub type Filler = Box<dyn Fn(&str, &str, u64) -> Vec<Vec<u8>> + Send>;

/// `count` records of `size` bytes no device can open, the same for the
/// same arguments.
pub fn opaque_records(seed: &str, period: u64, size: usize, count: usize) -> Vec<Vec<u8>> {
    (0..count)
        .map(|index| {
            let mut record = Vec::with_capacity(size);
            let mut block = 0u64;
            while record.len() < size {
                let digest = Sha256::new()
                    .chain_update(seed.as_bytes())
                    .chain_update(period.to_le_bytes())
                    .chain_update((index as u64).to_le_bytes())
                    .chain_update(block.to_le_bytes())
                    .finalize();
                record.extend_from_slice(&digest);
                block += 1;
            }
            record.truncate(size);
            record
        })
        .collect()
}

/// What the gateway served on the read path, as the transport receives it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReadMeter {
    pub batch_requests: usize,
    pub chunk_requests: usize,
    pub write_requests: usize,
    /// Encapsulated OHTTP response bodies of batch and chunk answers: the
    /// bytes on the wire inside TLS, padding and base64 included.
    pub body_bytes: usize,
    /// The same answers' inner JSON before padding, base64 included.
    pub json_bytes: usize,
    /// Decoded chunk bytes served, `CHUNK_BYTES` a chunk.
    pub chunk_bytes: usize,
    /// Batch and chunk requests answered `expired`.
    pub expired_answers: usize,
}

/// The alpha's tester profile (vauchi/private#1489): each of `devices`
/// opens the app 4 times a day for 4 minutes, starting at minutes drawn
/// evenly within 16 waking hours, 07:00 to 23:00 UTC, the same for the
/// same device and day. How many are open in fast `period`.
pub fn testers_open(devices: usize, period: u64) -> usize {
    let (day, minute) = (period / 1_440, period % 1_440);
    let waking = 7 * 60..23 * 60;
    if !waking.contains(&minute) {
        return 0;
    }
    (0..devices as u64)
        .filter(|device| {
            (0..4u64).any(|session| {
                let digest = Sha256::new()
                    .chain_update(b"tester")
                    .chain_update(device.to_le_bytes())
                    .chain_update(day.to_le_bytes())
                    .chain_update(session.to_le_bytes())
                    .finalize();
                let mut draw = [0u8; 8];
                draw.copy_from_slice(&digest[..8]);
                let start = waking.start + u64::from_le_bytes(draw) % (16 * 60 - 4);
                (start..start + 4).contains(&minute)
            })
        })
        .count()
}

/// Cohort, tier name, class name and period.
type PeriodKey = (u64, String, String, u64);
/// A period's slots by device and slot: the record, and whether it was
/// replaced once.
type Slots = BTreeMap<(String, u64), (Vec<u8>, bool)>;

/// What a store has filed, to put back with [`CohortStore::put_back`]: a
/// relay's disk as it was at one moment.
#[derive(Clone)]
pub struct Filed(BTreeMap<PeriodKey, Slots>);

pub struct CohortStore {
    clock: Arc<dyn Clock>,
    behind_secs: i64,
    cursor_hints: bool,
    written: BTreeMap<PeriodKey, Slots>,
    filler: Option<Filler>,
    /// The filler's records of the period served last.
    filled: Option<(PeriodKey, Vec<Vec<u8>>)>,
    pub meter: ReadMeter,
    /// Every chunk served, in order: tier, class, period, index.
    pub served: Vec<(String, String, u64, u64)>,
    /// Every batch asked for, in order: tier, class, period.
    pub asked: Vec<(String, String, u64)>,
}

fn error(name: &str) -> serde_json::Value {
    serde_json::json!({ "status": "error", "error": name })
}

fn period_seconds(tier: &str) -> Option<u64> {
    match tier {
        "fast" => Some(FAST_PERIOD_SECONDS),
        "background" => Some(BACKGROUND_PERIOD_SECONDS),
        _ => None,
    }
}

fn shape(tier: &str, class: &str) -> Option<(usize, u16)> {
    let slots = match tier {
        "fast" => FAST_SLOTS,
        "background" => BACKGROUND_SLOTS,
        _ => return None,
    };
    match class {
        "notice" => Some((NOTICE_BYTES, slots[0])),
        "content" => Some((CONTENT_BYTES, slots[1])),
        _ => None,
    }
}

impl CohortStore {
    /// The relay's clock is `clock` less `behind_secs` (negative: ahead).
    pub fn new(clock: Arc<dyn Clock>, behind_secs: i64) -> Self {
        Self {
            clock,
            behind_secs,
            cursor_hints: true,
            written: BTreeMap::new(),
            filler: None,
            filled: None,
            meter: ReadMeter::default(),
            served: Vec::new(),
            asked: Vec::new(),
        }
    }

    pub fn fill_with(&mut self, filler: Filler) {
        self.filler = Some(filler);
    }

    pub fn omit_cursor_hints(&mut self) {
        self.cursor_hints = false;
    }

    /// Every record filed so far.
    pub fn filed(&self) -> Filed {
        Filed(self.written.clone())
    }

    /// The store holds what `filed` holds, and nothing filed since.
    pub fn put_back(&mut self, filed: Filed) {
        self.written = filed.0;
    }

    fn relay_now(&self) -> u64 {
        self.clock
            .unix_seconds()
            .saturating_add_signed(-self.behind_secs)
    }

    /// Relay `CohortStore::published`.
    fn published(&self, period: u64, length: u64) -> Result<(), &'static str> {
        let now = self.relay_now();
        if now < period.saturating_add(1).saturating_mul(length) {
            return Err(NOT_PUBLISHED);
        }
        if period < now.saturating_sub(RETENTION_SECONDS) / length {
            return Err(EXPIRED);
        }
        Ok(())
    }

    /// A cohort's period's records in the order of their bytes, as relay
    /// `chunk` reads them. The filler stands for the other devices of
    /// cohort 1, the one cohort Core uses (ADR-081).
    fn records(&mut self, cohort: u64, tier: &str, class: &str, period: u64) -> Vec<Vec<u8>> {
        let key = (cohort, tier.to_owned(), class.to_owned(), period);
        let mut records: Vec<Vec<u8>> = self
            .written
            .get(&key)
            .map(|slots| slots.values().map(|(record, _)| record.clone()).collect())
            .unwrap_or_default();
        if let Some(filler) = self.filler.as_ref().filter(|_| cohort == 1) {
            if self.filled.as_ref().is_none_or(|(at, _)| *at != key) {
                self.filled = Some((key.clone(), filler(tier, class, period)));
            }
            if let Some((_, filled)) = &self.filled {
                records.extend(filled.iter().cloned());
            }
        }
        records.sort();
        records
    }

    /// The relay's answer to a cohort action, or `None` for any other.
    pub fn reply(
        &mut self,
        action: &str,
        request: &serde_json::Value,
    ) -> Option<serde_json::Value> {
        let reply = match action {
            "cohort_register" => serde_json::json!({ "status": "ok" }),
            "cohort_write" => {
                self.meter.write_requests += 1;
                self.write(request)
            }
            "cohort_batch" => {
                self.meter.batch_requests += 1;
                self.batch(request)
            }
            "cohort_chunk" => {
                self.meter.chunk_requests += 1;
                self.chunk(request)
            }
            _ => return None,
        };
        if matches!(action, "cohort_batch" | "cohort_chunk") {
            self.meter.json_bytes += serde_json::to_vec(&reply).map_or(0, |bytes| bytes.len());
            if reply["error"] == EXPIRED {
                self.meter.expired_answers += 1;
            }
        }
        Some(reply)
    }

    fn write(&mut self, request: &serde_json::Value) -> serde_json::Value {
        let (Some(cohort), Some(tier), Some(class), Some(device), Some(slot), Some(record)) = (
            request["cohort"].as_u64(),
            request["tier"].as_str(),
            request["class"].as_str(),
            request["device"].as_str(),
            request["slot"].as_u64(),
            request["record"].as_str(),
        ) else {
            return error(BAD_REQUEST);
        };
        let (Some(length), Some((size, slots))) = (period_seconds(tier), shape(tier, class)) else {
            return error(BAD_REQUEST);
        };
        let Ok(record) = STANDARD.decode(record) else {
            return error(BAD_REQUEST);
        };
        if record.len() != size {
            return error(WRONG_SIZE);
        }
        if slot >= u64::from(slots) {
            return error(NO_SUCH_SLOT);
        }
        let already_written = self.written.values().any(|slots| {
            slots
                .get(&(device.to_owned(), slot))
                .is_some_and(|(held, _)| *held == record)
        });
        if already_written {
            return serde_json::json!({ "status": "ok", "written": "again" });
        }
        let first_period = self.relay_now() / length;
        for offset in 0..=1 {
            let Some(period) = first_period.checked_add(offset) else {
                return error(SLOT_USED);
            };
            let filed = self
                .written
                .entry((cohort, tier.to_owned(), class.to_owned(), period))
                .or_default();
            match filed.get(&(device.to_owned(), slot)) {
                None => {
                    filed.insert((device.to_owned(), slot), (record, false));
                    return serde_json::json!({ "status": "ok", "written": "stored" });
                }
                Some((held, _)) if *held == record => {
                    return serde_json::json!({ "status": "ok", "written": "again" });
                }
                Some((_, true)) => return error(SLOT_USED),
                Some((_, false)) if offset == 1 => return error(SLOT_USED),
                Some((_, false)) => {}
            }
        }
        error(SLOT_USED)
    }

    fn batch(&mut self, request: &serde_json::Value) -> serde_json::Value {
        let (Some(cohort), Some(tier), Some(class), Some(at)) = (
            request["cohort"].as_u64(),
            request["tier"].as_str(),
            request["class"].as_str(),
            request["at"].as_u64(),
        ) else {
            return error(BAD_REQUEST);
        };
        let (Some(length), Some((size, _))) = (period_seconds(tier), shape(tier, class)) else {
            return error(BAD_REQUEST);
        };
        let period = at / length;
        self.asked.push((tier.to_owned(), class.to_owned(), period));
        if let Err(refused) = self.published(period, length) {
            return error(refused);
        }
        let records = self.records(cohort, tier, class, period).len();
        let mut next_non_empty = None;
        if records == 0 && self.cursor_hints {
            for candidate in period.saturating_add(1)..self.relay_now() / length {
                if !self.records(cohort, tier, class, candidate).is_empty() {
                    next_non_empty = Some(candidate);
                    break;
                }
            }
        }
        if records == 0 && self.cursor_hints && next_non_empty.is_none() {
            next_non_empty = Some(self.relay_now() / length);
        }
        let mut response = serde_json::json!({
            "status": "ok", "period": period, "records": records,
            "chunks": (records * size).div_ceil(CHUNK_BYTES),
        });
        if self.cursor_hints {
            response["next_non_empty"] = next_non_empty.into();
        }
        response
    }

    fn chunk(&mut self, request: &serde_json::Value) -> serde_json::Value {
        let (Some(cohort), Some(tier), Some(class), Some(period), Some(index)) = (
            request["cohort"].as_u64(),
            request["tier"].as_str(),
            request["class"].as_str(),
            request["period"].as_u64(),
            request["index"].as_u64(),
        ) else {
            return error(BAD_REQUEST);
        };
        let (Some(length), Some((size, _))) = (period_seconds(tier), shape(tier, class)) else {
            return error(BAD_REQUEST);
        };
        if let Err(refused) = self.published(period, length) {
            return error(refused);
        }
        let records = self.records(cohort, tier, class, period);
        let chunks = (records.len() * size).div_ceil(CHUNK_BYTES);
        let Ok(index) = usize::try_from(index) else {
            return error(NO_SUCH_CHUNK);
        };
        if index >= chunks {
            return error(NO_SUCH_CHUNK);
        }
        let per_chunk = CHUNK_BYTES / size;
        let mut bytes: Vec<u8> = records
            .iter()
            .skip(index * per_chunk)
            .take(per_chunk)
            .flatten()
            .copied()
            .collect();
        bytes.resize(CHUNK_BYTES, 0);
        self.meter.chunk_bytes += bytes.len();
        self.served
            .push((tier.to_owned(), class.to_owned(), period, index as u64));
        serde_json::json!({ "status": "ok", "chunk": STANDARD.encode(bytes) })
    }
}
