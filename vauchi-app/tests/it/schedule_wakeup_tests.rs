// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Option C wakeup scheduling (ADR-044 Am2a): core owns *when* the app
//! heartbeat is due — `on_wakeup` runs due work and emits the next
//! `Command::ScheduleWakeup`; the humble shell owns only the platform wakeup
//! mechanism (desktop interval / iOS BGAppRefreshTask / Android WorkManager).

use vauchi_app::ui::AppEngine;
use vauchi_core::Command;
use vauchi_core::api::Vauchi;

fn engine_with_identity() -> AppEngine {
    let mut vauchi = Vauchi::in_memory().unwrap();
    vauchi.create_identity("Alice").unwrap();
    AppEngine::new(vauchi)
}

/// `on_wakeup` runs due work and emits exactly one `ScheduleWakeup` with a sane
/// window, so the shell can re-arm. The frontend bootstraps the loop by calling
/// it once at launch.
// @internal
#[test]
fn on_wakeup_emits_a_schedule_wakeup_command() {
    let mut engine = engine_with_identity();
    let _notifications = engine.on_wakeup();

    let cmds = engine.drain_pending_commands();
    let scheduled: Vec<_> = cmds
        .iter()
        .filter(|c| matches!(c, Command::ScheduleWakeup { .. }))
        .collect();
    assert_eq!(
        scheduled.len(),
        1,
        "on_wakeup must emit exactly one ScheduleWakeup, got {cmds:?}"
    );
    if let Command::ScheduleWakeup {
        earliest_secs,
        deadline_secs,
        min_interval_secs,
        ..
    } = scheduled[0]
    {
        assert!(
            earliest_secs <= deadline_secs,
            "earliest ({earliest_secs}) must not exceed deadline ({deadline_secs})"
        );
        assert!(*min_interval_secs > 0, "min_interval must be positive");
    }
}

/// Idempotent: a second wake emits its own single reschedule (no accumulation
/// beyond one-per-call), so delayed / coalesced / repeated wakes stay safe.
// @internal
#[test]
fn on_wakeup_reschedules_once_per_call() {
    let mut engine = engine_with_identity();
    engine.on_wakeup();
    let _ = engine.drain_pending_commands();

    engine.on_wakeup();
    let cmds = engine.drain_pending_commands();
    let count = cmds
        .iter()
        .filter(|c| matches!(c, Command::ScheduleWakeup { .. }))
        .count();
    assert_eq!(count, 1, "each on_wakeup emits exactly one reschedule");
}

/// A live Hover/Glance exchange is driven entirely by this heartbeat:
/// `advance_multi_stage_session` runs inside `poll_notifications`, which only
/// runs on wakeup. At the idle 30 s cadence the QR advances once every 30 s
/// while the protocol is built for a ~300 ms frame — device-observed as one
/// `[MSX] tx` against 110 camera decodes, 40 peer INITs dropped before our own
/// QR existed, and 43 s from "Exchange started" to any state change
/// (2026-08-19 Hover run).
// @internal
#[test]
fn an_active_exchange_schedules_a_far_shorter_wakeup_than_the_idle_heartbeat() {
    let mut idle = engine_with_identity();
    let _ = idle.on_wakeup();
    let idle_secs = first_wakeup_earliest_secs(&mut idle);

    let mut exchanging = engine_with_identity();
    exchanging.ensure_multi_stage_session(vauchi_core::exchange::mode::ExchangeMode::Hover);
    assert!(
        exchanging.multi_stage_session_active(),
        "precondition: a multi-stage session is live"
    );
    let _ = exchanging.on_wakeup();
    let active_secs = first_wakeup_earliest_secs(&mut exchanging);

    assert_eq!(idle_secs, 30, "the idle heartbeat is unchanged");
    assert!(
        active_secs <= 1,
        "a live exchange must be driven at least once a second, got {active_secs}s \
         (the QR frame it advances is designed to show for ~300ms)"
    );

    // Whole seconds cannot express the frame dwell, so the sub-second field is
    // what actually fixes the cadence; a shell reading only `earliest_secs`
    // still gets a working, if coarser, exchange.
    let idle_millis = first_wakeup_earliest_millis(&mut engine_with_identity());
    assert_eq!(
        idle_millis, None,
        "the idle heartbeat needs no sub-second precision"
    );

    let mut exchanging2 = engine_with_identity();
    exchanging2.ensure_multi_stage_session(vauchi_core::exchange::mode::ExchangeMode::Hover);
    let _ = exchanging2.on_wakeup();
    let active_millis =
        first_wakeup_earliest_millis_from(&mut exchanging2).expect("a live exchange names its ms");
    // With no peer heard yet the session sweeps its layouts: a ~100ms dwell
    // with ±20% jitter. Settled frames carry their stage's 300–400ms.
    assert!(
        (80..=500).contains(&active_millis),
        "a live exchange must be driven at its frame dwell (80–500ms), got {active_millis}ms"
    );
}

