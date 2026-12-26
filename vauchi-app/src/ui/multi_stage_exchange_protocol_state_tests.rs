// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Per-`ProtocolState` rendering tests for `multi_stage_exchange.rs`.
//! Split out of `multi_stage_exchange_tests.rs` (tidy, M3 S5-10) to
//! keep that file under the 1200-line test hard limit.

use super::*;

// @internal
#[test]
fn idle_emits_show_this_label_with_peer_scanner() {
    let engine = MultiStageExchangeEngine::new_glance();
    let screen = engine.current_screen();
    assert_eq!(screen.screen_id, SCREEN_ID);
    // Idle without a QR payload yet — no own_qr component.
    assert!(
        !screen
            .components
            .iter()
            .any(|c| matches!(c, Component::QrCode { id, .. } if id == COMPONENT_ID_OWN_QR)),
    );
    // Peer scanner is always present in Active rendering (now inside
    // the preview Row, alongside the action buttons).
    assert!(
        find_peer_scan(&screen).is_some(),
        "Idle must compose camera scanner"
    );
    // The active screen no longer emits a StatusIndicator — the own-QR
    // label carries the status. In Idle that caption is "Show this".
    assert_eq!(
        own_qr_label(&ProtocolState::Idle, Locale::ENGLISH),
        "Show this"
    );
    // Back in the title row ends the exchange, so no Cancel button (#534).
    assert_eq!(action_ids(&screen), vec![SWITCH_CAMERA_ACTION_ID]);
}

// @internal
#[test]
fn advertising_renders_active_with_qr_when_payload_present() {
    let engine = engine_with_qr(ProtocolState::Advertising, "vauchi://INIT/abc");
    let screen = engine.current_screen();
    let has_own_qr = screen.components.iter().any(|c| {
        matches!(
            c,
            Component::QrCode { id, mode: QrMode::Display, data, .. }
                if id == COMPONENT_ID_OWN_QR && data == "vauchi://INIT/abc",
        )
    });
    assert!(has_own_qr, "Advertising with payload must render own QR");
}

// The own-QR ships its payload in the opaque `frames` carrier (ADR-044
// Amendment 2a C2a) so animated QR is render data, not a frontend
// behavior. The engine holds one live frame at a time, so `frames` is
// that single frame; `data` stays populated for the pre-migration path.
// @internal
#[test]
fn active_own_qr_ships_current_frame_in_frames_carrier() {
    let engine = engine_with_qr(ProtocolState::Advertising, "vauchi://INIT/abc");
    let screen = engine.current_screen();
    let own_qr_frames = screen.components.iter().find_map(|c| match c {
        Component::QrCode { id, frames, .. } if id == COMPONENT_ID_OWN_QR => Some(frames.clone()),
        _ => None,
    });
    assert_eq!(
        own_qr_frames,
        Some(vec!["vauchi://INIT/abc".to_string()]),
        "own-QR must carry the current payload as a single opaque frame"
    );
}

// @internal
#[test]
fn discovered_state_narrates_starting_exchange() {
    assert_eq!(
        own_qr_label(&ProtocolState::Discovered, Locale::ENGLISH),
        "Connecting…"
    );
}

// @internal
#[test]
fn transferring_state_names_both_directions() {
    assert_eq!(
        own_qr_label(
            &ProtocolState::Transferring {
                chunks_sent: 3,
                chunks_total: 7,
                chunks_received: 5,
                peer_chunks_total: 9,
            },
            Locale::ENGLISH
        ),
        "Sending 3/7 · Receiving 5/9",
    );
}

/// Until the peer's first chunk arrives its size is unknown, and a
/// "Receiving 0/0" would read as a stalled transfer rather than one that has
/// not been told how much to expect.
// @internal
#[test]
fn transferring_names_one_direction_until_the_peer_size_is_known() {
    assert_eq!(
        own_qr_label(
            &ProtocolState::Transferring {
                chunks_sent: 1,
                chunks_total: 4,
                chunks_received: 0,
                peer_chunks_total: 0,
            },
            Locale::ENGLISH
        ),
        "Transferring 1/4",
    );
}

// @internal
#[test]
fn transferring_with_zero_totals_omits_progress_detail() {
    assert_eq!(
        own_qr_label(
            &ProtocolState::Transferring {
                chunks_sent: 0,
                chunks_total: 0,
                chunks_received: 0,
                peer_chunks_total: 0,
            },
            Locale::ENGLISH
        ),
        "Transferring…",
        "all-zero totals must omit the progress fraction",
    );
}

