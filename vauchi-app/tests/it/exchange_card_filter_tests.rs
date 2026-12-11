// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! No exchange mode sends a field the owner did not choose to share in that
//! exchange (vauchi/private#1602). Alice's card holds a field marked Nobody,
//! one marked Everyone, one with no toggle and one only the Work group may
//! see (Work also lists the Nobody field, which the Nobody floor keeps out).
//! Each mode runs between two AppEngines, with and without Work picked.
//!
//! Not driven here: TapHoverShake completes only on both phones' shake
//! envelopes, and builds its session where Hover does; Cable's handshake
//! completes but waits for the relay's reciprocity escrow, and its card is
//! checked at the engine factory (`factory_filter_tests.rs`); TapTap's
//! payload carries a display name and keys, no fields (`NfcCardPayload`).

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use vauchi_app::ui::{
    AppEngine, AppScreen, Component, GLANCE_CODE_INPUT_ID, LINK_RESPONDER_ACTION_CONFIRM_CODE,
    LINK_RESPONDER_CODE_INPUT_ID, QrMode, UiFieldVisibility, UserAction, WorkflowEngine,
};
use vauchi_core::api::vauchi::VauchiBuilder;
use vauchi_core::api::{Vauchi, VauchiConfig};
use vauchi_core::clock::{Clock, FakeClock};
use vauchi_core::contact_card::{ContactField, FieldType};
use vauchi_core::exchange::capability::types::DeviceCapabilities;
use vauchi_core::exchange::link_mode::parse_exchange_deep_link;
use vauchi_core::exchange::mode::ExchangeMode;
use vauchi_core::platform::BleLinkDirection;
use vauchi_core::{Command, Event};
use vauchi_core_testkit::mock_relay::MockRelay;
use vauchi_core_testkit::request_limit::TestRequestLimit as _;

use crate::hover_engines::{own_qr_data, scan_into};

const NOBODY: &str = "nobody";
const EVERYONE: &str = "everyone";
const UNTOGGLED: &str = "untoggled";
const WORK_ONLY: &str = "work only";

const DRIVEN: [ExchangeMode; 6] = [
    ExchangeMode::Glance,
    ExchangeMode::Hover,
    ExchangeMode::Bump,
    ExchangeMode::Shake,
    ExchangeMode::Magic,
    ExchangeMode::Link,
];

type Labels = BTreeSet<String>;

fn labels(items: &[&str]) -> Labels {
    items.iter().map(|label| (*label).to_owned()).collect()
}

/// Alice's four fields and the Work group; returns Work's id.
fn dress(vauchi: &Vauchi) -> String {
    let mut card = vauchi.own_card().unwrap().unwrap();
    let mut ids = Vec::new();
    for label in [NOBODY, EVERYONE, UNTOGGLED, WORK_ONLY] {
        let field = ContactField::new(FieldType::Custom, label, &format!("{label} value"), 0);
        ids.push(field.id().to_owned());
        card.add_field(field).unwrap();
    }
    card.field_visibility_mut().set_nobody(&ids[0]);
    card.field_visibility_mut().set_everyone(&ids[1]);
    vauchi.update_own_card(&card).unwrap();
    let work = vauchi.create_group("Work").unwrap().id().to_owned();
    vauchi
        .set_group_field_visibility(&work, &ids[0], true)
        .unwrap();
    vauchi
        .set_group_field_visibility(&work, &ids[3], true)
        .unwrap();
    work
}

fn engine_with(vauchi: Vauchi, has_camera: bool) -> AppEngine {
    let mut engine = AppEngine::new(vauchi);
    engine.set_device_capabilities(DeviceCapabilities {
        has_ble: true,
        has_camera,
        ..Default::default()
    });
    engine
}

fn in_memory(name: &str, clock: Arc<dyn Clock>) -> Vauchi {
    let mut vauchi = Vauchi::in_memory_with_clock(clock).unwrap();
    vauchi.create_identity(name).unwrap();
    vauchi
}

