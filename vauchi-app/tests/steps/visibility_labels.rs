// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Visibility Labels steps over the test-kit phases its integration tests
//! run (`scenarios::visibility_labels`). An entry named `my "Personal" phone`
//! is the own-card entry labelled `Personal Phone`. A contact said to view or
//! receive Alice's card comes online as a device of its own, in place of the
//! offline stand-in the Background made, and keeps that stand-in's groups.

use cucumber::{given, then, when};
use vauchi_core_testkit::scenarios::visibility_labels::{self as labels, entry_label};

use crate::VauchiWorld;

fn label_or_new(world: &mut VauchiWorld, name: &str) -> String {
    if let Some(id) = world.groups.get(name) {
        return id.clone();
    }
    let id = labels::create_label(&world.vauchi, name);
    world.groups.insert(name.to_string(), id.clone());
    id
}

fn contacts(world: &VauchiWorld) -> Vec<(&str, &str)> {
    world
        .contacts
        .iter()
        .map(|(name, id)| (name.as_str(), id.as_str()))
        .collect()
}

pub(super) fn bring_online(world: &mut VauchiWorld, name: &str) {
    let stand_in = world.contacts.get(name).cloned();
    let id = world
        .label_notes
        .bring_online(&world.vauchi, name, stand_in.as_deref());
    world.contacts.insert(name.to_string(), id);
}

pub(super) fn entry_in_play(world: &VauchiWorld) -> String {
    world
        .label_notes
        .entry
        .clone()
        .expect("no step named an entry yet")
}

// ── Members ─────────────────────────────────────────────────────

#[when(expr = "I add {word}, {word}, and {word} to label {string}")]
fn add_three(world: &mut VauchiWorld, a: String, b: String, c: String, label: String) {
    let label_id = world.group_id(&label);
    for name in [&a, &b, &c] {
        labels::add_to_label(&world.vauchi, &label_id, &world.contact_id(name));
    }
    world.label_notes.contacts = vec![a, b, c];
}

#[then(expr = "all three should be members of {string}")]
fn all_three_members(world: &mut VauchiWorld, label: String) {
    let named = &world.label_notes.contacts;
    assert_eq!(named.len(), 3, "the scenario named {named:?}");
    let ids: Vec<(String, String)> = named
        .iter()
        .map(|name| (name.clone(), world.contact_id(name)))
        .collect();
    let expected: Vec<(&str, &str)> = ids
        .iter()
        .map(|(n, id)| (n.as_str(), id.as_str()))
        .collect();
    labels::assert_members_exactly(&world.vauchi, &world.group_id(&label), &expected);
}

#[when(expr = "I add {word} to both {string} and {string}")]
fn add_to_both(world: &mut VauchiWorld, name: String, first: String, second: String) {
    let contact = world.contact_id(&name);
    for label in [&first, &second] {
        labels::add_to_label(&world.vauchi, &world.group_id(label), &contact);
    }
    world.label_notes.labels = vec![first, second];
}

fn labels_in_play(world: &VauchiWorld) -> Vec<String> {
    let named = &world.label_notes.labels;
    assert_eq!(named.len(), 2, "the scenario named groups {named:?}");
    named.iter().map(|name| world.group_id(name)).collect()
}

#[then(expr = "{word} should be a member of both labels")]
fn member_of_both(world: &mut VauchiWorld, name: String) {
    let contact = world.contact_id(&name);
    for label_id in labels_in_play(world) {
        labels::assert_member(&world.vauchi, &label_id, &name, &contact);
    }
}

#[then(regex = r"^(\w+) should see fields from both labels \(union of visibility\)$")]
fn sees_union(world: &mut VauchiWorld, name: String) {
    let ids = labels_in_play(world);
    let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
    labels::assert_sees_union_of(&world.vauchi, &name, &world.contact_id(&name), &ids);
}

#[given(expr = "{word} is in labels {string} and {string}")]
fn in_two_labels(world: &mut VauchiWorld, name: String, first: String, second: String) {
    let contact = world.contact_id(&name);
    for label in [&first, &second] {
        let label_id = label_or_new(world, label);
        labels::add_to_label(&world.vauchi, &label_id, &contact);
    }
    world.label_notes.labels = vec![first, second];
}

