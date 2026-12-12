// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! No exchange mode sends a field the owner did not choose to share in that
//! exchange (vauchi/private#1602). Alice's card holds a field marked Nobody,
//! one marked Everyone, one with no toggle and one only the Work group may
//! see (Work also lists the Nobody field, which the Nobody floor keeps out).
//! Each mode runs between two AppEngines, with and without Work picked.
//! With Work picked Alice also picks Work's name on the preview, and the
//! other phone stores that name, never her own (vauchi/private#1606).
//!
//! Not driven here: TapHoverShake completes only on both phones' shake
//! envelopes, and builds its session where Hover does; Cable's handshake
//! completes but waits for the relay's reciprocity escrow, and its card is
//! checked at the engine factory (`factory_filter_tests.rs`); TapTap's
//! payload carries a display name and keys, no fields (`NfcCardPayload`).

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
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
const ALICE: &str = "Alice";
const BOB: &str = "Bob";
const WORK_NAME: &str = "Ally";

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

thread_local! {
    /// Every byte and text the two phones passed each other in a run.
    static SENT: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

fn note_sent(bytes: &[u8]) {
    SENT.with(|sent| sent.borrow_mut().extend_from_slice(bytes));
}

fn take_sent() -> Vec<u8> {
    SENT.with(|sent| std::mem::take(&mut *sent.borrow_mut()))
}

/// Whether `name` is in `sent` as text or as the base64url a link's `nm=`
/// carries.
fn carries(sent: &[u8], name: &str) -> bool {
    let encoded = URL_SAFE_NO_PAD.encode(name);
    [name.as_bytes(), encoded.as_bytes()]
        .iter()
        .any(|needle| sent.windows(needle.len()).any(|window| window == *needle))
}

/// Alice's four fields and the Work group, which has a name of its own;
/// returns Work's id.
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
    vauchi
        .set_group_display_name_override(&work, Some(WORK_NAME))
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
/// person does, and the group's name on the preview when she picked one;
/// returns the labels her field preview showed as shared, when a preview
/// was shown.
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
    if alice.current_screen().screen_id != "exchange_field_preview" {
        return None;
    }
    if let Some(group) = group {
        let _ = alice.handle_action(UserAction::ListItemSelected {
            component_id: "preview_name_picker".into(),
            item_id: group.into(),
        });
    }
    let shown = alice
        .current_screen()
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

/// The name on the one card `engine` stored.
fn name_stored_by(engine: &AppEngine) -> Option<String> {
    let contacts = engine.vauchi().list_contacts().unwrap();
    Some(contacts.first()?.card().display_name().to_owned())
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
            note_sent(frame.as_bytes());
            scan_into(alice, frame);
        }
        if let Some(frame) = a {
            note_sent(frame.as_bytes());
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
            note_sent(&data);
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

/// The side Alice takes where a mode has two. Hover's phones do the same
/// thing, and a Link's responder opens it with no picker, so those modes
/// run with Alice first only.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Side {
    /// Alice initiates the Bluetooth handshake, or displays the Glance code.
    First,
    /// Bob does.
    Second,
}

fn sides(mode: ExchangeMode) -> &'static [Side] {
    match mode {
        ExchangeMode::Hover | ExchangeMode::Link => &[Side::First],
        _ => &[Side::First, Side::Second],
    }
}

/// The role tiebreak puts the phone that saw the higher token first.
fn run_radio(alice: &mut AppEngine, bob: &mut AppEngine, side: Side) {
    let (higher, lower) = ([0xff; 32], [0; 32]);
    match side {
        Side::First => {
            alice.start_ble_handshake_on_discovery(&higher);
            bob.start_ble_handshake_on_discovery(&lower);
            connect_ble(alice, bob);
        }
        Side::Second => {
            alice.start_ble_handshake_on_discovery(&lower);
            bob.start_ble_handshake_on_discovery(&higher);
            connect_ble(bob, alice);
        }
    }
}

fn displayed_code(engine: &AppEngine) -> String {
    let code = engine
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
        .expect("the Glance screen displays this device's code");
    note_sent(code.as_bytes());
    code
}

