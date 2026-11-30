// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The owner's other devices get cover too: a duress edit journals a
//! device-sync item of the serialized length the real item would have, and
//! a device that receives one applies nothing (ADR-032, vauchi/private#811).

use vauchi_core::api::{AuthMode, DeviceSyncOrchestrator};
use vauchi_core::identity::DeviceRegistry;
use vauchi_core::sync::SyncItem;
use vauchi_core::{ContactField, FieldType, Vauchi};

use super::{APP_PIN, DURESS_PIN};
use crate::device_sync::{create_test_contact, link_tablet};
use crate::helpers::create_vauchi_with_identity;

/// Alice with a linked tablet, unlocked with `credential`.
fn alice(credential: &str, expected_mode: AuthMode) -> (Vauchi, DeviceRegistry, [u8; 32]) {
    let mut vauchi = create_vauchi_with_identity("Alice");
    vauchi.setup_app_password(APP_PIN).expect("app password");
    vauchi
        .setup_duress_pin_with_biometric_unlock(DURESS_PIN)
        .expect("duress PIN");
    let (registry, tablet_id) = link_tablet(&vauchi);
    assert_eq!(
        vauchi.authenticate(credential).expect("unlock"),
        expected_mode,
        "the credential opened the wrong profile"
    );
    (vauchi, registry, tablet_id)
}

fn journaled_for_tablet(
    vauchi: &Vauchi,
    registry: DeviceRegistry,
    tablet_id: &[u8; 32],
) -> Vec<SyncItem> {
    DeviceSyncOrchestrator::load(
        vauchi.storage(),
        vauchi.identity().expect("identity").create_device_info(0),
        registry,
    )
    .expect("the journal loads")
    .pending_for_device(tablet_id)
    .to_vec()
}

fn serialized_len(item: &SyncItem) -> usize {
    serde_json::to_vec(item).expect("an item serializes").len()
}

fn add_and_annotate_bob(vauchi: &Vauchi) {
    let bob = create_test_contact("Bob");
    let bob_id = bob.id().to_string();
    vauchi.add_contact(bob).expect("contact");
    vauchi.block_contact(&bob_id).expect("block");
    vauchi.archive_contact(&bob_id).expect("archive");
    vauchi.ignore_contact(&bob_id).expect("ignore");
    vauchi
        .add_personal_note(&bob_id, "met at the station")
        .expect("note");
}

fn add_and_remove_a_phone(vauchi: &Vauchi) {
    let field = ContactField::new(FieldType::Phone, "Phone", "+41 79 000 00 00", 0);
    let field_id = field.id().to_string();
    vauchi.add_own_field(field).expect("field");
    assert!(vauchi.remove_own_field_by_id(&field_id).expect("remove"));
}

/// What a normal session and a duress session each journal for the tablet
/// after the same edits.
pub struct JournaledAfterTheSameEdits {
    pub real: Vec<SyncItem>,
    pub under_duress: Vec<SyncItem>,
}

pub fn the_same_edits_in_both_modes() -> JournaledAfterTheSameEdits {
    let (normal, normal_registry, tablet) = alice(APP_PIN, AuthMode::Normal);
    let (mut duress, duress_registry, duress_tablet) = alice(DURESS_PIN, AuthMode::Duress);
    for vauchi in [&normal, &duress] {
        add_and_annotate_bob(vauchi);
        add_and_remove_a_phone(vauchi);
    }
    // The real journal is out of the foreground's reach under duress: the
    // app password brings the real profile back, which journals what the
    // session's edits owe.
    assert_eq!(
        duress.authenticate(APP_PIN).expect("unlock"),
        AuthMode::Normal,
        "the real profile did not come back"
    );
    JournaledAfterTheSameEdits {
        real: journaled_for_tablet(&normal, normal_registry, &tablet),
        under_duress: journaled_for_tablet(&duress, duress_registry, &duress_tablet),
    }
}

pub fn assert_nothing_real_is_journaled(journaled: &JournaledAfterTheSameEdits) {
    assert!(
        !journaled.under_duress.is_empty(),
        "the duress session journaled nothing, so its sync carries nothing to look real"
    );
    let non_cover: Vec<_> = journaled
        .under_duress
        .iter()
        .filter(|item| !matches!(item, SyncItem::Cover { .. }))
        .collect();
    assert!(
        non_cover.is_empty(),
        "journaled for the tablet under duress: {non_cover:?}"
    );
    assert!(
        journaled
            .real
            .iter()
            .any(|item| !matches!(item, SyncItem::Cover { .. })),
        "the same edits journal nothing real in a normal session, so nothing was hidden"
    );
}

pub fn assert_cover_has_the_real_items_lengths(journaled: &JournaledAfterTheSameEdits) {
    let lengths = |items: &[SyncItem]| items.iter().map(serialized_len).collect::<Vec<usize>>();
    assert_eq!(
        journaled.under_duress.len(),
        journaled.real.len(),
        "the duress session journaled a different number of items"
    );
    assert_eq!(
        lengths(&journaled.under_duress),
        lengths(&journaled.real),
        "a cover item has another length than the real item it stands for"
    );
}

/// A device that receives a cover item applies nothing.
pub fn assert_a_received_cover_item_changes_nothing() {
    let vauchi = create_vauchi_with_identity("Alice");
    vauchi
        .add_own_field(ContactField::new(
            FieldType::Phone,
            "Phone",
            "+41 79 000 00 00",
            0,
        ))
        .expect("field");
    let before = vauchi.own_card().expect("card").expect("own card");
    let real_item = SyncItem::CardFieldSynced {
        field: ContactField::new(FieldType::Custom, "Email", "a@b.example", 0),
        field_visibility: None,
        timestamp: 9,
    };
    let cover = SyncItem::cover_of(&real_item, |buffer| buffer.fill(0xa5)).expect("cover");
    assert!(
        matches!(cover, SyncItem::Cover { .. }),
        "the stand-in is not a cover item: {cover:?}"
    );

    vauchi
        .apply_sync_items(vec![cover])
        .expect("a cover item applies");

    let after = vauchi.own_card().expect("card").expect("own card");
    assert_eq!(
        after.display_name(),
        before.display_name(),
        "a cover item renamed the card"
    );
    assert_eq!(
        after.fields(),
        before.fields(),
        "a cover item changed the card's fields"
    );
}
