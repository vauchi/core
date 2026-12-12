// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A build that runs no Link exchange (without `network-http` and
//! `storage`, as the web demo) still shows the Link's share URL; the name
//! that URL claims is the one picked on the preview, as in a build that
//! runs the exchange, and the own name when none is picked
//! (vauchi/private#1606).

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use vauchi_app::ui::{AppEngine, AppScreen, Component, UserAction, WorkflowEngine};
use vauchi_core::api::Vauchi;
use vauchi_core::exchange::link_mode::parse_exchange_deep_link;
use vauchi_core::exchange::mode::ExchangeMode;

const OWN: &str = "Alice";
const PICKED: &str = "Ally";

/// The share URL the Link screen shows once the owner picked Work, and
/// Work's name on the preview when `pick_name`.
fn shown_link(pick_name: bool) -> String {
    let mut vauchi = Vauchi::in_memory().unwrap();
    vauchi.create_identity(OWN).unwrap();
    let work = vauchi.create_group("Work").unwrap().id().to_owned();
    vauchi
        .set_group_display_name_override(&work, Some(PICKED))
        .unwrap();
    let mut engine = AppEngine::new(vauchi);
    let _ = engine.navigate_to(AppScreen::Exchange);
    let _ = engine.handle_action(UserAction::ItemToggled {
        component_id: "group_picker".into(),
        item_id: work.clone(),
    });
    let _ = engine.handle_action(UserAction::ActionPressed {
        action_id: "continue".into(),
    });
    let _ = engine.select_exchange_mode_for_testing(ExchangeMode::Link);
    assert_eq!(engine.current_screen().screen_id, "exchange_field_preview");
    if pick_name {
        let _ = engine.handle_action(UserAction::ListItemSelected {
            component_id: "preview_name_picker".into(),
            item_id: work,
        });
    }
    let _ = engine.handle_action(UserAction::ActionPressed {
        action_id: "start_exchange".into(),
    });
    engine
        .current_screen()
        .components
        .iter()
        .find_map(|component| match component {
            Component::Text { id, content, .. } if id == "link_url" => Some(content.clone()),
            _ => None,
        })
        .expect("the Link screen shows its share URL")
}

/// The name the link claims (`nm=`), and whether the link holds the own
/// name as text or as base64url.
fn names_in(link: &str) -> (Option<String>, bool) {
    let claimed = parse_exchange_deep_link(link)
        .unwrap()
        .as_parsed()
        .sender_name
        .clone();
    let own = link.contains(OWN) || link.contains(&URL_SAFE_NO_PAD.encode(OWN));
    (claimed, own)
}

// @internal
#[test]
fn a_link_shown_without_the_exchange_claims_the_name_picked() {
    assert_eq!(
        names_in(&shown_link(true)),
        (Some(PICKED.to_owned()), false)
    );
}

// @internal
#[test]
fn a_link_shown_without_the_exchange_claims_the_own_name_when_none_is_picked() {
    assert_eq!(names_in(&shown_link(false)), (Some(OWN.to_owned()), true));
}
