// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Both device-link machines, real, against one broker.
//!
//! Everything else drives **one** machine and simulates its peer: the
//! `FakeBroker`s return a fixed code and an empty claim,
//! `a_whole_ceremony_runs_against_a_local_broker_with_no_relay` hand-mints
//! the joiner's claim and offers a literal `"b64-joiner-channel"`, and
//! `device_link_join_adopt_tests` runs the crypto dance directly without
//! either machine. So no test had observed the two machines agreeing with
//! each other until this file.
//!
//! Hardware is covered separately now: `device_link_live_device_tests`
//! joined a ceremony hosted by a Pixel 3a over Wi-Fi on 2026-09-06 and both
//! sides derived `711-629`. The Maestro flow still asserts only that QR
//! generation finishes
//! (`2026-08-14-two-device-linking-has-no-automatable-path`).
//!
//! The property that matters to a user is the confirmation code: both
//! devices show one, the human compares them, and a mismatch means abort.
//! Nothing asserted they agree until here.

#![cfg(feature = "network-http")]

use std::sync::OnceLock;

use vauchi_app::orchestrator::device_link_machine::{
    DeviceLinkInitiatorMachine, InitiatorEvent, InitiatorPhase,
};
use vauchi_app::orchestrator::device_link_responder_machine::{
    DeviceLinkResponderMachine, ResponderEvent,
};
use vauchi_core::api::{AuthMode, AuthSession};
use vauchi_core::exchange::DeviceLinkInitiator;
use vauchi_core::identity::{DeviceNumber, DeviceRegistry, Identity};

use crate::common::relay_like_broker::RelayLikeBroker;

// Completed links run every step at NOW: the tests are about both machines
// agreeing, and the expiry deadline has its own tests (vauchi/private#577).
const NOW: u64 = 1_800_000_000;
const TIMEOUT_SECS: u64 = 300;
// The timeout is not what these tests assert, and a loaded CI host has taken
// over 500 ms for a loopback connect.
const HOST_ANSWERS_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

fn test_normal() -> AuthSession {
    static SESSION: OnceLock<AuthSession> = OnceLock::new();
    *SESSION.get_or_init(|| AuthSession::fresh(AuthMode::Normal))
}

/// A real initiator for an identity that owns exactly one device.
fn initiator_for(display_name: &str, master_seed: [u8; 32]) -> (DeviceLinkInitiator, Identity) {
    let identity = Identity::from_device_link(
        master_seed,
        display_name.into(),
        DeviceNumber::first_device(),
        "Primary Device".into(),
        NOW,
    );
    let registry = DeviceRegistry::new(
        identity.device_info().to_registered(&master_seed),
        identity.signing_keypair(),
    );
    (
        DeviceLinkInitiator::new(master_seed, &identity, registry, NOW),
        identity,
    )
}

