// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The QR legs of the in-person hand-back, through the app engine
//! (vauchi/private#796, P33): who is offered it and what a scan may do.

use base64::Engine as _;
use vauchi_app::i18n::{Locale, get_string};
use vauchi_app::ui::{ActionResult, AppEngine, AppScreen, Component, UserAction, WorkflowEngine};
use vauchi_core::api::AuthMode;
use vauchi_core::platform::BleLinkDirection;
use vauchi_core::{Command, Event, Vauchi};

use crate::common::app_engine_helpers::for_the_hardware;
use crate::common::lost_phone::{alice_pk_hex, lost};

const HAND_BACK: &str = "hand_back";

fn action_ids(engine: &AppEngine) -> Vec<String> {
    engine
        .current_screen()
        .contextual_actions
        .into_iter()
        .map(|action| action.id)
        .collect()
}

fn press(engine: &mut AppEngine, action_id: &str) -> ActionResult {
    engine.handle_action(UserAction::ActionPressed {
        action_id: action_id.into(),
    })
}

fn at_confirm_screen(guardian: Vauchi, claim: &str) -> AppEngine {
    let mut engine = AppEngine::new(guardian);
    engine.navigate_to(AppScreen::RecoveryHelp);
    let _ = press(&mut engine, "vouch");
    engine
        .dispatch(Event::QrScanned { data: claim.into() })
        .unwrap();
    engine
}

fn shows_a_qr(engine: &AppEngine) -> bool {
    engine
        .current_screen()
        .components
        .iter()
        .any(|component| matches!(component, Component::QrCode { .. }))
}

// @internal — DC-01: camera bytes are untrusted; a bad scan is refused and changes nothing.
#[test]
fn a_scan_that_is_no_share_is_refused_and_changes_nothing() {
    let owner = lost();
    let phone = Vauchi::in_memory().unwrap();
    let claim = phone.begin_recovery(&alice_pk_hex(&owner)).unwrap();
    let mut engine = AppEngine::new(phone);
    engine.initial_commands().unwrap();
    let base64 = base64::engine::general_purpose::STANDARD;
    let refusal = get_string(Locale::ENGLISH, "recovery.hand_back_share_refused");

    for scanned in [
        String::new(),
        "not base64 !!".to_owned(),
        "\u{0}\u{202e}".to_owned(),
        claim,
        base64.encode([0u8; 100]),
        "A".repeat(100_000),
    ] {
        let commands = engine.dispatch(Event::QrScanned { data: scanned }).unwrap();

        assert!(serde_json::to_string(&commands).unwrap().contains(&refusal));
        assert_eq!(engine.current_app_screen(), &AppScreen::Recovery);
        let status = engine.vauchi().hand_back_restore_status().unwrap();
        assert_eq!(status.unwrap().handed_back, 0);
        assert!(!engine.vauchi().has_identity());
    }
}

// @internal — P33: only a guardian keeping the owner's backup can hand one back.
#[test]
fn only_a_guardian_keeping_the_backup_is_offered_the_hand_back() {
    let mut owner = lost();
    let phone = Vauchi::in_memory().unwrap();
    let claim = phone.begin_recovery(&alice_pk_hex(&owner)).unwrap();

    let guardian = at_confirm_screen(owner.guardians.remove(0).into_vauchi(), &claim);
    assert_eq!(action_ids(&guardian).first().unwrap(), HAND_BACK);

    let contact = at_confirm_screen(owner.dave.into_vauchi(), &claim);
    assert!(!action_ids(&contact).contains(&HAND_BACK.to_owned()));
    assert!(action_ids(&contact).contains(&"create_voucher".to_owned()));
}

// @internal — ADR-032: a duress session looks like a guardian that keeps nothing.
#[test]
fn a_duress_session_is_not_offered_the_hand_back() {
    let mut owner = lost();
    let phone = Vauchi::in_memory().unwrap();
    let claim = phone.begin_recovery(&alice_pk_hex(&owner)).unwrap();
    let mut guardian = owner.guardians.remove(0).into_vauchi();
    guardian.setup_app_password("normal-pin").unwrap();
    guardian
        .setup_duress_pin_with_biometric_unlock("112233")
        .unwrap();
    assert_eq!(guardian.authenticate("112233").unwrap(), AuthMode::Duress);
    let parsed = guardian.parse_recovery_claim_b64(&claim).unwrap();

    assert!(!guardian.keeps_backup_of(&parsed).unwrap());
}

