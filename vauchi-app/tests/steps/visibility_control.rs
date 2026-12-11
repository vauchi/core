// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Visibility Control steps: one contact's view of one entry, on Alice's side
//! and on the contact's own device. Every body runs a phase of
//! `vauchi_core_testkit::scenarios::visibility_labels`, the same one the
//! Core integration tests run.

use cucumber::{given, then, when};
use vauchi_core_testkit::scenarios::visibility_labels::{self as labels, entry_label};

use super::visibility_labels::{bring_online, deleted, entry_in_play};
use crate::VauchiWorld;

fn own_entries(world: &VauchiWorld) -> Vec<String> {
    world
        .vauchi
        .own_card()
        .unwrap()
        .expect("Alice has no card")
        .fields()
        .iter()
        .map(|field| field.label().to_string())
        .collect()
}

// ── One contact's view of one entry ─────────────────────────────

#[given(expr = "my {string} {word} is hidden from Dave")]
fn hidden_from_dave(world: &mut VauchiWorld, qualifier: String, kind: String) {
    let (entry, dave) = (entry_label(&qualifier, &kind), world.contact_id("Dave"));
    labels::set_contact_sees(&world.vauchi, &dave, &entry, false);
    labels::assert_contact_sees(&world.vauchi, "Dave", &dave, &entry, false);
}

#[given(expr = "my {string} {word} is visible to Dave")]
fn visible_to_dave(world: &mut VauchiWorld, qualifier: String, kind: String) {
    let (entry, dave) = (entry_label(&qualifier, &kind), world.contact_id("Dave"));
    labels::set_contact_sees(&world.vauchi, &dave, &entry, true);
    labels::assert_contact_sees(&world.vauchi, "Dave", &dave, &entry, true);
}

/// The entry is out for every other contact, so hiding it from Dave hides
/// something that exists.
#[given(expr = "I have a {string} {word} hidden from Dave")]
fn hidden_from_dave_alone(world: &mut VauchiWorld, qualifier: String, kind: String) {
    let entry = entry_label(&qualifier, &kind);
    labels::hide_from_only(&world.vauchi, "Dave", &world.contact_id("Dave"), &entry);
    world.label_notes.entry = Some(entry);
}

#[when(expr = "I make {string} {word} visible to Dave")]
fn make_visible_to_dave(world: &mut VauchiWorld, qualifier: String, kind: String) {
    let entry = entry_label(&qualifier, &kind);
    labels::set_contact_sees(&world.vauchi, &world.contact_id("Dave"), &entry, true);
}

#[when(expr = "I hide {string} {word} from Dave")]
fn hide_from_dave(world: &mut VauchiWorld, qualifier: String, kind: String) {
    let entry = entry_label(&qualifier, &kind);
    labels::set_contact_sees(&world.vauchi, &world.contact_id("Dave"), &entry, false);
}

// ── What the contact's device receives ──────────────────────────

/// Dave's device caught up on Alice's card and is not connected now.
#[given("Dave is offline")]
fn dave_is_offline(world: &mut VauchiWorld) {
    bring_online(world, "Dave");
}

#[then("the update should be queued for Dave")]
fn update_queued_for_dave(world: &mut VauchiWorld) {
    world
        .label_notes
        .peer("Dave")
        .assert_update_waiting(&world.vauchi);
}

#[then(expr = "when {word} comes online")]
fn when_comes_online(world: &mut VauchiWorld, name: String) {
    world.label_notes.receive(&world.vauchi, &name);
}

#[then(expr = "{word} should receive the update")]
fn received_the_update(world: &mut VauchiWorld, name: String) {
    world.label_notes.peer(&name).assert_received_an_update();
}

#[then(expr = "{word} should receive an encrypted update")]
fn receives_encrypted_update(world: &mut VauchiWorld, name: String) {
    world.label_notes.receive(&world.vauchi, &name);
    world
        .label_notes
        .peer(&name)
        .assert_received_encrypted(&world.vauchi);
}

#[then(expr = "{word} should now see my {string} phone number")]
fn now_sees_phone_number(world: &mut VauchiWorld, name: String, qualifier: String) {
    world
        .label_notes
        .peer(&name)
        .assert_newly_holds(&world.vauchi, &entry_label(&qualifier, "phone"));
}

#[then(regex = r#"^my "([^"]+)" (\w+) should be removed from (\w+)'s view$"#)]
fn removed_from_view(world: &mut VauchiWorld, qualifier: String, kind: String, name: String) {
    world
        .label_notes
        .peer(&name)
        .assert_no_longer_holds(&world.vauchi, &entry_label(&qualifier, &kind));
}

#[then(expr = "{word} should see the updated contact card")]
fn sees_updated_card(world: &mut VauchiWorld, name: String) {
    let peer = world.label_notes.peer(&name);
    peer.assert_received_an_update();
    peer.assert_holds_what_alice_sends(&world.vauchi);
}

#[when(expr = "I exchange contacts with {string}")]
fn exchange_with(world: &mut VauchiWorld, name: String) {
    let id = world.label_notes.exchange(&world.vauchi, &name, |_| {});
    world.contacts.insert(name, id);
}

#[then(expr = "{word} should see all four of my contact fields")]
fn sees_all_four(world: &mut VauchiWorld, name: String) {
    labels::assert_entry_count(&world.vauchi, 4);
    let entries = own_entries(world);
    let entries: Vec<&str> = entries.iter().map(String::as_str).collect();
    world
        .label_notes
        .peer(&name)
        .assert_holds_exactly(&world.vauchi, &entries);
}

#[then(expr = "{word} should not see the {string} {word} field")]
fn does_not_see_field(world: &mut VauchiWorld, name: String, qualifier: String, kind: String) {
    world
        .label_notes
        .peer(&name)
        .assert_does_not_hold(&world.vauchi, &entry_label(&qualifier, &kind));
}

#[then(expr = "{word} should have no indication that the field exists")]
fn no_indication_of_field(world: &mut VauchiWorld, name: String) {
    world
        .label_notes
        .peer(&name)
        .assert_holds_what_alice_sends(&world.vauchi);
}

#[then(expr = "the data sent to {word} should not contain the hidden field")]
fn sent_data_lacks_field(world: &mut VauchiWorld, name: String) {
    let entry = entry_in_play(world);
    world
        .label_notes
        .peer(&name)
        .assert_sent_nothing_of(&world.vauchi, &entry);
}

// ── A deleted contact coming back ───────────────────────────────

#[then(expr = "if I later re-add {word}, default visibility should apply")]
fn readded_follows_defaults(world: &mut VauchiWorld, name: String) {
    let deleted = deleted(world);
    assert_eq!(deleted.name(), name, "another contact was deleted");
    let id = deleted.readd(&world.vauchi);
    deleted.assert_readded_follows_defaults(&world.vauchi);
    world.contacts.insert(name, id);
}
