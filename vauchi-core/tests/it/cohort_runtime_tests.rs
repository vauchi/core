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
use crate::common::signed_gateway::{NOW, SignedGateway};

struct Meeting {
    alice: Vauchi,
    gateway: MockRelay,
    application: MockRelay,
    _directory: tempfile::TempDir,
    recipient: Recipient,
    config: VauchiConfig,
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
        .with_ohttp_relay_url(gateway.url());
    let monotonic = Arc::new(FakeMonotonicClock::new());
    let mut alice = Vauchi::new_with(config.clone(), clock.clone(), OsSecureRng::shared(), None)
        .unwrap()
        .with_monotonic(monotonic.clone())
        .with_sleeper(Arc::new(FakeSleeper::new()));
    alice.create_identity("Alice").unwrap();
    alice.set_ohttp_key_for_testing(OhttpClient::new(gateway.ohttp_key_config()).unwrap());
    let mut bob =
        Vauchi::in_memory_with_clock_and_rng(clock.clone(), OsSecureRng::shared()).unwrap();
    bob.create_identity("Bob").unwrap();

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
    let ratchet =
        DoubleRatchetState::initialize_initiator(&shared, *X25519KeyPair::generate().public_key())
            .unwrap();
    let registry = bob.own_registry_broadcast(bob.identity().unwrap()).unwrap();
    assert_eq!(
        alice
            .save_exchanged_cohort_contact(&contact, &ratchet, true, &registry, true)
            .unwrap(),
        false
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
        assert_eq!(
            std::str::from_utf8(&installed[0])
                .unwrap()
                .contains("private-owner-note"),
            false
        );
        verified.card
    }
}

#[test]
fn a_bootstrapped_peer_reads_only_visible_fields_from_real_cohort_sync_records() {
    let Meeting {
        mut alice,
        gateway,
        application,
        _directory,
        mut recipient,
        config,
        clock,
        monotonic,
    } = meeting();
    alice.sync().unwrap();
    let received = recipient.assert_publication(&gateway, 0, NOW, 1, "v@e.co");
    assert_eq!(received.display_name(), "Alice");
    drop(alice);

    let mut alice = Vauchi::new_with(config, clock.clone(), OsSecureRng::shared(), None)
        .unwrap()
        .with_monotonic(monotonic.clone())
        .with_sleeper(Arc::new(FakeSleeper::new()));
    alice.set_ohttp_key_for_testing(OhttpClient::new(gateway.ohttp_key_config()).unwrap());
    alice.sync().unwrap();
    assert_eq!(
        gateway
            .ohttp_actions()
            .iter()
            .filter(|action| action.as_str() == "cohort_write")
            .count(),
        FAST.notices + FAST.contents
    );

    let before = gateway.ohttp_inner_requests().len();
    let mut changed = alice.own_card().unwrap().unwrap();
    let id = changed
        .fields()
        .iter()
        .find(|field| field.value() == "v@e.co")
        .unwrap()
        .id()
        .to_owned();
    changed
        .update_field_value(&id, "next@e.co", NOW + 60)
        .unwrap();
    alice.update_own_card(&changed).unwrap();
    assert_eq!(gateway.ohttp_inner_requests().len(), before);
    clock.advance(Duration::from_secs(60));
    monotonic.advance(Duration::from_secs(60));
    alice.sync().unwrap();
    recipient.assert_publication(&gateway, before, NOW + 60, 2, "next@e.co");
    assert_eq!(application.received().len(), 0);
}

#[test]
fn a_group_recipient_receives_the_pseudonym_and_bio_instead_of_profile_defaults() {
    let mut meeting = meeting();
    let mut own = meeting.alice.own_card().unwrap().unwrap();
    own.set_bio("private-default-bio").unwrap();
    meeting.alice.update_own_card(&own).unwrap();
    let contact = meeting.alice.list_contacts().unwrap().pop().unwrap();
    let group = meeting.alice.create_group("Pseudonymous").unwrap();
    meeting
        .alice
        .add_contact_to_group(group.id(), contact.id())
        .unwrap();
    let field = own
        .fields()
        .iter()
        .find(|field| field.value() == "v@e.co")
        .unwrap();
    meeting
        .alice
        .set_group_field_visibility(group.id(), field.id(), true)
        .unwrap();
    meeting
        .alice
        .set_group_display_name_override(group.id(), Some("Alias"))
        .unwrap();
    meeting
        .alice
        .set_group_bio_override(group.id(), Some("public-group-bio"))
        .unwrap();

    meeting.alice.sync().unwrap();
    let received = meeting
        .recipient
        .assert_publication(&meeting.gateway, 0, NOW, 1, "v@e.co");
    assert_eq!(received.display_name(), "Alias");
    assert_eq!(received.bio(), Some("public-group-bio"));
    assert_eq!(meeting.application.received().len(), 0);
}

#[test]
fn a_completed_tick_resumes_at_the_next_wall_minute_without_legacy_jitter() {
    let mut meeting = meeting();
    meeting.alice.sync().unwrap();
    let wait = 60 - NOW % 60;
    assert!(matches!(
        meeting.alice.sync().unwrap(),
        vauchi_core::api::VauchiSyncOutcome::TooSoon { retry_after_secs } if retry_after_secs == wait
    ));
    meeting.clock.advance(Duration::from_secs(wait));
    meeting.monotonic.advance(Duration::from_secs(wait));
    meeting.alice.sync().unwrap();
    assert_eq!(
        meeting
            .gateway
            .ohttp_actions()
            .iter()
            .filter(|action| action.as_str() == "cohort_write")
            .count(),
        2 * (FAST.notices + FAST.contents)
    );
    assert_eq!(meeting.application.received().len(), 0);
}
