// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Two machines in a simulated room, for the audio closeness check taken in
//! turns (vauchi/private#1300): each plays through a speaker and records its
//! own tone, loud, and its peer's, quieter, as two phones did on the rig.
//! Time is a counter in milliseconds; nothing waits (CC-06).
//!
//! Each phone's camera reads every frame its peer shows from a moment on,
//! missing some of them when told to. A pinned read hands a phone its
//! peer's opening frame, and the first data chunk the peer showed, at an
//! exact moment, so a test can place each phone's start of the check
//! whatever frames the sessions draw (vauchi/private#1596).
//!
//! The sessions keep time on the room's clock, so their re-advertising and
//! link training follow the room's milliseconds, not how long a test took.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use vauchi_app::orchestrator::multi_stage_machine::{
    MULTI_STAGE_STEP_TIMEOUT_MS, MultiStageEvent, MultiStageMachine,
};

use vauchi_core::exchange::multistage::qr_codec::{StageQr, parse_qr};
use vauchi_core::exchange::{AudioProximityState, MultiStageSession};
use vauchi_core::monotonic::MonotonicClock;
use vauchi_core::{Command, Event};

use crate::signed_session::signed_session;

pub(crate) const SAMPLE_RATE: u32 = 44_100;
pub(crate) const STEP_MS: u64 = 100;
pub(crate) const OWN_TONE_LEVEL: f32 = 0.14;
pub(crate) const PEER_TONE_LEVEL: f32 = 0.01;
/// A camera that never reads, or a read that never comes.
pub(crate) const NEVER: u64 = u64::MAX;
/// A pinned read comes after each phone has shown a data chunk.
pub(crate) const PINNED_FROM_MS: u64 = 3_000;

/// The room's moment as the sessions' monotonic clock.
struct RoomClock {
    start: Instant,
    now_ms: AtomicU64,
}

impl MonotonicClock for RoomClock {
    fn now(&self) -> Instant {
        self.start + Duration::from_millis(self.now_ms.load(Ordering::Relaxed))
    }
}

/// The sample a moment in the room falls on.
fn sample_at(ms: u64) -> u64 {
    ms * u64::from(SAMPLE_RATE) / 1000
}

pub(crate) struct Tone {
    pub(crate) from_first_voice: bool,
    pub(crate) starts_ms: u64,
    pub(crate) samples: Vec<f32>,
}

pub(crate) struct Phone {
    pub(crate) machine: MultiStageMachine,
    pub(crate) session_id: [u8; 16],
    opening_frame: String,
    first_chunk: Option<String>,
    /// The camera reads nothing before this moment.
    pub(crate) reads_from_ms: u64,
    /// Whether the camera misses each frame it could read, in turn and
    /// round again; empty misses none.
    pub(crate) misses: Vec<bool>,
    reads_tried: usize,
    pub(crate) listening: Option<(u64, u64)>,
    pub(crate) listen_commands: Vec<u64>,
    pub(crate) outcome: Option<AudioProximityState>,
}

impl Phone {
    fn keep_its_first_chunk(&mut self, data: &str) {
        if self.first_chunk.is_none() && matches!(parse_qr(data), Ok(StageQr::Data { .. })) {
            self.first_chunk = Some(data.to_string());
        }
    }

    fn camera_reads(&mut self, now: u64) -> bool {
        if now < self.reads_from_ms {
            return false;
        }
        let missed = !self.misses.is_empty() && self.misses[self.reads_tried % self.misses.len()];
        self.reads_tried += 1;
        !missed
    }
}

/// At `at_ms` a phone reads its peer's opening frame and, with `chunk`, the
/// first data chunk the peer showed.
struct PinnedRead {
    at_ms: u64,
    by_first_voice: bool,
    chunk: bool,
}

pub(crate) struct Room {
    pub(crate) first: Phone,
    pub(crate) second: Phone,
    pub(crate) tones: Vec<Tone>,
    pub(crate) now_ms: u64,
    pub(crate) peer_tone_level: f32,
    /// What the first voice's speaker plays in place of its own tone.
    pub(crate) first_voice_plays: Option<Vec<f32>>,
    pinned_reads: Vec<PinnedRead>,
    clock: Arc<RoomClock>,
}

pub(crate) fn opening_session_id(machine: &mut MultiStageMachine) -> ([u8; 16], String) {
    let MultiStageEvent::QrFrameReady(frame) = machine.advance(0) else {
        panic!("a machine shows its opening frame first");
    };
    match parse_qr(&frame.data).expect("an opening frame parses") {
        StageQr::Init { session_id, .. } => (session_id, frame.data),
        _ => panic!("the first frame is the opening frame"),
    }
}

impl Room {
    /// Two TapHoverShake phones; `first` is the one with the lower session id.
    pub(crate) fn new(
        first_reads_from_ms: u64,
        second_reads_from_ms: u64,
        peer_tone_level: f32,
    ) -> Room {
        Room::of(
            MultiStageMachine::new_tap_hover_shake,
            first_reads_from_ms,
            second_reads_from_ms,
            peer_tone_level,
        )
    }