// @internal — P33: the hand-back asks for the session PIN first, as vouching does.
#[test]
fn the_hand_back_waits_for_the_session_pin() {
    let mut owner = lost();
    let phone = Vauchi::in_memory().unwrap();
    let claim = phone.begin_recovery(&alice_pk_hex(&owner)).unwrap();
    let mut guardian = owner.guardians.remove(0).into_vauchi();
    guardian.setup_app_password("app-password-123").unwrap();
    assert_eq!(
        guardian.authenticate("app-password-123").unwrap(),
        AuthMode::Normal
    );
    let mut engine = at_confirm_screen(guardian, &claim);

    let _ = press(&mut engine, HAND_BACK);

    assert!(!shows_a_qr(&engine), "no share before the PIN");
    assert!(!action_ids(&engine).contains(&HAND_BACK.to_owned()));
}

/// What happens while a guardian's hand-back advertises.
#[derive(Clone, Copy, Debug)]
enum Change {
    DuressUnlock,
    LeaveTheScreen,
}

/// What the shells are told from the change on, while the phone connects
/// and its link reports ready.
struct AfterTheChange {
    /// The commands for the radio.
    radio: Vec<Command>,
    /// The delays of the wakeups asked for.
    wakeups: Vec<u32>,
    /// How far off the next sync of the profile in front is, in a build
    /// that syncs.
    sync_due_in: Option<std::time::Duration>,
    /// Whether the display still shows the share after the heartbeat that
    /// follows the change: the last surface sent carries it, or none was
    /// sent and the one shown before stays.
    shows_the_share: bool,
    screen: AppScreen,
    can_go_back: bool,
}

const GUARDIAN_PIN: &str = "app-password-123";
const GUARDIAN_DURESS_PIN: &str = "112233";

/// A guardian with an app PIN and a duress PIN, showing a hand-back's
/// share in the normal mode; returns the share too.
fn guardian_sharing() -> (AppEngine, String) {
    let mut owner = lost();
    let phone = Vauchi::in_memory().unwrap();
    let claim = phone.begin_recovery(&alice_pk_hex(&owner)).unwrap();
    let mut guardian = owner.guardians.remove(0).into_vauchi();
    guardian.setup_app_password(GUARDIAN_PIN).unwrap();
    guardian
        .setup_duress_pin_with_biometric_unlock(GUARDIAN_DURESS_PIN)
        .unwrap();
    assert_eq!(
        guardian.authenticate(GUARDIAN_PIN).unwrap(),
        AuthMode::Normal
    );
    let mut engine = at_confirm_screen(guardian, &claim);
    let _ = press(&mut engine, HAND_BACK);
    let _ = engine.handle_action(UserAction::TextChanged {
        component_id: "pin".into(),
        value: GUARDIAN_PIN.into(),
    });
    let _ = press(&mut engine, "confirm_pin");
    let share = engine
        .current_screen()
        .components
        .into_iter()
        .find_map(|component| match component {
            Component::QrCode { data, .. } => Some(data),
            _ => None,
        })
        .expect("the hand-back shows its share");
    (engine, share)
}