/// `scanner` types the code `displayer` shows, as a phone without a camera
/// does.
fn run_glance(displayer: &mut AppEngine, scanner: &mut AppEngine) {
    let _ = scanner.handle_action(UserAction::TextChanged {
        component_id: GLANCE_CODE_INPUT_ID.into(),
        value: displayed_code(displayer),
    });
    let _ = scanner.handle_action(UserAction::ActionPressed {
        action_id: "connect_code".into(),
    });
    scanner.handle_glance_discovery("displayer-device", &displayer.ble_attempt_token());
    let _ = scanner.drain_pending_commands();
    displayer.start_ble_handshake_as_responder();
    connect_ble(scanner, displayer);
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
    note_sent(link.as_bytes());
    note_sent(
        payload
            .as_parsed()
            .sender_name
            .as_deref()
            .unwrap_or("")
            .as_bytes(),
    );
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

/// What each phone saw of one exchange: Alice's preview, what Bob stored
/// of Alice and Alice of Bob, who picked nothing.
#[derive(Debug, PartialEq)]
struct Exchanged {
    preview: Option<Labels>,
    stored: Option<Labels>,
    stored_name: Option<String>,
    returned: Option<Labels>,
    returned_name: Option<String>,
}

/// One mode run with or without Work picked: what each phone saw, what a
/// later update would carry, and everything the phones sent each other.
struct Outcome {
    exchanged: Exchanged,
    update: Option<Labels>,
    sent: Vec<u8>,
}

fn run(mode: ExchangeMode, pick_work: bool, side: Side) -> Outcome {
    let _ = take_sent();
    let start = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let clock_a = Arc::new(FakeClock::new(start));
    let clock_b = Arc::new(FakeClock::new(start));
    let mock = MockRelay::start();
    mock.enable_escrow_store();
    let mut dirs = Vec::new();
    let (alice_profile, bob_profile) = if mode == ExchangeMode::Link {
        let (alice, a) = at_relay(&mock, ALICE);
        let (bob, b) = at_relay(&mock, BOB);
        dirs.extend([a, b]);
        (alice, bob)
    } else {
        (
            in_memory(ALICE, clock_a.clone()),
            in_memory(BOB, clock_b.clone()),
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
            run_radio(&mut alice, &mut bob, side)
        }
        ExchangeMode::Glance => {
            let _ = bob.navigate_to(AppScreen::Exchange);
            let _ = bob.navigate_to(AppScreen::BleExchange { mode });
            match side {
                Side::First => run_glance(&mut alice, &mut bob),
                Side::Second => run_glance(&mut bob, &mut alice),
            }
        }
        ExchangeMode::Link => run_link(&mut alice, &mut bob),
        other => panic!("{other:?} is not driven here"),
    }
    Outcome {
        exchanged: Exchanged {
            preview,
            stored: stored_by(&bob),
            stored_name: name_stored_by(&bob),
            returned: stored_by(&alice),
            returned_name: name_stored_by(&alice),
        },
        update: updated_to(&alice, &bob),
        sent: take_sent(),
    }
}

// @internal
#[test]
fn no_exchange_mode_sends_a_field_the_owner_did_not_choose_to_share() {
    let mut seen = Vec::new();
    let mut wanted = Vec::new();
    for mode in DRIVEN {
        for side in sides(mode) {
            let [unpicked, picked] = [run(mode, false, *side), run(mode, true, *side)];
            seen.push((mode, *side, [unpicked.exchanged, picked.exchanged]));
            let exchanged = |preview: Option<Labels>, shared: &[&str], name: &str| Exchanged {
                preview,
                stored: Some(labels(shared)),
                stored_name: Some(name.to_owned()),
                returned: Some(labels(&[EVERYONE])),
                returned_name: Some(BOB.to_owned()),
            };
            wanted.push((
                mode,
                *side,
                [
                    exchanged(None, &[EVERYONE], ALICE),
                    exchanged(Some(labels(&[WORK_ONLY])), &[WORK_ONLY], WORK_NAME),
                ],
            ));
        }
    }

    assert_eq!(seen, wanted);
}

/// With Work's name picked, nothing the phones pass each other carries
/// Alice's own name: not the card, not a link, not a code shown.
// @internal
#[test]
fn no_exchange_mode_sends_the_own_name_when_another_is_picked() {
    let mut seen = Vec::new();
    let mut wanted = Vec::new();
    for mode in DRIVEN {
        for side in sides(mode) {
            let outcome = run(mode, true, *side);
            seen.push((
                mode,
                *side,
                outcome.exchanged.stored_name,
                carries(&outcome.sent, ALICE),
            ));
            wanted.push((mode, *side, Some(WORK_NAME.to_owned()), false));
        }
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
    let (alice_profile, a) = at_relay(&mock, ALICE);
    let (bob_profile, b) = at_relay(&mock, BOB);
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
    let (alice_profile, a) = at_relay(&mock, ALICE);
    let (bob_profile, b) = at_relay(&mock, BOB);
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

/// How Alice leaves an exchange she picked Work and its name for.
#[derive(Debug, Clone, Copy)]
enum Exit {
    /// Back out of a Bump exchange before any peer.
    Cancelled,
    /// Complete a Link with Bob, then leave its success screen.
    LinkCompleted,
}

/// What a peer stores of Alice (fields and name) from a Link she opens
/// without the picker, after leaving an exchange she picked Work for by
/// `exit`.
fn direct_link_after(exit: Exit) -> (Option<Labels>, Option<String>) {
    let mock = MockRelay::start();
    mock.enable_escrow_store();
    let (alice_profile, a) = at_relay(&mock, ALICE);
    let (bob_profile, b) = at_relay(&mock, BOB);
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
            assert_eq!(
                (stored_by(&bob), name_stored_by(&bob)),
                (Some(labels(&[WORK_ONLY])), Some(WORK_NAME.to_owned()))
            );
        }
    }
    let _ = alice.navigate_to(AppScreen::MyInfo);

    let _ = alice.navigate_to(AppScreen::LinkExchange);
    run_link(&mut alice, &mut carol);
    (stored_by(&carol), name_stored_by(&carol))
}

/// The groups and the name picked for an exchange end with it: a Link
/// opened without the picker afterwards shares no group and Alice's own
/// name (round-20 review Codex F2 on the app; vauchi/private#1606). One
/// run per way out of the picked exchange.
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
        .map(|exit| (*exit, (Some(labels(&[EVERYONE])), Some(ALICE.to_owned()))))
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
        let [unpicked, picked] = [run(mode, false, Side::First), run(mode, true, Side::First)];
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
