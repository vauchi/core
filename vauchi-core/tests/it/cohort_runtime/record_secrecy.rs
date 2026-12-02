// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! MC-5, ADR-081 question 17, decided 2026-12-02 as satisfied by absence
//! (vauchi/private#1485): no Double Ratchet message enters a cohort batch,
//! so no cohort record carries a ratchet key, and nothing in the clear
//! repeats between two of a writer's records but a retry of one slot in
//! its own minute.

use std::collections::{BTreeSet, HashMap};

use super::record_capture::{Written, a_writes_ten_minutes};

/// Every spelling of `key` a record or request could carry: raw, hex
/// either case, and base64 with and without padding, standard and URL-safe.
fn encodings_of(key: &[u8]) -> Vec<Vec<u8>> {
    use base64::Engine as _;
    use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
    vec![
        key.to_vec(),
        hex::encode(key).into_bytes(),
        hex::encode_upper(key).into_bytes(),
        STANDARD.encode(key).into_bytes(),
        STANDARD_NO_PAD.encode(key).into_bytes(),
        URL_SAFE.encode(key).into_bytes(),
        URL_SAFE_NO_PAD.encode(key).into_bytes(),
    ]
}

/// The encodings of every key, by length, so a 64 KiB chunk is scanned
/// once a length instead of once a key.
struct KeyScan(HashMap<usize, HashMap<Vec<u8>, String>>);

impl KeyScan {
    fn new(keys: &[(String, Vec<u8>)]) -> Self {
        let mut by_length: HashMap<usize, HashMap<Vec<u8>, String>> = HashMap::new();
        for (name, key) in keys {
            for encoding in encodings_of(key) {
                by_length
                    .entry(encoding.len())
                    .or_default()
                    .insert(encoding, name.clone());
            }
        }
        KeyScan(by_length)
    }

    fn found(&self, haystack: &[u8]) -> BTreeSet<String> {
        self.0
            .iter()
            .flat_map(|(length, needles)| {
                haystack
                    .windows(*length)
                    .filter_map(|window| needles.get(window).cloned())
            })
            .collect()
    }
}

/// A's writes scanned for 16 clear bytes shared by two writes. A write
/// byte-identical to an earlier one in the same minute is a retry of that
/// slot and counted, not scanned.
struct Repeats {
    retries: usize,
    found: Vec<String>,
}

fn describe(writes: &[Written], (i, at_i): (usize, usize), (j, at_j): (usize, usize)) -> String {
    let (first, second) = (&writes[j], &writes[i]);
    format!(
        "write {i} ({} slot {} minute {}) at byte {at_i} repeats write {j} ({} slot {} minute {}) at byte {at_j}{}{}",
        second.class,
        second.slot,
        second.minute,
        first.class,
        first.slot,
        first.minute,
        if at_i == 0 && at_j == 0 {
            ", at the clear tag or id"
        } else {
            ""
        },
        if first.record == second.record {
            ", the whole record identical"
        } else {
            ""
        },
    )
}

fn repeats(writes: &[Written]) -> Repeats {
    let mut sent: BTreeSet<(u64, &[u8])> = BTreeSet::new();
    let mut seen: HashMap<[u8; 16], (usize, usize)> = HashMap::new();
    let mut reported = BTreeSet::new();
    let mut result = Repeats {
        retries: 0,
        found: Vec::new(),
    };
    for (i, write) in writes.iter().enumerate() {
        if !sent.insert((write.minute, &write.request)) {
            result.retries += 1;
            continue;
        }
        for (at, window) in write.record.windows(16).enumerate() {
            let window: [u8; 16] = window.try_into().unwrap();
            match seen.get(&window) {
                Some(&(j, at_j)) if j != i && reported.insert((j, i)) => {
                    result.found.push(describe(writes, (i, at), (j, at_j)));
                }
                Some(_) => {}
                None => {
                    seen.insert(window, (i, at));
                }
            }
        }
    }
    result
}