fn first_wakeup_earliest_millis(engine: &mut AppEngine) -> Option<u32> {
    let _ = engine.on_wakeup();
    first_wakeup_earliest_millis_from(engine)
}

fn first_wakeup_earliest_millis_from(engine: &mut AppEngine) -> Option<u32> {
    engine
        .drain_pending_commands()
        .into_iter()
        .find_map(|c| match c {
            Command::ScheduleWakeup {
                earliest_millis, ..
            } => Some(earliest_millis),
            _ => None,
        })
        .expect("a ScheduleWakeup is emitted")
}

fn first_wakeup_earliest_secs(engine: &mut AppEngine) -> u32 {
    engine
        .drain_pending_commands()
        .into_iter()
        .find_map(|c| match c {
            Command::ScheduleWakeup { earliest_secs, .. } => Some(earliest_secs),
            _ => None,
        })
        .expect("a ScheduleWakeup is emitted")
}

/// Opening the exchange screen must produce our QR immediately, not on the
/// next heartbeat. Until it exists we are still `Idle`, and `handle_init`
/// accepts a peer INIT only while `Advertising` — so every peer frame decoded
/// in the meantime is discarded. Device-measured at 29.1 s from
/// "Exchange started" to the first QR, during which 40 peer INITs were thrown
/// away (2026-08-19 Hover run).
// @internal
#[test]
fn starting_an_exchange_builds_our_qr_without_waiting_for_a_heartbeat() {
    let mut engine = engine_with_identity();
    engine.ensure_multi_stage_session(vauchi_core::exchange::mode::ExchangeMode::Hover);

    assert_eq!(
        engine.multi_stage_phase(),
        Some(vauchi_app::orchestrator::multi_stage_machine::MultiStagePhase::Advertising),
        "a session must be advertising as soon as it is created — anything \
         earlier means peer INITs are being dropped"
    );
}

/// The sub-second interval has to survive serialisation to reach a shell.
/// On device the Pixel advanced its display every 2–4 seconds while core was
/// asking for ~300 ms, and the field being absent or renamed on the wire is
/// the first thing that could explain it
/// (2026-08-19, `2026-08-18-hover-transfer-stalls-on-the-last-chunk`).
// @internal
#[test]
fn the_sub_second_wakeup_survives_json() {
    let mut engine = engine_with_identity();
    engine.ensure_multi_stage_session(vauchi_core::exchange::mode::ExchangeMode::Hover);
    let _ = engine.on_wakeup();
    let scheduled = engine
        .drain_pending_commands()
        .into_iter()
        .find(|c| matches!(c, Command::ScheduleWakeup { .. }))
        .expect("a ScheduleWakeup is emitted");

    let json = serde_json::to_string(&scheduled).expect("serialises");
    assert!(
        json.contains("earliest_millis"),
        "the shell keys on `earliest_millis`; got {json}"
    );
    let parsed: serde_json::Value = serde_json::from_str(&json).expect("parses");
    let millis = parsed
        .pointer("/ScheduleWakeup/earliest_millis")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or_else(|| panic!("no sub-second interval in {json}"));
    assert!(
        (80..=500).contains(&millis),
        "a live exchange must ask for its frame dwell, got {millis}ms"
    );
}

