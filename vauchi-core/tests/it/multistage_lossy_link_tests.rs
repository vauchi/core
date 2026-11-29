// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Multi-stage exchange over a *lossy* frame link.
//!
//! The lossless harness in `multistage_e2e_tests` delivers every displayed
//! frame to the peer, which no camera does. A real scanner samples the
//! peer's screen on its own clock, so each side sees roughly one frame in
//! `every`, offset by `phase`. Whether the protocol converges under that
//! sampling is what device runs actually exercise
//! (`2026-08-18-hover-transfer-stalls-on-the-last-chunk`).

use vauchi_core::exchange::multistage::qr_codec::{StageQr, parse_qr};
use vauchi_core::exchange::multistage::session::MultiStageSession;
use vauchi_core::exchange::multistage::types::{ProtocolState, QrPayload};

/// A camera model: whether the frame the peer shows at `tick` is read.
trait Camera {
    fn reads(&mut self, tick: usize, frame: &QrPayload) -> bool;
}

/// How a camera samples the peer's display: one frame in `every`, at `phase`.
#[derive(Clone, Copy, Debug)]
struct Sampling {
    every: usize,
    phase: usize,
}

impl Camera for Sampling {
    fn reads(&mut self, tick: usize, _frame: &QrPayload) -> bool {
        tick % self.every == self.phase
    }
}

/// Drive two sessions across a link where each side reads the other through
/// its own camera model. Returns the tick both reached `Finalized`, or `None`
/// if they were still unfinished after `ticks`.
fn exchange_over_link(
    alice_card: Vec<u8>,
    bob_card: Vec<u8>,
    alice_camera: &mut dyn Camera,
    bob_camera: &mut dyn Camera,
    ticks: usize,
) -> Option<usize> {
    let mut alice = MultiStageSession::new(alice_card);
    let mut bob = MultiStageSession::new(bob_card);

    for tick in 0..ticks {
        let aq = alice.get_display_qr();
        let bq = bob.get_display_qr();
        if let Some(aq) = &aq
            && bob_camera.reads(tick, aq)
        {
            bob.process_scanned_qr(&aq.data);
        }
        if let Some(bq) = &bq
            && alice_camera.reads(tick, bq)
        {
            alice.process_scanned_qr(&bq.data);
        }
        if matches!(alice.get_state(), ProtocolState::Finalized)
            && matches!(bob.get_state(), ProtocolState::Finalized)
        {
            return Some(tick);
        }
    }
    None
}

fn three_chunk_card(tag: u8) -> Vec<u8> {
    // 62 bytes seal to 102, three chunks of 34.
    vec![tag; 62]
}

// @internal
#[test]
fn exchange_completes_across_every_camera_sampling_offset() {
    let mut stalled = Vec::new();

    for alice_every in 1..=5 {
        for alice_phase in 0..alice_every {
            for bob_every in 1..=5 {
                for bob_phase in 0..bob_every {
                    let mut alice_sees = Sampling {
                        every: alice_every,
                        phase: alice_phase,
                    };
                    let mut bob_sees = Sampling {
                        every: bob_every,
                        phase: bob_phase,
                    };
                    if exchange_over_link(
                        three_chunk_card(0xA1),
                        three_chunk_card(0xB2),
                        &mut alice_sees,
                        &mut bob_sees,
                        4000,
                    )
                    .is_none()
                    {
                        stalled.push((alice_sees, bob_sees));
                    }
                }
            }
        }
    }

    assert!(
        stalled.is_empty(),
        "exchange never finalized for {} sampling combination(s): {:?}",
        stalled.len(),
        stalled
    );
}

/// Every chunk index a transferring session still owes, as seen by a camera
/// that samples one frame in `every` starting at `phase`.
fn chunks_seen_by_sampler(every: usize, phase: usize, ticks: usize) -> Vec<u16> {
    let mut alice = MultiStageSession::new(three_chunk_card(0xA1));
    let mut bob = MultiStageSession::new(three_chunk_card(0xB2));
    let bi = bob.get_display_qr().expect("bob advertises");
    alice.get_display_qr().expect("alice advertises");
    alice.process_scanned_qr(&bi.data);

    let mut seen = Vec::new();
    for tick in 0..ticks {
        let Some(frame) = alice.get_display_qr() else {
            continue;
        };
        if tick % every != phase {
            continue;
        }
        if let Ok(StageQr::Data { chunk_idx, .. }) = parse_qr(&frame.data)
            && !seen.contains(&chunk_idx)
        {
            seen.push(chunk_idx);
        }
    }
    seen.sort_unstable();
    seen
}