fn ratchet_key(keys: &[(String, Vec<u8>)]) -> &(String, Vec<u8>) {
    keys.iter()
        .find(|(name, _)| name.starts_with("A->B ratchet"))
        .expect("A holds a ratchet state toward B")
}

// @internal
#[test]
fn a_cohort_record_reveals_no_ratchet_public_key() {
    let captured = a_writes_ten_minutes();
    for owner in ["A->B", "A->C", "B->A", "C->A"] {
        assert!(
            captured
                .keys
                .iter()
                .any(|(name, _)| name.starts_with(owner)),
            "no ratchet state {owner}: the scan would prove nothing"
        );
    }
    let scan = KeyScan::new(&captured.keys);
    let mut leaks = Vec::new();
    for (what, items) in [
        ("record", &captured.records),
        ("batch chunk", &captured.batches),
        ("inner request", &captured.requests),
    ] {
        for (index, item) in items.iter().enumerate() {
            for key in scan.found(item) {
                leaks.push(format!("{what} {index} carries {key}"));
            }
        }
    }
    assert!(
        leaks.is_empty(),
        "{} keys found among {} records, {} chunks and {} requests: {leaks:#?}",
        leaks.len(),
        captured.records.len(),
        captured.batches.len(),
        captured.requests.len()
    );
}

// @internal
#[test]
fn no_clear_sixteen_bytes_repeat_across_a_writers_cohort_records() {
    let captured = a_writes_ten_minutes();
    let result = repeats(&captured.a_writes);
    eprintln!(
        "MC-5: {} writes of A over the run, {} same-minute retries, {} repeats",
        captured.a_writes.len(),
        result.retries,
        result.found.len()
    );
    assert!(result.retries > 0, "the run must contain a retry to count");
    assert!(
        result.found.is_empty(),
        "{} pairs of A's writes share 16 clear bytes: {:#?}",
        result.found.len(),
        result.found
    );
}

// @internal
#[test]
fn the_key_scan_finds_a_ratchet_key_seeded_into_a_record_and_a_chunk() {
    let captured = a_writes_ten_minutes();
    let (name, key) = ratchet_key(&captured.keys);
    let scan = KeyScan::new(&captured.keys);
    let record = &captured.records[0];
    assert!(scan.found(record).is_empty());
    for encoding in encodings_of(key) {
        let seeded = [&record[..16], &encoding, &record[16..]].concat();
        assert!(scan.found(&seeded).contains(name), "{encoding:?}");
    }
    let mut chunk = captured.batches[0].clone();
    chunk[96 * 3 + 7..96 * 3 + 39].copy_from_slice(key);
    assert!(scan.found(&chunk).contains(name));
}

// @internal
#[test]
fn the_repeat_scan_counts_a_same_minute_retry_and_catches_a_seeded_tag() {
    let captured = a_writes_ten_minutes();
    let mut writes = captured.a_writes;
    let baseline = repeats(&writes);
    let copy = |write: &Written| Written {
        minute: write.minute,
        request: write.request.clone(),
        class: write.class.clone(),
        slot: write.slot,
        record: write.record.clone(),
    };

    writes.push(copy(&writes[3]));
    let retried = repeats(&writes);
    assert_eq!(retried.retries, baseline.retries + 1);
    assert_eq!(retried.found, baseline.found);

    let mut next_minute = copy(&writes[3]);
    next_minute.minute += 1;
    writes.push(next_minute);
    let crossed = repeats(&writes);
    assert_eq!(crossed.found.len(), baseline.found.len() + 1);
    assert!(
        crossed
            .found
            .last()
            .unwrap()
            .contains("whole record identical")
    );

    let mut tagged = copy(&writes[5]);
    tagged.record.iter_mut().for_each(|byte| *byte ^= 0xa5);
    tagged.record[..16].copy_from_slice(&writes[4].record[..16]);
    tagged.request = b"a fresh request carrying a copied tag".to_vec();
    writes.push(tagged);
    let seeded = repeats(&writes);
    assert_eq!(seeded.found.len(), crossed.found.len() + 1);
    let last = seeded.found.last().unwrap();
    assert!(last.contains("at the clear tag or id"), "{last}");
}
