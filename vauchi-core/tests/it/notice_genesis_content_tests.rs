// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Cohort-carried genesis operations: authenticated chunks and fresh addresses.

use vauchi_core::notice::genesis_content::{
    GenesisAssembly, GenesisOutbox, GenesisPending, MAX_GENESIS_BODY_BYTES, seal_genesis_records,
};

const ROUTING_KEY: [u8; 32] = [7; 32];
const OPERATION: [u8; 7] = [11; 7];

// @internal
#[test]
fn genesis_chunks_round_trip_out_of_order_with_duplicate_records() {
    let body = vec![42; 1_200];
    let records = seal_genesis_records(&ROUTING_KEY, &OPERATION, &body).unwrap();
    assert_eq!(records.len(), 23);
    assert!(records.iter().all(|record| record.len() == 96));

    let mut assembly = GenesisAssembly::new(OPERATION);
    let mut completed = None;
    for record in records.iter().rev().chain(records.iter().rev()) {
        if let Some(done) = assembly.add(&ROUTING_KEY, record).unwrap() {
            completed = Some(done);
        }
    }

    let completed = completed.expect("all chunks assemble");
    assert_eq!(completed.operation, OPERATION);
    assert_eq!(completed.body.as_slice(), body);
}

// @internal
#[test]
fn genesis_records_ignore_another_routing_key_operation_and_tampering() {
    let body = vec![42; 1_200];
    let records = seal_genesis_records(&ROUTING_KEY, &OPERATION, &body).unwrap();
    let mut wrong_key = GenesisAssembly::new(OPERATION);
    for record in &records {
        assert!(wrong_key.add(&[9; 32], record).unwrap().is_none());
    }

    let mut wrong_operation = GenesisAssembly::new([12; 7]);
    for record in &records {
        assert!(wrong_operation.add(&ROUTING_KEY, record).unwrap().is_none());
    }

    let mut tampered = GenesisAssembly::new(OPERATION);
    let mut damaged = records.clone();
    damaged[1][50] ^= 1;
    for record in &damaged {
        assert!(tampered.add(&ROUTING_KEY, record).unwrap().is_none());
    }
    assert!(tampered.add(&ROUTING_KEY, &[0; 575]).unwrap().is_none());
}

// @internal
#[test]
fn genesis_operations_never_share_record_addresses() {
    let first = seal_genesis_records(&ROUTING_KEY, &[1; 7], b"first").unwrap();
    let second = seal_genesis_records(&ROUTING_KEY, &[2; 7], b"second").unwrap();

    assert_ne!(first[0][..16], second[0][..16]);
}

// @internal
#[test]
fn genesis_body_bounds_are_enforced_before_chunking() {
    assert!(seal_genesis_records(&ROUTING_KEY, &OPERATION, &[]).is_err());
    assert!(seal_genesis_records(&ROUTING_KEY, &OPERATION, &[1; MAX_GENESIS_BODY_BYTES]).is_ok());
    assert!(
        seal_genesis_records(&ROUTING_KEY, &OPERATION, &[1; MAX_GENESIS_BODY_BYTES + 1]).is_err()
    );
}

// @internal
#[test]
fn genesis_outbox_retries_unreceipted_records_and_stops_after_receipt() {
    let body = vec![42; 1_200];
    let mut outbox = GenesisOutbox::default();
    let operation = outbox.enqueue(body).unwrap();
    assert_eq!(operation.len(), 7);
    let first = outbox.write(&ROUTING_KEY, 2, 100).unwrap();
    assert_eq!(first.len(), 2);

    let saved = outbox.save().unwrap();
    let mut reopened = GenesisOutbox::load(&saved, 160).unwrap();
    let remaining = reopened.write(&ROUTING_KEY, usize::MAX, 160).unwrap();
    assert_eq!(remaining.len(), 23);
    reopened.acknowledge(160);
    assert!(reopened.write(&ROUTING_KEY, 2, 160).unwrap().is_empty());
    assert!(reopened.is_empty());
}

// @internal
#[test]
fn genesis_pending_survives_reload_and_ignores_completed_replays() {
    let body = vec![42; 1_200];
    let records = seal_genesis_records(&ROUTING_KEY, &OPERATION, &body).unwrap();
    let mut pending = GenesisPending::default();
    assert!(
        pending
            .add(&ROUTING_KEY, &records[2], 100)
            .unwrap()
            .is_none()
    );
    assert!(
        pending
            .add(&ROUTING_KEY, &records[1], 100)
            .unwrap()
            .is_none()
    );

    let saved = pending.save().unwrap();
    let mut reopened = GenesisPending::load(&saved, 160).unwrap();
    let mut completed = None;
    for record in &records {
        if let Some(done) = reopened.add(&ROUTING_KEY, record, 160).unwrap() {
            completed = Some(done);
        }
    }
    let completed = completed.expect("last chunk completes after reload");
    assert_eq!(completed.body.as_slice(), body);
    assert!(
        reopened
            .add(&ROUTING_KEY, &records[0], 160)
            .unwrap()
            .is_none()
    );
}
