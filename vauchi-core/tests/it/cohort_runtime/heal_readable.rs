// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Heal on return, slice 2 (maintainer, 2026-12-03, vauchi/private#1489):
//! R syncs while its contact W is left out of its syncs (awaiting rekey,
//! no verified peer, blocked), so R's cursor passes W's records over. When
//! W is readable again R writes one early refresh toward W, unless W was
//! blocked on any of those syncs: an unblock stays silent (ADR-056).
//! Scope: an empty cohort of R and W, each syncing when the test says and
//! catching up to the newest period when it does.

use vauchi_core::api::{AuthMode, VauchiError, VauchiSyncOutcome};
use vauchi_core::clock::Clock as _;
use vauchi_core::notice::direction::Receiver;
use vauchi_core::storage::NoticeStateKind;

use super::long_absence_heal::settle;
use super::read_cost::Cohort;
use super::review_claims::{Filter, leave_out, take_back};
use super::state_loss_reuse::reused_addresses;
use super::state_loss_world::{ALICE, BOB, World};
use crate::common::signed_gateway::NOW;

const HOUR: u64 = 3_600;
const DAY: u64 = 24 * HOUR;
const WEEK: u64 = 7 * DAY;
const OLD: &str = "w-old@example.invalid";
const RECENT: &str = "w-recent@example.invalid";
const APP_PASSWORD: &str = "correct-horse-battery-staple-app";
const DURESS_PASSWORD: &str = "plum-violin-orbit-meadow-duress";

/// The number of R's newest refresh toward W.
fn newest(cohort: &Cohort) -> u32 {
    cohort.reader_receiver().newest_number()
}

/// R syncs in the minute `at`, catching up; in the next minute when a
/// catch-up before ran past `at`.
fn read_at(cohort: &mut Cohort, at: u64) {
    let next_minute = cohort.now() / 60 * 60 + 60;
    cohort.advance_to(if at > cohort.now() { at } else { next_minute });
    settle(cohort, true);
}

/// Both read at `NOW`; W shows [`OLD`] and R reads it; W changes it to
/// [`RECENT`] at `NOW + 180` and syncs. R has made its first refresh and
/// W has followed it.
fn read_then_changed() -> Cohort {
    let mut cohort = Cohort::new(2, 1);
    cohort.advance_to(NOW);
    settle(&mut cohort, false);
    settle(&mut cohort, true);
    cohort.advance_to(NOW + 60);
    cohort.show(OLD);
    settle(&mut cohort, false);
    read_at(&mut cohort, NOW + 120);
    assert_eq!(cohort.reader_values(), [OLD]);
    cohort.advance_to(NOW + 180);
    cohort.change(OLD, RECENT);
    settle(&mut cohort, false);
    assert_eq!(newest(&cohort), 1);
    cohort
}

/// R syncs once with W left out for `filter` in the minute `at`, then once
/// with W taken back in the next: R's newest refresh after each.
fn left_out_once(cohort: &mut Cohort, filter: Filter, at: u64) -> (u32, u32) {
    let pins = leave_out(cohort, filter);
    read_at(cohort, at);
    let during = newest(cohort);
    take_back(cohort, filter, &pins);
    read_at(cohort, at + 60);
    (during, newest(cohort))
}

/// The first return, for each way W can be left out but a block: one
/// early refresh, a second sync writes no other, and W's next session
/// follows it.
// @internal
#[test]
fn a_contact_readable_again_gets_one_early_refresh_which_the_writer_follows() {
    for filter in [Filter::AwaitingRekey, Filter::NoPeers] {
        let mut cohort = read_then_changed();
        let at = NOW + 240;
        assert_eq!(left_out_once(&mut cohort, filter, at), (1, 2), "{filter:?}");
        read_at(&mut cohort, at + 120);
        assert_eq!(newest(&cohort), 2, "{filter:?}: one, not one a sync");
        cohort.advance_to(at + 180);
        settle(&mut cohort, false);
        assert!(
            cohort.writer_sender().kept_numbers().contains(&2),
            "{filter:?}: W opened on the early refresh: {:?}",
            cohort.writer_sender().kept_numbers()
        );
    }
}

