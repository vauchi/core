// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Heal on return in the notice core (maintainer, 2026-12-03,
//! vauchi/private#1489): a sender that follows a refresh whose predecessor
//! it read more than a period and three days before reports a return, as it
//! does for a refresh with a number above every one read that asks to send
//! again (slice 2, owner 2026-12-05), and a publisher re-sends its body
//! within the bounds of its publication.

use std::collections::HashMap;

use proptest::prelude::*;

use crate::common::notice_pair::*;
use vauchi_core::notice::content::{ID_BYTES, RECORD_BYTES, TRANSMISSIONS, record_id};
use vauchi_core::notice::direction::{RETURN_GAP_SECONDS, Receiver, Sender, week};
use vauchi_core::notice::publish::Publisher;
use vauchi_core::notice::saved::SavedError;

type Record = [u8; RECORD_BYTES];

/// The sender follows the receiver's first refresh a day after it is made,
/// then its second one `gap` after that: what each read reported.
fn returns_after(gap: u64) -> (bool, bool) {
    read_twice(gap, false)
}

/// The same, the second refresh asking to send again or not.
fn read_twice(gap: u64, asking: bool) -> (bool, bool) {
    let mut p = pair();
    let first = p.receiver_session(&[], START);
    let opening = p.sender_session(&first, START + DAY);
    let first_ever = p.sender.take_returned();
    p.receiver_session(&opening, START + 2 * DAY);
    if asking {
        assert!(p.receiver.refresh_for_return(START + WEEK));
    }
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

/// A return is what the refresh says, not how soon it is read (owner,
/// 2026-12-05, vauchi/private#1489): read one second less than a period, a
/// whole period, or a period and three days after the one before, a
/// refresh that asks to send again is a return and one that does not is
/// none.
// @internal
#[test]
fn a_refresh_is_a_return_by_what_it_asks_not_by_how_soon_it_is_read() {
    let gaps = [WEEK - 1, WEEK, RETURN_GAP_SECONDS];
    let seen = |asking: bool| -> Vec<bool> {
        gaps.into_iter()
            .map(|gap| read_twice(gap, asking).1)
            .collect()
    };
    assert_eq!((seen(false), seen(true)), (vec![false; 3], vec![true; 3]));
}

/// The sender sessions of a pair that read the receiver's first refresh
/// and then nothing from it until the receiver comes back `days` after it,
/// readable again, and asks; a publisher re-sends whenever the sender
/// reports a return. What the sender reported and the records written in
/// the session that read the refresh, and the same without the re-send.
fn back_after(days: u64) -> (bool, usize, usize) {
    let written_then = |wired: bool| {
        let mut p = pair();
        let mut publisher = Publisher::new(KEY, &body(900, 6));
        let first = p.receiver_session(&[], START);
        let mut delivered = p.sender_session(&first, START + 3_600);
        session(&mut publisher, START + 3_600, 2);
        p.receiver_session(&delivered, START + 7_200);
        for day in 1..days {
            p.sender_session(&[], START + day * DAY + 3_600);
            session(&mut publisher, START + day * DAY + 3_600, 2);
        }
        let back = START + days * DAY;
        assert!(p.receiver.refresh_for_return(back), "{days}");
        let refresh = p.receiver_session(&[], back);
        delivered = p.sender_session(&refresh, back + 3_600);
        assert_eq!(delivered.len(), 1, "{days}: W opened on it");
        let returned = p.sender.take_returned();
        if wired && returned {
            publisher.resend(back + 3_600);
        }
        (returned, session(&mut publisher, back + 3_600, 8).len())
    };
    let ((returned, wired), (_, unwired)) = (written_then(true), written_then(false));
    (returned, wired, unwired)
}

/// The case a timing rule could not heal (Codex consult, 2026-12-05): the
/// receiver is readable again 7, 8 or 10 days after its last refresh, when
/// the weekly one is due; it asks with that one and the sender re-sends one
/// transmission of each record. At 7 days the sender's weekly publication
/// falls in the same session and carries the body: the re-send adds
/// nothing. At 11 days slice 1's gate fires as well: still one re-send,
/// not two.
// @internal
#[test]
fn a_return_a_week_or_more_after_the_last_refresh_asks_with_the_due_one() {
    let records = vauchi_core::notice::content::record_count(900).unwrap() as usize;
    let seen: Vec<(u64, bool, usize)> = [7, 8, 10, 11]
        .into_iter()
        .map(|days| {
            let (returned, wired, unwired) = back_after(days);
            (days, returned, wired - unwired)
        })
        .collect();
    assert_eq!(
        seen,
        [
            (7, true, 0),
            (8, true, records),
            (10, true, records),
            (11, true, records)
        ]
    );
}

/// A gateway holds the receiver's weekly refresh and releases it with the
/// one made a day later for a return: one return in the session. The
/// weekly one alone is none.
// @internal
#[test]
fn a_refresh_asking_released_with_the_weekly_one_is_one_return() {
    let together = |numbers: usize| {
        let mut p = pair();
        let first = p.receiver_session(&[], START);
        let opening = p.sender_session(&first, START + DAY);
        p.receiver_session(&opening, START + 2 * DAY);
        let mut held = p.receiver_session(&[], START + WEEK);
        if numbers == 2 {
            assert!(p.receiver.refresh_for_return(START + WEEK + DAY));
            held.extend(p.receiver_session(&[], START + WEEK + DAY));
        }
        p.sender_session(&held, START + WEEK + DAY + 3_600);
        assert_eq!(p.receiver.newest_number() as usize, 1 + numbers);
        p.sender.take_returned()
    };
    assert_eq!((together(1), together(2)), (false, true));
}

/// A gateway delivers the receiver's weekly refresh before the one that
/// asked, made a period earlier: the weekly one is no return, and the one
/// that asked, read an hour after it, does nothing: its number is not above
/// every number read. Read after the return gap it is a return by the gap
/// alone, below.
// @internal
#[test]
fn a_refresh_asking_read_an_hour_after_a_higher_number_does_nothing() {
    let mut p = pair();
    let first = p.receiver_session(&[], START);
    let opening = p.sender_session(&first, START + 3_600);
    p.receiver_session(&opening, START + 7_200);
    assert!(p.receiver.refresh_for_return(START + DAY));
    let asking = p.receiver_session(&[], START + DAY);
    let weekly = p.receiver_session(&[], START + DAY + WEEK);
    assert_eq!(p.receiver.newest_number(), 3);
    p.sender_session(&weekly, START + DAY + WEEK + 3_600);
    let after_weekly = p.sender.take_returned();
    assert_eq!(
        p.sender.kept_numbers(),
        [0, 1, 3],
        "W opened on the weekly one"
    );
    p.sender_session(&asking, START + DAY + WEEK + 7_200);
    let after_asking = p.sender.take_returned();
    assert_eq!((after_weekly, after_asking), (false, false));
    p.assert_no_alarm();
}

/// The refresh's public key as a copy of either device reads it at the
/// seed epoch's first address of the week of `now`.
fn seed_refresh_public(p: &Pair, notices: &[Notice], now: u64) -> [u8; 32] {
    let at = vauchi_core::notice::keys::refresh_address(p.copied_seed.control_key(), week(now), 0);
    notices
        .iter()
        .find_map(|notice| {
            let plaintext = vauchi_core::notice::seal::open(&at, notice)?;
            match vauchi_core::notice::record::Record::from_plaintext(&plaintext) {
                Ok(vauchi_core::notice::record::Record::Refresh { refresh_public, .. }) => {
                    Some(refresh_public)
                }
                _ => None,
            }
        })
        .expect("the refresh at the seed epoch's first address")
}

/// A second record under a number already read that differs only in
/// asking to send again: treated as another key or name under a known
/// number is (protocol section 7, step 3): an alarm, and it is followed but
/// asks nothing, its number not being above every number read. Only a
/// holder of the epoch's keys can seal it.
// @internal
#[test]
fn a_record_differing_only_in_asking_under_a_number_read_alarms_and_asks_nothing() {
    use vauchi_core::notice::direction::Alarm;
    let mut p = pair();
    let honest = p.receiver_session(&[], START);
    p.sender_session(&honest, START + 3_600);
    let first = p.sender.take_returned();
    let public = seed_refresh_public(&p, &honest, START);
    let asking = forged_refresh_asking(
        &p.copied_seed,
        (START, 1),
        1,
        public,
        p.copied_seed.id(),
        true,
    );
    p.sender_session(&[asking], START + 7_200);
    assert_eq!(
        (first, p.sender.take_returned(), p.sender.alarms()),
        (false, false, &[Alarm::RefreshConflict][..])
    );
}

/// The receiver back in an epoch it moved to, so each copy of a refresh is
/// sealed in two epochs; it asks once, and its copies go out in two
/// sessions the relay does not acknowledge: four copies of one refresh.
fn four_copies() -> (Pair, Vec<Notice>, u64) {
    let mut p = pair();
    p.faithful_week(START);
    assert_eq!(p.receiver.newest_number(), 1);
    let now = START + 3 * DAY;
    assert!(p.receiver.refresh_for_return(now));
    let mut copies = p.receiver.write(now);
    copies.extend(p.receiver.write(now + 3_600));
    (p, copies, now + 7_200)
}

/// One request is honoured once (Codex consult, 2026-12-05): the copy in
/// the epoch the receiver moved to, then the one in the epoch it left, each
/// in a session of its own, then the second write's two copies, every copy
/// again, and every copy after the sender's state was saved and loaded
/// again (a restart). Only the first session that read it reports a
/// return.
// @internal
#[test]
fn a_refresh_asking_is_honoured_once_whatever_copies_arrive() {
    let (mut p, copies, now) = four_copies();
    assert_eq!(copies.len(), 4);
    let mut returns = Vec::new();
    let sessions = [&copies[..1], &copies[1..2], &copies[2..], &copies[..]];
    for (index, deliver) in sessions.into_iter().enumerate() {
        p.sender_session(deliver, now + index as u64 * 3_600);
        returns.push(p.sender.take_returned());
    }
    let saved = p.sender.save().expect("saved");
    p.sender = vauchi_core::notice::direction::Sender::load(&saved, now + DAY).expect("loaded");
    p.sender_session(&copies, now + DAY);
    returns.push(p.sender.take_returned());
    assert_eq!(returns, [true, false, false, false, false]);
    p.assert_no_alarm();
}

/// The sender's session that followed the request is lost before its state
/// is saved, as when the app dies before the plan commit: the state of the
/// session before is what loads, and the next session follows the request
/// once.
// @internal
#[test]
fn a_session_lost_before_its_commit_follows_the_request_in_the_next_one_once() {
    let (mut p, copies, now) = four_copies();
    let before = p.sender.save().expect("saved");
    p.sender_session(&copies, now);
    let lost = p.sender.take_returned();
    p.sender = vauchi_core::notice::direction::Sender::load(&before, now + 3_600).expect("loaded");
    let mut after = Vec::new();
    for hour in 1..3 {
        p.sender_session(&copies, now + hour * 3_600);
        after.push(p.sender.take_returned());
    }
    assert_eq!((lost, after), (true, vec![true, false]));
}

/// Once the sender has forgotten the refresh read (after twenty weeks), its
/// addresses are no longer watched either: delivered again, the request
/// does nothing.
// @internal
#[test]
fn a_refresh_asking_delivered_after_its_entry_is_forgotten_does_nothing() {
    let (mut p, copies, now) = four_copies();
    p.sender_session(&copies, now);
    assert!(p.sender.take_returned());
    for weeks in 1..=21 {
        p.sender_session(&[], now + weeks * WEEK);
    }
    p.sender_session(&copies, now + 21 * WEEK + 3_600);
    assert!(!p.sender.take_returned());
    p.assert_no_alarm();
}

/// Daily sessions for six weeks, the receiver's in the minute its clock
/// gives for the day and the sender's an hour later by its own: the days on
/// which the sender reported a return. The receiver made a refresh at least
/// every period and three days, and the sender followed the newest.
fn cadence(receiver_clock: impl Fn(u64) -> u64, sender_clock: impl Fn(u64) -> u64) -> Vec<u64> {
    let mut p = pair();
    let mut delivered = Vec::new();
    let mut returns = Vec::new();
    for day in 0..42 {
        let real = START + day * DAY;
        let refreshes = p.receiver_session(&delivered, receiver_clock(real));
        delivered = p.sender_session(&refreshes, sender_clock(real) + 3_600);
        if p.sender.take_returned() {
            returns.push(day);
        }
    }
    assert!(
        p.receiver.newest_number() >= 5,
        "{}",
        p.receiver.newest_number()
    );
    p.assert_healed();
    returns
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]

    /// An ordinary weekly cadence re-sends no body: each device's clock
    /// off by up to three days, and the receiver's set back by up to three
    /// days on any day. `receiver_clock` and `sender_clock` are offsets
    /// from real time; real time starts three days after `START` so a
    /// set-back stays after the pair was made.
    // @internal
    #[test]
    fn a_weekly_cadence_with_skew_or_a_receiver_clock_set_back_is_no_return(
        receiver_skew in 0u64..=3 * DAY,
        sender_skew in 0u64..=3 * DAY,
        set_back in 0u64..=3 * DAY,
        on_day in 1u64..42,
    ) {
        let begin = 3 * DAY;
        let returns = cadence(
            |real| {
                let back = if real >= START + on_day * DAY { set_back } else { 0 };
                real + begin + receiver_skew - back
            },
            |real| real + begin + sender_skew,
        );
        prop_assert_eq!(returns, Vec::<u64>::new());
    }
}