/// A live Link session is a relay rendezvous of several dependent round
/// trips (presence deposit → peer epk → card deposit → peer card), and each
/// leg waits for a heartbeat on one side or the other. At the idle 30 s
/// cadence two terminals needed ~90 s to converge — past every 60 s wait in
/// `integration_tui_to_tui_link_exchange` — while the escrow phase is
/// designed to poll about once a second.
fn enter_link_code(engine: &mut vauchi_app::ui::AppEngine, code: &str) {
    use vauchi_app::ui::{
        LINK_RESPONDER_ACTION_CONFIRM_CODE, LINK_RESPONDER_CODE_INPUT_ID, UserAction,
        WorkflowEngine,
    };
    let _ = WorkflowEngine::handle_action(
        engine,
        UserAction::TextChanged {
            component_id: LINK_RESPONDER_CODE_INPUT_ID.to_string(),
            value: code.to_string(),
        },
    );
    let _ = WorkflowEngine::handle_action(
        engine,
        UserAction::ActionPressed {
            action_id: LINK_RESPONDER_ACTION_CONFIRM_CODE.to_string(),
        },
    );
}

// @internal
#[test]
fn a_live_link_session_schedules_a_far_shorter_wakeup_than_the_idle_heartbeat() {
    let mut initiating = engine_with_identity();
    let entry = initiating.navigate_to(vauchi_app::ui::AppScreen::LinkExchange);
    assert_eq!(
        entry.screen_id, "exchange_share_url",
        "precondition: on the Link share screen"
    );
    assert!(
        initiating.link_session_active(),
        "precondition: the initiator machine is live"
    );
    let _ = initiating.on_wakeup();
    let initiator_secs = first_wakeup_earliest_secs(&mut initiating);
    assert!(
        initiator_secs <= 1,
        "a live Link initiator must be driven at least once a second, got {initiator_secs}s"
    );

    let (initiation, _presence) = vauchi_core::exchange::link_mode::initiator_generate();
    let payload = vauchi_core::exchange::link_mode::parse_exchange_deep_link(&initiation.url)
        .expect("a generated link parses");
    let mut responding = engine_with_identity();
    responding.navigate_to(vauchi_app::ui::AppScreen::DeepLinkResponder { payload });
    assert!(
        !responding.link_session_active(),
        "nothing runs until the code is typed"
    );
    enter_link_code(&mut responding, initiation.code.as_str());
    assert!(
        responding.link_session_active(),
        "precondition: the responder machine is live"
    );
    let _ = responding.on_wakeup();
    let responder_secs = first_wakeup_earliest_secs(&mut responding);
    assert!(
        responder_secs <= 1,
        "a live Link responder must be driven at least once a second, got {responder_secs}s"
    );

    let mut idle = engine_with_identity();
    let _ = idle.on_wakeup();
    assert_eq!(
        first_wakeup_earliest_secs(&mut idle),
        30,
        "the idle heartbeat is unchanged"
    );
}

// `FakeClock` is `#[cfg(any(test, feature = "testing"))]`; the no-feature
// compile check excludes the clock-driven tests below with it. A Link
// session exists only with network-http and storage (`link_exchange.rs`).
#[cfg(all(feature = "testing", feature = "network-http", feature = "storage"))]
mod link_heartbeat {
    use super::*;
    use vauchi_app::ui::WorkflowEngine;

