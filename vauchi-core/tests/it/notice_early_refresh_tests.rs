// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Heal on return, slice 2, in the notice core (maintainer, 2026-12-03,
//! vauchi/private#1489): a receiver whose contact is readable again makes
//! a refresh that asks to send the bodies again (owner, 2026-12-05), early
//! or the weekly one when it is due, at most one such a period.
//! The formal model's `RefreshRate` and `RefreshAddressCap`
//! (`NoticeRecovery.tla`, vauchi/private!4365) as tests, with what the
//! model does not combine: alarm re-sends, and daily sessions with a clock
//! set back.

use std::collections::BTreeSet;

use proptest::prelude::*;

use crate::common::notice_pair::*;
use vauchi_core::notice::direction::{ATTEMPTS, Receiver, week};
use vauchi_core::notice::keys::refresh_address;
use vauchi_core::notice::record::Record;
use vauchi_core::notice::saved::SavedError;
use vauchi_core::notice::seal::open;

const HOUR: u64 = 3_600;

/// The attempt and refresh number of `notice` if it is a refresh copy at one
/// of the seed epoch's addresses in the week of `now`.
fn seed_copy(p: &Pair, notice: &Notice, now: u64) -> Option<(u8, u32)> {
    seed_refresh(p, notice, now).map(|(attempt, number, _)| (attempt, number))
}

/// The same, and whether the copy asks to send again.
fn seed_refresh(p: &Pair, notice: &Notice, now: u64) -> Option<(u8, u32, bool)> {
    (0..ATTEMPTS).find_map(|attempt| {
        let at = refresh_address(p.copied_seed.control_key(), week(now), attempt);
        let plaintext = open(&at, notice)?;
        match Record::from_plaintext(&plaintext) {
            Ok(Record::Refresh {
                number, send_again, ..
            }) => Some((attempt, number, send_again)),
            _ => None,
        }
    })
}

fn seed_copies(p: &Pair, written: &[Notice], now: u64) -> Vec<Option<(u8, u32)>> {
    written
        .iter()
        .map(|notice| seed_copy(p, notice, now))
        .collect()
}

// @internal
#[test]
fn an_early_refresh_is_made_before_the_weekly_one_is_due_and_answered_like_one() {
    let mut p = pair();
    let weekly = p.receiver_session(&[], START);
    let now = START + DAY;
    assert!(p.receiver.refresh_for_return(now));
    assert_eq!(p.receiver.newest_number(), 2);
    let written = p.receiver.write(now);
    assert_eq!(seed_copies(&p, &written, now), [Some((1, 2))]);
    let asks = |copies: &[Notice]| -> Vec<bool> {
        copies
            .iter()
            .filter_map(|notice| seed_refresh(&p, notice, now).map(|(.., again)| again))
            .collect()
    };
    assert_eq!((asks(&weekly), asks(&written)), (vec![false], vec![true]));
    let opening = p.sender_session(&written, now + HOUR);
    assert_eq!(opening.len(), 1, "the sender opens on the early refresh");
    p.assert_no_alarm();
}

/// None before a first refresh; once the weekly one is due, the weekly one
/// is made now and asks to send again (owner, 2026-12-05: a contact
/// readable again 7 days or more after the last refresh is healed too).
// @internal
#[test]
fn no_refresh_for_a_return_before_a_first_one_and_the_due_one_asks_once_due() {
    let mut first = pair();
    assert!(!first.receiver.refresh_for_return(START));
    assert_eq!(first.receiver.newest_number(), 0);

    let mut due = pair();
    due.receiver_session(&[], START);
    assert!(due.receiver.refresh_for_return(START + WEEK));
    assert_eq!(due.receiver.newest_number(), 2, "the weekly one, now");
    let written = due.receiver.write(START + WEEK);
    assert_eq!(
        written
            .iter()
            .map(|notice| seed_refresh(&due, notice, START + WEEK))
            .collect::<Vec<_>>(),
        [Some((0, 2, true))]
    );
    assert_eq!(due.receiver.newest_number(), 2, "no second one");

    let mut not_due = pair();
    not_due.receiver_session(&[], START);
    assert!(not_due.receiver.refresh_for_return(START + WEEK - 1));
    assert_eq!(not_due.receiver.newest_number(), 2);
}