fn at_relay(mock: &MockRelay, name: &str) -> (Vauchi, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let mut config = VauchiConfig::with_storage_path(dir.path().join("vauchi.db"))
        .with_relay_url(mock.url())
        .with_test_request_limit();
    config.ohttp.allow_direct = true;
    let mut vauchi = VauchiBuilder::new().config(config).build().unwrap();
    vauchi.create_identity(name).unwrap();
    (vauchi, dir)
}

/// Alice picks `group` (or nothing) and `mode` on the exchange picker, as a
/// person does; returns the labels her field preview showed as shared, when
/// a preview was shown.
fn alice_starts(alice: &mut AppEngine, mode: ExchangeMode, group: Option<&str>) -> Option<Labels> {
    let _ = alice.navigate_to(AppScreen::Exchange);
    if let Some(group) = group {
        let _ = alice.handle_action(UserAction::ItemToggled {
            component_id: "group_picker".into(),
            item_id: group.into(),
        });
    }
    let _ = alice.handle_action(UserAction::ActionPressed {
        action_id: "continue".into(),
    });
    let _ = alice.select_exchange_mode_for_testing(mode);
    let screen = alice.current_screen();
    if screen.screen_id != "exchange_field_preview" {
        return None;
    }
    let shown = screen
        .components
        .iter()
        .find_map(|component| match component {
            Component::FieldList { fields, .. } => Some(
                fields
                    .iter()
                    .filter(|field| field.visibility == UiFieldVisibility::Shown)
                    .map(|field| field.label.clone())
                    .collect(),
            ),
            _ => None,
        })
        .expect("the preview lists the fields");
    let _ = alice.handle_action(UserAction::ActionPressed {
        action_id: "start_exchange".into(),
    });
    Some(shown)
}

/// The labels of the one card `engine` stored.
fn stored_by(engine: &AppEngine) -> Option<Labels> {
    let contacts = engine.vauchi().list_contacts().unwrap();
    let contact = contacts.first()?;
    Some(
        contact
            .card()
            .fields()
            .iter()
            .map(|field| field.label().to_owned())
            .collect(),
    )
}

/// The labels of Alice's fields the rule a card update reads
/// (`field_visible_to_contact`, through its public reader) lets Bob see.
fn updated_to(alice: &AppEngine, bob: &AppEngine) -> Option<Labels> {
    let bob_id = hex::encode(bob.vauchi().identity()?.signing_public_key());
    let card = alice.vauchi().own_card().ok()??;
    let mut shown = Labels::new();
    for field in card.fields() {
        if alice
            .vauchi()
            .get_effective_field_visibility(&bob_id, field.id())
            .ok()?
        {
            shown.insert(field.label().to_owned());
        }
    }
    Some(shown)
}

fn run_multi_stage(alice: &mut AppEngine, bob: &mut AppEngine, clocks: [&FakeClock; 2]) {
    for _ in 0..600 {
        alice.poll_notifications();
        bob.poll_notifications();
        let a = own_qr_data(alice);
        let b = own_qr_data(bob);
        if let Some(frame) = b {
            scan_into(alice, frame);
        }
        if let Some(frame) = a {
            scan_into(bob, frame);
        }
        for clock in clocks {
            clock.advance(Duration::from_millis(500));
        }
        if stored_by(bob).is_some() && stored_by(alice).is_some() {
            return;
        }
    }
}

fn pump_ble(from: &mut AppEngine, to: &mut AppEngine, direction: BleLinkDirection) -> usize {
    let mut routed = 0;
    for command in from.drain_pending_commands() {
        if let Command::BleWriteCharacteristic { uuid, data, .. } = command {
            routed += 1;
            let event = to.forward_ble_hardware_event(&Event::BleCharacteristicNotified {
                device_id: String::new(),
                direction,
                uuid,
                data,
            });
            to.apply_ble_machine_event(event);
        }
    }
    routed
}

