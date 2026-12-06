// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A contact Link exchange started in the normal mode ends at the auth
//! mode's next change, as leaving its screen ends it (ADR-080,
//! vauchi/private#1536). The exchange keeps the card it started with, so
//! a duress unlock must not leave it running for the mask to sign.
//!
//! The unlock comes the way a shell's lock screen calls it, on `Vauchi`
//! directly, and the engine's next step is a heartbeat. The control is the
//! person leaving the screen at the same moment.

#![cfg(all(feature = "network-http", feature = "storage"))]

use vauchi_app::ui::{
    AppEngine, AppScreen, LINK_RESPONDER_ACTION_CONFIRM_CODE, LINK_RESPONDER_CODE_INPUT_ID,
    UserAction, WorkflowEngine,
};
use vauchi_core::api::AuthMode;
use vauchi_core::exchange::link_mode::{initiator_generate, parse_exchange_deep_link};

use crate::common::duress_phone::{DURESS_PIN, phone_at};
use crate::common::mock_relay::MockRelay;

/// Which side of a Link exchange the phone is on.
#[derive(Clone, Copy, Debug)]
enum Side {
    /// It shares its link and waits for the peer.
    Sharing,
    /// It opened a peer's link and typed the code.
    Answering,
}

/// What happens while the exchange waits.
#[derive(Clone, Copy, Debug)]
enum Change {
    DuressUnlock,
    LeaveTheScreen,
}

#[derive(Debug)]
struct Outcome {
    held: bool,
    /// Every request the relay received, in order: method, path and the
    /// body's length.
    relay_saw: Vec<(String, String, usize)>,
}

fn start(phone: &mut AppEngine, side: Side) {
    match side {
        Side::Sharing => drop(phone.navigate_to(AppScreen::LinkExchange)),
        Side::Answering => {
            let (initiation, _presence) = initiator_generate();
            let payload = parse_exchange_deep_link(&initiation.url).expect("the link parses");
            phone.navigate_to(AppScreen::DeepLinkResponder { payload });
            for action in [
                UserAction::TextChanged {
                    component_id: LINK_RESPONDER_CODE_INPUT_ID.into(),
                    value: initiation.code.as_str().into(),
                },
                UserAction::ActionPressed {
                    action_id: LINK_RESPONDER_ACTION_CONFIRM_CODE.into(),
                },
            ] {
                let _ = WorkflowEngine::handle_action(phone, action);
            }
        }
    }
}

fn link(side: Side, change: Change) -> Outcome {
    let mock = MockRelay::start();
    mock.enable_escrow_store();
    let (mut phone, _phone_dir) = phone_at(&mock);
    start(&mut phone, side);
    let _ = phone.on_wakeup();
    assert!(
        phone.link_session_active(),
        "the {side:?} exchange runs in the normal mode"
    );

    match change {
        Change::DuressUnlock => assert_eq!(
            phone.vauchi_mut().authenticate(DURESS_PIN).expect("unlock"),
            AuthMode::Duress
        ),
        Change::LeaveTheScreen => drop(phone.navigate_to(AppScreen::Settings)),
    }
    let _ = phone.on_wakeup();

    Outcome {
        held: phone.link_session_active(),
        relay_saw: mock
            .received()
            .into_iter()
            .map(|request| (request.method, request.path, request.body.len()))
            .collect(),
    }
}

fn assert_ends_as_leaving_does(side: Side) {
    let left = link(side, Change::LeaveTheScreen);
    assert!(
        !left.held,
        "leaving the screen ends the exchange; {left:#?}"
    );

    let under_duress = link(side, Change::DuressUnlock);

    assert_eq!(
        (under_duress.held, &under_duress.relay_saw),
        (false, &left.relay_saw),
        "a duress unlock must end the {side:?} exchange before the heartbeat \
         advances it, and the relay must see what it sees when the person \
         leaves the screen"
    );
}

// @internal
#[test]
fn a_duress_unlock_ends_a_shared_link_as_leaving_its_screen_does() {
    assert_ends_as_leaving_does(Side::Sharing);
}

// @internal
#[test]
fn a_duress_unlock_ends_an_answered_link_as_leaving_its_screen_does() {
    assert_ends_as_leaving_does(Side::Answering);
}
