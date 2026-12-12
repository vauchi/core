// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! When each phone starts its part of the TapHoverShake audio check, placed
//! to the millisecond by pinned reads (vauchi/private#1596). The lead is how
//! long after the second voice starts to listen the first voice plays its
//! first tone; it is negative when the first voice plays first.
//!
//! The first voice plays at most three tones, seven seconds apart, and the
//! second voice listens for six windows of four seconds, back to back. A
//! tone is heard when its 128 bits and the last 40 ms of its 50 ms preamble
//! lie inside those 24 seconds, an edge between two windows included, so
//! both phones hear each other from the lead at which the third tone starts
//! 10 ms before the second voice starts to listen to the lead at which the
//! first tone's last bit ends as its last window closes. Both edges are
//! measured to the millisecond.

use proptest::prelude::*;
use vauchi_app::orchestrator::multi_stage_machine::{
    MULTI_STAGE_STEP_TIMEOUT_MS, MultiStageEvent, MultiStageMachine, MultiStagePhase,
};
use vauchi_core::Event;
use vauchi_core::exchange::AudioProximityState::{self, Confirmed, Failed};
use vauchi_core::exchange::audio_modem::{AudioConfig, generate_fsk_samples};

use crate::hover_audio_room::{
    NEVER, PEER_TONE_LEVEL, PINNED_FROM_MS, Room, SAMPLE_RATE, opening_session_id,
};
use crate::signed_session::signed_session;

/// The third tone, 14 s after the first, starts 10 ms before the second
/// voice starts to listen.
const EARLIEST_LEAD_MS: i64 = -14_010;
/// The first tone's last bit, 1,335 ms after the tone starts, ends as the
/// second voice's sixth window of four seconds closes.
const LATEST_LEAD_MS: i64 = 22_665;
const SECOND_VOICE_WINDOW_MS: u64 = 4_000;
const SECOND_VOICE_WINDOW_SAMPLES: usize = 4 * SAMPLE_RATE as usize;

type Outcomes = (Option<AudioProximityState>, Option<AudioProximityState>);

/// A room in which the first voice plays its first tone `lead_ms` after the
/// second voice starts to listen.
fn room_with_lead(lead_ms: i64, peer_tone_level: f32) -> Room {
    let later = PINNED_FROM_MS + lead_ms.unsigned_abs();
    let (first_reads_at_ms, second_reads_at_ms) = if lead_ms >= 0 {
        (later, PINNED_FROM_MS)
    } else {
        (PINNED_FROM_MS, later)
    };
    Room::with_chunks_read_at(first_reads_at_ms, second_reads_at_ms, peer_tone_level)
}

fn outcomes_with_lead(lead_ms: i64, peer_tone_level: f32, plays: Option<&[f32]>) -> Outcomes {
    let mut room = room_with_lead(lead_ms, peer_tone_level);
    room.first_voice_plays = plays.map(<[f32]>::to_vec);
    room.run_pinned();
    (room.first.outcome, room.second.outcome)
}

/// From `from_ms` every `step_ms`, and `to_ms` itself.
fn leads(from_ms: i64, to_ms: i64, step_ms: usize) -> Vec<i64> {
    let mut leads: Vec<i64> = (from_ms..to_ms).step_by(step_ms).collect();
    leads.push(to_ms);
    leads
}

