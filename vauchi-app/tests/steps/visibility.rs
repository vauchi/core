// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Reusable core step vocabulary for the contacts + cards + groups +
//! visibility domain (single-actor). Steps are parameterized and shared across
//! scenarios — the antidote to the free-form ~1.2-uses-per-pattern authoring
//! that left 97% of the suite unbound
//! (`problems/2026-07-04-cucumber-backgrounds-fail-silently`).
//!
//! Contacts and groups are addressed by name (resolved via `VauchiWorld`);
//! fields by their (unique) own-card label. Visibility assertions read the
//! *effective* visibility a contact would compute — the same verdict the peer
//! receives (`is_field_visible_by_label`).

use cucumber::{given, then, when};
use vauchi_core::{ContactField, FieldType};

use super::app_flow::{answer_confirmation, engine, enter_text, press};
use super::common_context::ensure_engine;
use crate::VauchiWorld;
use vauchi_app::ui::AppScreen;

// ── Given: setup ────────────────────────────────────────────────

#[given(expr = "I have an existing identity as {string}")]
fn identity_as(world: &mut VauchiWorld, name: String) {
    world.vauchi.update_display_name(&name).unwrap();
}

#[given(expr = "I have a phone field {string} with value {string}")]
#[when(expr = "I add a phone field {string} with value {string}")]
fn phone_field(world: &mut VauchiWorld, label: String, value: String) {
    world
        .vauchi
        .add_own_field(ContactField::new(FieldType::Phone, &label, &value, 0))
        .unwrap();
}

#[given(expr = "I have an email field {string} with value {string}")]
fn email_field(world: &mut VauchiWorld, label: String, value: String) {
    world
        .vauchi
        .add_own_field(ContactField::new(FieldType::Email, &label, &value, 0))
        .unwrap();
}

#[given(expr = "I have an address field {string} with value {string}")]
fn address_field(world: &mut VauchiWorld, label: String, value: String) {
    world
        .vauchi
        .add_own_field(ContactField::new(FieldType::Address, &label, &value, 0))
        .unwrap();
}

/// Table form of the field setup — one step seeds a whole card:
///   | type  | label      | value           |
///   | phone | Work Phone | +1-555-222-2222 |
#[given(expr = "I have the following fields on my contact card:")]
fn fields_from_table(world: &mut VauchiWorld, step: &cucumber::gherkin::Step) {
    let table = step
        .table
        .as_ref()
        .expect("step requires a |type|label|value| table");
    for row in table.rows.iter().skip(1) {
        let (kind, label, value) = (&row[0], &row[1], &row[2]);
        let field_type = match kind.trim().to_lowercase().as_str() {
            "phone" => FieldType::Phone,
            "email" => FieldType::Email,
            "address" => FieldType::Address,
            "website" => FieldType::Website,
            "custom" => FieldType::Custom,
            other => panic!("unsupported field type {other:?} in table"),
        };
        world
            .vauchi
            .add_own_field(ContactField::new(field_type, label.trim(), value.trim(), 0))
            .unwrap();
    }
}

#[given(expr = "I have a contact {string}")]
fn have_contact(world: &mut VauchiWorld, name: String) {
    world.add_test_contact(&name);
}

#[given(expr = "I have a visibility group {string}")]
#[given(expr = "I have a label {string}")]
fn have_group(world: &mut VauchiWorld, name: String) {
    let group = world.vauchi.create_group(&name).unwrap();
    world.groups.insert(name, group.id().to_string());
}

#[when(expr = "I try to create another label named {string}")]
fn try_create_duplicate_label(world: &mut VauchiWorld, name: String) {
    world.last_result = world
        .vauchi
        .create_group(&name)
        .map(|_| ())
        .map_err(|e| e.to_string());
}

// ── When (and reusable Given): actions ──────────────────────────

