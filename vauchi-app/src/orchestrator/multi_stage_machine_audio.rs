// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The audio closeness check, taken in turns (vauchi/private#1300). A child
//! module because `multi_stage_machine.rs` is at the file-size limit (VRS04);
//! loaded via `#[path]` from the parent.
//!
//! Only TapHoverShake runs it. Each phone plays its session id as a tone
//! and wants to hear its peer's.
//! Two phones that each played once, the moment they first read the other,
//! never heard each other on the rig (2026-11-19): the later reader was not
//! listening yet when the earlier one played, and each recorded its own
//! tone first. So:
//!
//! - the phone with the lower session id is the first voice. Each phone
//!   starts its part once it holds a data chunk from its peer, sealed under
//!   the key of both opening frames: the first voice plays, the second
//!   listens. The two moments are usually a frame apart, in either order.
//!   A second voice that started on its peer's opening frame alone listened
//!   from long before a first voice whose camera was late, and its windows
//!   ran out before the tones came (vauchi/private#1596);
//! - the second voice only listens until it has heard the first voice, then
//!   answers once;
//! - the first voice listens through its own tone and the answer, and both
//!   look for the peer's id among every message in a recording;
//! - a round that heard nothing is repeated a bounded number of times;
//! - a tone cut by the end of one recording is heard with the start of the
//!   next: a phone keeps the last tone's length of each recording until the
//!   next comes, and zeroes it when the check or the exchange ends, however
//!   it ends. It joins it only to a recording at the same rate that began
//!   as the kept one ended, which is the next window's; a gap of a few
//!   milliseconds the clock cannot show still loses the tone. The two
//!   windows also differ in length, so a cut tone can fall whole into a
//!   later one.

use vauchi_core::Command;
use vauchi_core::exchange::{AudioConfig, AudioProximityState, ProtocolState, audio_modem};
use zeroize::Zeroizing;

use super::{MultiStageEvent, MultiStageMachine, MultiStageMode};

const SESSION_ID_BYTES: usize = 16;
const SECOND_VOICE_WINDOW_MS: u64 = 4_000;
/// The answer starts when the second voice's window that holds the end of
/// the first voice's tone closes, at most 5.34 seconds after the tone
/// began, and ends before the first voice's next tone.
const FIRST_VOICE_WINDOW_MS: u64 = 7_000;
const FIRST_VOICE_ROUNDS: u8 = 3;
/// Long enough to hear the first voice's third tone when its first came as
/// the second voice started to listen.
const SECOND_VOICE_WINDOWS: u8 = 6;
/// One tone: the modem's 50 ms preamble, two gaps of 5 ms and 128 bits of
/// 10 ms. A tone cut by the end of a recording began at most this long
/// before it.
const TONE_MS: u64 = 1_340;
/// A recording that began this close to the end of the one before is the
/// next window's: after a missed window it would begin a whole window
/// later.
const NEXT_WINDOW_SLACK_MS: u64 = SECOND_VOICE_WINDOW_MS / 2;

// Bound native input before resampling; allow a buffer beyond the longest
// capture this machine asks for.
const AUDIO_CAPTURE_MAX_RATE: u32 = 192_000;
const AUDIO_CAPTURE_MAX_SECONDS: u64 = FIRST_VOICE_WINDOW_MS / 1000 + 1;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Voice {
    First,
    Second,
}

/// The last tone's length of this check's latest recording, kept to be
/// joined to the start of the next window's, and when it was handed over.
pub(super) struct AudioTail {
    sample_rate: u32,
    ended_ms: u64,
    samples: Zeroizing<Vec<f32>>,
}

impl Voice {
    fn rounds(self) -> u8 {
        match self {
            Voice::First => FIRST_VOICE_ROUNDS,
            Voice::Second => SECOND_VOICE_WINDOWS,
        }
    }
}

impl MultiStageMachine {
    /// Start this phone's part of the audio check when its turn has come.
    /// Called on every machine event; returns commands once.
    ///
    /// Glance and Hover return nothing. Hover's proof of closeness is the
    /// two phones reading each other's codes at the same time; it plays no
    /// tone and does not touch the microphone (owner, 2026-11-19).
    pub fn try_audio_handshake_start(&mut self) -> Vec<Command> {
        if !self.runs_the_audio_check()
            || self.inner.audio_proximity() != AudioProximityState::Pending
        {
            return Vec::new();
        }
        let Some(voice) = self.voice() else {
            return Vec::new();
        };
        if !self.holds_a_chunk_of_the_peer() {
            return Vec::new();
        }
        if self
            .inner
            .set_audio_proximity(AudioProximityState::Listening)
            .is_err()
        {
            return Vec::new();
        }
        self.audio_rounds = 1;
        self.audio_round(voice)
    }

    /// Microphone samples this machine still holds from the audio check.
    #[cfg(feature = "testing")]
    pub fn retained_audio_samples(&self) -> usize {
        self.audio_tail
            .as_ref()
            .map_or(0, |tail| tail.samples.len())
    }

    /// Commands the audio check produced while handling an event: the next
    /// round, or the second voice's answer.
    pub fn take_audio_commands(&mut self) -> Vec<Command> {
        std::mem::take(&mut self.audio_commands)
    }