// @internal
#[test]
fn every_outstanding_chunk_reaches_a_periodically_sampling_scanner() {
    let mut starved = Vec::new();

    for every in 1..=6 {
        for phase in 0..every {
            let seen = chunks_seen_by_sampler(every, phase, 600);
            if seen != vec![0, 1, 2] {
                starved.push((every, phase, seen));
            }
        }
    }

    assert!(
        starved.is_empty(),
        "a scanner sampling at a fixed period never saw every outstanding chunk \
         (every, phase, chunks seen): {starved:?}"
    );
}

/// The device stall of 2026-08-19 left the Pixel holding the peer's chunks
/// 0 and 2 while the peer kept re-showing chunk 2 — the behaviour of a peer
/// that believes we hold 0 and 1. If a `{0, 2}` ACK survived the wire as
/// `{0, 1}`, that would explain it exactly.
// @internal
#[test]
fn a_sparse_ack_bitmap_survives_the_data_frame_round_trip() {
    let session_id = [7u8; 16];
    let mut held = vauchi_core::exchange::multistage::types::ChunkBitmap::new(3);
    held.mark_received(0);
    held.mark_received(2);

    let qr = vauchi_core::exchange::multistage::qr_codec::format_data_qr(
        &session_id,
        1,
        3,
        &held.ack_page(0).unwrap(),
        b"ciphertext",
    );

    let StageQr::Data { ack_bitmap, .. } = parse_qr(&qr).expect("DATA parses") else {
        panic!("expected a DATA frame");
    };
    let mut decoded = vauchi_core::exchange::multistage::types::ChunkBitmap::new(3);
    assert!(decoded.merge_ack_page(ack_bitmap.try_into().unwrap()));

    assert_eq!(
        (decoded.has(0), decoded.has(1), decoded.has(2)),
        (true, false, true),
        "an ACK for chunks 0 and 2 must arrive as 0 and 2"
    );
}

// ── ADR-071: a session re-handshakes when its peer restarts ──────────────
//
// Two people never tap Hover on the same second. Whichever side scans first
// advances alone, and from `Verifying` on it can no longer accept the other's
// INIT — device-observed as 19 decodes per second in which not one frame was
// usable by either side (2026-08-19 Pixel ↔ iPhone).

/// Drive `session` to `Verifying` against a throwaway peer, so it is bound to
/// a peer that will never be heard from again — the state a side lands in when
/// its partner restarts.
fn session_stranded_in_verifying() -> (MultiStageSession, MultiStageSession, StrandedClock) {
    // Both sides share one clock so that advancing it models real elapsed
    // time for the pair. Leaving a session on the system clock, or freezing
    // the fake one after setup, means a stall can never be detected twice —
    // an artifact that made recovery look intermittent when it was the test
    // standing still.
    let clock = std::sync::Arc::new(vauchi_core::monotonic::FakeMonotonicClock::new());
    let mut ahead = MultiStageSession::new(three_chunk_card(0xA1)).with_monotonic(clock.clone());
    let mut gone = MultiStageSession::new(three_chunk_card(0xB2)).with_monotonic(clock.clone());
    let ai = ahead.get_display_qr().expect("advertises");
    let bi = gone.get_display_qr().expect("advertises");
    ahead.process_scanned_qr(&bi.data);
    gone.process_scanned_qr(&ai.data);
    for _ in 0..400 {
        if matches!(ahead.get_state(), ProtocolState::Verifying) {
            break;
        }
        let aq = ahead.get_display_qr();
        let bq = gone.get_display_qr();
        // One read of the peer's reveal or confirm would move `ahead` past
        // Verifying; they are the frames that never arrive from a peer that
        // went away.
        if let Some(bq) = &bq
            && !["RVL4", "CNF5", "DON5"]
                .iter()
                .any(|p| bq.data.starts_with(p))
        {
            ahead.process_scanned_qr(&bq.data);
        }
        if let Some(aq) = &aq {
            gone.process_scanned_qr(&aq.data);
        }
    }
    (ahead, gone, clock)
}

/// The stranded side's clock, so a stall can be reached without waiting for
/// one (CC-06: no real-time sleeps in tests).
type StrandedClock = std::sync::Arc<vauchi_core::monotonic::FakeMonotonicClock>;