/// End to end with slice 1: after W's next session R holds W's card as
/// it is, the value it passed over while W was left out.
// @internal
#[test]
fn a_contact_readable_again_holds_the_card_after_the_writers_next_session() {
    let mut cohort = read_then_changed();
    let at = NOW + 240;
    assert_eq!(
        left_out_once(&mut cohort, Filter::AwaitingRekey, at),
        (1, 2)
    );
    cohort.advance_to(at + 120);
    settle(&mut cohort, false);
    read_at(&mut cohort, at + 180);
    assert_eq!(cohort.reader_values(), [RECENT]);
}

/// R and W both sync daily, W left out of R's syncs from the first day on,
/// so R passes over W's weekly publication as well; R takes W back `days`
/// after its last refresh, when its weekly one is due and asks to send
/// again (owner, 2026-12-05). R syncs once more a minute later, then W
/// holds two sessions, an hour and two minutes later, R reading after each:
/// R's refresh, its second, and what R holds after each W session.
fn back_after(days: u64) -> (u32, Vec<String>, Vec<String>) {
    let mut cohort = read_then_changed();
    cohort.relay().omit_cohort_cursor_hints();
    let pins = leave_out(&cohort, Filter::NoPeers);
    for day in 1..days {
        cohort.advance_to(NOW + day * DAY);
        settle(&mut cohort, false);
        read_at(&mut cohort, NOW + day * DAY + 60);
    }
    take_back(&cohort, Filter::NoPeers, &pins);
    let back = NOW + days * DAY;
    read_at(&mut cohort, back);
    let made = newest(&cohort);
    read_at(&mut cohort, back + 60);
    cohort.advance_to(back + HOUR);
    settle(&mut cohort, false);
    read_at(&mut cohort, back + HOUR + 60);
    let after_first = cohort.reader_values();
    cohort.advance_to(back + HOUR + 120);
    settle(&mut cohort, false);
    read_at(&mut cohort, back + HOUR + 180);
    (made, after_first, cohort.reader_values())
}

/// The case a timing rule could not heal (Codex consult, 2026-12-05): back
/// 8 or 10 days after the last refresh. W, a day behind, writes on its
/// session's first sync and reads its backlog after it, in syncs that write
/// nothing; it finds R's refresh asking to send again on the last of them.
/// The card goes with W's next write, in its next session.
// @internal
#[test]
fn a_contact_readable_again_a_week_or_more_later_holds_the_card_after_two_writer_sessions() {
    for days in [8, 10] {
        assert_eq!(
            back_after(days),
            (2, vec![OLD.to_owned()], vec![RECENT.to_owned()]),
            "{days}"
        );
    }
}

/// Two returns in one period, W changing its card again between them: the
/// second asks nothing (one request a period), so after W's next session R
/// holds the first change only. The second arrives with W's weekly
/// publication, a period after W published it.
// @internal
#[test]
fn a_second_return_in_the_period_waits_for_the_weekly_publication() {
    const LATER: &str = "w-later@example.invalid";
    let mut cohort = read_then_changed();
    let at = NOW + 240;
    assert_eq!(left_out_once(&mut cohort, Filter::NoPeers, at), (1, 2));
    cohort.advance_to(at + 120);
    settle(&mut cohort, false);
    read_at(&mut cohort, at + 180);
    assert_eq!(cohort.reader_values(), [RECENT], "the first return heals");
    let changed = NOW + DAY;
    cohort.advance_to(changed);
    cohort.change(RECENT, LATER);
    settle(&mut cohort, false);
    assert_eq!(
        left_out_once(&mut cohort, Filter::NoPeers, changed + 60),
        (2, 2),
        "no second request in the period"
    );
    let mut holds = Vec::new();
    for writer_at in [changed + 180, changed + WEEK - HOUR, changed + WEEK + HOUR] {
        cohort.advance_to(writer_at);
        settle(&mut cohort, false);
        read_at(&mut cohort, writer_at + 60);
        holds.push(cohort.reader_values());
    }
    assert_eq!(
        holds,
        [vec![RECENT], vec![RECENT], vec![LATER]]
            .map(|values| values.into_iter().map(str::to_owned).collect::<Vec<_>>())
    );
}