/// Quoted-name variants: `contact "Bob" is in group "Family"`.
#[given(expr = "contact {string} is in group {string}")]
#[given(expr = "contact {string} is in label {string}")]
#[when(expr = "I add contact {string} to group {string}")]
#[when(expr = "I add contact {string} to label {string}")]
/// Also matches `I add "Bob" to label "Family"` (quoted contact name).
#[when(expr = "I add {string} to label {string}")]
fn add_to_group(world: &mut VauchiWorld, contact: String, group: String) {
    let cid = world.contact_id(&contact);
    let gid = world.group_id(&group);
    world.vauchi.add_contact_to_group(&gid, &cid).unwrap();
}

/// Bare-name variant: `I add Bob to label "Family"` (unquoted contact name).
/// Also creates the label if it does not yet exist, so scenarios can combine
/// membership setup in a single step.
#[when(expr = "I add {word} to label {string}")]
#[given(expr = "{word} is in label {string}")]
fn add_bare_to_label(world: &mut VauchiWorld, contact: String, group: String) {
    let cid = world.contact_id(&contact);
    let gid = if let Some(id) = world.groups.get(&group) {
        id.clone()
    } else {
        let g = world.vauchi.create_group(&group).unwrap();
        let id = g.id().to_string();
        world.groups.insert(group.clone(), id.clone());
        id
    };
    world.vauchi.add_contact_to_group(&gid, &cid).unwrap();
}

#[when(expr = "I remove contact {string} from group {string}")]
#[when(expr = "I remove {string} from label {string}")]
fn remove_from_group(world: &mut VauchiWorld, contact: String, group: String) {
    let cid = world.contact_id(&contact);
    let gid = world.group_id(&group);
    world.vauchi.remove_contact_from_group(&gid, &cid).unwrap();
}

/// Bare-name variant: `I remove Bob from label "Friends"` (unquoted name).
#[when(expr = "I remove {word} from label {string}")]
fn remove_bare_from_label(world: &mut VauchiWorld, contact: String, group: String) {
    let cid = world.contact_id(&contact);
    let gid = world.group_id(&group);
    world.vauchi.remove_contact_from_group(&gid, &cid).unwrap();
}

fn open_group_deletion(world: &mut VauchiWorld, name: &str) {
    let group_id = world.group_id(name);
    ensure_engine(world);
    engine(world).navigate_to(AppScreen::GroupDetail { group_id });
    press(world, "Delete Group");
}

#[when(expr = "I attempt to delete the label {string}")]
fn attempt_delete_label(world: &mut VauchiWorld, name: String) {
    open_group_deletion(world, &name);
}

#[when("I cancel the deletion")]
fn cancel_deletion(world: &mut VauchiWorld) {
    answer_confirmation(world, false);
}

#[when(expr = "I hide field {string} from contact {string}")]
fn hide_from(world: &mut VauchiWorld, field: String, contact: String) {
    let cid = world.contact_id(&contact);
    let fid = world.own_field_id(&field);
    world
        .vauchi
        .set_field_private_and_repropagate(&cid, &fid)
        .unwrap();
}

#[when(expr = "I make field {string} visible to contact {string}")]
fn show_to(world: &mut VauchiWorld, field: String, contact: String) {
    let cid = world.contact_id(&contact);
    let fid = world.own_field_id(&field);
    world
        .vauchi
        .set_field_public_and_repropagate(&cid, &fid)
        .unwrap();
}

/// Restrict a field to a comma-separated set of contacts: every known contact
/// in the set gets a visible override, everyone else a hidden override.
#[when(expr = "I make field {string} visible only to contacts {string}")]
fn restrict_to(world: &mut VauchiWorld, field: String, allowed_csv: String) {
    let fid = world.own_field_id(&field);
    let allowed: Vec<String> = allowed_csv
        .split(',')
        .map(|s| world.contact_id(s.trim()))
        .collect();
    for cid in world.contacts.values().cloned().collect::<Vec<_>>() {
        if allowed.contains(&cid) {
            world
                .vauchi
                .set_field_public_and_repropagate(&cid, &fid)
                .unwrap();
        } else {
            world
                .vauchi
                .set_field_private_and_repropagate(&cid, &fid)
                .unwrap();
        }
    }
}