// @scenario: device_management :: two devices complete a link and agree on the code
#[test]
fn both_machines_complete_a_link_and_show_the_same_confirmation_code() {
    let master_seed = [0x5Au8; 32];
    let (initiator, _identity) = initiator_for("Alice", master_seed);
    let broker = RelayLikeBroker::new();

    let mut host = DeviceLinkInitiatorMachine::new(
        initiator,
        "alice-identity".to_string(),
        TIMEOUT_SECS,
        None,
        test_normal(),
    );

    // 1. The host publishes its offer and renders the QR.
    let first = host.advance(&broker, NOW, test_normal());
    assert!(
        matches!(first, InitiatorEvent::QrReady { .. }),
        "the host must publish an offer before a joiner can find it, got {first:?}"
    );
    let invitation = host
        .join_invitation()
        .expect("a QR-ready host must expose the invitation the joiner scans");

    // 2. The joiner scans it and posts its request.
    let mut joiner =
        DeviceLinkResponderMachine::new(invitation, "New Phone".to_string(), TIMEOUT_SECS)
            .expect("a freshly minted invitation must parse");

    let joiner_code = match joiner.advance(&broker, NOW) {
        ResponderEvent::RequestPosted { confirmation_code } => confirmation_code,
        other => panic!("expected RequestPosted, got {other:?}"),
    };

    // 3. The host picks the request up and shows its own code.
    let host_code = match host.advance(&broker, NOW, test_normal()) {
        InitiatorEvent::ConfirmationRequired {
            confirmation_code, ..
        } => confirmation_code,
        other => panic!("expected ConfirmationRequired, got {other:?}"),
    };

    // The whole point of the ceremony: the human compares two screens.
    assert_eq!(
        host_code, joiner_code,
        "both devices must show the same confirmation code — if they can \
         disagree, comparing them proves nothing and the ritual is theatre"
    );

    // 4. The user confirms on the host, which releases the response.
    let _ = host.confirm_manual(&broker, host_code, NOW, test_normal());
    let completed = host.advance(&broker, NOW, test_normal());
    assert!(
        matches!(completed, InitiatorEvent::Completed { .. }),
        "expected Completed after confirmation, got {completed:?}"
    );
    assert_eq!(host.phase(), InitiatorPhase::Completed);
    let after_a_mode_change = host.advance(&broker, NOW, AuthSession::fresh(AuthMode::Duress));
    assert_eq!(
        (after_a_mode_change, host.phase()),
        (InitiatorEvent::None, InitiatorPhase::Completed),
        "a completed link keeps its outcome when the auth mode changes afterwards"
    );

    // 5. The joiner collects the response it can actually decrypt.
    let ready = joiner.advance(&broker, NOW);
    assert!(
        matches!(ready, ResponderEvent::ResponseReady),
        "the joiner must decrypt the host's response, got {ready:?}"
    );

    let response = joiner
        .take_response()
        .expect("ResponseReady means a decrypted response is waiting");
    assert_eq!(
        response.master_seed(),
        &master_seed,
        "the joiner must end up holding the identity's master seed — this \
         is what makes it the same identity on a second device"
    );
    assert_eq!(response.display_name(), "Alice");
}

/// The same ceremony with no relay at all, over ADR-070's local
/// rendezvous. This only became possible once the joiner opened its
/// return channel through the broker: `SingleCeremonyRendezvous` answers
/// `UnknownCode` for a code nobody offered, so a self-minted channel was
/// unreachable there as well as at the relay.
// @scenario: device_management :: two devices link over a local rendezvous
#[test]
fn both_machines_complete_a_link_over_a_local_rendezvous() {
    use std::sync::Arc;
    use vauchi_app::orchestrator::local_rendezvous::{
        LocalDeviceLinkBroker, SingleCeremonyRendezvous,
    };

    let master_seed = [0x77u8; 32];
    let (initiator, _identity) = initiator_for("Alice", master_seed);
    let rendezvous = Arc::new(SingleCeremonyRendezvous::new());
    let host_broker = LocalDeviceLinkBroker::new("100001".to_string(), Arc::clone(&rendezvous));
    let joiner_broker = LocalDeviceLinkBroker::new("100002".to_string(), Arc::clone(&rendezvous));

    let mut host = DeviceLinkInitiatorMachine::new(
        initiator,
        "alice-identity".to_string(),
        TIMEOUT_SECS,
        None,
        test_normal(),
    );
    let _ = host.advance(&host_broker, NOW, test_normal());
    let invitation = host
        .join_invitation()
        .expect("a QR-ready host must expose an invitation");

    let mut joiner =
        DeviceLinkResponderMachine::new(invitation, "New Phone".to_string(), TIMEOUT_SECS)
            .expect("invitation parses");
    let joiner_code = match joiner.advance(&joiner_broker, NOW) {
        ResponderEvent::RequestPosted { confirmation_code } => confirmation_code,
        other => panic!("expected RequestPosted over the local rendezvous, got {other:?}"),
    };

    let host_code = match host.advance(&host_broker, NOW, test_normal()) {
        InitiatorEvent::ConfirmationRequired {
            confirmation_code, ..
        } => confirmation_code,
        other => panic!("expected ConfirmationRequired, got {other:?}"),
    };
    assert_eq!(host_code, joiner_code, "the codes must agree off-relay too");

    let _ = host.confirm_manual(&host_broker, host_code, NOW, test_normal());
    let completed = host.advance(&host_broker, NOW, test_normal());
    assert!(
        matches!(completed, InitiatorEvent::Completed { .. }),
        "expected Completed with no relay involved, got {completed:?}"
    );

    let ready = joiner.advance(&joiner_broker, NOW);
    assert!(
        matches!(ready, ResponderEvent::ResponseReady),
        "the joiner must decrypt the response off-relay, got {ready:?}"
    );
    assert_eq!(
        joiner
            .take_response()
            .expect("a ready joiner holds a response")
            .master_seed(),
        &master_seed
    );
}

