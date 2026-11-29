// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A device linked after per-contact visibility overrides exist shows each
//! contact the same fields as the device that linked it (SC-76,
//! vauchi/private#234). Later changes still reach it through the journal.

use std::collections::HashMap;

use vauchi_core::Vauchi;
use vauchi_core::sync::DeviceSyncPayload;

use crate::common::device_sync::{journal_for_tablet, link_tablet, tablet_joined_by_full_sync};

const BOB: &str = "contact-bob";
const CAROL: &str = "contact-carol";
const EMAIL: &str = "field-email";
const PHONE: &str = "field-phone";

fn overrides(pairs: &[(&str, bool)]) -> HashMap<String, bool> {
    pairs
        .iter()
        .map(|(field, visible)| (field.to_string(), *visible))
        .collect()
}

/// Alice's phone: Bob may see her email but not her phone number, and
/// Carol may not see her email.
fn phone_with_overrides() -> Vauchi {
    let mut phone = Vauchi::in_memory().unwrap();
    phone.create_identity("Alice").unwrap();
    for (contact, field, visible) in [
        (BOB, EMAIL, true),
        (BOB, PHONE, false),
        (CAROL, EMAIL, false),
    ] {
        phone
            .set_contact_visibility_override(contact, field, visible)
            .unwrap();
    }
    phone
}

fn overrides_on(device: &Vauchi) -> [HashMap<String, bool>; 2] {
    [BOB, CAROL].map(|contact| device.get_contact_visibility_overrides(contact).unwrap())
}

// @scenario: device_management :: Link new device via QR code
#[test]
fn a_fresh_device_link_carries_existing_visibility_overrides() {
    let phone = phone_with_overrides();

    let tablet = tablet_joined_by_full_sync(&phone);

    assert_eq!(
        overrides_on(&tablet),
        [
            overrides(&[(EMAIL, true), (PHONE, false)]),
            overrides(&[(EMAIL, false)])
        ]
    );
}

// @internal
#[test]
fn a_contact_without_overrides_has_none_on_the_fresh_device() {
    let phone = phone_with_overrides();

    let tablet = tablet_joined_by_full_sync(&phone);

    assert_eq!(
        tablet
            .get_contact_visibility_overrides("contact-dave")
            .unwrap(),
        HashMap::new()
    );
}

/// A removal made after the link must not leave the field as the link
/// delivered it, and a flipped override must not keep its old value.
// @internal
#[test]
fn changes_after_the_link_replace_what_the_link_delivered() {
    let phone = phone_with_overrides();
    let (registry, tablet_id) = link_tablet(&phone);
    let tablet = tablet_joined_by_full_sync(&phone);

    phone
        .remove_contact_visibility_override(BOB, PHONE)
        .unwrap();
    phone
        .set_contact_visibility_override(CAROL, EMAIL, true)
        .unwrap();
    tablet
        .apply_sync_items(journal_for_tablet(&phone, registry, &tablet_id))
        .unwrap();

    assert_eq!(
        overrides_on(&tablet),
        [overrides(&[(EMAIL, true)]), overrides(&[(EMAIL, true)])]
    );
}

/// A payload from a device that predates the field carries no overrides
/// and must still be read.
// @internal
#[test]
fn a_payload_without_the_overrides_field_is_still_read() {
    let mut older: serde_json::Value =
        serde_json::from_str(&DeviceSyncPayload::empty().to_json()).unwrap();
    older
        .as_object_mut()
        .unwrap()
        .remove("contact_visibility_overrides");

    let read = DeviceSyncPayload::from_json(&older.to_string());

    assert_eq!(read.map(|payload| payload.contact_count()).ok(), Some(0));
}
