// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Contacts Management steps: groups as the contact list shows them,
//! personal notes, and the name and picture Alice shows for a contact.
//! Every body runs a phase of `vauchi_core_testkit::scenarios`, the same
//! one the Core integration tests run.

use cucumber::{given, then, when};
use vauchi_app::ui::WorkflowEngine;
use vauchi_core::contact::ImportSource;
use vauchi_core::contact_card::FieldType;
use vauchi_core::{Contact, ContactCard, Vauchi};
use vauchi_core_testkit::scenarios::contacts_management as contacts;
use vauchi_core_testkit::scenarios::visibility_labels as labels;

use super::app_flow::engine;
use super::common_context::ensure_engine;
use crate::VauchiWorld;
use crate::presentation_flow::{
    ask_to_delete_contact, contact_detail_texts, contact_list_rows, filter_contact_list,
    screen_strings, search_contact_list,
};

/// Alice's profile, inside the app once a step opened it.
fn profile(world: &VauchiWorld) -> &Vauchi {
    match world.engine.as_ref() {
        Some(engine) => engine.vauchi(),
        None => &world.vauchi,
    }
}

/// The one contact the scenario named last.
fn contact_in_play(world: &VauchiWorld) -> (String, String) {
    let named = &world.label_notes.contacts;
    assert_eq!(named.len(), 1, "the scenario named contacts {named:?}");
    let name = named[0].clone();
    let id = world.contact_id(&name);
    (name, id)
}

fn note_in_play(world: &VauchiWorld) -> String {
    world
        .label_notes
        .note
        .clone()
        .expect("no step wrote a note yet")
}

fn contact_named(world: &mut VauchiWorld, name: &str) -> String {
    let id = match world.contacts.get(name) {
        Some(id) => id.clone(),
        None => world.add_test_contact(name),
    };
    world.label_notes.contacts = vec![name.to_string()];
    id
}

fn group_named(world: &mut VauchiWorld, name: &str) -> String {
    if let Some(id) = world.groups.get(name) {
        return id.clone();
    }
    let id = labels::create_label(&world.vauchi, name);
    world.groups.insert(name.to_string(), id.clone());
    id
}

// ── Groups ──────────────────────────────────────────────────────

/// A contact Alice added by hand: the app deletes one of these outright,
/// where it archives an exchanged one.
#[given(expr = "I have contact {string}")]
fn have_contact(world: &mut VauchiWorld, name: String) {
    let contact = Contact::from_import(
        format!("contact-{name}"),
        ContactCard::new(&name),
        ImportSource::VcardFile,
        None,
        0,
    );
    let id = contact.id().to_string();
    world.vauchi.add_contact(contact).unwrap();
    world.contacts.insert(name.clone(), id);
    world.label_notes.contacts = vec![name];
}

#[given(expr = "I have groups {string} and {string}")]
fn have_two_groups(world: &mut VauchiWorld, first: String, second: String) {
    for name in [&first, &second] {
        group_named(world, name);
    }
    world.label_notes.labels = vec![first, second];
}

#[given(expr = "{word} is in group {string}")]
fn is_in_group(world: &mut VauchiWorld, name: String, group: String) {
    let id = contact_named(world, &name);
    let gid = group_named(world, &group);
    labels::add_to_label(&world.vauchi, &gid, &id);
    labels::assert_member(&world.vauchi, &gid, &name, &id);
}

#[when(expr = "I add {word} to group {string}")]
fn add_to_group(world: &mut VauchiWorld, name: String, group: String) {
    labels::add_to_label(
        &world.vauchi,
        &world.group_id(&group),
        &world.contact_id(&name),
    );
}

#[when(expr = "I add {word} to both groups")]
fn add_to_both_groups(world: &mut VauchiWorld, name: String) {
    let named = world.label_notes.labels.clone();
    assert_eq!(named.len(), 2, "the scenario named groups {named:?}");
    for group in named {
        labels::add_to_label(
            &world.vauchi,
            &world.group_id(&group),
            &world.contact_id(&name),
        );
    }
}

#[when(expr = "I remove {word} from group {string}")]
fn remove_from_group(world: &mut VauchiWorld, name: String, group: String) {
    labels::remove_from_label(
        &world.vauchi,
        &world.group_id(&group),
        &world.contact_id(&name),
    );
}