/// R blocks W and unblocks it between two of its syncs, while W is left
/// out awaiting rekey on both: no sync sees the block, so the unblock
/// marks the passed-over pair (maintainer, 2026-12-05). The rule asks for
/// no request after a block.
// @internal
#[test]
fn a_block_and_unblock_between_two_syncs_while_left_out_asks_nothing() {
    let mut cohort = read_then_changed();
    let pins = leave_out(&cohort, Filter::AwaitingRekey);
    read_at(&mut cohort, NOW + 240);
    let id = cohort.writer_at_reader().to_owned();
    cohort.reader.block_contact(&id).unwrap();
    cohort.reader.unblock_contact(&id).unwrap();
    read_at(&mut cohort, NOW + 300);
    take_back(&cohort, Filter::AwaitingRekey, &pins);
    read_at(&mut cohort, NOW + 360);
    assert_eq!(newest(&cohort), 1);
}

/// R blocks W while W is loaded, a sync passes W over with the block in
/// place, and R unblocks before taking W back: the sync marked the
/// interval, so nothing is asked.
// @internal
#[test]
fn a_contact_blocked_while_loaded_and_passed_over_later_asks_nothing() {
    let mut cohort = read_then_changed();
    let id = cohort.writer_at_reader().to_owned();
    cohort.reader.block_contact(&id).unwrap();
    let pins = leave_out(&cohort, Filter::AwaitingRekey);
    read_at(&mut cohort, NOW + 240);
    cohort.reader.unblock_contact(&id).unwrap();
    take_back(&cohort, Filter::AwaitingRekey, &pins);
    read_at(&mut cohort, NOW + 300);
    assert_eq!(newest(&cohort), 1);
}

/// Locks R's notice writer as another process syncing would.
fn writer_held_elsewhere(cohort: &Cohort) -> std::fs::File {
    let mut sidecar = cohort.reader_db().canonicalize().unwrap().into_os_string();
    sidecar.push(".notice-writer");
    let other_process = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&sidecar)
        .unwrap();
    rustix::fs::flock(&other_process, rustix::fs::FlockOperation::LockExclusive).unwrap();
    other_process
}

/// A block is a safety action: while another process holds the notice
/// writer, it is recorded as without heal on return.
// @internal
#[test]
fn a_block_while_another_process_holds_the_notice_writer_is_recorded() {
    let mut cohort = read_then_changed();
    let pins = leave_out(&cohort, Filter::AwaitingRekey);
    read_at(&mut cohort, NOW + 240);
    let id = cohort.writer_at_reader().to_owned();
    let other_process = writer_held_elsewhere(&cohort);
    let blocked = cohort.reader.block_contact(&id);
    let held: Vec<_> = cohort
        .reader
        .list_blocked_contacts()
        .unwrap()
        .iter()
        .map(|contact| contact.id().to_owned())
        .collect();
    drop(other_process);
    assert!(blocked.is_ok(), "{blocked:?}");
    assert_eq!(held, [id]);
    take_back(&cohort, Filter::AwaitingRekey, &pins);
    read_at(&mut cohort, NOW + 300);
    assert_eq!(newest(&cohort), 1, "W blocked is not loaded");
}

/// The unblock marks the passed-over pairs, under the notice writer: while
/// another process holds it, the unblock is refused and W stays blocked. A
/// later unblock marks them, and W's return asks nothing.
// @internal
#[test]
fn an_unblock_while_another_process_holds_the_notice_writer_is_refused() {
    let mut cohort = read_then_changed();
    let pins = leave_out(&cohort, Filter::AwaitingRekey);
    read_at(&mut cohort, NOW + 240);
    let id = cohort.writer_at_reader().to_owned();
    cohort.reader.block_contact(&id).unwrap();
    let other_process = writer_held_elsewhere(&cohort);
    let refused = cohort.reader.unblock_contact(&id);
    let held = cohort.reader.list_blocked_contacts().unwrap().len();
    drop(other_process);
    assert!(
        matches!(refused, Err(VauchiError::InvalidState(_))),
        "{refused:?}"
    );
    assert_eq!(held, 1);
    cohort.reader.unblock_contact(&id).unwrap();
    assert_eq!(cohort.reader.list_blocked_contacts().unwrap().len(), 0);
    take_back(&cohort, Filter::AwaitingRekey, &pins);
    read_at(&mut cohort, NOW + 300);
    assert_eq!(newest(&cohort), 1);
}