    pub(crate) fn of(
        machine: fn(MultiStageSession, u64) -> MultiStageMachine,
        first_reads_from_ms: u64,
        second_reads_from_ms: u64,
        peer_tone_level: f32,
    ) -> Room {
        let clock = Arc::new(RoomClock {
            start: Instant::now(),
            now_ms: AtomicU64::new(0),
        });
        let mut a = machine(signed_session("Alice").with_monotonic(clock.clone()), 0);
        let mut b = machine(signed_session("Bob").with_monotonic(clock.clone()), 0);
        let (id_a, opening_a) = opening_session_id(&mut a);
        let (id_b, opening_b) = opening_session_id(&mut b);
        let phone = |machine, session_id, opening_frame, reads_from_ms| Phone {
            machine,
            session_id,
            opening_frame,
            first_chunk: None,
            reads_from_ms,
            misses: Vec::new(),
            reads_tried: 0,
            listening: None,
            listen_commands: Vec::new(),
            outcome: None,
        };
        let (first, second) = if id_a < id_b {
            ((a, id_a, opening_a), (b, id_b, opening_b))
        } else {
            ((b, id_b, opening_b), (a, id_a, opening_a))
        };
        Room {
            first: phone(first.0, first.1, first.2, first_reads_from_ms),
            second: phone(second.0, second.1, second.2, second_reads_from_ms),
            tones: Vec::new(),
            now_ms: 0,
            peer_tone_level,
            first_voice_plays: None,
            pinned_reads: Vec::new(),
            clock,
        }
    }

    /// The first voice's camera, blind until `at_ms`, then reads the second
    /// voice's opening frame and a data chunk it showed earlier: the first
    /// voice plays exactly then, whatever frames were drawn.
    pub(crate) fn with_first_voice_catching_up_at(at_ms: u64) -> Room {
        let mut room = Room::new(at_ms + STEP_MS, 0, PEER_TONE_LEVEL);
        room.pinned_reads.push(PinnedRead {
            at_ms,
            by_first_voice: true,
            chunk: true,
        });
        room
    }

    /// Both cameras are blind but for the reads pinned here: at 0 each phone
    /// reads the other's opening frame, then the first voice reads the
    /// second's first chunk at `first_reads_a_chunk_at_ms`, and the second
    /// the first's at `second_reads_a_chunk_at_ms`. Run it with
    /// [`Room::run_pinned`].
    pub(crate) fn with_chunks_read_at(
        first_reads_a_chunk_at_ms: u64,
        second_reads_a_chunk_at_ms: u64,
        peer_tone_level: f32,
    ) -> Room {
        let mut room = Room::new(NEVER, NEVER, peer_tone_level);
        for (at_ms, by_first_voice, chunk) in [
            (0, true, false),
            (0, false, false),
            (first_reads_a_chunk_at_ms, true, true),
            (second_reads_a_chunk_at_ms, false, true),
        ] {
            room.pinned_reads.push(PinnedRead {
                at_ms,
                by_first_voice,
                chunk,
            });
        }
        room
    }

    pub(crate) fn tones_from(&self, first_voice: bool) -> Vec<&Tone> {
        self.tones
            .iter()
            .filter(|tone| tone.from_first_voice == first_voice)
            .collect()
    }

    pub(crate) fn both_decided(&self) -> bool {
        self.first.outcome.is_some() && self.second.outcome.is_some()
    }

    /// What the microphone of one phone holds for a window: every tone that
    /// overlaps it, its own loud and its peer's quiet, cut at the edges.
    pub(crate) fn recording(
        &self,
        for_first_voice: bool,
        opens_ms: u64,
        closes_ms: u64,
    ) -> Vec<f32> {
        let opens = sample_at(opens_ms);
        let mut out = vec![0.0f32; (sample_at(closes_ms) - opens) as usize];
        for tone in &self.tones {
            let level = if tone.from_first_voice == for_first_voice {
                OWN_TONE_LEVEL
            } else {
                self.peer_tone_level
            };
            for (index, sample) in tone.samples.iter().enumerate() {
                let at = sample_at(tone.starts_ms) + index as u64;
                if at >= opens
                    && let Some(slot) = out.get_mut((at - opens) as usize)
                {
                    *slot += sample * level;
                }
            }
        }
        out
    }

    fn phone(&mut self, first_voice: bool) -> &mut Phone {
        if first_voice {
            &mut self.first
        } else {
            &mut self.second
        }
    }

    fn run_commands(&mut self, of_first_voice: bool) {
        let now_ms = self.now_ms;
        let replacement = self.first_voice_plays.clone().filter(|_| of_first_voice);
        let phone = self.phone(of_first_voice);
        let mut commands = phone.machine.try_audio_handshake_start();
        commands.extend(phone.machine.take_audio_commands());
        for command in commands {
            match command {
                Command::AudioEmitChallenge { samples, .. } => self.tones.push(Tone {
                    from_first_voice: of_first_voice,
                    starts_ms: now_ms,
                    samples: replacement.clone().unwrap_or(samples),
                }),
                Command::AudioListenForResponse { timeout_ms, .. } => {
                    let phone = self.phone(of_first_voice);
                    phone.listening = Some((now_ms, now_ms + timeout_ms));
                    phone.listen_commands.push(now_ms);
                }
                _ => {}
            }
        }
    }

