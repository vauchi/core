// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What a guardian backup carries of the state only its owner holds, as it
//! stands today (vauchi/private#1514). The annotated profile's guardian
//! backup is split for three guardians and opened with two of their
//! re-sealed shares, as recovery needs; each row reads the
//! opened envelope, its contacts as `restore_contacts_from_envelope`
//! rebuilds them. Writing the envelope into a phone needs the backup
//! delivered to the guardians first, so no row drives that step.

use std::collections::BTreeSet;
use std::fmt::Debug;

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use vauchi_core::contact::{Contact, FieldVisibility};
use vauchi_core::{FullBackupEnvelope, LabelSection, Vauchi, restore_contacts_from_envelope};

use crate::common::annotated_profile::{AnnotatedProfile, annotated_profile};
use crate::common::helpers::create_vauchi_with_identity;

fn signing_key(vauchi: &Vauchi) -> [u8; 32] {
    *vauchi.identity().unwrap().signing_public_key()
}

fn opened() -> (AnnotatedProfile, FullBackupEnvelope) {
    let profile = annotated_profile();
    // Shamir needs three shares at least and two to recover.
    let guardians = ["G1", "G2", "G3"].map(create_vauchi_with_identity);
    let new_phone = create_vauchi_with_identity("New phone");
    let (backup, sealed) = profile
        .alice
        .export_guardian_backup_with_shards(&guardians.each_ref().map(signing_key), 2)
        .unwrap();
    let shares: Vec<Vec<u8>> = guardians
        .iter()
        .zip(&sealed)
        .take(2)
        .map(|(guardian, share)| {
            guardian
                .respond_to_recovery(share, &signing_key(&new_phone))
                .unwrap()
        })
        .collect();
    let envelope = new_phone.recover_guardian_backup(&backup, &shares).unwrap();
    (profile, envelope)
}

fn contact(envelope: &FullBackupEnvelope, id: &str) -> Option<Contact> {
    restore_contacts_from_envelope(envelope)
        .unwrap()
        .into_iter()
        .find(|contact| contact.id() == id)
}

fn found(envelope: &FullBackupEnvelope, id: &str) -> Contact {
    contact(envelope, id).expect("the guardian backup lost a whole contact")
}

fn held(profile: &AnnotatedProfile, id: &str) -> Contact {
    profile.alice.get_contact(id).unwrap().unwrap()
}

/// `held` is the profile's value; `carried` is what the backup holds.
fn assert_row<T: PartialEq + Debug>(item: &str, held: T, carried: T, unset: T, kept: bool) {
    assert_ne!(held, unset, "{item}: the profile does not hold it");
    let expected = if kept { held } else { unset };
    assert_eq!(
        carried, expected,
        "{item}: the guardian backup no longer does what this row pins"
    );
}

fn label<'a>(envelope: &'a FullBackupEnvelope, profile: &AnnotatedProfile) -> &'a LabelSection {
    envelope
        .sections
        .labels
        .iter()
        .find(|label| label.label_id == profile.label)
        .expect("the guardian backup lost the label")
}

fn keys(value: serde_json::Value) -> BTreeSet<String> {
    value.as_object().unwrap().keys().cloned().collect()
}

// @internal — characterization of a guardian backup (vauchi/private#1514)
#[test]
fn a_guardian_backup_keeps_a_verified_fingerprint_and_recovery_trust() {
    let (profile, envelope) = opened();
    let held = held(&profile, &profile.bob);
    let bob = found(&envelope, &profile.bob);
    assert_row(
        "verified fingerprint",
        held.is_fingerprint_verified(),
        bob.is_fingerprint_verified(),
        false,
        true,
    );
    assert_row(
        "trusted for recovery",
        held.is_recovery_trusted(),
        bob.is_recovery_trusted(),
        false,
        true,
    );
}

// @internal — characterization of a guardian backup's loss (vauchi/private#1514)
#[test]
fn a_guardian_backup_loses_a_favourite() {
    let (profile, envelope) = opened();
    let held = held(&profile, &profile.bob);
    let bob = found(&envelope, &profile.bob);
    assert_row(
        "favourite",
        held.is_favorite(),
        bob.is_favorite(),
        false,
        false,
    );
}

// @internal — characterization of a guardian backup's loss (vauchi/private#1514)
#[test]
fn a_guardian_backup_loses_hidden_and_blocked() {
    let (profile, envelope) = opened();
    assert_row(
        "hidden",
        held(&profile, &profile.carol).is_hidden(),
        found(&envelope, &profile.carol).is_hidden(),
        false,
        false,
    );
    assert_row(
        "blocked",
        held(&profile, &profile.erin).is_blocked(),
        found(&envelope, &profile.erin).is_blocked(),
        false,
        false,
    );
}

// @internal — characterization of a guardian backup's loss (vauchi/private#1514)
#[test]
fn a_guardian_backup_loses_an_archived_contact_whole() {
    let (profile, envelope) = opened();
    assert_row(
        "archived contact",
        held(&profile, &profile.dan).archived_at().is_some(),
        contact(&envelope, &profile.dan).is_some(),
        false,
        false,
    );
}

// @internal — characterization of a guardian backup's loss (vauchi/private#1514)
#[test]
fn a_guardian_backup_keeps_an_ignored_contact_but_not_its_flag() {
    let (profile, envelope) = opened();
    let fay = contact(&envelope, &profile.fay);
    assert!(
        fay.is_some(),
        "ignored contact: the guardian backup left it out"
    );
    assert_row(
        "ignored",
        held(&profile, &profile.fay).ignored_at(),
        fay.and_then(|fay| fay.ignored_at()),
        None,
        false,
    );
}