/// The same ceremony again, but the joiner reaches the host **across a
/// socket** rather than sharing its rendezvous in-process. Everything
/// before this shared a `SingleCeremonyRendezvous` by `Arc`, so no test had
/// yet put a transport between the two machines — the wire format, the host
/// listener, and the joiner broker were each covered alone.
///
/// The host mints its own code here; only the initiator knows it in
/// advance, and the joiner learns the response channel through the
/// invitation exactly as it would from a scanned QR.
// @scenario: device_management :: two devices link over a local socket
#[test]
fn both_machines_complete_a_link_over_a_socket_with_no_relay() {
    use std::sync::Arc;
    use std::time::Duration;
    use vauchi_app::orchestrator::local_client::RemoteRendezvousBroker;
    use vauchi_app::orchestrator::local_listener::{ListenerRuntime, LocalRendezvousListener};
    use vauchi_app::orchestrator::local_rendezvous::{
        LocalDeviceLinkBroker, SingleCeremonyRendezvous,
    };
    use vauchi_core::monotonic::SystemMonotonicClock;
    use vauchi_core::rng::OsSecureRng;
    use vauchi_core::sleeper::SystemSleeper;

    let master_seed = [0x33u8; 32];
    let (initiator, _identity) = initiator_for("Alice", master_seed);

    // The host owns the rendezvous and also serves it on a socket.
    let rendezvous = Arc::new(SingleCeremonyRendezvous::new());
    let listener = LocalRendezvousListener::bind(
        Arc::clone(&rendezvous),
        ListenerRuntime {
            rng: OsSecureRng::shared(),
            clock: SystemMonotonicClock::shared(),
            sleeper: SystemSleeper::shared(),
        },
        Duration::from_secs(30),
        HOST_ANSWERS_TIMEOUT,
    )
    .expect("host binds");

    let host_broker = LocalDeviceLinkBroker::new("100001".to_string(), Arc::clone(&rendezvous));
    let joiner_broker =
        RemoteRendezvousBroker::new(listener.addr(), HOST_ANSWERS_TIMEOUT, HOST_ANSWERS_TIMEOUT);

    let mut host = DeviceLinkInitiatorMachine::new(
        initiator,
        "alice-identity".to_string(),
        TIMEOUT_SECS,
        None,
        test_normal(),
    );
    let _ = host.advance(&host_broker, NOW, test_normal());
    let invitation = host
        .join_invitation()
        .expect("a QR-ready host must expose an invitation");

    let mut joiner =
        DeviceLinkResponderMachine::new(invitation, "New Phone".to_string(), TIMEOUT_SECS)
            .expect("invitation parses");
    let joiner_code = match joiner.advance(&joiner_broker, NOW) {
        ResponderEvent::RequestPosted { confirmation_code } => confirmation_code,
        other => panic!("expected RequestPosted over the socket, got {other:?}"),
    };

    let host_code = match host.advance(&host_broker, NOW, test_normal()) {
        InitiatorEvent::ConfirmationRequired {
            confirmation_code, ..
        } => confirmation_code,
        other => panic!("expected ConfirmationRequired, got {other:?}"),
    };
    assert_eq!(
        host_code, joiner_code,
        "the codes must agree across a transport, not just in-process"
    );

    let _ = host.confirm_manual(&host_broker, host_code, NOW, test_normal());
    let completed = host.advance(&host_broker, NOW, test_normal());
    assert!(
        matches!(completed, InitiatorEvent::Completed { .. }),
        "expected Completed over the socket, got {completed:?}"
    );

    let ready = joiner.advance(&joiner_broker, NOW);
    assert!(
        matches!(ready, ResponderEvent::ResponseReady),
        "the joiner must decrypt the response received over the socket, got {ready:?}"
    );
    assert_eq!(
        joiner
            .take_response()
            .expect("a ready joiner holds a response")
            .master_seed(),
        &master_seed,
        "the seed must survive the whole ceremony over a real transport"
    );
}

