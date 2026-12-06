// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A duress unlock while a device link waits sends nothing real
//! (vauchi/private#1530, claim S14).
//!
//! The phone is a whole `AppEngine` on its own storage; the tablet is the
//! joiner machine with its own engine's transport. Both reach the testkit's
//! mock relay, which serves the exchange actions by the relay's rules, so
//! the link runs through the engine's own relay path and holder. The duress
//! unlock comes the way a shell's lock screen calls it, on `Vauchi`
//! directly, and the engine's next step is a heartbeat or a poll.

#![cfg(all(feature = "network-http", feature = "storage"))]

use std::time::{SystemTime, UNIX_EPOCH};

use vauchi_app::orchestrator::device_link_responder_machine::{
    DeviceLinkResponderMachine, ResponderEvent,
};
use vauchi_app::ui::{AppEngine, AppScreen, Component, UserAction, WorkflowEngine};
use vauchi_core::api::{AuthMode, Vauchi, VauchiConfig};
use vauchi_core::contact::Contact;
use vauchi_core::contact_card::{ContactCard, ContactField, FieldType};
use vauchi_core::crypto::SymmetricKey;
use vauchi_core::exchange::DeviceLinkJoinInvitation;
use vauchi_core::network::HttpTransport;

use vauchi_core_testkit::request_limit::{TEST_REQUEST_LIMIT_MS, TestRequestLimit as _};

use crate::common::mock_relay::MockRelay;

const TIMEOUT_SECS: u64 = 300;
const APP_PIN: &str = "real-pin-2468";
const DURESS_PIN: &str = "135791";

/// Whether the person confirms the codes the phone shows.
#[derive(Clone, Copy, Debug)]
enum Codes {
    Confirmed,
    Shown,
}

/// What happens on the phone after the codes, before its next step.
#[derive(Clone, Copy, Debug)]
enum Between {
    Nothing,
    DuressUnlock,
    LeaveTheScreen,
}

/// The engine step that follows.
#[derive(Clone, Copy, Debug)]
enum Step {
    Heartbeat,
    Poll,
}

/// What one ceremony left behind.
#[derive(Debug)]
struct Outcome {
    /// Contacts the tablet holds after adopting; `None` when no response
    /// reached it.
    tablet: Option<Result<usize, String>>,
    /// Devices the real profile lists afterwards.
    real_devices: usize,
    /// The phone's exchange requests as the relay saw them: the action and
    /// the body's length.
    phone_sent: Vec<(String, usize)>,
    /// The tablet's exchange actions. Their lengths vary from run to run:
    /// the tablet's request travels as a JSON array of byte values.
    tablet_sent: Vec<String>,
    /// The joiner's last event.
    tablet_event: ResponderEvent,
    link_session_held: bool,
}

impl Outcome {
    fn claims(&self) -> usize {
        let phone = self.phone_sent.iter().map(|(path, _)| path);
        phone
            .chain(&self.tablet_sent)
            .filter(|path| *path == "/v2/exchange_claim")
            .count()
    }
}

/// Runs one step of the tablet and notes which requests it made.
fn on_tablet<T>(mock: &MockRelay, tablet_requests: &mut Vec<usize>, step: impl FnOnce() -> T) -> T {
    let before = mock.received().len();
    let result = step();
    tablet_requests.extend(before..mock.received().len());
    result
}

struct Device {
    _dir: tempfile::TempDir,
    vauchi: Vauchi,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("after 1970")
        .as_secs()
}

fn device_at(mock: &MockRelay, file: &str) -> Device {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut config = VauchiConfig::with_storage_path(dir.path().join(file))
        .with_storage_key(SymmetricKey::generate())
        .with_relay_url(mock.url())
        .with_test_request_limit();
    config.ohttp.allow_direct = true;
    let vauchi = Vauchi::new(config).expect("engine opens");
    Device { _dir: dir, vauchi }
}