    /// One recording from the shell. The check is confirmed when it holds
    /// the peer's session id, repeated while rounds are left, and failed
    /// after the last. A recording outside a round changes nothing.
    pub(super) fn process_audio_samples(
        &mut self,
        samples: &[f32],
        sample_rate: u32,
        now: u64,
    ) -> MultiStageEvent {
        if !self.runs_the_audio_check()
            || self.inner.audio_proximity() != AudioProximityState::Listening
        {
            return MultiStageEvent::None;
        }
        let Some(voice) = self.voice() else {
            return MultiStageEvent::None;
        };
        if self.recording_holds_the_peers_tone(samples, sample_rate, now) {
            if voice == Voice::Second {
                let answer = self.own_tone(&AudioConfig::default());
                self.audio_commands.push(answer);
            }
            return self.end_the_audio_check(AudioProximityState::Confirmed);
        }
        if self.audio_rounds < voice.rounds() {
            self.audio_rounds += 1;
            let next = self.audio_round(voice);
            self.audio_commands.extend(next);
            return MultiStageEvent::None;
        }
        self.end_the_audio_check(AudioProximityState::Failed)
    }

    fn runs_the_audio_check(&self) -> bool {
        self.mode == MultiStageMode::TapHoverShake
    }

    /// Both phones know both session ids once each has read the other's
    /// opening frame, so both arrive at the same order.
    fn voice(&self) -> Option<Voice> {
        let peer = self.inner.peer_session_id()?;
        Some(if self.inner.session_id() < peer {
            Voice::First
        } else {
            Voice::Second
        })
    }

    /// A data chunk is sealed under the key of both opening frames, so one
    /// from the peer proves both phones have read each other's.
    fn holds_a_chunk_of_the_peer(&self) -> bool {
        match self.inner.get_state() {
            ProtocolState::Transferring {
                chunks_received, ..
            } => chunks_received > 0,
            ProtocolState::Verifying | ProtocolState::Confirming | ProtocolState::Finalized => true,
            _ => false,
        }
    }

    fn audio_round(&self, voice: Voice) -> Vec<Command> {
        let config = AudioConfig::default();
        let sample_rate = config.sample_rate;
        match voice {
            Voice::First => vec![
                self.own_tone(&config),
                Command::AudioListenForResponse {
                    timeout_ms: FIRST_VOICE_WINDOW_MS,
                    sample_rate,
                },
            ],
            Voice::Second => vec![Command::AudioListenForResponse {
                timeout_ms: SECOND_VOICE_WINDOW_MS,
                sample_rate,
            }],
        }
    }

    fn own_tone(&self, config: &AudioConfig) -> Command {
        Command::AudioEmitChallenge {
            samples: audio_modem::generate_fsk_samples(&self.inner.session_id(), config),
            sample_rate: config.sample_rate,
        }
    }

    /// Whether the recording, or the end of the previous window's joined to
    /// its start, holds the peer's tone. Keeps the recording's last tone
    /// length for the next one.
    fn recording_holds_the_peers_tone(
        &mut self,
        samples: &[f32],
        sample_rate: u32,
        now: u64,
    ) -> bool {
        let config = AudioConfig::default();
        let maximum_samples = u64::from(sample_rate)
            .checked_mul(AUDIO_CAPTURE_MAX_SECONDS)
            .and_then(|count| usize::try_from(count).ok());
        let valid_capture = sample_rate > 2 * (config.carrier_frequency + config.frequency_shift)
            && sample_rate <= AUDIO_CAPTURE_MAX_RATE
            && !samples.is_empty()
            && maximum_samples.is_some_and(|limit| samples.len() <= limit)
            && samples.iter().all(|sample| sample.is_finite());
        let earlier_end = self.audio_tail.take();
        if !valid_capture {
            return false;
        }
        let tone_samples = usize::try_from(u64::from(sample_rate) * TONE_MS / 1000)
            .map_or(samples.len(), |count| count.min(samples.len()));
        let recorded_ms = u64::try_from(samples.len()).map_or(u64::MAX, |count| {
            count.saturating_mul(1000) / u64::from(sample_rate)
        });
        let started_ms = now.saturating_sub(recorded_ms);
        self.audio_tail = Some(AudioTail {
            sample_rate,
            ended_ms: now,
            samples: Zeroizing::new(samples[samples.len() - tone_samples..].to_vec()),
        });
        let across_the_edge = earlier_end
            .filter(|earlier| {
                earlier.sample_rate == sample_rate
                    && earlier.ended_ms.abs_diff(started_ms) <= NEXT_WINDOW_SLACK_MS
            })
            .map(|earlier| {
                // Sized up front: a growing buffer would leave its first copy
                // unzeroed.
                let mut joined =
                    Zeroizing::new(Vec::with_capacity(earlier.samples.len() + tone_samples));
                joined.extend_from_slice(&earlier.samples);
                joined.extend_from_slice(&samples[..tone_samples]);
                joined
            });
        self.holds_the_peers_id(samples, sample_rate)
            || across_the_edge.is_some_and(|joined| self.holds_the_peers_id(&joined, sample_rate))
    }

    fn holds_the_peers_id(&self, samples: &[f32], sample_rate: u32) -> bool {
        let config = AudioConfig::default();
        audio_modem::decode_fsk_messages(samples, sample_rate, &config, SESSION_ID_BYTES)
            .iter()
            .any(|message| self.inner.verify_audio_response(message) == Some(true))
    }

    fn end_the_audio_check(&mut self, state: AudioProximityState) -> MultiStageEvent {
        self.audio_tail = None;
        if self.inner.set_audio_proximity(state).is_err() {
            return MultiStageEvent::None;
        }
        MultiStageEvent::AudioProximityChanged(state)
    }
}
