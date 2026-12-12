// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Two machines in a simulated room, for the audio closeness check taken in
//! turns (vauchi/private#1300): each plays through a speaker and records its
//! own tone, loud, and its peer's, quieter, as two phones did on the rig.
//! Time is a counter in milliseconds; nothing waits (CC-06).

use vauchi_app::orchestrator::multi_stage_machine::{MultiStageEvent, MultiStageMachine};
use vauchi_core::exchange::multistage::qr_codec::{StageQr, parse_qr};
use vauchi_core::exchange::{AudioProximityState, MultiStageSession};
use vauchi_core::{Command, Event};

use crate::signed_session::signed_session;

pub(crate) const SAMPLE_RATE: u32 = 44_100;
pub(crate) const STEP_MS: u64 = 100;
pub(crate) const OWN_TONE_LEVEL: f32 = 0.14;
pub(crate) const PEER_TONE_LEVEL: f32 = 0.01;

pub(crate) struct Tone {
    pub(crate) from_first_voice: bool,
    pub(crate) starts_ms: u64,
    pub(crate) samples: Vec<f32>,
}

pub(crate) struct Phone {
    pub(crate) machine: MultiStageMachine,
    /// The camera reads nothing before this moment.
    pub(crate) reads_from_ms: u64,
    pub(crate) listening: Option<(u64, u64)>,
    pub(crate) listen_commands: Vec<u64>,
    pub(crate) outcome: Option<AudioProximityState>,
}