// @internal
#[test]
fn verifying_state_narrates_verifying() {
    assert_eq!(
        own_qr_label(&ProtocolState::Verifying, Locale::ENGLISH),
        "Verifying…"
    );
}

// @internal
#[test]
fn confirming_state_narrates_confirming() {
    assert_eq!(
        own_qr_label(&ProtocolState::Confirming, Locale::ENGLISH),
        "Confirming…"
    );
}

// @internal
#[test]
fn complete_before_session_ended_keeps_active_chrome() {
    let engine = engine_with_state(ProtocolState::Complete);
    // The active own-QR caption reads "Almost done" while Complete
    // before the session ends.
    assert_eq!(
        own_qr_label(&ProtocolState::Complete, Locale::ENGLISH),
        "Almost done"
    );
    // Still active — switch_camera only; Back ends the exchange.
    assert_eq!(
        action_ids(&engine.current_screen()),
        vec![SWITCH_CAMERA_ACTION_ID],
    );
}

// @internal
#[test]
fn finalized_after_session_ended_renders_success() {
    let mut engine = engine_with_state(ProtocolState::Finalized);
    engine.set_finalized("Alice".into());
    engine.set_session_ended();
    let screen = engine.current_screen();
    let has_success = screen.components.iter().any(|c| {
        matches!(
            c,
            Component::StatusIndicator { title, status: Status::Success, .. }
                if title == "Exchange Complete",
        )
    });
    assert!(
        has_success,
        "session_ended Finalized must show success indicator"
    );
    let has_name = screen.components.iter().any(|c| {
        matches!(
            c,
            Component::Text { content, .. } if content == "Exchanged with Alice",
        )
    });
    assert!(has_name, "success screen must include peer name");
    assert_eq!(action_ids(&screen), vec![DONE_ACTION_ID]);
}

// @internal
#[test]
fn finalized_before_session_ended_shows_success_with_qr_broadcast() {
    // The contact is persisted at Finalized; the FINALIZED_GRACE
    // broadcast that follows exists only for the peer (two-generals
    // last-ack: a still-Complete peer needs our RDYY). The user must
    // see Success immediately — with the own-QR still broadcasting
    // and the status asking them to keep facing — instead of parking
    // on "Almost done" for the whole grace window
    // (2026-07-01-hover-exchange-completion-latency).
    //
    // The grace screen keeps the exchange layout, camera included, so the
    // code stays where the peer last read it and DONE / BOTH can be read
    // (design D6, owner 2026-10-04). Only the status changes.
    let mut engine = engine_with_qr(ProtocolState::Finalized, "GRACE-QR");
    engine.set_finalized("Alice".into());
    let screen = engine.current_screen();

    assert_eq!(
        status_text(&screen),
        Some("Saved on this phone · Exchanged with Alice"),
        "Finalized before session end must already show success"
    );
    let status_a11y = side_column(&screen).iter().find_map(|c| match c {
        Component::Text { id, a11y, .. } if id == EXCHANGE_STATUS_ID => a11y.clone(),
        _ => None,
    });
    assert_eq!(
        status_a11y.and_then(|a| a.hint),
        Some("Keep screens facing each other until the other phone finishes".to_string()),
        "the hold-position ask stays with the status"
    );

    // The peer's camera must always see the QR: FIRST component on a
    // fixed (non-scrolling) layout — same pinned-QR contract as the
    // active screen. Appending it below a scrollable success summary
    // would push it below the fold exactly when the peer needs it.
    // No caption either: a caption line above it shrank the code to
    // ~284 pt on an iPhone SE, below what a Pixel 3a read at 11 cm, so
    // the peer never finished (issue #315, exchange journal HE-0 vs
    // HE-G: 0/3 vs 3/3).
    let broadcast_qr = match screen.components.first() {
        Some(Component::QrCode {
            data,
            mode: QrMode::Display,
            label,
            ..
        }) => Some((data.clone(), label.clone())),
        _ => None,
    };
    assert_eq!(
        broadcast_qr,
        Some(("GRACE-QR".to_string(), None)),
        "the own-QR must keep broadcasting FIRST on the grace screen"
    );
    assert_eq!(
        screen.layout,
        ScreenLayout::Fixed,
        "the grace screen must not scroll — the QR must stay visible"
    );

    let preview = screen.components.iter().find_map(|c| match c {
        Component::Row { id, items } if id == EXCHANGE_PREVIEW_ROW_ID => items.first(),
        _ => None,
    });
    assert!(
        matches!(
            preview,
            Some(Component::QrCode { id, mode: QrMode::Scan, .. }) if id == COMPONENT_ID_PEER_SCAN
        ),
        "the camera stays on so DONE and BOTH can be read, got {preview:?}"
    );
    assert_eq!(action_ids(&screen), vec![DONE_ACTION_ID]);
}