// @internal
#[test]
fn one_early_refresh_a_period() {
    let mut p = pair();
    p.receiver_session(&[], START);
    let early = START + DAY;
    assert!(p.receiver.refresh_for_return(early));
    p.receiver_session(&[], early);
    assert!(!p.receiver.refresh_for_return(early + DAY), "same period");
    assert!(
        !p.receiver.refresh_for_return(early + WEEK - 1),
        "a second short"
    );
    p.receiver_session(&[], early + WEEK);
    assert_eq!(p.receiver.newest_number(), 3, "the weekly one");
    assert!(
        p.receiver.refresh_for_return(early + WEEK + 1),
        "the next period"
    );
    assert_eq!(p.receiver.newest_number(), 4);
}

/// The relay's receipt for a write made before an early refresh: it was
/// for the copies of the refresh before, so the early one is still written
/// next (review F4 of vauchi/private#1489).
// @internal
#[test]
fn a_receipt_for_a_write_before_an_early_refresh_leaves_it_to_write() {
    let mut p = pair();
    let first = p.receiver.write(START);
    assert_eq!(seed_copies(&p, &first, START), [Some((0, 1))]);
    assert!(p.receiver.refresh_for_return(START + 1));
    p.receiver.acknowledge();
    let next = p.receiver.write(START + 2);
    assert_eq!(seed_copies(&p, &next, START + 2), [Some((1, 2))]);
}

/// A receiver whose newest refresh, made at `START`, is numbered `number`:
/// its saved refresh 1 with the number rewritten in the saved encoding.
fn numbered(number: u32) -> Receiver {
    let mut p = pair();
    let written = p.receiver.write(START);
    let at = refresh_address(p.copied_seed.control_key(), week(START), 0);
    let plaintext = written.iter().find_map(|notice| open(&at, notice));
    let Ok(Record::Refresh { refresh_public, .. }) =
        Record::from_plaintext(&plaintext.expect("the seed copy"))
    else {
        panic!("refresh 1 is a refresh record");
    };
    let saved = p.receiver.save().expect("saved").to_vec();
    let first: Vec<u8> = [&[1u8][..], &refresh_public].concat();
    let position = saved
        .windows(first.len())
        .position(|window| window == first)
        .expect("refresh 1 in the saved receiver");
    let mut varint = Vec::new();
    let mut rest = number;
    while rest >= 0x80 {
        varint.push(rest.to_le_bytes()[0] | 0x80);
        rest >>= 7;
    }
    varint.push(rest.to_le_bytes()[0]);
    let forged = [&saved[..position], &varint, &saved[position + 1..]].concat();
    Receiver::load(&forged, START).expect("the renumbered receiver loads")
}

/// Review F6 of vauchi/private#1489: with the numbers spent, no early
/// refresh is made, and none is reported made.
// @internal
#[test]
fn at_the_last_refresh_number_no_early_refresh_is_reported_made() {
    let mut below = numbered(u32::MAX - 1);
    assert!(below.refresh_for_return(START + DAY));
    assert_eq!(below.newest_number(), u32::MAX);
    let mut last = numbered(u32::MAX);
    assert!(!last.refresh_for_return(START + DAY));
    assert_eq!(last.newest_number(), u32::MAX);
}

/// The week's four addresses in the seed epoch spent by copies the relay
/// never took: an early refresh made then takes no fifth and is written at
/// the next week's first address, as any copy cut by the cap is (protocol
/// section 8; the orchestrator's default on vauchi/private#1489).
// @internal
#[test]
fn with_the_weeks_addresses_spent_an_early_refresh_waits_for_the_next_week() {
    let mut p = pair();
    let mut spent = Vec::new();
    for hour in 0..4 {
        spent.extend(p.receiver.write(START + hour * HOUR));
    }
    assert_eq!(
        seed_copies(&p, &spent, START),
        [Some((0, 1)), Some((1, 1)), Some((2, 1)), Some((3, 1))]
    );
    let now = START + 4 * HOUR;
    assert!(p.receiver.refresh_for_return(now));
    assert_eq!(p.receiver.wants(now), 0);
    assert_eq!(p.receiver.write(now), Vec::<Notice>::new());
    let next_week = (u64::from(week(START)) + 1) * WEEK;
    let copies = p.receiver.write(next_week);
    assert_eq!(seed_copies(&p, &copies, next_week), [Some((0, 2))]);
}