#[given(expr = "{word} is in {string}")]
fn in_label(world: &mut VauchiWorld, name: String, label: String) {
    let label_id = label_or_new(world, &label);
    labels::add_to_label(&world.vauchi, &label_id, &world.contact_id(&name));
}

#[given(expr = "{word} is not in {string}")]
fn not_in_label(world: &mut VauchiWorld, name: String, label: String) {
    labels::assert_not_member(
        &world.vauchi,
        &world.group_id(&label),
        &name,
        &world.contact_id(&name),
    );
}

#[given(expr = "I have a label {string} containing {word}")]
fn label_containing(world: &mut VauchiWorld, label: String, name: String) {
    let label_id = label_or_new(world, &label);
    labels::add_to_label(&world.vauchi, &label_id, &world.contact_id(&name));
}

#[given(expr = "I have {word} in label {string}")]
fn have_in_label(world: &mut VauchiWorld, name: String, label: String) {
    label_containing(world, label, name);
}

// ── Entries shown to groups ─────────────────────────────────────

#[when(expr = "I set my {string} {word} to be visible to label {string}")]
fn set_visible_to_label(world: &mut VauchiWorld, qualifier: String, kind: String, label: String) {
    let entry = entry_label(&qualifier, &kind);
    labels::show_to_label(&world.vauchi, &world.group_id(&label), &entry);
    world.label_notes.entry = Some(entry);
}

#[when(expr = "I set my {string} {word} to be visible to {string} and {string}")]
fn set_visible_to_both(
    world: &mut VauchiWorld,
    qualifier: String,
    kind: String,
    first: String,
    second: String,
) {
    let entry = entry_label(&qualifier, &kind);
    for label in [&first, &second] {
        labels::show_to_label(&world.vauchi, &world.group_id(label), &entry);
    }
    world.label_notes.entry = Some(entry);
    world.label_notes.labels = vec![first, second];
}

#[given(expr = "my {string} {word} is visible to label {string}")]
fn visible_to_label(world: &mut VauchiWorld, qualifier: String, kind: String, label: String) {
    let label_id = label_or_new(world, &label);
    let entry = entry_label(&qualifier, &kind);
    labels::show_to_label(&world.vauchi, &label_id, &entry);
    world.label_notes.entry = Some(entry);
}

#[given(expr = "my {string} {word} is visible only to label {string}")]
fn visible_only_to_label(world: &mut VauchiWorld, qualifier: String, kind: String, label: String) {
    let label_id = label_or_new(world, &label);
    let entry = entry_label(&qualifier, &kind);
    labels::show_only_to_label(&world.vauchi, &label_id, &entry);
    world.label_notes.entry = Some(entry);
}

#[given(expr = "my {string} {word} is visible to all")]
fn visible_to_all(world: &mut VauchiWorld, qualifier: String, kind: String) {
    labels::show_to_all(&world.vauchi, &entry_label(&qualifier, &kind));
}

#[when(expr = "I remove {string} from {string} {word} visibility")]
fn remove_label_from_entry(
    world: &mut VauchiWorld,
    label: String,
    qualifier: String,
    kind: String,
) {
    labels::hide_from_label(
        &world.vauchi,
        &world.group_id(&label),
        &entry_label(&qualifier, &kind),
    );
}

#[then(expr = "contacts in {string} should see my {string} {word}")]
fn label_sees(world: &mut VauchiWorld, label: String, qualifier: String, kind: String) {
    labels::assert_label_shows(
        &world.vauchi,
        &world.group_id(&label),
        &entry_label(&qualifier, &kind),
    );
}

#[then(expr = "contacts in {string} should no longer see {string} {word}")]
fn label_no_longer_sees(world: &mut VauchiWorld, label: String, qualifier: String, kind: String) {
    labels::assert_label_does_not_show(
        &world.vauchi,
        &world.group_id(&label),
        &entry_label(&qualifier, &kind),
    );
}

#[then(expr = "contacts not in {string} should not see it")]
fn outside_label_does_not_see(world: &mut VauchiWorld, label: String) {
    let entry = entry_in_play(world);
    let label_id = world.group_id(&label);
    labels::assert_hidden_outside(&world.vauchi, &[&label_id], &contacts(world), &entry);
}

