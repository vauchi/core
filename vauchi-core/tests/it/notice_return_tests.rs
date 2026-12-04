// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Heal on return in the notice core (maintainer, 2026-12-03,
//! vauchi/private#1489): a sender that follows a refresh whose predecessor
//! it read more than a period and three days before reports a return, and
//! a publisher re-sends its body within the bounds of its publication.

use std::collections::HashMap;

use proptest::prelude::*;

use crate::common::notice_pair::*;
use vauchi_core::notice::content::{ID_BYTES, RECORD_BYTES, TRANSMISSIONS, record_id};
use vauchi_core::notice::direction::{RETURN_GAP_SECONDS, week};
use vauchi_core::notice::publish::Publisher;

type Record = [u8; RECORD_BYTES];

/// The sender follows the receiver's first refresh a day after it is made,
/// then its second one `gap` after that: what each read reported.
fn returns_after(gap: u64) -> (bool, bool) {
    let mut p = pair();
    let first = p.receiver_session(&[], START);
    let opening = p.sender_session(&first, START + DAY);
    let first_ever = p.sender.take_returned();
    p.receiver_session(&opening, START + 2 * DAY);
    let second = p.receiver_session(&[], START + WEEK);
    assert_eq!(second.len(), 2, "a second refresh was made");
    p.sender_session(&second, START + DAY + gap);
    let returned = p.sender.take_returned();
    p.assert_no_alarm();
    (first_ever, returned)
}

// @internal
#[test]
fn a_first_refresh_ever_and_a_weekly_one_are_not_a_return() {
    assert_eq!(returns_after(WEEK), (false, false));
}

// @internal
#[test]
fn a_return_is_a_gap_of_more_than_a_period_and_three_days() {
    assert_eq!(RETURN_GAP_SECONDS, WEEK + 3 * DAY);
    let seen: Vec<bool> = [
        RETURN_GAP_SECONDS - 1,
        RETURN_GAP_SECONDS,
        RETURN_GAP_SECONDS + 1,
    ]
    .into_iter()
    .map(|gap| returns_after(gap).1)
    .collect();
    assert_eq!(seen, [false, false, true]);
}

// @internal
#[test]
fn a_replayed_refresh_is_not_a_return_again_and_asking_clears_it() {
    let mut p = pair();
    let first = p.receiver_session(&[], START);
    let opening = p.sender_session(&first, START + DAY);
    p.receiver_session(&opening, START + 2 * DAY);
    let second = p.receiver_session(&[], START + WEEK);
    let late = START + DAY + RETURN_GAP_SECONDS + 1;
    p.sender_session(&second, late);
    let reads = [p.sender.take_returned(), p.sender.take_returned(), {
        p.sender_session(&second, late + RETURN_GAP_SECONDS + 1);
        p.sender.take_returned()
    }];
    assert_eq!(reads, [true, false, false]);
}

/// Daily sessions on both sides for four weeks, the receiver refreshing
/// weekly; a publisher re-sends whenever the sender reports a return.
/// Records written, with the re-send wired and without it.
fn four_weeks(wired: bool) -> usize {
    let mut p = pair();
    let mut publisher = Publisher::new([5; 32], &body(900, 3));
    let mut written = 0;
    let mut delivered = Vec::new();
    for day in 0..28 {
        let now = START + day * DAY;
        let refreshes = p.receiver_session(&delivered, now);
        delivered = p.sender_session(&refreshes, now + 3_600);
        if wired && p.sender.take_returned() {
            publisher.resend(now + 3_600);
        }
        written += session(&mut publisher, now + 3_600, 2).len();
    }
    written
}

// @internal
#[test]
fn with_no_gap_the_weekly_cadence_is_unchanged() {
    assert_eq!(four_weeks(true), four_weeks(false));
}

fn body(length: usize, seed: u8) -> Vec<u8> {
    (0..length).map(|i| seed.wrapping_add(i as u8)).collect()
}

fn session(publisher: &mut Publisher, now: u64, slots: usize) -> Vec<Record> {
    publisher.queue_due(now);
    let written = publisher.write(now, slots);
    publisher.acknowledge(now);
    written
}

const KEY: [u8; 32] = [7; 32];
const W0: u64 = 2_976 * WEEK;

/// Every record ID `KEY` can have from `W0`'s week on for `weeks` weeks:
/// which week, record and transmission it is.
fn ids(records: u16, weeks: u32) -> HashMap<[u8; ID_BYTES], (u32, u16, u8)> {
    let first = week(W0);
    let mut ids = HashMap::new();
    for week in first..first + weeks {
        for index in 0..records {
            for transmission in 0..TRANSMISSIONS {
                ids.insert(
                    record_id(&KEY, week, index, transmission),
                    (week, index, transmission),
                );
            }
        }
    }
    ids
}

