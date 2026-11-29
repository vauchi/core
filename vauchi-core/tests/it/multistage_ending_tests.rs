// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The ending after Finalized: a saved phone shows DONE, a saved phone that
//! read its peer's DONE shows BOTH for a short linger, and a phone that
//! reads BOTH stops at once. The 60 s grace stays the ceiling (design D6).
//! A phone is saved only once its app says so (vauchi/private#1217).

use std::sync::Arc;
use std::time::Duration;

use vauchi_core::exchange::multistage::confirmation::{
    self, Ending, Holding, Side, TagKind, TagLabel,
};
use vauchi_core::exchange::multistage::qr_codec::{
    self, StageQr, format_both_qr, format_done_qr, parse_qr,
};
use vauchi_core::exchange::multistage::session::{BOTH_LINGER, MultiStageSession};
use vauchi_core::exchange::multistage::types::ProtocolState;
use vauchi_core::monotonic::FakeMonotonicClock;
use vauchi_core::{ContactCard, Identity};

const TICK: Duration = Duration::from_millis(100);

struct Pair {
    alice: MultiStageSession,
    bob: MultiStageSession,
    clock: Arc<FakeMonotonicClock>,
}

fn pair() -> Pair {
    let clock = Arc::new(FakeMonotonicClock::new());
    let alice = Identity::create("Alice (iPhone)", 0);
    let bob = Identity::create("Bob (Pixel)", 0);
    Pair {
        alice: MultiStageSession::for_identity(&alice, &ContactCard::new("Alice (iPhone)"), None)
            .with_monotonic(clock.clone()),
        bob: MultiStageSession::for_identity(&bob, &ContactCard::new("Bob (Pixel)"), None)
            .with_monotonic(clock.clone()),
        clock,
    }
}

/// What a camera hands its session for a frame, if anything.
type Reader = fn(&str) -> Option<String>;

fn reads_everything(frame: &str) -> Option<String> {
    Some(frame.to_owned())
}

/// Reads the reveal key a confirm or DONE carries but never its tag, so the
/// reader can check its peer and confirm yet never finalize.
fn reads_no_ending(frame: &str) -> Option<String> {
    const REVEAL_END: usize = 4 + 8 + 24 + 48;
    match frame.get(..4) {
        Some("CNF5" | "DON5") => frame.get(4..REVEAL_END).map(|rest| format!("RVL4{rest}")),
        Some("BTH5") => None,
        _ => Some(frame.to_owned()),
    }
}

/// The app's answer for a peer met for the first time: it holds nothing,
/// said as soon as the session asks (vauchi/private#1285).
fn holds_nothing_once_asked(session: &mut MultiStageSession) {
    if session.peer_awaiting_statement().is_some() {
        session.state_holding(Holding::Nothing);
    }
}

/// Each tick both phones show a frame and each reads the other's through
/// its reader, until `done` holds or the ticks run out.
fn run(p: &mut Pair, alice_reads: Reader, bob_reads: Reader, done: impl Fn(&Pair) -> bool) {
    for _ in 0..2000 {
        holds_nothing_once_asked(&mut p.alice);
        holds_nothing_once_asked(&mut p.bob);
        let aq = p.alice.get_display_qr();
        let bq = p.bob.get_display_qr();
        if let Some(seen) = aq.and_then(|q| bob_reads(&q.data)) {
            p.bob.process_scanned_qr(&seen);
        }
        if let Some(seen) = bq.and_then(|q| alice_reads(&q.data)) {
            p.alice.process_scanned_qr(&seen);
        }
        p.clock.advance(TICK);
        if done(p) {
            return;
        }
    }
    panic!("the exchange never reached the staged point");
}

/// Alice has finalized but her app has not saved yet; Bob has never read
/// any of her ending frames.
fn alice_finalized_bob_not() -> Pair {
    let mut p = pair();
    run(&mut p, reads_everything, reads_no_ending, |p| {
        p.alice.get_state() == ProtocolState::Finalized
    });
    assert_ne!(p.bob.get_state(), ProtocolState::Finalized);
    p
}

/// Alice has saved; Bob has never read any of her ending frames, so he has
/// not.
fn alice_saved_bob_not() -> Pair {
    let mut p = alice_finalized_bob_not();
    p.alice.mark_saved();
    p
}