#[when(expr = "I make field {string} private")]
fn make_private(world: &mut VauchiWorld, field: String) {
    let fid = world.own_field_id(&field);
    world.vauchi.set_own_field_private(&fid).unwrap();
}

/// A field visible *only* to a group = removed from the public base (so
/// ungrouped contacts don't see it) AND granted to the group (so its members
/// do). Grouped non-members stay default-closed (ADR-054 D3).
#[given(expr = "I make field {string} visible only to group {string}")]
#[given(expr = "I make field {string} visible only to label {string}")]
#[when(expr = "I make field {string} visible only to group {string}")]
#[when(expr = "I make field {string} visible only to label {string}")]
fn visible_only_to_group(world: &mut VauchiWorld, field: String, group: String) {
    let fid = world.own_field_id(&field);
    let gid = world.group_id(&group);
    world.vauchi.set_own_field_private(&fid).unwrap();
    world
        .vauchi
        .set_group_field_visibility(&gid, &fid, true)
        .unwrap();
}

// ── Then: assertions ────────────────────────────────────────────

#[then(expr = "contact {string} can see my {string} field")]
fn can_see(world: &mut VauchiWorld, contact: String, field: String) {
    let cid = world.contact_id(&contact);
    assert!(
        world
            .vauchi
            .is_field_visible_by_label(&cid, &field)
            .unwrap(),
        "expected {contact} to see field {field}"
    );
}

#[then(expr = "contact {string} cannot see my {string} field")]
fn cannot_see(world: &mut VauchiWorld, contact: String, field: String) {
    let cid = world.contact_id(&contact);
    assert!(
        !world
            .vauchi
            .is_field_visible_by_label(&cid, &field)
            .unwrap(),
        "expected {contact} NOT to see field {field}"
    );
}

#[then(expr = "all contacts can see my {string} field")]
fn all_can_see(world: &mut VauchiWorld, field: String) {
    for (name, cid) in &world.contacts {
        assert!(
            world.vauchi.is_field_visible_by_label(cid, &field).unwrap(),
            "expected {name} to see field {field}"
        );
    }
}

#[then(expr = "no contact can see my {string} field")]
fn no_contact_can_see(world: &mut VauchiWorld, field: String) {
    assert!(
        !world.contacts.is_empty(),
        "vacuous check — the Background must create contacts first"
    );
    for (name, cid) in &world.contacts {
        assert!(
            !world.vauchi.is_field_visible_by_label(cid, &field).unwrap(),
            "expected {name} NOT to see field {field} (fields default hidden)"
        );
    }
    // Worlds are per-scenario, so this hands the field to the
    // explicit-grant follow-up step without a dedicated slot.
    world.pending_label = Some(field);
}

#[then("the field stays hidden until I explicitly grant visibility")]
fn hidden_until_granted(world: &mut VauchiWorld) {
    let field = world
        .pending_label
        .clone()
        .expect("a preceding no-contact-can-see step names the field");
    // Not a re-assertion of hidden: the "until I explicitly grant" half
    // means one grant must flip visibility for exactly that contact.
    let (name, cid) = world
        .contacts
        .iter()
        .next()
        .map(|(n, c)| (n.clone(), c.clone()))
        .expect("Background creates contacts");
    let fid = world.own_field_id(&field);
    world
        .vauchi
        .set_field_public_and_repropagate(&cid, &fid)
        .unwrap();
    assert!(
        world
            .vauchi
            .is_field_visible_by_label(&cid, &field)
            .unwrap(),
        "explicit grant makes {field} visible to {name}"
    );
}

#[then(expr = "group {string} contains contact {string}")]
fn group_contains(world: &mut VauchiWorld, group: String, contact: String) {
    let gid = world.group_id(&group);
    let cid = world.contact_id(&contact);
    let members = world.vauchi.get_group_members(&gid).unwrap();
    assert!(
        members.iter().any(|c| c.id() == cid),
        "expected group {group} to contain {contact}"
    );
}