fn connect_ble(initiator: &mut AppEngine, responder: &mut AppEngine) {
    let event = initiator.forward_ble_hardware_event(&Event::BleConnected {
        device_id: "responder".into(),
        direction: BleLinkDirection::Outbound,
    });
    initiator.apply_ble_machine_event(event);
    let event = responder.forward_ble_hardware_event(&Event::BleConnected {
        device_id: "initiator".into(),
        direction: BleLinkDirection::Inbound,
    });
    responder.apply_ble_machine_event(event);
    for _ in 0..50 {
        let a = pump_ble(initiator, responder, BleLinkDirection::Inbound);
        let b = pump_ble(responder, initiator, BleLinkDirection::Outbound);
        if a + b == 0 {
            break;
        }
    }
}

fn run_radio(alice: &mut AppEngine, bob: &mut AppEngine) {
    let alice_token = alice.ble_attempt_token();
    let bob_token = bob.ble_attempt_token();
    alice.start_ble_handshake_on_discovery(&bob_token);
    bob.start_ble_handshake_on_discovery(&alice_token);
    connect_ble(alice, bob);
}

fn displayed_code(engine: &AppEngine) -> String {
    engine
        .current_screen()
        .components
        .iter()
        .find_map(|component| match component {
            Component::QrCode {
                data,
                mode: QrMode::Display,
                ..
            } => Some(data.clone()),
            _ => None,
        })
        .expect("the Glance screen displays this device's code")
}

/// Alice displays her code; Bob types it, as a phone without a camera does.
fn run_glance(alice: &mut AppEngine, bob: &mut AppEngine) {
    let _ = bob.navigate_to(AppScreen::Exchange);
    let _ = bob.navigate_to(AppScreen::BleExchange {
        mode: ExchangeMode::Glance,
    });
    let _ = bob.handle_action(UserAction::TextChanged {
        component_id: GLANCE_CODE_INPUT_ID.into(),
        value: displayed_code(alice),
    });
    let _ = bob.handle_action(UserAction::ActionPressed {
        action_id: "connect_code".into(),
    });
    bob.handle_glance_discovery("alice-device", &alice.ble_attempt_token());
    let _ = bob.drain_pending_commands();
    alice.start_ble_handshake_as_responder();
    connect_ble(bob, alice);
}

fn shown_text(engine: &AppEngine, wanted: &str) -> Option<String> {
    engine
        .current_screen()
        .components
        .iter()
        .find_map(|component| match component {
            Component::Text { id, content, .. } if id == wanted => Some(content.clone()),
            _ => None,
        })
}

fn run_link(alice: &mut AppEngine, bob: &mut AppEngine) {
    let (Some(link), Some(code)) = (
        shown_text(alice, "link_url"),
        shown_text(alice, "link_code"),
    ) else {
        return;
    };
    let payload = parse_exchange_deep_link(&link).unwrap();
    bob.navigate_to(AppScreen::DeepLinkConsent { payload });
    let _ = bob.handle_action(UserAction::ActionPressed {
        action_id: "grant".into(),
    });
    let _ = bob.handle_action(UserAction::TextChanged {
        component_id: LINK_RESPONDER_CODE_INPUT_ID.into(),
        value: code,
    });
    let _ = bob.handle_action(UserAction::ActionPressed {
        action_id: LINK_RESPONDER_ACTION_CONFIRM_CODE.into(),
    });
    for _ in 0..40 {
        alice.poll_notifications();
        bob.poll_notifications();
        if stored_by(bob).is_some() && stored_by(alice).is_some() {
            return;
        }
    }
}

/// One mode run with or without Work picked: what Alice's preview showed,
/// what Bob stored, what Alice stored of Bob, who picked nothing, and
/// what a later update would carry.
struct Outcome {
    preview: Option<Labels>,
    stored: Option<Labels>,
    returned: Option<Labels>,
    update: Option<Labels>,
}

