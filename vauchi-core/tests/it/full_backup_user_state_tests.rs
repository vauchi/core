// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What a full password backup keeps of the state only its owner holds,
//! as it stands today (vauchi/private#1514): each row exports the
//! annotated profile with `export_full_backup`, restores it on a fresh
//! install with `import_full_backup` and reads the item back through the
//! getter the apps use. An `assert_lost` row pins today's loss; the change
//! that carries the item turns it into an `assert_kept` row.

use std::collections::{HashMap, HashSet};
use std::fmt::Debug;

use vauchi_core::Vauchi;
use vauchi_core::contact::FieldVisibility;
use vauchi_core::contact::display::{AvatarPreference, DisplayNamePreference};

use crate::common::annotated_profile::{AnnotatedProfile, annotated_profile};

fn restored() -> (AnnotatedProfile, Vauchi) {
    let profile = annotated_profile();
    let fresh = profile.restored_from_full_backup();
    for contact in [
        &profile.bob,
        &profile.carol,
        &profile.dan,
        &profile.erin,
        &profile.fay,
    ] {
        assert!(
            fresh.get_contact(contact).unwrap().is_some(),
            "the restore lost a whole contact"
        );
    }
    (profile, fresh)
}

/// The item is set on the profile and the restore reads it back unchanged.
fn assert_kept<T: PartialEq + Debug>(
    item: &str,
    unset: T,
    read: impl Fn(&Vauchi, &AnnotatedProfile) -> T,
) {
    let (profile, fresh) = restored();
    let held = read(&profile.alice, &profile);
    assert_ne!(held, unset, "{item}: the profile does not hold it");
    assert_eq!(
        read(&fresh, &profile),
        held,
        "{item}: the restore changed it"
    );
}

/// The item is set on the profile and the restore reads it as unset.
fn assert_lost<T: PartialEq + Debug>(
    item: &str,
    unset: T,
    read: impl Fn(&Vauchi, &AnnotatedProfile) -> T,
) {
    let (profile, fresh) = restored();
    assert_ne!(
        read(&profile.alice, &profile),
        unset,
        "{item}: the profile does not hold it"
    );
    assert_eq!(
        read(&fresh, &profile),
        unset,
        "{item}: a full backup no longer loses it; make this row `assert_kept`"
    );
}

fn display_names(vauchi: &Vauchi, contact: &str) -> (Option<String>, DisplayNamePreference) {
    let options = vauchi.get_contact_display_options(contact).unwrap();
    (
        vauchi.get_contact_nickname(contact).unwrap(),
        options.active_name_preference,
    )
}

// @internal — characterization of a full backup's loss (vauchi/private#1514)
#[test]
fn a_full_backup_loses_a_contacts_personal_note() {
    assert_lost("personal note", None, |v, p| {
        v.read_personal_note(&p.bob).unwrap()
    });
}

// @internal — characterization of a full backup's loss (vauchi/private#1514)
#[test]
fn a_full_backup_loses_a_contacts_note_on_a_field() {
    assert_lost("note on a contact's field", HashMap::new(), |v, p| {
        v.load_contact_field_notes(&p.bob).unwrap()
    });
}

// @internal — characterization of a full backup's loss (vauchi/private#1514)
#[test]
fn a_full_backup_loses_a_contacts_nickname() {
    assert_lost("nickname", None, |v, p| {
        v.get_contact_nickname(&p.bob).unwrap()
    });
}

// @internal — characterization of a full backup's loss (vauchi/private#1514)
#[test]
fn a_full_backup_loses_a_contacts_edited_display_name() {
    assert_lost(
        "display name set with set_contact_display_name",
        (None, DisplayNamePreference::Primary),
        |v, p| display_names(v, &p.carol),
    );
}

// @internal — characterization of a full backup's loss (vauchi/private#1514)
#[test]
fn a_full_backup_loses_a_contacts_name_preference() {
    assert_lost(
        "display name preference",
        DisplayNamePreference::Primary,
        |v, p| display_names(v, &p.bob).1,
    );
}

// @internal — characterization of a full backup's loss (vauchi/private#1514)
#[test]
fn a_full_backup_loses_the_names_a_contact_shared() {
    assert_lost("names the contact shared", Vec::new(), |v, p| {
        v.list_contact_shared_names(&p.bob).unwrap()
    });
}

// @internal — characterization of a full backup's loss (vauchi/private#1514)
#[test]
fn a_full_backup_loses_the_pictures_a_contact_shared() {
    assert_lost("pictures the contact shared", Vec::new(), |v, p| {
        v.list_contact_shared_avatars(&p.bob)
            .unwrap()
            .into_iter()
            .map(|avatar| avatar.avatar_hash)
            .collect::<Vec<_>>()
    });
}

// @internal — characterization of a full backup's loss (vauchi/private#1514)
#[test]
fn a_full_backup_loses_a_contacts_custom_picture() {
    assert_lost("custom picture", None, |v, p| {
        v.get_contact_custom_avatar(&p.bob).unwrap()
    });
}

// @internal — characterization of a full backup's loss (vauchi/private#1514)
#[test]
fn a_full_backup_loses_a_contacts_picture_preference() {
    assert_lost("picture preference", AvatarPreference::Primary, |v, p| {
        v.get_contact_display_options(&p.bob)
            .unwrap()
            .active_avatar_preference
    });
}

// @internal — characterization of a full backup's loss (vauchi/private#1514)
#[test]
fn a_full_backup_loses_a_contacts_tags() {
    assert_lost("tags", Vec::new(), |v, p| {
        v.tags_for_contact(&p.bob)
            .unwrap()
            .into_iter()
            .map(|tag| tag.name)
            .collect::<Vec<_>>()
    });
}