// @internal
#[test]
fn grace_screen_defers_rich_summary_until_session_ends() {
    // The production path attaches the rich success summary at the
    // same Finalized event. During the grace the QR must win the
    // viewport (Fixed layout cannot scroll) — the summary renders
    // once session_ended drops the strip.
    let mut engine = engine_with_qr(ProtocolState::Finalized, "GRACE-QR");
    engine.set_finalized("Bob".into());
    engine.set_success_summary(crate::ui::exchange::success::ExchangeSuccessSummary {
        peer_name: "Bob".into(),
        received_fields: vec![("email".into(), "Email".into(), "bob@example.com".into())],
        my_visible_fields: vec!["Phone".into()],
        group_names: Vec::new(),
        is_reconnection: false,
        already_held_unchanged: false,
        already_held_use_hover: false,
    });

    let grace = engine.current_screen();
    assert!(
        matches!(
            grace.components.first(),
            Some(Component::QrCode {
                mode: QrMode::Display,
                ..
            })
        ),
        "with a summary attached the QR must still be the first component"
    );
    assert!(
        !grace
            .components
            .iter()
            .any(|c| matches!(c, Component::FieldList { .. })),
        "the rich summary is deferred while the broadcast runs"
    );

    engine.set_session_ended();
    let ended = engine.current_screen();
    assert!(
        ended.components.iter().any(|c| matches!(
            c,
            Component::FieldList { id, .. } if id == "received_fields"
        )),
        "once the grace ends the rich summary renders"
    );
}

// @internal
#[test]
fn finalized_after_session_ended_drops_qr_broadcast() {
    // session_ended (grace expiry) is the stop condition: the QR
    // strip disappears from the success screen.
    let mut engine = engine_with_qr(ProtocolState::Finalized, "GRACE-QR");
    engine.set_finalized("Alice".into());
    engine.set_session_ended();
    let screen = engine.current_screen();
    assert!(
        !screen
            .components
            .iter()
            .any(|c| matches!(c, Component::QrCode { .. })),
        "after the grace expires the success screen carries no QR"
    );
}

// @internal
#[test]
fn finalized_with_session_ended_but_no_name_falls_back() {
    let mut engine = engine_with_state(ProtocolState::Finalized);
    engine.set_session_ended();
    let screen = engine.current_screen();
    let has_fallback = screen.components.iter().any(|c| {
        matches!(
            c,
            Component::Text { content, .. } if content == "Exchange complete.",
        )
    });
    assert!(
        has_fallback,
        "missing peer name must fall back to generic copy"
    );
}

// @internal
#[test]
fn failed_state_renders_retry_and_cancel() {
    let engine = engine_with_state(ProtocolState::Failed("timeout".into()));
    let screen = engine.current_screen();
    match first_status_indicator(&screen).unwrap() {
        Component::StatusIndicator {
            title,
            detail,
            status,
            ..
        } => {
            assert_eq!(title, "Exchange Failed");
            assert_eq!(detail.as_deref(), Some("timeout"));
            assert_eq!(*status, Status::Failed);
        }
        _ => unreachable!(),
    }
    assert_eq!(action_ids(&screen), vec![RETRY_ACTION_ID, CANCEL_ACTION_ID]);
}