fn run(mode: ExchangeMode, pick_work: bool) -> Outcome {
    let start = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let clock_a = Arc::new(FakeClock::new(start));
    let clock_b = Arc::new(FakeClock::new(start));
    let mock = MockRelay::start();
    mock.enable_escrow_store();
    let mut dirs = Vec::new();
    let (alice_profile, bob_profile) = if mode == ExchangeMode::Link {
        let (alice, a) = at_relay(&mock, "Alice");
        let (bob, b) = at_relay(&mock, "Bob");
        dirs.extend([a, b]);
        (alice, bob)
    } else {
        (
            in_memory("Alice", clock_a.clone()),
            in_memory("Bob", clock_b.clone()),
        )
    };
    let work = dress(&alice_profile);
    // Bob's card is Alice's, so a responder that sent more than the
    // no-group card shows in what Alice stores.
    dress(&bob_profile);
    let mut alice = engine_with(alice_profile, true);
    let mut bob = engine_with(bob_profile, false);
    let preview = alice_starts(&mut alice, mode, pick_work.then_some(work.as_str()));
    match mode {
        ExchangeMode::Hover => {
            let _ = bob.navigate_to(AppScreen::Exchange);
            let _ = bob.select_exchange_mode_for_testing(mode);
            run_multi_stage(&mut alice, &mut bob, [&clock_a, &clock_b]);
        }
        ExchangeMode::Bump | ExchangeMode::Shake | ExchangeMode::Magic => {
            run_radio(&mut alice, &mut bob)
        }
        ExchangeMode::Glance => run_glance(&mut alice, &mut bob),
        ExchangeMode::Link => run_link(&mut alice, &mut bob),
        other => panic!("{other:?} is not driven here"),
    }
    Outcome {
        preview,
        stored: stored_by(&bob),
        returned: stored_by(&alice),
        update: updated_to(&alice, &bob),
    }
}

/// Per mode, with and without Work picked: (preview, stored, returned).
type ExchangeRow = (
    ExchangeMode,
    [(Option<Labels>, Option<Labels>, Option<Labels>); 2],
);

// @internal
#[test]
fn no_exchange_mode_sends_a_field_the_owner_did_not_choose_to_share() {
    let mut seen: Vec<ExchangeRow> = Vec::new();
    let mut wanted: Vec<ExchangeRow> = Vec::new();
    for mode in DRIVEN {
        let [unpicked, picked] = [run(mode, false), run(mode, true)];
        seen.push((
            mode,
            [
                (unpicked.preview, unpicked.stored, unpicked.returned),
                (picked.preview, picked.stored, picked.returned),
            ],
        ));
        let bob_card = Some(labels(&[EVERYONE]));
        wanted.push((
            mode,
            [
                (None, Some(labels(&[EVERYONE])), bob_card.clone()),
                (
                    Some(labels(&[WORK_ONLY])),
                    Some(labels(&[WORK_ONLY])),
                    bob_card,
                ),
            ],
        ));
    }

    assert_eq!(seen, wanted);
}

/// Opening Link again after one completed shows a link that works: the
/// first one's engine, kept from before, showed its old link and code
/// while a new exchange waited behind it.
// @internal
#[test]
fn a_link_opened_again_after_one_completed_reaches_a_new_peer() {
    let mock = MockRelay::start();
    mock.enable_escrow_store();
    let (alice_profile, a) = at_relay(&mock, "Alice");
    let (bob_profile, b) = at_relay(&mock, "Bob");
    let (carol_profile, c) = at_relay(&mock, "Carol");
    let _dirs = [a, b, c];
    dress(&alice_profile);
    let mut alice = engine_with(alice_profile, true);
    let mut bob = engine_with(bob_profile, false);
    let mut carol = engine_with(carol_profile, false);
    alice_starts(&mut alice, ExchangeMode::Link, None);
    run_link(&mut alice, &mut bob);
    let first = stored_by(&bob);
    let _ = alice.navigate_to(AppScreen::MyInfo);

    let _ = alice.navigate_to(AppScreen::LinkExchange);
    run_link(&mut alice, &mut carol);

    assert_eq!(
        (first, stored_by(&carol)),
        (Some(labels(&[EVERYONE])), Some(labels(&[EVERYONE])))
    );
}

/// The groups the success screen says the new contact joined.
fn added_to(engine: &AppEngine) -> Vec<String> {
    engine
        .current_screen()
        .components
        .iter()
        .find_map(|component| match component {
            Component::InfoPanel { id, items, .. } if id == "added_to_groups" => {
                Some(items.iter().map(|item| item.title.clone()).collect())
            }
            _ => None,
        })
        .unwrap_or_default()
}

