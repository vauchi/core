// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A Link that fails over the sender's own card tells the person what
//! happened and what to do, on whichever side of the link they are
//! (vauchi/private#1572).

use vauchi_app::ui::{
    Component, EngineUpdate, LinkExchangeEngine, LinkExchangeUpdate, LinkResponderEngine,
    LinkResponderUpdate, WorkflowEngine,
};
use vauchi_core::exchange::link_mode::{initiator_generate, parse_exchange_deep_link};

const TOO_LARGE: &str =
    "Your card is too large to send by Link. Remove some fields or the picture and try again.";
const UNSIGNED: &str =
    "This device has not finished setting up. Let it sync with your other devices, then try again.";
const REFUSED: &str = "Your card could not be prepared because one of your devices is not fully set up. Open Vauchi on each of your devices, then try again.";

fn detail(engine: &dyn WorkflowEngine) -> Option<String> {
    engine
        .current_screen()
        .components
        .into_iter()
        .find_map(|component| match component {
            Component::StatusIndicator { detail, .. } => detail,
            _ => None,
        })
}

/// The detail line each Link screen shows for a failure `reason`:
/// the one who sent the link, then the one who opened it.
fn details(reason: &str) -> [Option<String>; 2] {
    let mut sender = LinkExchangeEngine::new();
    sender.apply_update(EngineUpdate::LinkExchange(LinkExchangeUpdate::Failed(
        reason.into(),
    )));
    let (init, _) = initiator_generate();
    let mut opener = LinkResponderEngine::new(parse_exchange_deep_link(&init.url).unwrap());
    opener.apply_update(EngineUpdate::LinkResponder(LinkResponderUpdate::Failed(
        reason.into(),
    )));
    [detail(&sender), detail(&opener)]
}

fn both(text: &str) -> [Option<String>; 2] {
    [Some(text.to_owned()), Some(text.to_owned())]
}

// @scenario: accessibility :: Helpful error messages
// @internal
#[test]
fn a_failure_over_the_own_card_says_what_to_do_on_both_link_screens() {
    assert_eq!(details("card_too_large"), both(TOO_LARGE));
    assert_eq!(details("card_unsigned"), both(UNSIGNED));
    assert_eq!(details("card_refused"), both(REFUSED));
}

// A peer that sent no device registry fails the completion; each screen keeps
// its generic text for it, never the error's name.
// @internal
#[test]
fn a_completion_without_the_peer_registry_shows_the_generic_text() {
    assert_eq!(
        details("completion_failed"),
        [
            Some("Something went wrong completing the exchange. Please try again.".to_owned()),
            Some("Something went wrong receiving the contact card. Please try again.".to_owned()),
        ]
    );
}