pub(crate) struct Room {
    pub(crate) first: Phone,
    pub(crate) second: Phone,
    pub(crate) tones: Vec<Tone>,
    pub(crate) now_ms: u64,
    pub(crate) peer_tone_level: f32,
    /// The moment the first voice's camera, blind until then, reads the
    /// second voice's opening frame and a data chunk it showed earlier:
    /// the first voice plays exactly then, whatever frames were drawn.
    pub(crate) first_catches_up_at_ms: Option<u64>,
    pub(crate) second_opening_frame: Option<String>,
    pub(crate) second_data_frame: Option<String>,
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
        let mut a = machine(signed_session("Alice"), 0);
        let mut b = machine(signed_session("Bob"), 0);
        let (id_a, _) = opening_session_id(&mut a);
        let (id_b, _) = opening_session_id(&mut b);
        let (first, second) = if id_a < id_b { (a, b) } else { (b, a) };
        let phone = |machine, reads_from_ms| Phone {
            machine,
            reads_from_ms,
            listening: None,
            listen_commands: Vec::new(),
            outcome: None,
        };
        Room {
            first: phone(first, first_reads_from_ms),
            second: phone(second, second_reads_from_ms),
            tones: Vec::new(),
            now_ms: 0,
            peer_tone_level,
            first_catches_up_at_ms: None,
            second_opening_frame: None,
            second_data_frame: None,
        }
    }

    pub(crate) fn with_first_voice_catching_up_at(at_ms: u64) -> Room {
        let mut room = Room::new(u64::MAX, 0, PEER_TONE_LEVEL);
        room.first_catches_up_at_ms = Some(at_ms);
        room
    }

    fn keep_for_a_late_first_voice(&mut self, data: &str) {
        match parse_qr(data) {
            Ok(StageQr::Init { .. }) if self.second_opening_frame.is_none() => {
                self.second_opening_frame = Some(data.to_string());
            }
            Ok(StageQr::Data { .. }) if self.second_data_frame.is_none() => {
                self.second_data_frame = Some(data.to_string());
            }
            _ => {}
        }
    }

    fn first_catches_up(&mut self, now: u64) {
        let frames = [
            self.second_opening_frame.take(),
            self.second_data_frame.take(),
        ];
        for data in frames {
            let data = data.expect("the second voice showed its opening frame and a chunk");
            let event = self
                .first
                .machine
                .handle_hardware_event(&Event::QrScanned { data }, now);
            self.note(true, event);
        }
        self.first.reads_from_ms = now + STEP_MS;
    }

    pub(crate) fn tones_from(&self, first_voice: bool) -> Vec<&Tone> {
        self.tones
            .iter()
            .filter(|tone| tone.from_first_voice == first_voice)
            .collect()
    }

    /// What the microphone of one phone holds for a window: every tone that
    /// overlaps it, its own loud and its peer's quiet, cut at the edges.
    fn recording(&self, for_first_voice: bool, opens_ms: u64, closes_ms: u64) -> Vec<f32> {
        let per_ms = SAMPLE_RATE as u64 / 1000;
        let mut out = vec![0.0f32; ((closes_ms - opens_ms) * per_ms) as usize];
        for tone in &self.tones {
            let level = if tone.from_first_voice == for_first_voice {
                OWN_TONE_LEVEL
            } else {
                self.peer_tone_level
            };
            for (index, sample) in tone.samples.iter().enumerate() {
                let at = tone.starts_ms * per_ms + index as u64;
                if at >= opens_ms * per_ms
                    && let Some(slot) = out.get_mut((at - opens_ms * per_ms) as usize)
                {
                    *slot += sample * level;
                }
            }
        }
        out
    }

    fn run_commands(&mut self, of_first_voice: bool) {
        let now_ms = self.now_ms;
        let phone = if of_first_voice {
            &mut self.first
        } else {
            &mut self.second
        };
        let mut commands = phone.machine.try_audio_handshake_start();
        commands.extend(phone.machine.take_audio_commands());
        for command in commands {
            match command {
                Command::AudioEmitChallenge { samples, .. } => self.tones.push(Tone {
                    from_first_voice: of_first_voice,
                    starts_ms: now_ms,
                    samples,
                }),
                Command::AudioListenForResponse { timeout_ms, .. } => {
                    phone.listening = Some((now_ms, now_ms + timeout_ms));
                    phone.listen_commands.push(now_ms);
                }
                _ => {}
            }
        }
    }

    fn note(&mut self, of_first_voice: bool, event: MultiStageEvent) {
        if let MultiStageEvent::AudioProximityChanged(state) = event {
            let phone = if of_first_voice {
                &mut self.first
            } else {
                &mut self.second
            };
            phone.outcome = Some(state);
        }
        self.run_commands(of_first_voice);
    }

    /// One tick: each phone shows its next frame to the other's camera, and
    /// a phone whose window closed gets its recording.
    pub(crate) fn tick(&mut self) {
        let now = self.now_ms;
        let first_frame = self.first.machine.advance(now);
        let second_frame = self.second.machine.advance(now);
        self.run_commands(true);
        self.run_commands(false);
        if let Some(at_ms) = self.first_catches_up_at_ms {
            if let MultiStageEvent::QrFrameReady(frame) = &second_frame {
                self.keep_for_a_late_first_voice(&frame.data);
            }
            if now == at_ms {
                self.first_catches_up(now);
            }
        }
        if let MultiStageEvent::QrFrameReady(frame) = first_frame
            && now >= self.second.reads_from_ms
        {
            let event = self
                .second
                .machine
                .handle_hardware_event(&Event::QrScanned { data: frame.data }, now);
            self.note(false, event);
        }
        if let MultiStageEvent::QrFrameReady(frame) = second_frame
            && now >= self.first.reads_from_ms
        {
            let event = self
                .first
                .machine
                .handle_hardware_event(&Event::QrScanned { data: frame.data }, now);
            self.note(true, event);
        }
        for of_first_voice in [true, false] {
            let window = if of_first_voice {
                self.first.listening
            } else {
                self.second.listening
            };
            let Some((opens_ms, closes_ms)) = window.filter(|(_, closes_ms)| now >= *closes_ms)
            else {
                continue;
            };
            let samples = self.recording(of_first_voice, opens_ms, closes_ms);
            let phone = if of_first_voice {
                &mut self.first
            } else {
                &mut self.second
            };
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
        self.now_ms += STEP_MS;
    }

    /// Run until both phones have the check's result, or a minute passed.
    pub(crate) fn run_to_the_end(&mut self) {
        while self.now_ms < 60_000
            && (self.first.outcome.is_none() || self.second.outcome.is_none())
        {
            self.tick();
        }
    }
}

pub(crate) fn tone_ms(tone: &Tone) -> u64 {
    tone.samples.len() as u64 * 1000 / SAMPLE_RATE as u64
}