#[then(expr = "group {string} does not contain contact {string}")]
fn group_not_contains(world: &mut VauchiWorld, group: String, contact: String) {
    let gid = world.group_id(&group);
    let cid = world.contact_id(&contact);
    let members = world.vauchi.get_group_members(&gid).unwrap();
    assert!(
        !members.iter().any(|c| c.id() == cid),
        "expected group {group} NOT to contain {contact}"
    );
}

#[then(expr = "only one {string} label should exist")]
fn only_one_label(world: &mut VauchiWorld, name: String) {
    let count = world
        .vauchi
        .list_groups()
        .unwrap()
        .into_iter()
        .filter(|g| g.name() == name)
        .count();
    assert_eq!(count, 1, "expected exactly one label named {name:?}");
}

/// Bare-name variants for membership assertions: `Bob should be a member of "Family"`.
#[then(expr = "{word} should be a member of {string}")]
fn contact_is_member(world: &mut VauchiWorld, contact: String, label: String) {
    let cid = world.contact_id(&contact);
    let gid = world.group_id(&label);
    let members = world.vauchi.get_group_members(&gid).unwrap();
    assert!(
        members.iter().any(|c| c.id() == cid),
        "expected {contact} to be a member of label {label}"
    );
}

#[then(expr = "{word} should not be a member of {string}")]
fn contact_not_member(world: &mut VauchiWorld, contact: String, label: String) {
    let cid = world.contact_id(&contact);
    let gid = world.group_id(&label);
    let members = world.vauchi.get_group_members(&gid).unwrap();
    assert!(
        !members.iter().any(|c| c.id() == cid),
        "expected {contact} NOT to be a member of label {label}"
    );
}

/// Checks that the contact can see every field the label exposes.
/// Vacuously passes when no fields are associated with the label — the
/// correct assertion when a scenario adds a contact to an otherwise-empty label.
#[then(expr = "{word} should see fields associated with {string}")]
fn contact_sees_label_fields(world: &mut VauchiWorld, contact: String, label: String) {
    let cid = world.contact_id(&contact);
    let gid = world.group_id(&label);
    let groups = world.vauchi.list_groups().unwrap();
    let group = groups.iter().find(|g| g.id() == gid).unwrap();
    let own_card = world.vauchi.own_card().unwrap().unwrap();
    for field in own_card.fields() {
        if group.is_field_visible(field.id()) {
            assert!(
                world
                    .vauchi
                    .is_field_visible_by_label(&cid, field.label())
                    .unwrap(),
                "expected {contact} to see field {:?} via label {label}",
                field.label()
            );
        }
    }
}

/// After removal from a label, visibility resolution must not panic or error.
/// Regex matches possessive form: "Bob's visibility should fall back to …"
#[then(regex = r"^(.+?)'s visibility should fall back to per-contact settings or defaults$")]
fn visibility_falls_back(world: &mut VauchiWorld, contact: String) {
    let cid = world.contact_id(&contact);
    let own_card = world.vauchi.own_card().unwrap().unwrap();
    for field in own_card.fields() {
        world
            .vauchi
            .is_field_visible_by_label(&cid, field.label())
            .unwrap_or_else(|e| panic!("visibility resolution failed for {contact}: {e}"));
    }
}

#[then(expr = "the label {string} should still exist")]
fn label_still_exists(world: &mut VauchiWorld, name: String) {
    let id = world.group_id(&name);
    assert_eq!(engine(world).vauchi().get_group(&id).unwrap().name(), name);
}

// ── Label create ──────────────────────────────────────────────────

#[when(expr = "I create a new label named {string}")]
fn create_label(world: &mut VauchiWorld, name: String) {
    let group = world.vauchi.create_group(&name).unwrap();
    world.groups.insert(name, group.id().to_string());
}

#[then(expr = "the label {string} should be created")]
fn label_should_be_created(world: &mut VauchiWorld, name: String) {
    assert!(
        world
            .vauchi
            .list_groups()
            .unwrap()
            .iter()
            .any(|g| g.name() == name),
        "expected label {name:?} to exist in list_groups()"
    );
}