/// The owner blocks W on another device and unblocks it there; both items
/// arrive at R between two of its syncs while W is passed over: W's return
/// asks nothing.
// @internal
#[test]
fn a_block_and_unblock_from_another_device_between_two_syncs_ask_nothing() {
    use vauchi_core::sync::SyncItem;
    let mut cohort = read_then_changed();
    let pins = leave_out(&cohort, Filter::AwaitingRekey);
    read_at(&mut cohort, NOW + 240);
    let id = cohort.writer_at_reader().to_owned();
    let at = cohort.now();
    let applied = cohort.reader.apply_sync_items(vec![
        SyncItem::ContactBlocked {
            contact_id: id.clone(),
            timestamp: at,
            wipe_name: None,
        },
        SyncItem::ContactUnblocked {
            contact_id: id,
            timestamp: at,
        },
    ]);
    assert_eq!(applied.unwrap(), 2);
    assert_eq!(cohort.reader.list_blocked_contacts().unwrap().len(), 0);
    take_back(&cohort, Filter::AwaitingRekey, &pins);
    read_at(&mut cohort, NOW + 300);
    assert_eq!(newest(&cohort), 1);
}

/// An unblock of a contact that is not blocked changes nothing: it marks
/// no pair, so W's return asks as without it.
// @internal
#[test]
fn an_unblock_of_a_contact_not_blocked_marks_nothing() {
    let mut cohort = read_then_changed();
    let pins = leave_out(&cohort, Filter::AwaitingRekey);
    read_at(&mut cohort, NOW + 240);
    let id = cohort.writer_at_reader().to_owned();
    cohort.reader.unblock_contact(&id).unwrap();
    take_back(&cohort, Filter::AwaitingRekey, &pins);
    read_at(&mut cohort, NOW + 300);
    assert_eq!(newest(&cohort), 2);
}

/// Under duress the mask profile is in front (ADR-080): a block of W goes
/// to the mask, which does not hold W, and answers as without heal on
/// return. R's own checkpoint is not marked: back in a normal session, W's
/// return asks.
// @internal
#[test]
fn a_block_under_duress_leaves_the_real_return_asking() {
    let mut cohort = read_then_changed();
    cohort.reader.setup_app_password(APP_PASSWORD).unwrap();
    cohort
        .reader
        .setup_duress_password_with_app_password(APP_PASSWORD, DURESS_PASSWORD)
        .unwrap();
    let pins = leave_out(&cohort, Filter::AwaitingRekey);
    read_at(&mut cohort, NOW + 240);
    let id = cohort.writer_at_reader().to_owned();
    assert_eq!(
        cohort.reader.authenticate(DURESS_PASSWORD).unwrap(),
        AuthMode::Duress
    );
    let masked = cohort.reader.block_contact(&id);
    assert!(
        matches!(masked, Err(VauchiError::ContactNotFound(_))),
        "{masked:?}"
    );
    assert_eq!(
        cohort.reader.authenticate(APP_PASSWORD).unwrap(),
        AuthMode::Normal
    );
    take_back(&cohort, Filter::AwaitingRekey, &pins);
    read_at(&mut cohort, NOW + 300);
    assert_eq!(newest(&cohort), 2);
}

/// Under duress an unblock of W goes to the mask too, which does not hold
/// W: R's own W stays blocked. Back in a normal session, R's unblock marks
/// the passed-over pair, and W's return asks nothing.
// @internal
#[test]
fn an_unblock_under_duress_leaves_the_real_block() {
    let mut cohort = read_then_changed();
    cohort.reader.setup_app_password(APP_PASSWORD).unwrap();
    cohort
        .reader
        .setup_duress_password_with_app_password(APP_PASSWORD, DURESS_PASSWORD)
        .unwrap();
    let pins = leave_out(&cohort, Filter::AwaitingRekey);
    read_at(&mut cohort, NOW + 240);
    let id = cohort.writer_at_reader().to_owned();
    cohort.reader.block_contact(&id).unwrap();
    assert_eq!(
        cohort.reader.authenticate(DURESS_PASSWORD).unwrap(),
        AuthMode::Duress
    );
    let masked = cohort.reader.unblock_contact(&id);
    assert!(
        matches!(masked, Err(VauchiError::ContactNotFound(_))),
        "{masked:?}"
    );
    assert_eq!(
        cohort.reader.authenticate(APP_PASSWORD).unwrap(),
        AuthMode::Normal
    );
    assert_eq!(cohort.reader.list_blocked_contacts().unwrap().len(), 1);
    cohort.reader.unblock_contact(&id).unwrap();
    take_back(&cohort, Filter::AwaitingRekey, &pins);
    read_at(&mut cohort, NOW + 300);
    assert_eq!(newest(&cohort), 1);
}