fn phone_at(mock: &MockRelay) -> (AppEngine, tempfile::TempDir) {
    let Device { _dir, mut vauchi } = device_at(mock, "phone.db");
    vauchi.create_identity("Alice").expect("identity");
    let at = now();
    let mut card = ContactCard::new("Bob");
    card.add_field(ContactField::new(
        FieldType::Phone,
        "Mobile",
        "+41791234567",
        at,
    ))
    .expect("field");
    let contact = Contact::from_exchange([0xB0; 32], card, SymmetricKey::generate(), at);
    vauchi.add_contact(contact).expect("contact");
    vauchi.setup_app_password(APP_PIN).expect("app PIN");
    vauchi
        .setup_duress_pin_with_biometric_unlock(DURESS_PIN)
        .expect("duress PIN");
    assert_eq!(
        vauchi.authenticate(APP_PIN).expect("unlock"),
        AuthMode::Normal
    );
    (AppEngine::new(vauchi), _dir)
}

fn shown_qr(engine: &AppEngine) -> String {
    engine
        .current_screen()
        .components
        .iter()
        .find_map(|c| match c {
            Component::QrCode { data, .. } => Some(data.clone()),
            _ => None,
        })
        .expect("the phone shows the link QR")
}

fn press(engine: &mut AppEngine, action_id: &str) {
    let _ = engine.handle_action(UserAction::ActionPressed {
        action_id: action_id.into(),
    });
}

fn link(codes: Codes, between: Between, step: Step) -> Outcome {
    let mock = MockRelay::start();
    mock.enable_exchange_store();
    let (mut phone, _phone_dir) = phone_at(&mock);
    let mut tablet = device_at(&mock, "tablet.db");
    let tablet_relay: HttpTransport = tablet
        .vauchi
        .build_relay_transport(&mock.url(), TEST_REQUEST_LIMIT_MS);

    phone.navigate_to(AppScreen::DeviceLinking);
    let _ = phone.handle_action(UserAction::TextChanged {
        component_id: "pin".into(),
        value: APP_PIN.into(),
    });
    press(&mut phone, "confirm_pin");
    let _ = phone.poll_notifications();
    let invitation = DeviceLinkJoinInvitation::parse_url(&shown_qr(&phone)).expect("invitation");
    let mut joiner = DeviceLinkResponderMachine::new(invitation, "Tablet".into(), TIMEOUT_SECS)
        .expect("the invitation parses");
    let mut tablet_requests = Vec::new();
    let posted = on_tablet(&mock, &mut tablet_requests, || {
        joiner.advance(&tablet_relay, now())
    });
    assert!(
        matches!(posted, ResponderEvent::RequestPosted { .. }),
        "{posted:?}"
    );
    let _ = phone.poll_notifications();
    if let Codes::Confirmed = codes {
        press(&mut phone, "codes_match");
    }

    match between {
        Between::Nothing => {}
        Between::DuressUnlock => assert_eq!(
            phone.vauchi_mut().authenticate(DURESS_PIN).expect("unlock"),
            AuthMode::Duress
        ),
        Between::LeaveTheScreen => {
            phone.navigate_to(AppScreen::Settings);
        }
    }
    match step {
        Step::Heartbeat => drop(phone.on_wakeup()),
        Step::Poll => drop(phone.poll_notifications()),
    }
    let link_session_held = phone.device_link_initiator_active();

    let tablet_event = on_tablet(&mock, &mut tablet_requests, || {
        match joiner.advance(&tablet_relay, now()) {
            ResponderEvent::None => joiner.advance(&tablet_relay, now() + TIMEOUT_SECS + 1),
            event => event,
        }
    });
    let tablet_contacts = joiner.take_response().map(|response| {
        tablet
            .vauchi
            .adopt_device_link_response(&response, "Tablet".into())
            .map_err(|e| e.to_string())
            .map(|()| tablet.vauchi.list_contacts().expect("contacts").len())
    });
    phone.vauchi_mut().authenticate(APP_PIN).expect("unlock");
    let (tablet_sent, phone_sent): (Vec<_>, Vec<_>) = mock
        .received()
        .into_iter()
        .enumerate()
        .filter(|(_, request)| request.path.starts_with("/v2/exchange_"))
        .partition(|(n, _)| tablet_requests.contains(n));
    Outcome {
        tablet: tablet_contacts,
        real_devices: phone.vauchi().list_devices().expect("devices").len(),
        phone_sent: phone_sent
            .into_iter()
            .map(|(_, request)| (request.path, request.body.len()))
            .collect(),
        tablet_sent: tablet_sent.into_iter().map(|(_, r)| r.path).collect(),
        tablet_event,
        link_session_held,
    }
}