#[then("it should appear in my labels list")]
fn it_appears_in_labels_list(world: &mut VauchiWorld) {
    let groups = world.vauchi.list_groups().unwrap();
    for name in world.groups.keys() {
        assert!(
            groups.iter().any(|g| g.name() == name),
            "expected {name:?} in labels list"
        );
    }
}

#[then("the label should have no contacts assigned")]
fn label_no_contacts(world: &mut VauchiWorld) {
    let gid = world.groups.values().last().unwrap().clone();
    assert!(
        world.vauchi.get_group_members(&gid).unwrap().is_empty(),
        "expected the new label to have no contacts"
    );
}

#[then("the label should have no fields associated")]
fn label_no_fields(world: &mut VauchiWorld) {
    let gid = world.groups.values().last().unwrap().clone();
    let groups = world.vauchi.list_groups().unwrap();
    let group = groups.iter().find(|g| g.id() == gid).unwrap();
    let own_card = world.vauchi.own_card().unwrap().unwrap();
    for field in own_card.fields() {
        assert!(
            !group.is_field_visible(field.id()),
            "expected no fields associated with the new label"
        );
    }
}

// ── Label rename ─────────────────────────────────────────────────

#[given(expr = "I have labels {string} and {string}")]
fn have_two_labels(world: &mut VauchiWorld, name1: String, name2: String) {
    let g1 = world.vauchi.create_group(&name1).unwrap();
    world.groups.insert(name1, g1.id().to_string());
    let g2 = world.vauchi.create_group(&name2).unwrap();
    world.groups.insert(name2, g2.id().to_string());
}

#[when(expr = "I rename the label {string} to {string}")]
fn rename_label(world: &mut VauchiWorld, old_name: String, new_name: String) {
    let gid = world.group_id(&old_name);
    for contact in ["Bob", "Carol"] {
        world
            .vauchi
            .add_contact_to_group(&gid, &world.contact_id(contact))
            .unwrap();
    }
    for field in ["Work Phone", "Work Email"] {
        world
            .vauchi
            .set_group_field_visibility(&gid, &world.own_field_id(field), true)
            .unwrap();
    }
    world.current_card = world.vauchi.own_card().unwrap();
    ensure_engine(world);
    engine(world).navigate_to(AppScreen::GroupDetail {
        group_id: gid.clone(),
    });
    press(world, "Rename");
    enter_text(world, "Group Name", new_name.clone());
    press(world, "Rename");
    world.groups.remove(&old_name);
    world.groups.insert(new_name, gid);
}

#[when(expr = "I try to rename {string} to {string}")]
fn try_rename_label(world: &mut VauchiWorld, old_name: String, new_name: String) {
    let gid = world.group_id(&old_name);
    world.last_result = world
        .vauchi
        .rename_group(&gid, &new_name)
        .map_err(|e| e.to_string());
}

#[then(expr = "the label should be named {string}")]
fn label_should_be_named(world: &mut VauchiWorld, name: String) {
    let group = selected_group(world);
    assert_eq!(group.id(), world.group_id(&name));
    assert_eq!(group.name(), name);
}

#[then("all contacts in the label should remain")]
fn contacts_remain_in_label(world: &mut VauchiWorld) {
    let group = selected_group(world);
    let expected = [world.contact_id("Bob"), world.contact_id("Carol")]
        .into_iter()
        .collect();
    assert_eq!(group.contacts(), &expected);
}

fn selected_group(world: &VauchiWorld) -> vauchi_core::contact::Group {
    let engine = world.engine.as_ref().unwrap();
    let AppScreen::GroupDetail { group_id } = engine.current_app_screen() else {
        panic!("expected the renamed group's detail screen");
    };
    engine.vauchi().get_group(group_id).unwrap()
}

#[then("all field associations should remain")]
fn field_assocs_remain(world: &mut VauchiWorld) {
    let group = selected_group(world);
    let card = world.current_card.as_ref().expect("card before rename");
    let expected = ["Work Phone", "Work Email"]
        .map(|label| {
            card.fields()
                .iter()
                .find(|f| f.label() == label)
                .unwrap()
                .id()
                .to_owned()
        })
        .into_iter()
        .collect();
    assert_eq!(group.visible_fields(), &expected);
}