/// A pair left out while R does not sync had nothing passed over: taken
/// back, it is not a return.
// @internal
#[test]
fn a_contact_left_out_while_the_reader_did_not_sync_is_not_a_return() {
    let mut cohort = read_then_changed();
    let pins = leave_out(&cohort, Filter::AwaitingRekey);
    take_back(&cohort, Filter::AwaitingRekey, &pins);
    read_at(&mut cohort, NOW + 240);
    assert_eq!(newest(&cohort), 1);
}

/// One early refresh a period: a second return in the same period writes
/// none; once the weekly refresh is made, a sync with no new interval
/// writes no early one (the return cleared what the interval set); a return
/// in the next period writes one again. W's peers stop verifying for each
/// interval: a rekey marked waiting once and met again cannot be marked
/// waiting again.
// @internal
#[test]
fn a_second_return_in_the_period_writes_none_and_the_next_period_one() {
    let mut cohort = read_then_changed();
    let early = NOW + 240;
    assert_eq!(left_out_once(&mut cohort, Filter::NoPeers, early), (1, 2));
    let again = early + DAY;
    assert_eq!(
        left_out_once(&mut cohort, Filter::NoPeers, again),
        (2, 2),
        "same period"
    );
    let weekly = early + 60 + WEEK + HOUR;
    read_at(&mut cohort, weekly);
    assert_eq!(newest(&cohort), 3, "the weekly refresh");
    read_at(&mut cohort, weekly + 60);
    assert_eq!(newest(&cohort), 3, "no interval since the return");
    assert_eq!(
        left_out_once(&mut cohort, Filter::NoPeers, weekly + 120),
        (3, 4),
        "the next period"
    );
}

/// R syncs once a minute from `at`, W left out for each filter of the step
/// in turn, then twice with W taken back in.
fn intervals(cohort: &mut Cohort, at: u64, steps: &[&[Filter]]) {
    let mut active: Vec<(Filter, vauchi_core::identity::PinnedDeviceKeys)> = Vec::new();
    let mut minute = at;
    for step in steps {
        for filter in *step {
            if !active.iter().any(|(held, _)| held == filter) {
                active.push((*filter, leave_out(cohort, *filter)));
            }
        }
        active.retain(|(held, pins)| {
            let keep = step.contains(held);
            if !keep {
                take_back(cohort, *held, pins);
            }
            keep
        });
        read_at(cohort, minute);
        minute += 60;
    }
    for (held, pins) in &active {
        take_back(cohort, *held, pins);
    }
    read_at(cohort, minute);
    read_at(cohort, minute + 60);
}

/// An unblock writes nothing that is not written today, also when the
/// interval was partly blocked and partly only unreadable, in either order:
/// no early refresh, so W's next session re-sends no body and R holds the
/// value it read before. The same interval with no block heals.
// @internal
#[test]
fn an_unblock_writes_no_early_refresh() {
    use Filter::{AwaitingRekey, Blocked};
    let cases: [(&[&[Filter]], u32, &str); 4] = [
        (&[&[Blocked]], 1, OLD),
        (&[&[AwaitingRekey], &[Blocked]], 1, OLD),
        (&[&[Blocked], &[AwaitingRekey]], 1, OLD),
        (&[&[AwaitingRekey], &[AwaitingRekey]], 2, RECENT),
    ];
    for (steps, expected, holds) in cases {
        let mut cohort = read_then_changed();
        intervals(&mut cohort, NOW + 240, steps);
        assert_eq!(newest(&cohort), expected, "{steps:?}");
        let writer_at = cohort.now() / 60 * 60 + 60;
        cohort.advance_to(writer_at);
        settle(&mut cohort, false);
        read_at(&mut cohort, writer_at + 60);
        assert_eq!(cohort.reader_values(), [holds], "{steps:?}");
    }
}

/// The unblock clears the block it saw: a later interval that is only
/// unreadable is a return again.
// @internal
#[test]
fn after_a_silent_unblock_a_later_unreadable_interval_heals() {
    let mut cohort = read_then_changed();
    let at = NOW + 240;
    assert_eq!(left_out_once(&mut cohort, Filter::Blocked, at), (1, 1));
    assert_eq!(
        left_out_once(&mut cohort, Filter::AwaitingRekey, at + 120),
        (1, 2)
    );
}