    fn note(&mut self, of_first_voice: bool, event: MultiStageEvent) {
        if let MultiStageEvent::AudioProximityChanged(state) = event {
            self.phone(of_first_voice).outcome = Some(state);
        }
        self.run_commands(of_first_voice);
    }

    fn read(&mut self, by_first_voice: bool, data: String, now: u64) {
        let event = self
            .phone(by_first_voice)
            .machine
            .handle_hardware_event(&Event::QrScanned { data }, now);
        self.note(by_first_voice, event);
    }

    fn read_what_is_pinned(&mut self, now: u64) {
        let (due, later): (Vec<PinnedRead>, Vec<PinnedRead>) =
            std::mem::take(&mut self.pinned_reads)
                .into_iter()
                .partition(|read| read.at_ms <= now);
        self.pinned_reads = later;
        for read in due {
            let peer = self.phone(!read.by_first_voice);
            let opening = peer.opening_frame.clone();
            let chunk = peer.first_chunk.clone();
            self.read(read.by_first_voice, opening, now);
            if read.chunk {
                let chunk = chunk.expect("the peer showed a data chunk before the pinned read");
                self.read(read.by_first_voice, chunk, now);
            }
        }
    }

    /// A phone whose window closed gets its recording.
    fn close_windows(&mut self, now: u64) {
        for of_first_voice in [true, false] {
            let Some((opens_ms, closes_ms)) = self
                .phone(of_first_voice)
                .listening
                .filter(|(_, closes_ms)| now >= *closes_ms)
            else {
                continue;
            };
            let samples = self.recording(of_first_voice, opens_ms, closes_ms);
            let phone = self.phone(of_first_voice);
            phone.listening = None;
            let event = phone.machine.handle_hardware_event(
                &Event::AudioSamplesRecorded {
                    samples,
                    sample_rate: SAMPLE_RATE,
                },
                now,
            );
            self.note(of_first_voice, event);
        }
    }

    /// One tick: each phone shows its next frame to the other's camera, and
    /// a phone whose window closed gets its recording.
    pub(crate) fn tick(&mut self) {
        let now = self.now_ms;
        self.clock.now_ms.store(now, Ordering::Relaxed);
        let first_frame = self.first.machine.advance(now);
        let second_frame = self.second.machine.advance(now);
        self.run_commands(true);
        self.run_commands(false);
        let shown: Vec<(bool, String)> = [(false, first_frame), (true, second_frame)]
            .into_iter()
            .filter_map(|(by_first_voice, frame)| match frame {
                MultiStageEvent::QrFrameReady(frame) => Some((by_first_voice, frame.data)),
                _ => None,
            })
            .collect();
        for (by_first_voice, data) in &shown {
            self.phone(!*by_first_voice).keep_its_first_chunk(data);
        }
        self.read_what_is_pinned(now);
        for (by_first_voice, data) in shown {
            if self.phone(by_first_voice).camera_reads(now) {
                self.read(by_first_voice, data, now);
            }
        }
        self.close_windows(now);
        self.now_ms += STEP_MS;
    }

    /// Run until both phones have the check's result, or the step timeout
    /// passed.
    pub(crate) fn run_to_the_end(&mut self) {
        while self.now_ms < MULTI_STAGE_STEP_TIMEOUT_MS && !self.both_decided() {
            self.tick();
        }
    }

    /// Run a room of pinned reads: tick until each phone has shown a data
    /// chunk, then go from one pinned read or closing window to the next,
    /// to the millisecond. Frames drawn after that change nothing, since
    /// both cameras are blind.
    pub(crate) fn run_pinned(&mut self) {
        while self.first.first_chunk.is_none() || self.second.first_chunk.is_none() {
            assert!(
                self.now_ms < PINNED_FROM_MS,
                "each phone shows a data chunk before {PINNED_FROM_MS} ms"
            );
            self.tick();
        }
        while !self.both_decided() {
            let closing = [self.first.listening, self.second.listening]
                .into_iter()
                .flatten()
                .map(|(_, closes_ms)| closes_ms);
            let Some(next) = self
                .pinned_reads
                .iter()
                .map(|read| read.at_ms)
                .chain(closing)
                .min()
                .filter(|next| *next < MULTI_STAGE_STEP_TIMEOUT_MS)
            else {
                break;
            };
            self.now_ms = next.max(self.now_ms);
            let now = self.now_ms;
            self.clock.now_ms.store(now, Ordering::Relaxed);
            self.read_what_is_pinned(now);
            self.close_windows(now);
        }
    }
}

pub(crate) fn tone_ms(tone: &Tone) -> u64 {
    tone.samples.len() as u64 * 1000 / SAMPLE_RATE as u64
}
