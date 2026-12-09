// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Coverage for the `apply_sync_items` SyncItem-variant arms in
//! `api/vauchi/propagation.rs` that previous tests didn't reach:
//! `DeletionScheduled`, `DeletionCancelled`, `ImportedContactRemoved`,
//! and the visibility-changed/personal-note/proposal-trust paths.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use vauchi_core::Vauchi;
use vauchi_core::api::VauchiEvent;
use vauchi_core::contact::{Contact, Group};
use vauchi_core::contact_card::{ContactCard, ContactField, FieldType};
use vauchi_core::crypto::SymmetricKey;
use vauchi_core::identity::Identity;
use vauchi_core::storage::DeletionState;
use vauchi_core::sync::device_sync::TagSyncData;
use vauchi_core::sync::{GroupSyncData, ImportedContactSyncData, SyncItem};
use vauchi_core::visibility::FieldVisibility;

fn make_vauchi() -> Vauchi {
    let mut wb = Vauchi::in_memory().unwrap();
    wb.create_identity("Alice").unwrap();
    wb
}

fn make_exchanged_contact(name: &str) -> Contact {
    let identity = Identity::create(name, 0);
    Contact::from_exchange(
        *identity.signing_public_key(),
        ContactCard::new(name),
        SymmetricKey::generate(),
        0,
    )
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

// ============================================================
// DeletionScheduled / DeletionCancelled
// ============================================================

// @internal
#[test]
fn apply_sync_deletion_scheduled_writes_state_to_storage() {
    let wb = make_vauchi();
    let scheduled_at = now();
    let execute_at = scheduled_at + 7 * 24 * 60 * 60;

    let applied = wb
        .apply_sync_items(vec![SyncItem::DeletionScheduled {
            scheduled_at,
            execute_at,
            timestamp: scheduled_at,
            erase_guardian_set: false,
            wipe_other_devices: false,
        }])
        .unwrap();

    assert_eq!(applied, 1);
    let state = wb.storage().consent().load_deletion_state().unwrap();
    match state {
        DeletionState::Scheduled {
            scheduled_at: got_scheduled,
            execute_at: got_execute,
            ..
        } => {
            assert_eq!(got_scheduled, scheduled_at);
            assert_eq!(got_execute, execute_at);
        }
        other => panic!("expected DeletionState::Scheduled, got {other:?}"),
    }
}

// A linked device runs the same purge, so it must keep the user's choice.
// @scenario: privacy_compliance :: The relay purge carries my recovery choice
#[test]
fn apply_sync_deletion_scheduled_keeps_the_guardian_set_choice() {
    let wb = make_vauchi();
    let scheduled_at = now();

    wb.apply_sync_items(vec![SyncItem::DeletionScheduled {
        scheduled_at,
        execute_at: scheduled_at + 7 * 24 * 60 * 60,
        timestamp: scheduled_at,
        erase_guardian_set: true,
        wipe_other_devices: false,
    }])
    .unwrap();

    assert!(matches!(
        wb.storage().consent().load_deletion_state().unwrap(),
        DeletionState::Scheduled {
            erase_guardian_set: true,
            ..
        }
    ));
}

// @internal
#[test]
fn apply_sync_deletion_cancelled_clears_state() {
    let wb = make_vauchi();
    wb.storage()
        .consent()
        .save_deletion_state(&DeletionState::Scheduled {
            scheduled_at: 100,
            execute_at: 200,
            erase_guardian_set: false,
            wipe_other_devices: false,
        })
        .unwrap();

    let applied = wb
        .apply_sync_items(vec![SyncItem::DeletionCancelled { timestamp: now() }])
        .unwrap();

    assert_eq!(applied, 1);
    let state = wb.storage().consent().load_deletion_state().unwrap();
    assert!(
        matches!(state, DeletionState::None),
        "DeletionCancelled must clear scheduled state to None, got {state:?}"
    );
}

// ============================================================
// ============================================================

// @internal
#[test]
fn apply_sync_imported_contact_removed_deletes_contact() {
    let wb = make_vauchi();

    // Add an imported contact directly via storage so we have something
    // to remove. Use a UUID-style id matching the imported-contact convention.
    let imported_card = ContactCard::new("Charlie");
    let imported_contact = Contact::from_import(
        "contact-charlie".to_string(),
        imported_card,
        vauchi_core::contact::ImportSource::Manual,
        None,
        0,
    );
    let imported_id = imported_contact.id().to_string();
    wb.add_contact(imported_contact).unwrap();
    assert!(
        wb.get_contact(&imported_id).unwrap().is_some(),
        "precondition: imported contact must exist before sync removal"
    );

    let applied = wb
        .apply_sync_items(vec![SyncItem::ImportedContactRemoved {
            contact_id: imported_id.to_string(),
            timestamp: now(),
        }])
        .unwrap();

    assert_eq!(applied, 1);
    assert!(
        wb.get_contact(&imported_id).unwrap().is_none(),
        "ImportedContactRemoved must delete the contact from storage"
    );
}

// @internal
#[test]
fn apply_sync_imported_contact_removed_nonexistent_is_skipped_non_fatally() {
    let wb = make_vauchi();

    let applied = wb
        .apply_sync_items(vec![SyncItem::ImportedContactRemoved {
            contact_id: "no-such-imported-id".to_string(),
            timestamp: now(),
        }])
        .unwrap();

    // The arm uses storage.delete_contact which is idempotent; counted as applied.
    assert_eq!(applied, 1);
}

// ============================================================
// ============================================================

// @internal
#[test]
fn apply_sync_personal_note_changed_persists_note() {
    let wb = make_vauchi();
    let bob = make_exchanged_contact("Bob");
    let bob_id = bob.id().to_string();
    wb.add_contact(bob).unwrap();

    let applied = wb
        .apply_sync_items(vec![SyncItem::PersonalNoteChanged {
            contact_id: bob_id.clone(),
            note: "met at conference".to_string(),
            timestamp: now(),
        }])
        .unwrap();

    assert_eq!(applied, 1);
    // Notes are encrypted at rest (ADR-021): the contract is that the
    // synced note decrypts through the public read path, not that the raw
    // stored bytes equal the plaintext.
    let note = wb.read_personal_note(&bob_id).unwrap();
    assert_eq!(note.as_deref(), Some("met at conference"));
}

// ============================================================
// ============================================================

// @internal
#[test]
fn apply_sync_proposal_trust_changed_updates_contact_flag() {
    let wb = make_vauchi();
    let bob = make_exchanged_contact("Bob");
    let bob_id = bob.id().to_string();
    wb.add_contact(bob).unwrap();

    assert!(
        !wb.get_contact(&bob_id)
            .unwrap()
            .unwrap()
            .is_proposal_trusted(),
        "default must be not proposal-trusted"
    );

    let applied = wb
        .apply_sync_items(vec![SyncItem::ProposalTrustChanged {
            contact_id: bob_id.clone(),
            proposal_trusted: true,
            timestamp: now(),
        }])
        .unwrap();
    assert_eq!(applied, 1);

    let bob_after = wb.get_contact(&bob_id).unwrap().unwrap();
    assert!(bob_after.is_proposal_trusted(), "flag must flip to true");

    // Roundtrip: flip back to false.
    let _ = wb
        .apply_sync_items(vec![SyncItem::ProposalTrustChanged {
            contact_id: bob_id.clone(),
            proposal_trusted: false,
            timestamp: now(),
        }])
        .unwrap();
    assert!(
        !wb.get_contact(&bob_id)
            .unwrap()
            .unwrap()
            .is_proposal_trusted(),
        "flag must flip back to false"
    );
}

// @internal
#[test]
fn apply_sync_proposal_trust_changed_for_unknown_contact_is_skipped() {
    let wb = make_vauchi();
    let applied = wb
        .apply_sync_items(vec![SyncItem::ProposalTrustChanged {
            contact_id: "no-such-id".to_string(),
            proposal_trusted: true,
            timestamp: now(),
        }])
        .unwrap();
    assert_eq!(applied, 1, "unknown contact is a non-fatal skip");
}

// @scenario: sync_updates :: Group presentation state converges across linked devices
#[test]
fn apply_sync_group_changed_replaces_complete_state() {
    let wb = make_vauchi();
    let mut stale = Group::new("group-work".into(), "Old Work", 1);
    stale.add_contact("old-contact", 2);
    stale.add_visible_field("old-field", 3);
    wb.storage().labels().save_group(&stale).unwrap();

    let mut incoming = Group::new("group-work".into(), "Work", 10);
    incoming.add_contact("contact-bob", 11);
    incoming.add_visible_field("field-email", 12);
    incoming
        .set_display_name_override(Some("Alice at Work"), 13)
        .unwrap();
    incoming
        .set_bio_override(Some("Professional profile"), 14)
        .unwrap();

    wb.apply_sync_items(vec![SyncItem::GroupChanged {
        group_data: GroupSyncData::from_group(&incoming),
        timestamp: incoming.modified_at(),
    }])
    .unwrap();

    let synced = wb.storage().labels().load_group("group-work").unwrap();
    assert_eq!(synced.name(), "Work");
    assert_eq!(synced.contacts(), &HashSet::from(["contact-bob".into()]));
    assert_eq!(
        synced.visible_fields(),
        &HashSet::from(["field-email".into()])
    );
    assert_eq!(synced.display_name_override(), Some("Alice at Work"));
    assert_eq!(synced.bio_override(), Some("Professional profile"));
    assert_eq!(synced.created_at(), 10);
    assert_eq!(synced.modified_at(), 14);
}

// @scenario: contact-annotations.feature - Tags sync to my other linked devices
#[test]
fn apply_sync_tag_change_and_deletion_converges() {
    let wb = make_vauchi();
    let tag_data = TagSyncData {
        id: "tag-work".into(),
        name: "work".into(),
        contact_ids: vec!["contact-bob".into()],
        created_at: 10,
    };
    wb.apply_sync_items(vec![SyncItem::TagChanged {
        tag_data,
        timestamp: 11,
    }])
    .unwrap();

    let synced = wb
        .storage()
        .tags()
        .get_tag("tag-work")
        .unwrap()
        .expect("tag synced");
    assert_eq!(synced.name, "work");
    assert!(synced.contains("contact-bob"));

    wb.apply_sync_items(vec![SyncItem::TagDeleted {
        tag_id: "tag-work".into(),
        timestamp: 12,
    }])
    .unwrap();
    assert!(wb.storage().tags().get_tag("tag-work").unwrap().is_none());
}

// @internal
#[test]
fn apply_sync_group_deleted_removes_group() {
    let wb = make_vauchi();
    // Create directly so the deletion branch starts with a persisted group.
    let label = wb.storage().labels().create_group("ToBeDeleted").unwrap();
    let real_label_id = label.id().to_string();
    assert!(
        wb.storage().labels().load_group(&real_label_id).is_ok(),
        "precondition"
    );

    let applied = wb
        .apply_sync_items(vec![SyncItem::GroupDeleted {
            group_id: real_label_id.clone(),
            timestamp: now(),
        }])
        .unwrap();
    assert_eq!(applied, 1);
    assert!(
        wb.storage().labels().load_group(&real_label_id).is_err(),
        "label must be deleted from storage"
    );
}

// ============================================================
// ============================================================

// @internal
#[test]
fn apply_sync_visibility_changed_writes_per_contact_override() {
    let wb = make_vauchi();
    let bob = make_exchanged_contact("Bob");
    let bob_id = bob.id().to_string();
    wb.add_contact(bob).unwrap();

    let applied = wb
        .apply_sync_items(vec![SyncItem::VisibilityChanged {
            contact_id: bob_id.clone(),
            field_id: "email".to_string(),
            is_visible: false,
            timestamp: now(),
        }])
        .unwrap();
    assert_eq!(applied, 1);
    assert_eq!(
        wb.get_contact_visibility_overrides(&bob_id)
            .unwrap()
            .get("email"),
        Some(&false)
    );
}

// @internal
#[test]
fn apply_sync_visibility_override_removed_clears_override_on_linked_device() {
    let wb = make_vauchi();
    let bob = make_exchanged_contact("Bob");
    let bob_id = bob.id().to_string();
    wb.add_contact(bob).unwrap();
    wb.set_contact_visibility_override(&bob_id, "email", false)
        .unwrap();

    let applied = wb
        .apply_sync_items(vec![SyncItem::VisibilityOverrideRemoved {
            contact_id: bob_id.clone(),
            field_id: "email".to_string(),
            timestamp: now(),
        }])
        .unwrap();

    assert_eq!(applied, 1);
    let overrides = wb.get_contact_visibility_overrides(&bob_id).unwrap();
    assert!(
        overrides.is_empty(),
        "a synced removal must clear the override, got {overrides:?}"
    );
}

// ============================================================
// ImportedContact roundtrip — Add → Update → Remove
// ============================================================

// @internal
#[test]
fn apply_sync_imported_contact_add_update_remove_roundtrip() {
    let wb = make_vauchi();
    let card = ContactCard::new("Dora");
    let imported_contact = Contact::from_import(
        "contact-dora".to_string(),
        card,
        vauchi_core::contact::ImportSource::Manual,
        None,
        0,
    );
    let imported_id = imported_contact.id().to_string();
    let sync_data = ImportedContactSyncData::from_contact(&imported_contact).unwrap();

    let applied = wb
        .apply_sync_items(vec![SyncItem::ImportedContactAdded {
            contact_data: sync_data.clone(),
            timestamp: now(),
        }])
        .unwrap();
    assert_eq!(applied, 1);
    assert!(wb.get_contact(&imported_id).unwrap().is_some());

    // path: build an updated ImportedContactSyncData with the same id,
    // changed display_name.
    let mut updated_sync_data = sync_data;
    updated_sync_data.display_name = "Dora Updated".to_string();
    let mut updated_card = ContactCard::new("Dora Updated");
    let _ = updated_card.set_display_name("Dora Updated");
    updated_sync_data.card_json = serde_json::to_string(&updated_card).unwrap();

    let applied = wb
        .apply_sync_items(vec![SyncItem::ImportedContactUpdated {
            contact_data: updated_sync_data,
            timestamp: now() + 1,
        }])
        .unwrap();
    assert_eq!(applied, 1);
    let after_update = wb.get_contact(&imported_id).unwrap().unwrap();
    assert_eq!(after_update.display_name(), "Dora Updated");

    let applied = wb
        .apply_sync_items(vec![SyncItem::ImportedContactRemoved {
            contact_id: imported_id.to_string(),
            timestamp: now() + 2,
        }])
        .unwrap();
    assert_eq!(applied, 1);
    assert!(wb.get_contact(&imported_id).unwrap().is_none());
}

// ============================================================
// Event dispatch — device-synced changes must live-refresh the UI
//
// Gap A of `2026-06-30-sync-ui-invalidation-sibling-gaps`: every
// `apply_sync_items` arm persisted storage but only `ContactAdded`
// dispatched a `VauchiEvent`, so `affected_screens` never fired and the
// receiving device's screen stayed stale until navigation. Each arm with a
// mapped `affected_screens` entry must now dispatch its event (same class as
// the `!1209` relay-receive fix). Deletion-state arms have no mapped
// invalidation event and must dispatch nothing.
// ============================================================

fn capture_events(wb: &Vauchi) -> Arc<Mutex<Vec<VauchiEvent>>> {
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    let _ = wb.add_event_handler(Arc::new(move |event| sink.lock().unwrap().push(event)));
    events
}

fn added_contact(wb: &mut Vauchi, name: &str) -> String {
    let contact = make_exchanged_contact(name);
    let id = contact.id().to_string();
    wb.add_contact(contact).unwrap();
    id
}

// @internal
#[test]
fn apply_sync_contact_removed_dispatches_contact_removed_event() {
    let mut wb = make_vauchi();
    let bob_id = added_contact(&mut wb, "Bob");
    let events = capture_events(&wb);

    wb.apply_sync_items(vec![SyncItem::ContactRemoved {
        contact_id: bob_id.clone(),
        timestamp: now(),
    }])
    .unwrap();

    let got = events.lock().unwrap();
    assert!(
        matches!(got.as_slice(), [VauchiEvent::ContactRemoved { contact_id }] if *contact_id == bob_id),
        "ContactRemoved sync must dispatch one ContactRemoved event, got {got:?}"
    );
}

// @scenario: release_privacy_multidevice_certification.feature:Every active device can exchange and update
#[test]
fn apply_sync_contact_card_updated_preserves_relationship_state() {
    let mut wb = make_vauchi();
    let bob_id = added_contact(&mut wb, "Bob");
    let before = wb.get_contact(&bob_id).unwrap().unwrap();
    let shared_key = *before.shared_key().unwrap().as_bytes();
    let mut updated = ContactCard::new("Bob Updated");
    updated
        .add_field(ContactField::new(
            FieldType::Email,
            "Email",
            "bob@updated.example",
            now(),
        ))
        .unwrap();

    wb.apply_sync_items(vec![SyncItem::ContactCardUpdated {
        contact_id: bob_id.clone(),
        card_json: serde_json::to_string(&updated).unwrap(),
        timestamp: now(),
        source_device: None,
        revision: None,
    }])
    .unwrap();

    let after = wb.get_contact(&bob_id).unwrap().unwrap();
    assert_eq!(after.display_name(), "Bob Updated");
    assert_eq!(*after.shared_key().unwrap().as_bytes(), shared_key);
    assert!(
        after
            .card()
            .fields()
            .iter()
            .any(|field| field.value() == "bob@updated.example")
    );
}

// @scenario: release_privacy_multidevice_certification.feature:Every active device can exchange and update
#[test]
fn apply_sync_contact_card_updated_does_not_resurrect_removed_contact() {
    let wb = make_vauchi();
    let missing_id = "removed-contact";
    let card = ContactCard::new("Removed Bob");

    wb.apply_sync_items(vec![SyncItem::ContactCardUpdated {
        contact_id: missing_id.to_string(),
        card_json: serde_json::to_string(&card).unwrap(),
        timestamp: now(),
        source_device: None,
        revision: None,
    }])
    .unwrap();

    assert!(wb.get_contact(missing_id).unwrap().is_none());
    assert_eq!(wb.contact_count().unwrap(), 0);
}

// @internal
#[test]
fn apply_sync_card_updated_dispatches_own_card_updated_event() {
    let wb = make_vauchi();
    let events = capture_events(&wb);

    wb.apply_sync_items(vec![SyncItem::CardUpdated {
        field_label: "email".to_string(),
        new_value: "a@b.example".to_string(),
        timestamp: now(),
    }])
    .unwrap();

    let got = events.lock().unwrap();
    assert!(
        matches!(
            got.as_slice(),
            [VauchiEvent::OwnCardUpdated { changed_fields }] if changed_fields == &["email".to_string()]
        ),
        "CardUpdated sync must dispatch OwnCardUpdated(['email']), got {got:?}"
    );
}

// @internal
#[test]
fn apply_sync_empty_card_update_does_not_delete_own_card_field() {
    let wb = make_vauchi();
    wb.add_own_field(ContactField::new(
        FieldType::Email,
        "email",
        "alice@example.com",
        now(),
    ))
    .unwrap();

    let result = wb.apply_sync_items(vec![SyncItem::CardUpdated {
        field_label: "email".to_string(),
        new_value: String::new(),
        timestamp: now(),
    }]);
    assert!(
        result.is_err(),
        "an empty email update must fail validation"
    );

    let card = wb.own_card().unwrap().unwrap();
    let email = card
        .fields()
        .iter()
        .find(|field| field.label() == "email")
        .expect("only CardFieldRemoved may delete a field");
    assert_eq!(email.value(), "alice@example.com");
}

// @scenario: sync_updates :: Own-card field identity and private annotations converge across linked devices
#[test]
fn apply_sync_card_field_synced_keeps_a_same_label_entry_with_another_id() {
    // Owner decision 2026-10-12 (private#649): entries are matched by id.
    // A same-label entry with another id is a different entry and stays —
    // a stale legacy copy now shows as a duplicate the owner can delete,
    // where replacing by label deleted genuine entries.
    let wb = make_vauchi();
    let other_field = ContactField::new(FieldType::Custom, "handle", "old-alice", now());
    let other_id = other_field.id().to_string();
    wb.add_own_field(other_field).unwrap();

    let synced_field = ContactField::new(FieldType::Custom, "handle", "alice", now())
        .with_note("only on my linked devices".to_string());
    let synced_id = synced_field.id().to_string();

    let applied = wb
        .apply_sync_items(vec![SyncItem::CardFieldSynced {
            field: synced_field,
            field_visibility: Some(FieldVisibility::Everyone),
            timestamp: now(),
        }])
        .unwrap();

    assert_eq!(applied, 1);
    let card = wb.own_card().unwrap().unwrap();
    let ids: Vec<&str> = card
        .fields()
        .iter()
        .filter(|field| field.label() == "handle")
        .map(|field| field.id())
        .collect();
    assert_eq!(ids, vec![other_id.as_str(), synced_id.as_str()]);
    let synced = card.fields().iter().find(|f| f.id() == synced_id).unwrap();
    assert_eq!(synced.value(), "alice");
    assert_eq!(synced.note(), Some("only on my linked devices"));
    assert!(card.is_field_shown(&synced_id));
}

// @scenario: sync_updates :: Concurrent linked-device edits converge
// @internal
#[test]
fn apply_sync_card_field_synced_advances_equal_timestamp_winner() {
    let wb = make_vauchi();
    let timestamp = now();
    wb.add_own_field(ContactField::new(
        FieldType::Phone,
        "phone",
        "+12025550501",
        timestamp,
    ))
    .unwrap();
    let mut winner = wb
        .own_card()
        .unwrap()
        .unwrap()
        .fields()
        .iter()
        .find(|field| field.label() == "phone")
        .unwrap()
        .clone();
    winner.set_value("+12025550502", timestamp);

    wb.apply_sync_items(vec![SyncItem::CardFieldSynced {
        field: winner,
        field_visibility: Some(FieldVisibility::Everyone),
        timestamp,
    }])
    .unwrap();

    let card = wb.own_card().unwrap().unwrap();
    let field = card
        .fields()
        .iter()
        .find(|field| field.label() == "phone")
        .unwrap();
    assert_eq!(field.value(), "+12025550502");
    assert_eq!(field.updated_at(), timestamp + 1);
}

// @scenario: sync_updates :: New fields retain the owner's privacy-first default on linked devices
#[test]
fn apply_sync_card_field_synced_without_visibility_keeps_field_hidden() {
    let wb = make_vauchi();
    let field = ContactField::new(FieldType::Custom, "private handle", "alice", now());
    let field_id = field.id().to_string();

    wb.apply_sync_items(vec![SyncItem::CardFieldSynced {
        field,
        field_visibility: None,
        timestamp: now(),
    }])
    .unwrap();

    let card = wb.own_card().unwrap().unwrap();
    assert!(card.fields().iter().any(|current| current.id() == field_id));
    assert!(
        !card.is_field_shown(&field_id),
        "an unruled linked-device field must remain hidden by default"
    );
}

// @scenario: sync_updates :: Own-card field removals converge across linked devices
#[test]
fn apply_sync_card_field_removed_removes_field_and_dispatches_event() {
    let wb = make_vauchi();
    wb.add_own_field(ContactField::new(
        FieldType::Custom,
        "status",
        "available",
        now(),
    ))
    .unwrap();
    let events = capture_events(&wb);

    wb.apply_sync_items(vec![SyncItem::CardFieldRemoved {
        field_label: "status".to_string(),
        field_id: None,
        field_type: None,
        timestamp: now(),
    }])
    .unwrap();

    let card = wb.own_card().unwrap().unwrap();
    assert!(card.fields().iter().all(|field| field.label() != "status"));
    let got = events.lock().unwrap();
    assert!(matches!(
        got.as_slice(),
        [VauchiEvent::OwnCardUpdated { changed_fields }]
            if changed_fields == &["status".to_string()]
    ));
}

// @internal
#[test]
fn apply_sync_visibility_changed_dispatches_visibility_changed_event() {
    let mut wb = make_vauchi();
    let bob_id = added_contact(&mut wb, "Bob");
    let events = capture_events(&wb);

    wb.apply_sync_items(vec![SyncItem::VisibilityChanged {
        contact_id: bob_id.clone(),
        field_id: "email".to_string(),
        is_visible: false,
        timestamp: now(),
    }])
    .unwrap();

    let got = events.lock().unwrap();
    assert!(
        matches!(
            got.as_slice(),
            [VauchiEvent::VisibilityChanged { contact_id, field }]
                if *contact_id == bob_id && field == "email"
        ),
        "VisibilityChanged sync must dispatch VisibilityChanged, got {got:?}"
    );
}

// @internal
#[test]
fn apply_sync_visibility_override_removed_dispatches_visibility_changed_event() {
    let mut wb = make_vauchi();
    let bob_id = added_contact(&mut wb, "Bob");
    let events = capture_events(&wb);

    wb.apply_sync_items(vec![SyncItem::VisibilityOverrideRemoved {
        contact_id: bob_id.clone(),
        field_id: "email".to_string(),
        timestamp: now(),
    }])
    .unwrap();

    let got = events.lock().unwrap();
    assert!(
        matches!(
            got.as_slice(),
            [VauchiEvent::VisibilityChanged { contact_id, field }]
                if *contact_id == bob_id && field == "email"
        ),
        "VisibilityOverrideRemoved sync must dispatch VisibilityChanged, got {got:?}"
    );
}

// @internal
#[test]
fn apply_sync_group_changed_dispatches_label_sync_completed_event() {
    let wb = make_vauchi();
    let events = capture_events(&wb);
    let group = Group::new("group-friends".to_string(), "Friends", now());

    wb.apply_sync_items(vec![SyncItem::GroupChanged {
        group_data: GroupSyncData::from_group(&group),
        timestamp: now(),
    }])
    .unwrap();

    let got = events.lock().unwrap();
    assert!(
        matches!(
            got.as_slice(),
            [VauchiEvent::LabelSyncCompleted { label_id }] if label_id == "group-friends"
        ),
        "GroupChanged sync must dispatch LabelSyncCompleted, got {got:?}"
    );
}

// @internal
#[test]
fn apply_sync_contact_trust_changed_dispatches_contact_updated_event() {
    let mut wb = make_vauchi();
    let bob_id = added_contact(&mut wb, "Bob");
    let events = capture_events(&wb);

    wb.apply_sync_items(vec![SyncItem::ContactTrustChanged {
        contact_id: bob_id.clone(),
        recovery_trusted: true,
        timestamp: now(),
    }])
    .unwrap();

    let got = events.lock().unwrap();
    assert!(
        matches!(
            got.as_slice(),
            [VauchiEvent::ContactUpdated { contact_id, changed_fields }]
                if *contact_id == bob_id && changed_fields == &["recovery_trusted".to_string()]
        ),
        "ContactTrustChanged sync must dispatch ContactUpdated(['recovery_trusted']), got {got:?}"
    );
}

// @internal
#[test]
fn apply_sync_personal_note_changed_dispatches_contact_updated_event() {
    let mut wb = make_vauchi();
    let bob_id = added_contact(&mut wb, "Bob");
    let events = capture_events(&wb);

    wb.apply_sync_items(vec![SyncItem::PersonalNoteChanged {
        contact_id: bob_id.clone(),
        note: "met at conf".to_string(),
        timestamp: now(),
    }])
    .unwrap();

    let got = events.lock().unwrap();
    assert!(
        matches!(
            got.as_slice(),
            [VauchiEvent::ContactUpdated { contact_id, changed_fields }]
                if *contact_id == bob_id && changed_fields == &["personal_note".to_string()]
        ),
        "PersonalNoteChanged sync must dispatch ContactUpdated(['personal_note']), got {got:?}"
    );
}

// @internal
#[test]
fn apply_sync_proposal_trust_changed_dispatches_contact_updated_event() {
    let mut wb = make_vauchi();
    let bob_id = added_contact(&mut wb, "Bob");
    let events = capture_events(&wb);

    wb.apply_sync_items(vec![SyncItem::ProposalTrustChanged {
        contact_id: bob_id.clone(),
        proposal_trusted: true,
        timestamp: now(),
    }])
    .unwrap();

    let got = events.lock().unwrap();
    assert!(
        matches!(
            got.as_slice(),
            [VauchiEvent::ContactUpdated { contact_id, changed_fields }]
                if *contact_id == bob_id && changed_fields == &["proposal_trusted".to_string()]
        ),
        "ProposalTrustChanged sync must dispatch ContactUpdated(['proposal_trusted']), got {got:?}"
    );
}

// @internal
#[test]
fn apply_sync_contact_archived_then_unarchived_dispatch_matching_events() {
    let mut wb = make_vauchi();
    let bob_id = added_contact(&mut wb, "Bob");

    let archived = capture_events(&wb);
    wb.apply_sync_items(vec![SyncItem::ContactArchived {
        contact_id: bob_id.clone(),
        timestamp: now(),
    }])
    .unwrap();
    assert!(
        matches!(
            archived.lock().unwrap().as_slice(),
            [VauchiEvent::ContactArchived { contact_id }] if *contact_id == bob_id
        ),
        "ContactArchived sync must dispatch ContactArchived"
    );

    let unarchived = capture_events(&wb);
    wb.apply_sync_items(vec![SyncItem::ContactUnarchived {
        contact_id: bob_id.clone(),
        timestamp: now(),
    }])
    .unwrap();
    assert!(
        matches!(
            unarchived.lock().unwrap().as_slice(),
            // Two handlers are now attached (archived's + this one); assert the
            // last handler saw exactly one ContactUnarchived.
            [VauchiEvent::ContactUnarchived { contact_id }] if *contact_id == bob_id
        ),
        "ContactUnarchived sync must dispatch ContactUnarchived"
    );
}

// @internal
#[test]
fn apply_sync_imported_contact_added_dispatches_contact_added_event() {
    let wb = make_vauchi();
    let card = ContactCard::new("Dora");
    let imported = Contact::from_import(
        "contact-dora".to_string(),
        card,
        vauchi_core::contact::ImportSource::Manual,
        None,
        0,
    );
    let imported_id = imported.id().to_string();
    let sync_data = ImportedContactSyncData::from_contact(&imported).unwrap();
    let events = capture_events(&wb);

    wb.apply_sync_items(vec![SyncItem::ImportedContactAdded {
        contact_data: sync_data,
        timestamp: now(),
    }])
    .unwrap();

    let got = events.lock().unwrap();
    assert!(
        matches!(
            got.as_slice(),
            [VauchiEvent::ContactAdded { contact_id, .. }] if *contact_id == imported_id
        ),
        "ImportedContactAdded sync must dispatch ContactAdded, got {got:?}"
    );
}

// @internal
#[test]
fn apply_sync_deletion_scheduled_dispatches_no_invalidation_event() {
    let wb = make_vauchi();
    let events = capture_events(&wb);

    wb.apply_sync_items(vec![SyncItem::DeletionScheduled {
        scheduled_at: now(),
        execute_at: now() + 1,
        timestamp: now(),
        erase_guardian_set: false,
        wipe_other_devices: false,
    }])
    .unwrap();

    // No `VauchiEvent` maps deletion-state to a screen today; the settings
    // screen still refreshes on next navigation. Documented residual of Gap A.
    assert!(
        events.lock().unwrap().is_empty(),
        "DeletionScheduled has no mapped invalidation event — must dispatch nothing"
    );
}

// vauchi/private#649: two entries may share a label (both default to
// "Phone"); a linked device's write to one must not delete the other.
// @internal
#[test]
fn a_synced_field_keeps_another_entry_with_the_same_label() {
    let wb = make_vauchi();
    let edited = ContactField::new(FieldType::Phone, "Phone", "5550404", now());
    let edited_id = edited.id().to_string();
    let other = ContactField::new(FieldType::Phone, "Phone", "5550606", now());
    let other_id = other.id().to_string();
    wb.add_own_field(edited.clone()).unwrap();
    wb.add_own_field(other).unwrap();
    let mut from_sibling = edited;
    from_sibling.set_value("5552222", now() + 1);

    wb.apply_sync_items(vec![SyncItem::CardFieldSynced {
        field: from_sibling,
        field_visibility: Some(FieldVisibility::Everyone),
        timestamp: now() + 1,
    }])
    .unwrap();

    let card = wb.own_card().unwrap().unwrap();
    let values: Vec<(String, String)> = card
        .fields()
        .iter()
        .map(|field| (field.id().to_string(), field.value().to_string()))
        .collect();
    assert!(
        values.contains(&(edited_id, "5552222".to_string())),
        "{values:?}"
    );
    assert!(
        values.contains(&(other_id, "5550606".to_string())),
        "the other Phone entry must survive: {values:?}"
    );
}

// vauchi/private#649: a removal carrying an entry id removes that entry,
// not the first entry with its label.
// @internal
#[test]
fn a_removal_with_an_id_removes_that_entry_only() {
    let wb = make_vauchi();
    let first = ContactField::new(FieldType::Phone, "Phone", "5550404", now());
    let first_id = first.id().to_string();
    let second = ContactField::new(FieldType::Phone, "Phone", "5550606", now());
    let second_id = second.id().to_string();
    wb.add_own_field(first).unwrap();
    wb.add_own_field(second).unwrap();

    wb.apply_sync_items(vec![SyncItem::CardFieldRemoved {
        field_label: "Phone".to_string(),
        field_id: Some(second_id),
        field_type: None,
        timestamp: now() + 1,
    }])
    .unwrap();

    let ids: Vec<String> = wb
        .own_card()
        .unwrap()
        .unwrap()
        .fields()
        .iter()
        .map(|field| field.id().to_string())
        .collect();
    assert_eq!(ids, vec![first_id]);
}