fn hand_back_then(change: Change) -> AfterTheChange {
    let (mut engine, share) = guardian_sharing();
    let _ = engine.dispatch(Event::WakeupFired).unwrap();
    let shown = engine.initial_commands().unwrap();
    let (surface_id, back) = shown
        .iter()
        .rev()
        .find_map(|command| match command {
            Command::SetContextBar {
                surface_id, bar, ..
            } => bar
                .back
                .as_ref()
                .map(|back| (surface_id.clone(), back.interaction_id.clone())),
            _ => None,
        })
        .expect("the hand-back offers Back");

    let mut sent = match change {
        Change::DuressUnlock => {
            assert_eq!(
                engine
                    .vauchi_mut()
                    .authenticate(GUARDIAN_DURESS_PIN)
                    .unwrap(),
                AuthMode::Duress
            );
            Vec::new()
        }
        Change::LeaveTheScreen => engine
            .dispatch(Event::ActionActivated {
                surface_id,
                interaction_id: back,
            })
            .unwrap(),
    };
    sent.extend(engine.dispatch(Event::WakeupFired).unwrap());
    let last_surface = sent
        .iter()
        .rev()
        .find(|command| matches!(command, Command::ReplaceSurface { .. }));
    let shows_the_share =
        last_surface.is_none_or(|surface| format!("{surface:?}").contains(&share));
    let link = "phone-link".to_string();
    let events = [
        Event::BleConnected {
            device_id: link.clone(),
            direction: BleLinkDirection::Inbound,
        },
        Event::BleGattReady { device_id: link },
    ];
    sent.extend(
        events
            .into_iter()
            .flat_map(|event| engine.dispatch(event).unwrap()),
    );
    let (radio, wakeups) = for_the_hardware(sent);
    AfterTheChange {
        radio,
        wakeups,
        sync_due_in: sync_due_in(&engine),
        shows_the_share,
        screen: engine.current_app_screen().clone(),
        can_go_back: engine.can_go_back(),
    }
}

#[cfg(feature = "network-http")]
fn sync_due_in(engine: &AppEngine) -> Option<std::time::Duration> {
    engine.vauchi().time_until_sync_due()
}

#[cfg(not(feature = "network-http"))]
fn sync_due_in(_: &AppEngine) -> Option<std::time::Duration> {
    None
}

// @internal — ADR-080, vauchi/private#1536: a duress session looks like a guardian that keeps nothing.
#[test]
fn a_duress_unlock_ends_a_hand_back_as_leaving_its_screen_does() {
    let left = hand_back_then(Change::LeaveTheScreen);
    assert_eq!(
        (&left.radio, left.shows_the_share),
        (&vec![Command::BleStopAdvertising], false),
        "leaving the screen stops advertising, writes nothing and takes the \
         share off the display"
    );

    let under_duress = hand_back_then(Change::DuressUnlock);

    assert_eq!(
        (
            &under_duress.radio,
            under_duress.shows_the_share,
            &under_duress.screen,
            under_duress.can_go_back,
        ),
        (&left.radio, false, &AppScreen::MyInfo, false),
        "a duress unlock must end the hand-back before a piece leaves, leave \
         RecoveryHelp for My Info with back history cleared, and emit the same \
         radio commands as leaving the screen"
    );
    // Only a build with `network-http` schedules syncs; without it both
    // profiles ask for the idle beat. The heartbeat's sync could not reach a
    // gateway, and a failure waits for the next tick (vauchi/private#1625).
    // The app is open, so it wakes on the 30 s beat at the latest.
    let due_in = left.sync_due_in.map_or(30_000, |due| due.as_millis());
    let wakes_in = due_in.min(30_000);
    assert!(
        matches!(left.wakeups.as_slice(), [wakeup] if (wakes_in..=(wakes_in + 1_000).min(30_000)).contains(&u128::from(*wakeup))),
        "the open app wakes when its next sync is due, in {due_in} ms, or on the 30 s beat if that comes first: {:?}",
        left.wakeups
    );
    assert_eq!(
        under_duress.wakeups,
        vec![30_000],
        "the next wakeup follows the profile in front, not the hand-back: \
         the mask has no one to sync with"
    );
}

// @internal — vauchi/private#1536: an entry that can advance the hand-back checks the mode first.
#[test]
fn after_a_duress_unlock_a_hardware_event_reaches_no_hand_back() {
    let (mut engine, _) = guardian_sharing();
    let _ = engine.drain_pending_commands();
    assert_eq!(
        engine
            .vauchi_mut()
            .authenticate(GUARDIAN_DURESS_PIN)
            .unwrap(),
        AuthMode::Duress
    );

    let link = "phone-link".to_string();
    let _ = engine.handle_hardware_event(Event::BleConnected {
        device_id: link.clone(),
        direction: BleLinkDirection::Inbound,
    });
    let _ = engine.handle_hardware_event(Event::BleGattReady { device_id: link });
    let (radio, _) = for_the_hardware(engine.drain_pending_commands());

    assert_eq!(
        radio,
        [Command::BleStopAdvertising],
        "the hand-back ends before the phone's link reaches it, and no piece \
         is written"
    );
}
