// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The state every item of an own-device direction needs, read before any
//! item is looked at (vauchi/private#1486, round 12 decision): when it
//! cannot be read, the tick fails uncounted, as when the database is
//! unavailable, and the host still hears that the store is unreadable. No
//! item is charged with the failure, so none is settled, however long the
//! damage lasts, and every item applies once the store reads again.

use std::time::{Duration, UNIX_EPOCH};

use vauchi_core::Vauchi;
use vauchi_core::clock::Clock as _;

use crate::common::own_devices::{Linked, linked_then_met};
use crate::mc10_gate_rerun_tests::{Fault, rounds, sync_once, tick};
use crate::own_device_bounded_retry_tests::{DAY, LATER, STUCK, edit, failure_rows, holds};

const UNPARSABLE: &str = "EOF while parsing";

/// The SQL value of bytes sealed under `device`'s storage key that do not
/// parse.
fn unparsable(device: &Vauchi) -> String {
    let sealed =
        vauchi_core::crypto::encrypt(device.storage().key(), b"{").expect("seal unparsable bytes");
    format!("X'{}'", hex::encode(sealed))
}

/// One tablet receive under the fault: its failure names the fault, and it
/// calls the store unreadable.
#[derive(Debug, PartialEq)]
struct Failed {
    fired: bool,
    unreadable: bool,
}

/// The phone publishes, then the tablet receives with its clock at `at`.
fn receive_at(w: &mut Linked, at: Option<u64>) -> Failed {
    assert_eq!(
        tick(&w.relays, &mut w.phone),
        Vec::<String>::new(),
        "the phone publishes"
    );
    if let Some(at) = at {
        w.relays.clock.set(UNIX_EPOCH + Duration::from_secs(at));
    }
    let receive = sync_once(&w.relays, &mut w.tablet);
    Failed {
        fired: receive.errors.iter().any(|e| e.contains(UNPARSABLE)),
        unreadable: receive.unreadable,
    }
}

/// What the tablet did while `fault` held for two days and after it was
/// repaired.
#[derive(Debug, PartialEq)]
struct Outcome {
    receives: Vec<Failed>,
    records: Vec<u32>,
    held_under_fault: (bool, bool),
    held_after_repair: (bool, bool),
    errors_after_repair: Vec<Vec<String>>,
}

/// The phone makes two edits; the tablet receives under the fault made for
/// its store from the first receive that fails, five more times over two
/// days, then once the fault is repaired.
fn two_days_under(fault_on: fn(&Vauchi) -> Fault) -> Outcome {
    let mut w = linked_then_met();
    let fault = fault_on(&w.tablet);
    edit(&w, "Stuck", STUCK);
    edit(&w, "Later", LATER);
    fault.arm_on(&w.tablet);
    let first = (0..8)
        .map(|_| (w.relays.clock.unix_seconds(), receive_at(&mut w, None)))
        .find(|(_, receive)| receive.fired)
        .expect("a receive fails under the fault");
    let mut receives = vec![first.1];
    for offset in [DAY / 4, DAY / 2, DAY, DAY + 60, 2 * DAY] {
        receives.push(receive_at(&mut w, Some(first.0 + offset)));
    }
    let records = failure_rows(&w);
    let held_under_fault = (holds(&w.tablet, STUCK), holds(&w.tablet, LATER));
    fault.disarm_on(&w.tablet);
    let (_, errors_after_repair) = rounds(&mut w, 2);
    Outcome {
        receives,
        records,
        held_under_fault,
        held_after_repair: (holds(&w.tablet, STUCK), holds(&w.tablet, LATER)),
        errors_after_repair,
    }
}

fn every_receive_failed_unreadable() -> Vec<Failed> {
    (0..6)
        .map(|_| Failed {
            fired: true,
            unreadable: true,
        })
        .collect()
}

/// Both edits wait out the damage, and none is charged with it.
fn held_then_applied() -> Outcome {
    Outcome {
        receives: every_receive_failed_unreadable(),
        records: Vec::new(),
        held_under_fault: (false, false),
        held_after_repair: (true, true),
        errors_after_repair: vec![Vec::new(), Vec::new()],
    }
}

// @internal
#[test]
fn a_version_vector_that_does_not_parse_charges_no_item_for_two_days() {
    let outcome = two_days_under(|tablet| {
        Fault::overwritten(
            "version_vector",
            "vector_json_encrypted",
            "id = 1",
            &unparsable(tablet),
            UNPARSABLE,
        )
    });
    assert_eq!(outcome, held_then_applied());
}

// @internal
#[test]
fn ordering_stamps_that_do_not_parse_charge_no_item_for_two_days() {
    let outcome = two_days_under(|tablet| {
        Fault::overwritten(
            "sync_field_timestamps",
            "timestamps_json_encrypted",
            "id = 1",
            &unparsable(tablet),
            UNPARSABLE,
        )
    });
    assert_eq!(outcome, held_then_applied());
}