/// The whole point of the invitation field: a joiner handed a local
/// address talks to the peer, and a joiner handed none still talks to the
/// relay. Routing is Core's call, never the shell's (ADR-021/066).
// @scenario: device_management :: an invitation routes the joiner to the peer
#[test]
fn a_local_invitation_routes_the_joiner_to_the_peer_not_the_relay() {
    use std::sync::Arc;
    use std::time::Duration;
    use vauchi_app::orchestrator::local_listener::{ListenerRuntime, LocalRendezvousListener};
    use vauchi_app::orchestrator::local_rendezvous::{
        LocalDeviceLinkBroker, SingleCeremonyRendezvous,
    };
    use vauchi_core::monotonic::SystemMonotonicClock;
    use vauchi_core::rng::OsSecureRng;
    use vauchi_core::sleeper::SystemSleeper;

    let master_seed = [0x21u8; 32];
    let (initiator, _identity) = initiator_for("Alice", master_seed);

    let rendezvous = Arc::new(SingleCeremonyRendezvous::new());
    let listener = LocalRendezvousListener::bind(
        Arc::clone(&rendezvous),
        ListenerRuntime {
            rng: OsSecureRng::shared(),
            clock: SystemMonotonicClock::shared(),
            sleeper: SystemSleeper::shared(),
        },
        Duration::from_secs(30),
        HOST_ANSWERS_TIMEOUT,
    )
    .expect("host binds");

    let host_broker = LocalDeviceLinkBroker::new("100001".to_string(), Arc::clone(&rendezvous));
    let mut host = DeviceLinkInitiatorMachine::new(
        initiator,
        "alice-identity".to_string(),
        TIMEOUT_SECS,
        None,
        test_normal(),
    );
    // Loopback stands in for the address a shell would report. The bind is
    // on `0.0.0.0`, and advertising that wildcard would hand the joiner an
    // address it cannot connect to.
    let advertised = format!("127.0.0.1:{}", listener.port());
    host.set_local_rendezvous(advertised.clone());
    let _ = host.advance(&host_broker, NOW, test_normal());

    let invitation = host.join_invitation().expect("invitation");
    assert_eq!(
        invitation.local_rendezvous.as_deref(),
        Some(advertised.as_str()),
        "a hosting initiator must advertise where it is listening"
    );

    // The URL is what actually crosses to the other device, so the address
    // has to survive encoding — not just live in the struct.
    let scanned = vauchi_core::exchange::DeviceLinkJoinInvitation::parse_url(&invitation.to_url())
        .expect("the joiner parses what it scanned");
    assert_eq!(
        scanned.local_rendezvous, invitation.local_rendezvous,
        "the address must survive the QR round trip"
    );
    assert_eq!(
        scanned.relay_url, None,
        "a peer-hosted ceremony names no relay"
    );
}

// @scenario: device_management :: a joiner that never confirms cannot obtain the seed
#[test]
fn the_joiner_gets_nothing_until_the_user_confirms_on_the_host() {
    let (initiator, _identity) = initiator_for("Alice", [0x5Au8; 32]);
    let broker = RelayLikeBroker::new();
    let mut host = DeviceLinkInitiatorMachine::new(
        initiator,
        "alice-identity".to_string(),
        TIMEOUT_SECS,
        None,
        test_normal(),
    );

    let _ = host.advance(&broker, NOW, test_normal());
    let invitation = host.join_invitation().expect("invitation");
    let mut joiner =
        DeviceLinkResponderMachine::new(invitation, "New Phone".to_string(), TIMEOUT_SECS)
            .expect("invitation parses");

    let _ = joiner.advance(&broker, NOW + 1);
    let _ = host.advance(&broker, NOW + 2, test_normal()); // ConfirmationRequired — not confirmed

    // Poll the joiner without the host ever confirming.
    let stalled = joiner.advance(&broker, NOW + 3);
    assert!(
        matches!(stalled, ResponderEvent::None),
        "without confirmation there is nothing to collect, got {stalled:?}"
    );
    assert!(
        joiner.take_response().is_none(),
        "proximity confirmation is what gates the master seed (ADR-035); a \
         joiner that skipped it must hold nothing"
    );
}