/// A Link with Work picked puts Bob in Work, and its success screen says
/// so as the other modes' do (round-20 review Codex F5 on the app).
// @internal
#[test]
fn a_link_with_work_picked_says_the_contact_joined_work() {
    let mock = MockRelay::start();
    mock.enable_escrow_store();
    let (alice_profile, a) = at_relay(&mock, "Alice");
    let (bob_profile, b) = at_relay(&mock, "Bob");
    let _dirs = [a, b];
    let work = dress(&alice_profile);
    let mut alice = engine_with(alice_profile, true);
    let mut bob = engine_with(bob_profile, false);

    alice_starts(&mut alice, ExchangeMode::Link, Some(&work));
    run_link(&mut alice, &mut bob);

    assert_eq!(
        (stored_by(&bob), added_to(&alice)),
        (Some(labels(&[WORK_ONLY])), vec!["Work".to_owned()])
    );
}

/// How Alice leaves an exchange she picked Work for.
#[derive(Debug, Clone, Copy)]
enum Exit {
    /// Back out of a Bump exchange before any peer.
    Cancelled,
    /// Complete a Link with Bob, then leave its success screen.
    LinkCompleted,
}

/// What a peer stores of Alice from a Link she opens without the picker,
/// after leaving an exchange she picked Work for by `exit`.
fn direct_link_after(exit: Exit) -> Option<Labels> {
    let mock = MockRelay::start();
    mock.enable_escrow_store();
    let (alice_profile, a) = at_relay(&mock, "Alice");
    let (bob_profile, b) = at_relay(&mock, "Bob");
    let (carol_profile, c) = at_relay(&mock, "Carol");
    let _dirs = [a, b, c];
    let work = dress(&alice_profile);
    let mut alice = engine_with(alice_profile, true);
    let mut bob = engine_with(bob_profile, false);
    let mut carol = engine_with(carol_profile, false);
    match exit {
        Exit::Cancelled => {
            alice_starts(&mut alice, ExchangeMode::Bump, Some(&work));
        }
        Exit::LinkCompleted => {
            alice_starts(&mut alice, ExchangeMode::Link, Some(&work));
            run_link(&mut alice, &mut bob);
            assert_eq!(stored_by(&bob), Some(labels(&[WORK_ONLY])));
        }
    }
    let _ = alice.navigate_to(AppScreen::MyInfo);

    let _ = alice.navigate_to(AppScreen::LinkExchange);
    run_link(&mut alice, &mut carol);
    stored_by(&carol)
}

/// The groups picked for an exchange end with it: a Link opened without
/// the picker afterwards shares no group (round-20 review Codex F2 on the
/// app). One run per way out of the picked exchange.
// @internal
#[test]
fn a_link_opened_without_the_picker_shares_no_group_picked_before() {
    let exits = [Exit::Cancelled, Exit::LinkCompleted];
    let seen: Vec<_> = exits
        .iter()
        .map(|exit| (*exit, direct_link_after(*exit)))
        .collect();
    let wanted: Vec<_> = exits
        .iter()
        .map(|exit| (*exit, Some(labels(&[EVERYONE]))))
        .collect();

    assert_eq!(format!("{seen:?}"), format!("{wanted:?}"));
}

/// What a card update would carry to the contact each mode made. With Work
/// picked, an update adds the Everyone field to what
/// the exchange sent (vauchi/private#1604, the owner's to decide), never
/// the Nobody field Work lists. Every mode, Link included, puts Bob in the
/// groups picked.
// @internal
#[test]
fn a_later_update_carries_what_the_update_rule_allows_per_mode() {
    let mut seen = Vec::new();
    let mut wanted = Vec::new();
    for mode in DRIVEN {
        let [unpicked, picked] = [run(mode, false), run(mode, true)];
        seen.push((mode, [unpicked.update, picked.update]));
        wanted.push((
            mode,
            [
                Some(labels(&[EVERYONE])),
                Some(labels(&[EVERYONE, WORK_ONLY])),
            ],
        ));
    }

    assert_eq!(seen, wanted);
}