#[then(expr = "{word} should appear in the {string} group")]
#[then(expr = "{word} should appear in {string}")]
fn appears_in_group(world: &mut VauchiWorld, name: String, group: String) {
    labels::assert_member(
        &world.vauchi,
        &world.group_id(&group),
        &name,
        &world.contact_id(&name),
    );
}

#[then(expr = "{word} should not appear in the {string} group")]
fn not_in_group(world: &mut VauchiWorld, name: String, group: String) {
    labels::assert_not_member(
        &world.vauchi,
        &world.group_id(&group),
        &name,
        &world.contact_id(&name),
    );
}

#[then(expr = "{word} should still appear in \"All Contacts\"")]
#[then(expr = "{word} should still be in my contacts")]
fn still_listed(world: &mut VauchiWorld, name: String) {
    contacts::assert_listed_once(profile(world), &name, &world.contact_id(&name));
}

// ── Personal notes ──────────────────────────────────────────────

fn write_note(world: &mut VauchiWorld, name: &str, text: &str) {
    let id = contact_named(world, name);
    world.vauchi.add_personal_note(&id, text).unwrap();
    contacts::assert_note(&world.vauchi, name, &id, text);
    world.label_notes.note = Some(text.to_string());
}

#[given(expr = "{word} has note {string}")]
fn has_note(world: &mut VauchiWorld, name: String, text: String) {
    write_note(world, &name, &text);
}

#[given(expr = "{word} has a note")]
fn has_a_note(world: &mut VauchiWorld, name: String) {
    write_note(world, &name, "A note");
}

#[given(regex = r"^I have a note on (\w+)'s contact$")]
fn note_on_contact(world: &mut VauchiWorld, name: String) {
    write_note(world, &name, "Owes me lunch");
}

#[when(expr = "I add note {string}")]
#[when(expr = "I edit the note to {string}")]
fn add_note(world: &mut VauchiWorld, text: String) {
    let (_, id) = contact_in_play(world);
    world.vauchi.add_personal_note(&id, &text).unwrap();
    world.label_notes.note = Some(text);
}

#[when(regex = r"^I delete (\w+)'s note$")]
fn delete_note(world: &mut VauchiWorld, name: String) {
    let id = world.contact_id(&name);
    world.vauchi.delete_personal_notes(&id).unwrap();
}

#[then(expr = "{word} should have the note attached")]
#[then(regex = r"^(\w+)'s note should be updated$")]
fn has_the_note(world: &mut VauchiWorld, name: String) {
    let text = note_in_play(world);
    contacts::assert_note(&world.vauchi, &name, &world.contact_id(&name), &text);
}

#[then("the note should only be visible to me")]
fn note_kept_to_me(world: &mut VauchiWorld) {
    let (name, id) = contact_in_play(world);
    contacts::assert_note_kept_to_alice(&world.vauchi, &name, &id, &note_in_play(world));
}

#[then(expr = "{word} should have no note attached")]
fn has_no_note(world: &mut VauchiWorld, name: String) {
    contacts::assert_no_note(&world.vauchi, &name, &world.contact_id(&name));
}

#[then(expr = "{word} should not see my note about him")]
fn peer_sees_no_note(world: &mut VauchiWorld, name: String) {
    let note = note_in_play(world);
    contacts::assert_note(&world.vauchi, &name, &world.contact_id(&name), &note);
    world
        .label_notes
        .peer(&name)
        .assert_holds_no_trace_of(&note);
}

// ── Names and pictures ──────────────────────────────────────────

#[given(expr = "the contact {string} has shared names {string} and {string}")]
fn has_two_shared_names(world: &mut VauchiWorld, name: String, first: String, second: String) {
    let id = world.contact_id(&name);
    contacts::add_shared_names(&world.vauchi, &id, &[(&first, false), (&second, false)]);
    contacts::assert_shared_names_exactly(&world.vauchi, &name, &id, &[&first, &second]);
}

