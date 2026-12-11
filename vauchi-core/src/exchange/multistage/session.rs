// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Multi-stage exchange session state machine.
//!
//! Manages the full 5-stage atomic QR exchange protocol:
//! `IDLE → ADVERTISING → DISCOVERED → TRANSFERRING → VERIFYING → CONFIRMING → COMPLETE → FINALIZED`
//!
//! Each session holds local card data, ephemeral X25519 keys for transport
//! encryption, an Ed25519 identity keypair, and a commitment scheme that
//! ensures atomicity (neither side can decrypt until both reveal keys are exchanged).
//!
//! Resilience features:
//! - One final frame (reveal key + confirmation tag) for single-scan
//!   finalization from Verifying or Confirming
//! - Adaptive QR display durations per stage
//! - FAIL QR type for immediate peer abort notification
//! - Link training: every frame is drawn at a layout the peer's camera
//!   reads (`link_trainer`)

use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::monotonic::{MonotonicClock, SystemMonotonicClock};

use chacha20poly1305::ChaCha20Poly1305;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use x25519_dalek::{PublicKey as X25519Public, StaticSecret as X25519Secret};
use zeroize::Zeroize;

use super::accel_envelope;
use super::chunker::{Chunker, ReassemblyBuffer};
use super::commitment::Commitment;
use super::confirmation::{self, Ending, Holding, Side, TagKind, TagLabel};
use super::link_trainer::{self, LinkTrainer};
use super::payload::{self, PeerPayload};
use super::qr_codec::{self, Frame, QrCodecError, StageQr};
use super::training_header::TrainingHeader;
use super::types::{
    AccelerometerProximityState, AudioProximityState, ChunkBitmap, LinkFeedback, ProtocolState,
    QrPayload,
};
use crate::card::ContactCard;
use crate::identity::Identity;

use crate::crypto::x25519::X25519KeyPair;
use crate::crypto::{DoubleRatchetState, SymmetricKey};
use crate::exchange::ratchet_bootstrap;

/// ADR-071. A session past `Advertising` re-handshakes when its peer restarts.
/// Two people never tap the same second, so whichever side scans first runs
/// ahead — and from `Verifying` on it can no longer accept the other's INIT.
/// Device-observed as 19 decodes per second in which not one frame was usable
/// by either side (`2026-08-18-hover-transfer-stalls-on-the-last-chunk`).
///
/// Silence this long is a stall, not a pause: a healthy exchange advances
/// every few frames at a ~300 ms cadence.
const REJOIN_IDLE: Duration = Duration::from_secs(5);
/// One stray decode of a bystander's QR must not reset anything.
const REJOIN_INIT_THRESHOLD: u16 = 3;
/// Keeps two sides that reset together from thrashing.
const REJOIN_COOLDOWN: Duration = Duration::from_secs(5);

/// HKDF info string for transport key derivation.
const HKDF_INFO: &[u8] = b"vauchi-multistage-v1";

/// Domain prefix of a DATA frame chunk's associated data (`DAT5`).
const DATA_FRAME_AD_DOMAIN: &[u8] = b"vauchi-multistage-data-v5";

/// How long to keep showing the final frame after Finalized, so the peer
/// can read it and finalize too. The user sees "Contact exchanged!"
/// immediately (save on Finalized) while the code stays up in the
/// background.
const FINALIZED_GRACE_DURATION: Duration = Duration::from_secs(60);
/// How long a finalized phone keeps showing its confirm while a person is
/// asked whether to reconnect (vauchi/private#1285). The app ends the
/// question at 120 s; this is the session's own stop if the app never does.
const DECISION_CEILING: Duration = Duration::from_secs(150);

/// How long a saved phone shows BOTH, so its peer can read it and stop too
/// (design D6, maintainer 2026-10-01).
pub const BOTH_LINGER: Duration = Duration::from_secs(3);

/// BOTH's linger when a person was asked whether to reconnect: the phone
/// that answered starts its camera again on the answer, and at 14 cm a
/// Pixel 3a read nothing within `BOTH_LINGER` (rig, 2026-11-22,
/// vauchi/private#1330; owner's choice of 10 s the same day). A peer that
/// reads it sooner shows BOTH, which stops this phone at once.
pub const BOTH_LINGER_AFTER_A_QUESTION: Duration = Duration::from_secs(10);

/// How long a phone that rejected its peer, or could not save it, shows
/// FAIL, so the peer stops instead of waiting out its timeout
/// (vauchi/private#1217).
pub const FAIL_LINGER: Duration = Duration::from_secs(3);

/// How long after `set_audio_proximity(Listening)` to wait for an
/// audio response before the cycle thread transitions the inner
/// state to Failed (Phase 1.C.7 of the Hover graduation plan). Mirror
/// of `MobileMultiStageSession::AUDIO_LISTEN_TIMEOUT_MS` — the
/// platform-layer constant scopes the adapter-side listen window;
/// this core-side budget is the defensive backstop in case the
/// adapter is silent (ADR-031: core does not trust hardware to
/// honour its `timeout_ms` honestly). The check is invoked by the
/// cycle thread via [`MultiStageSession::check_and_apply_audio_timeout`].
const AUDIO_LISTEN_TIMEOUT: Duration = Duration::from_secs(5);

/// How long frames in the retired format must keep arriving before the
/// status says the other phone needs an update: long enough that a
/// bystander's code glimpsed in passing is not read as the peer.
pub const PEER_NEEDS_UPDATE_AFTER: Duration = Duration::from_secs(5);

/// How long after `set_accel_proximity(Listening)` to wait for the shake
/// to cross-correlate before transitioning to Failed (TapHoverShake P2.A).
/// Longer than `AUDIO_LISTEN_TIMEOUT` because the accel window must cover
/// the full `AccelerometerConfig::recording_duration_ms` motion recording
/// (3s) *plus* the peer-envelope round-trip over transport, where audio's
/// chirp-and-listen completes in a single acoustic exchange. Same defensive
/// backstop role (ADR-031): core enforces its own budget so the Listening
/// state cannot wedge if the platform adapter is silent. Checked by
/// [`MultiStageSession::check_and_apply_accel_timeout`].
const ACCEL_LISTEN_TIMEOUT: Duration = Duration::from_secs(8);

/// Error-correction level every frame asks to be drawn at. At level L each
/// frame (at most 154 characters) fits 37 modules; at M all but the short
/// last chunk need 41, which the Pixel 3a did not resolve from the iPhone
/// SE's 65 % layouts at 7 cm (rig series F7–L7, 2026-10-02: 0 of 16 at M,
/// 4 of 5 at L).
const FRAME_ERROR_CORRECTION: &str = "L";

/// Base display durations per QR type (jitter added at runtime).
/// Tuned for <5s total exchange on typical hardware.
/// Shorter = more scan opportunities per second = faster convergence.
const DISPLAY_MS_INIT: u32 = 400;
/// A frame must stay up long enough for the peer to *capture* it, which is
/// not the same as decoding it. The 100 ms this replaced was validated on
/// Pixel 3a ↔ Galaxy S7 with the ML Kit scanner at 240p (`56c3cff1`); the
/// analyzer has since moved to rxing at 480p, whose per-frame capture is
/// correspondingly slower, and dim-room auto-exposure alone can integrate
/// longer than 100 ms.
///
/// Device-measured 2026-08-18 (Pixel 3a ↔ iPhone SE), counting the scanner's
/// own decodes of the peer's DATA frames over comparable windows:
///
/// | dwell  | DATA frames decoded | transfer reached |
/// |--------|---------------------|------------------|
/// | 100 ms | 0                   | nothing          |
/// | 300 ms | 1048                | `recv=2/3`       |
/// | 400 ms | 105                 | `recv=1/3`       |
///
/// 300 ms is the empirical optimum: long enough to be captured at all, short
/// enough to keep the frame rate that gives the peer repeated attempts.
/// Raising it to `DISPLAY_MS_INIT` decoded *fewer* frames and got *less* far,
/// so DATA keeps its own value rather than being tied to INIT.
///
/// Note DATA is *not* the denser code, despite being longer: 152 bytes on the
/// wire against INI2's 139, yet both render to 41 modules. Byte length stops
/// tracking density once both payloads are base45, whose alphabet is exactly
/// the QR alphanumeric charset. The `error_correction` these frames declare
/// does not explain the gap either — no shell reads it (Android's
/// `generateQrBitmap` defaults every code to Medium, iOS never references the
/// field), so INIT and DATA render identically on device.
const DISPLAY_MS_DATA: u32 = 300;
const DISPLAY_MS_FINAL: u32 = 300;

/// Add ±20% jitter to prevent synchronization lock between two devices.
/// When both devices cycle QRs at identical cadence, they can stay in phase
/// and always scan during the other's transition — missing every QR.
/// Jitter breaks the phase alignment.
fn jittered(base_ms: u32) -> u32 {
    let jitter_range = base_ms / 5; // ±20%
    let jitter: u32 = crate::crypto::random_bytes::<4>()
        .iter()
        .fold(0u32, |acc, &b| acc.wrapping_add(b as u32))
        % (jitter_range * 2 + 1);
    base_ms - jitter_range + jitter
}

/// Uniformly pick a slot below `bound`, drawn fresh for each displayed frame.
///
/// Choosing which frame to show from a position in a display cycle makes the
/// frame a function of that counter, and a camera samples on its own clock:
/// when the two periods share a factor the scanner lands on the same slot
/// forever and never sees the others. Device-proven — a scanner aliased to
/// the 4-slot Transferring cycle received the same chunk 692 times while the
/// two chunks it still needed were never once displayed to it
/// (`2026-08-18-hover-transfer-stalls-on-the-last-chunk`). Drawing each frame
/// independently leaves every slot reachable from every sampling phase.
fn random_below(bound: u32) -> u32 {
    u32::from_le_bytes(crate::crypto::random_bytes::<4>()) % bound.max(1)
}

/// Audio-proximity state transition error.
///
/// The session enforces a strict transition graph to prevent the
/// caller (the platform wrapper that orchestrates the audio
/// handshake) from skipping the verification gate. In particular,
/// `Confirmed` is only reachable from `Listening` — never directly
/// from `Pending` or `Failed` — because `Confirmed` is the
/// security claim that the two devices are physically close, and
/// that claim is only valid after an actual ultrasonic response
/// verified successfully (the `Listening` window is the
/// chirp-and-verify cycle).
///
/// Retry semantics (G1.3 of the Hover graduation problem record):
/// `Failed → Listening` is allowed so the user can re-attempt the
/// handshake without restarting the QR cycle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AudioStateError {
    /// The requested transition is not part of the state graph.
    /// Carries the from-state and to-state so the caller can log a
    /// diagnostic. Indicates a programming error in the orchestrator;
    /// in production the wrapper should surface this to the user as
    /// a generic proximity failure rather than panic.
    InvalidTransition {
        from: AudioProximityState,
        to: AudioProximityState,
    },
}

/// Error returned by [`MultiStageSession::set_accel_proximity`] when a
/// requested accelerometer-proximity transition is not part of the state
/// graph. The TapHoverShake-side mirror of [`AudioStateError`]; kept as a
/// distinct type (not a shared generic) so the carried `from`/`to` are
/// typed `AccelerometerProximityState` and a wrongly-wired
/// audio/accel transition is a compile error, not a runtime confusion.
///
/// Retry semantics mirror audio: `Failed → Listening` is allowed so the
/// user can re-attempt the shake without restarting the QR cycle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccelStateError {
    /// The requested transition is not part of the state graph. Carries
    /// the from-state and to-state for diagnostics. Indicates a
    /// programming error in the orchestrator; the wrapper should surface
    /// it as a generic proximity failure rather than panic.
    InvalidTransition {
        from: AccelerometerProximityState,
        to: AccelerometerProximityState,
    },
}

/// Reason a transport-encrypted DATA chunk was rejected.
///
/// Private to the module — exposed only as a counter via
/// [`MultiStageSession::transport_decrypt_failure_count`]. Distinguishing
/// the two variants publicly would let an attacker probe AEAD internals
/// via error-shape oracles, so the observable surface is a single count
/// rather than a per-reason histogram.
#[derive(Debug, Clone, PartialEq, Eq)]
enum TransportDecryptError {
    /// Ciphertext shorter than nonce(12) + tag(16); malformed framing.
    CiphertextTooShort,
    /// AEAD verification failed: wrong key, tampered ciphertext, or
    /// replay against a different chunk index.
    AeadFailure,
}

/// Multi-stage exchange session managing the full 5-stage protocol.
///
/// The session progresses through states:
/// 1. **Idle** — created, not yet started
/// 2. **Advertising** — displaying INIT QR with our public keys and commitment hash
/// 3. **Discovered** — scanned peer's INIT, derived transport key (transient)
/// 4. **Transferring** — exchanging encrypted DATA chunks bidirectionally
/// 5. **Verifying** — all chunks exchanged, sending/receiving reveal keys
/// 6. **Confirming** — reveal key verified, sending/receiving confirmation
/// 7. **Complete** — both sides confirmed, peer data available
pub struct MultiStageSession {
    local_card: Vec<u8>,
    /// Our identity key when the payload is signed (`for_identity`): the
    /// peer's payload must then verify, and must not carry it.
    own_identity: Option<[u8; 32]>,
    require_registry: bool,
    /// The peer's payload once opened and verified.
    peer_payload: Option<PeerPayload>,
    /// What the app said this phone holds for the verified peer: the
    /// statement its confirm and done carry (vauchi/private#1285). `None`
    /// until the app answered; a session with no identity of its own has no
    /// peer identity to hold and states `Nothing`.
    own_holding: Option<Holding>,
    /// How the exchange ended here, once the app said so: DONE may be
    /// shown, and says it.
    ending: Option<Ending>,
    display_name: String,
    commitment: Commitment,
    session_id: [u8; 16],