// Direct full-mapping coverage of the own-QR caption helper (CC-03:
// exact-value asserts on every arm). The active screen folds this
// string into the own-QR `label`; per-state tests above pin the
// engine-side wiring, this pins the pure mapping including the
// non-exhaustive fallback.
// @internal
#[test]
fn own_qr_label_maps_every_protocol_state() {
    assert_eq!(
        own_qr_label(&ProtocolState::Idle, Locale::ENGLISH),
        "Show this"
    );
    assert_eq!(
        own_qr_label(&ProtocolState::Advertising, Locale::ENGLISH),
        "Show this"
    );
    assert_eq!(
        own_qr_label(&ProtocolState::Discovered, Locale::ENGLISH),
        "Connecting…"
    );
    assert_eq!(
        own_qr_label(
            &ProtocolState::Transferring {
                chunks_sent: 2,
                chunks_total: 5,
                chunks_received: 1,
                peer_chunks_total: 5,
            },
            Locale::ENGLISH
        ),
        "Sending 2/5 · Receiving 1/5",
    );
    assert_eq!(
        own_qr_label(
            &ProtocolState::Transferring {
                chunks_sent: 0,
                chunks_total: 0,
                chunks_received: 0,
                peer_chunks_total: 0,
            },
            Locale::ENGLISH
        ),
        "Transferring…",
    );
    assert_eq!(
        own_qr_label(&ProtocolState::Verifying, Locale::ENGLISH),
        "Verifying…"
    );
    assert_eq!(
        own_qr_label(&ProtocolState::Confirming, Locale::ENGLISH),
        "Confirming…"
    );
    assert_eq!(
        own_qr_label(&ProtocolState::Complete, Locale::ENGLISH),
        "Almost done"
    );
    assert_eq!(
        own_qr_label(&ProtocolState::RetryReady, Locale::ENGLISH),
        "Almost done"
    );
    assert_eq!(
        own_qr_label(&ProtocolState::Finalized, Locale::ENGLISH),
        "Almost done"
    );
    assert_eq!(
        own_qr_label(&ProtocolState::Failed("boom".into()), Locale::ENGLISH),
        "Exchange failed",
    );
}

// "Saved" until the other phone's DONE or BOTH says it saved too
// (plan 5.3, owner 2026-10-05). The final screen keeps the answer, so a
// grace that ran out unconfirmed is not shown as a confirmed exchange.

fn texts(screen: &ScreenModel) -> Vec<String> {
    screen
        .components
        .iter()
        .filter_map(|c| match c {
            Component::Text { content, .. } => Some(content.clone()),
            _ => None,
        })
        .collect()
}

// @internal
#[test]
fn the_grace_status_says_confirmed_once_the_other_phone_has_saved() {
    let mut engine = engine_with_qr(ProtocolState::Finalized, "GRACE-QR");
    engine.set_finalized("Alice".into());

    engine.set_peer_confirmed(true);

    assert_eq!(
        status_text(&engine.current_screen()),
        Some("Confirmed on both phones · Exchanged with Alice")
    );
}

// @internal
#[test]
fn the_final_screen_says_confirmed_on_both_phones() {
    let mut engine = engine_with_state(ProtocolState::Finalized);
    engine.set_finalized("Alice".into());
    engine.set_peer_confirmed(true);
    engine.set_session_ended();

    let shown = texts(&engine.current_screen());
    assert!(
        shown.iter().any(|t| t == "Confirmed on both phones"),
        "{shown:?}"
    );
}

// @internal
#[test]
fn an_unconfirmed_final_screen_says_the_other_phone_may_not_have_finished() {
    let mut engine = engine_with_state(ProtocolState::Finalized);
    engine.set_finalized("Alice".into());
    engine.set_session_ended();

    let shown = texts(&engine.current_screen());
    assert!(
        shown.iter().any(|t| t
            == "Saved on this phone. The other phone may not have finished; check it shows you."),
        "{shown:?}"
    );
    assert!(
        !shown.iter().any(|t| t == "Confirmed on both phones"),
        "{shown:?}"
    );
}

// @internal
#[test]
fn the_rich_final_screen_carries_the_confirmation_under_its_status() {
    let mut engine = engine_with_state(ProtocolState::Finalized);
    engine.set_finalized("Bob".into());
    engine.set_success_summary(crate::ui::exchange::success::ExchangeSuccessSummary {
        peer_name: "Bob".into(),
        received_fields: vec![("email".into(), "Email".into(), "bob@example.com".into())],
        my_visible_fields: vec!["Phone".into()],
        group_names: Vec::new(),
        is_reconnection: false,
        already_held_unchanged: false,
        already_held_use_hover: false,
    });
    engine.set_peer_confirmed(true);
    engine.set_session_ended();

    let screen = engine.current_screen();
    assert!(
        matches!(
            screen.components.first(),
            Some(Component::StatusIndicator { .. })
        ),
        "the success status stays first"
    );
    assert!(
        matches!(
            screen.components.get(1),
            Some(Component::Text { content, .. }) if content == "Confirmed on both phones"
        ),
        "the confirmation sits right under the status, got {:?}",
        screen.components.get(1)
    );
}