    fn engine_on_link_share_screen_with_clock()
    -> (std::sync::Arc<vauchi_core::clock::FakeClock>, AppEngine) {
        let clock = std::sync::Arc::new(vauchi_core::clock::FakeClock::new(
            std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000),
        ));
        let mut vauchi = Vauchi::in_memory_with_clock(clock.clone()).unwrap();
        vauchi.create_identity("Alice").unwrap();
        let mut engine = AppEngine::new(vauchi);
        let entry = engine.navigate_to(vauchi_app::ui::AppScreen::LinkExchange);
        assert_eq!(
            entry.screen_id, "exchange_share_url",
            "precondition: on the Link share screen"
        );
        (clock, engine)
    }

    /// The polling deadline is the one Link transition no relay event
    /// announces: `tick` fails the machine, but nothing rendered that, so a
    /// share screen whose session had silently died kept inviting the peer.
    // @internal
    #[test]
    fn a_link_session_past_its_deadline_shows_the_failure_on_the_next_heartbeat() {
        let (clock, mut engine) = engine_on_link_share_screen_with_clock();
        let before = engine.current_screen();

        clock.advance(std::time::Duration::from_secs(301));
        let _ = engine.on_wakeup();

        assert!(
            !engine.link_session_active(),
            "the session is over once its deadline passed"
        );
        assert_ne!(
            before,
            engine.current_screen(),
            "the heartbeat must render the timed-out session"
        );
    }

    /// A heartbeat can replace what is on screen — a Link responder's waiting
    /// screen becomes the completion summary when the relay hands over the
    /// peer's card; a timed-out session becomes its failure. Shells render only
    /// what core hands them, so a wakeup that changed the screen must
    /// re-present it; otherwise the terminal keeps showing "Waiting..." after
    /// the contact was saved (`integration_tui_to_tui_link_exchange`,
    /// 2026-09-11).
    // @internal
    #[test]
    fn a_wakeup_that_changes_the_screen_re_presents_it() {
        let (clock, mut engine) = engine_on_link_share_screen_with_clock();
        let _ = engine.on_wakeup();
        let _ = engine.drain_pending_commands();

        let before = engine.current_screen();
        clock.advance(std::time::Duration::from_secs(301));
        let _ = engine.on_wakeup();
        assert_ne!(
            before,
            engine.current_screen(),
            "precondition: the heartbeat changed the screen"
        );

        let cmds = engine.drain_pending_commands();
        assert!(
            cmds.iter()
                .any(|c| matches!(c, Command::ReplaceSurface { .. })),
            "a wakeup that changed the screen must re-present it, got {cmds:?}"
        );
    }
}

/// The converse: an idle heartbeat that changed nothing must not flood the
/// shell with a surface replacement every tick.
// @internal
#[test]
fn an_idle_wakeup_does_not_re_present_the_screen() {
    let mut engine = engine_with_identity();
    let _ = engine.on_wakeup();
    let _ = engine.drain_pending_commands();
    let _ = engine.on_wakeup();
    let cmds = engine.drain_pending_commands();
    assert!(
        !cmds
            .iter()
            .any(|c| matches!(c, Command::ReplaceSurface { .. })),
        "an idle heartbeat must not re-present, got {cmds:?}"
    );
}

fn wakeups_in(commands: Vec<Command>) -> Vec<(u32, Option<u32>)> {
    commands
        .into_iter()
        .filter_map(|c| match c {
            Command::ScheduleWakeup {
                earliest_secs,
                earliest_millis,
                ..
            } => Some((earliest_secs, earliest_millis)),
            _ => None,
        })
        .collect()
}

/// Opening an exchange must reschedule the shell's wakeup in the same command
/// batch. The shell sleeps for whatever the last heartbeat asked, 30 s when
/// idle, and only a `ScheduleWakeup` shortens that. Emitted from `on_wakeup`
/// alone, the short interval reached the shell when the idle sleep ended:
/// device-measured as a first poll 27.5–29.8 s after "Exchange started" in
/// 8 of 15 Hover runs, always on the 30 s grid from app start, with the QR
/// frozen on its first frame until then (2026-10-02, Pixel 3a,
/// `2026-10-02-exchange-first-tick-waits-for-idle-heartbeat`).
// @internal
#[test]
fn opening_an_exchange_reschedules_the_wakeup_in_the_same_batch() {
    let mut engine = engine_with_identity();
    let _ = engine.on_wakeup();
    assert_eq!(
        first_wakeup_earliest_secs(&mut engine),
        30,
        "precondition: the shell is asleep on the idle heartbeat"
    );

    engine.navigate_to(vauchi_app::ui::AppScreen::MultiStageExchange {
        mode: vauchi_core::exchange::mode::ExchangeMode::Hover,
    });
    assert!(
        engine.multi_stage_session_active(),
        "precondition: the session is live"
    );

    let wakeups = wakeups_in(engine.drain_pending_commands());
    assert_eq!(
        wakeups.len(),
        1,
        "exactly one reschedule rides the navigation's commands, got {wakeups:?}"
    );
    let (secs, millis) = wakeups[0];
    assert_eq!(secs, 1, "whole-second shells wake within a second");
    let millis = millis.expect("a live exchange names its frame dwell in ms");
    assert!(
        (80..=500).contains(&millis),
        "the first tick is due at the frame dwell (80–500ms), got {millis}ms"
    );
}

