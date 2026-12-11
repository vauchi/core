// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Adding an own-card field with group visibility must not report
//! success when a group grant did not land.
//!
//! The add-field form lets the user tick groups that should see the new
//! detail. Granting happens after the field is saved, so a group that
//! disappears between opening the form and pressing save leaves the user
//! believing they shared something nobody can see. The engine must say
//! so rather than navigating back as if everything worked.

use vauchi_app::ui::{ActionResult, AppEngine};
use vauchi_core::api::Vauchi;

use crate::common::presentation_flow::{
    assert_told_groups_missed, own_card_values, save_form, share_new_entry_with, start_adding_phone,
};

/// Opens the add-entry form from My Info with a phone number typed in and
/// every group in `groups` ticked. Stops before save.
fn fill_add_field_form(engine: &mut AppEngine, value: &str, groups: &[String]) {
    start_adding_phone(engine, value);
    share_new_entry_with(engine, groups);
}

// @scenario: visibility_labels.feature :: A field that could not be shared with a label says so
#[test]
fn add_field_reports_groups_that_did_not_receive_the_new_detail() {
    let mut vauchi = Vauchi::in_memory().expect("in-memory vauchi");
    vauchi.create_identity("Ana").expect("identity created");
    let group_id = vauchi
        .create_group("Work")
        .expect("group created")
        .id()
        .to_string();

    let mut engine = AppEngine::new(vauchi);
    fill_add_field_form(
        &mut engine,
        "+41 79 000 00 00",
        std::slice::from_ref(&group_id),
    );

    // The group goes away while the form is still open — the race the
    // grant loop used to swallow.
    engine
        .vauchi()
        .delete_group(&group_id)
        .expect("group deleted");

    let result = save_form(&mut engine);

    assert_told_groups_missed(&result, 1);
    assert_eq!(
        own_card_values(&engine),
        vec!["+41 79 000 00 00".to_string()],
        "the detail itself was saved — only the grant failed"
    );
}

// @scenario: visibility_labels.feature :: Associate a field with a label
#[test]
fn add_field_navigates_back_when_every_group_grant_lands() {
    let mut vauchi = Vauchi::in_memory().expect("in-memory vauchi");
    vauchi.create_identity("Ana").expect("identity created");
    let group_id = vauchi
        .create_group("Work")
        .expect("group created")
        .id()
        .to_string();

    let mut engine = AppEngine::new(vauchi);
    fill_add_field_form(
        &mut engine,
        "+41 79 111 11 11",
        std::slice::from_ref(&group_id),
    );

    let result = save_form(&mut engine);

    assert!(
        matches!(result, ActionResult::NavigateTo(_)),
        "a fully granted field returns to the parent screen, got {result:?}"
    );
    assert_eq!(
        own_card_values(&engine),
        vec!["+41 79 111 11 11".to_string()],
    );
    assert!(
        engine
            .vauchi()
            .get_group(&group_id)
            .expect("group loads")
            .visible_fields()
            .len()
            == 1,
        "the group received exactly the one field that was granted"
    );
}