// @internal — characterization of a full backup's loss (vauchi/private#1514)
#[test]
fn a_full_backup_loses_where_a_contact_was_met() {
    assert_lost("exchange location", None, |v, p| {
        v.exchange_location(&p.bob).unwrap()
    });
}

// @internal — characterization of a full backup's loss (vauchi/private#1514)
#[test]
fn a_full_backup_loses_the_guardian_groups() {
    assert_lost("guardian groups", Vec::new(), |v, _| {
        v.guardian_groups().unwrap()
    });
}

// @scenario: backup_format_versioning :: Password backup preserves sharing and contact state
#[test]
fn a_full_backup_keeps_a_favourite() {
    assert_kept("favourite", false, |v, p| {
        v.get_contact(&p.bob).unwrap().unwrap().is_favorite()
    });
}

// @scenario: backup_format_versioning :: Password backup preserves sharing and contact state
#[test]
fn a_full_backup_keeps_a_verified_fingerprint() {
    assert_kept("verified fingerprint", false, |v, p| {
        v.get_contact(&p.bob)
            .unwrap()
            .unwrap()
            .is_fingerprint_verified()
    });
}

// @scenario: backup_format_versioning :: Password backup preserves sharing and contact state
#[test]
fn a_full_backup_keeps_a_contact_trusted_for_recovery() {
    assert_kept("trusted for recovery", false, |v, p| {
        v.get_contact(&p.bob)
            .unwrap()
            .unwrap()
            .is_recovery_trusted()
    });
}

// @scenario: backup_format_versioning :: Password backup preserves sharing and contact state
#[test]
fn a_full_backup_keeps_a_hidden_contact() {
    assert_kept("hidden", false, |v, p| {
        v.get_contact(&p.carol).unwrap().unwrap().is_hidden()
    });
}

// @scenario: backup_format_versioning :: Password backup preserves sharing and contact state
#[test]
fn a_full_backup_keeps_a_blocked_contact() {
    assert_kept("blocked", false, |v, p| {
        v.get_contact(&p.erin).unwrap().unwrap().is_blocked()
    });
}

// @scenario: backup_format_versioning :: Password backup preserves sharing and contact state
#[test]
fn a_full_backup_keeps_an_archived_contact() {
    assert_kept("archived", None, |v, p| {
        v.get_contact(&p.dan).unwrap().unwrap().archived_at()
    });
}

// @scenario: backup_format_versioning :: Password backup preserves sharing and contact state
#[test]
fn a_full_backup_keeps_an_ignored_contact() {
    assert_kept("ignored", None, |v, p| {
        v.get_contact(&p.fay).unwrap().unwrap().ignored_at()
    });
}

// @scenario: backup_format_versioning :: Password backup preserves sharing and contact state
#[test]
fn a_full_backup_keeps_a_contacts_visibility_override() {
    assert_kept("visibility override", HashMap::new(), |v, p| {
        v.get_contact_visibility_overrides(&p.bob).unwrap()
    });
}

// @scenario: backup_format_versioning :: Password backup preserves sharing and contact state
#[test]
fn a_full_backup_keeps_a_labels_name_and_members() {
    assert_kept(
        "label name and members",
        (String::new(), HashSet::new()),
        |v, p| {
            let label = v.get_group(&p.label).unwrap();
            (label.name().to_string(), label.contacts().clone())
        },
    );
}

// @scenario: backup_format_versioning :: Password backup preserves sharing and contact state
#[test]
fn a_full_backup_keeps_the_fields_a_label_shows() {
    assert_kept("label's visible fields", HashSet::new(), |v, p| {
        v.get_group(&p.label).unwrap().visible_fields().clone()
    });
}

// @scenario: backup_format_versioning :: Password backup preserves sharing and contact state
#[test]
fn a_full_backup_keeps_a_labels_display_name_override() {
    assert_kept("label's display name override", None, |v, p| {
        v.get_group(&p.label)
            .unwrap()
            .display_name_override()
            .map(str::to_string)
    });
}

// @scenario: backup_format_versioning :: Password backup preserves sharing and contact state
#[test]
fn a_full_backup_keeps_a_labels_bio_override() {
    assert_kept("label's bio override", None, |v, p| {
        v.get_group(&p.label)
            .unwrap()
            .bio_override()
            .map(str::to_string)
    });
}

// @scenario: backup_format_versioning :: Password backup preserves sharing and contact state
#[test]
fn a_full_backup_keeps_a_labels_picture_override() {
    assert_kept("label's picture override", None, |v, p| {
        v.get_group(&p.label)
            .unwrap()
            .avatar_override()
            .map(<[u8]>::to_vec)
    });
}

// @scenario: backup_format_versioning :: Password backup preserves sharing and contact state
#[test]
fn a_full_backup_keeps_the_own_cards_picture() {
    assert_kept("own card picture", None, |v, _| {
        v.own_card().unwrap().unwrap().avatar().map(<[u8]>::to_vec)
    });
}

// @scenario: backup_format_versioning :: Password backup preserves sharing and contact state
#[test]
fn a_full_backup_keeps_the_own_cards_bio() {
    assert_kept("own card bio", None, |v, _| {
        v.own_card().unwrap().unwrap().bio().map(str::to_string)
    });
}

// @scenario: backup_format_versioning :: Password backup preserves sharing and contact state
#[test]
fn a_full_backup_keeps_an_own_field_made_private() {
    assert_kept(
        "own field made private",
        FieldVisibility::Everyone,
        |v, p| {
            v.own_card()
                .unwrap()
                .unwrap()
                .field_visibility()
                .get(&p.phone)
                .clone()
        },
    );
}