fn named(records: &[Record], ids: &HashMap<[u8; ID_BYTES], (u32, u16, u8)>) -> Vec<(u32, u16, u8)> {
    records
        .iter()
        .map(|record| {
            let id: [u8; ID_BYTES] = record[..ID_BYTES].try_into().unwrap();
            *ids.get(&id).expect("an ID of KEY's publications")
        })
        .collect()
}

// @internal
#[test]
fn a_resend_continues_the_last_publication_up_to_its_four_transmissions() {
    let mut publisher = Publisher::new(KEY, &body(600, 1));
    let ids = ids(2, 3);
    let first = named(&session(&mut publisher, W0, 8), &ids);
    let mut again = Vec::new();
    for resend in 1..=4 {
        let now = W0 + resend * 3_600;
        publisher.resend(now);
        again.push(named(&session(&mut publisher, now, 8), &ids));
    }
    let w = week(W0);
    assert_eq!(first, [(w, 0, 0), (w, 1, 0)]);
    assert_eq!(
        again,
        [
            vec![(w, 0, 1), (w, 1, 1)],
            vec![(w, 0, 2), (w, 1, 2)],
            vec![(w, 0, 3), (w, 1, 3)],
            vec![],
        ]
    );
}

// @internal
#[test]
fn a_resend_takes_the_previous_week_s_publication_or_a_new_one_in_a_later_week() {
    let ids = ids(1, 4);
    let w = week(W0);
    let mut publisher = Publisher::new(KEY, &body(300, 2));
    session(&mut publisher, W0, 2);
    publisher.resend(W0 + WEEK);
    let previous = named(&session(&mut publisher, W0 + WEEK, 2), &ids);
    let mut older = Publisher::new(KEY, &body(300, 2));
    session(&mut older, W0, 2);
    older.resend(W0 + 2 * WEEK);
    let later = named(&session(&mut older, W0 + 2 * WEEK, 2), &ids);
    assert_eq!((previous, later), (vec![(w, 0, 1)], vec![(w + 2, 0, 0)]));
}

// @internal
#[test]
fn a_spent_publication_of_this_week_is_not_sent_again_but_last_week_s_gives_way_to_a_new_one() {
    let ids = ids(1, 3);
    let w = week(W0);
    let spent = |publisher: &mut Publisher| {
        session(publisher, W0, 2);
        for hour in 1..=3 {
            publisher.resend(W0 + hour * 3_600);
            session(publisher, W0 + hour * 3_600, 2);
        }
    };
    let mut this_week = Publisher::new(KEY, &body(300, 4));
    spent(&mut this_week);
    this_week.resend(W0 + DAY);
    let same_week = named(&session(&mut this_week, W0 + DAY, 2), &ids);
    let mut last_week = Publisher::new(KEY, &body(300, 4));
    spent(&mut last_week);
    last_week.resend(W0 + WEEK);
    let next_week = named(&session(&mut last_week, W0 + WEEK, 2), &ids);
    assert_eq!((same_week, next_week), (vec![], vec![(w + 1, 0, 0)]));
}

#[derive(Clone, Debug)]
enum Step {
    Wait(u64),
    Session(usize),
    Resend,
    Unacknowledged(usize),
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        (1u64..2 * WEEK).prop_map(Step::Wait),
        (0usize..4).prop_map(Step::Session),
        Just(Step::Resend),
        (1usize..4).prop_map(Step::Unacknowledged),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// Any order of waits, sessions, writes the relay never took and
    /// re-sends: no record ID is written twice, every record is one of
    /// four transmissions, and no publication week gets more than four of
    /// any record (so at most three re-sends beyond its first). The bound
    /// is per publication week: the previous week's publication can spend
    /// its last transmissions and then this week's its own, so up to six
    /// extra transmissions can fall in one calendar week.
    // @internal
    #[test]
    fn no_record_id_is_written_twice_and_none_beyond_four_transmissions(
        steps in proptest::collection::vec(step(), 1..40),
        length in 1usize..3_900,
    ) {
        let mut publisher = Publisher::new(KEY, &body(length, 9));
        let records = vauchi_core::notice::content::record_count(length).unwrap();
        let mut now = W0;
        let mut raw: Vec<Record> = Vec::new();
        for step in steps {
            match step {
                Step::Wait(seconds) => now += seconds,
                Step::Session(slots) => raw.extend(session(&mut publisher, now, slots)),
                Step::Resend => publisher.resend(now),
                Step::Unacknowledged(slots) => {
                    publisher.queue_due(now);
                    raw.extend(publisher.write(now, slots));
                }
            }
        }
        let written = named(&raw, &ids(records, week(now) - week(W0) + 2));
        let mut seen = std::collections::HashSet::new();
        for id in &written {
            prop_assert!(seen.insert(*id), "{id:?} written twice");
        }
        let mut per_record: HashMap<(u32, u16), usize> = HashMap::new();
        for (week, index, _) in &written {
            *per_record.entry((*week, *index)).or_default() += 1;
        }
        prop_assert!(per_record.values().all(|count| *count <= usize::from(TRANSMISSIONS)));
    }
}