/// Protocol section 1: a clock set back pulls every stored time back to
/// it, the last early refresh's as the newest refresh's. Unpulled, the
/// early refresh's stamp would stay ahead of the clock and refuse the next
/// one until the clock passed it plus a period.
// @internal
#[test]
fn a_clock_set_back_pulls_the_last_early_refresh_back_to_it() {
    let mut p = pair();
    p.receiver_session(&[], START);
    let early = START + 2 * DAY;
    assert!(p.receiver.refresh_for_return(early));
    p.receiver_session(&[], early);
    let back = early - 3 * DAY;
    assert_eq!(p.receiver_session(&[], back), Vec::<Notice>::new());
    p.receiver_session(&[], back + WEEK);
    assert_eq!(
        p.receiver.newest_number(),
        3,
        "weekly, from the pulled-back stamp"
    );
    assert!(p.receiver.refresh_for_return(back + WEEK + DAY));
    assert_eq!(p.receiver.newest_number(), 4);
}

/// New saved state, the last early refresh's time: `refresh_for_return`
/// sets it, every session pulls it back to a clock set back (above), and it is
/// never cleared, only aged. Where an upgrade finds it absent, in a
/// receiver saved under format 7, the receiver is refused, never read as
/// "no early refresh made"; the runtime refuses such a profile for a reset
/// with the rest of its notice state (vauchi/private#1492).
// @internal
#[test]
fn a_receiver_saved_before_early_refreshes_existed_is_refused() {
    let mut p = pair();
    p.receiver_session(&[], START);
    let mut saved = p.receiver.save().expect("saved").to_vec();
    assert!(Receiver::load(&saved, START).is_ok());
    saved[1] = 7;
    assert_eq!(Receiver::load(&saved, START).err(), Some(SavedError));
}

/// When each refresh was made, in real time, over sessions that each wait,
/// ask for an early refresh or not, write, take the relay's receipt or not,
/// and run with the receiver's clock behind real time by the step's skew.
fn made_in_real_time(steps: &[(u64, bool, bool, u64)]) -> Vec<u64> {
    let mut p = pair();
    let mut real = START + 3 * DAY;
    let mut made = Vec::new();
    for &(wait, early, acknowledged, skew) in steps {
        real += wait;
        let now = real - skew;
        if early {
            p.receiver.refresh_for_return(now);
        }
        p.receiver.write(now);
        if acknowledged {
            p.receiver.acknowledge();
        }
        while made.len() < p.receiver.newest_number() as usize {
            made.push(real);
        }
    }
    made
}

/// The most refreshes made within one period of real time.
fn most_in_a_period(made: &[u64]) -> usize {
    made.iter()
        .map(|&at| {
            made.iter()
                .filter(|&&other| other <= at && other + WEEK > at)
                .count()
        })
        .max()
        .unwrap_or(0)
}

/// The limit the property below states, reached: refresh 1 and an early
/// one, a clock set back three days that pulls both stamps back, and the
/// clock corrected four days later, when the weekly one is due again and
/// an early one allowed again.
// @internal
#[test]
fn a_clock_set_back_and_corrected_brings_four_refreshes_into_four_days() {
    let mut p = pair();
    p.receiver_session(&[], START);
    assert!(p.receiver.refresh_for_return(START + 60));
    p.receiver_session(&[], START + 60);
    p.receiver_session(&[], START + 120 - 3 * DAY);
    assert_eq!(p.receiver.newest_number(), 2);
    let corrected = START + 120 + 4 * DAY;
    p.receiver_session(&[], corrected);
    assert_eq!(
        p.receiver.newest_number(),
        3,
        "the weekly one, four days on"
    );
    assert!(p.receiver.refresh_for_return(corrected + 60));
    assert_eq!(p.receiver.newest_number(), 4);
}