/// A joiner naming itself after a device already in the registry used to get
/// the codes compared and confirmed, and only then refused, as a generic
/// failure: the user was never told to pick another name
/// (vauchi/private#671).
// @internal
#[test]
fn a_joiner_named_like_a_linked_device_is_refused_before_any_code_is_shown() {
    let (initiator, identity) = initiator_for("Alice", [0x5Au8; 32]);
    let taken_name = identity.device_info().device_name().to_string();
    let broker = RelayLikeBroker::new();
    let mut host = DeviceLinkInitiatorMachine::new(
        initiator,
        "alice-identity".to_string(),
        TIMEOUT_SECS,
        None,
        test_normal(),
    );

    let _ = host.advance(&broker, NOW, test_normal());
    let invitation = host.join_invitation().expect("invitation");
    let mut joiner = DeviceLinkResponderMachine::new(invitation, taken_name, TIMEOUT_SECS)
        .expect("invitation parses");
    let _ = joiner.advance(&broker, NOW + 1);

    let refused = host.advance(&broker, NOW + 2, test_normal());
    assert!(
        matches!(&refused, InitiatorEvent::Failed { reason } if reason == "device_name_taken"),
        "the host must refuse a taken name before the codes are compared, with \
         a reason the screen can explain; got {refused:?}"
    );
    assert_eq!(host.phase(), InitiatorPhase::Failed);
}

/// A device linked after the owner exchanged with someone and filled in
/// their card receives those contacts and entries in the link response;
/// they predate it in the registry, so device sync never journals them
/// for it (vauchi/private#658, rig run 2026-10-12).
// @internal
#[test]
fn a_device_linked_after_contacts_exist_receives_them_with_the_own_card() {
    use vauchi_app::orchestrator::device_link_machine::DeviceLinkPersistence;
    use vauchi_core::api::{Vauchi, VauchiConfig};
    use vauchi_core::contact::Contact;
    use vauchi_core::contact_card::{ContactCard, ContactField, FieldType};
    use vauchi_core::crypto::SymmetricKey;
    use vauchi_core::sync::DeviceSyncPayload;

    // The initiator stamps its invitation with the real clock.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let dir = tempfile::tempdir().unwrap();
    let storage_path = dir.path().join("vauchi.db");
    let storage_key = SymmetricKey::generate();
    let mut vauchi = Vauchi::new(
        VauchiConfig::with_storage_path(&storage_path).with_storage_key(storage_key.clone()),
    )
    .unwrap();
    vauchi.create_identity("Alice").unwrap();
    vauchi
        .add_contact(Contact::from_exchange(
            [0x42u8; 32],
            ContactCard::new("Bob"),
            SymmetricKey::generate(),
            now,
        ))
        .unwrap();
    vauchi
        .add_own_field(ContactField::new(FieldType::Phone, "Phone", "5550301", now))
        .unwrap();
    let initiator = vauchi.device_link_initiator().unwrap();
    let broker = RelayLikeBroker::new();
    let mut host = DeviceLinkInitiatorMachine::new(
        initiator,
        "alice-identity".to_string(),
        TIMEOUT_SECS,
        Some(DeviceLinkPersistence {
            storage_path,
            storage_key,
        }),
        test_normal(),
    );
    assert!(matches!(
        host.advance(&broker, now, test_normal()),
        InitiatorEvent::QrReady { .. }
    ));
    let mut joiner = DeviceLinkResponderMachine::new(
        host.join_invitation().unwrap(),
        "AliceS7".to_string(),
        TIMEOUT_SECS,
    )
    .unwrap();
    let ResponderEvent::RequestPosted { confirmation_code } = joiner.advance(&broker, now) else {
        panic!("expected RequestPosted");
    };
    assert!(matches!(
        host.advance(&broker, now, test_normal()),
        InitiatorEvent::ConfirmationRequired { .. }
    ));
    let _ = host.confirm_manual(&broker, confirmation_code, now, test_normal());
    let completed = host.advance(&broker, now, test_normal());
    assert!(
        matches!(completed, InitiatorEvent::Completed { .. }),
        "{completed:?}"
    );
    assert!(matches!(
        joiner.advance(&broker, now),
        ResponderEvent::ResponseReady
    ));

    let response = joiner.take_response().unwrap();
    let payload = DeviceSyncPayload::from_json(response.sync_payload_json())
        .expect("the link response carries a sync payload");
    let names: Vec<&str> = payload
        .contacts
        .iter()
        .map(|contact| contact.display_name.as_str())
        .collect();
    assert_eq!(names, vec!["Bob"]);
    let own_card: ContactCard = serde_json::from_str(&payload.own_card_json).unwrap();
    let values: Vec<&str> = own_card.fields().iter().map(|f| f.value()).collect();
    assert_eq!(values, vec!["5550301"]);
}

