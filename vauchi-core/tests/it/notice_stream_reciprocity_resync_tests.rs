// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Reciprocity and resync controls over the ordered contact cohort stream.

use vauchi_core::clock::Clock as _;
use vauchi_core::crypto::SigningKeyPair;
use vauchi_core::notice::stream::{EnqueueRequest, SMALL_BUDGET_PER_DIRECTION, StreamDirectionId};

use crate::common::cohort_pair::{CohortPairFixture, tick_and_deliver};

// @internal
#[test]
fn waiting_reciprocity_converges_over_cohort_stream_without_legacy_pending_rows() {
    let CohortPairFixture {
        relays,
        _alice_install,
        bob_install: _bob_install,
        mut alice,
        mut bob,
        alice_id,
        bob_id,
        ..
    } = CohortPairFixture::new();

    for (profile, contact_id) in [(&alice, &bob_id), (&bob, &alice_id)] {
        let mut contact = profile.get_contact(contact_id).unwrap().unwrap();
        contact.set_reciprocity(vauchi_core::exchange::reciprocity::Reciprocity::Pending);
        profile.storage().contacts().save_contact(&contact).unwrap();
    }

    for _ in 0..12 {
        tick_and_deliver(&relays, &mut alice);
        tick_and_deliver(&relays, &mut bob);
        let confirmed = |profile: &vauchi_core::Vauchi, contact_id: &str| {
            profile
                .get_contact(contact_id)
                .unwrap()
                .unwrap()
                .reciprocity(relays.clock.unix_seconds())
                == vauchi_core::exchange::reciprocity::Reciprocity::Confirmed
        };
        if confirmed(&alice, &bob_id) && confirmed(&bob, &alice_id) {
            break;
        }
    }

    for (profile, contact_id) in [(&alice, &bob_id), (&bob, &alice_id)] {
        let contact = profile.get_contact(contact_id).unwrap().unwrap();
        assert_eq!(
            contact.reciprocity(relays.clock.unix_seconds()),
            vauchi_core::exchange::reciprocity::Reciprocity::Confirmed,
            "cohort sync must confirm the waiting contact"
        );
        assert_eq!(
            contact.confirmation_channel(),
            Some(vauchi_core::exchange::reciprocity::ConfirmationChannel::RelaySync)
        );
        assert_eq!(
            profile
                .storage()
                .pending()
                .count_all_pending_updates()
                .unwrap(),
            0,
            "reciprocity must not recreate the retired mailbox outbox"
        );
    }
}

// @internal
#[test]
fn direct_reciprocity_producer_uses_the_stream_outbox() {
    let CohortPairFixture {
        relays: _relays,
        _alice_install,
        bob_install: _bob_install,
        alice,
        bob,
        bob_id,
        ..
    } = CohortPairFixture::new();
    let bob_device = *bob.identity().unwrap().device_id();
    let mut contact = alice.get_contact(&bob_id).unwrap().unwrap();
    contact.set_reciprocity(vauchi_core::exchange::reciprocity::Reciprocity::Pending);
    alice.storage().contacts().save_contact(&contact).unwrap();

    assert_eq!(alice.queue_reciprocity_confirmations().unwrap(), 1);
    assert_eq!(
        alice.queue_reciprocity_confirmations().unwrap(),
        0,
        "an unacknowledged confirmation is not duplicated"
    );
    assert_eq!(
        alice
            .storage()
            .pending()
            .count_all_pending_updates()
            .unwrap(),
        0
    );
    assert!(
        alice
            .storage()
            .stream()
            .load_outbox()
            .unwrap()
            .has_active_kind(
                &StreamDirectionId::Contact(bob_device),
                vauchi_core::notice::stream::KIND_RECIPROCITY_CONFIRM,
            ),
        "the direct producer must enqueue a stream confirmation"
    );
}

// @internal
#[test]
fn resync_request_uses_the_stream_and_is_honored_by_the_contact() {
    let CohortPairFixture {
        relays,
        _alice_install,
        bob_install: _bob_install,
        mut alice,
        mut bob,
        alice_id,
        ..
    } = CohortPairFixture::new();
    let bob_device = *bob.identity().unwrap().device_id();

    assert_eq!(alice.request_card_resync().unwrap(), 1);
    assert_eq!(
        alice
            .storage()
            .pending()
            .count_all_pending_updates()
            .unwrap(),
        0,
        "resync must not use the retired mailbox outbox"
    );
    assert!(
        alice
            .storage()
            .stream()
            .load_outbox()
            .unwrap()
            .has_active_kind(
                &StreamDirectionId::Contact(bob_device),
                vauchi_core::notice::stream::KIND_RESYNC_REQUEST,
            ),
        "the request must wait in the durable stream outbox"
    );

    for _ in 0..3 {
        tick_and_deliver(&relays, &mut alice);
    }
    for _ in 0..6 {
        tick_and_deliver(&relays, &mut bob);
    }
    assert_eq!(
        bob.storage()
            .sync()
            .load_resync_honored_day(&alice_id)
            .unwrap(),
        Some(vauchi_core::network::mailbox_token::current_day_epoch(
            relays.clock.unix_seconds(),
        )),
        "Bob must honor Alice's resync request once on this day"
    );
}

