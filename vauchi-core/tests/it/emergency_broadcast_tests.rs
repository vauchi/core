// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Emergency Broadcast Tests
//!
//! TDD tests for the emergency broadcast system:
//! - Config storage (CRUD for emergency broadcast configuration)
//! - Alert types (EmergencyAlert serialization, GeoLocation optional)
//! - Broadcast API (configure, send, event dispatch)
//! - Migration V22 (emergency_config table)
//!
//! Reference: features/emergency_broadcast.feature

use crate::common;

use std::sync::{Arc, Mutex};

use vauchi_core::emergency::EmergencyBroadcastConfig;
use vauchi_core::{
    Contact, ContactCard, EmergencyAlert, GeoLocation, Storage, SymmetricKey, Vauchi, VauchiEvent,
};

use common::helpers::{create_vauchi_with_identity, setup_alice_bob_exchange, setup_ratchets};

// =============================================================================
// =============================================================================

// @scenario: emergency_broadcast :: Emergency broadcast is opt-in
#[test]
fn test_load_emergency_config_returns_none_initially() {
    let wb = create_vauchi_with_identity("Alice");

    let config = wb.load_emergency_config().expect("load should succeed");
    assert!(
        config.is_none(),
        "emergency config should be None before any configuration"
    );
}

// @scenario: emergency_broadcast :: Configure emergency broadcast contacts
// @scenario: emergency_broadcast :: Configure alert message
// @scenario: emergency_broadcast :: Configure location sharing for alerts
#[test]
fn test_save_load_emergency_config_roundtrip() {
    let mut wb = create_vauchi_with_identity("Alice");

    wb.configure_emergency_broadcast(
        vec!["contact-1".to_string(), "contact-2".to_string()],
        "I may be in danger. Please check on me.".to_string(),
        true,
    )
    .expect("configure should succeed");

    let config = wb
        .load_emergency_config()
        .expect("load should succeed")
        .expect("should have emergency config");

    assert_eq!(
        config.trusted_contact_ids,
        vec!["contact-1".to_string(), "contact-2".to_string()]
    );
    assert_eq!(config.message, "I may be in danger. Please check on me.");
    assert!(config.include_location);
}

// @scenario: emergency_broadcast :: Configure emergency broadcast contacts
#[test]
fn test_delete_emergency_config() {
    let mut wb = create_vauchi_with_identity("Alice");

    wb.configure_emergency_broadcast(vec!["contact-1".to_string()], "Help!".to_string(), false)
        .expect("configure should succeed");

    wb.delete_emergency_config().expect("delete should succeed");

    let config = wb.load_emergency_config().expect("load should succeed");
    assert!(
        config.is_none(),
        "emergency config should be None after delete"
    );
}

// =============================================================================
// =============================================================================

// @scenario: emergency_broadcast :: Alert message content
// @scenario: emergency_broadcast :: Include location when enabled
#[test]
fn test_emergency_alert_serialization() {
    let alert = EmergencyAlert {
        sender_id: "sender-abc".to_string().into(),
        message: "I may be in danger".to_string(),
        timestamp: 1700000000,
        location: Some(GeoLocation {
            latitude: 47.3769,
            longitude: 8.5417,
            accuracy_meters: Some(10.0),
        }),
    };

    let json = serde_json::to_string(&alert).expect("serialize should succeed");
    let deserialized: EmergencyAlert =
        serde_json::from_str(&json).expect("deserialize should succeed");

    assert_eq!(deserialized.sender_id, "sender-abc");
    assert_eq!(deserialized.message, "I may be in danger");
    assert_eq!(deserialized.timestamp, 1700000000);

    let loc = deserialized.location.expect("location should be present");
    assert!((loc.latitude - 47.3769).abs() < f64::EPSILON);
    assert!((loc.longitude - 8.5417).abs() < f64::EPSILON);
    assert!((loc.accuracy_meters.unwrap() - 10.0).abs() < f32::EPSILON);
}

// @scenario: emergency_broadcast :: Location disabled by default
#[test]
fn test_geo_location_optional() {
    let alert = EmergencyAlert {
        sender_id: "sender-xyz".to_string().into(),
        message: "Emergency".to_string(),
        timestamp: 1700000001,
        location: None,
    };

    let json = serde_json::to_string(&alert).expect("serialize should succeed");
    let deserialized: EmergencyAlert =
        serde_json::from_str(&json).expect("deserialize should succeed");

    assert!(deserialized.location.is_none());
}