/// The host ending the ceremony told the joiner nothing: it polled until
/// the QR expired and then blamed the QR (vauchi/private#780).
// @internal
#[test]
fn a_joiner_learns_the_host_declined_on_its_next_poll() {
    let (initiator, _identity) = initiator_for("Alice", [0x5Au8; 32]);
    let broker = RelayLikeBroker::new();
    let mut host = DeviceLinkInitiatorMachine::new(
        initiator,
        "alice-identity".to_string(),
        TIMEOUT_SECS,
        None,
        test_normal(),
    );
    let _ = host.advance(&broker, NOW, test_normal());
    let invitation = host.join_invitation().expect("invitation");
    let mut joiner =
        DeviceLinkResponderMachine::new(invitation, "New Phone".to_string(), TIMEOUT_SECS)
            .expect("invitation parses");
    let _ = joiner.advance(&broker, NOW + 1);
    let _ = host.advance(&broker, NOW + 2, test_normal());

    let _ = host.deny(&broker);
    let _ = host.advance(&broker, NOW + 3, test_normal());

    let told = joiner.advance(&broker, NOW + 4);
    assert!(
        matches!(&told, ResponderEvent::Failed { reason } if reason == "user_denied"),
        "the joiner must learn the host declined, not wait for the QR; got {told:?}"
    );
    let _ = host.advance(&broker, NOW + 5, AuthSession::fresh(AuthMode::Duress));
    assert_eq!(
        host.phase(),
        InitiatorPhase::Failed,
        "a declined link keeps its outcome when the auth mode changes afterwards"
    );
}

// @internal
#[test]
fn a_joiner_learns_the_host_stopped_waiting_for_confirmation() {
    let (initiator, _identity) = initiator_for("Alice", [0x5Au8; 32]);
    let broker = RelayLikeBroker::new();
    let mut host = DeviceLinkInitiatorMachine::new(
        initiator,
        "alice-identity".to_string(),
        TIMEOUT_SECS,
        None,
        test_normal(),
    );
    let _ = host.advance(&broker, NOW, test_normal());
    let invitation = host.join_invitation().expect("invitation");
    let mut joiner =
        DeviceLinkResponderMachine::new(invitation, "New Phone".to_string(), TIMEOUT_SECS)
            .expect("invitation parses");
    let _ = joiner.advance(&broker, NOW + 1);
    let _ = host.advance(&broker, NOW + 2, test_normal());

    let timed_out = host.advance(&broker, NOW + 2 + 61, test_normal());
    assert!(
        matches!(&timed_out, InitiatorEvent::Failed { reason } if reason == "user_confirm_timeout"),
        "the host's own confirmation window must end the ceremony; got {timed_out:?}"
    );

    let told = joiner.advance(&broker, NOW + 2 + 62);
    assert!(
        matches!(&told, ResponderEvent::Failed { reason } if reason == "user_confirm_timeout"),
        "the joiner must learn the host stopped waiting; got {told:?}"
    );
}

// @internal
#[test]
fn a_joiner_learns_its_name_is_already_linked() {
    let (initiator, identity) = initiator_for("Alice", [0x5Au8; 32]);
    let taken_name = identity.device_info().device_name().to_string();
    let broker = RelayLikeBroker::new();
    let mut host = DeviceLinkInitiatorMachine::new(
        initiator,
        "alice-identity".to_string(),
        TIMEOUT_SECS,
        None,
        test_normal(),
    );
    let _ = host.advance(&broker, NOW, test_normal());
    let invitation = host.join_invitation().expect("invitation");
    let mut joiner = DeviceLinkResponderMachine::new(invitation, taken_name, TIMEOUT_SECS)
        .expect("invitation parses");
    let _ = joiner.advance(&broker, NOW + 1);
    let _ = host.advance(&broker, NOW + 2, test_normal());

    let told = joiner.advance(&broker, NOW + 3);
    assert!(
        matches!(&told, ResponderEvent::Failed { reason } if reason == "device_name_taken"),
        "the joiner must learn its name is taken, so it can pick another; got {told:?}"
    );
}