/// The same gap for Link: each leg of the relay rendezvous waits on a
/// heartbeat, so a session opened during the idle sleep must not wait it out.
// @internal
#[test]
fn opening_a_link_session_reschedules_the_wakeup_in_the_same_batch() {
    let mut initiating = engine_with_identity();
    let _ = initiating.on_wakeup();
    let _ = initiating.drain_pending_commands();
    initiating.navigate_to(vauchi_app::ui::AppScreen::LinkExchange);
    assert!(
        initiating.link_session_active(),
        "precondition: the initiator machine is live"
    );
    assert_eq!(
        wakeups_in(initiating.drain_pending_commands()),
        vec![(1, None)],
        "a live Link initiator is rescheduled to its one-second cadence"
    );

    let (initiation, _presence) = vauchi_core::exchange::link_mode::initiator_generate();
    let payload = vauchi_core::exchange::link_mode::parse_exchange_deep_link(&initiation.url)
        .expect("a generated link parses");
    let mut responding = engine_with_identity();
    let _ = responding.on_wakeup();
    let _ = responding.drain_pending_commands();
    responding.navigate_to(vauchi_app::ui::AppScreen::DeepLinkResponder { payload });
    enter_link_code(&mut responding, initiation.code.as_str());
    assert!(
        responding.link_session_active(),
        "precondition: the responder machine is live"
    );
    assert_eq!(
        wakeups_in(responding.drain_pending_commands()),
        vec![(1, None)],
        "a live Link responder is rescheduled to its one-second cadence"
    );
}

/// Navigation that starts no session leaves the heartbeat alone: a reschedule
/// on every screen change would wake every shell for nothing.
// @internal
#[test]
fn navigation_without_a_live_session_does_not_reschedule_the_wakeup() {
    let mut engine = engine_with_identity();
    let _ = engine.on_wakeup();
    let _ = engine.drain_pending_commands();

    engine.navigate_to(vauchi_app::ui::AppScreen::Settings);

    assert_eq!(
        wakeups_in(engine.drain_pending_commands()),
        Vec::<(u32, Option<u32>)>::new(),
        "no session went live, so the idle heartbeat stands"
    );
}

/// A retry rebuilds the session in place, with no navigation. By then the
/// failed session is gone and the heartbeat is back on its idle interval, so
/// the rebuilt session needs the reschedule as much as the first one did.
// @internal
#[test]
fn rebuilding_an_exchange_in_place_reschedules_the_wakeup() {
    let mut engine = engine_with_identity();
    let _ = engine.on_wakeup();
    let _ = engine.drain_pending_commands();

    engine.ensure_multi_stage_session(vauchi_core::exchange::mode::ExchangeMode::Hover);

    let wakeups = wakeups_in(engine.drain_pending_commands());
    assert_eq!(wakeups.len(), 1, "one reschedule, got {wakeups:?}");
    assert_eq!(wakeups[0].0, 1, "whole-second shells wake within a second");

    engine.ensure_multi_stage_session(vauchi_core::exchange::mode::ExchangeMode::Hover);
    assert_eq!(
        wakeups_in(engine.drain_pending_commands()),
        Vec::<(u32, Option<u32>)>::new(),
        "a session that is already live is not rescheduled again"
    );
}

fn delay_millis_on_the_wire(command: &Command) -> Option<u64> {
    serde_json::to_value(command).ok()?["ScheduleWakeup"]["delay_millis"].as_u64()
}

// Five shells turned these fields into a delay three different ways
// (android ignored the deadline, iOS added its own interval guard); Core
// sends the one delay they all use (vauchi/private#548).
// @internal
#[test]
fn schedule_wakeup_carries_the_delay_the_shell_waits() {
    let cases = [
        ((30, 90, 30, None), 30_000),
        ((1, 1, 1, Some(300)), 300),
        ((5, 2, 1, None), 2_000),
        ((1, 1, 1, Some(5_000)), 1_000),
    ];
    for ((earliest, deadline, interval, millis), expected) in cases {
        let command = Command::schedule_wakeup(earliest, deadline, interval, millis);
        assert_eq!(
            delay_millis_on_the_wire(&command),
            Some(expected),
            "earliest {earliest}s, deadline {deadline}s, millis {millis:?}",
        );
    }
}