    ephemeral_secret: Option<X25519Secret>,
    ephemeral_public: X25519Public,
    // Copy of the transport ephemeral secret, retained past `ephemeral_secret`'s
    // `take()` at transport-key derivation so the post-finalize Double Ratchet
    // bootstrap (responder role) can key off it — exactly as the unified
    // ExchangeSession retains `our_exchange_keypair`. Keeping the ratchet root dependent on
    // this fresh ephemeral (not transport_key alone) preserves the property that
    // transport_key compromise — it is backed up + synced — does not reveal the
    // root. Zeroized on drop via `clear_sensitive`. See
    // `_private/docs/problems/2026-05-25-in-person-exchange-ratchet-broken`.
    ratchet_ephemeral: Option<X25519Secret>,

    // Peer data (populated after Stage 1)
    peer_ephemeral: Option<[u8; 32]>,
    peer_commitment_hash: Option<[u8; 32]>,
    peer_session_id: Option<[u8; 16]>,

    transport_key: Option<[u8; 32]>,

    // Outbound chunks (transport-encrypted commitment ciphertext)
    outbound_chunks: Vec<Vec<u8>>,
    outbound_total: u16,

    inbound_buffer: Option<ReassemblyBuffer>,
    inbound_bitmap: Option<ChunkBitmap>,
    peer_ack_bitmap: Option<ChunkBitmap>,
    peer_chunks_total: Option<u16>,
    ack_page_cursor: u16,
    // Count of DATA chunks rejected by the transport AEAD layer.
    // Site 1 of `2026-05-21-silent-failures-in-security-paths`: pre-
    // 2026-05-23 `transport_decrypt` returned `Option<Vec<u8>>` so
    // forgery probes, tag-mismatch corruption, and "chunk hasn't
    // arrived yet" were indistinguishable from outside the session.
    transport_decrypt_failures: u32,

    peer_reveal_key: Option<[u8; 32]>,
    /// The tag of a peer confirm or done that could not be checked when it
    /// was read, applied once it can be: read before the card was opened, or
    /// in Confirming while a shake was still recording.
    kept_peer_final_tag: Option<(TagKind, [u8; 32])>,
    /// What the peer's verified confirm or done said it holds for us.
    peer_holding: Option<Holding>,
    /// The peer showed DONE: how the exchange ended there.
    peer_ending: Option<Ending>,
    /// Deadline of the current BOTH linger, refreshed by an authenticated
    /// waiting peer while that window is still live.
    both_deadline: Option<Instant>,
    /// When this phone first showed FAIL; `None` until it does.
    fail_shown_at: Option<Instant>,
    /// This phone failed on a check of its peer, or on the save: it shows
    /// FAIL for `FAIL_LINGER`.
    tells_peer_failed: bool,
    /// The peer showed BOTH after this phone saved: stop at once.
    peer_showed_both: bool,

    state: ProtocolState,

    // Received peer data (populated at Complete)
    received_data: Option<Vec<u8>>,

    // INIT QR cache (avoid regenerating)
    init_qr_cache: Option<String>,

    // Outbound chunks still to show this pass, in shuffled order (popped from
    // the back). Rebuilt from the unacked set whenever a pass drains.
    pending_chunk_order: Vec<u16>,

    // Display cycle counter — every Nth cycle, re-show INIT so a slower
    // peer still in Advertising can discover us.
    display_cycle: u32,

    // Wall-clock timestamps for timeout management.
    phase_entered_at: Option<Instant>,
    /// Last time a peer frame was *accepted* or the state advanced — the
    /// ADR-071 stall signal.
    last_accepted_at: Option<Instant>,
    /// Peer INITs bearing a session id we are not bound to, since the last
    /// accepted frame.
    foreign_inits: u16,
    last_rehandshake_at: Option<Instant>,
    /// Peer frames the machine declined, for the rate-limited drop log.
    dropped_frames: u32,
    /// Set when we failed because the peer's material did not line up with
    /// ours — the signature of a peer that restarted mid-exchange, as opposed
    /// to a cancel or a peer-reported failure, which are meant to be final.
    failed_from_mismatch: bool,

    // Our relay metadata (included in our INIT QR)
    our_relay_url: Option<String>,

    // Peer's relay metadata (extracted from their INIT QR)
    peer_relay_url: Option<String>,

    // Audio-proximity verification state (Hover-only).
    //
    // Glance never transitions this — the mode doesn't run an
    // ultrasonic handshake. Hover sub-flow drives it through
    // `Pending → Listening → Confirmed` on success or
    // `Pending → Listening → Failed` on timeout. Phase 1.C.3a
    // foothold: the field + getter land first so the engine-side
    // setter shipped in Phase 1.C.2 (vauchi/core!794) has a
    // session-side counterpart to bridge into via the listener
    // callback (1.C.3c) once the state machine (1.C.3b) emits
    // transitions.
    //
    // Lives in vauchi-core per the design pass
    // (_private/docs/problems/2026-04-28-multi-stage-engine-hover-ultrasonic/investigation.md
    // Option B) so the session (protocol producer) and the
    // MultiStageExchangeEngine (renderer consumer) share one
    // enum definition.
    audio_proximity: AudioProximityState,

    /// `Some(t)` while `audio_proximity == Listening` — `t` is the
    /// monotonic `Instant` at which the listen window opened.
    /// `None` outside Listening. Read by
    /// [`Self::check_and_apply_audio_timeout`] to enforce the
    /// `AUDIO_LISTEN_TIMEOUT` budget on the cycle thread. The
    /// timestamp source is `self.monotonic.now()` inside
    /// [`Self::set_audio_proximity`]; tests inject a
    /// `FakeMonotonicClock` via [`Self::with_monotonic`] and advance it
    /// (matches the existing `phase_entered_at` style in this
    /// session for ProtocolState transitions).
    audio_listening_started_at: Option<Instant>,

    /// TapHoverShake accelerometer-proximity state — the second parallel
    /// proximity signal alongside `audio_proximity`. `Pending` for Glance
    /// and Hover (never transitioned); TapHoverShake drives it through the
    /// shake-correlation states. See [`AccelerometerProximityState`].
    accel_proximity: AccelerometerProximityState,
    /// `Some(t)` while `accel_proximity == Listening` — `t` is the
    /// monotonic `Instant` at which the capture window opened, read by
    /// [`Self::check_and_apply_accel_timeout`] to enforce the
    /// `ACCEL_LISTEN_TIMEOUT` budget. Stamped from `self.monotonic.now()`
    /// in [`Self::set_accel_proximity`], same clock domain as the audio
    /// window — `None` outside Listening.
    accel_recording_started_at: Option<Instant>,
    /// Locally-recorded accelerometer magnitude envelope for the TapHoverShake
    /// shake co-location signal. Accumulated via
    /// [`Self::record_accel_envelope_samples`] while `accel_proximity ==
    /// Listening`; sealed into the SHAK QR on emit (F2 sender-AAD binding) and
    /// cross-correlated against the peer's on receive. Dropped after correlation
    /// and in `clear_sensitive` (F7) — transient proximity proof, never card data.
    accel_local_envelope: Vec<f32>,
    /// Picks the layout each frame is drawn at and builds its training
    /// header from the peer frames read (design D1–D3).
    trainer: LinkTrainer,
    /// Frames read that carry our own session id: this phone's code seen in
    /// a reflection or in the peer's preview. Dropped, never processed.
    own_frames_seen: u32,
    peer_frames_seen: u32,
    /// Reads per window the bound peer reported in its latest header.
    peer_reported_reads: u8,
    /// When frames in the retired format were first and last read, while
    /// they keep arriving inside the read window (`link_feedback`).
    old_format_seen: Option<(Instant, Instant)>,
    /// The training state last written to the dev log: whether sweeping,
    /// and the settled layout.
    logged_training: Option<(bool, Option<u8>)>,
    /// Explicit-monotonic-time seam (Phase 1 / Task 1.1b). Source for
    /// every `Instant` this session stamps (`phase_entered_at`,
    /// `audio_listening_started_at`) and the finalized grace comparison. Defaults to `SystemMonotonicClock::shared()`;
    /// inject via [`Self::with_monotonic`] for deterministic timeout
    /// tests. Note `check_and_apply_audio_timeout` retains its explicit
    /// `now: Instant` parameter for cycle-thread callers.
    monotonic: Arc<dyn MonotonicClock>,
}

/// Errors building the post-finalize Double Ratchet for a multi-stage exchange.
#[derive(Debug, thiserror::Error)]
pub enum RatchetSetupError {
    #[error("multi-stage session has no transport key (not finalized)")]
    NoTransportKey,
    #[error("multi-stage session has no peer ephemeral key")]
    NoPeerEphemeral,
    #[error("multi-stage session ephemeral was not retained")]
    NoEphemeral,
    #[error("ratchet initialization failed: {0}")]
    RatchetInit(String),
}

impl MultiStageSession {
    /// A session for `identity` exchanging `card`: the payload is signed by
    /// the identity over this session's id, ephemeral and relay URL, and the
    /// peer's payload must verify the same way (vauchi/private#1217). The
    /// signing key is used here and not kept.
    ///
    /// Public to tests and to builds without Core's API (`network-rustls`)
    /// only: a shell asks Core for the session with the groups picked
    /// (`Vauchi::multi_stage_exchange_session`), which cuts the card itself
    /// (vauchi/private#1602).
    #[cfg(any(test, feature = "testing", not(feature = "network-rustls")))]
    pub fn for_identity(
        identity: &Identity,
        card: &ContactCard,
        relay_url: Option<String>,
    ) -> Self {
        Self::signed_for(identity, card, relay_url)
    }