// @internal — characterization of a guardian backup (vauchi/private#1514)
#[test]
fn a_guardian_backup_keeps_a_labels_name_members_and_fields() {
    let (profile, envelope) = opened();
    let held = profile.alice.get_group(&profile.label).unwrap();
    let label = label(&envelope, &profile);
    assert_row(
        "label name",
        held.name().to_string(),
        label.name.clone(),
        String::new(),
        true,
    );
    assert_row(
        "label members",
        held.contacts().iter().cloned().collect::<BTreeSet<_>>(),
        label.contacts.iter().cloned().collect(),
        BTreeSet::new(),
        true,
    );
    assert_row(
        "label's visible fields",
        held.visible_fields()
            .iter()
            .cloned()
            .collect::<BTreeSet<_>>(),
        label.visible_fields.iter().cloned().collect(),
        BTreeSet::new(),
        true,
    );
}

// @internal — characterization of a guardian backup's loss (vauchi/private#1514)
#[test]
fn a_guardian_backup_has_no_place_for_a_labels_overrides() {
    let (profile, envelope) = opened();
    let held = profile.alice.get_group(&profile.label).unwrap();
    assert!(
        held.display_name_override().is_some()
            && held.bio_override().is_some()
            && held.avatar_override().is_some(),
        "the profile's label holds no override"
    );
    assert_eq!(
        keys(serde_json::to_value(label(&envelope, &profile)).unwrap()),
        BTreeSet::from(["contacts", "label_id", "name", "visible_fields"].map(String::from)),
        "label display name, bio and picture overrides: the guardian backup's \
         label section changed"
    );
}

// @internal — characterization of a guardian backup (vauchi/private#1514)
#[test]
fn a_guardian_backup_keeps_the_own_cards_picture_bio_and_private_field() {
    let (profile, envelope) = opened();
    let held = profile.alice.own_card().unwrap().unwrap();
    let card = envelope.sections.own_card.as_ref().unwrap();
    assert_row("own card picture", held.avatar(), card.avatar(), None, true);
    assert_row("own card bio", held.bio(), card.bio(), None, true);
    assert_row(
        "own field made private",
        held.field_visibility().get(&profile.phone),
        card.field_visibility().get(&profile.phone),
        &FieldVisibility::Everyone,
        true,
    );
}

// @internal — characterization of a guardian backup's loss (vauchi/private#1514)
#[test]
fn a_guardian_backup_has_no_place_for_contact_annotations() {
    let (profile, envelope) = opened();
    assert!(
        profile
            .alice
            .read_personal_note(&profile.bob)
            .unwrap()
            .is_some()
            && profile
                .alice
                .get_contact_nickname(&profile.bob)
                .unwrap()
                .is_some()
            && !profile
                .alice
                .get_contact_visibility_overrides(&profile.bob)
                .unwrap()
                .is_empty(),
        "the profile's contact holds no annotation"
    );
    let sections = serde_json::to_value(&envelope.sections).unwrap();
    assert_eq!(
        keys(sections.clone()),
        BTreeSet::from(["contacts", "identity", "labels", "own_card"].map(String::from)),
        "notes, field notes, nicknames, display and picture preferences, \
         shared names and pictures, custom pictures, tags, exchange places, \
         visibility overrides and guardian groups: the guardian backup's \
         sections changed"
    );
    for entry in sections["contacts"].as_array().unwrap() {
        assert_eq!(
            keys(entry.clone()),
            BTreeSet::from(["card_json", "display_name", "id", "kind"].map(String::from)),
            "a guardian backup's contact entry changed"
        );
        assert_eq!(
            keys(entry["kind"].clone()),
            BTreeSet::from(EXCHANGED_KIND.map(String::from)),
            "a guardian backup's exchanged-contact kind changed"
        );
    }
    let text = sections.to_string();
    for (item, value) in annotation_values(&profile) {
        assert!(
            !text.contains(&value),
            "{item}: the guardian backup now carries it; make this row pin it"
        );
    }
}

const EXCHANGED_KIND: [&str; 7] = [
    "exchange_timestamp",
    "fingerprint_verified",
    "public_key_b64",
    "recovery_trusted",
    "shared_key_b64",
    "type",
    "visibility_rules_json",
];

/// Each annotation the profile holds, as text that would appear anywhere
/// in the serialized envelope, inside a card's JSON string included.
fn annotation_values(profile: &AnnotatedProfile) -> Vec<(&'static str, String)> {
    let alice = &profile.alice;
    let bob = profile.bob.as_str();
    let mut values = vec![
        (
            "personal note",
            alice.read_personal_note(bob).unwrap().unwrap(),
        ),
        (
            "nickname",
            alice.get_contact_nickname(bob).unwrap().unwrap(),
        ),
        (
            "edited display name",
            alice.get_contact_nickname(&profile.carol).unwrap().unwrap(),
        ),
        (
            "custom picture",
            BASE64.encode(alice.get_contact_custom_avatar(bob).unwrap().unwrap()),
        ),
        (
            "exchange location",
            alice
                .exchange_location(bob)
                .unwrap()
                .unwrap()
                .latitude
                .to_string(),
        ),
    ];
    for name in alice.list_contact_shared_names(bob).unwrap() {
        values.push(("shared name", name.name));
    }
    for avatar in alice.list_contact_shared_avatars(bob).unwrap() {
        values.push(("shared picture", avatar.avatar_hash));
    }
    for tag in alice.tags_for_contact(bob).unwrap() {
        values.push(("tag", tag.name));
    }
    for note in alice.load_contact_field_notes(bob).unwrap().into_values() {
        values.push(("field note", BASE64.encode(&note)));
        values.push(("field note", String::from_utf8(note).unwrap()));
    }
    assert_eq!(values.len(), 10, "the profile lost an annotation");
    values
}
