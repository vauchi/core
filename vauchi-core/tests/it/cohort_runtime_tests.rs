// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Feature: sync_updates.feature — actual facade traffic carries projected cards.
#![cfg(all(feature = "network-http", feature = "notice-core"))]

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use vauchi_core::Contact;
use vauchi_core::api::{Vauchi, VauchiConfig};
use vauchi_core::card::{ContactCard, ContactField, FieldType};
use vauchi_core::clock::FakeClock;
use vauchi_core::crypto::{DoubleRatchetState, SymmetricKey, X25519KeyPair};
use vauchi_core::monotonic::FakeMonotonicClock;
use vauchi_core::network::OhttpClient;
use vauchi_core::notice::card::SignedCard;
use vauchi_core::notice::pairing::open_directions;
use vauchi_core::notice::publish::Pending;
use vauchi_core::notice::session::FAST;
use vauchi_core::rng::OsSecureRng;
use vauchi_core::sleeper::FakeSleeper;
use vauchi_core::sync::registry_activation::ActivationState;
use vauchi_protocol::ohttp_key::window_of;

use crate::common::mock_relay::MockRelay;
use crate::common::request_limit::TestRequestLimit as _;
use crate::common::signed_gateway::{NOW, SignedGateway};

struct Meeting {
    alice: Vauchi,
    bob: Vauchi,
    gateway: MockRelay,
    application: MockRelay,
    _directory: tempfile::TempDir,
    recipient: Recipient,
    config: VauchiConfig,
    bob_config: VauchiConfig,
    clock: Arc<FakeClock>,
    monotonic: Arc<FakeMonotonicClock>,
}

struct Recipient {
    receiver: vauchi_core::notice::direction::Receiver,
    owner: [u8; 32],
    device: [u8; 32],
    signing: [u8; 32],
}

fn meeting() -> Meeting {
    let gateway = MockRelay::start();
    gateway.enable_ohttp_gateway(&SignedGateway::new(0x41), window_of(NOW));
    gateway.answer_ohttp_action("cohort_register", serde_json::json!({"status": "ok"}));
    gateway.answer_ohttp_action(
        "cohort_write",
        serde_json::json!({"status": "ok", "written": "stored"}),
    );
    let application = MockRelay::start();
    let directory = tempfile::tempdir().unwrap();
    let clock = Arc::new(FakeClock::new(
        SystemTime::UNIX_EPOCH + Duration::from_secs(NOW),
    ));
    let config = VauchiConfig::with_storage_path(directory.path().join("profile.db"))
        .with_storage_key(SymmetricKey::generate())
        .with_relay_url(application.url())
        .with_ohttp_relay_url(gateway.url())
        .with_test_request_limit();
    let monotonic = Arc::new(FakeMonotonicClock::new());
    let mut alice = Vauchi::new_with(config.clone(), clock.clone(), OsSecureRng::shared(), None)
        .unwrap()
        .with_monotonic(monotonic.clone())
        .with_sleeper(Arc::new(FakeSleeper::new()));
    alice.create_identity("Alice").unwrap();
    alice.set_ohttp_key_for_testing(OhttpClient::new(gateway.ohttp_key_config()).unwrap());
    let bob_config = VauchiConfig::with_storage_path(directory.path().join("bob.db"))
        .with_storage_key(SymmetricKey::generate())
        .with_relay_url(application.url())
        .with_ohttp_relay_url(gateway.url())
        .with_test_request_limit();
    let mut bob = Vauchi::new_with(
        bob_config.clone(),
        clock.clone(),
        OsSecureRng::shared(),
        None,
    )
    .unwrap()
    .with_monotonic(monotonic.clone())
    .with_sleeper(Arc::new(FakeSleeper::new()));
    bob.create_identity("Bob").unwrap();
    bob.set_ohttp_key_for_testing(OhttpClient::new(gateway.ohttp_key_config()).unwrap());

    let mut card = ContactCard::new("Alice");
    let visible = ContactField::new(FieldType::Email, "Email", "v@e.co", NOW);
    let visible_id = visible.id().to_owned();
    let hidden = ContactField::new(FieldType::Email, "Private", "do-not-share@example.org", NOW);
    let hidden_id = hidden.id().to_owned();
    card.add_field(visible).unwrap();
    card.add_field(hidden).unwrap();
    card.field_visibility_mut().set_everyone(&visible_id);
    card.field_visibility_mut().set_nobody(&hidden_id);
    card.update_field_note(&visible_id, Some("private-owner-note".into()))
        .unwrap();
    alice.update_own_card(&card).unwrap();
    alice.cohort_exchange_session(&card).unwrap();
    bob.cohort_exchange_session(&ContactCard::new("Bob"))
        .unwrap();
    let shared = SymmetricKey::generate();
    let contact = Contact::from_exchange(
        *bob.identity().unwrap().signing_public_key(),
        ContactCard::new("Bob"),
        shared.clone(),
        NOW,
    );
    let bob_dh = X25519KeyPair::generate();
    let ratchet = DoubleRatchetState::initialize_initiator(&shared, *bob_dh.public_key()).unwrap();
    let registry = bob.own_registry_broadcast(bob.identity().unwrap()).unwrap();
    assert!(
        !alice
            .save_exchanged_cohort_contact(&contact, &ratchet, true, &registry, true)
            .unwrap()
    );
    assert_ne!(
        alice
            .storage()
            .registry_activation()
            .load_activation(contact.id())
            .unwrap()
            .map(|tracker| tracker.state()),
        Some(ActivationState::Active)
    );
    let alice_contact = Contact::from_exchange(
        *alice.identity().unwrap().signing_public_key(),
        ContactCard::new("Old Alice"),
        shared.clone(),
        NOW,
    );
    let registry = alice
        .own_registry_broadcast(alice.identity().unwrap())
        .unwrap();
    assert!(
        !bob.save_exchanged_cohort_contact(
            &alice_contact,
            &DoubleRatchetState::initialize_responder(&shared, bob_dh),
            false,
            &registry,
            true,
        )
        .unwrap()
    );

    let identity = alice.identity().unwrap();
    let owner = *identity.signing_public_key();
    let device = *identity.device_id();
    let signing = *alice
        .storage()
        .device()
        .load_or_create_device_signing_key(identity)
        .unwrap()
        .public_key()
        .as_bytes();
    let (_, receiver) = open_directions(
        shared.as_bytes(),
        bob.identity().unwrap().device_info().exchange_keypair(),
        identity.device_info().exchange_public_key(),
        NOW,
    );
    Meeting {
        alice,
        bob,
        gateway,
        application,
        _directory: directory,
        recipient: Recipient {
            receiver,
            owner,
            device,
            signing,
        },
        config,
        bob_config,
        clock,
        monotonic,
    }
}