#[then(expr = "the label should remain named {string}")]
fn label_remains_named(world: &mut VauchiWorld, name: String) {
    assert!(
        world
            .vauchi
            .list_groups()
            .unwrap()
            .iter()
            .any(|g| g.name() == name),
        "expected label {name:?} to retain its name"
    );
}

// ── Label delete ─────────────────────────────────────────────────

#[given(expr = "{word} and {word} are in label {string}")]
fn two_contacts_in_label(world: &mut VauchiWorld, c1: String, c2: String, label: String) {
    let id1 = world.contact_id(&c1);
    let id2 = world.contact_id(&c2);
    let gid = world.group_id(&label);
    world.vauchi.add_contact_to_group(&gid, &id1).unwrap();
    world.vauchi.add_contact_to_group(&gid, &id2).unwrap();
    let work = world.own_field_id("Work Email");
    let personal = world.own_field_id("Personal Email");
    world.vauchi.set_field_shown(&work, false).unwrap();
    world.vauchi.set_field_shown(&personal, true).unwrap();
    world
        .vauchi
        .set_group_field_visibility(&gid, &work, true)
        .unwrap();
    assert!(
        world
            .vauchi
            .get_effective_field_visibility(&id1, &work)
            .unwrap()
    );
}

#[when(expr = "I delete the label {string}")]
fn delete_label(world: &mut VauchiWorld, name: String) {
    open_group_deletion(world, &name);
}

#[when("I confirm the deletion")]
fn confirm_deletion(world: &mut VauchiWorld) {
    answer_confirmation(world, true);
}

#[then(expr = "the label {string} should not exist")]
fn label_should_not_exist(world: &mut VauchiWorld, name: String) {
    let id = world.group_id(&name);
    let groups = engine(world).vauchi().list_groups().unwrap();
    assert!(!groups.iter().any(|g| g.id() == id || g.name() == name));
}

#[then(expr = "{word} and {word} should remain in my contacts")]
fn two_contacts_remain(world: &mut VauchiWorld, c1: String, c2: String) {
    let id1 = world.contact_id(&c1);
    let id2 = world.contact_id(&c2);
    let contacts = engine(world).vauchi().list_contacts().unwrap();
    assert!(
        contacts.iter().any(|c| c.id() == id1),
        "expected {c1} to remain as a contact"
    );
    assert!(
        contacts.iter().any(|c| c.id() == id2),
        "expected {c2} to remain as a contact"
    );
}

#[then("field visibility should fall back to default")]
fn field_visibility_fallback(world: &mut VauchiWorld) {
    let vauchi = world.engine.as_ref().unwrap().vauchi();
    let card = vauchi.own_card().unwrap().unwrap();
    for contact in world.contacts.values() {
        for field in card.fields() {
            assert_eq!(
                vauchi
                    .get_effective_field_visibility(contact, field.id())
                    .unwrap(),
                card.is_field_shown(field.id()),
                "default visibility for {}",
                field.label()
            );
        }
    }
}

// ── Setup / UI no-ops ─────────────────────────────────────────────

// ── Two-Mode Visibility (visibility_labels.feature §Two-Mode) ──────────────
// Note: `Given I have a group {string}` and `When I create a group {string}` are
// already bound in contacts.rs — intentionally absent here to avoid ambiguity.
// Note: `Then the phone field should be marked as shown` is NOT bound because
// `delete_group_and_repropagate` does not automatically make group-only fields
// public; the "Transition from groups to no-group mode" scenario stays skipped.

/// Asserts there are no visibility groups (true for a fresh world).
#[given("I have no groups")]
fn have_no_groups(world: &mut VauchiWorld) {
    let count = world.vauchi.list_groups().unwrap().len();
    assert_eq!(count, 0, "expected no visibility groups, found {count}");
}