/// The sender's own clock set back two days is no return either.
// @internal
#[test]
fn a_sender_clock_set_back_is_no_return() {
    let back = 2 * DAY;
    let returns = cadence(
        |real| real + 3 * DAY,
        |real| {
            let set_back = if real >= START + 10 * DAY { back } else { 0 };
            real + 3 * DAY - set_back
        },
    );
    assert_eq!(returns, Vec::<u64>::new());
}

/// The sender reads late what a gateway held, or syncs late itself: a
/// day's notices of the receiver reach it `held[day]` days after the day.
/// Daily sessions; the receiver asks for a return where `asks` says and it
/// may; a publisher re-sends whenever the sender reports a return. The days
/// of the returns, the records written, the receiver's newest refresh and
/// how many of its refreshes asked.
fn asked_and_held(asks: &[bool], held: &[u64]) -> (Vec<u64>, Vec<Record>, u32, usize) {
    let mut p = pair();
    let mut publisher = Publisher::new(KEY, &body(900, 5));
    let mut in_transit: Vec<(u64, Vec<Notice>)> = Vec::new();
    let mut answers = Vec::new();
    let mut returns = Vec::new();
    let mut written = Vec::new();
    let mut asked = 0;
    for (day, (asks, held)) in (0u64..).zip(asks.iter().zip(held)) {
        let now = START + day * DAY;
        p.receiver.read(&answers, now);
        if *asks && p.receiver.refresh_for_return(now) {
            asked += 1;
        }
        in_transit.push((day + held, p.receiver.write(now)));
        p.receiver.acknowledge();
        let (due, later): (Vec<_>, Vec<_>) = in_transit.into_iter().partition(|(at, _)| *at <= day);
        in_transit = later;
        let delivered: Vec<Notice> = due.into_iter().flat_map(|(_, notices)| notices).collect();
        answers = p.sender_session(&delivered, now + 3_600);
        if p.sender.take_returned() {
            publisher.resend(now + 3_600);
            returns.push(day);
        }
        written.extend(session(&mut publisher, now + 3_600, 2));
    }
    (returns, written, p.receiver.newest_number(), asked)
}