    /// [`Self::for_identity`] for Core, which passes the card it cut. A
    /// build with the notice core signs with the registry instead.
    #[cfg(any(
        test,
        feature = "testing",
        not(feature = "network-rustls"),
        not(feature = "notice-core")
    ))]
    pub(crate) fn signed_for(
        identity: &Identity,
        card: &ContactCard,
        relay_url: Option<String>,
    ) -> Self {
        let mut session = Self::build(relay_url, |session_id, ephemeral, relay| {
            payload::build(identity, session_id, ephemeral, relay, card)
        });
        session.own_identity = Some(*identity.signing_public_key());
        session
    }

    /// [`Self::for_identity`] carrying this device's `registry`, proved by
    /// `device_key`. Core's only: it passes the card it cut
    /// (vauchi/private#1602).
    #[cfg(any(test, all(feature = "network-rustls", feature = "notice-core")))]
    pub(crate) fn for_identity_with_registry(
        identity: &Identity,
        card: &ContactCard,
        relay_url: Option<String>,
        registry: &crate::identity::RegistryBroadcast,
        device_key: &crate::crypto::SigningKeyPair,
    ) -> Self {
        let mut session = Self::build(relay_url, |session_id, ephemeral, relay| {
            payload::build_with_registry(
                identity, session_id, ephemeral, relay, card, registry, device_key,
            )
        });
        session.own_identity = Some(*identity.signing_public_key());
        session.require_registry = true;
        session
    }

    /// A session committing to opaque bytes, whose peer's payload is not
    /// checked. Tests only: production sessions are built with
    /// [`Self::for_identity`].
    #[cfg(any(test, feature = "testing"))]
    pub fn new(local_card: Vec<u8>) -> Self {
        Self::new_with_relay(local_card, None)
    }

    /// [`Self::new`] with relay metadata in our INIT. Tests only.
    #[cfg(any(test, feature = "testing"))]
    pub fn new_with_relay(local_card: Vec<u8>, relay_url: Option<String>) -> Self {
        Self::build(relay_url, |_, _, _| local_card)
    }

    /// The peer's verified identity and card, once the exchange finalized.
    pub fn received_peer(&self) -> Option<&PeerPayload> {
        if matches!(self.state, ProtocolState::Finalized) {
            self.peer_payload.as_ref()
        } else {
            None
        }
    }

    /// The peer's verified identity and card as soon as its signed payload
    /// verified, before the exchange finalized: what the app looks up to
    /// answer [`Self::state_holding`].
    pub fn verified_peer(&self) -> Option<&PeerPayload> {
        self.peer_payload.as_ref()
    }

    /// The identity key the app has to look up: the peer's payload
    /// verified and this phone has not yet said what it holds for it.
    pub fn peer_awaiting_statement(&self) -> Option<[u8; 32]> {
        if self.own_holding.is_some() {
            return None;
        }
        self.peer_payload.as_ref().map(|peer| peer.identity_pk)
    }

    /// The app says whether this phone already holds the verified peer as
    /// a contact; the confirm leaves only after this. Refused, with nothing
    /// kept, before a peer payload verified: what a phone holds is told
    /// only to the identity it is about (vauchi/private#1285). Refused once
    /// made: the statement is part of every tag already shown.
    pub fn state_holding(&mut self, holding: Holding) -> bool {
        if self.peer_awaiting_statement().is_none() {
            return false;
        }
        self.own_holding = Some(holding);
        self.apply_kept_final_tag();
        true
    }

    /// What the peer's verified confirm or done said it holds for us.
    pub fn peer_holding(&self) -> Option<Holding> {
        self.peer_holding
    }

    /// How the exchange ended on the peer's phone, from its verified DONE
    /// or BOTH.
    pub fn peer_ending(&self) -> Option<Ending> {
        self.peer_ending
    }

    /// What this phone stated it holds for the peer, once it did.
    pub fn own_holding(&self) -> Option<Holding> {
        self.own_holding
            .or_else(|| self.own_identity.is_none().then_some(Holding::Nothing))
    }

    /// One phone holds the other and the other holds nothing: a person is
    /// asked before either saves, so the ending takes longer than a save.
    /// The two phones held different things for each other, so one
    /// person was asked whether to reconnect.
    fn followed_a_question(&self) -> bool {
        matches!(
            (self.own_holding(), self.peer_holding),
            (Some(own), Some(peer)) if own != peer
        )
    }

    fn both_linger(&self) -> Duration {
        if self.followed_a_question() {
            BOTH_LINGER_AFTER_A_QUESTION
        } else {
            BOTH_LINGER
        }
    }

    fn awaits_a_decision(&self) -> bool {
        self.ending.is_none() && self.followed_a_question()
    }

    fn end_with(&mut self, ending: impl FnOnce(Holding) -> Option<Ending>) -> bool {
        if !matches!(self.state, ProtocolState::Finalized) || self.ending.is_some() {
            return false;
        }
        let decided_late = self.awaits_a_decision();
        self.ending = self.own_holding().and_then(ending);
        if self.ending.is_some() && decided_late {
            // The peer has waited for a person, not for a save: it gets the
            // full grace to read the DONE from now, not from Finalized.
            self.phase_entered_at = Some(self.monotonic.now());
        }
        self.ending.is_some()
    }

    /// The app stored what the exchange gave it: show DONE from now on. A
    /// phone shows DONE only after a save that succeeded
    /// (vauchi/private#1217). `false` when nothing changed: not finalized,
    /// or an ending was already said.
    pub fn mark_saved(&mut self) -> bool {
        self.end_with(|holding| Some(Ending::Saved(holding)))
    }

    /// The app gave the contact it held this exchange's key, after its
    /// person agreed. Refused unless this phone stated that it holds the
    /// peer and the peer that it holds nothing: no other pair may rekey
    /// (vauchi/private#1285).
    pub fn mark_reconnected(&mut self) -> bool {
        let peer_holds_nothing = self.peer_holding == Some(Holding::Nothing);
        self.end_with(|holding| {
            (holding == Holding::Peer && peer_holds_nothing).then_some(Ending::Reconnected)
        })
    }

    /// The connection this phone had stays as it was: its person declined
    /// or did not answer, or the peer said so and nothing was saved here.
    pub fn mark_kept(&mut self) -> bool {
        self.end_with(|holding| Some(Ending::Kept(holding)))
    }

    /// The app could not save the peer's contact: the exchange failed here.
    pub fn save_failed(&mut self) {
        if matches!(self.state, ProtocolState::Finalized) && self.ending.is_none() {
            self.fail_and_tell_peer("the contact could not be saved");
        }
    }

    /// Whether this phone is showing FAIL to its peer: it failed on a check
    /// of the peer or on the save, and `FAIL_LINGER` has not run out.
    pub fn shows_fail_frame(&self) -> bool {
        self.tells_peer_failed
            && self
                .fail_shown_at
                .is_none_or(|shown| self.monotonic.now().duration_since(shown) < FAIL_LINGER)
    }

    /// A failure the peer cannot fix by restarting, so ADR-071 recovery
    /// does not apply and the peer is told: a payload that did not verify,
    /// or a save that did not succeed.
    fn fail_and_tell_peer(&mut self, reason: &str) {
        self.failed_from_mismatch = false;
        self.tells_peer_failed = true;
        self.state = ProtocolState::Failed(reason.to_string());
    }

    fn fail_frame_qr(&mut self) -> Option<QrPayload> {
        if !self.tells_peer_failed {
            return None;
        }
        let now = self.monotonic.now();
        let shown = *self.fail_shown_at.get_or_insert(now);
        (now.duration_since(shown) < FAIL_LINGER).then(|| QrPayload {
            data: qr_codec::format_fail_qr(&self.session_id),
            error_correction: FRAME_ERROR_CORRECTION.to_string(),
            display_duration_ms: jittered(DISPLAY_MS_FINAL),
            layout: 0,
        })
    }

    /// Makes the session's id and ephemeral, asks `make_payload` for the
    /// payload they bind, and commits to it.
    fn build(
        relay_url: Option<String>,
        make_payload: impl FnOnce(&[u8; 16], &[u8; 32], Option<&str>) -> Vec<u8>,
    ) -> Self {
        let session_id: [u8; 16] = crate::crypto::random_bytes();

        let ephemeral_secret = X25519Secret::random();
        let ephemeral_public = X25519Public::from(&ephemeral_secret);
        let local_card = make_payload(
            &session_id,
            ephemeral_public.as_bytes(),
            relay_url.as_deref(),
        );

        // Create commitment from local card, binding our relay metadata (T1.7).
        //
        // `Commitment::create_with_context` is fallible at the API level
        // (post-2026-05-21 ADR-019 XChaCha20 migration), but the only
        // failure path is `XChaCha20Poly1305::encrypt` returning Err —
        // which AEAD encryption of arbitrary plaintext with a fresh
        // random key + random 24-byte nonce cannot do in practice. The
        // panic here asserts that invariant. Propagating up through
        // `MultiStageSession::new` is a separate refactor tracked as a
        // follow-up to `2026-05-21-adr-019-commitment-xchacha-consistency`.
        let commitment_context = Self::build_commitment_context(relay_url.as_deref());
        let commitment = Commitment::create_with_context(&local_card, &commitment_context)
            .expect("XChaCha20Poly1305 encryption of fresh plaintext cannot fail");

        MultiStageSession {
            local_card,
            own_identity: None,
            require_registry: false,
            peer_payload: None,
            own_holding: None,
            ending: None,
            display_name: "Vauchi User".to_string(),
            commitment,
            session_id,
            ephemeral_secret: Some(ephemeral_secret),
            ratchet_ephemeral: None,
            ephemeral_public,
            peer_ephemeral: None,
            peer_commitment_hash: None,
            peer_session_id: None,
            transport_key: None,
            outbound_chunks: Vec::new(),
            outbound_total: 0,
            inbound_buffer: None,
            inbound_bitmap: None,
            peer_ack_bitmap: None,
            peer_chunks_total: None,
            ack_page_cursor: 0,
            transport_decrypt_failures: 0,
            peer_reveal_key: None,
            kept_peer_final_tag: None,
            peer_holding: None,
            peer_ending: None,
            both_deadline: None,
            fail_shown_at: None,
            tells_peer_failed: false,
            peer_showed_both: false,
            state: ProtocolState::Idle,
            received_data: None,
            init_qr_cache: None,
            pending_chunk_order: Vec::new(),
            display_cycle: 0,
            phase_entered_at: None,
            last_accepted_at: None,
            foreign_inits: 0,
            last_rehandshake_at: None,
            dropped_frames: 0,
            failed_from_mismatch: false,
            our_relay_url: relay_url,
            peer_relay_url: None,
            audio_proximity: AudioProximityState::Pending,
            audio_listening_started_at: None,
            accel_proximity: AccelerometerProximityState::Pending,
            accel_recording_started_at: None,
            accel_local_envelope: Vec::new(),
            trainer: LinkTrainer::starting_at(0),
            own_frames_seen: 0,
            peer_frames_seen: 0,
            peer_reported_reads: 0,
            old_format_seen: None,
            logged_training: None,
            monotonic: SystemMonotonicClock::shared(),
        }
    }

    /// Start the first layout sweep at `layout`, the one that last worked on
    /// this device.
    #[must_use]
    pub fn with_start_layout(mut self, layout: u8) -> Self {
        self.trainer = LinkTrainer::starting_at(layout);
        self
    }

    /// Whether the other phone has said it saved too: this phone read its
    /// DONE or its BOTH, and the DONE tag either carries verified (design
    /// D6). Until then a saved exchange is saved here only.
    pub fn peer_confirmed(&self) -> bool {
        self.peer_saved()
    }

    /// Whether this phone verified the peer's DONE tag, read in a DONE or a
    /// BOTH. Gates a restored contact's rekey (vauchi/private#1217).
    pub fn peer_saved(&self) -> bool {
        self.peer_ending.is_some_and(Ending::saved)
    }

    /// What the status line can say about the link to the other phone.
    pub fn link_feedback(&self) -> LinkFeedback {
        let now = self.monotonic.now();
        if self.trainer.is_reading_peer(now) {
            return LinkFeedback::ReadingPeer;
        }
        let still_arriving = self
            .old_format_seen
            .filter(|(_, last)| now.saturating_duration_since(*last) < link_trainer::READ_WINDOW);
        match still_arriving {
            Some((first, last))
                if last.saturating_duration_since(first) >= PEER_NEEDS_UPDATE_AFTER =>
            {
                LinkFeedback::PeerNeedsUpdate
            }
            _ => LinkFeedback::LookingForPeer,
        }
    }

    /// A span of old-format frames starts over after a gap longer than the
    /// read window, so one stray read long ago cannot age a later one into
    /// a verdict.
    fn note_old_format_frame(&mut self) {
        let now = self.monotonic.now();
        let first = match self.old_format_seen {
            Some((first, last))
                if now.saturating_duration_since(last) < link_trainer::READ_WINDOW =>
            {
                first
            }
            _ => now,
        };
        self.old_format_seen = Some((first, now));
    }

    /// The layout the peer last reported reading, for the next session on
    /// this device to start at.
    pub fn last_good_layout(&self) -> Option<u8> {
        self.trainer.last_good_layout()
    }

    /// How many frames carrying this session's own id were read and dropped.
    pub fn own_frames_seen(&self) -> u32 {
        self.own_frames_seen
    }

    /// Frames read from any other session, the count to set against
    /// [`Self::own_frames_seen`] when a camera sees both codes.
    pub fn peer_frames_seen(&self) -> u32 {
        self.peer_frames_seen
    }

    /// Replace the [`MonotonicClock`] driving this session's timeout and
    /// timestamp logic. Default is [`SystemMonotonicClock::shared`];
    /// inject a `FakeMonotonicClock` for deterministic finalized/
    /// audio-timeout tests.
    #[must_use]
    /// Borrow this session's monotonic clock so the platform cycle-thread
    /// driver feeds the same clock into `check_and_apply_audio_timeout`,
    /// keeping the recorded start and the timeout `now` in one domain.
    pub fn monotonic(&self) -> &Arc<dyn MonotonicClock> {
        &self.monotonic
    }

    pub fn with_monotonic(mut self, monotonic: Arc<dyn MonotonicClock>) -> Self {
        self.monotonic = monotonic;
        self
    }

    /// Returns the current protocol state.
    pub fn get_state(&self) -> ProtocolState {
        self.state.clone()
    }

    /// Returns the locally-generated 16-byte session ID. Included in
    /// our INIT QR so the peer learns it during Stage 1; serves as the
    /// audio-handshake challenge in Phase 1.C.3e (Hover graduation).
    ///
    /// Not a secret — the session_id is broadcast in the INIT QR. The
    /// audio handshake's security primitive is that the audio channel
    /// itself requires physical proximity to receive; the bytes being
    /// broadcast in QR don't reduce that.
    ///
    /// Phase 1.C.4 may introduce a dedicated `audio_challenge` field
    /// on the QR payload (orthogonal to session_id) so the session_id
    /// stays inert and a per-handshake nonce drives the FSK challenge.
    /// Today the two coincide.
    pub fn session_id(&self) -> [u8; 16] {
        self.session_id
    }

    /// Returns the peer's session ID, populated during Stage 1 from
    /// the peer's INIT QR. `None` before the peer has been
    /// discovered. Used by the Phase 1.C.3e Hover audio handshake to
    /// verify the decoded FSK response: a valid Confirmed transition
    /// requires the received samples to decode to these exact bytes
    /// (the peer is broadcasting their own session_id via ultrasonic;
    /// if the audio channel carried it intact to our mic, the peer is
    /// physically close).
    pub fn peer_session_id(&self) -> Option<[u8; 16]> {
        self.peer_session_id
    }

    /// Verify a decoded FSK audio response against the peer's
    /// session_id using constant-time equality. Returns `Some(true)`
    /// on match, `Some(false)` on mismatch or wrong length, and
    /// `None` if `peer_session_id` is not yet set (Stage 1 incomplete).
    ///
    /// Security primitive for Phase 1.C.3e-iv Hover handshake
    /// verification: keeps the timing-side-channel resistance inside
    /// vauchi-core (which already depends on `subtle`) rather than
    /// pushing that crypto-adjacent code into vauchi-platform.
    pub fn verify_audio_response(&self, decoded: &[u8]) -> Option<bool> {
        use subtle::ConstantTimeEq;
        let peer = self.peer_session_id?;
        if decoded.len() != 16 {
            return Some(false);
        }
        let arr: [u8; 16] = decoded.try_into().ok()?;
        Some(bool::from(arr.ct_eq(&peer)))
    }

    /// Returns the received peer data if the exchange is finalized.
    ///
    /// Data is only available in the `Finalized` state — both sides must
    /// have exchanged READY QRs to confirm mutual completion. This ensures
    /// atomicity: neither side persists a contact unless both succeeded.
    pub fn get_received_data(&self) -> Option<Vec<u8>> {
        if matches!(self.state, ProtocolState::Finalized) {
            self.received_data.clone()
        } else {
            None
        }
    }

    /// Returns the transport key derived during the ECDH key exchange.
    ///
    /// Available after the Discovered state (once both sides have exchanged
    /// ephemeral public keys). Used by the mobile layer to derive the shared
    /// secret for the double ratchet after exchange completion.
    pub fn get_transport_key(&self) -> Option<[u8; 32]> {
        self.transport_key
    }

    /// Builds the role-correct Double Ratchet for a finalized multi-stage exchange.
    ///
    /// Role decision and role-correct keying are delegated to
    /// [`crate::exchange::ratchet_bootstrap::bootstrap_exchange_ratchet`]
    /// (shared with `ExchangeSession`). Here the initiator's peer key is
    /// the peer's transport ephemeral (`peer_ephemeral`) and the
    /// responder's own key is the retained transport ephemeral
    /// (`ratchet_ephemeral`). `transport_key` is the root seed.
    ///
    /// Keeping the root dependent on a fresh ephemeral DH (not `transport_key`
    /// alone) preserves the property that `transport_key` compromise -- it is
    /// backed up and synced -- does not by itself reveal the ratchet root. Pure
    /// crypto; persistence stays with the caller.
    pub fn build_exchange_ratchet(
        &self,
        our_identity: &[u8; 32],
        their_identity: &[u8; 32],
    ) -> Result<(DoubleRatchetState, bool), RatchetSetupError> {
        let transport_key = self
            .transport_key
            .ok_or(RatchetSetupError::NoTransportKey)?;
        let shared = SymmetricKey::from_bytes(transport_key);
        let our_ephemeral = self
            .ratchet_ephemeral
            .as_ref()
            .map(|secret| X25519KeyPair::from_bytes(secret.to_bytes()));
        ratchet_bootstrap::bootstrap_exchange_ratchet(
            &shared,
            our_identity,
            their_identity,
            self.peer_ephemeral,
            our_ephemeral,
        )
        .map_err(|e| match e {
            ratchet_bootstrap::RatchetBootstrapError::MissingPeerEphemeral => {
                RatchetSetupError::NoPeerEphemeral
            }
            ratchet_bootstrap::RatchetBootstrapError::MissingOurEphemeral => {
                RatchetSetupError::NoEphemeral
            }
            ratchet_bootstrap::RatchetBootstrapError::Init(msg) => {
                RatchetSetupError::RatchetInit(msg)
            }
        })
    }

    /// Derive the reciprocity confirmation token pair from the agreed transport
    /// key + both identity keys (design spec §2), via the shared transport-
    /// agnostic primitive. `None` until key agreement has produced a transport
    /// key. Pure (like `build_exchange_ratchet`): multi-stage does not store the
    /// identities, so the caller supplies them. Both peers derive a cross-
    /// matching pair, so the shared `ReciprocityConfirmer` can confirm over the
    /// multi-stage session's own channel (relay-free).
    pub fn confirmation_tokens(
        &self,
        our_identity: &[u8; 32],
        their_identity: &[u8; 32],
    ) -> Option<super::super::reciprocity_tokens::ConfirmationTokenPair> {
        let transport_key = self.transport_key?;
        Some(
            super::super::reciprocity_tokens::derive_confirmation_tokens(
                &transport_key,
                our_identity,
                their_identity,
            ),
        )
    }

    /// Returns the peer's relay URL (available after INIT exchange).
    pub fn peer_relay_url(&self) -> Option<&str> {
        self.peer_relay_url.as_deref()
    }

    /// Returns the current audio-proximity state. Hover-only — Glance
    /// callers see `Pending` for the lifetime of the session because
    /// Glance never runs the ultrasonic handshake. Phase 1.C.3b
    /// added the state machine driven by [`Self::set_audio_proximity`].
    pub fn audio_proximity(&self) -> AudioProximityState {
        self.audio_proximity
    }

    /// Drive the audio-proximity state machine.
    ///
    /// Called by the platform wrapper (Phase 1.C.3c) after each
    /// transition the orchestrator decides: `Listening` when the
    /// chirp emit + listen window opens, `Confirmed` when the peer's
    /// response verified, `Failed` on timeout or verification
    /// mismatch.
    ///
    /// **Transition graph (security gate)**:
    ///
    /// ```text
    ///   Pending ──► Listening ──► Confirmed   (success)
    ///                       └──► Failed      (timeout / mismatch)
    ///                                ↑
    ///                              Listening (retry per G1.3)
    /// ```
    ///
    /// `Confirmed` is reachable **only** from `Listening` so that
    /// the security claim ("devices are physically close") cannot
    /// be set without an actual verified ultrasonic exchange.
    /// `Failed → Listening` is allowed so the user can re-run the
    /// handshake without restarting the QR cycle (Hover problem
    /// record G1.3).
    ///
    /// Returns `Err(InvalidTransition { … })` for any transition
    /// not in the graph. The caller is expected to log + surface
    /// a generic proximity-failure UX rather than panic.
    pub fn set_audio_proximity(
        &mut self,
        new_state: AudioProximityState,
    ) -> Result<(), AudioStateError> {
        if !Self::audio_transition_allowed(self.audio_proximity, new_state) {
            return Err(AudioStateError::InvalidTransition {
                from: self.audio_proximity,
                to: new_state,
            });
        }
        self.audio_proximity = new_state;
        // Track the listen-window entry for
        // `check_and_apply_audio_timeout` (Phase 1.C.7). The window
        // is open exactly while `audio_proximity == Listening` —
        // record on entry, clear on exit. `self.monotonic.now()` is the
        // monotonic source (Phase 1 / Task 1.1b seam) — the same clock
        // `check_and_apply_audio_timeout`'s caller must read, so the
        // recorded start and the timeout `now` share a clock domain.
        self.audio_listening_started_at = match new_state {
            AudioProximityState::Listening => Some(self.monotonic.now()),
            _ => None,
        };
        Ok(())
    }

    /// Enforce the audio-listen timeout budget.
    ///
    /// Invoked by the cycle thread (and by tests) with the current
    /// `Instant`. Returns:
    ///
    /// - `Ok(false)` and leaves state untouched when not in Listening
    ///   or when the budget hasn't elapsed yet.
    /// - `Ok(true)` and transitions Listening → Failed when the
    ///   budget has elapsed.
    /// - `Err(AudioStateError::InvalidTransition)` is structurally
    ///   unreachable — Listening → Failed is in the allowed graph —
    ///   but the result type matches `set_audio_proximity` for
    ///   caller symmetry.
    ///
    /// Defensive backstop per ADR-031: the platform-layer
    /// `Command::AudioListenForResponse { timeout_ms }` tells the
    /// audio adapter how long to listen, but the adapter may be
    /// silent on timeout (no "no peer audio detected" event in the
    /// hardware-event vocabulary). Core enforces its own budget so
    /// the Listening state cannot wedge.
    ///
    /// The matching test scenarios are in
    /// `vauchi-core/tests/it/multistage_session_tests.rs`
    /// (`audio_timeout_*` block — Phase 1.C.6 RED).
    pub fn check_and_apply_audio_timeout(&mut self, now: Instant) -> Result<bool, AudioStateError> {
        let started = match (self.audio_proximity, self.audio_listening_started_at) {
            (AudioProximityState::Listening, Some(t)) => t,
            // Not in Listening, or in Listening but tracker missing
            // (shouldn't happen via `set_audio_proximity`; defensive
            // no-op so a future refactor that forgets to set the
            // timestamp fails loud via the test suite, not at
            // runtime).
            _ => return Ok(false),
        };
        if now.saturating_duration_since(started) < AUDIO_LISTEN_TIMEOUT {
            return Ok(false);
        }
        self.set_audio_proximity(AudioProximityState::Failed)?;
        Ok(true)
    }

    /// Returns `true` iff the transition is permitted by the audio
    /// state graph. Pure function — exposed for tests and so the
    /// orchestrator can preflight before invoking
    /// [`Self::set_audio_proximity`].
    pub(crate) fn audio_transition_allowed(
        from: AudioProximityState,
        to: AudioProximityState,
    ) -> bool {
        use AudioProximityState::{Confirmed, Failed, Listening, Pending};
        matches!(
            (from, to),
            (Pending, Listening)
                | (Listening, Confirmed)
                | (Listening, Failed)
                | (Failed, Listening)
        )
    }

    /// Returns the current accelerometer-proximity state. TapHoverShake-only
    /// — Glance and Hover callers see `Pending` for the session lifetime
    /// because neither runs the shake correlation.
    pub fn accel_proximity(&self) -> AccelerometerProximityState {
        self.accel_proximity
    }

    /// Drive the accelerometer-proximity state machine.
    ///
    /// The TapHoverShake mirror of [`Self::set_audio_proximity`], with the
    /// identical transition graph and security gate: `Confirmed` is
    /// reachable **only** from `Listening`, so the "devices shook together"
    /// claim cannot be set without an actual recording + cross-correlation.
    /// `Failed -> Listening` permits a retry without restarting the QR cycle.
    ///
    /// ```text
    ///   Pending --> Listening --> Confirmed   (cross-correlation >= threshold)
    ///                       \--> Failed       (timeout / mismatch)
    ///                                ^
    ///                              Listening  (retry)
    /// ```
    ///
    /// Returns `Err(InvalidTransition { .. })` for any transition not in the
    /// graph; the caller logs + surfaces a generic proximity-failure UX.
    pub fn set_accel_proximity(
        &mut self,
        new_state: AccelerometerProximityState,
    ) -> Result<(), AccelStateError> {
        if !Self::accel_transition_allowed(self.accel_proximity, new_state) {
            return Err(AccelStateError::InvalidTransition {
                from: self.accel_proximity,
                to: new_state,
            });
        }
        self.accel_proximity = new_state;
        // Open the capture window on entry to Listening, clear on exit --
        // same clock domain as the audio window so the recorded start and
        // the timeout `now` share `self.monotonic`.
        self.accel_recording_started_at = match new_state {
            AccelerometerProximityState::Listening => {
                // Fresh capture window — discard any envelope from a prior attempt.
                self.accel_local_envelope.clear();
                Some(self.monotonic.now())
            }
            _ => None,
        };
        Ok(())
    }

    /// Enforce the accelerometer-capture timeout budget. The TapHoverShake
    /// mirror of [`Self::check_and_apply_audio_timeout`]:
    ///
    /// - `Ok(false)` and leaves state untouched when not in Listening or
    ///   when the `ACCEL_LISTEN_TIMEOUT` budget has not elapsed.
    /// - `Ok(true)` and transitions Listening -> Failed once it has.
    /// - `Err(AccelStateError::InvalidTransition)` is structurally
    ///   unreachable (Listening -> Failed is in the graph) but the result
    ///   type matches `set_accel_proximity` for caller symmetry.
    ///
    /// Defensive backstop per ADR-031: `Command::AccelerometerStart` gives
    /// the adapter no timeout, and `AccelerometerData` carries no "no peer
    /// motion" signal, so core enforces its own budget to keep the
    /// Listening state from wedging.
    pub fn check_and_apply_accel_timeout(&mut self, now: Instant) -> Result<bool, AccelStateError> {
        let started = match (self.accel_proximity, self.accel_recording_started_at) {
            (AccelerometerProximityState::Listening, Some(t)) => t,
            _ => return Ok(false),
        };
        if now.saturating_duration_since(started) < ACCEL_LISTEN_TIMEOUT {
            return Ok(false);
        }
        self.set_accel_proximity(AccelerometerProximityState::Failed)?;
        Ok(true)
    }

    /// Returns `true` iff the transition is permitted by the accelerometer
    /// state graph. Pure function -- exposed for tests and orchestrator
    /// preflight. Same graph as [`Self::audio_transition_allowed`].
    pub(crate) fn accel_transition_allowed(
        from: AccelerometerProximityState,
        to: AccelerometerProximityState,
    ) -> bool {
        use AccelerometerProximityState::{Confirmed, Failed, Listening, Pending};
        matches!(
            (from, to),
            (Pending, Listening)
                | (Listening, Confirmed)
                | (Listening, Failed)
                | (Failed, Listening)
        )
    }

    /// Append locally-captured accelerometer magnitude samples to the SHAK
    /// envelope. Samples outside the `Listening` capture window are ignored.
    ///
    /// The engine forwards `Event::AccelerometerData` here while the
    /// TapHoverShake shake stage is active (wired in the engine; ADR-031
    /// command/event). Glance/Hover never enter `Listening`, so they record
    /// nothing and never emit a SHAK.
    pub fn record_accel_envelope_samples(&mut self, samples: &[f32]) {
        if self.accel_proximity == AccelerometerProximityState::Listening {
            self.accel_local_envelope.extend_from_slice(samples);
        }
    }

    /// Number of samples in the local accelerometer envelope captured so far.
    /// The engine reads this as a shake-capture progress / readiness seam.
    pub fn accel_envelope_len(&self) -> usize {
        self.accel_local_envelope.len()
    }

    /// Build the SHAK QR carrying our AEAD-sealed accelerometer envelope, or
    /// `None` if the shake stage is not ready to transmit.
    ///
    /// F5 timing gate: `None` unless `transport_key` exists (post-VRFY DH),
    /// `accel_proximity == Listening`, and we have recorded samples. The
    /// envelope is sealed under our own `session_id` (F2 sender-AAD binding) so
    /// a peer that reflects it back fails AEAD at us.
    fn build_shake_qr(&self) -> Option<String> {
        if self.accel_proximity != AccelerometerProximityState::Listening
            || self.accel_local_envelope.is_empty()
        {
            return None;
        }
        let key = self.transport_key?;
        let sealed =
            accel_envelope::seal_envelope(&key, &self.session_id, &self.accel_local_envelope);
        Some(qr_codec::format_shake_qr(&self.session_id, &sealed))
    }

    /// Handle an inbound SHAK stage: open the peer's sealed envelope and
    /// cross-correlate it against our local recording to drive `accel_proximity`.
    ///
    /// Advisory only — returns the unchanged `ProtocolState` and never gates
    /// completion (security-review F8). Gates:
    /// - Acts only while `accel_proximity == Listening` (TapHoverShake) and we
    ///   have a local envelope — other modes record nothing to correlate.
    /// - F5: requires `transport_key`; a SHAK arriving before the key exists is
    ///   dropped (no buffering, no error).
    /// - F2: opens under `peer_session_id`, so a reflected own-envelope (sealed
    ///   under our sid) fails AEAD and is dropped, leaving `Listening` for the
    ///   timeout backstop to resolve to `Failed`.
    fn handle_shake(&mut self, sealed: &[u8]) -> ProtocolState {
        if self.accel_proximity != AccelerometerProximityState::Listening
            || self.accel_local_envelope.is_empty()
        {
            return self.state.clone();
        }
        let (Some(key), Some(peer_sid)) = (self.transport_key, self.peer_session_id) else {
            return self.state.clone(); // F5: no transport_key yet -> drop
        };
        if let Some(peer_envelope) = accel_envelope::open_envelope(&key, &peer_sid, sealed) {
            let correlation = crate::exchange::accelerometer::cross_correlate(
                &self.accel_local_envelope,
                &peer_envelope,
            );
            let threshold = crate::exchange::accelerometer::AccelerometerConfig::default()
                .correlation_threshold;
            let outcome = if correlation >= threshold {
                AccelerometerProximityState::Confirmed
            } else {
                AccelerometerProximityState::Failed
            };
            // Listening -> Confirmed and Listening -> Failed are both in the
            // graph, so this always succeeds; the transition must still run in
            // release (debug_assert would compile the call out), so evaluate it
            // unconditionally and only assert the must-use result in debug.
            if self.set_accel_proximity(outcome).is_err() {
                debug_assert!(false, "valid accel transition was rejected");
            }
            // F7: drop the transient envelope once correlated.
            self.accel_local_envelope.clear();
        }
        self.state.clone()
    }

    /// Cancel the session, transitioning to Failed and clearing sensitive data.
    pub fn cancel(&mut self) {
        self.state = ProtocolState::Failed("cancelled".to_string());
        self.clear_sensitive();
    }

    /// Get the QR payload to display based on current state, drawn at the
    /// layout the link trainer picks for it.
    ///
    /// Returns `None` after the finalized grace period expires or after
    /// the FAIL broadcast window closes.
    pub fn get_display_qr(&mut self) -> Option<QrPayload> {
        let mut payload = self.next_stage_frame()?;
        let now = self.monotonic.now();
        if matches!(self.state, ProtocolState::Finalized) {
            // No camera, so no echo, once the exchange is saved: the code
            // stays where the peer last read it (design D6, D12).
            self.trainer.hold();
        }
        let sweeping = self.trainer.is_sweeping(now);
        if sweeping {
            payload.display_duration_ms = jittered(self.trainer.sweep_dwell_ms());
        }
        let header = self.trainer.next_frame(now);
        // Dev instrumentation (dev-logging only; no PII — layout ids and a
        // count). Logged on change, so a run shows when the link settled,
        // where, and how often it fell back to sweeping.
        let training = (sweeping, self.trainer.last_good_layout());
        if self.logged_training != Some(training) {
            self.logged_training = Some(training);
            tracing::info!(
                "[MSX] train sweeping={sweeping} settled={:?} peer_reads={}",
                training.1,
                header.total_reads()
            );
        }
        Some(Self::with_training_header(payload, &header))
    }

    fn with_training_header(mut payload: QrPayload, header: &TrainingHeader) -> QrPayload {
        // Every frame this session formats takes a header; an error here
        // would mean the codec built a frame it cannot parse.
        if let Ok(data) = qr_codec::with_header(&payload.data, header) {
            payload.data = data;
            payload.layout = header.layout();
        }
        payload
    }

    /// The frame for the current state, before the trainer places it.
    fn next_stage_frame(&mut self) -> Option<QrPayload> {
        // A stalled session re-advertises. Recovery is driven by *receiving* a
        // peer INIT, but no state past Transferring shows one — so two stalled
        // sides can neither act on each other nor announce themselves, which is
        // the mutual deadlock in
        // `2026-08-18-hover-transfer-stalls-on-the-last-chunk`. Offering our
        // unchanged advertisement costs one frame in four and gives the other
        // side something it can act on.
        if self.stalled_long_enough_to_readvertise()
            && random_below(4) == 0
            && let Some(qr_data) = self.init_qr_cache.clone()
        {
            return Some(QrPayload {
                data: qr_data,
                error_correction: FRAME_ERROR_CORRECTION.to_string(),
                display_duration_ms: jittered(DISPLAY_MS_INIT),
                layout: 0,
            });
        }
        match &self.state {
            ProtocolState::Idle => {
                let qr_data = self.build_init_qr();
                self.init_qr_cache = Some(qr_data.clone());
                self.state = ProtocolState::Advertising;
                // Dev instrumentation (dev-logging only; no PII). This is the
                // instant our QR first exists, and until it does every peer
                // INIT we decode is discarded. Nothing recorded it, so the
                // 43 s an exchange spent looking frozen could not be
                // attributed (2026-08-19 Hover run).
                tracing::info!("[MSX] INIT built — now Advertising");
                Some(QrPayload {
                    data: qr_data,
                    error_correction: FRAME_ERROR_CORRECTION.to_string(),
                    display_duration_ms: jittered(DISPLAY_MS_INIT),
                    layout: 0,
                })
            }
            ProtocolState::Advertising => {
                let qr_data = self
                    .init_qr_cache
                    .clone()
                    .unwrap_or_else(|| self.build_init_qr());
                Some(QrPayload {
                    data: qr_data,
                    error_correction: FRAME_ERROR_CORRECTION.to_string(),
                    display_duration_ms: jittered(DISPLAY_MS_INIT),
                    layout: 0,
                })
            }
            ProtocolState::Discovered => {
                // Transient state — should move to Transferring quickly
                self.display_cycle += 1;
                self.get_data_chunk_qr()
            }
            ProtocolState::Transferring { .. } => {
                self.display_cycle += 1;
                // Roughly one frame in four re-shows INIT so a slower peer
                // still in Advertising can discover us (fixes the race where
                // one device transitions to Transferring before the other
                // scans our INIT). Drawn, not counted — see `random_below`.
                if random_below(4) == 0 {
                    let qr_data = self
                        .init_qr_cache
                        .clone()
                        .unwrap_or_else(|| self.build_init_qr());
                    Some(QrPayload {
                        data: qr_data,
                        error_correction: FRAME_ERROR_CORRECTION.to_string(),
                        // INIT dwell, not DATA: this frame exists so a peer
                        // still in Advertising can discover us, and that peer
                        // is scanning for an INIT at INIT cadence. Emitting
                        // the rescue frame at the shorter DATA dwell made the
                        // recovery path itself too brief to capture.
                        display_duration_ms: jittered(DISPLAY_MS_INIT),
                        layout: 0,
                    })
                } else {
                    self.get_data_chunk_qr()
                }
            }
            ProtocolState::Verifying => {
                self.display_cycle += 1;
                // Offer VRFY *and* CONF (randomized): a peer that has already
                // reached Confirming needs our CONF (card hash), which is
                // always computable here — without it, that peer starves
                // (device-proven deadlock 2026-07-24). No shake in Verifying.
                // Keep advertising our ACK bitmap on a few frames. It rides
                // only on DATA, and we reach Verifying the moment the peer's
                // last chunk lands — so the frame that would have told the
                // peer we hold it is never sent, and a peer whose own chunks
                // are all acked is left in Transferring until it happens to
                // catch our VRFY. That is the same "must catch one specific
                // frame" stall as the chunk aliasing in `random_below`
                // (`2026-08-18-hover-transfer-stalls-on-the-last-chunk`).
                let qr = if self.display_cycle % 7 < 2 {
                    self.get_data_chunk_qr()
                        .unwrap_or_else(|| self.final_frame_qr())
                } else {
                    self.final_frame_qr()
                };
                // If we stashed the peer's reveal key (received VRFY while still
                // Transferring), process it now that we've generated our own VRFY
                // for the peer to scan.
                self.try_process_stashed_reveal_key();
                Some(qr)
            }
            ProtocolState::Confirming => {
                self.apply_kept_final_tag();
                if !matches!(self.state, ProtocolState::Confirming) {
                    return self.next_stage_frame();
                }
                self.display_cycle += 1;
                // TapHoverShake exchanges its accel envelope via SHAK on phase 6
                // (advisory co-location signal). Every other frame is the
                // final frame: one read of it advances a peer in Verifying
                // or Confirming, so the ending never depends on catching one
                // frame type out of a cycle. Cycling VRFY and CONF deadlocked
                // two Confirming peers for the full timeout (device-proven
                // 2026-07-25 Pixel↔Samsung).
                if self.display_cycle % 7 == 6
                    && let Some(shake_qr) = self.build_shake_qr()
                {
                    Some(QrPayload {
                        data: shake_qr,
                        error_correction: FRAME_ERROR_CORRECTION.to_string(),
                        display_duration_ms: jittered(DISPLAY_MS_FINAL),
                        layout: 0,
                    })
                } else {
                    Some(self.final_frame_qr())
                }
            }
            // Not resting states any more: one final frame takes a session
            // from Confirming straight to Finalized. Kept in the public
            // enum for the shells' bindings.
            ProtocolState::Complete | ProtocolState::RetryReady => Some(self.final_frame_qr()),
            ProtocolState::Finalized => {
                // Show DONE until the peer says it saved too, then BOTH for
                // a short linger (design D6). The grace period stays the
                // ceiling for a peer that never answers.
                let now = self.monotonic.now();
                let entered = *self.phase_entered_at.get_or_insert(now);
                let ceiling = if self.awaits_a_decision() {
                    DECISION_CEILING
                } else {
                    FINALIZED_GRACE_DURATION
                };
                if self.peer_showed_both || now.duration_since(entered) > ceiling {
                    return None;
                }
                if self.peer_ending.is_some() && self.ending.is_some() {
                    let linger = self.both_linger();
                    let deadline = *self.both_deadline.get_or_insert(now + linger);
                    if now >= deadline {
                        return None;
                    }
                    return Some(self.both_frame_qr());
                }
                // Also interleave DATA if peer hasn't ACK'd all chunks.
                let all_acked = self
                    .peer_ack_bitmap
                    .as_ref()
                    .map(|b| b.is_complete())
                    .unwrap_or(false);
                let phase = self.display_cycle % 7;
                self.display_cycle += 1;
                if !all_acked && phase < 3 {
                    self.get_data_chunk_qr()
                        .or_else(|| Some(self.final_frame_qr()))
                } else {
                    Some(self.final_frame_qr())
                }
            }
            ProtocolState::Failed(_) => self.fail_frame_qr(),
        }
    }

    /// Process a scanned QR code from the peer.
    ///
    /// Returns the new protocol state after processing.
    pub fn process_scanned_qr(&mut self, raw: &str) -> ProtocolState {
        let Frame {
            header,
            stage: parsed,
        } = match qr_codec::parse_frame(raw) {
            Ok(frame) => frame,
            Err(QrCodecError::OldFormat) => {
                self.note_old_format_frame();
                return self.state.clone();
            }
            Err(_) => return self.state.clone(),
        };
        let sender = parsed.session_id();
        // Our own code, seen in a reflection or in the peer's preview. Told
        // by session id: two phones can draw byte-identical frames, so the
        // content cannot tell (design D9).
        if *sender == self.session_id {
            self.own_frames_seen = self.own_frames_seen.saturating_add(1);
            return self.state.clone();
        }
        self.peer_frames_seen = self.peer_frames_seen.saturating_add(1);
        // Only the phone we are exchanging with trains us; before a peer is
        // bound, any opening frame may be it.
        if self.peer_session_id.is_none_or(|peer| peer == *sender) {
            self.trainer.note_peer_frame(&header, self.monotonic.now());
            self.peer_reported_reads = header.total_reads();
            self.old_format_seen = None;
        }

        match parsed {
            StageQr::Init {
                session_id,
                ephemeral,
                commitment_hash,
                display_name: _,
                relay_url,
            } => self.handle_init(session_id, ephemeral, commitment_hash, relay_url),
            StageQr::Data {
                session_id,
                chunk_idx,
                chunk_total,
                ack_bitmap,
                crc: _,
                payload,
            } => self.handle_data(session_id, chunk_idx, chunk_total, ack_bitmap, payload),
            StageQr::Final {
                session_id,
                reveal_key,
                tag,
            } => self.handle_final(session_id, reveal_key, tag),
            StageQr::Done {
                session_id,
                reveal_key,
                tag,
            } => self.handle_done(session_id, reveal_key, tag),
            StageQr::Both {
                session_id, tag, ..
            } => self.handle_both(session_id, tag),
            StageQr::Reveal {
                session_id,
                reveal_key,
            } => {
                if self.peer_session_id == Some(session_id) {
                    self.handle_verify(reveal_key)
                } else {
                    self.state.clone()
                }
            }
            StageQr::Fail { session_id } => self.handle_fail(session_id),
            StageQr::Shake {
                session_id: _,
                sealed_envelope,
            } => self.handle_shake(&sealed_envelope),
        }
    }

    fn build_init_qr(&self) -> String {
        // INID (INIT+Data) disabled for now — the combined QR is too dense for
        // older cameras (Samsung S7).
        // TODO: re-enable when QR scanning reliability improves (bigger screens,
        // better cameras, or binary QR mode).
        //
        // let ciphertext = self.commitment.ciphertext();
        // if ciphertext.len() <= chunk size {
        //     return qr_codec::format_in2d_qr(...);
        // }
        qr_codec::format_ini2_qr_with_relay(
            &self.session_id,
            self.ephemeral_public.as_bytes(),
            self.commitment.hash(),
            &self.display_name,
            self.our_relay_url.as_deref(),
        )
    }

    fn handle_init(
        &mut self,
        session_id: [u8; 16],
        ephemeral: [u8; 32],
        commitment_hash: [u8; 32],
        relay_url: Option<String>,
    ) -> ProtocolState {
        // Only accept INIT while Advertising
        if !matches!(self.state, ProtocolState::Advertising) {
            if self.peer_restart_warrants_rehandshake(&session_id) {
                self.rehandshake_after_peer_restart();
                // Fall through and accept this INIT into the fresh session.
                //
                // ADR-071 first discarded it and waited to be advertised at
                // again. That cost a round trip, and the round trip is a race:
                // our new ephemeral invalidates the key the peer derived from
                // our old INIT, so the peer must reset too — and can reset
                // again before we catch its next INIT. Device-observed as three
                // re-handshakes that each ended in decrypt_fail climbing
                // (`2026-08-18-hover-transfer-stalls-on-the-last-chunk`).
                // Binding to the ephemeral in the frame that triggered the
                // reset closes the window; it is an ordinary handshake, just
                // without the wait.
            }
            // Dev instrumentation (dev-logging only; no PII — state name).
            // A peer INIT decoded before our own INIT exists is dropped in
            // silence: we only reach Advertising once `get_display_qr` has
            // built our QR. On device that swallowed 40 successfully decoded
            // peer INITs in three seconds while the exchange looked frozen
            // (2026-08-19 Hover run).
            if !matches!(self.state, ProtocolState::Advertising) {
                tracing::info!(
                    "[MSX] INIT dropped — not Advertising yet (state={:?})",
                    self.state
                );
                return self.state.clone();
            }
        }
        self.note_progress();

        self.peer_session_id = Some(session_id);
        self.peer_ephemeral = Some(ephemeral);
        self.peer_commitment_hash = Some(commitment_hash);
        self.peer_relay_url = relay_url;

        match self.ephemeral_secret.take() {
            Some(secret) => {
                let peer_public = X25519Public::from(ephemeral);
                let shared_secret = secret.diffie_hellman(&peer_public);
                if !shared_secret.was_contributory() {
                    self.state = ProtocolState::Failed("non-contributory DH output".to_string());
                    return self.state.clone();
                }
                let transport_key = self.derive_transport_key(shared_secret.as_bytes());
                self.transport_key = Some(transport_key);
                // Retain the ephemeral for the post-finalize ratchet bootstrap
                // (Option A). `ephemeral_secret` stays `None` so the
                // double-key-agreement guard above still fires.
                self.ratchet_ephemeral = Some(secret);
            }
            _ => {
                self.state = ProtocolState::Failed("ephemeral secret already consumed".to_string());
                return self.state.clone();
            }
        }

        self.prepare_outbound_chunks();

        // Transition to Transferring (skip Discovered for efficiency)
        self.update_transfer_state();
        self.state.clone()
    }

    fn handle_data(
        &mut self,
        frame_session_id: [u8; 16],
        chunk_idx: u16,
        chunk_total: u16,
        ack_bitmap_bytes: Vec<u8>,
        encrypted_payload: Vec<u8>,
    ) -> ProtocolState {
        // Accept DATA in Transferring, Discovered, or Verifying.
        // In Verifying, we still need to process the peer's ACK bitmap updates
        // so they learn which of their chunks we received (asymmetric payload sizes
        // can cause one side to reach Verifying before the other finishes transfer).
        if !matches!(
            self.state,
            ProtocolState::Transferring { .. }
                | ProtocolState::Discovered
                | ProtocolState::Verifying
        ) {
            self.note_dropped_frame("DATA", "wrong-state");
            return self.state.clone();
        }
        if self.peer_session_id != Some(frame_session_id) {
            self.note_dropped_frame("DATA", "wrong-peer");
            return self.state.clone();
        }
        if chunk_total == 0
            || chunk_idx >= chunk_total
            || self
                .peer_chunks_total
                .is_some_and(|total| total != chunk_total)
        {
            self.note_dropped_frame("DATA", "invalid-chunk-range");
            return self.state.clone();
        }

        let transport_key = match &self.transport_key {
            Some(k) => *k,
            None => {
                self.note_dropped_frame("DATA", "no-transport-key");
                return self.state.clone();
            }
        };

        // Transport-decrypt the chunk. On AEAD failure or malformed
        // ciphertext, increment `transport_decrypt_failures` so callers can
        // distinguish "chunk hasn't arrived" from "chunk arrived corrupted
        // or tampered" (site 1 of silent-failures-in-security-paths). The
        // buffer/bitmap stay untouched so a legitimate retransmit at this
        // chunk_idx still succeeds — the counter is purely observational.
        let ad = data_frame_ad(&frame_session_id, chunk_idx, chunk_total, &ack_bitmap_bytes);
        match self.transport_decrypt(&transport_key, &ad, &encrypted_payload) {
            Ok(decrypted) => {
                let valid_ack = match ack_bitmap_bytes.as_slice() {
                    [] => true,
                    &[low, high, bits] => self
                        .peer_ack_bitmap
                        .as_mut()
                        .is_some_and(|bitmap| bitmap.merge_ack_page([low, high, bits])),
                    _ => false,
                };
                if !valid_ack {
                    self.note_dropped_frame("DATA", "invalid-ack-page");
                    return self.state.clone();
                }
                if self.inbound_buffer.is_none() {
                    self.inbound_buffer = Some(ReassemblyBuffer::new(chunk_total));
                    self.inbound_bitmap = Some(ChunkBitmap::new(chunk_total));
                    self.peer_chunks_total = Some(chunk_total);
                }
                if let Some(ref mut buffer) = self.inbound_buffer {
                    buffer.insert(chunk_idx, decrypted);
                }
                if let Some(ref mut bitmap) = self.inbound_bitmap {
                    bitmap.mark_received(chunk_idx);
                }
            }
            Err(_) => {
                self.transport_decrypt_failures = self.transport_decrypt_failures.saturating_add(1);
                // Dev instrumentation (dev-logging only; no PII — indices only).
                // A chunk that keeps failing AEAD is never marked received, so
                // transfer stalls at "N/M" with the missing chunk invisible
                // (2026-07-25 Pixel↔Samsung transfer-stall diagnosis).
                tracing::info!(
                    "[MSX] chunk decrypt FAIL idx={chunk_idx} total={chunk_total} \
                     (corrupt/tampered — not marked received)"
                );
            }
        }

        // Dev instrumentation (dev-logging only; no PII — indices only). Which
        // chunk the peer actually *chose to show* is not derivable from our own
        // side: a stall pins `missing` without saying whether the frames we keep
        // decoding carry the chunk we need. Two rounds of the 2026-08 Hover
        // diagnosis were spent inferring the peer's display from our receipts
        // and were wrong both times
        // (`2026-08-18-hover-transfer-stalls-on-the-last-chunk`).
        let peer_holds: Vec<u16> = (0..self.outbound_total)
            .filter(|i| {
                self.peer_ack_bitmap
                    .as_ref()
                    .map(|b| b.has(*i))
                    .unwrap_or(false)
            })
            .collect();
        tracing::info!("[MSX] rx idx={chunk_idx}/{chunk_total} peer_holds={peer_holds:?}");

        // Only advance transfer state if not already past Transferring.
        // In Verifying, we accept DATA only for the ACK bitmap update.
        if !matches!(self.state, ProtocolState::Verifying) {
            self.update_transfer_state();
        }
        self.state.clone()
    }

    fn handle_verify(&mut self, reveal_key: [u8; 32]) -> ProtocolState {
        // Accept VRFY in Verifying or Transferring.
        // With asymmetric payload sizes one side may reach Verifying while the other
        // is still Transferring. Receiving VRFY while Transferring means the peer
        // has all our chunks and has moved to Verifying; we stash the reveal key and
        // fast-track to Verifying so we can send our own VRFY in the next display cycle.
        if matches!(self.state, ProtocolState::Transferring { .. }) {
            self.peer_reveal_key = Some(reveal_key);
            // The peer's VRFY proves it holds all of *our* chunks. It says
            // nothing about whether we hold all of *its*, and advancing
            // regardless meant the next VRFY reached `process_reveal_key`,
            // found nothing to assemble and killed a transfer that was still
            // progressing — the mechanism behind ADR-071 recovery converging
            // only six runs in ten
            // (`2026-08-18-hover-transfer-stalls-on-the-last-chunk`).
            //
            // So stash the key and stay put until our own side is complete.
            // `try_process_stashed_reveal_key` picks it up from the Verifying
            // display arm once we get there.
            let ours_complete = self
                .inbound_buffer
                .as_ref()
                .is_some_and(|b| b.assemble().is_some());
            if ours_complete {
                self.state = ProtocolState::Verifying;
            }
            return self.state.clone();
        }

        if !matches!(self.state, ProtocolState::Verifying) {
            return self.state.clone();
        }

        // Process the reveal key (either just received, or stashed earlier)
        self.process_reveal_key(reveal_key)
    }

    /// Attempt to verify and decrypt peer data using the given reveal key.
    /// Called from handle_verify and from try_process_stashed_reveal_key.
    fn process_reveal_key(&mut self, reveal_key: [u8; 32]) -> ProtocolState {
        let ciphertext = match self.inbound_buffer.as_ref().and_then(|b| b.assemble()) {
            Some(ct) => ct,
            None => {
                // Not a failure while chunks can still arrive: keep the key and
                // let the stashed-key path retry. The step timeout still ends a
                // transfer that genuinely never completes, so this cannot hang.
                self.peer_reveal_key = Some(reveal_key);
                return self.state.clone();
            }
        };

        let peer_hash = match &self.peer_commitment_hash {
            Some(h) => *h,
            None => {
                self.fail_from_mismatch("missing peer commitment hash");
                return self.state.clone();
            }
        };

        // Build peer's commitment context from their relay metadata (T1.7)
        let peer_context = Self::build_commitment_context(self.peer_relay_url.as_deref());

        if !Commitment::verify_hash_with_context(
            &reveal_key,
            &ciphertext,
            &peer_hash,
            &peer_context,
        ) {
            self.fail_from_mismatch("commitment verification failed");
            return self.state.clone();
        }

        match Commitment::open_with_key(&reveal_key, &ciphertext) {
            Ok(plaintext) => {
                if let Some(own) = self.own_identity {
                    let (Some(peer_sid), Some(peer_eph)) =
                        (self.peer_session_id, self.peer_ephemeral)
                    else {
                        self.fail_from_mismatch("payload opened before the peer's INIT");
                        return self.state.clone();
                    };
                    match payload::open(
                        &plaintext,
                        &peer_sid,
                        &peer_eph,
                        self.peer_relay_url.as_deref(),
                        &own,
                    ) {
                        Ok(peer) if !self.require_registry || peer.registry.is_some() => {
                            self.peer_payload = Some(peer)
                        }
                        Ok(_) | Err(_) => {
                            // No confirm leaves this phone for a payload it
                            // could not verify (vauchi/private#1217).
                            self.fail_and_tell_peer("peer payload did not verify");
                            return self.state.clone();
                        }
                    }
                }
                self.received_data = Some(plaintext);
                self.peer_reveal_key = Some(reveal_key);
                self.state = ProtocolState::Confirming;
                self.apply_kept_final_tag();
            }
            Err(_) => {
                self.fail_from_mismatch("decryption failed");
            }
        }

        self.state.clone()
    }

    /// If we received the peer's reveal key while still Transferring, it was
    /// stashed in `peer_reveal_key` without decryption. Once we reach Verifying
    /// and have displayed our own VRFY, process the stashed key.
    fn try_process_stashed_reveal_key(&mut self) {
        if self.received_data.is_some() {
            return; // Already processed
        }
        if let Some(key) = self.peer_reveal_key {
            self.process_reveal_key(key);
        }
    }

    /// Applies a kept final-frame tag. Held while a shake is still being
    /// recorded: TapHoverShake swaps its motion envelope only in
    /// Confirming, and applying the tag would carry us straight past it.
    fn apply_kept_final_tag(&mut self) {
        // Also held until the app said what this phone holds: a finalized
        // phone has stated it, so the app can act on both statements.
        if !matches!(self.state, ProtocolState::Confirming)
            || self.accel_proximity == AccelerometerProximityState::Listening
            || self.own_holding().is_none()
        {
            return;
        }
        // A tag that does not match is dropped, as a misread is, and the
        // peer's next frame decides (vauchi/private#1217). A peer about to
        // re-handshake (ADR-071) shows frames bound to its old partner until
        // it does; failing on those broke the staggered-start recovery in
        // about half of the runs.
        if let Some((kind, tag)) = self.kept_peer_final_tag.take()
            && let Some(label) = self.read_peer_tag(kind, &tag)
        {
            self.finalize_on_peer_tag(label);
        }
    }

    /// Handle the peer's confirm: its reveal key and the tag saying it
    /// checked our payload and accepted us. One read takes a session that
    /// holds every chunk to Finalized (design D5).
    ///
    /// Read before our checks of the peer's payload are done, the key and
    /// the tag are kept: the peer may not be read again soon (rig run L7-1).
    fn handle_final(
        &mut self,
        sender: [u8; 16],
        reveal_key: [u8; 32],
        tag: [u8; 32],
    ) -> ProtocolState {
        self.handle_tagged(TagKind::Confirm, sender, reveal_key, tag)
    }

    fn handle_tagged(
        &mut self,
        kind: TagKind,
        sender: [u8; 16],
        reveal_key: [u8; 32],
        tag: [u8; 32],
    ) -> ProtocolState {
        // The tag binds both session ids, so a frame from any session but
        // our peer's could only ever mismatch. Ignoring it keeps a
        // bystander's frame from failing a live exchange.
        if self.peer_session_id != Some(sender) {
            return self.state.clone();
        }
        if !matches!(
            self.state,
            ProtocolState::Transferring { .. }
                | ProtocolState::Verifying
                | ProtocolState::Confirming
        ) {
            return self.state.clone();
        }
        if !matches!(self.state, ProtocolState::Confirming) {
            self.handle_verify(reveal_key);
        }
        self.kept_peer_final_tag = Some((kind, tag));
        self.apply_kept_final_tag();
        self.state.clone()
    }

    /// The label the peer's tag carries, among those a frame of `kind`
    /// allows. `None` until the peer's payload is open, as for our own tags.
    fn read_peer_tag(&self, kind: TagKind, tag: &[u8; 32]) -> Option<TagLabel> {
        let (own, peer) = self.sides()?;
        confirmation::read(self.transport_key.as_ref()?, kind, tag, &peer, &own)
    }

    fn note_peer_label(&mut self, label: TagLabel) {
        self.peer_holding = Some(label.holding());
        if let TagLabel::Done(ending) = label {
            self.peer_ending = Some(ending);
        }
    }

    /// Finalize on the peer's verified confirm (or done, which implies it).
    /// We reach Confirming only after our own checks of the peer passed, so
    /// both sides have accepted each other (vauchi/private#1217).
    fn finalize_on_peer_tag(&mut self, label: TagLabel) {
        self.state = ProtocolState::Finalized;
        // Start of the finalized grace period (wall-clock based).
        self.phase_entered_at = Some(self.monotonic.now());
        self.display_cycle = 0;
        self.note_peer_label(label);
    }

    /// Both sides as a tag covers them. `None` until the peer's payload is
    /// open, so no confirm can leave this phone before its checks of the
    /// peer passed.
    fn sides(&self) -> Option<(Side<'_>, Side<'_>)> {
        let own = Side {
            session_id: &self.session_id,
            ephemeral: self.ephemeral_public.as_bytes(),
            commitment_hash: self.commitment.hash(),
            payload: &self.local_card,
        };
        let peer = Side {
            session_id: self.peer_session_id.as_ref()?,
            ephemeral: self.peer_ephemeral.as_ref()?,
            commitment_hash: self.peer_commitment_hash.as_ref()?,
            payload: self.received_data.as_deref()?,
        };
        Some((own, peer))
    }

    /// Our tag for the peer under `label`, keyed from the transport key
    /// over both sides (`confirmation.rs`).
    fn own_tag(&self, label: TagLabel) -> Option<[u8; 32]> {
        let (own, peer) = self.sides()?;
        Some(confirmation::tag(
            self.transport_key.as_ref()?,
            label,
            &own,
            &peer,
        ))
    }

    fn prepare_outbound_chunks(&mut self) {
        let ciphertext = self.commitment.ciphertext();
        // Sized once, here, from the read rate the peer has reported so
        // far: chunk indices and the ACK bitmap are only valid for one
        // size, so it cannot change after DATA starts (design D4).
        let chunker = Chunker::new(
            ciphertext,
            link_trainer::chunk_bytes_for(self.peer_reported_reads),
        );
        let total = chunker.total_chunks();
        self.outbound_total = total;

        if self.transport_key.is_none() {
            return;
        }
        self.peer_ack_bitmap = Some(ChunkBitmap::new(total));
        self.ack_page_cursor = 0;

        // Kept unencrypted (they are already the sealed commitment): each
        // frame encrypts its chunk together with the ACK it carries.
        let mut chunks = Vec::with_capacity(total as usize);
        for i in 0..total {
            if let Some(chunk_data) = chunker.chunk(i) {
                chunks.push(chunk_data.to_vec());
            }
        }
        self.outbound_chunks = chunks;
        self.pending_chunk_order.clear();
    }

    fn get_data_chunk_qr(&mut self) -> Option<QrPayload> {
        if self.outbound_chunks.is_empty() {
            return None;
        }

        let total = self.outbound_total;

        // Show each chunk the peer still needs once per pass, in a fresh
        // random order. A fixed rotation ties the chunk index to the display
        // cycle and a camera sampling on its own clock then receives one index
        // forever (see `random_below`); drawing independently every frame
        // would instead cost a coupon-collector factor on a large card.
        // Reshuffling per pass keeps full coverage in `n` frames with no fixed
        // phase for a scanner to lock onto.
        let mut order = std::mem::take(&mut self.pending_chunk_order);
        order.retain(|idx| !self.peer_ack_bitmap.as_ref().is_some_and(|b| b.has(*idx)));
        if order.is_empty() {
            order = (0..total)
                .filter(|idx| !self.peer_ack_bitmap.as_ref().is_some_and(|b| b.has(*idx)))
                .collect();
            for i in (1..order.len()).rev() {
                order.swap(i, random_below(i as u32 + 1) as usize);
            }
        }

        // Everything is ACK'd: chunk 0 goes out as the carrier for our own ACK
        // bitmap, which is how the peer learns which of *their* chunks we hold.
        let idx = order.pop().unwrap_or(0);
        self.pending_chunk_order = order;

        let transport_key = self.transport_key?;
        let ack_bytes = self.outbound_ack_page();
        let ad = data_frame_ad(&self.session_id, idx, total, &ack_bytes);
        let encrypted =
            self.transport_encrypt(&transport_key, &ad, &self.outbound_chunks[idx as usize]);
        let qr_data =
            qr_codec::format_data_qr(&self.session_id, idx, total, &ack_bytes, &encrypted);

        // Dev instrumentation (dev-logging only; no PII — indices only). Pairs
        // with `[MSX] rx`: together the two sides' logs say whether a chunk the
        // peer needs was ever put on screen, which neither side can answer alone.
        let we_hold: Vec<u16> = (0..self.peer_chunks_total.unwrap_or(0))
            .filter(|i| {
                self.inbound_bitmap
                    .as_ref()
                    .map(|b| b.has(*i))
                    .unwrap_or(false)
            })
            .collect();
        tracing::info!(
            "[MSX] tx idx={idx}/{total} rest_of_pass={:?} we_advertise_holding={we_hold:?}",
            self.pending_chunk_order
        );

        Some(QrPayload {
            data: qr_data,
            error_correction: FRAME_ERROR_CORRECTION.to_string(),
            display_duration_ms: jittered(DISPLAY_MS_DATA),
            layout: 0,
        })
    }

    fn outbound_ack_page(&mut self) -> Vec<u8> {
        let Some(bitmap) = self.inbound_bitmap.as_ref() else {
            return Vec::new();
        };
        // An independent cursor keeps every page reachable even when chunk 0
        // carries ACKs or Verifying interleaves only occasional DATA (#1375).
        let index = if bitmap.ack_page(self.ack_page_cursor).is_some() {
            self.ack_page_cursor
        } else {
            0
        };
        let Some(page) = bitmap.ack_page(index) else {
            return Vec::new();
        };
        self.ack_page_cursor = index.saturating_add(1);
        page.to_vec()
    }

    fn update_transfer_state(&mut self) {
        let all_ours_acked = self
            .peer_ack_bitmap
            .as_ref()
            .map(|b| b.is_complete())
            .unwrap_or(false);

        let all_theirs_received = self
            .inbound_buffer
            .as_ref()
            .map(|b| b.is_complete())
            .unwrap_or(false);

        let chunks_acked = self
            .peer_ack_bitmap
            .as_ref()
            .map(|b| b.received_count())
            .unwrap_or(0);
        let chunks_received = self
            .inbound_buffer
            .as_ref()
            .map(|b| b.received_count())
            .unwrap_or(0);
        let peer_total = self.peer_chunks_total.unwrap_or(0);

        // Dev instrumentation (dev-logging only; no PII — counts + booleans).
        // Distinguishes the two ways a "Transferring N/M" stall arises:
        // `ack` = our chunks the peer has confirmed, `recv` = their chunks we
        // hold. A stall with `theirs_recv=false` means we're missing an inbound
        // chunk (decode phase-lock or repeated AEAD failure); with
        // `ours_acked=false` the peer never confirmed one of ours
        // (2026-07-25 Pixel↔Samsung transfer-stall diagnosis).
        // Which indices are outstanding, not just how many. A stall pins the
        // same pair every tick, and the index is what separates "one specific
        // chunk never lands" from "progress is merely slow"
        // (2026-08-18-hover-transfer-stalls-on-the-last-chunk).
        let unacked: Vec<u16> = (0..self.outbound_total)
            .filter(|i| {
                !self
                    .peer_ack_bitmap
                    .as_ref()
                    .map(|b| b.has(*i))
                    .unwrap_or(false)
            })
            .collect();
        let missing: Vec<u16> = (0..peer_total)
            .filter(|i| {
                !self
                    .inbound_bitmap
                    .as_ref()
                    .map(|b| b.has(*i))
                    .unwrap_or(false)
            })
            .collect();
        tracing::info!(
            "[MSX] xfer ack={chunks_acked}/{} recv={chunks_received}/{peer_total} \
             ours_acked={all_ours_acked} theirs_recv={all_theirs_received} \
             unacked={unacked:?} missing={missing:?} decrypt_fail={}",
            self.outbound_total,
            self.transport_decrypt_failures
        );

        if all_ours_acked && all_theirs_received {
            self.state = ProtocolState::Verifying;
        } else {
            self.state = ProtocolState::Transferring {
                chunks_sent: chunks_acked,
                chunks_total: self.outbound_total,
                chunks_received,
                peer_chunks_total: peer_total,
            };
        }
    }

    fn derive_transport_key(&self, shared_secret: &[u8]) -> [u8; 32] {
        use crate::crypto::hkdf::HKDF;
        let prk = HKDF::extract(None, shared_secret);
        let okm = HKDF::expand(&prk, HKDF_INFO, 32).expect("HKDF expand failed");
        let mut key = [0u8; 32];
        key.copy_from_slice(&okm);
        key
    }

    /// A fresh random nonce per call, so re-encrypting a chunk for each
    /// frame (with that frame's ACK as AD) never reuses a nonce.
    fn transport_encrypt(&self, key: &[u8; 32], ad: &[u8], plaintext: &[u8]) -> Vec<u8> {
        let nonce_bytes: [u8; 12] = crate::crypto::random_bytes();

        let cipher = ChaCha20Poly1305::new(key.into());
        let nonce = chacha20poly1305::Nonce::from_slice(&nonce_bytes);

        let payload = Payload {
            msg: plaintext,
            aad: ad,
        };
        let ciphertext = cipher.encrypt(nonce, payload).expect("encryption failed");

        // nonce || ciphertext+tag
        let mut result = Vec::with_capacity(12 + ciphertext.len());
        result.extend_from_slice(&nonce_bytes);
        result.extend_from_slice(&ciphertext);
        result
    }

    /// Count of inbound DATA chunks rejected by the transport AEAD layer.
    ///
    /// Counts both malformed framing (ciphertext shorter than nonce+tag)
    /// and AEAD-verification failures (wrong key, tampered ciphertext,
    /// or replay). A nonzero count combined with stalled progress is
    /// the signal site 1 of `2026-05-21-silent-failures-in-security-paths`
    /// asked for: pre-2026-05-23 these failures were indistinguishable
    /// from "the chunk just hasn't arrived yet" because
    /// `transport_decrypt` returned `Option<Vec<u8>>` and the caller
    /// silently skipped on `None`. The counter saturates at `u32::MAX`
    /// to avoid panicking on a pathological flood.
    pub fn transport_decrypt_failure_count(&self) -> u32 {
        self.transport_decrypt_failures
    }

    fn transport_decrypt(
        &self,
        key: &[u8; 32],
        ad: &[u8],
        ciphertext: &[u8],
    ) -> Result<Vec<u8>, TransportDecryptError> {
        if ciphertext.len() < 12 + 16 {
            return Err(TransportDecryptError::CiphertextTooShort);
        }
        let (nonce_bytes, encrypted) = ciphertext.split_at(12);

        let cipher = ChaCha20Poly1305::new(key.into());
        let nonce = chacha20poly1305::Nonce::from_slice(nonce_bytes);

        let payload = Payload {
            msg: encrypted,
            aad: ad,
        };
        cipher
            .decrypt(nonce, payload)
            .map_err(|_| TransportDecryptError::AeadFailure)
    }

    /// Build commitment context from relay metadata (T1.7).
    ///
    /// Both sides must use the same context construction when creating and
    /// verifying the commitment hash. The context binds relay fields into
    /// the commitment so a MitM cannot swap relay URLs in the INIT QR.
    fn build_commitment_context(relay_url: Option<&str>) -> Vec<u8> {
        // Length-delimited encoding prevents ambiguity between
        // (url_A || pubkey_A) and (url_B || pubkey_B) where url_A is a
        // prefix of url_B. Without delimiters, SHA-256 pre-images could collide.
        let mut context = Vec::new();
        if let Some(url) = relay_url {
            let len = (url.len() as u32).to_be_bytes();
            context.extend_from_slice(&len);
            context.extend_from_slice(url.as_bytes());
        }
        context
    }

    /// Handle a FAIL QR from the peer — abort immediately.
    fn handle_fail(&mut self, sender: [u8; 16]) -> ProtocolState {
        // FAIL is unkeyed and shows its sender's session id on screen, so
        // only the peer we are bound to may end this exchange with it; a
        // bystander's phone failing nearby changes nothing
        // (vauchi/private#1217).
        if self.peer_session_id != Some(sender) {
            return self.state.clone();
        }
        // Don't overwrite Finalized — if we already succeeded, ignore peer's failure.
        if matches!(self.state, ProtocolState::Finalized) {
            return self.state.clone();
        }
        // Don't overwrite existing failure.
        if matches!(self.state, ProtocolState::Failed(_)) {
            return self.state.clone();
        }
        self.state = ProtocolState::Failed("peer reported failure".to_string());
        self.state.clone()
    }

    /// Our final frame for where the exchange stands: the reveal key alone
    /// until our checks of the peer passed; then a confirm; DONE only once
    /// the app saved the peer (vauchi/private#1217).
    fn final_frame_qr(&self) -> QrPayload {
        let reveal_key = self.commitment.reveal_key();
        let data = if let Some(ending) = self.ending {
            self.own_tag(TagLabel::Done(ending))
                .map(|tag| qr_codec::format_done_qr(&self.session_id, reveal_key, &tag))
        } else {
            self.own_holding()
                .and_then(|holding| self.own_tag(TagLabel::Confirm(holding)))
                .map(|tag| qr_codec::format_final_qr(&self.session_id, reveal_key, &tag))
        }
        .unwrap_or_else(|| qr_codec::format_reveal_qr(&self.session_id, reveal_key));
        QrPayload {
            data,
            error_correction: FRAME_ERROR_CORRECTION.to_string(),
            display_duration_ms: jittered(DISPLAY_MS_FINAL),
            layout: 0,
        }
    }

    fn both_frame_qr(&self) -> QrPayload {
        let Some(tag) = self
            .ending
            .and_then(|ending| self.own_tag(TagLabel::Done(ending)))
        else {
            return self.final_frame_qr();
        };
        QrPayload {
            data: qr_codec::format_both_qr(&self.session_id, self.commitment.reveal_key(), &tag),
            error_correction: FRAME_ERROR_CORRECTION.to_string(),
            display_duration_ms: jittered(DISPLAY_MS_FINAL),
            layout: 0,
        }
    }

    /// The peer's DONE: its confirm, and word that it has saved. Counted as
    /// saved only when its tag verifies (vauchi/private#1217).
    fn handle_done(
        &mut self,
        sender: [u8; 16],
        reveal_key: [u8; 32],
        tag: [u8; 32],
    ) -> ProtocolState {
        if self.peer_session_id != Some(sender) {
            return self.state.clone();
        }
        let had_ended = self.peer_ending.is_some();
        if matches!(self.state, ProtocolState::Finalized) {
            if let Some(label) = self.read_peer_tag(TagKind::Done, &tag) {
                // Repeated DONE may mean this peer still needs our receipt.
                // Retry within the live window and the finalized ceiling.
                let now = self.monotonic.now();
                let within_receipt_window =
                    self.both_deadline.is_some_and(|deadline| now < deadline);
                let linger = self.both_linger();
                self.note_peer_label(label);
                if within_receipt_window {
                    self.both_deadline = Some(now + linger);
                }
            }
        } else {
            self.handle_tagged(TagKind::Done, sender, reveal_key, tag);
        }
        if !had_ended && let Some(ending) = self.peer_ending {
            // Dev instrumentation (dev-logging only; no PII): times the
            // DONE / BOTH ending on the rig (design D6).
            if ending.saved() {
                tracing::info!("[MSX] ending: peer saved (DONE read)");
            } else {
                tracing::info!("[MSX] ending: peer kept its connection (DONE read)");
            }
        }
        self.state.clone()
    }

    /// The peer's BOTH ends this phone's display only once this phone has
    /// saved and the DONE tag it carries verifies; anything else is a stray
    /// or forged frame. It also says the peer saved: the phone that stops on
    /// it may never have read a DONE (vauchi/private#1217).
    fn handle_both(&mut self, sender: [u8; 16], tag: [u8; 32]) -> ProtocolState {
        if self.peer_session_id == Some(sender)
            && matches!(self.state, ProtocolState::Finalized)
            && self.ending.is_some()
            && !self.peer_showed_both
            && let Some(label) = self.read_peer_tag(TagKind::Done, &tag)
        {
            tracing::info!("[MSX] ending: BOTH read, stopping");
            self.note_peer_label(label);
            self.peer_showed_both = true;
        }
        self.state.clone()
    }

    /// The final frame for this session, independent of the display cycle
    /// and grace window, drawn where the last frame was. The engine seeds
    /// the `Finalized` success-screen broadcast with it, so a peer still
    /// waiting never reads a stale DATA frame the frozen single-frame
    /// broadcast would otherwise inherit (device-proven half-exchange,
    /// 2026-07-25 Pixel↔Samsung Hover).
    pub fn finalization_qr(&self) -> QrPayload {
        let header = self.trainer.current_frame(self.monotonic.now());
        Self::with_training_header(self.final_frame_qr(), &header)
    }

    /// Fail in a way a peer restart can explain, and so a way ADR-071 may
    /// recover from. A cancel or a peer-reported failure stays final.
    fn fail_from_mismatch(&mut self, reason: &str) {
        self.failed_from_mismatch = true;
        self.state = ProtocolState::Failed(reason.to_string());
    }

    /// Report a frame the machine declined, once per distinct reason per
    /// state, with a running count.
    ///
    /// Every handler here early-returns in silence on a frame it cannot use,
    /// and each of those silences has cost a device iteration to rediscover:
    /// on 2026-08-19 the Pixel dropped 435 decoded DATA frames without a
    /// single line explaining why
    /// (`2026-08-18-hover-transfer-stalls-on-the-last-chunk`). Counting rather
    /// than logging each keeps a stalled peer from flooding the log.
    fn note_dropped_frame(&mut self, kind: &str, reason: &str) {
        self.dropped_frames = self.dropped_frames.saturating_add(1);
        if self.dropped_frames == 1 || self.dropped_frames.is_multiple_of(50) {
            tracing::info!(
                "[MSX] dropped {kind} n={} reason={reason} state={:?}",
                self.dropped_frames,
                self.state
            );
        }
    }

    /// Whether we have been stuck long enough that re-advertising is worth a
    /// frame. Never in the states that are working as intended: `Idle` and
    /// `Advertising` already show INIT, and `Finalized` is done.
    fn stalled_long_enough_to_readvertise(&self) -> bool {
        if matches!(
            self.state,
            ProtocolState::Idle | ProtocolState::Advertising | ProtocolState::Finalized
        ) {
            return false;
        }
        self.last_accepted_at
            .is_some_and(|t| self.monotonic.now().duration_since(t) >= REJOIN_IDLE)
    }

    /// Any accepted peer frame or state advance. Receiving bytes is not
    /// progress — a stalled peer produces those continuously (ADR-071).
    fn note_progress(&mut self) {
        self.last_accepted_at = Some(self.monotonic.now());
        self.foreign_inits = 0;
    }

    /// Whether a peer INIT bearing an unfamiliar session id, arriving while we
    /// are stalled past `Advertising`, is enough to conclude the peer restarted
    /// (ADR-071). Every guard is a reason not to act: the state must be one
    /// that can be abandoned, the exchange must already be failing, a single
    /// stray decode must not count, and two sides resetting together must not
    /// thrash.
    fn peer_restart_warrants_rehandshake(&mut self, session_id: &[u8; 16]) -> bool {
        let resettable = matches!(
            self.state,
            ProtocolState::Transferring { .. }
                | ProtocolState::Verifying
                | ProtocolState::Confirming
                | ProtocolState::Complete
                | ProtocolState::RetryReady
        ) || (matches!(self.state, ProtocolState::Failed(_))
            && self.failed_from_mismatch);
        if !resettable {
            return false;
        }
        // Finalized and Failed are excluded above: one succeeded and persisted
        // a contact, the other owns a FAIL broadcast the user has been shown.
        let same_peer = self.peer_session_id == Some(*session_id);
        let now = self.monotonic.now();
        if !same_peer {
            self.foreign_inits = self.foreign_inits.saturating_add(1);
        }
        let idle = self
            .last_accepted_at
            .is_none_or(|t| now.duration_since(t) >= REJOIN_IDLE);
        let cooling = self
            .last_rehandshake_at
            .is_some_and(|t| now.duration_since(t) < REJOIN_COOLDOWN);

        // Dev instrumentation (dev-logging only; no PII — booleans and a
        // count). A rule that logs only when it fires cannot explain why it
        // stayed quiet, and on device it stayed quiet through ten peer INITs
        // while every frame failed AEAD
        // (`2026-08-18-hover-transfer-stalls-on-the-last-chunk`).
        tracing::info!(
            "[MSX] rejoin check same_peer={same_peer} foreign={} idle={idle} cooling={cooling}",
            self.foreign_inits
        );

        !same_peer && self.foreign_inits >= REJOIN_INIT_THRESHOLD && idle && !cooling
    }

    /// Abandon the current peer binding and advertise again (ADR-071).
    ///
    /// Everything peer-derived is discarded, the old transport and peer
    /// reveal keys zeroized first (ADR-002). Our own session id, ephemeral
    /// and commitment are kept on purpose, for the reason given in the body:
    /// minting new ones made two stranded phones reset past each other.
    fn rehandshake_after_peer_restart(&mut self) {
        tracing::info!(
            "[MSX] peer restarted — rebinding from {:?} (ADR-071)",
            self.state
        );
        if let Some(ref mut key) = self.transport_key {
            key.zeroize();
        }
        if let Some(ref mut key) = self.peer_reveal_key {
            key.zeroize();
        }
        self.transport_key = None;
        self.peer_reveal_key = None;
        self.kept_peer_final_tag = None;
        self.peer_ephemeral = None;
        self.peer_commitment_hash = None;
        self.peer_session_id = None;
        self.peer_ack_bitmap = None;
        self.peer_chunks_total = None;
        self.ack_page_cursor = 0;
        self.peer_relay_url = None;
        self.inbound_buffer = None;
        self.inbound_bitmap = None;
        self.received_data = None;
        self.peer_payload = None;
        // The next peer may be another identity: what this phone holds for
        // it is asked again, and nothing the old peer stated carries over.
        self.own_holding = None;
        self.peer_holding = None;
        self.peer_ending = None;
        self.ending = None;
        // Encrypted under the transport key we just discarded.
        self.outbound_chunks.clear();
        self.outbound_total = 0;
        self.pending_chunk_order.clear();
        self.transport_decrypt_failures = 0;
        self.failed_from_mismatch = false;
        self.foreign_inits = 0;
        self.dropped_frames = 0;
        self.phase_entered_at = None;

        // Our own identity is deliberately kept — session id, ephemeral and
        // commitment. Minting fresh ones invalidates whatever the peer already
        // derived from our INIT, which forces it to reset in turn and lets two
        // stranded sides reset past one another indefinitely (device-observed:
        // three re-handshakes, decrypt_fail climbing throughout). Keeping them
        // means our advertisement stays true, so only the side that actually
        // restarted brings new material and a single rebind converges.
        //
        // This is a second key agreement with the same ephemeral, which
        // `handle_init` otherwise refuses. It is sound here: our INIT QR is
        // public and unchanged, so a peer scanning it twice learns nothing new,
        // and each peer's shared secret still differs by its own ephemeral.
        self.ephemeral_secret = self
            .ephemeral_secret
            .take()
            .or_else(|| self.ratchet_ephemeral.take());
        self.state = ProtocolState::Advertising;
        self.last_rehandshake_at = Some(self.monotonic.now());
        self.last_accepted_at = Some(self.monotonic.now());
    }

    fn clear_sensitive(&mut self) {
        if let Some(ref mut key) = self.transport_key {
            key.zeroize();
        }
        if let Some(ref mut key) = self.peer_reveal_key {
            key.zeroize();
        }
        self.transport_key = None;
        self.peer_reveal_key = None;
        self.kept_peer_final_tag = None;
        self.ephemeral_secret = None;
        self.ratchet_ephemeral = None;
        self.outbound_chunks.clear();
        self.inbound_buffer = None;
        self.received_data = None;
        self.accel_local_envelope.clear();
    }
}