/// A refusal travels the same return channel off-relay (ADR-070).
// @internal
#[test]
fn a_joiner_learns_the_host_declined_over_a_local_rendezvous() {
    use std::sync::Arc;
    use vauchi_app::orchestrator::local_rendezvous::{
        LocalDeviceLinkBroker, SingleCeremonyRendezvous,
    };

    let (initiator, _identity) = initiator_for("Alice", [0x77u8; 32]);
    let rendezvous = Arc::new(SingleCeremonyRendezvous::new());
    let host_broker = LocalDeviceLinkBroker::new("100001".to_string(), Arc::clone(&rendezvous));
    let joiner_broker = LocalDeviceLinkBroker::new("100002".to_string(), Arc::clone(&rendezvous));
    let mut host = DeviceLinkInitiatorMachine::new(
        initiator,
        "alice-identity".to_string(),
        TIMEOUT_SECS,
        None,
        test_normal(),
    );
    let _ = host.advance(&host_broker, NOW, test_normal());
    let invitation = host.join_invitation().expect("invitation");
    let mut joiner =
        DeviceLinkResponderMachine::new(invitation, "New Phone".to_string(), TIMEOUT_SECS)
            .expect("invitation parses");
    let _ = joiner.advance(&joiner_broker, NOW);
    let _ = host.advance(&host_broker, NOW, test_normal());

    let _ = host.deny(&host_broker);

    let told = joiner.advance(&joiner_broker, NOW + 1);
    assert!(
        matches!(&told, ResponderEvent::Failed { reason } if reason == "user_denied"),
        "the refusal must reach the joiner off-relay too; got {told:?}"
    );
}

/// Leaving the linking screen on the host ends the ceremony too.
// @internal
#[test]
fn a_joiner_learns_the_host_left_the_ceremony() {
    let (initiator, _identity) = initiator_for("Alice", [0x5Au8; 32]);
    let broker = RelayLikeBroker::new();
    let mut host = DeviceLinkInitiatorMachine::new(
        initiator,
        "alice-identity".to_string(),
        TIMEOUT_SECS,
        None,
        test_normal(),
    );
    let _ = host.advance(&broker, NOW, test_normal());
    let invitation = host.join_invitation().expect("invitation");
    let mut joiner =
        DeviceLinkResponderMachine::new(invitation, "New Phone".to_string(), TIMEOUT_SECS)
            .expect("invitation parses");
    let _ = joiner.advance(&broker, NOW + 1);
    let _ = host.advance(&broker, NOW + 2, test_normal());

    let _ = host.cancel(&broker);

    let told = joiner.advance(&broker, NOW + 3);
    assert!(
        matches!(&told, ResponderEvent::Failed { reason } if reason == "cancelled"),
        "the joiner must learn the host left; got {told:?}"
    );
}

// @internal
#[test]
fn confirm_manual_with_stale_auth_session_cancels_without_finalizing() {
    let (initiator, _identity) = initiator_for("Alice", [0x5Au8; 32]);
    let broker = RelayLikeBroker::new();
    let original = AuthSession::fresh(AuthMode::Normal);
    let after_roundtrip = AuthSession::fresh(AuthMode::Normal);
    assert_ne!(original, after_roundtrip);

    let mut host = DeviceLinkInitiatorMachine::new(
        initiator,
        "alice-identity".to_string(),
        TIMEOUT_SECS,
        None,
        original,
    );
    let _ = host.advance(&broker, NOW, original);
    let invitation = host.join_invitation().expect("invitation");
    let mut joiner =
        DeviceLinkResponderMachine::new(invitation, "New Phone".to_string(), TIMEOUT_SECS)
            .expect("invitation parses");
    let _ = joiner.advance(&broker, NOW + 1);
    let code = match host.advance(&broker, NOW + 2, original) {
        InitiatorEvent::ConfirmationRequired {
            confirmation_code, ..
        } => confirmation_code,
        other => panic!("expected ConfirmationRequired, got {other:?}"),
    };

    let _ = host.confirm_manual(&broker, code, NOW + 3, after_roundtrip);
    assert_eq!(
        host.phase(),
        InitiatorPhase::Cancelled,
        "confirm_manual under a different AuthSession must cancel without staging Finalizing"
    );
    assert_eq!(
        host.advance(&broker, NOW + 4, after_roundtrip),
        InitiatorEvent::None
    );
    assert_eq!(host.phase(), InitiatorPhase::Cancelled);
    let told = joiner.advance(&broker, NOW + 5);
    assert!(
        matches!(&told, ResponderEvent::Failed { reason } if reason == "cancelled"),
        "stale confirm_manual must tell the joiner the ceremony was cancelled; got {told:?}"
    );
}