/// No record ID twice, and no record of a publication beyond its four
/// transmissions.
fn within_the_cap(written: &[Record], weeks: u32) -> Result<(), TestCaseError> {
    let records = vauchi_core::notice::content::record_count(900).unwrap();
    let written = named(written, &ids_from(START, records, weeks));
    let mut seen = std::collections::HashSet::new();
    let mut per_record: HashMap<(u32, u16), usize> = HashMap::new();
    for id @ (week, index, _) in &written {
        prop_assert!(seen.insert(*id), "{id:?} written twice");
        *per_record.entry((*week, *index)).or_default() += 1;
    }
    prop_assert!(
        per_record
            .values()
            .all(|count| *count <= usize::from(TRANSMISSIONS))
    );
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]

    /// Returns on any days over six weeks, delivered at once: each refresh
    /// that asked is a return and every return is one, at least a period
    /// apart, so one extra transmission a period per group for this
    /// receiver, within the publications' cap.
    // @internal
    #[test]
    fn asking_costs_one_return_a_period(
        asks in proptest::collection::vec(any::<bool>(), 42),
    ) {
        let (returns, written, _, asked) = asked_and_held(&asks, &[0; 42]);
        prop_assert_eq!(returns.len(), asked);
        prop_assert!(returns.windows(2).all(|pair| pair[1] - pair[0] >= 7), "{returns:?}");
        within_the_cap(&written, 8)?;
    }

    /// The same with a gateway holding each day's notices up to three days,
    /// or a sender that syncs as late; `hostile` makes the receiver ask at
    /// every session, so every refresh after its first asks: each return
    /// needs a refresh number read for the first time, and the
    /// publications' cap holds.
    // @internal
    #[test]
    fn a_gateway_holding_refreshes_stays_within_the_publications_cap(
        asks in proptest::collection::vec(any::<bool>(), 42),
        held in proptest::collection::vec(0u64..4, 42),
        hostile in any::<bool>(),
    ) {
        let asks = if hostile { vec![true; 42] } else { asks };
        let (returns, written, newest, asked) = asked_and_held(&asks, &held);
        prop_assert!(returns.len() <= asked, "{returns:?} of {asked}");
        prop_assert!(!hostile || asked as u32 == newest - 1, "{asked} of {newest}");
        within_the_cap(&written, 8)?;
    }

    /// An ordinary weekly cadence with the sender reading each day's
    /// notices 0 to 3 days late re-sends nothing (the jitter a timing rule
    /// turned into returns, 2026-12-05).
    // @internal
    #[test]
    fn a_weekly_cadence_read_late_by_the_sender_is_no_return(
        held in proptest::collection::vec(0u64..4, 42),
    ) {
        let (returns, _, newest, _) = asked_and_held(&[false; 42], &held);
        prop_assert!(newest >= 5, "{newest}");
        prop_assert_eq!(returns, Vec::<u64>::new());
    }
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
    ids_from(W0, records, weeks)
}