/// A single stray INIT decode must never disturb a session. The guard exists
/// because a bystander's QR reaching the camera once is not evidence of
/// anything.
// @internal
#[test]
fn one_foreign_init_does_not_reset_a_session() {
    let (mut ahead, _gone, clock) = session_stranded_in_verifying();
    // Even long past the stall threshold, one sighting is not evidence.
    clock.advance(std::time::Duration::from_secs(60));
    assert!(
        matches!(ahead.get_state(), ProtocolState::Verifying),
        "precondition: stranded past Advertising, got {:?}",
        ahead.get_state()
    );

    let mut stranger = MultiStageSession::new(three_chunk_card(0xCC));
    let init = stranger.get_display_qr().expect("advertises");
    ahead.process_scanned_qr(&init.data);

    assert!(
        matches!(ahead.get_state(), ProtocolState::Verifying),
        "one foreign INIT must not reset, got {:?}",
        ahead.get_state()
    );
}

/// A peer that restarted shows its new INIT continuously. Once that has gone
/// on long enough with no progress, the stranded side must stand down and
/// re-advertise, or the pair is deadlocked until the 120 s step timeout.
// @internal
#[test]
fn a_restarted_peer_pulls_a_stranded_session_back_to_advertising() {
    let (mut ahead, _gone, clock) = session_stranded_in_verifying();
    let mut restarted =
        MultiStageSession::new(three_chunk_card(0xCC)).with_monotonic(clock.clone());
    let init = restarted.get_display_qr().expect("advertises");

    clock.advance(std::time::Duration::from_secs(6));
    for _ in 0..40 {
        ahead.process_scanned_qr(&init.data);
        let _ = ahead.get_display_qr();
    }

    assert!(
        !matches!(ahead.get_state(), ProtocolState::Verifying),
        "a peer advertising a different session must break the stranded \
         binding, got {:?}",
        ahead.get_state()
    );
    assert_eq!(
        ahead.peer_session_id(),
        Some(restarted.session_id()),
        "after standing down we must be bound to the peer that is actually \
         there, not the one that went away"
    );
}

/// A phone still on the previous frame format can never complete with this
/// one, so its opening frame is no reason to drop a live binding.
// @internal
#[test]
fn a_restarted_peer_on_the_previous_format_does_not_pull_a_session_back() {
    let (mut ahead, _gone, clock) = session_stranded_in_verifying();
    let mut restarted =
        MultiStageSession::new(three_chunk_card(0xCC)).with_monotonic(clock.clone());
    let init = restarted.get_display_qr().expect("advertises");
    // The same opening frame as the previous format wrote it: its old
    // prefix and no training header.
    let old_format_init = format!("INI2{}", &init.data[12..]);

    clock.advance(std::time::Duration::from_secs(6));
    for _ in 0..40 {
        ahead.process_scanned_qr(&old_format_init);
        let _ = ahead.get_display_qr();
    }

    assert!(
        matches!(ahead.get_state(), ProtocolState::Verifying),
        "an old-format INIT must not count toward the rehandshake, got {:?}",
        ahead.get_state()
    );
    assert_ne!(ahead.peer_session_id(), Some(restarted.session_id()));
}

/// Reading the old peer's frames trains the link but moves nothing forward.
/// If that counted as progress, a link that only trains would hide the
/// stall and the restarted peer could never pull the session back (design
/// D6).
// @internal
#[test]
fn frames_that_only_train_do_not_hide_a_stall_from_the_rehandshake() {
    let (mut ahead, gone, clock) = session_stranded_in_verifying();
    // An opening frame from the peer `ahead` is bound to: read, counted by
    // the trainer, and declined by a session already past Advertising.
    let stale_opening = vauchi_core::exchange::multistage::qr_codec::format_ini2_qr_with_relay(
        &gone.session_id(),
        &[3u8; 32],
        &[4u8; 32],
        "gone",
        None,
    );
    let mut restarted =
        MultiStageSession::new(three_chunk_card(0xCC)).with_monotonic(clock.clone());
    let init = restarted.get_display_qr().expect("advertises");

    clock.advance(std::time::Duration::from_secs(6));
    for _ in 0..40 {
        ahead.process_scanned_qr(&stale_opening);
        ahead.process_scanned_qr(&init.data);
        let _ = ahead.get_display_qr();
    }

    assert_eq!(
        ahead.peer_session_id(),
        Some(restarted.session_id()),
        "the session stayed bound to the peer that went away"
    );
}