/// Table form: | name | is_primary |
#[given(expr = "the contact {string} has shared names:")]
fn has_shared_names_table(world: &mut VauchiWorld, name: String, step: &cucumber::gherkin::Step) {
    let table = step
        .table
        .as_ref()
        .expect("step requires a |name|is_primary| table");
    let rows: Vec<(String, bool)> = table
        .rows
        .iter()
        .skip(1)
        .map(|row| (row[0].trim().to_string(), row[1].trim() == "true"))
        .collect();
    let names: Vec<(&str, bool)> = rows.iter().map(|(n, p)| (n.as_str(), *p)).collect();
    let id = world.contact_id(&name);
    contacts::add_shared_names(&world.vauchi, &id, &names);
    let expected: Vec<&str> = names.iter().map(|(n, _)| *n).collect();
    contacts::assert_shared_names_exactly(&world.vauchi, &name, &id, &expected);
}

#[when(expr = "I set the display name preference to {string} for contact {string}")]
fn prefer(world: &mut VauchiWorld, preference: String, name: String) {
    assert_eq!(preference, "custom", "only the custom preference is bound");
    contacts::prefer_nickname(&world.vauchi, &world.contact_id(&name));
}

#[when(expr = "I set the display name preference to shared name {string} for contact {string}")]
fn prefer_shared_name(world: &mut VauchiWorld, shared: String, name: String) {
    contacts::prefer_shared_name(&world.vauchi, &world.contact_id(&name), &shared);
}

#[then(expr = "the resolved display name for contact {string} is {string}")]
fn listed_as(world: &mut VauchiWorld, name: String, expected: String) {
    contacts::assert_listed_as(&world.vauchi, &name, &world.contact_id(&name), &expected);
}

#[when(expr = "I set a custom WebP avatar for contact {string}")]
fn set_custom_avatar(world: &mut VauchiWorld, name: String) {
    contacts::set_custom_avatar(
        &world.vauchi,
        &world.contact_id(&name),
        &contacts::WEBP_PIXEL,
    );
}

#[then(expr = "the contact {string} has a custom avatar")]
fn has_custom_avatar(world: &mut VauchiWorld, name: String) {
    contacts::assert_custom_avatar(&world.vauchi, &name, &world.contact_id(&name));
}

// ── Duplicates ──────────────────────────────────────────────────

/// The two contacts the scenario named last, by name and id.
fn pair_in_play(world: &VauchiWorld) -> [(String, String); 2] {
    let named = &world.label_notes.contacts;
    assert_eq!(named.len(), 2, "the scenario named contacts {named:?}");
    [0, 1].map(|n| (named[n].clone(), world.contact_id(&named[n])))
}

fn as_refs(pair: &(String, String)) -> (&str, &str) {
    (pair.0.as_str(), pair.1.as_str())
}

#[given(expr = "I have identified duplicates {string} and {string}")]
#[given(expr = "I see a duplicate suggestion for {word} and {word}")]
fn duplicates(world: &mut VauchiWorld, first: String, second: String) {
    for (name, entries) in [&first, &second].iter().zip(&contacts::DUPLICATE_ENTRIES) {
        let id = contacts::add_contact_with_entries(&world.vauchi, name, entries);
        world.contacts.insert(name.to_string(), id);
    }
    world.label_notes.contacts = vec![first, second];
    let [a, b] = pair_in_play(world);
    contacts::assert_suggested(&world.vauchi, as_refs(&a), as_refs(&b));
}

/// Only a pair Alice is offered can be selected.
#[when("I select to merge them")]
fn select_to_merge(world: &mut VauchiWorld) {
    let [a, b] = pair_in_play(world);
    contacts::assert_suggested(&world.vauchi, as_refs(&a), as_refs(&b));
}

#[when(expr = "I choose {string} as primary")]
fn choose_primary(world: &mut VauchiWorld, primary: String) {
    let [a, b] = pair_in_play(world);
    let (kept, gone) = if a.0 == primary { (a, b) } else { (b, a) };
    assert_eq!(kept.0, primary, "{primary} is not one of the pair");
    world.vauchi.merge_contacts(&kept.1, &gone.1).unwrap();
}

#[then(expr = "only {string} should remain")]
fn only_remains(world: &mut VauchiWorld, kept: String) {
    let [a, b] = pair_in_play(world);
    let (kept, gone) = if a.0 == kept { (a, b) } else { (b, a) };
    contacts::assert_only_kept(&world.vauchi, as_refs(&kept), as_refs(&gone));
}