/// R's app restarts between W's return and R's next sync: the return is
/// kept and healed once.
// @internal
#[test]
fn a_return_survives_a_restart_before_the_sync_that_heals_it() {
    let mut cohort = read_then_changed();
    let pins = leave_out(&cohort, Filter::AwaitingRekey);
    read_at(&mut cohort, NOW + 240);
    take_back(&cohort, Filter::AwaitingRekey, &pins);
    cohort.reopen_reader();
    read_at(&mut cohort, NOW + 300);
    assert_eq!(newest(&cohort), 2);
    read_at(&mut cohort, NOW + 360);
    assert_eq!(newest(&cohort), 2);
}

/// Alice's newest refresh toward Bob, as her storage holds it.
fn alice_newest(world: &World) -> u32 {
    let bob = *world.engine(BOB).identity().unwrap().device_id();
    let saved = world
        .engine(ALICE)
        .storage()
        .notices()
        .snapshot(world.other_at(ALICE), NoticeStateKind::Receiver, &bob)
        .unwrap();
    Receiver::load(saved.state().unwrap(), world.relays.clock.unix_seconds())
        .unwrap()
        .newest_number()
}

/// Alice reads Bob's notices; Bob is left out of her one sync and taken
/// back. The relay does not confirm the first write of her healing sync:
/// it fails with its plan saved. She restarts and syncs again in the same
/// minute: the plan goes, no second early refresh is made, and no address
/// carries a second, different record.
// @internal
#[test]
fn a_healing_sync_cut_short_writes_its_refresh_once() {
    let mut world = World::met();
    for _ in 0..3 {
        let [alice, bob] = world.round();
        alice.unwrap();
        bob.unwrap();
    }
    assert_eq!(alice_newest(&world), 1);
    let bob = world.other_at(ALICE).to_owned();
    world
        .engine(ALICE)
        .storage()
        .recovery()
        .mark_rekey_pending(&bob)
        .unwrap();
    world.tick(ALICE).unwrap();
    world
        .engine(ALICE)
        .storage()
        .recovery()
        .mark_rekey_met_again(&bob)
        .unwrap();
    let from = world.written[ALICE].len();
    world.relays.outer.queue_ohttp_action(
        "cohort_write",
        serde_json::json!({"status": "ok", "written": "unknown"}),
    );
    let (cut, _) = world.sync_in_place(ALICE);
    assert!(cut.is_err(), "the cut-short sync: {cut:?}");
    assert_eq!(alice_newest(&world), 2, "made and saved with the plan");
    world.with_closed(ALICE, |_| {});
    world.tick(ALICE).unwrap();
    for _ in 0..2 {
        let [alice, bob] = world.round();
        alice.unwrap();
        bob.unwrap();
    }
    assert_eq!(alice_newest(&world), 2);
    let different: Vec<_> = reused_addresses(&world, ALICE, from)
        .into_iter()
        .filter(|reused| reused.contains("a different record"))
        .collect();
    assert_eq!(different, Vec::<String>::new());
}