#[then(expr = "contacts in either label should see my {string} {word}")]
fn either_label_sees(world: &mut VauchiWorld, qualifier: String, kind: String) {
    let entry = entry_label(&qualifier, &kind);
    for label_id in labels_in_play(world) {
        labels::assert_label_shows(&world.vauchi, &label_id, &entry);
    }
}

#[then("contacts in neither label should not see it")]
fn neither_label_sees(world: &mut VauchiWorld) {
    let entry = entry_in_play(world);
    let ids = labels_in_play(world);
    let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
    labels::assert_hidden_outside(&world.vauchi, &ids, &contacts(world), &entry);
}

// ── A contact's own device ──────────────────────────────────────

#[given(expr = "{word} is online")]
#[when(expr = "{word} views my contact card")]
#[when(expr = "{word} views my contact information")]
#[when(expr = "{word} receives my card")]
fn comes_online(world: &mut VauchiWorld, name: String) {
    bring_online(world, &name);
}

#[then(expr = "{word} should receive an update")]
fn receives_update(world: &mut VauchiWorld, name: String) {
    world.label_notes.receive(&world.vauchi, &name);
    world.label_notes.peer(&name).assert_received_an_update();
}

#[then(expr = "{word} should see my {string} {word}")]
fn peer_sees(world: &mut VauchiWorld, name: String, qualifier: String, kind: String) {
    let peer = world.label_notes.peer(&name);
    peer.assert_received_an_update();
    peer.assert_holds(&world.vauchi, &entry_label(&qualifier, &kind));
}

#[then(expr = "{word} should now see my {string} {word}")]
fn peer_now_sees(world: &mut VauchiWorld, name: String, qualifier: String, kind: String) {
    world
        .label_notes
        .peer(&name)
        .assert_newly_holds(&world.vauchi, &entry_label(&qualifier, &kind));
}

#[then(expr = "{word} should no longer see my {string} {word}")]
fn peer_no_longer_sees(world: &mut VauchiWorld, name: String, qualifier: String, kind: String) {
    world
        .label_notes
        .peer(&name)
        .assert_no_longer_holds(&world.vauchi, &entry_label(&qualifier, &kind));
}

#[then(expr = "{word} should have no indication of any label")]
fn peer_holds_no_group(world: &mut VauchiWorld, name: String) {
    world.label_notes.peer(&name).assert_holds_no_group();
}

#[then(expr = "the label name should never be transmitted to {word}")]
#[then(expr = "{word} should not receive any label information")]
fn peer_received_no_label_name(world: &mut VauchiWorld, name: String) {
    world
        .label_notes
        .peer(&name)
        .assert_received_no_label_name(&world.vauchi);
}

#[given(expr = "I have labels {string}, {string}, and {string}")]
fn have_three_labels(world: &mut VauchiWorld, a: String, b: String, c: String) {
    for name in [&a, &b, &c] {
        label_or_new(world, name);
    }
    world.label_notes.labels = vec![a, b, c];
}

#[then("my labels should remain private to me")]
fn labels_stay_mine(world: &mut VauchiWorld) {
    let mine: std::collections::BTreeSet<String> = world
        .vauchi
        .list_groups()
        .unwrap()
        .iter()
        .map(|g| g.name().to_string())
        .collect();
    let named: std::collections::BTreeSet<String> =
        world.label_notes.labels.iter().cloned().collect();
    assert_eq!(mine, named, "Alice's groups changed");
    for peer in world.label_notes.peers.values() {
        peer.assert_holds_no_group();
    }
}

// ── Overrides ───────────────────────────────────────────────────

#[given(expr = "I have custom per-contact visibility for {word}")]
fn custom_overrides(world: &mut VauchiWorld, name: String) {
    labels::set_overrides_against_rules(&world.vauchi, &world.contact_id(&name));
}

#[when(regex = r"^I clear (\w+)'s per-contact overrides$")]
fn clear_overrides(world: &mut VauchiWorld, name: String) {
    labels::clear_overrides(&world.vauchi, &world.contact_id(&name));
}

