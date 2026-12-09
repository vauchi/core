// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Reproductions of the MC-10 gate rerun findings on Core `4305cad52`
//! (run `r26120908225370650`, vauchi/private#1486). Each test asserts the
//! behaviour the finding says is missing.

use std::time::Instant;

use vauchi_core::api::VauchiSyncOutcome;
use vauchi_core::clock::Clock;
use vauchi_core::sync::SyncItem;
use vauchi_core::{ContactField, FieldType, Vauchi};
use vauchi_core_testkit::relay_installs::Relays;

use crate::common::own_devices::{Linked, linked_then_met, orchestrator};

/// One sync of `device` whose errors are returned rather than failing the
/// test, then the minute's delivery of whatever the relay stored.
fn tick(relays: &Relays, device: &mut Vauchi) -> Vec<String> {
    let mark = relays.mark();
    device.set_next_sync_allowed(Instant::now());
    let errors = match device.sync() {
        Ok(VauchiSyncOutcome::Ok { errors, .. }) => errors,
        Ok(other) => vec![format!("{other:?}")],
        Err(error) => vec![error.to_string()],
    };
    relays.deliver_stored_since(mark);
    errors
}

/// `n` rounds of a phone tick then a tablet tick; each side's errors per tick.
fn rounds(w: &mut Linked, n: usize) -> (Vec<Vec<String>>, Vec<Vec<String>>) {
    (0..n)
        .map(|_| {
            (
                tick(&w.relays, &mut w.phone),
                tick(&w.relays, &mut w.tablet),
            )
        })
        .unzip()
}

fn failed_ticks(errors: &[Vec<String>]) -> usize {
    errors.iter().filter(|e| !e.is_empty()).count()
}

fn own_values(device: &Vauchi) -> Vec<String> {
    device
        .own_card()
        .expect("card")
        .expect("own card")
        .fields()
        .iter()
        .map(|f| f.value().to_string())
        .collect()
}

/// R1 (Codex F2, Kimi F3): two siblings that each added a birthday offline
/// make the second birthday a `ContactCard` validation error on receive. It
/// fails identically on every retry, so it must be skipped like any other
/// permanent rejection, and the phone's later edit must still arrive.
// @internal
#[test]
fn mc10_r1_offline_birthdays_on_two_siblings_do_not_stall_own_sync() {
    let mut w = linked_then_met();
    let now = w.relays.clock.unix_seconds();
    w.phone
        .add_own_field(ContactField::new(
            FieldType::Birthday,
            "Birthday",
            "1990-01-01",
            now,
        ))
        .expect("phone birthday");
    w.tablet
        .add_own_field(ContactField::new(
            FieldType::Birthday,
            "Birthday",
            "1991-02-02",
            now,
        ))
        .expect("tablet birthday");
    w.phone
        .add_own_field(ContactField::new(
            FieldType::Email,
            "Work",
            "after-birthdays@example.test",
            now,
        ))
        .expect("phone email");

    let (phone_errors, tablet_errors) = rounds(&mut w, 6);
    let arrived = own_values(&w.tablet)
        .iter()
        .any(|v| v == "after-birthdays@example.test");
    assert_eq!(
        (
            arrived,
            failed_ticks(&phone_errors),
            failed_ticks(&tablet_errors)
        ),
        (true, 0, 0),
        "(email arrived, failed phone ticks, failed tablet ticks); phone errors {phone_errors:?}, tablet errors {tablet_errors:?}"
    );
}

/// R1 (Codex F2, Kimi F3): an own-card edit whose value is one byte over
/// `MAX_VALUE_LENGTH` is a `ContactCard` validation error on receive; it must
/// not stall the stream, and the valid edit queued after it must arrive.
// @internal
#[test]
fn mc10_r1_oversized_card_value_does_not_stall_own_sync() {
    let mut w = linked_then_met();
    let oversized = SyncItem::CardUpdated {
        field_label: "Oversized".into(),
        new_value: "v".repeat(1_001),
        timestamp: w.relays.clock.unix_seconds(),
    };
    orchestrator(&w.phone)
        .record_local_change(oversized)
        .expect("stage oversized item");
    w.phone
        .add_own_field(ContactField::new(
            FieldType::Email,
            "Work",
            "after-oversized@example.test",
            w.relays.clock.unix_seconds(),
        ))
        .expect("add valid field");

    let (_, mut tablet_errors) = rounds(&mut w, 8);
    w.phone
        .add_own_field(ContactField::new(
            FieldType::Email,
            "Home",
            "after-stall@example.test",
            w.relays.clock.unix_seconds(),
        ))
        .expect("add later field");
    tablet_errors.extend(rounds(&mut w, 6).1);

    let values = own_values(&w.tablet);
    let has = |value: &str| values.iter().any(|v| v == value);
    assert_eq!(
        (
            has("after-oversized@example.test"),
            has("after-stall@example.test"),
            failed_ticks(&tablet_errors)
        ),
        (true, true, 0),
        "(first valid edit arrived, later valid edit arrived, failed tablet ticks); tablet errors {tablet_errors:?}"
    );
}