/// Associated data of a DATA frame's chunk: every field the frame carries
/// besides the chunk, so none of them can be misread or swapped without
/// the chunk failing to authenticate (vauchi/private#676).
fn data_frame_ad(session_id: &[u8; 16], chunk_idx: u16, chunk_total: u16, ack: &[u8]) -> Vec<u8> {
    let mut ad = Vec::with_capacity(DATA_FRAME_AD_DOMAIN.len() + 16 + 4 + ack.len());
    ad.extend_from_slice(DATA_FRAME_AD_DOMAIN);
    ad.extend_from_slice(session_id);
    ad.extend_from_slice(&chunk_idx.to_le_bytes());
    ad.extend_from_slice(&chunk_total.to_le_bytes());
    ad.extend_from_slice(ack);
    ad
}

impl Drop for MultiStageSession {
    fn drop(&mut self) {
        self.clear_sensitive();
    }
}

// INLINE_TEST_REQUIRED: jittered is private and its range is not observable
// through one display command.
#[cfg(test)]
mod tests {
    use super::*;

    // Both ends of the ±20% window are reachable: over 2000 draws the chance
    // of missing either one of the 121 values is about 1e-7.
    // @internal
    #[test]
    fn display_jitter_spans_twenty_percent_either_side() {
        let draws: Vec<u32> = (0..2000).map(|_| jittered(300)).collect();

        assert_eq!(draws.iter().min(), Some(&240));
        assert_eq!(draws.iter().max(), Some(&360));
    }
}