/// Both have saved, and neither has read the other's DONE yet: neither
/// showed one before both finalized.
fn both_saved() -> Pair {
    let mut p = pair();
    run(&mut p, reads_everything, reads_everything, |p| {
        p.alice.get_state() == ProtocolState::Finalized
            && p.bob.get_state() == ProtocolState::Finalized
    });
    p.alice.mark_saved();
    p.bob.mark_saved();
    p
}

fn next_frame(session: &mut MultiStageSession) -> String {
    session
        .get_display_qr()
        .expect("a saved session still shows a frame")
        .data
}

/// The next frame that is not a DATA frame a saved phone interleaves for a
/// peer still missing chunks.
fn next_ending_frame(session: &mut MultiStageSession) -> String {
    for _ in 0..50 {
        let frame = next_frame(session);
        if !frame.starts_with("DAT5") {
            return frame;
        }
    }
    panic!("only DATA frames");
}

// @internal
#[test]
fn a_done_frame_carries_the_final_frame_under_its_own_prefix() {
    let sid = [7u8; 16];
    let reveal_key = [9u8; 32];
    let tag = [3u8; 32];
    let frame = format_done_qr(&sid, &reveal_key, &tag);

    assert!(frame.starts_with("DON5"));
    assert_eq!(
        frame.len(),
        qr_codec::format_final_qr(&sid, &reveal_key, &tag).len()
    );
    assert_eq!(
        parse_qr(&frame).expect("a done frame parses"),
        StageQr::Done {
            session_id: sid,
            reveal_key,
            tag,
        }
    );
}

// @internal
#[test]
fn a_both_frame_carries_the_done_tag_under_its_own_prefix() {
    let sid = [5u8; 16];
    let reveal_key = [9u8; 32];
    let tag = [3u8; 32];
    let frame = format_both_qr(&sid, &reveal_key, &tag);

    assert!(frame.starts_with("BTH5"));
    assert_eq!(frame.len(), format_done_qr(&sid, &reveal_key, &tag).len());
    assert_eq!(
        parse_qr(&frame).expect("a both frame parses"),
        StageQr::Both {
            session_id: sid,
            reveal_key,
            tag
        }
    );
}

// @internal
#[test]
fn a_saved_session_shows_done_in_place_of_the_final_frame() {
    let mut p = alice_saved_bob_not();
    for _ in 0..20 {
        let frame = next_ending_frame(&mut p.alice);
        assert!(
            frame.starts_with("DON5"),
            "saved Alice showed {}",
            &frame[..4]
        );
    }
}

// @internal
#[test]
fn a_peer_that_has_not_saved_saves_on_reading_done() {
    let mut p = alice_saved_bob_not();
    let done = next_ending_frame(&mut p.alice);

    p.bob.process_scanned_qr(&done);

    assert_eq!(p.bob.get_state(), ProtocolState::Finalized);
}

// @internal
#[test]
fn a_saved_session_that_reads_the_peers_done_shows_both() {
    let mut p = both_saved();
    let alice_done = next_ending_frame(&mut p.alice);

    p.bob.process_scanned_qr(&alice_done);

    let frame = next_ending_frame(&mut p.bob);
    assert!(frame.starts_with("BTH5"), "Bob showed {}", &frame[..4]);
}

// @internal
#[test]
fn a_session_that_reads_both_stops_at_once() {
    let mut p = both_saved();
    let alice_done = next_ending_frame(&mut p.alice);
    p.bob.process_scanned_qr(&alice_done);
    let bob_both = next_ending_frame(&mut p.bob);

    p.alice.process_scanned_qr(&bob_both);

    assert_eq!(p.alice.get_display_qr().map(|q| q.data), None);
}

/// The phone that reads BOTH stops before it may ever read a DONE, so BOTH
/// itself must prove the peer saved: a restored contact adopts its new key
/// on it (vauchi/private#1217).
// @internal
#[test]
fn a_saved_session_that_reads_its_peers_both_knows_the_peer_saved() {
    let mut p = both_saved();
    let alice_done = next_ending_frame(&mut p.alice);
    p.bob.process_scanned_qr(&alice_done);
    let bob_both = next_ending_frame(&mut p.bob);
    assert!(!p.alice.peer_saved(), "precondition: Alice read no DONE");

    p.alice.process_scanned_qr(&bob_both);

    assert!(p.alice.peer_saved());
}

