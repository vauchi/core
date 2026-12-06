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

use vauchi_app::orchestrator::device_link_responder_machine::{
    DeviceLinkResponderMachine, ResponderEvent,
};
use vauchi_app::ui::{AppEngine, AppScreen, Component, UserAction, WorkflowEngine};
use vauchi_core::api::AuthMode;
use vauchi_core::exchange::DeviceLinkJoinInvitation;
use vauchi_core::network::HttpTransport;

use vauchi_core_testkit::request_limit::TEST_REQUEST_LIMIT_MS;

use crate::common::duress_phone::{APP_PIN, DURESS_PIN, device_at, now, phone_at};
use crate::common::mock_relay::MockRelay;

const TIMEOUT_SECS: u64 = 300;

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
    DuressThenNormalUnlock,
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
    /// Every request the relay received, in order: method, path and the
    /// body's length. The tablet's lengths are `None`: they vary from run
    /// to run, as its request travels as a JSON array of byte values.
    relay_saw: Vec<(String, String, Option<usize>)>,
    /// The joiner's last event.
    tablet_event: ResponderEvent,
    link_session_held: bool,
}

impl Outcome {
    fn claims(&self) -> usize {
        self.relay_saw
            .iter()
            .filter(|(_, path, _)| path == "/v2/exchange_claim")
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
        Between::DuressThenNormalUnlock => {
            assert_eq!(
                phone.vauchi_mut().authenticate(DURESS_PIN).expect("duress"),
                AuthMode::Duress
            );
            assert_eq!(
                phone.vauchi_mut().authenticate(APP_PIN).expect("normal"),
                AuthMode::Normal
            );
        }
        Between::LeaveTheScreen => {
            phone.navigate_to(AppScreen::Settings);
        }
    }
    match step {
        Step::Heartbeat => drop(phone.on_wakeup()),
        Step::Poll => drop(phone.poll_notifications()),
    }
    let link_session_held = phone.device_link_initiator_active();

    let mut tablet_event = on_tablet(&mock, &mut tablet_requests, || {
        joiner.advance(&tablet_relay, now())
    });
    if matches!(between, Between::Nothing) && matches!(codes, Codes::Confirmed) {
        // Multi-part channel (Slice 9a): pump host polls and joiner pulls
        // until the tablet finishes reassembling the snapshot.
        for _ in 0..32 {
            if !matches!(tablet_event, ResponderEvent::None) {
                break;
            }
            let _ = phone.poll_notifications();
            tablet_event = on_tablet(&mock, &mut tablet_requests, || {
                joiner.advance(&tablet_relay, now())
            });
        }
    }
    if tablet_event == ResponderEvent::None {
        tablet_event = on_tablet(&mock, &mut tablet_requests, || {
            joiner.advance(&tablet_relay, now() + TIMEOUT_SECS + 1)
        });
    }
    let tablet_contacts = joiner.take_response().map(|response| {
        tablet
            .vauchi
            .adopt_device_link_response(&response, "Tablet".into())
            .map_err(|e| e.to_string())
            .map(|()| tablet.vauchi.list_contacts().expect("contacts").len())
    });
    phone.vauchi_mut().authenticate(APP_PIN).expect("unlock");
    let relay_saw = mock
        .received()
        .into_iter()
        .enumerate()
        .map(|(n, request)| {
            let length = (!tablet_requests.contains(&n)).then_some(request.body.len());
            (request.method, request.path, length)
        })
        .collect();
    Outcome {
        tablet: tablet_contacts,
        real_devices: phone.vauchi().list_devices().expect("devices").len(),
        relay_saw,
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
        under_duress.relay_saw, left.relay_saw,
        "the relay must see what it sees when the person leaves the screen \
         after confirming"
    );
}

// @internal
#[test]
fn a_duress_unlock_just_before_the_seed_leaves_sends_nothing_even_from_a_poll() {
    let ordinary = link(Codes::Confirmed, Between::Nothing, Step::Poll);
    assert!(
        ordinary.claims() >= 2 && ordinary.tablet == Some(Ok(1)),
        "without a duress unlock the poll sends the link response and parts; {ordinary:#?}"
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
        under_duress.relay_saw, left.relay_saw,
        "the relay must see what it sees when the person leaves the screen \
         while the codes show"
    );
}

// @internal
#[test]
fn a_duress_unlock_followed_by_a_normal_unlock_before_any_step_still_ends_the_link() {
    for step in [Step::Heartbeat, Step::Poll] {
        let outcome = link(Codes::Confirmed, Between::DuressThenNormalUnlock, step);
        assert_eq!(
            (
                &outcome.tablet,
                outcome.real_devices,
                outcome.link_session_held,
            ),
            (&None, 1, false),
            "vauchi/private#1538 ({step:?}): normal -> duress -> normal before any engine \
             step must still end the link session and send nothing; {outcome:#?}"
        );
    }
}