// =============================================================================
// =============================================================================

// @scenario: emergency_broadcast :: Configure emergency broadcast contacts
#[test]
fn test_configure_emergency_broadcast() {
    let mut wb = create_vauchi_with_identity("Alice");

    let result = wb.configure_emergency_broadcast(
        vec!["c1".to_string(), "c2".to_string()],
        "Help me!".to_string(),
        false,
    );
    assert!(result.is_ok(), "configure should succeed");

    let config = wb
        .load_emergency_config()
        .expect("load should succeed")
        .expect("should have config");

    assert_eq!(config.trusted_contact_ids.len(), 2);
    assert_eq!(config.message, "Help me!");
    assert!(!config.include_location);
}

// @scenario: emergency_broadcast :: Configure emergency broadcast contacts
#[test]
fn test_configure_emergency_broadcast_max_10_contacts() {
    let mut wb = create_vauchi_with_identity("Alice");

    let ids: Vec<String> = (0..11).map(|i| format!("contact-{}", i)).collect();
    let result = wb.configure_emergency_broadcast(ids, "Help!".to_string(), false);
    assert!(
        result.is_err(),
        "configuring with more than 10 trusted contacts should be rejected"
    );
}

// @scenario: emergency_broadcast :: No trusted contacts configured
#[test]
fn test_send_emergency_broadcast_without_config_fails() {
    let mut wb = create_vauchi_with_identity("Alice");

    let result = wb.send_emergency_broadcast();
    assert!(
        result.is_err(),
        "sending broadcast without config should fail"
    );
}

// @internal
#[test]
fn test_unreachable_broadcast_creates_no_legacy_rows() {
    let (mut alice_wb, _bob_wb, secret, bob_id, _alice_id) = setup_alice_bob_exchange();

    // Set up ratchet state so Alice can encrypt messages to Bob
    let (alice_ratchet, _bob_ratchet) = setup_ratchets(&secret);
    alice_wb
        .save_ratchet_state(&bob_id, &alice_ratchet)
        .expect("save ratchet should succeed");

    // Configure emergency broadcast with Bob as trusted contact
    alice_wb
        .configure_emergency_broadcast(
            vec![bob_id.clone()],
            "I may be in danger. Please check on me.".to_string(),
            false,
        )
        .expect("configure should succeed");

    let result = alice_wb.send_emergency_broadcast().unwrap();

    assert_eq!((result.sent, result.total), (0, 1));
    assert_eq!(
        alice_wb
            .storage()
            .pending()
            .count_all_pending_updates()
            .unwrap(),
        0
    );
    assert_eq!(alice_wb.emergency_broadcast_cooldown_remaining_secs(), 0);
}

// @internal
#[test]
fn test_unreachable_genesis_broadcast_reports_zero_sent() {
    let mut wb = Vauchi::in_memory().unwrap();
    wb.create_identity("Alice").unwrap();
    let bob = Contact::from_exchange(
        [1; 32],
        ContactCard::new("Bob"),
        SymmetricKey::generate(),
        0,
    );
    let bob_id = bob.id().to_string();
    wb.add_contact(bob).unwrap();
    wb.configure_emergency_broadcast(vec![bob_id], "Emergency".into(), false)
        .unwrap();

    let result = wb.send_emergency_broadcast().unwrap();

    assert_eq!((result.sent, result.total), (0, 1));
}

// @internal
#[test]
fn test_sessionless_emergency_broadcast_queues_no_genesis_alert() {
    let mut wb = Vauchi::in_memory().unwrap();
    wb.create_identity("Alice").unwrap();
    let bob = Contact::from_exchange(
        [1; 32],
        ContactCard::new("Bob"),
        SymmetricKey::generate(),
        0,
    );
    let bob_id = bob.id().to_string();
    wb.add_contact(bob).unwrap();
    wb.configure_emergency_broadcast(vec![bob_id.clone()], "Emergency".into(), false)
        .unwrap();

    let result = wb.send_emergency_broadcast().unwrap();

    assert_eq!((result.sent, result.total), (0, 1));
    let genesis_snapshot = wb
        .storage()
        .notices()
        .snapshot(
            &bob_id,
            vauchi_core::storage::NoticeStateKind::GenesisOutbox,
            &[0u8; 32],
        )
        .unwrap();
    assert!(
        genesis_snapshot.state().is_none(),
        "session-less emergency broadcast must defer without queuing a genesis envelope"
    );
}