/// Every entry value either card held, and no other, is on the one left.
#[then("all contact info should be preserved")]
fn info_preserved(world: &mut VauchiWorld) {
    let listed: Vec<(String, String)> = pair_in_play(world)
        .into_iter()
        .filter(|(_, id)| world.vauchi.get_contact(id).unwrap().is_some())
        .collect();
    assert_eq!(listed.len(), 1, "the pair left {listed:?}");
    let values = contacts::DUPLICATE_ENTRIES
        .iter()
        .flatten()
        .map(|(_, _, value)| value.to_string())
        .collect();
    contacts::assert_entry_values(&world.vauchi, &listed[0].0, &listed[0].1, &values);
}

#[when("I dismiss the suggestion")]
fn dismiss(world: &mut VauchiWorld) {
    let [a, b] = pair_in_play(world);
    world.vauchi.dismiss_duplicate(&a.1, &b.1).unwrap();
}

#[then("both contacts should remain separate")]
fn both_remain(world: &mut VauchiWorld) {
    for (name, id) in pair_in_play(world) {
        contacts::assert_listed_once(&world.vauchi, &name, &id);
    }
}

#[then("the suggestion should not reappear")]
fn not_offered_again(world: &mut VauchiWorld) {
    let [a, b] = pair_in_play(world);
    contacts::assert_not_suggested(&world.vauchi, as_refs(&a), as_refs(&b));
}

// ── The contact list in the app ─────────────────────────────────

#[when(expr = "I attempt to remove {word}")]
fn attempt_to_remove(world: &mut VauchiWorld, name: String) {
    ensure_engine(world);
    ask_to_delete_contact(engine(world), &name);
}

#[given("I have contacts with various phone numbers")]
fn contacts_with_phone_numbers(world: &mut VauchiWorld) {
    for (name, kind, label, value) in [
        ("Bob", FieldType::Phone, "Mobile", "+41 79 555-1234"),
        ("Carol", FieldType::Phone, "Mobile", "+41 79 555-9876"),
        ("Dave", FieldType::Phone, "Work", "555-1234"),
        ("Erin", FieldType::Email, "Home", "erin@example.com"),
    ] {
        let id = contacts::add_contact_with_entries(&world.vauchi, name, &[(kind, label, value)]);
        world.contacts.insert(name.to_string(), id);
    }
}

fn query_in_play(world: &VauchiWorld) -> String {
    world.pending_value.clone().expect("no step searched yet")
}

/// Each listed contact with the value of the field that holds `query`.
fn holding(world: &VauchiWorld, query: &str) -> Vec<(String, Option<String>)> {
    let mut found: Vec<(String, Option<String>)> = profile(world)
        .list_contacts()
        .unwrap()
        .iter()
        .filter_map(|contact| {
            contact
                .card()
                .fields()
                .iter()
                .find(|field| field.value().contains(query))
                .map(|field| {
                    (
                        contact.display_name().to_string(),
                        Some(field.value().to_string()),
                    )
                })
        })
        .collect();
    found.sort();
    found
}

fn searched_rows(world: &mut VauchiWorld) -> Vec<(String, Option<String>)> {
    let query = query_in_play(world);
    ensure_engine(world);
    let mut rows = search_contact_list(engine(world), &query);
    rows.sort();
    rows
}

#[then("I should see contacts with that phone number")]
fn sees_contacts_with_number(world: &mut VauchiWorld) {
    let rows = searched_rows(world);
    let query = query_in_play(world);
    let expected: Vec<String> = holding(world, &query).into_iter().map(|(n, _)| n).collect();
    let listed = profile(world).list_contacts().unwrap().len();
    assert!(
        !expected.is_empty() && expected.len() < listed,
        "the search for {query:?} cannot tell contacts apart: {expected:?}"
    );
    let names: Vec<String> = rows.into_iter().map(|(name, _)| name).collect();
    assert_eq!(names, expected, "the list for {query:?}");
}

#[then("each contact found by a field should show that field under its name")]
fn shows_the_matching_field(world: &mut VauchiWorld) {
    let rows = searched_rows(world);
    let query = query_in_play(world);
    assert!(!rows.is_empty(), "the search for {query:?} found no one");
    assert_eq!(rows, holding(world, &query), "the lines under the names");
}

#[given(expr = "I have contacts in groups {string} and {string}")]
fn contacts_in_groups(world: &mut VauchiWorld, first: String, second: String) {
    for (name, group) in [
        ("Bob", Some(&first)),
        ("Carol", Some(&second)),
        ("Dave", None),
    ] {
        let id = contact_named(world, name);
        if let Some(group) = group {
            let gid = group_named(world, group);
            labels::add_to_label(&world.vauchi, &gid, &id);
        }
    }
}