/// `run` for each lead, spread over the machine's cores.
fn across<T: Send>(leads: &[i64], run: impl Fn(i64) -> T + Sync) -> Vec<(i64, T)> {
    let workers = std::thread::available_parallelism().map_or(1, |count| count.get());
    let share = leads.len().div_ceil(workers).max(1);
    let run = &run;
    std::thread::scope(|scope| {
        let parts: Vec<_> = leads
            .chunks(share)
            .map(|part| {
                scope.spawn(move || {
                    part.iter()
                        .map(|lead| (*lead, run(*lead)))
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        parts
            .into_iter()
            .flat_map(|part| part.join().expect("a sweep worker finishes"))
            .collect()
    })
}

fn tone_of_a_third_phone() -> Vec<f32> {
    let mut carol = MultiStageMachine::new_tap_hover_shake(signed_session("Carol"), 0);
    let (session_id, _) = opening_session_id(&mut carol);
    generate_fsk_samples(&session_id, &AudioConfig::default())
}

fn first_tone_of_an_earlier_session() -> Vec<f32> {
    let mut earlier = room_with_lead(0, PEER_TONE_LEVEL);
    earlier.run_pinned();
    earlier.tones_from(true)[0].samples.clone()
}

/// Each lead from the earliest to the latest at which a tone is heard, at
/// `step_ms`, at which the phones did not both hear each other.
fn not_heard_with_leads_every(step_ms: usize) -> (usize, Vec<(i64, Outcomes)>) {
    let leads = leads(EARLIEST_LEAD_MS, LATEST_LEAD_MS, step_ms);
    let not_heard = across(&leads, |lead_ms| {
        outcomes_with_lead(lead_ms, PEER_TONE_LEVEL, None)
    })
    .into_iter()
    .filter(|(_, outcomes)| *outcomes != (Some(Confirmed), Some(Confirmed)))
    .collect();
    (leads.len(), not_heard)
}

/// Silence, a third phone's tone and the first voice's tone from an earlier
/// session, each played when the first voice would play, at each lead the
/// right tone is heard at, every `step_ms`: how many rooms ran, how many
/// accepted a wrong tone and how many failed both phones, as they should.
fn wrong_tones_with_leads_every(step_ms: usize) -> (usize, usize, usize) {
    let third_phone = tone_of_a_third_phone();
    let earlier_session = first_tone_of_an_earlier_session();
    let leads = leads(EARLIEST_LEAD_MS, LATEST_LEAD_MS, step_ms);
    let runs: Vec<Outcomes> = across(&leads, |lead_ms| {
        [
            outcomes_with_lead(lead_ms, 0.0, None),
            outcomes_with_lead(lead_ms, PEER_TONE_LEVEL, Some(third_phone.as_slice())),
            outcomes_with_lead(lead_ms, PEER_TONE_LEVEL, Some(earlier_session.as_slice())),
        ]
    })
    .into_iter()
    .flat_map(|(_, runs)| runs)
    .collect();
    let accepted = runs
        .iter()
        .filter(|(first, second)| *first == Some(Confirmed) || *second == Some(Confirmed))
        .count();
    let failed = runs
        .iter()
        .filter(|outcomes| **outcomes == (Some(Failed), Some(Failed)))
        .count();
    (runs.len(), accepted, failed)
}

/// Leads outside those at which a tone is heard, every `step_ms` from one
/// past each edge: the third tone cut by the start of the second voice's
/// listening or before it, up to 6 s, and the first tone's bits cut by the
/// end of the last window or after it, up to 26 s. The leads at which the
/// phones did not both fail.
fn heard_outside_the_listening_every(step_ms: usize) -> (usize, Vec<(i64, Outcomes)>) {
    let before = (1..=6_000).step_by(step_ms).map(|ms| EARLIEST_LEAD_MS - ms);
    let after = (1..=26_000 - LATEST_LEAD_MS)
        .step_by(step_ms)
        .map(|ms| LATEST_LEAD_MS + ms);
    let leads: Vec<i64> = before.chain(after).collect();
    let heard = across(&leads, |lead_ms| {
        outcomes_with_lead(lead_ms, PEER_TONE_LEVEL, None)
    })
    .into_iter()
    .filter(|(_, outcomes)| *outcomes != (Some(Failed), Some(Failed)))
    .collect();
    (leads.len(), heard)
}

// @internal
#[test]
fn wherever_a_tone_falls_in_the_second_voices_listening_both_phones_hear_each_other() {
    assert_eq!(not_heard_with_leads_every(330), (113, Vec::new()));
}

// @internal
#[test]
fn no_wrong_tone_is_heard_wherever_it_falls() {
    assert_eq!(wrong_tones_with_leads_every(990), (3 * 39, 0, 3 * 39));
}

// @internal
#[test]
fn a_tone_that_falls_outside_the_second_voices_listening_is_not_heard() {
    assert_eq!(heard_outside_the_listening_every(330), (30, Vec::new()));
}

/// The first voice reads its chunk of the second, or the second its chunk
/// of the first, so long after the other that the first voice's three tones
/// all fall before the second voice listens or after its last window: both
/// phones fail the audio check. A limit of starting each voice on its own
/// read (vauchi/private#1596); the three schedules are the critics'.
// @internal
#[test]
fn both_phones_fail_the_audio_check_when_one_reads_its_chunk_too_long_after_the_other() {
    for (first_reads_at_ms, second_reads_at_ms) in
        [(4_500, 20_000), (3_000, 19_000), (26_000, 3_000)]
    {
        let mut room =
            Room::with_chunks_read_at(first_reads_at_ms, second_reads_at_ms, PEER_TONE_LEVEL);

        room.run_pinned();

        assert_eq!(
            (
                room.first.outcome,
                room.second.outcome,
                room.tones_from(true).len(),
                room.second.listen_commands.len()
            ),
            (Some(Failed), Some(Failed), 3, 6),
            "chunks read at {first_reads_at_ms} and {second_reads_at_ms} ms"
        );
    }
}

// @internal — the three sweeps above, to the 10 ms: about 15,000 rooms and
// 36 minutes of one core, too slow for a push pipeline. No pipeline runs it
// yet; run it by hand with `--ignored` (vauchi/private#1596).
#[test]
#[ignore = "slow: about 15,000 rooms, 36 core-minutes; no pipeline runs it yet"]
fn every_10_ms_a_tone_in_the_listening_is_heard_and_no_other_is() {
    assert_eq!(not_heard_with_leads_every(10), (3_669, Vec::new()));
    assert_eq!(wrong_tones_with_leads_every(10), (3 * 3_669, 0, 3 * 3_669));
    assert_eq!(heard_outside_the_listening_every(10), (934, Vec::new()));
}

/// A second voice that has just started to listen, in a silent room.
fn a_listening_second_voice() -> Room {
    let mut room = Room::with_chunks_read_at(PINNED_FROM_MS, PINNED_FROM_MS, 0.0);
    while room.second.listen_commands.is_empty() {
        room.tick();
    }
    room
}

/// One recording handed to the second voice `at_ms`, closing its window:
/// the audio check's outcome, if this recording decided it.
fn the_second_voice_records(
    room: &mut Room,
    samples: Vec<f32>,
    sample_rate: u32,
    at_ms: u64,
) -> Option<AudioProximityState> {
    let event = room.second.machine.handle_hardware_event(
        &Event::AudioSamplesRecorded {
            samples,
            sample_rate,
        },
        at_ms,
    );
    match event {
        MultiStageEvent::AudioProximityChanged(state) => Some(state),
        _ => None,
    }
}

/// A four-second window at the room's rate that ends in `front`.
fn a_window_ending_in(front: &[f32]) -> Vec<f32> {
    let mut window = vec![0.0; SECOND_VOICE_WINDOW_SAMPLES - front.len()];
    window.extend(front.iter().map(|sample| sample * PEER_TONE_LEVEL));
    window
}

/// A window of `samples_long` at its own rate that begins with `back`.
fn a_window_beginning_with(back: &[f32], samples_long: usize) -> Vec<f32> {
    let mut window: Vec<f32> = back.iter().map(|sample| sample * PEER_TONE_LEVEL).collect();
    window.resize(samples_long, 0.0);
    window
}

/// The second voice's window ends in the first part of a tone and its next
/// window begins with the rest of one. The two parts of one tone are heard,
/// wherever the cut. The first part of one tone and the rest of another
/// are not, cut where each part holds at least 24 of the 128 bits: two
/// different ids agree on those by chance once in 2^24.
// @internal
#[test]
fn a_tone_cut_by_a_window_edge_is_heard_and_two_parts_of_different_tones_are_not() {
    let config = AudioConfig::default();
    let third_phone = tone_of_a_third_phone();
    let mut heard = Vec::new();

    let one_tone = (10..1_340).step_by(20).map(|cut_ms| (cut_ms, true, true));
    let two_tones = (300..=1_090)
        .step_by(20)
        .flat_map(|cut_ms| [(cut_ms, true, false), (cut_ms, false, true)]);
    for (cut_ms, front_is_the_peers, back_is_the_peers) in one_tone.chain(two_tones) {
        let mut room = a_listening_second_voice();
        let peers = generate_fsk_samples(&room.first.session_id, &config);
        let tone = |of_the_peer: bool| if of_the_peer { &peers } else { &third_phone };
        let cut = cut_ms * SAMPLE_RATE as usize / 1000;
        let ends_in_a_tone = a_window_ending_in(&tone(front_is_the_peers)[..cut]);
        let begins_in_a_tone =
            a_window_beginning_with(&tone(back_is_the_peers)[cut..], SECOND_VOICE_WINDOW_SAMPLES);
        let closes_ms = room.now_ms + SECOND_VOICE_WINDOW_MS;

        let first = the_second_voice_records(&mut room, ends_in_a_tone, SAMPLE_RATE, closes_ms);
        let next = the_second_voice_records(
            &mut room,
            begins_in_a_tone,
            SAMPLE_RATE,
            closes_ms + SECOND_VOICE_WINDOW_MS,
        );
        heard.push((
            cut_ms,
            front_is_the_peers,
            back_is_the_peers,
            first.or(next),
        ));
    }

    let expected: Vec<_> = heard
        .iter()
        .map(|(cut_ms, front, back, _)| {
            let one_tone = *front && *back;
            (*cut_ms, *front, *back, one_tone.then_some(Confirmed))
        })
        .collect();
    assert_eq!(heard, expected);
}

/// The two parts of the peer's tone, cut 670 ms in, are heard only when the
/// recording holding the rest is the next window's, beginning as the other
/// ends. Handed over at the same moment, a window later than that or ten
/// seconds later, the rest is decoded alone and the check goes on.
// @internal
#[test]
fn two_parts_of_a_tone_are_heard_only_from_neighbouring_windows() {
    let mut heard = Vec::new();
    for next_closes_after_ms in [
        SECOND_VOICE_WINDOW_MS,
        0,
        2 * SECOND_VOICE_WINDOW_MS,
        14_000,
    ] {
        let mut room = a_listening_second_voice();
        let peers = generate_fsk_samples(&room.first.session_id, &AudioConfig::default());
        let cut = 670 * SAMPLE_RATE as usize / 1000;
        let closes_ms = room.now_ms + SECOND_VOICE_WINDOW_MS;

        let first = the_second_voice_records(
            &mut room,
            a_window_ending_in(&peers[..cut]),
            SAMPLE_RATE,
            closes_ms,
        );
        let next = the_second_voice_records(
            &mut room,
            a_window_beginning_with(&peers[cut..], SECOND_VOICE_WINDOW_SAMPLES),
            SAMPLE_RATE,
            closes_ms + next_closes_after_ms,
        );
        heard.push((next_closes_after_ms, first.or(next)));
    }

    assert_eq!(
        heard,
        [
            (SECOND_VOICE_WINDOW_MS, Some(Confirmed)),
            (0, None),
            (2 * SECOND_VOICE_WINDOW_MS, None),
            (14_000, None),
        ]
    );
}

/// The microphone's rate changes between two windows, the first ending in
/// part of the peer's tone: the parts are not joined, and the peer's whole
/// tone in the window at the new rate is heard.
// @internal
#[test]
fn a_whole_tone_in_a_window_at_a_new_sample_rate_is_heard() {
    const NEW_RATE: u32 = 48_000;
    let mut room = a_listening_second_voice();
    let at_the_old_rate = generate_fsk_samples(&room.first.session_id, &AudioConfig::default());
    let at_the_new_rate = generate_fsk_samples(
        &room.first.session_id,
        &AudioConfig {
            sample_rate: NEW_RATE,
            ..AudioConfig::default()
        },
    );
    let mut whole_tone_a_second_in = vec![0.0; NEW_RATE as usize];
    whole_tone_a_second_in.extend_from_slice(&at_the_new_rate);
    let closes_ms = room.now_ms + SECOND_VOICE_WINDOW_MS;

    let first = the_second_voice_records(
        &mut room,
        a_window_ending_in(&at_the_old_rate[..500 * SAMPLE_RATE as usize / 1000]),
        SAMPLE_RATE,
        closes_ms,
    );
    let next = the_second_voice_records(
        &mut room,
        a_window_beginning_with(&whole_tone_a_second_in, 4 * NEW_RATE as usize),
        NEW_RATE,
        closes_ms + SECOND_VOICE_WINDOW_MS,
    );

    assert_eq!((first, next), (None, Some(Confirmed)));
}

/// However the audio check ends, the second voice keeps none of what its
/// microphone recorded: it heard its peer, its windows ran out, the step
/// timed out, the exchange was cancelled or the shell reported a failed
/// microphone. Each starts from a silent window whose end it kept.
// @internal
#[cfg(feature = "testing")]
#[test]
fn no_recording_is_kept_once_the_audio_check_ends() {
    type Ending = fn(&mut Room, u64) -> bool;
    let endings: [(&str, Ending); 5] = [
        ("heard", |room, closes_ms| {
            let mut whole_tone_a_second_in = vec![0.0; SAMPLE_RATE as usize];
            whole_tone_a_second_in.extend(generate_fsk_samples(
                &room.first.session_id,
                &AudioConfig::default(),
            ));
            let window =
                a_window_beginning_with(&whole_tone_a_second_in, SECOND_VOICE_WINDOW_SAMPLES);
            the_second_voice_records(
                room,
                window,
                SAMPLE_RATE,
                closes_ms + SECOND_VOICE_WINDOW_MS,
            ) == Some(Confirmed)
        }),
        ("windows used up", |room, closes_ms| {
            let outcomes: Vec<_> = (1..6)
                .map(|window| {
                    let silence = vec![0.0; SECOND_VOICE_WINDOW_SAMPLES];
                    let at_ms = closes_ms + window * SECOND_VOICE_WINDOW_MS;
                    the_second_voice_records(room, silence, SAMPLE_RATE, at_ms)
                })
                .collect();
            outcomes == [None, None, None, None, Some(Failed)]
        }),
        ("step timeout", |room, closes_ms| {
            room.second
                .machine
                .advance(closes_ms + MULTI_STAGE_STEP_TIMEOUT_MS + 1);
            matches!(room.second.machine.phase(), MultiStagePhase::Failed { reason } if reason.contains("timed out"))
        }),
        ("cancel", |room, _| {
            room.second.machine.cancel();
            room.second.machine.phase() == MultiStagePhase::Cancelled
        }),
        ("microphone failed", |room, closes_ms| {
            let failure = Event::HardwareError {
                transport: "microphone".into(),
                error: "input device lost".into(),
            };
            room.second
                .machine
                .handle_hardware_event(&failure, closes_ms + 1);
            matches!(room.second.machine.phase(), MultiStagePhase::Failed { .. })
        }),
    ];
    let mut kept = Vec::new();
    for (ending, end) in endings {
        let mut room = a_listening_second_voice();
        let closes_ms = room.now_ms + SECOND_VOICE_WINDOW_MS;
        let silence = vec![0.0; SECOND_VOICE_WINDOW_SAMPLES];
        the_second_voice_records(&mut room, silence, SAMPLE_RATE, closes_ms);
        let before = room.second.machine.retained_audio_samples();

        let ended = end(&mut room, closes_ms);

        kept.push((
            ending,
            before,
            ended,
            room.second.machine.retained_audio_samples(),
        ));
    }

    let one_tone = (SAMPLE_RATE as usize * 1_340) / 1_000;
    assert_eq!(kept, endings.map(|(ending, _)| (ending, one_tone, true, 0)));
}

/// The second voice waits for a chunk of the first with its microphone
/// closed; when none comes the exchange ends at the step timeout.
// @internal
#[test]
fn a_second_voice_that_never_reads_a_chunk_of_the_first_never_listens_and_times_out() {
    let mut room = Room::with_chunks_read_at(PINNED_FROM_MS, NEVER, PEER_TONE_LEVEL);

    while room.now_ms <= MULTI_STAGE_STEP_TIMEOUT_MS + 1_000 {
        room.tick();
    }

    assert_eq!(room.tones_from(true).len(), 3);
    assert_eq!(room.second.listen_commands, Vec::<u64>::new());
    assert_eq!(room.second.outcome, None);
    assert!(
        matches!(room.second.machine.phase(), MultiStagePhase::Failed { reason } if reason.contains("timed out")),
        "the second voice ends at the step timeout, got {:?}",
        room.second.machine.phase()
    );
}

/// Frames a camera misses before each one it reads, up to three in a row.
fn misses() -> impl Strategy<Value = Vec<bool>> {
    prop::collection::vec(0usize..=3, 1..16).prop_map(|runs| {
        runs.into_iter()
            .flat_map(|missed| std::iter::repeat_n(true, missed).chain([false]))
            .collect()
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    /// Each camera starts to read at its own moment within the step timeout
    /// and then misses frames now and then: both phones hear each other.
    // @internal
    #[test]
    fn whenever_each_camera_starts_to_read_both_phones_hear_each_other(
        first_reads_from_ms in 0u64..60_000,
        second_reads_from_ms in 0u64..60_000,
        first_misses in misses(),
        second_misses in misses(),
    ) {
        let mut room = Room::new(first_reads_from_ms, second_reads_from_ms, PEER_TONE_LEVEL);
        room.first.misses = first_misses;
        room.second.misses = second_misses;

        room.run_to_the_end();

        prop_assert_eq!(
            (room.first.outcome, room.second.outcome),
            (Some(Confirmed), Some(Confirmed))
        );
    }
}
