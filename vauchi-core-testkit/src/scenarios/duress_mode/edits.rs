// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What a duress session changes, what it leaves alone, and what a lock and
//! a real login find afterwards.

use vauchi_core::activity_log::RETENTION_SECS;
use vauchi_core::{AuthMode, Vauchi};

use super::{APP_PIN, DURESS_PIN};

/// What the real profile holds, read while it is the one in front.
#[derive(Debug, Clone, PartialEq)]
pub struct Footprint {
    pub own_name: String,
    pub signing_key: [u8; 32],
    pub contacts: Vec<String>,
    pub groups: Vec<String>,
    pub tags: Vec<String>,
    pub places: Vec<String>,
    pub pending_updates: usize,
    pub activity_rows: usize,
}

impl Footprint {
    pub fn of(vauchi: &Vauchi) -> Self {
        let mut contacts: Vec<String> = vauchi
            .list_contacts()
            .expect("contacts")
            .iter()
            .map(|contact| contact.display_name().to_string())
            .collect();
        contacts.sort();
        let now = vauchi.clock().unix_seconds();
        Footprint {
            own_name: vauchi
                .own_card()
                .expect("card")
                .expect("own card")
                .display_name()
                .to_string(),
            signing_key: *vauchi.identity().expect("identity").signing_public_key(),
            contacts,
            groups: vauchi
                .list_groups()
                .expect("groups")
                .iter()
                .map(|group| group.name().to_string())
                .collect(),
            tags: vauchi
                .list_tags()
                .expect("tags")
                .iter()
                .map(|tag| tag.name.clone())
                .collect(),
            places: vauchi
                .list_places()
                .expect("places")
                .iter()
                .map(|place| place.name.clone())
                .collect(),
            pending_updates: vauchi
                .storage()
                .pending()
                .count_all_pending_updates()
                .expect("pending updates"),
            activity_rows: vauchi
                .storage()
                .activity_log()
                .activity_log_query_recent(now, RETENTION_SECS)
                .expect("activity log")
                .len(),
        }
    }
}

pub fn assert_real_profile_unchanged(before: &Footprint, vauchi: &Vauchi) {
    let after = Footprint::of(vauchi);
    assert_eq!(after.own_name, before.own_name, "the real card was renamed");
    assert_eq!(
        after.signing_key, before.signing_key,
        "the real identity is not the one that was in front before"
    );
    assert_eq!(after.contacts, before.contacts, "the real contacts changed");
    assert_eq!(after.groups, before.groups, "the real groups changed");
    assert_eq!(after.tags, before.tags, "the real tags changed");
    assert_eq!(after.places, before.places, "the real places changed");
    assert_eq!(
        after.pending_updates, before.pending_updates,
        "the session queued something for a contact"
    );
    assert_eq!(
        after.activity_rows, before.activity_rows,
        "the session left a row in the real activity log"
    );
}

fn unlock(vauchi: &mut Vauchi, credential: &str, expected: AuthMode) {
    assert_eq!(
        vauchi.authenticate(credential).expect("unlock"),
        expected,
        "the credential opened the wrong profile"
    );
}

pub fn unlock_real(vauchi: &mut Vauchi) {
    unlock(vauchi, APP_PIN, AuthMode::Normal);
}

pub fn unlock_duress(vauchi: &mut Vauchi) {
    unlock(vauchi, DURESS_PIN, AuthMode::Duress);
}

// ── Editing the card under duress ───────────────────────────────────────────

pub fn own_name(vauchi: &Vauchi) -> String {
    vauchi
        .own_card()
        .expect("card")
        .expect("own card")
        .display_name()
        .to_string()
}

pub fn assert_own_name(vauchi: &Vauchi, expected: &str, what: &str) {
    assert_eq!(own_name(vauchi), expected, "{what}");
}

/// A lock and a second duress unlock keep the edit; the real card is as it was.
pub fn assert_edit_survives_a_second_unlock(vauchi: &mut Vauchi, edited_name: &str) {
    unlock_duress(vauchi);
    assert_own_name(
        vauchi,
        edited_name,
        "an edit that vanished would give duress mode away",
    );
}

pub fn assert_real_card_untouched_by_the_edit(
    vauchi: &mut Vauchi,
    before: &Footprint,
    edited_name: &str,
) {
    unlock_real(vauchi);
    assert_ne!(
        own_name(vauchi),
        edited_name,
        "the duress edit reached the real card"
    );
    assert_real_profile_unchanged(before, vauchi);
}

/// Turning duress off and on again gives a fresh copy of the real profile:
/// what a duress session made does not outlive it.
pub fn assert_disabling_duress_discards_what_the_session_made(
    vauchi: &mut Vauchi,
    before: &Footprint,
) {
    unlock_real(vauchi);
    vauchi.disable_duress().expect("disable duress");
    vauchi
        .setup_duress_pin_with_biometric_unlock(DURESS_PIN)
        .expect("set duress up again");
    unlock_duress(vauchi);
    let now = Footprint::of(vauchi);
    assert_eq!(
        now.own_name, before.own_name,
        "an edit to the card outlived disabling duress"
    );
    assert_eq!(
        now.groups, before.groups,
        "a group outlived disabling duress"
    );
    assert_eq!(now.tags, before.tags, "a tag outlived disabling duress");
    assert_eq!(
        now.places, before.places,
        "a place outlived disabling duress"
    );
}

// ── Groups, tags and places made under duress ───────────────────────────────

pub fn make_a_group_a_tag_and_a_place(vauchi: &Vauchi) {
    vauchi.create_group("Work").expect("group");
    vauchi.create_tag("books").expect("tag");
    vauchi.create_named_place("Bern", 46.9, 7.4).expect("place");
}

pub fn assert_group_tag_and_place_present(vauchi: &Vauchi) {
    let now = Footprint::of(vauchi);
    assert_eq!(
        now.groups,
        ["Work"],
        "a group that vanished after a lock would give duress mode away"
    );
    assert_eq!(now.tags, ["books"], "the tag vanished after the lock");
    assert_eq!(now.places, ["Bern"], "the place vanished after the lock");
}

pub fn assert_real_vocabulary_unchanged(vauchi: &mut Vauchi, before: &Footprint) {
    unlock_real(vauchi);
    let now = Footprint::of(vauchi);
    assert_eq!(now.groups, before.groups, "the real groups changed");
    assert_eq!(now.tags, before.tags, "the real tags changed");
    assert_eq!(now.places, before.places, "the real places changed");
}

/// What the real profile keeps for a contact: a tag, a place and a group.
pub const REAL_VOCABULARY_MARKERS: [&str; 3] = ["RealTagX", "RealPlaceY", "RealGroupZ"];

/// Gives the real profile a tag, a named place and a group around
/// `contact_id`, then enters duress again. Returns the group's id.
pub fn plant_real_vocabulary_and_return_to_duress(vauchi: &mut Vauchi, contact_id: &str) -> String {
    unlock_real(vauchi);
    vauchi
        .add_tag_to_contact(contact_id, "RealTagX")
        .expect("tag");
    vauchi
        .set_exchange_location(contact_id, 47.0, 8.0)
        .expect("location");
    vauchi
        .name_exchange_place(contact_id, "RealPlaceY")
        .expect("place");
    let group = vauchi.create_group("RealGroupZ").expect("group");
    vauchi
        .add_contact_to_group(group.id(), contact_id)
        .expect("member");
    unlock_duress(vauchi);
    group.id().to_string()
}