// @internal
#[test]
fn a_both_whose_tag_does_not_verify_neither_stops_nor_counts() {
    let mut p = both_saved();
    let alice_done = next_ending_frame(&mut p.alice);
    p.bob.process_scanned_qr(&alice_done);
    let Ok(StageQr::Both {
        session_id,
        reveal_key,
        ..
    }) = parse_qr(&next_ending_frame(&mut p.bob))
    else {
        panic!("Bob shows BOTH");
    };

    p.alice
        .process_scanned_qr(&format_both_qr(&session_id, &reveal_key, &[0x42; 32]));

    assert!(!p.alice.peer_saved());
    assert!(!p.alice.peer_confirmed());
    assert!(p.alice.get_display_qr().is_some(), "Alice keeps showing");
}

// @internal
#[test]
fn the_session_showing_both_stops_after_the_linger_and_not_before() {
    let mut p = both_saved();
    let alice_done = next_ending_frame(&mut p.alice);
    p.bob.process_scanned_qr(&alice_done);
    next_ending_frame(&mut p.bob);

    p.clock.advance(BOTH_LINGER - TICK);
    assert!(
        p.bob.get_display_qr().is_some(),
        "Bob stopped before the linger ran out"
    );

    p.clock.advance(TICK);
    assert_eq!(p.bob.get_display_qr().map(|q| q.data), None);
}

// @internal
#[test]
fn a_waiting_saved_peer_can_retry_reading_the_receipt_after_the_short_linger() {
    let mut p = both_saved();
    let waiting_done = next_ending_frame(&mut p.alice);
    p.bob.process_scanned_qr(&waiting_done);
    let receipt = parse_qr(&next_ending_frame(&mut p.bob)).unwrap();
    assert!(matches!(receipt, StageQr::Both { .. }));

    for _ in 0..40 {
        p.clock.advance(TICK);
        p.bob.process_scanned_qr(&waiting_done);
        assert_eq!(
            p.bob.get_display_qr().map(|q| parse_qr(&q.data).unwrap()),
            Some(receipt.clone()),
            "the peer is still advertising its save without having read ours"
        );
    }
    assert!(!p.alice.peer_saved(), "all receipt frames were dropped");

    let delivered = next_ending_frame(&mut p.bob);
    p.alice.process_scanned_qr(&delivered);
    assert!(p.alice.peer_saved());
    assert_eq!(p.alice.get_display_qr().map(|q| q.data), None);

    p.clock.advance(BOTH_LINGER);
    assert_eq!(p.bob.get_display_qr().map(|q| q.data), None);
}

// @internal
#[test]
fn invalid_or_foreign_done_does_not_extend_the_receipt_window() {
    for foreign_session in [false, true] {
        let mut p = both_saved();
        let waiting_done = next_ending_frame(&mut p.alice);
        p.bob.process_scanned_qr(&waiting_done);
        next_ending_frame(&mut p.bob);
        let StageQr::Done {
            mut session_id,
            reveal_key,
            mut tag,
        } = parse_qr(&waiting_done).unwrap()
        else {
            panic!("the waiting peer advertises its saved contact");
        };
        if foreign_session {
            session_id[0] ^= 1;
        } else {
            tag[0] ^= 1;
        }
        let invalid = format_done_qr(&session_id, &reveal_key, &tag);
        p.clock.advance(BOTH_LINGER - TICK);
        p.bob.process_scanned_qr(&invalid);
        p.clock.advance(TICK);

        assert_eq!(p.bob.get_display_qr().map(|q| q.data), None);
    }
}

// @internal
#[test]
fn replayed_done_cannot_extend_receipts_past_the_finalized_ceiling() {
    let mut p = both_saved();
    let waiting_done = next_ending_frame(&mut p.alice);
    p.bob.process_scanned_qr(&waiting_done);
    next_ending_frame(&mut p.bob);
    for _ in 0..610 {
        p.clock.advance(TICK);
        p.bob.process_scanned_qr(&waiting_done);
    }

    assert_eq!(p.bob.get_display_qr().map(|q| q.data), None);
}