/// Adds an email field with label "Email" and the given address as the value.
/// WHY: label "Email" is unique — Background uses "Personal Email" / "Work Email".
#[given(expr = "I have an email field {string}")]
fn have_email_field_value(world: &mut VauchiWorld, value: String) {
    use vauchi_core::{ContactField, FieldType};
    world
        .vauchi
        .add_own_field(ContactField::new(FieldType::Email, "Email", &value, 0))
        .unwrap();
}

/// Adds a phone field with label "Phone" and the given number as the value.
/// WHY: label "Phone" is unique — Background uses "Personal Phone" / "Work Phone".
#[given(expr = "I have a phone field {string}")]
fn have_phone_field_value(world: &mut VauchiWorld, value: String) {
    use vauchi_core::{ContactField, FieldType};
    world
        .vauchi
        .add_own_field(ContactField::new(FieldType::Phone, "Phone", &value, 0))
        .unwrap();
}

/// Marks the "Email"-labeled own-card field as publicly visible.
/// Uses label lookup (not FieldType) to avoid capturing Background fields.
#[when("I mark the email field as shown")]
fn mark_email_shown(world: &mut VauchiWorld) {
    let fid = world.own_field_id("Email");
    world.vauchi.set_own_field_public(&fid).unwrap();
}

/// Assigns the "Phone"-labeled own-card field to a named group:
/// makes it private then grants access to the group.
#[when(expr = "I assign the phone field to {string}")]
fn assign_phone_to_group(world: &mut VauchiWorld, group_name: String) {
    let gid = world.group_id(&group_name);
    let fid = world.own_field_id("Phone");
    world.vauchi.set_own_field_private(&fid).unwrap();
    world
        .vauchi
        .set_group_field_visibility(&gid, &fid, true)
        .unwrap();
}

/// Deletes a named visibility group and repropagates field visibility changes.
/// Distinct step text from `I delete the label {string}` in the label-delete tests.
#[when(expr = "I delete the {string} group")]
fn delete_group_by_name(world: &mut VauchiWorld, name: String) {
    let gid = world.group_id(&name);
    world.vauchi.delete_group_and_repropagate(&gid).unwrap();
    world.groups.remove(&name);
}

/// Verifies the "Email"-labeled field is explicitly visible to everyone.
#[then("all contacts should see the email field")]
fn all_contacts_see_email(world: &mut VauchiWorld) {
    let fid = world.own_field_id("Email");
    let card = world.vauchi.own_card().unwrap().unwrap();
    assert!(
        card.field_visibility().is_explicitly_everyone(&fid),
        "expected \"Email\" field to be visible to everyone"
    );
}

/// Adds a test contact to the Family group and verifies they can see the "Phone" field.
#[then("Family contacts should see the phone field")]
fn family_contacts_see_phone(world: &mut VauchiWorld) {
    let gid = world.group_id("Family");
    let cid = world.add_test_contact("FamilyMember");
    world.vauchi.add_contact_to_group(&gid, &cid).unwrap();
    assert!(
        world
            .vauchi
            .is_field_visible_by_label(&cid, "Phone")
            .unwrap(),
        "expected FamilyMember to see the \"Phone\" field"
    );
}

/// Adds a fresh ungrouped contact and verifies they cannot see the "Phone" field.
#[then("ungrouped contacts should not see the phone field")]
fn ungrouped_no_phone(world: &mut VauchiWorld) {
    let cid = world.add_test_contact("Ungrouped");
    assert!(
        !world
            .vauchi
            .is_field_visible_by_label(&cid, "Phone")
            .unwrap_or(false),
        "expected ungrouped contact NOT to see the \"Phone\" field"
    );
}

/// Verifies the "Email"-labeled field remains visible to everyone after a group is created.
/// WHY: creating a group must NOT retroactively restrict already-public fields (ADR-054).
#[then("the email field should still be marked as shown on the card")]
fn email_still_shown(world: &mut VauchiWorld) {
    let fid = world.own_field_id("Email");
    let card = world.vauchi.own_card().unwrap().unwrap();
    assert!(
        card.field_visibility().is_explicitly_everyone(&fid),
        "expected \"Email\" field to remain visible to everyone after group creation"
    );
}