impl Recipient {
    fn assert_publication(
        &mut self,
        gateway: &MockRelay,
        start: usize,
        now: u64,
        revision: u32,
        value: &str,
    ) -> ContactCard {
        let requests: Vec<serde_json::Value> = gateway
            .ohttp_inner_requests()
            .iter()
            .map(|bytes| serde_json::from_slice(bytes).unwrap())
            .collect();
        let actions: Vec<_> = requests
            .iter()
            .map(|request| request["action"].as_str().unwrap())
            .collect();
        assert!(
            actions.iter().all(|action| matches!(
                *action,
                "cohort_register" | "cohort_write" | "cohort_batch" | "cohort_chunk" | "health"
            )),
            "retired transport observed: {actions:?}"
        );
        let writes: Vec<_> = requests
            .iter()
            .skip(start)
            .filter(|request| request["action"] == "cohort_write")
            .collect();
        assert_eq!(writes.len(), FAST.notices + FAST.contents);
        let mut notices = Vec::new();
        let mut contents = Vec::new();
        for request in writes {
            assert_eq!(request["cohort"], 1);
            assert_eq!(request["device"], STANDARD.encode(self.device));
            let bytes = STANDARD
                .decode(request["record"].as_str().unwrap())
                .unwrap();
            match request["class"].as_str() {
                Some("notice") => notices.push(<[u8; 96]>::try_from(bytes).unwrap()),
                Some("content") => contents.push(<[u8; 576]>::try_from(bytes).unwrap()),
                other => panic!("unexpected class: {other:?}"),
            }
        }
        let mut pending = Pending::default();
        for update in self.receiver.read(&notices, now) {
            pending.note(&update.update_key, &update.commitment, now);
        }
        assert_eq!(self.receiver.alarms().len(), 0);
        let verify =
            |body: &[u8]| SignedCard::verify(body, &self.owner, &self.device, &self.signing);
        let installed = pending.read(&contents, now, |body| verify(body).is_ok());
        assert_eq!(
            installed.len(),
            1,
            "the facade must publish a real authenticated body, not only cover"
        );
        let verified = verify(&installed[0]).unwrap();
        assert_eq!(verified.revision, revision);
        assert_eq!(
            verified
                .card
                .fields()
                .iter()
                .map(|field| field.value())
                .collect::<Vec<_>>(),
            vec![value]
        );
        assert!(
            !std::str::from_utf8(&installed[0])
                .unwrap()
                .contains("private-owner-note")
        );
        verified.card
    }
}