// @internal
#[test]
fn contact_stream_control_kinds_do_not_collide() {
    use vauchi_core::notice::stream::{
        KIND_IDENTITY_REVOKED, KIND_RECIPROCITY_ANSWER, KIND_RECIPROCITY_CONFIRM,
        KIND_RESYNC_REQUEST,
    };

    assert_eq!(KIND_RECIPROCITY_CONFIRM, 0x03);
    assert_eq!(KIND_RECIPROCITY_ANSWER, 0x07);
    assert_eq!(KIND_RESYNC_REQUEST, 0x0a);
    assert_eq!(KIND_IDENTITY_REVOKED, 0x14);
    let mut kinds = [
        KIND_RECIPROCITY_CONFIRM,
        KIND_RECIPROCITY_ANSWER,
        KIND_RESYNC_REQUEST,
        KIND_IDENTITY_REVOKED,
    ];
    kinds.sort_unstable();
    assert!(kinds.windows(2).all(|pair| pair[0] != pair[1]));
}

// @internal
#[test]
fn a_confirmed_contact_answers_a_waiting_peer_over_the_cohort_stream() {
    let CohortPairFixture {
        relays,
        _alice_install,
        bob_install: _bob_install,
        mut alice,
        mut bob,
        alice_id,
        bob_id,
        ..
    } = CohortPairFixture::new();

    let mut alice_of_bob = alice.get_contact(&bob_id).unwrap().unwrap();
    alice_of_bob.set_reciprocity(vauchi_core::exchange::reciprocity::Reciprocity::Confirmed);
    alice
        .storage()
        .contacts()
        .save_contact(&alice_of_bob)
        .unwrap();
    let mut bob_of_alice = bob.get_contact(&alice_id).unwrap().unwrap();
    bob_of_alice.set_reciprocity(vauchi_core::exchange::reciprocity::Reciprocity::Pending);
    bob.storage()
        .contacts()
        .save_contact(&bob_of_alice)
        .unwrap();

    for _ in 0..12 {
        tick_and_deliver(&relays, &mut bob);
        tick_and_deliver(&relays, &mut alice);
        if bob
            .get_contact(&alice_id)
            .unwrap()
            .unwrap()
            .reciprocity(relays.clock.unix_seconds())
            == vauchi_core::exchange::reciprocity::Reciprocity::Confirmed
        {
            break;
        }
    }

    let confirmed = bob.get_contact(&alice_id).unwrap().unwrap();
    assert_eq!(
        confirmed.reciprocity(relays.clock.unix_seconds()),
        vauchi_core::exchange::reciprocity::Reciprocity::Confirmed,
        "Alice's answer must confirm Bob"
    );
    assert_eq!(
        confirmed.confirmation_channel(),
        Some(vauchi_core::exchange::reciprocity::ConfirmationChannel::RelaySync)
    );
    assert_eq!(
        alice
            .get_contact(&bob_id)
            .unwrap()
            .unwrap()
            .reciprocity(relays.clock.unix_seconds()),
        vauchi_core::exchange::reciprocity::Reciprocity::Confirmed,
        "Alice remains confirmed and never needs another answer"
    );
    assert_eq!(
        bob.queue_reciprocity_confirmations().unwrap(),
        0,
        "a confirmed peer stops producing confirmations"
    );
}

// @internal
#[test]
fn resync_request_defers_explicitly_when_the_stream_outbox_is_full() {
    let CohortPairFixture {
        relays: _relays,
        _alice_install,
        bob_install: _bob_install,
        alice,
        bob,
        ..
    } = CohortPairFixture::new();
    let direction = StreamDirectionId::Contact(*bob.identity().unwrap().device_id());
    let signer = SigningKeyPair::generate();
    let now = alice.storage().clock().unix_seconds();
    let mut snapshot = alice.storage().stream().load_outbox_snapshot().unwrap();
    for i in 0..SMALL_BUDGET_PER_DIRECTION {
        snapshot
            .outbox
            .enqueue_v1(
                direction,
                [0x99; 16],
                &signer,
                EnqueueRequest {
                    kind: 0x01,
                    barrier_key: [0; 16],
                    subject_key: [0; 16],
                    payload: vec![i as u8; 16],
                    coalesce: false,
                    bypass_admission: true,
                },
                now,
            )
            .expect("fill the small-message outbox");
    }
    alice.storage().stream().save_outbox_cas(&snapshot).unwrap();

    assert!(matches!(
        alice.request_card_resync(),
        Err(vauchi_core::VauchiError::SendDeferred)
    ));
}