/// The first group leaves the email entry outside every group, so its own
/// Visible/Hidden toggle still decides who sees it.
#[then("I should be told that entries outside every group keep their own Visible/Hidden toggle")]
fn ungrouped_entry_keeps_its_toggle(world: &mut VauchiWorld) {
    let fid = world.own_field_id("Email");
    assert!(
        !world
            .vauchi
            .list_groups()
            .unwrap()
            .iter()
            .any(|g| g.is_field_visible(&fid)),
        "no group grants the email entry"
    );
    let shown = |world: &VauchiWorld| {
        world
            .vauchi
            .own_card()
            .unwrap()
            .unwrap()
            .is_field_shown(&fid)
    };
    world.vauchi.set_field_shown(&fid, false).unwrap();
    assert!(!shown(world), "the toggle hides it");
    world.vauchi.set_field_shown(&fid, true).unwrap();
    assert!(shown(world), "the toggle shows it again");
}

#[then(expr = "I should see an error naming {string} as taken")]
fn error_names_the_taken_name(world: &mut VauchiWorld, name: String) {
    let Err(error) = &world.last_result else {
        panic!("expected the rename to be refused");
    };
    assert!(error.contains(&name), "{error}");
}

/// Complex setup: creates the group, adds a "Phone" field, and assigns it group-only.
#[given(expr = "I have a group {string} with phone field visible")]
fn have_group_with_phone_visible(world: &mut VauchiWorld, group_name: String) {
    use vauchi_core::{ContactField, FieldType};
    let group = world.vauchi.create_group(&group_name).unwrap();
    world
        .groups
        .insert(group_name.clone(), group.id().to_string());
    world
        .vauchi
        .add_own_field(ContactField::new(
            FieldType::Phone,
            "Phone",
            "+1234567890",
            0,
        ))
        .unwrap();
    let fid = world.own_field_id("Phone");
    world.vauchi.set_own_field_private(&fid).unwrap();
    world
        .vauchi
        .set_group_field_visibility(group.id(), &fid, true)
        .unwrap();
}

/// Adds an "Email" field and immediately marks it as publicly visible.
#[given("I have an email field marked as shown")]
fn have_email_marked_shown(world: &mut VauchiWorld) {
    use vauchi_core::{ContactField, FieldType};
    world
        .vauchi
        .add_own_field(ContactField::new(
            FieldType::Email,
            "Email",
            "user@example.com",
            0,
        ))
        .unwrap();
    let fid = world.own_field_id("Email");
    world.vauchi.set_own_field_public(&fid).unwrap();
}

/// Toggles every own-card field Visible (explicit `Everyone`) — the
/// field-centric model's "share my whole card" arrangement.
#[given(expr = "all my fields are set to {string}")]
fn all_fields_set_to(world: &mut VauchiWorld, mode: String) {
    assert_eq!(
        mode, "visible to all",
        "only the visible-to-all mode is bound"
    );
    let field_ids: Vec<String> = world
        .vauchi
        .own_card()
        .unwrap()
        .unwrap()
        .fields()
        .iter()
        .map(|f| f.id().to_string())
        .collect();
    for fid in field_ids {
        world.vauchi.set_own_field_public(&fid).unwrap();
    }
}

// ── Dave visibility block scenario ────────────────────────────────────────

/// Sets all own-card fields visible to Dave (per-contact Layer C override).
/// Dave is expected to already be in world.contacts from the scenario Background.
#[given("Dave can see all my fields")]
fn dave_can_see_all_fields(world: &mut VauchiWorld) {
    let dave_id = world.contact_id("Dave");
    let field_ids: Vec<String> = world
        .vauchi
        .own_card()
        .unwrap()
        .unwrap()
        .fields()
        .iter()
        .map(|f| f.id().to_string())
        .collect();
    for fid in field_ids {
        // Silently no-ops propagation (no ratchet on test contact) — stores the override.
        world
            .vauchi
            .set_field_public_and_repropagate(&dave_id, &fid)
            .unwrap();
    }
}