#[then(regex = r"^(\w+)'s visibility should be determined only by (?:his|her) labels$")]
fn follows_labels(world: &mut VauchiWorld, name: String) {
    labels::assert_follows_labels_only(&world.vauchi, &name, &world.contact_id(&name));
}

#[then(regex = r"^(\w+)'s visibility should be determined by default settings$")]
fn follows_defaults(world: &mut VauchiWorld, name: String) {
    labels::assert_follows_defaults(&world.vauchi, &name, &world.contact_id(&name));
}

// ── My own devices ──────────────────────────────────────────────

#[given("I have labels on Device A")]
fn labels_on_device_a(world: &mut VauchiWorld) {
    labels::labels_on_device_a(&world.vauchi, &contacts(world));
}

#[when("I link Device B to my identity")]
fn link_device_b(world: &mut VauchiWorld) {
    world.label_notes.device_b = Some(labels::link_device_b(&world.vauchi));
}

fn device_b(world: &VauchiWorld) -> &vauchi_core::Vauchi {
    world
        .label_notes
        .device_b
        .as_ref()
        .expect("Device B is not linked")
}

#[then("Device B should have the same labels")]
fn same_labels(world: &mut VauchiWorld) {
    labels::assert_same_label_names(&world.vauchi, device_b(world));
}

#[then("contacts in each label should be synced")]
fn same_members(world: &mut VauchiWorld) {
    labels::assert_same_members(&world.vauchi, device_b(world));
}

#[then("label-based visibility settings should be synced")]
fn same_shown_entries(world: &mut VauchiWorld) {
    labels::assert_same_shown_entries(&world.vauchi, device_b(world));
}

// ── Templates ───────────────────────────────────────────────────

#[when(expr = "I configure {string} to show only work fields by default")]
fn configure_work_only(world: &mut VauchiWorld, label: String) {
    labels::show_only_work_entries(&world.vauchi, &world.group_id(&label));
    world.label_notes.labels = vec![label];
}

#[then("the label should have associated default visibility:")]
fn label_default_visibility(world: &mut VauchiWorld, step: &cucumber::gherkin::Step) {
    let table = step
        .table
        .as_ref()
        .expect("step requires a |field|visible| table");
    let rows: Vec<(String, bool)> = table
        .rows
        .iter()
        .skip(1)
        .map(|row| {
            let visible = match row[1].trim() {
                "yes" => true,
                "no" => false,
                other => panic!("visible is yes or no, not {other:?}"),
            };
            (row[0].trim().to_string(), visible)
        })
        .collect();
    let rows: Vec<(&str, bool)> = rows.iter().map(|(e, v)| (e.as_str(), *v)).collect();
    let label = world
        .label_notes
        .labels
        .first()
        .expect("no group configured");
    labels::assert_label_shows_exactly(&world.vauchi, &world.group_id(label), &rows);
}

#[given(expr = "I have a label {string} with configured visibility")]
fn label_with_template(world: &mut VauchiWorld, label: String) {
    let label_id = label_or_new(world, &label);
    labels::show_only_work_entries(&world.vauchi, &label_id);
}

#[then(expr = "{word} should automatically see the fields configured for {string}")]
fn sees_template(world: &mut VauchiWorld, name: String, label: String) {
    labels::assert_sees_what_label_shows(
        &world.vauchi,
        &name,
        &world.contact_id(&name),
        &world.group_id(&label),
    );
}

// ── Deleting a contact ──────────────────────────────────────────

#[when(expr = "I delete {word} from my contacts")]
fn delete_contact(world: &mut VauchiWorld, name: String) {
    let deleted = labels::delete_contact(&world.vauchi, &name, &world.contact_id(&name));
    world.label_notes.deleted = Some(deleted);
}

pub(super) fn deleted(world: &VauchiWorld) -> &labels::DeletedContact {
    world
        .label_notes
        .deleted
        .as_ref()
        .expect("no contact was deleted")
}

#[then(expr = "{word} should be removed from all labels")]
fn removed_from_all(world: &mut VauchiWorld, name: String) {
    assert_eq!(deleted(world).name(), name, "another contact was deleted");
    deleted(world).assert_in_no_label(&world.vauchi);
}