proptest::proptest! {
    // The delay is the earliest moment (sub-second when given), never past
    // the deadline.
    // @internal
    #[test]
    fn schedule_wakeup_delay_is_the_earliest_capped_at_the_deadline(
        earliest in 0u32..100_000,
        deadline in 0u32..100_000,
        interval in 0u32..100_000,
        millis in proptest::option::of(0u32..10_000_000),
    ) {
        let command = Command::schedule_wakeup(earliest, deadline, interval, millis);
        let earliest_ms = millis.map_or(u64::from(earliest) * 1000, u64::from);
        let expected = earliest_ms.min(u64::from(deadline) * 1000);
        proptest::prop_assert_eq!(delay_millis_on_the_wire(&command), Some(expected));
    }
}

#[cfg(feature = "testing")]
fn engine_with_a_contact_and_sync_due_in(secs: u64) -> AppEngine {
    use vauchi_core::{Contact, ContactCard, SymmetricKey};
    let mut vauchi = Vauchi::in_memory().unwrap();
    vauchi.create_identity("Alice").unwrap();
    vauchi
        .add_contact(Contact::from_exchange(
            [7; 32],
            ContactCard::new("Bob"),
            SymmetricKey::generate(),
            0,
        ))
        .unwrap();
    vauchi.set_next_sync_allowed(std::time::Instant::now() + std::time::Duration::from_secs(secs));
    AppEngine::new(vauchi)
}

#[cfg(feature = "testing")]
fn scheduled_wakeup_ms(engine: &mut AppEngine) -> u32 {
    let _ = engine.on_wakeup();
    engine
        .drain_pending_commands()
        .into_iter()
        .rev()
        .find_map(|command| match command {
            Command::ScheduleWakeup {
                earliest_secs,
                earliest_millis,
                ..
            } => Some(earliest_millis.unwrap_or(earliest_secs * 1000)),
            _ => None,
        })
        .expect("a ScheduleWakeup")
}

// KU-9 (#603, 2026-10-13): syncs fired only on the 30 s heartbeat, so the
// drawn exponential gaps reached the relay as multiples of 30 s.
// @scenario: sync :: a sync fires at its drawn time, not on the next heartbeat
// @internal
#[test]
#[cfg(feature = "testing")]
fn the_heartbeat_wakes_when_the_drawn_sync_is_due() {
    let mut engine = engine_with_a_contact_and_sync_due_in(12);

    let ms = scheduled_wakeup_ms(&mut engine);

    assert!(
        (10_000..=12_500).contains(&ms),
        "wake at the drawn 12 s, not the 30 s heartbeat: {ms} ms"
    );
}

// @internal
#[test]
#[cfg(feature = "testing")]
fn with_no_one_to_sync_with_the_heartbeat_stays_idle() {
    let mut vauchi = Vauchi::in_memory().unwrap();
    vauchi.create_identity("Alice").unwrap();
    vauchi.set_next_sync_allowed(std::time::Instant::now() + std::time::Duration::from_secs(12));
    let mut engine = AppEngine::new(vauchi);

    assert_eq!(scheduled_wakeup_ms(&mut engine), 30_000);
}

#[cfg(feature = "testing")]
fn wire_delay_ms(engine: &mut AppEngine) -> u64 {
    let _ = engine.on_wakeup();
    engine
        .drain_pending_commands()
        .iter()
        .rev()
        .find_map(delay_millis_on_the_wire)
        .expect("a ScheduleWakeup")
}

#[cfg(feature = "testing")]
const TEN_MINUTES_MS: std::ops::RangeInclusive<u64> = 598_000..=600_500;

// #603 option 2: in the background the scheduler wakes once, at the drawn
// gap (15-min mean), so the wakeup names the whole gap rather than the 30 s
// beat an open app polls at. An engine no window has rendered is a
// background run (Android's WorkManager starts it cold).
// @internal
#[test]
#[cfg(feature = "testing")]
fn in_the_background_the_wakeup_names_the_whole_drawn_gap() {
    let mut engine = engine_with_a_contact_and_sync_due_in(600);

    let ms = wire_delay_ms(&mut engine);

    assert!(TEN_MINUTES_MS.contains(&ms), "{ms} ms");
}

// @internal
#[test]
#[cfg(feature = "testing")]
fn an_open_app_keeps_the_30_s_beat() {
    let mut engine = engine_with_a_contact_and_sync_due_in(600);
    engine.initial_commands().expect("presentation");

    assert_eq!(wire_delay_ms(&mut engine), 30_000);
}