/// After the reset the pair must actually complete — a reset that only
/// re-advertises without re-handshaking would trade one deadlock for another.
// @internal
#[test]
fn a_pair_recovers_and_completes_after_a_staggered_start() {
    // Many runs: which frames get shown is drawn at random, and a final
    // frame still bound to the old partner failed about half of them
    // before the tag stopped being kept from before Confirming.
    for run in 0..30 {
        let (mut ahead, _gone, clock) = session_stranded_in_verifying();
        let mut late = MultiStageSession::new(three_chunk_card(0xCC)).with_monotonic(clock.clone());
        clock.advance(std::time::Duration::from_secs(6));

        let mut finished = false;
        for _ in 0..4000 {
            clock.advance(std::time::Duration::from_millis(300));
            let aq = ahead.get_display_qr();
            let lq = late.get_display_qr();
            if let Some(lq) = &lq {
                ahead.process_scanned_qr(&lq.data);
            }
            if let Some(aq) = &aq {
                late.process_scanned_qr(&aq.data);
            }
            if matches!(ahead.get_state(), ProtocolState::Finalized)
                && matches!(late.get_state(), ProtocolState::Finalized)
            {
                finished = true;
                break;
            }
        }

        assert!(
            finished,
            "run {run}: a staggered start must recover and complete; ahead={:?} late={:?}",
            ahead.get_state(),
            late.get_state()
        );
    }
}

/// A DATA frame carries an empty ACK until its sender has received anything,
/// which is every frame at the start of an exchange. On device 87 such frames
/// were decoded and none reached the machine, while the 7 carrying a one-byte
/// ACK all did (2026-08-19 Hover run, `decrypt_fail=0` throughout — they never
/// arrived, rather than arriving broken).
// @internal
#[test]
fn a_data_frame_with_an_empty_ack_still_parses() {
    let session_id = [9u8; 16];
    let qr = vauchi_core::exchange::multistage::qr_codec::format_data_qr(
        &session_id,
        2,
        3,
        &[],
        b"short-final-chunk",
    );

    let parsed = parse_qr(&qr).expect("a DATA frame with no ACK yet must parse");
    let StageQr::Data {
        chunk_idx,
        ack_bitmap,
        ..
    } = parsed
    else {
        panic!("expected a DATA frame");
    };
    assert_eq!(chunk_idx, 2);
    assert!(ack_bitmap.is_empty(), "an empty ACK stays empty");
}

/// Both sides bound to a peer that is gone — the device case. Each one's
/// reset mints a new ephemeral, invalidating the key the other just derived,
/// so a reset that waits to be advertised at again can race forever: three
/// re-handshakes on device each ended with decrypt_fail still climbing
/// (2026-08-19). They must converge.
// @internal
#[test]
fn two_mutually_stranded_sessions_converge_instead_of_racing() {
    let (mut left, _gone_l, clock_l) = session_stranded_in_verifying();
    let (mut right, _gone_r, clock_r) = session_stranded_in_verifying();
    clock_l.advance(std::time::Duration::from_secs(6));
    clock_r.advance(std::time::Duration::from_secs(6));

    let mut finished = false;
    for _ in 0..4000 {
        clock_l.advance(std::time::Duration::from_millis(300));
        clock_r.advance(std::time::Duration::from_millis(300));
        let lq = left.get_display_qr();
        let rq = right.get_display_qr();
        if let Some(rq) = &rq {
            left.process_scanned_qr(&rq.data);
        }
        if let Some(lq) = &lq {
            right.process_scanned_qr(&lq.data);
        }
        if matches!(left.get_state(), ProtocolState::Finalized)
            && matches!(right.get_state(), ProtocolState::Finalized)
        {
            finished = true;
            break;
        }
    }

    assert!(
        finished,
        "two stranded sessions must re-handshake with each other rather than \
         resetting past one another; left={:?} right={:?}",
        left.get_state(),
        right.get_state()
    );
}

