// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Feature: sync_updates.feature — pending content cannot outlive sender authority.

use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use vauchi_core::api::VauchiSyncOutcome;
use vauchi_core::api::events::VauchiEvent;
use vauchi_core::crypto::SigningKeyPair;
use vauchi_core::identity::RegistryBroadcast;

fn revoke_sender(meeting: &Meeting) {
    let identity = meeting.alice.identity().unwrap();
    let identity_key = identity.signing_keypair();
    let phone_key = meeting
        .alice
        .storage()
        .device()
        .load_or_create_device_signing_key(identity)
        .unwrap();
    let tablet_key = SigningKeyPair::generate();
    let mut registry = meeting
        .alice
        .storage()
        .device()
        .load_own_device_registry(identity)
        .unwrap()
        .unwrap();
    let tablet = crate::common::per_device::tablet_entry(&tablet_key);
    let tablet_id = tablet.device_id;
    registry.add_device(tablet, identity_key).unwrap();
    let contact = meeting.bob.list_contacts().unwrap().pop().unwrap();
    let devices = meeting.bob.storage().device();
    let added = RegistryBroadcast::signed_by_device(
        &registry,
        identity_key,
        *identity.device_id(),
        &phone_key,
        NOW + 60,
    );
    devices
        .save_contact_device_registry(contact.id(), &added, identity.signing_public_key(), 300)
        .unwrap();
    registry
        .revoke_device(identity.device_id(), identity_key, NOW + 60)
        .unwrap();
    let revoked = RegistryBroadcast::signed_by_device(
        &registry,
        identity_key,
        tablet_id,
        &tablet_key,
        NOW + 60,
    );
    devices
        .save_contact_device_registry(contact.id(), &revoked, identity.signing_public_key(), 300)
        .unwrap();
    let held = devices
        .load_contact_device_registry(contact.id())
        .unwrap()
        .unwrap();
    assert_eq!(held.active_device_count(), 1);
    assert!(!held.contains_device(identity.device_id()));
    let pins = devices
        .load_contact_device_pins(contact.id())
        .unwrap()
        .unwrap();
    assert_eq!(
        held.verify_against_pinned(&identity_key.public_key(), &pins),
        Ok(())
    );
}

// @internal
#[test]
fn pending_content_installs_only_while_its_sender_device_remains_active() {
    for revoked in [false, true] {
        let mut meeting = meeting();
        let updates = Arc::new(AtomicUsize::new(0));
        let observed = updates.clone();
        meeting.bob.add_event_handler(Arc::new(move |event| {
            if matches!(event, VauchiEvent::ContactUpdated { .. }) {
                observed.fetch_add(1, Ordering::SeqCst);
            }
        }));
        meeting.alice.sync().unwrap();
        super::install::serve_publication(&meeting.gateway, NOW / 60);
        super::install::serve_publication(&meeting.gateway, NOW / 60 + 1);
        meeting.gateway.answer_ohttp_request(
            serde_json::json!({"version":2, "compat_version":vauchi_core::version::APP_COMPAT_VERSION, "action":"cohort_batch", "cohort":1, "tier":"fast", "class":"content", "at":NOW / 60 * 60}),
            serde_json::json!({"status":"ok", "period":NOW / 60, "records":0, "chunks":0}),
        );
        meeting.clock.advance(Duration::from_secs(60));
        meeting.monotonic.advance(Duration::from_secs(60));
        assert!(matches!(
            meeting.bob.sync().unwrap(),
            VauchiSyncOutcome::Ok { received: 0, .. }
        ));
        assert_eq!(
            meeting.bob.list_contacts().unwrap()[0].display_name(),
            "Old Alice"
        );
        assert_eq!(updates.load(Ordering::SeqCst), 0);
        if revoked {
            revoke_sender(&meeting);
        }
        meeting.clock.advance(Duration::from_secs(60));
        meeting.monotonic.advance(Duration::from_secs(60));
        let received = match meeting.bob.sync().unwrap() {
            VauchiSyncOutcome::Ok { received, .. } => received,
            outcome => panic!("unexpected outcome: {outcome:?}"),
        };
        assert_eq!(received, usize::from(!revoked));
        assert_eq!(updates.load(Ordering::SeqCst), usize::from(!revoked));
        drop(meeting.bob);
        let reopened = Vauchi::new(meeting.bob_config).unwrap();
        let contact = reopened.list_contacts().unwrap().pop().unwrap();
        assert_eq!(
            contact.display_name(),
            if revoked { "Old Alice" } else { "Alice" }
        );
        assert_eq!(contact.card().fields().len(), usize::from(!revoked));
        assert_eq!(meeting.application.received().len(), 0);
    }
}