// @internal
#[test]
fn direct_registry_push_producer_uses_the_stream_outbox() {
    let CohortPairFixture {
        relays: _relays,
        _alice_install,
        bob_install: _bob_install,
        alice,
        bob,
        bob_id,
        ..
    } = CohortPairFixture::new();
    let bob_device = *bob.identity().unwrap().device_id();

    assert_eq!(alice.queue_registry_pushes().unwrap(), 1);
    assert_eq!(
        alice
            .storage()
            .pending()
            .count_all_pending_updates()
            .unwrap(),
        0,
        "registry pushes must not use the retired mailbox outbox"
    );
    assert!(
        alice
            .storage()
            .stream()
            .load_outbox()
            .unwrap()
            .has_active_kind(
                &StreamDirectionId::Contact(bob_device),
                vauchi_core::notice::stream::KIND_REGISTRY_PUSH,
            ),
        "the direct producer must enqueue the cohort registry push"
    );
    let tracker = alice
        .storage()
        .registry_activation()
        .load_activation(&bob_id)
        .unwrap()
        .expect("activation tracker");
    assert_eq!(
        tracker.state(),
        vauchi_core::sync::registry_activation::ActivationState::Pushed
    );
}

// @internal
#[test]
fn a_full_answer_outbox_defers_then_retries_after_space_frees() {
    let CohortPairFixture {
        relays,
        _alice_install,
        bob_install: _bob_install,
        mut alice,
        mut bob,
        alice_id,
        bob_id,
        ..
    } = CohortPairFixture::new();
    let direction = StreamDirectionId::Contact(*bob.identity().unwrap().device_id());
    let mut alice_of_bob = alice.get_contact(&bob_id).unwrap().unwrap();
    alice_of_bob.set_reciprocity(vauchi_core::exchange::reciprocity::Reciprocity::Confirmed);
    alice
        .storage()
        .contacts()
        .save_contact(&alice_of_bob)
        .unwrap();
    let mut bob_of_alice = bob.get_contact(&alice_id).unwrap().unwrap();
    bob_of_alice.set_reciprocity(vauchi_core::exchange::reciprocity::Reciprocity::Pending);
    bob.storage()
        .contacts()
        .save_contact(&bob_of_alice)
        .unwrap();

    let signer = SigningKeyPair::generate();
    let now = alice.storage().clock().unix_seconds();
    let mut snapshot = alice.storage().stream().load_outbox_snapshot().unwrap();
    for i in 0..SMALL_BUDGET_PER_DIRECTION {
        snapshot
            .outbox
            .enqueue_v1(
                direction,
                [0x99; 16],
                &signer,
                EnqueueRequest {
                    kind: 0x01,
                    barrier_key: [0; 16],
                    subject_key: [0; 16],
                    payload: vec![i as u8; 16],
                    coalesce: false,
                    bypass_admission: true,
                },
                now,
            )
            .expect("fill the answer outbox");
    }
    alice.storage().stream().save_outbox_cas(&snapshot).unwrap();

    let mut deferred = false;
    for _ in 0..12 {
        tick_and_deliver(&relays, &mut bob);
        alice.set_next_sync_allowed(std::time::Instant::now());
        match alice.sync() {
            Err(vauchi_core::VauchiError::SendDeferred) => {
                deferred = true;
                break;
            }
            Ok(outcome) => {
                if matches!(&outcome, vauchi_core::api::VauchiSyncOutcome::Ok { errors, .. } if !errors.is_empty())
                {
                    deferred = true;
                    break;
                }
            }
            Err(error) => panic!("unexpected sync error: {error}"),
        }
    }
    assert!(deferred, "the full answer outbox must surface a deferral");

    let mut snapshot = alice.storage().stream().load_outbox_snapshot().unwrap();
    snapshot.outbox.remove_direction(&direction);
    alice.storage().stream().save_outbox_cas(&snapshot).unwrap();
    for _ in 0..12 {
        tick_and_deliver(&relays, &mut bob);
        tick_and_deliver(&relays, &mut alice);
        if bob
            .get_contact(&alice_id)
            .unwrap()
            .unwrap()
            .reciprocity(relays.clock.unix_seconds())
            == vauchi_core::exchange::reciprocity::Reciprocity::Confirmed
        {
            break;
        }
    }

    assert_eq!(
        bob.get_contact(&alice_id)
            .unwrap()
            .unwrap()
            .reciprocity(relays.clock.unix_seconds()),
        vauchi_core::exchange::reciprocity::Reciprocity::Confirmed,
        "the ordered stream must retry the answer after space frees"
    );
}