// @internal
#[test]
fn a_late_done_does_not_revive_an_expired_receipt_window() {
    let mut p = both_saved();
    let waiting_done = next_ending_frame(&mut p.alice);
    p.bob.process_scanned_qr(&waiting_done);
    next_ending_frame(&mut p.bob);
    p.clock.advance(BOTH_LINGER);
    assert_eq!(p.bob.get_display_qr().map(|q| q.data), None);

    p.bob.process_scanned_qr(&waiting_done);

    assert_eq!(p.bob.get_display_qr().map(|q| q.data), None);
}

// @internal
#[test]
fn a_changed_authenticated_statement_cannot_revive_an_expired_receipt_window() {
    for poll_before_receiving in [false, true] {
        let mut p = pair();
        let StageQr::Init {
            session_id: alice_id,
            ephemeral: alice_ephemeral,
            commitment_hash: alice_commitment,
            ..
        } = parse_qr(&next_frame(&mut p.alice)).unwrap()
        else {
            panic!("Alice starts with her opening");
        };
        let StageQr::Init {
            session_id: bob_id,
            ephemeral: bob_ephemeral,
            commitment_hash: bob_commitment,
            ..
        } = parse_qr(&next_frame(&mut p.bob)).unwrap()
        else {
            panic!("Bob starts with his opening");
        };
        run(&mut p, reads_everything, reads_everything, |p| {
            p.alice.get_state() == ProtocolState::Finalized
                && p.bob.get_state() == ProtocolState::Finalized
        });
        assert!(p.alice.mark_saved());
        assert!(p.bob.mark_saved());
        let done = next_ending_frame(&mut p.alice);
        p.bob.process_scanned_qr(&done);
        next_ending_frame(&mut p.bob);
        p.clock.advance(BOTH_LINGER + TICK);
        if poll_before_receiving {
            assert_eq!(p.bob.get_display_qr().map(|q| q.data), None);
        }

        let alice_payload = p.bob.get_received_data().unwrap();
        let bob_payload = p.alice.get_received_data().unwrap();
        let sender = Side {
            session_id: &alice_id,
            ephemeral: &alice_ephemeral,
            commitment_hash: &alice_commitment,
            payload: &alice_payload,
        };
        let receiver = Side {
            session_id: &bob_id,
            ephemeral: &bob_ephemeral,
            commitment_hash: &bob_commitment,
            payload: &bob_payload,
        };
        let key = p.alice.get_transport_key().unwrap();
        let label = TagLabel::Done(Ending::Saved(Holding::Peer));
        let tag = confirmation::tag(&key, label, &sender, &receiver);
        assert_eq!(
            confirmation::read(&key, TagKind::Done, &tag, &sender, &receiver),
            Some(label)
        );
        let StageQr::Done { reveal_key, .. } = parse_qr(&done).unwrap() else {
            panic!("the saved peer shows DONE");
        };
        p.bob
            .process_scanned_qr(&format_done_qr(&alice_id, &reveal_key, &tag));

        assert_eq!(p.bob.get_display_qr().map(|q| q.data), None);
    }
}

// @internal
#[test]
fn without_done_a_saved_session_keeps_showing_until_the_grace_ends() {
    let mut p = alice_saved_bob_not();

    p.clock.advance(Duration::from_secs(59));
    assert!(p.alice.get_display_qr().is_some());

    p.clock.advance(Duration::from_secs(2));
    assert_eq!(p.alice.get_display_qr().map(|q| q.data), None);
}

// @internal
#[test]
fn both_read_before_saving_does_not_stop_the_session() {
    let mut p = alice_saved_bob_not();
    let bob_sid = parse_qr(&next_frame(&mut p.bob))
        .expect("bob's frame parses")
        .session_id()
        .to_owned();
    let bob_state = p.bob.get_state();

    p.bob
        .process_scanned_qr(&format_both_qr(&bob_sid, &[1u8; 32], &[2u8; 32]));
    let alice_sid = parse_qr(&next_ending_frame(&mut p.alice))
        .expect("alice's frame parses")
        .session_id()
        .to_owned();
    p.bob
        .process_scanned_qr(&format_both_qr(&alice_sid, &[1u8; 32], &[2u8; 32]));

    assert_eq!(p.bob.get_state(), bob_state);
    assert!(p.bob.get_display_qr().is_some());
}