#[path = "cohort_runtime/scenarios.rs"]
mod scenarios;

#[path = "cohort_runtime/retry.rs"]
mod retry;

#[path = "cohort_runtime/enrollment.rs"]
mod enrollment;

#[path = "cohort_runtime/install.rs"]
mod install;

#[path = "cohort_runtime/fetch_failures.rs"]
mod fetch_failures;

#[path = "cohort_runtime/commit_failures.rs"]
mod commit_failures;

#[path = "cohort_runtime/revocation.rs"]
mod revocation;

#[path = "cohort_runtime/locked.rs"]
mod locked;

#[path = "cohort_runtime/locked_fixture.rs"]
mod locked_fixture;

#[path = "cohort_runtime/locked_failures.rs"]
mod locked_failures;

#[path = "cohort_runtime/locked_atomicity.rs"]
mod locked_atomicity;

#[path = "cohort_runtime/locked_transport.rs"]
mod locked_transport;

#[path = "cohort_runtime/locked_lease.rs"]
mod locked_lease;

#[path = "cohort_runtime/locked_new_peer.rs"]
mod locked_new_peer;

#[path = "cohort_runtime/relay_scope.rs"]
mod relay_scope;

#[path = "cohort_runtime/record_capture.rs"]
mod record_capture;

#[path = "cohort_runtime/record_secrecy.rs"]
mod record_secrecy;

#[path = "cohort_runtime/skew_world.rs"]
mod skew_world;

#[path = "cohort_runtime/skew_measure.rs"]
mod skew_measure;

#[path = "cohort_runtime/state_loss_world.rs"]
mod state_loss_world;

#[path = "cohort_runtime/state_loss_reuse.rs"]
mod state_loss_reuse;

#[path = "cohort_runtime/state_loss.rs"]
mod state_loss;

#[path = "cohort_runtime/state_loss_paths.rs"]
mod state_loss_paths;

#[path = "cohort_runtime/state_loss_devices.rs"]
mod state_loss_devices;

#[path = "cohort_runtime/skew_first_tick.rs"]
mod skew_first_tick;

#[path = "cohort_runtime/skew_not_yet.rs"]
mod skew_not_yet;

#[path = "cohort_runtime/long_absence.rs"]
mod long_absence;

#[path = "cohort_runtime/relay_read_path.rs"]
mod relay_read_path;

#[path = "cohort_runtime/read_cost.rs"]
mod read_cost;

#[path = "cohort_runtime/own_sync_cost.rs"]
mod own_sync_cost;

#[path = "cohort_runtime/catch_up_specs.rs"]
mod catch_up_specs;

#[path = "cohort_runtime/review_claims.rs"]
mod review_claims;

#[path = "cohort_runtime/rollback_catch_up.rs"]
mod rollback_catch_up;

#[path = "cohort_runtime/rollback_guard.rs"]
mod rollback_guard;

#[path = "cohort_runtime/rollback_kinds.rs"]
mod rollback_kinds;

#[path = "cohort_runtime/rollback_mask.rs"]
mod rollback_mask;

#[path = "cohort_runtime/rollback_property.rs"]
mod rollback_property;

#[path = "cohort_runtime/rollback_reset.rs"]
mod rollback_reset;

#[path = "cohort_runtime/rollback_twins.rs"]
mod rollback_twins;

#[path = "cohort_runtime/long_absence_heal.rs"]
mod long_absence_heal;

#[path = "cohort_runtime/catch_up_guard.rs"]
mod catch_up_guard;

#[path = "cohort_runtime/heal_groups.rs"]
mod heal_groups;

#[path = "cohort_runtime/heal_unblock.rs"]
mod heal_unblock;

#[path = "cohort_runtime/heal_readable.rs"]
mod heal_readable;

#[path = "cohort_runtime/resend.rs"]
mod resend;

#[path = "cohort_runtime/rollback_unlock.rs"]
mod rollback_unlock;

#[path = "cohort_runtime/sealed.rs"]
mod sealed;

#[path = "cohort_runtime/card_size_observed.rs"]
mod card_size_observed;
#[path = "cohort_runtime/picture_cap.rs"]
mod picture_cap;
#[path = "cohort_runtime/stuck_view_model.rs"]
mod stuck_view_model;
#[path = "cohort_runtime/view_fit.rs"]
mod view_fit;
#[path = "cohort_runtime/view_fit_property.rs"]
mod view_fit_property;

#[path = "cohort_runtime/crash_world.rs"]
mod crash_world;

#[path = "cohort_runtime/crash_sweep.rs"]
mod crash_sweep;

#[path = "cohort_runtime/background_catch_up.rs"]
mod background_catch_up;