#[when(expr = "I filter by group {string}")]
fn filter_by_group(world: &mut VauchiWorld, group: String) {
    let gid = world.group_id(&group);
    ensure_engine(world);
    filter_contact_list(engine(world), &gid);
}

#[then(expr = "I should only see contacts in the {string} group")]
fn only_group_listed(world: &mut VauchiWorld, group: String) {
    let gid = world.group_id(&group);
    let members = profile(world).get_group(&gid).unwrap();
    let all = profile(world).list_contacts().unwrap();
    let mut expected: Vec<String> = all
        .iter()
        .filter(|contact| members.contacts().contains(contact.id()))
        .map(|contact| contact.display_name().to_string())
        .collect();
    expected.sort();
    assert!(
        !expected.is_empty() && expected.len() < all.len(),
        "{group:?} cannot tell contacts apart: {expected:?}"
    );
    let mut shown: Vec<String> = contact_list_rows(&engine(world).current_screen())
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    shown.sort();
    assert_eq!(shown, expected, "the list filtered by {group:?}");
}

// ── A contact's own card ────────────────────────────────────────

fn sharer<'w>(world: &'w VauchiWorld, name: &str) -> &'w contacts::SharingContact {
    let sharer = world
        .label_notes
        .sharer
        .as_ref()
        .expect("no contact shares a card yet");
    assert_eq!(sharer.name(), name, "another contact shares its card");
    sharer
}

#[given(regex = r"^(\w+) has hidden his personal phone from me$")]
fn hid_personal_phone(world: &mut VauchiWorld, name: String) {
    let sharer = contacts::SharingContact::exchange(
        &world.vauchi,
        &name,
        &contacts::SHARED_ENTRIES,
        &["Personal Phone"],
    );
    world
        .contacts
        .insert(name, sharer.id_at_alice().to_string());
    world.label_notes.sharer = Some(sharer);
}

#[when(regex = r"^I view (\w+)'s contact details$")]
fn view_contact_details(world: &mut VauchiWorld, name: String) {
    ensure_engine(world);
    contact_detail_texts(engine(world), &name);
}

#[then(regex = r"^I should not see (\w+)'s personal phone$")]
fn personal_phone_not_shown(world: &mut VauchiWorld, name: String) {
    let texts = screen_strings(&engine(world).current_screen());
    sharer(world, &name).assert_not_shown(&texts, "Personal Phone");
}

#[then(regex = r"^I should only see fields (\w+) has made visible to me$")]
fn only_shared_fields_shown(world: &mut VauchiWorld, name: String) {
    let texts = screen_strings(&engine(world).current_screen());
    sharer(world, &name).assert_shown_exactly_what_it_sends(&texts);
}

// ── The contact limit ───────────────────────────────────────────

fn thousands(count: &str) -> usize {
    count.replace(',', "").parse().expect("a count like 9,999")
}

/// Counts with a thousands separator; plain ones are `I have {int} contacts`.
#[given(regex = r"^I have (\d{1,3}(?:,\d{3})+) contacts$")]
fn have_many_contacts(world: &mut VauchiWorld, count: String) {
    contacts::fill_contacts(&world.vauchi, thousands(&count));
}

#[when("I exchange with a new contact")]
fn exchange_with_new_contact(world: &mut VauchiWorld) {
    let name = "New Contact";
    world.last_result = contacts::exchange_with_new_contact(&world.vauchi, name)
        .map(|id| {
            world.contacts.insert(name.to_string(), id);
        })
        .map_err(|e| e.to_string());
    world.label_notes.contacts = vec![name.to_string()];
}

#[then("the exchange should succeed")]
fn exchange_succeeded(world: &mut VauchiWorld) {
    assert_eq!(world.last_result, Ok(()), "the exchange");
    let (name, id) = contact_in_play(world);
    contacts::assert_listed_once(profile(world), &name, &id);
}

#[then(regex = r"^I should have (\d{1,3}(?:,\d{3})+) contacts$")]
fn have_many_contacts_now(world: &mut VauchiWorld, count: String) {
    contacts::assert_contact_count(profile(world), thousands(&count));
}