/// A peer that finishes first sends VRFY while we are still collecting its
/// chunks. That proves it has all of *ours*; it says nothing about whether we
/// have all of *its*. Fast-tracking to Verifying regardless meant the next
/// VRFY hit an incomplete reassembly and killed an exchange that was
/// progressing — the mechanism behind ADR-071 recovery converging only six
/// runs in ten (2026-08-19).
// @internal
#[test]
fn an_early_peer_final_frame_does_not_kill_an_incomplete_transfer() {
    let mut ours = MultiStageSession::new(three_chunk_card(0xA1));
    let mut peer = MultiStageSession::new(three_chunk_card(0xB2));
    let oi = ours.get_display_qr().expect("advertises");
    let pi = peer.get_display_qr().expect("advertises");
    ours.process_scanned_qr(&pi.data);
    peer.process_scanned_qr(&oi.data);
    assert!(
        matches!(ours.get_state(), ProtocolState::Transferring { .. }),
        "precondition: mid-transfer, got {:?}",
        ours.get_state()
    );

    // The peer reaches Verifying and repeats its final frame, as it would
    // while waiting for us.
    let final_frame = vauchi_core::exchange::multistage::qr_codec::format_final_qr(
        &peer.session_id(),
        &[7u8; 32],
        &[8u8; 32],
    );
    for _ in 0..5 {
        ours.process_scanned_qr(&final_frame);
    }

    assert!(
        !matches!(ours.get_state(), ProtocolState::Failed(_)),
        "an early final frame must not fail a transfer that can still complete, got {:?}",
        ours.get_state()
    );
}

/// Once the peer has told us it holds a chunk, we must stop showing that
/// chunk while others are outstanding. On device the peer displayed only
/// chunk 2 — the one already delivered — while both sides still needed 0 and
/// 1, and the exchange sat at `unacked=[1] missing=[0, 1]` indefinitely
/// (2026-08-19, `2026-08-18-hover-transfer-stalls-on-the-last-chunk`).
// @internal
#[test]
fn an_acked_chunk_is_not_shown_while_others_are_outstanding() {
    let mut ours = MultiStageSession::new(three_chunk_card(0xA1));
    let mut peer = MultiStageSession::new(three_chunk_card(0xB2));
    let oi = ours.get_display_qr().expect("advertises");
    let pi = peer.get_display_qr().expect("advertises");
    ours.process_scanned_qr(&pi.data);
    peer.process_scanned_qr(&oi.data);

    // The peer receives our chunk 2 and nothing else — the device state —
    // and reports it on one of its own DATA frames, the only kind whose ACK
    // counts (vauchi/private#676).
    let chunk_two = loop {
        let qr = ours.get_display_qr().expect("we show a frame");
        if let Ok(StageQr::Data { chunk_idx: 2, .. }) = parse_qr(&qr.data) {
            break qr.data;
        }
    };
    peer.process_scanned_qr(&chunk_two);
    let ack_frame = loop {
        let qr = peer.get_display_qr().expect("the peer shows a frame");
        if matches!(parse_qr(&qr.data), Ok(StageQr::Data { .. })) {
            break qr.data;
        }
    };
    ours.process_scanned_qr(&ack_frame);

    let mut shown = Vec::new();
    for _ in 0..60 {
        if let Some(qr) = ours.get_display_qr()
            && let Ok(StageQr::Data { chunk_idx, .. }) = parse_qr(&qr.data)
            && !shown.contains(&chunk_idx)
        {
            shown.push(chunk_idx);
        }
    }
    shown.sort_unstable();

    assert!(
        !shown.contains(&2),
        "chunk 2 is already delivered; showing it starves 0 and 1. shown={shown:?}"
    );
    assert_eq!(
        shown,
        vec![0, 1],
        "both outstanding chunks must get airtime"
    );
}

/// Cancelling wipes the session's keys, and a cancelled session is not one a
/// restarted peer can pull back: only a failure from a mismatch is
/// resettable (ADR-071), never one the user chose.
// @internal
#[test]
fn a_cancelled_session_holds_no_keys_and_ignores_a_restarted_peer() {
    let (mut ahead, _gone, clock) = session_stranded_in_verifying();
    assert!(ahead.get_transport_key().is_some(), "precondition: keyed");

    ahead.cancel();

    assert!(ahead.get_transport_key().is_none());
    let mut restarted =
        MultiStageSession::new(three_chunk_card(0xCC)).with_monotonic(clock.clone());
    let init = restarted.get_display_qr().expect("advertises");
    clock.advance(std::time::Duration::from_secs(6));
    for _ in 0..40 {
        ahead.process_scanned_qr(&init.data);
    }
    assert!(
        matches!(ahead.get_state(), ProtocolState::Failed(ref why) if why == "cancelled"),
        "{:?}",
        ahead.get_state()
    );
}