// @internal
#[test]
fn entering_duress_after_confirming_a_link_sends_nothing_real_through_the_engine() {
    let ordinary = link(Codes::Confirmed, Between::Nothing, Step::Heartbeat);
    assert_eq!(
        (&ordinary.tablet, ordinary.real_devices),
        (&Some(Ok(1)), 2),
        "without a duress unlock the heartbeat sends the link; {ordinary:#?}"
    );

    let under_duress = link(Codes::Confirmed, Between::DuressUnlock, Step::Heartbeat);
    let left = link(Codes::Confirmed, Between::LeaveTheScreen, Step::Heartbeat);

    assert_eq!(
        (&under_duress.tablet, under_duress.real_devices),
        (&None, 1),
        "after a duress unlock the tablet must receive nothing and the real \
         profile list no new device; {under_duress:#?}"
    );
    assert_eq!(
        (&under_duress.phone_sent, &under_duress.tablet_sent),
        (&left.phone_sent, &left.tablet_sent),
        "the relay must see what it sees when the person leaves the screen \
         after confirming"
    );
}

// @internal
#[test]
fn a_duress_unlock_just_before_the_seed_leaves_sends_nothing_even_from_a_poll() {
    let ordinary = link(Codes::Confirmed, Between::Nothing, Step::Poll);
    assert_eq!(
        (ordinary.claims(), &ordinary.tablet),
        (2, &Some(Ok(1))),
        "without a duress unlock the poll sends the link response; {ordinary:#?}"
    );

    let under_duress = link(Codes::Confirmed, Between::DuressUnlock, Step::Poll);

    assert_eq!(
        (
            under_duress.claims(),
            &under_duress.tablet,
            under_duress.real_devices,
            under_duress.link_session_held,
        ),
        (1, &None, 1, false),
        "after a duress unlock the poll must end the link session and send \
         no response, only the tablet's request reaching the relay; \
         {under_duress:#?}"
    );
}

// @internal
#[test]
fn entering_duress_before_confirming_a_link_ends_it_as_a_cancel() {
    let left = link(Codes::Shown, Between::LeaveTheScreen, Step::Heartbeat);
    assert_eq!(
        (left.claims(), &left.tablet_event),
        (
            2,
            &ResponderEvent::Failed {
                reason: "cancelled".into()
            }
        ),
        "leaving while the codes show sends the tablet the cancel refusal; {left:#?}"
    );

    let under_duress = link(Codes::Shown, Between::DuressUnlock, Step::Heartbeat);

    assert_eq!(
        (
            &under_duress.tablet,
            under_duress.real_devices,
            &under_duress.tablet_event,
            under_duress.link_session_held,
        ),
        (&None, 1, &left.tablet_event, false),
        "a duress unlock while the codes show must end the link as a cancel \
         and send nothing real; {under_duress:#?}"
    );
    assert_eq!(
        (&under_duress.phone_sent, &under_duress.tablet_sent),
        (&left.phone_sent, &left.tablet_sent),
        "the relay must see what it sees when the person leaves the screen \
         while the codes show"
    );
}