// @internal
#[test]
#[cfg(feature = "testing")]
fn a_backgrounded_app_wakes_at_the_whole_gap_again() {
    let mut engine = engine_with_a_contact_and_sync_due_in(600);
    engine.initial_commands().expect("presentation");
    engine
        .dispatch(vauchi_core::Event::AppBackgrounded)
        .expect("backgrounded");

    let ms = wire_delay_ms(&mut engine);

    assert!(TEN_MINUTES_MS.contains(&ms), "{ms} ms");
}

// The background worker re-arms from its own tick, not from the heartbeat's
// wakeup: with the app open the heartbeat beats every 30 s, and following it
// made WorkManager run the worker every 30 s beside the app (#603, rig
// 2026-10-18). The tick names a gap from the background schedule either way.
#[cfg(all(feature = "testing", feature = "network-http"))]
fn next_tick_delay_ms(engine: &mut AppEngine) -> u64 {
    let (_, next) = engine.scheduler_sync_tick().expect("tick");
    delay_millis_on_the_wire(&next).expect("a ScheduleWakeup")
}

#[cfg(all(feature = "testing", feature = "network-http"))]
fn budget_event(window_secs: u32, runs: u32) -> vauchi_core::Event {
    vauchi_core::Event::BackgroundBudgetObserved { window_secs, runs }
}

// @internal
#[test]
#[cfg(all(feature = "testing", feature = "network-http"))]
fn the_scheduler_tick_names_a_background_gap_for_its_next_run() {
    let mut engine = engine_with_a_contact_and_sync_due_in(0);

    let ms = next_tick_delay_ms(&mut engine);

    assert!((60_000..=3_600_000).contains(&ms), "{ms} ms");
}

// @internal
#[test]
#[cfg(all(feature = "testing", feature = "network-http"))]
fn an_open_app_s_tick_names_a_background_gap_and_keeps_its_deadline() {
    let mut engine = engine_with_a_contact_and_sync_due_in(20);
    engine.initial_commands().expect("presentation");

    let ms = next_tick_delay_ms(&mut engine);

    assert!((60_000..=3_600_000).contains(&ms), "{ms} ms");
    let until = engine.vauchi().time_until_sync_due().expect("identity");
    assert!(until <= std::time::Duration::from_secs(20), "{until:?}");
}

// #603 option 1: Android allows a rationed app a few runs a day; the shell
// reports that allowance and the next run is drawn so it lasts the day.
// @internal
#[test]
#[cfg(all(feature = "testing", feature = "network-http"))]
fn a_one_run_a_day_budget_draws_gaps_beyond_the_hour() {
    let mut engine = engine_with_a_contact_and_sync_due_in(0);
    engine.dispatch(budget_event(86_400, 1)).expect("budget");

    let delays: Vec<u64> = (0..20).map(|_| next_tick_delay_ms(&mut engine)).collect();

    assert!(
        delays.iter().all(|ms| (60_000..=86_400_000).contains(ms)),
        "{delays:?}"
    );
    // All 20 within the hour happens with p = (1 - e^(-1/24))^20, about 1e-28.
    assert!(delays.iter().any(|ms| *ms > 3_600_000), "{delays:?}");
}

// A job armed in a quiet `rare` spell kept its 24 h gap after the user
// opened the app (#603 run A2): reporting the budget answers with the next
// background run drawn within it, so the shell can re-arm from it.
// @internal
#[test]
#[cfg(all(feature = "testing", feature = "network-http"))]
fn reporting_the_budget_names_the_next_background_run_within_it() {
    let mut engine = engine_with_a_contact_and_sync_due_in(0);

    let delays: Vec<u64> = (0..20)
        .map(|_| {
            let commands = engine.dispatch(budget_event(86_400, 1)).expect("budget");
            let wakeups: Vec<u64> = commands
                .iter()
                .filter_map(delay_millis_on_the_wire)
                .collect();
            assert_eq!(wakeups.len(), 1, "{commands:?}");
            wakeups[0]
        })
        .collect();

    assert!(
        delays.iter().all(|ms| (60_000..=86_400_000).contains(ms)),
        "{delays:?}"
    );
    // All 20 within the hour happens with p = (1 - e^(-1/24))^20, about 1e-28.
    assert!(delays.iter().any(|ms| *ms > 3_600_000), "{delays:?}");
}