// @internal
#[test]
fn test_unreachable_recipients_report_zero_sent() {
    let (mut alice_wb, _bob_wb, secret, bob_id, _alice_id) = setup_alice_bob_exchange();

    // Set up ratchet state so Alice can encrypt messages to Bob
    let (alice_ratchet, _bob_ratchet) = setup_ratchets(&secret);
    alice_wb
        .save_ratchet_state(&bob_id, &alice_ratchet)
        .expect("save ratchet should succeed");

    // Configure with Bob as trusted contact + a nonexistent one
    alice_wb
        .configure_emergency_broadcast(
            vec![bob_id, "nonexistent-contact".to_string()],
            "Help!".to_string(),
            false,
        )
        .expect("configure should succeed");

    let result = alice_wb.send_emergency_broadcast().unwrap();

    assert_eq!((result.sent, result.total), (0, 2));
}

// @internal
#[test]
fn test_failed_delivery_dispatches_no_success_event() {
    let (mut alice_wb, _bob_wb, secret, bob_id, _alice_id) = setup_alice_bob_exchange();

    // Set up ratchet state so Alice can encrypt messages to Bob
    let (alice_ratchet, _bob_ratchet) = setup_ratchets(&secret);
    alice_wb
        .save_ratchet_state(&bob_id, &alice_ratchet)
        .expect("save ratchet should succeed");

    let events: Arc<Mutex<Vec<VauchiEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let events_clone = events.clone();
    alice_wb.add_event_handler(Arc::new(move |event: VauchiEvent| {
        events_clone.lock().unwrap().push(event);
    }));

    alice_wb
        .configure_emergency_broadcast(vec![bob_id], "Emergency!".to_string(), false)
        .expect("configure should succeed");

    let result = alice_wb.send_emergency_broadcast().unwrap();
    assert_eq!((result.sent, result.total), (0, 1));

    let captured = events.lock().unwrap();
    let broadcast_events: Vec<&VauchiEvent> = captured
        .iter()
        .filter(|e| matches!(e, VauchiEvent::EmergencyBroadcastSent { .. }))
        .collect();

    assert!(
        broadcast_events.is_empty(),
        "a deferred broadcast must not report a send"
    );
}

// =============================================================================
// =============================================================================

// @scenario: emergency_broadcast :: Configure emergency broadcast contacts
#[test]
fn test_storage_save_load_emergency_config_roundtrip() {
    let storage = Storage::in_memory(SymmetricKey::generate()).expect("storage should open");

    let config = EmergencyBroadcastConfig {
        trusted_contact_ids: vec!["id-1".to_string(), "id-2".to_string()],
        message: "SOS".to_string(),
        include_location: true,
    };

    storage
        .emergency()
        .save_emergency_config(&config)
        .expect("save should succeed");

    let loaded = storage
        .emergency()
        .load_emergency_config()
        .expect("load should succeed")
        .expect("should have config");

    assert_eq!(loaded.trusted_contact_ids, config.trusted_contact_ids);
    assert_eq!(loaded.message, config.message);
    assert_eq!(loaded.include_location, config.include_location);
}

// @scenario: emergency_broadcast :: Emergency broadcast is opt-in
#[test]
fn test_storage_load_emergency_config_returns_none_initially() {
    let storage = Storage::in_memory(SymmetricKey::generate()).expect("storage should open");

    let config = storage
        .emergency()
        .load_emergency_config()
        .expect("load should succeed");
    assert!(config.is_none());
}

// @scenario: emergency_broadcast :: Configure emergency broadcast contacts
#[test]
fn test_storage_delete_emergency_config() {
    let storage = Storage::in_memory(SymmetricKey::generate()).expect("storage should open");

    let config = EmergencyBroadcastConfig {
        trusted_contact_ids: vec!["id-1".to_string()],
        message: "Help!".to_string(),
        include_location: false,
    };

    storage
        .emergency()
        .save_emergency_config(&config)
        .expect("save should succeed");

    storage
        .emergency()
        .delete_emergency_config()
        .expect("delete should succeed");

    let loaded = storage
        .emergency()
        .load_emergency_config()
        .expect("load should succeed");
    assert!(loaded.is_none());
}