// @internal
#[test]
fn done_and_both_from_another_session_change_nothing() {
    let mut p = both_saved();
    let stranger = [0xEEu8; 16];

    p.alice
        .process_scanned_qr(&format_done_qr(&stranger, &[1u8; 32], &[2u8; 32]));
    p.alice
        .process_scanned_qr(&format_both_qr(&stranger, &[1u8; 32], &[2u8; 32]));

    let frame = next_ending_frame(&mut p.alice);
    assert!(
        frame.starts_with("DON5"),
        "a stranger's DONE moved Alice to {}",
        &frame[..4]
    );
}

// @internal
#[test]
fn a_saved_session_is_confirmed_once_it_reads_done_or_both() {
    let mut p = alice_saved_bob_not();
    assert!(
        !p.alice.peer_confirmed(),
        "saved, but nothing from Bob says he has"
    );

    let alice_done = next_ending_frame(&mut p.alice);
    p.bob.process_scanned_qr(&alice_done);
    assert_eq!(p.bob.get_state(), ProtocolState::Finalized);
    assert!(p.bob.peer_confirmed(), "Bob read Alice's DONE");
    p.bob.mark_saved();

    let bob_both = next_ending_frame(&mut p.bob);
    p.alice.process_scanned_qr(&bob_both);
    assert!(p.alice.peer_confirmed(), "Alice read Bob's BOTH");
}

// @internal
#[test]
fn a_finalized_session_shows_its_confirm_until_its_app_saved() {
    let mut p = alice_finalized_bob_not();

    for _ in 0..20 {
        let frame = next_ending_frame(&mut p.alice);
        assert!(
            frame.starts_with("CNF5"),
            "unsaved Alice showed {}",
            &frame[..4]
        );
    }
    p.alice.mark_saved();
    assert!(next_ending_frame(&mut p.alice).starts_with("DON5"));
}

// @internal
#[test]
fn a_session_whose_app_could_not_save_fails_and_shows_fail_never_done() {
    let mut p = alice_finalized_bob_not();

    p.alice.save_failed();

    assert!(
        matches!(p.alice.get_state(), ProtocolState::Failed(_)),
        "{:?}",
        p.alice.get_state()
    );
    let frame = p.alice.get_display_qr().expect("FAIL is shown").data;
    assert!(frame.starts_with("FAI3"), "showed {}", &frame[..4]);
    p.alice.mark_saved();
    assert!(
        p.alice
            .get_display_qr()
            .is_some_and(|q| q.data.starts_with("FAI3"))
    );
}

// @internal
#[test]
fn a_finalized_session_that_has_not_saved_neither_shows_nor_obeys_both() {
    let mut p = both_saved_but_bob();
    let alice_done = next_ending_frame(&mut p.alice);
    p.bob.process_scanned_qr(&alice_done);
    let Ok(StageQr::Done {
        session_id,
        reveal_key,
        tag,
    }) = parse_qr(&alice_done)
    else {
        panic!("saved Alice shows an authenticated DONE");
    };

    p.bob
        .process_scanned_qr(&format_both_qr(&session_id, &reveal_key, &tag));

    let frame = next_ending_frame(&mut p.bob);
    assert!(
        frame.starts_with("CNF5"),
        "unsaved Bob showed {}",
        &frame[..4]
    );

    p.bob.mark_saved();
    assert!(
        p.bob
            .get_display_qr()
            .is_some_and(|q| q.data.starts_with("BTH5")),
        "the authenticated BOTH received before saving must not stop Bob after saving"
    );
}

/// Both finalized; only Alice's app has saved.
fn both_saved_but_bob() -> Pair {
    let mut p = pair();
    run(&mut p, reads_everything, reads_everything, |p| {
        p.alice.get_state() == ProtocolState::Finalized
            && p.bob.get_state() == ProtocolState::Finalized
    });
    p.alice.mark_saved();
    p
}