// The worker woken at that answer found its sync not due: the deadline drawn
// in the quieter bucket still stood, and it re-armed for it (#603 run A3 C2).
// @internal
#[test]
#[cfg(all(feature = "testing", feature = "network-http"))]
fn the_sync_falls_due_by_the_run_the_budget_answer_names() {
    let mut engine = engine_with_a_contact_and_sync_due_in(86_400);

    let commands = engine.dispatch(budget_event(600, 75)).expect("budget");

    let answered = commands
        .iter()
        .find_map(delay_millis_on_the_wire)
        .expect("a ScheduleWakeup");
    let until = engine.vauchi().time_until_sync_due().expect("identity");
    assert!(
        until <= std::time::Duration::from_millis(answered),
        "due in {until:?}, worker wakes in {answered} ms"
    );
}

// The worker reports the budget before every tick, so the report must not
// push back a sync already due, or the worker would never sync.
// @internal
#[test]
#[cfg(all(feature = "testing", feature = "network-http"))]
fn reporting_the_budget_keeps_a_due_sync_due() {
    let mut engine = engine_with_a_contact_and_sync_due_in(0);

    engine.dispatch(budget_event(600, 75)).expect("budget");

    assert_eq!(
        engine.vauchi().time_until_sync_due(),
        Some(std::time::Duration::ZERO)
    );
}

// The worker reports the budget before every run. Were each report to pull the
// deadline in with a fresh draw, a run that is not yet due would shorten the
// gap, and the gaps would come out shorter than drawn (#603 run A3 C3).
// @internal
#[test]
#[cfg(all(feature = "testing", feature = "network-http"))]
fn reporting_an_unchanged_budget_leaves_the_deadline_where_it_was() {
    let mut engine = engine_with_a_contact_and_sync_due_in(86_400);
    engine.dispatch(budget_event(86_400, 1)).expect("budget");
    let drawn = engine.vauchi().time_until_sync_due().expect("identity");

    // Were each report to draw again, all 200 draws would land after the
    // first with p = 1/201, about 0.5%.
    for _ in 0..200 {
        engine.dispatch(budget_event(86_400, 1)).expect("budget");
    }

    let until = engine.vauchi().time_until_sync_due().expect("identity");
    assert!(
        drawn - until < std::time::Duration::from_secs(1),
        "drawn {drawn:?}, now due in {until:?}"
    );
}

// CC-14: the budget comes from the shell; out-of-range values are refused
// and leave the schedule as it was.
// @internal
#[test]
#[cfg(all(feature = "testing", feature = "network-http"))]
fn an_out_of_range_budget_is_refused() {
    let mut engine = engine_with_a_contact_and_sync_due_in(0);
    for (window_secs, runs) in [(0, 6), (604_801, 6), (u32::MAX, 6), (86_400, 100_001)] {
        assert!(
            engine.dispatch(budget_event(window_secs, runs)).is_err(),
            "({window_secs}, {runs}) accepted"
        );
    }

    let delays: Vec<u64> = (0..20).map(|_| next_tick_delay_ms(&mut engine)).collect();
    assert!(delays.iter().all(|ms| *ms <= 3_600_000), "{delays:?}");
}

/// Critic finding F4 (run r26120413023826060): a budget the shell reports
/// while the app is locked moves the sync deadline of the sealed profile
/// (vauchi/private#1503), which the next wakeup reads.
// @internal
#[test]
#[cfg(all(feature = "testing", feature = "network-http"))]
fn a_budget_reported_while_locked_moves_the_sealed_profile_s_deadline() {
    let two_days = 2 * 86_400;
    let mut engine = engine_with_a_contact_and_sync_due_in(two_days);
    engine
        .vauchi_mut()
        .setup_app_password("correct-horse-wake-9")
        .unwrap();
    engine.vauchi_mut().seal().unwrap();

    engine.dispatch(budget_event(3_600, 1)).expect("budget");

    let until = engine.vauchi().time_until_sync_due().expect("identity");
    assert_eq!(
        (
            engine.vauchi().is_sealed(),
            until < std::time::Duration::from_secs(two_days - 3_600)
        ),
        (true, true),
        "{until:?}"
    );
}