fn ids_from(from: u64, records: u16, weeks: u32) -> HashMap<[u8; ID_BYTES], (u32, u16, u8)> {
    let first = week(from);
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

/// Format 9 (review F1, red-team F1 of vauchi/private#1489): a refresh made
/// or read keeps whether it asks to send again, so a direction saved under
/// format 8, the layout without that field, is refused as an earlier format
/// and never read with the new one.
// @internal
#[test]
fn a_direction_saved_before_refreshes_asked_to_send_again_is_refused() {
    let mut p = pair();
    let first = p.receiver_session(&[], START);
    p.sender_session(&first, START + 3_600);
    let mut receiver = p.receiver.save().expect("saved").to_vec();
    let mut sender = p.sender.save().expect("saved").to_vec();
    let loaded = (
        Receiver::load(&receiver, START + 7_200).is_ok(),
        Sender::load(&sender, START + 7_200).is_ok(),
    );
    receiver[1] = 8;
    sender[1] = 8;
    assert_eq!(
        (
            loaded,
            Receiver::load(&receiver, START + 7_200).err(),
            Sender::load(&sender, START + 7_200).err()
        ),
        ((true, true), Some(SavedError), Some(SavedError))
    );
}

/// Red-team F5 of vauchi/private#1489: a refresh that asks to send again,
/// of which no copy was written before the weekly one is due, is replaced
/// by the weekly one, which asks in its place.
// @internal
#[test]
fn the_weekly_refresh_asks_in_place_of_one_that_asked_and_was_never_written() {
    let mut p = pair();
    let first = p.receiver_session(&[], START);
    let opening = p.sender_session(&first, START + 3_600);
    p.receiver_session(&opening, START + 7_200);
    assert!(p.receiver.refresh_for_return(START + DAY));
    assert_eq!(
        p.receiver.write_within(START + DAY, 0),
        Vec::<Notice>::new()
    );
    let weekly = p.receiver.write(START + DAY + WEEK);
    p.sender_session(&weekly, START + DAY + WEEK);
    assert_eq!(
        (p.receiver.newest_number(), p.sender.take_returned()),
        (3, true)
    );
}

/// Review F7 of vauchi/private#1489: read more than `RETURN_GAP_SECONDS`
/// after the last refresh read, a refresh below a number already read is a
/// return by slice 1's gap, asking or not: the flag adds nothing to it.
// @internal
#[test]
fn a_refresh_below_a_number_read_is_a_return_after_the_gap_asking_or_not() {
    let late_lower = |asking: bool| {
        let mut p = pair();
        let first = p.receiver_session(&[], START);
        let opening = p.sender_session(&first, START + 3_600);
        p.receiver_session(&opening, START + 7_200);
        let made = if asking { START + DAY } else { START + WEEK };
        if asking {
            assert!(p.receiver.refresh_for_return(made));
        }
        let lower = p.receiver_session(&[], made);
        let higher = p.receiver_session(&[], made + WEEK);
        let read_higher = made + WEEK + 3_600;
        p.sender_session(&higher, read_higher);
        p.sender.take_returned();
        p.sender_session(&lower, read_higher + RETURN_GAP_SECONDS + 1);
        (p.receiver.newest_number(), p.sender.take_returned())
    };
    assert_eq!(
        (late_lower(true), late_lower(false)),
        ((3, true), (3, true))
    );
}
