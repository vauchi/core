// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The audio closeness check taken in turns (vauchi/private#1300). Only
//! TapHoverShake runs it; Hover plays no tone and never listens. The room
//! the phones play in is `hover_audio_room`.

use vauchi_app::orchestrator::multi_stage_machine::{MultiStageEvent, MultiStageMachine};
use vauchi_core::exchange::AudioProximityState;
use vauchi_core::{Command, Event};

use crate::hover_audio_room::{PEER_TONE_LEVEL, PINNED_FROM_MS, Room, SAMPLE_RATE, tone_ms};

// @internal
#[test]
fn two_phones_that_read_each_other_two_seconds_apart_both_hear_the_other() {
    let mut room = Room::new(2_000, 0, PEER_TONE_LEVEL);

    room.run_to_the_end();

    assert_eq!(room.first.outcome, Some(AudioProximityState::Confirmed));
    assert_eq!(room.second.outcome, Some(AudioProximityState::Confirmed));
}

/// The second voice reads a chunk of the first 1.5 s before the first reads
/// one of the second, so the first tone falls in its listening. Read from
/// drawn frames, either may come first, and a first voice that played
/// before the second listened plays again (vauchi/private#1596).
// @internal
#[test]
fn the_second_voice_answers_once_and_only_after_the_first_voices_tone_is_over() {
    let mut room =
        Room::with_chunks_read_at(PINNED_FROM_MS + 1_500, PINNED_FROM_MS, PEER_TONE_LEVEL);

    room.run_pinned();

    let calls = room.tones_from(true);
    let answers = room.tones_from(false);
    assert_eq!(answers.len(), 1);
    assert_eq!(calls.len(), 1);
    assert!(answers[0].starts_ms >= calls[0].starts_ms + tone_ms(calls[0]));
    assert_eq!(room.second.outcome, Some(AudioProximityState::Confirmed));
}

// @internal
#[test]
fn the_first_voice_plays_nothing_before_its_peer_has_read_it() {
    let never = u64::MAX;
    let mut room = Room::new(0, never, PEER_TONE_LEVEL);

    for _ in 0..200 {
        room.tick();
    }

    assert_eq!(room.tones.len(), 0);
    assert_eq!(room.first.listen_commands, Vec::<u64>::new());
    assert_eq!(room.first.outcome, None);
}

// @internal
#[test]
fn phones_that_cannot_hear_each_other_fail_after_their_rounds_and_the_second_never_answers() {
    let inaudible = 0.0;
    let mut room = Room::new(0, 0, inaudible);

    room.run_to_the_end();

    assert_eq!(room.first.outcome, Some(AudioProximityState::Failed));
    assert_eq!(room.second.outcome, Some(AudioProximityState::Failed));
    assert_eq!(room.tones_from(true).len(), 3);
    assert_eq!(room.tones_from(false).len(), 0);
    assert_eq!(room.first.listen_commands.len(), 3);
    assert_eq!(room.second.listen_commands.len(), 6);
}

/// Each phone reads its first chunk of the other at a pinned moment, so the
/// frames the sessions draw do not move the tones: drawn, the test failed
/// about once in twenty to forty runs (vauchi/private#1596).
// @internal
#[test]
fn whatever_the_delay_between_the_two_first_reads_both_phones_hear_each_other() {
    let mut rounds_needed = Vec::new();

    for delay_ms in (0..=6_000).step_by(250) {
        let later_ms = PINNED_FROM_MS + delay_ms;
        for (first_reads_at_ms, second_reads_at_ms) in
            [(later_ms, PINNED_FROM_MS), (PINNED_FROM_MS, later_ms)]
        {
            let mut room =
                Room::with_chunks_read_at(first_reads_at_ms, second_reads_at_ms, PEER_TONE_LEVEL);
            room.run_pinned();
            assert_eq!(
                (room.first.outcome, room.second.outcome),
                (
                    Some(AudioProximityState::Confirmed),
                    Some(AudioProximityState::Confirmed)
                ),
                "first reads a chunk at {first_reads_at_ms} ms, second at {second_reads_at_ms} ms"
            );
            rounds_needed.push(room.tones_from(true).len());
        }
    }

    // Some delay puts the first tone across the end of a listening window;
    // without one this test would not have tried the repeat.
    assert!(rounds_needed.iter().any(|rounds| *rounds > 1));
}

/// A first voice that reads its peer twelve seconds after the peer read it.
/// While the second voice listened from its own first read, in six windows
/// of four seconds, these tones crossed the end of its third window, then
/// the end of its fifth, then came after its sixth (vauchi/private#1596).
// @internal
#[test]
fn a_first_voice_that_reads_its_peer_twelve_seconds_late_is_still_heard() {
    let mut room = Room::with_first_voice_catching_up_at(12_000);

    room.run_to_the_end();

    assert_eq!(room.tones_from(true)[0].starts_ms, 12_000);
    assert_eq!(
        (room.first.outcome, room.second.outcome),
        (
            Some(AudioProximityState::Confirmed),
            Some(AudioProximityState::Confirmed)
        )
    );
}

/// While the second voice listened from its own first read, about 100 ms in,
/// the first of these tones was cut by the end of its sixth window and the
/// other two came after it (vauchi/private#1596).
// @internal
#[test]
fn a_first_voice_that_reads_its_peer_twenty_three_seconds_late_is_still_heard() {
    let mut room = Room::with_first_voice_catching_up_at(23_000);

    room.run_to_the_end();

    assert_eq!(room.tones_from(true)[0].starts_ms, 23_000);
    assert_eq!(
        (room.first.outcome, room.second.outcome),
        (
            Some(AudioProximityState::Confirmed),
            Some(AudioProximityState::Confirmed)
        )
    );
}

// @internal
#[test]
fn malformed_recordings_use_up_the_second_voices_six_windows_and_then_the_check_fails() {
    {
        let mut room = Room::new(0, 0, PEER_TONE_LEVEL);
        while room.second.listen_commands.is_empty() {
            room.tick();
        }
        let mut results = Vec::new();

        for _ in 0..6 {
            let event = room.second.machine.handle_hardware_event(
                &Event::AudioSamplesRecorded {
                    samples: vec![f32::NAN; 32],
                    sample_rate: SAMPLE_RATE,
                },
                room.now_ms,
            );
            let asked_to_listen_again = room
                .second
                .machine
                .take_audio_commands()
                .iter()
                .any(|command| matches!(command, Command::AudioListenForResponse { .. }));
            let outcome = match event {
                MultiStageEvent::AudioProximityChanged(state) => Some(state),
                _ => None,
            };
            results.push((outcome, asked_to_listen_again));
        }

        let mut expected = vec![(None, true); 5];
        expected.push((Some(AudioProximityState::Failed), false));
        assert_eq!(results, expected);
    }
}

// @internal
#[test]
fn two_hover_phones_play_no_tone_and_never_listen() {
    let mut room = Room::of(MultiStageMachine::new_hover, 0, 0, PEER_TONE_LEVEL);

    for _ in 0..200 {
        room.tick();
    }

    assert_eq!(room.tones.len(), 0);
    assert_eq!(room.first.listen_commands, Vec::<u64>::new());
    assert_eq!(room.second.listen_commands, Vec::<u64>::new());
    assert_eq!((room.first.outcome, room.second.outcome), (None, None));
}