/// New saved state, whether a refresh asks to send again: set when the
/// refresh is made for a return, kept with it, so a copy written after a
/// restart asks too, and gone with it: the next refresh, made weekly, asks
/// nothing.
// @internal
#[test]
fn a_refresh_asking_asks_in_every_copy_after_a_restart_and_the_next_one_does_not() {
    let mut p = pair();
    p.receiver_session(&[], START);
    let now = START + DAY;
    assert!(p.receiver.refresh_for_return(now));
    let before = p.receiver.write(now);
    let saved = p.receiver.save().expect("saved");
    p.receiver = Receiver::load(&saved, now + HOUR).expect("loaded");
    let after = p.receiver_session(&[], now + HOUR);
    let weekly = p.receiver_session(&[], now + WEEK);
    let asks = |copies: &[Notice], at: u64| -> Vec<(u32, bool)> {
        copies
            .iter()
            .filter_map(|notice| {
                seed_refresh(&p, notice, at).map(|(_, number, again)| (number, again))
            })
            .collect()
    };
    assert_eq!(
        (
            asks(&before, now),
            asks(&after, now + HOUR),
            asks(&weekly, now + WEEK)
        ),
        (vec![(2, true)], vec![(2, true)], vec![(3, false)])
    );
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// `RefreshRate`: whatever the sessions, early requests, writes the
    /// relay never took and clocks set back by three days again and again,
    /// never corrected, no period of real time holds more than two refreshes
    /// made, the weekly one and one early one.
    // @internal
    #[test]
    fn at_most_two_refreshes_are_made_in_any_period(
        steps in prop::collection::vec((0u64..3 * DAY, any::<bool>(), any::<bool>(), 0u8..8), 1..60),
    ) {
        let mut skew = 0u64;
        let steps: Vec<_> = steps
            .into_iter()
            .map(|(wait, early, acknowledged, set_back)| {
                if set_back == 0 {
                    skew += 3 * DAY;
                }
                (wait, early, acknowledged, skew)
            })
            .collect();
        let made = made_in_real_time(&steps);
        prop_assert!(most_in_a_period(&made) <= 2, "{made:?}");
    }

    /// `RefreshRate` holds on the receiver's clock. A clock set back and
    /// then corrected brings each refresh up to the set-back early, the
    /// weekly one as the early one, so with section A's three days a period
    /// of real time holds at most four: two weekly ones at least four days
    /// apart and two early ones (review F3 and red-team F4 of
    /// vauchi/private#1489; the case below reaches four).
    // @internal
    #[test]
    fn with_a_clock_set_back_and_corrected_at_most_four_refreshes_are_made_in_any_period(
        steps in prop::collection::vec((0u64..3 * DAY, any::<bool>(), any::<bool>(), 0u64..=3 * DAY), 1..80),
    ) {
        let made = made_in_real_time(&steps);
        prop_assert!(most_in_a_period(&made) <= 4, "{made:?}");
    }

    /// `RefreshAddressCap` with alarm re-sends, which the model does not
    /// combine with an early refresh: every copy is at one of the four
    /// addresses of its epoch and week, and none is written twice.
    // @internal
    #[test]
    fn alarm_re_sends_and_early_refreshes_share_four_addresses_a_week(
        steps in prop::collection::vec((0u64..2 * DAY, 0u8..4), 1..40),
    ) {
        let mut p = pair();
        let mut now = START;
        let mut used = BTreeSet::new();
        for (wait, action) in steps {
            now += wait;
            match action {
                0 => {
                    p.receiver.refresh_for_return(now);
                }
                1 => {
                    let number = p.receiver.newest_number() + 1;
                    let forged = forged_opening(&p.copied_seed, 0, number, [0; 8], [0; 16]);
                    p.receiver.read(&[forged], now);
                }
                _ => {}
            }
            let written = p.receiver.write(now);
            if action == 2 {
                p.receiver.acknowledge();
            }
            for notice in &written {
                let copy = seed_copy(&p, notice, now);
                prop_assert!(copy.is_some(), "a copy outside the week's four addresses");
                let (attempt, _) = copy.unwrap_or_default();
                prop_assert!(used.insert((week(now), attempt)), "an address written twice");
            }
        }
    }
}

/// The property above meets an alarm: a forged opening on a number not
/// issued. With the newest refresh's copy taken by the relay the alarm
/// writes nothing more in that epoch; with it still waiting the re-send
/// takes the week's next address, as before. Either way the early refresh
/// after it takes the address after that.
// @internal
#[test]
fn an_alarm_and_an_early_refresh_take_the_weeks_addresses_in_turn() {
    use vauchi_core::notice::direction::Alarm;
    for (acknowledged, alarm_copies, early_copy) in [
        (true, vec![], Some((1, 2))),
        (false, vec![Some((1, 1))], Some((2, 2))),
    ] {
        let mut p = pair();
        let first = p.receiver.write(START);
        assert_eq!(seed_copies(&p, &first, START), [Some((0, 1))]);
        if acknowledged {
            p.receiver.acknowledge();
        }
        let forged = forged_opening(&p.copied_seed, 0, 2, [0; 8], [0; 16]);
        p.receiver.read(&[forged], START + HOUR);
        assert_eq!(p.receiver.alarms(), &[Alarm::OpeningOnNumberNotIssued]);
        let again = p.receiver.write(START + HOUR);
        assert_eq!(
            seed_copies(&p, &again, START),
            alarm_copies,
            "{acknowledged}"
        );
        assert!(p.receiver.refresh_for_return(START + 2 * HOUR));
        let early = p.receiver.write(START + 2 * HOUR);
        assert_eq!(
            seed_copies(&p, &early, START),
            [early_copy],
            "{acknowledged}"
        );
    }
}