/// What the relay can tell of one sync of R: every request, in the order it
/// came, with each record by its size and each device key by the order it
/// first came in over the whole trace (`devices`), since keys are drawn
/// afresh for every run; and the sizes of what it served. Of W's sync
/// instead when `reader` is false.
fn relay_visible(
    cohort: &mut Cohort,
    at: u64,
    reader: bool,
    devices: &mut Vec<String>,
) -> Vec<String> {
    cohort.advance_to(at);
    let mark = cohort.relay().ohttp_inner_requests().len();
    let cost = cohort.sync(reader);
    assert!(
        matches!(cost.outcome, Ok(VauchiSyncOutcome::Ok { .. })),
        "{:?}",
        cost.outcome
    );
    let mut seen: Vec<String> = cohort.relay().ohttp_inner_requests()[mark..]
        .iter()
        .map(|bytes| serde_json::from_slice::<serde_json::Value>(bytes).unwrap())
        .map(|mut request| {
            if let Some(record) = request.get_mut("record") {
                *record = record.as_str().map_or(0, str::len).into();
            }
            if let Some(device) = request.get_mut("device") {
                let name = device.as_str().unwrap_or_default().to_owned();
                let known = devices.iter().position(|seen| *seen == name);
                *device = known
                    .unwrap_or_else(|| {
                        devices.push(name);
                        devices.len() - 1
                    })
                    .into();
            }
            request.to_string()
        })
        .collect();
    seen.push(format!(
        "batches {} chunks {} writes {} bytes {} {} {}",
        cost.read.batch_requests,
        cost.read.chunk_requests,
        cost.read.write_requests,
        cost.read.body_bytes,
        cost.read.json_bytes,
        cost.read.chunk_bytes
    ));
    seen
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Session {
    Normal,
    Healing,
    Duress,
    BlockedAndUnblocked,
}

/// R with an app password and a duress password syncs, W left out or not
/// as `session` says; the session that would heal is R's second, under
/// duress for [`Session::Duress`], after R blocked and unblocked W for
/// [`Session::BlockedAndUnblocked`]; W syncs, then R. What the relay saw of
/// each of these syncs from the first one W was left out of, whether W
/// opened on an early refresh, and what R then holds of W's card.
fn sessions_seen(session: Session) -> (Vec<Vec<String>>, bool, Vec<String>) {
    let mut cohort = read_then_changed();
    cohort.reader.setup_app_password(APP_PASSWORD).unwrap();
    cohort
        .reader
        .setup_duress_password_with_app_password(APP_PASSWORD, DURESS_PASSWORD)
        .unwrap();
    let at = NOW + 240;
    let pins = (session != Session::Normal).then(|| leave_out(&cohort, Filter::AwaitingRekey));
    let devices = &mut Vec::new();
    let mut seen = vec![relay_visible(&mut cohort, at, true, devices)];
    if session == Session::BlockedAndUnblocked {
        let id = cohort.writer_at_reader().to_owned();
        cohort.reader.block_contact(&id).unwrap();
        cohort.reader.unblock_contact(&id).unwrap();
    }
    if let Some(pins) = &pins {
        take_back(&cohort, Filter::AwaitingRekey, pins);
    }
    if session == Session::Duress {
        assert_eq!(
            cohort.reader.authenticate(DURESS_PASSWORD).unwrap(),
            AuthMode::Duress
        );
    }
    seen.push(relay_visible(&mut cohort, at + 60, true, devices));
    if session == Session::Duress {
        assert_eq!(
            cohort.reader.authenticate(APP_PASSWORD).unwrap(),
            AuthMode::Normal
        );
    }
    seen.push(relay_visible(&mut cohort, at + 120, false, devices));
    seen.push(relay_visible(&mut cohort, at + 180, true, devices));
    let opened = cohort.writer_sender().kept_numbers().contains(&2);
    (seen, opened, cohort.reader_values())
}

/// The consult of 2026-12-03 (vauchi/private#1489): the relay sees the
/// same of a normal session, a healing one and a healing one under duress
/// of the same shape, and of W's session after it, which re-sends the body
/// in the healing ones. Each healing session did heal: R then holds W's
/// card as it is, which in the normal one it read when W was not left out.
// @internal
#[test]
fn the_relay_sees_the_same_of_a_normal_a_healing_and_a_duress_session() {
    let (normal, normal_opened, normal_holds) = sessions_seen(Session::Normal);
    let (healing, healing_opened, healing_holds) = sessions_seen(Session::Healing);
    let (duress, duress_opened, duress_holds) = sessions_seen(Session::Duress);
    assert_eq!(
        (normal_opened, healing_opened, duress_opened),
        (false, true, true),
        "only the healing sessions wrote an early refresh"
    );
    assert_eq!(
        [normal_holds, healing_holds, duress_holds],
        [[RECENT], [RECENT], [RECENT]]
    );
    assert_eq!(healing, normal);
    assert_eq!(duress, normal);
}

/// A block and unblock while W is passed over: R's session after asks
/// nothing, so W re-sends nothing and R holds what it read before, and the
/// relay sees the same of these syncs as of the normal ones.
// @internal
#[test]
fn the_relay_sees_the_same_of_a_session_after_a_block_and_unblock() {
    let (normal, _, _) = sessions_seen(Session::Normal);
    let (blocked, opened, holds) = sessions_seen(Session::BlockedAndUnblocked);
    assert_eq!((opened, holds), (false, vec![OLD.to_owned()]));
    assert_eq!(blocked, normal);
}
