// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Step definitions for contact_card_management.feature

use cucumber::{given, then, when};

use super::app_flow::{answer_confirmation, engine, enter_text, press, tap_row};
use super::common_context::ensure_engine;
use crate::VauchiWorld;
use vauchi_app::ui::{AppScreen, FormDialogType};
use vauchi_core_testkit::scenarios::card_fields::{assert_phone_edit_time_advanced, phone_field};
use vauchi_core_testkit::scenarios::own_card;

fn open_phone_detail(world: &mut VauchiWorld, label: &str) {
    let card = world.vauchi.own_card().unwrap().unwrap();
    phone_field(&card, label);
    world.current_card = Some(card);
    world.pending_label = Some(label.to_owned());
    ensure_engine(world);
    engine(world).navigate_to(AppScreen::MyInfo);
    tap_row(world, label);
}

// ============================================================
// ============================================================

#[given("I have an existing identity")]
fn have_existing_identity(world: &mut VauchiWorld) {
    // Identity creation is handled in VauchiWorld::new()
    world.vauchi.identity().expect("expected Some");
}

#[given("I am logged into Vauchi")]
fn logged_into_vauchi(world: &mut VauchiWorld) {
    // In-memory mode is always "logged in"
    world.vauchi.identity().expect("expected Some");
}

#[given(expr = "I have a contact card with display name {string}")]
fn have_card_with_name(world: &mut VauchiWorld, name: String) {
    let card = world.vauchi.own_card().unwrap().unwrap();
    // If the name doesn't match, update it
    if card.display_name() != name {
        world.vauchi.update_display_name(&name).unwrap();
    }
    let card = world.vauchi.own_card().unwrap().unwrap();
    assert_eq!(card.display_name(), name);
}

// ============================================================
// Adding fields — Given
// ============================================================

#[given("I am viewing my contact card")]
fn viewing_my_card(world: &mut VauchiWorld) {
    let card = world.vauchi.own_card().unwrap().unwrap();
    world.current_card = Some(card);
}

// ============================================================
// Adding fields — When
// ============================================================

#[when(expr = "I add a new field of type {string}")]
fn add_field_of_type(world: &mut VauchiWorld, field_type: String) {
    world.pending_field_type = Some(field_type);
}

#[when(expr = "I set the label to {string}")]
fn set_label(world: &mut VauchiWorld, label: String) {
    world.pending_label = Some(label);
}

#[when(expr = "I set the value to {string}")]
fn set_value(world: &mut VauchiWorld, value: String) {
    world.pending_value = Some(value);
}

#[when("I save the field")]
fn save_field(world: &mut VauchiWorld) {
    use vauchi_core::{ContactField, FieldType};

    let ft_str = world.pending_field_type.take().unwrap();
    let label = world.pending_label.take().unwrap();
    let value = world.pending_value.take().unwrap();

    let field_type = match ft_str.to_lowercase().as_str() {
        "phone" => FieldType::Phone,
        "email" => FieldType::Email,
        "address" => FieldType::Address,
        "website" => FieldType::Website,
        "custom" => FieldType::Custom,
        s if s.starts_with("social") => FieldType::Social,
        other => panic!("Unknown field type: {other}"),
    };

    let field = ContactField::new(field_type, &label, &value, 0);
    world.last_result = match world.vauchi.add_own_field(field) {
        Ok(()) => Ok(()),
        Err(e) => Err(format!("{e}")),
    };

    world.current_card = world.vauchi.own_card().unwrap();
}

// ============================================================
// Adding fields — Then
// ============================================================

#[then(expr = "my contact card should have a phone field labeled {string}")]
fn card_has_phone_field(world: &mut VauchiWorld, label: String) {
    let card = world.current_card.as_ref().unwrap();
    let field = card
        .fields()
        .iter()
        .find(|f| f.label() == label && f.field_type() == vauchi_core::FieldType::Phone);
    assert!(field.is_some(), "Expected phone field labeled '{label}'");
}

#[then(expr = "the phone field should have value {string}")]
fn phone_field_has_value(world: &mut VauchiWorld, value: String) {
    let card = world.current_card.as_ref().unwrap();
    let field = card
        .fields()
        .iter()
        .find(|f| f.field_type() == vauchi_core::FieldType::Phone);
    assert_eq!(field.unwrap().value(), value);
}

#[then(expr = "my contact card should have an email field labeled {string}")]
fn card_has_email_field(world: &mut VauchiWorld, label: String) {
    let card = world.current_card.as_ref().unwrap();
    let field = card
        .fields()
        .iter()
        .find(|f| f.label() == label && f.field_type() == vauchi_core::FieldType::Email);
    assert!(field.is_some(), "Expected email field labeled '{label}'");
}

#[then(expr = "the email field should have value {string}")]
fn email_field_has_value(world: &mut VauchiWorld, value: String) {
    let card = world.current_card.as_ref().unwrap();
    let field = card
        .fields()
        .iter()
        .find(|f| f.field_type() == vauchi_core::FieldType::Email);
    assert_eq!(field.unwrap().value(), value);
}

#[then(expr = "my contact card should have a social field of type {string}")]
fn card_has_social_field(world: &mut VauchiWorld, _social_type: String) {
    let card = world.current_card.as_ref().unwrap();
    let field = card
        .fields()
        .iter()
        .find(|f| f.field_type() == vauchi_core::FieldType::Social);
    assert!(field.is_some(), "Expected social field");
}

#[then(expr = "the field should be labeled {string}")]
fn field_labeled(world: &mut VauchiWorld, label: String) {
    let card = world.current_card.as_ref().unwrap();
    let field = card.fields().iter().find(|f| f.label() == label);
    assert!(field.is_some(), "Expected field labeled '{label}'");
}

#[then(expr = "the field should have value {string}")]
fn field_has_value(world: &mut VauchiWorld, value: String) {
    let card = world.current_card.as_ref().unwrap();
    // Find the most recently added field (last in list)
    let field = card.fields().last().unwrap();
    assert_eq!(field.value(), value);
}

#[then(expr = "my contact card should have an address field labeled {string}")]
fn card_has_address_field(world: &mut VauchiWorld, label: String) {
    let card = world.current_card.as_ref().unwrap();
    let field = card
        .fields()
        .iter()
        .find(|f| f.label() == label && f.field_type() == vauchi_core::FieldType::Address);
    assert!(field.is_some(), "Expected address field labeled '{label}'");
}

#[then(expr = "the address field should have value {string}")]
fn address_field_has_value(world: &mut VauchiWorld, value: String) {
    let card = world.current_card.as_ref().unwrap();
    let field = card
        .fields()
        .iter()
        .find(|f| f.field_type() == vauchi_core::FieldType::Address);
    assert_eq!(field.unwrap().value(), value);
}

#[then(expr = "my contact card should have a website field labeled {string}")]
fn card_has_website_field(world: &mut VauchiWorld, label: String) {
    let card = world.current_card.as_ref().unwrap();
    let field = card
        .fields()
        .iter()
        .find(|f| f.label() == label && f.field_type() == vauchi_core::FieldType::Website);
    assert!(field.is_some(), "Expected website field labeled '{label}'");
}

#[then(expr = "my contact card should have a custom field labeled {string}")]
fn card_has_custom_field(world: &mut VauchiWorld, label: String) {
    let card = world.current_card.as_ref().unwrap();
    let field = card
        .fields()
        .iter()
        .find(|f| f.label() == label && f.field_type() == vauchi_core::FieldType::Custom);
    assert!(field.is_some(), "Expected custom field labeled '{label}'");
}

// ============================================================
// Display name — Given/When/Then
// ============================================================

#[given(expr = "my display name is {string}")]
fn display_name_is(world: &mut VauchiWorld, name: String) {
    let card = world.vauchi.own_card().unwrap().unwrap();
    if card.display_name() != name {
        world.vauchi.update_display_name(&name).unwrap();
    }
}

#[when(expr = "I change my display name to {string}")]
fn change_display_name(world: &mut VauchiWorld, name: String) {
    world.pending_display_name = Some(name);
}

#[when("I save the changes")]
fn save_changes(world: &mut VauchiWorld) {
    if matches!(
        world.engine.as_ref().map(|e| e.current_app_screen()),
        Some(AppScreen::FormDialog {
            dialog_type: FormDialogType::EditField { .. }
        })
    ) {
        press(world, "Save");
        return;
    }
    if let Some(name) = world.pending_display_name.take() {
        world.last_result = match super::duress::vauchi(world).update_display_name(&name) {
            Ok(()) => Ok(()),
            Err(e) => Err(format!("{e}")),
        };
    } else if let (Some(label), Some(value)) =
        (world.pending_label.take(), world.pending_value.take())
    {
        // WHY: field value edit — get snapshot, mutate, persist via update_own_card.
        let field_id = super::duress::vauchi(world)
            .own_card()
            .unwrap()
            .unwrap()
            .fields()
            .iter()
            .find(|f| f.label() == label)
            .map(|f| f.id().to_string())
            .unwrap_or_else(|| panic!("no own-card field labeled {label:?}"));
        let mut card = super::duress::vauchi(world).own_card().unwrap().unwrap();
        card.update_field_value(&field_id, &value, 0).unwrap();
        world.last_result = super::duress::vauchi(world)
            .update_own_card(&card)
            .map(|_| ())
            .map_err(|e| e.to_string());
    }
    world.current_card = super::duress::vauchi(world).own_card().unwrap();
}

#[then(expr = "my contact card should have display name {string}")]
fn card_has_display_name(world: &mut VauchiWorld, name: String) {
    let vauchi = world
        .engine
        .as_ref()
        .map_or(&world.vauchi, |engine| engine.vauchi());
    let card = vauchi.own_card().unwrap().unwrap();
    assert_eq!(card.display_name(), name);
}

// ============================================================
// Field validation — Given/When/Then
// ============================================================

/// Sets up context for a field-validation scenario without adding to the card.
#[given("I am adding a phone field")]
fn adding_phone_field(world: &mut VauchiWorld) {
    world.pending_field_type = Some("phone".to_string());
}

#[given("I am adding an email field")]
fn adding_email_field(world: &mut VauchiWorld) {
    world.pending_field_type = Some("email".to_string());
}

#[given("I am adding a field")]
fn adding_generic_field(world: &mut VauchiWorld) {
    world.pending_field_type = Some("custom".to_string());
}

/// "I enter X as the value" — validation-scenario phrasing (no label step needed).
#[when(expr = "I enter {string} as the value")]
fn enter_value(world: &mut VauchiWorld, value: String) {
    world.pending_value = Some(value);
}

/// Runs validation immediately so that `Then I should see an error` can check last_result.
#[when("I enter a value exceeding 1000 characters")]
fn enter_overlong_value(world: &mut VauchiWorld) {
    use vauchi_core::{ContactField, FieldType};
    let ft_str = world
        .pending_field_type
        .take()
        .unwrap_or_else(|| "custom".to_string());
    let label = world.pending_label.take().unwrap_or_else(|| ft_str.clone());
    let field_type = match ft_str.to_lowercase().as_str() {
        "phone" => FieldType::Phone,
        "email" => FieldType::Email,
        _ => FieldType::Custom,
    };
    let value = "x".repeat(1001);
    let field = ContactField::new(field_type, &label, &value, 0);
    world.last_result = field.validate().map_err(|e| e.to_string());
}

/// Validates the pending field and asserts pass/fail.
#[then(expr = "the validation should {string}")]
fn validation_should(world: &mut VauchiWorld, expected: String) {
    use vauchi_core::{ContactField, FieldType};
    let ft_str = world
        .pending_field_type
        .take()
        .unwrap_or_else(|| "custom".to_string());
    let label = world.pending_label.take().unwrap_or_else(|| ft_str.clone());
    let value = world.pending_value.take().unwrap_or_default();
    let field_type = match ft_str.to_lowercase().as_str() {
        "phone" => FieldType::Phone,
        "email" => FieldType::Email,
        "social" => FieldType::Social,
        "address" => FieldType::Address,
        "website" => FieldType::Website,
        other => {
            let _ = other;
            FieldType::Custom
        }
    };
    let is_social = field_type == FieldType::Social;
    let field = ContactField::new(field_type, &label, &value, 0);
    // Username rules are an input check, not part of validate(), so a
    // received card is never judged by them (vauchi/private#734 T1.4).
    world.last_result = field
        .validate()
        .and_then(|()| {
            if is_social {
                vauchi_core::contact_card::validate_social_username(
                    &world.social_networks,
                    &label,
                    &value,
                )
            } else {
                Ok(())
            }
        })
        .map_err(|e| e.to_string());
    match expected.as_str() {
        "pass" => assert!(
            world.last_result.is_ok(),
            "expected validation to pass but got: {:?}",
            world.last_result
        ),
        "fail" => assert!(
            world.last_result.is_err(),
            "expected validation to fail but it passed"
        ),
        other => panic!("unknown expected result {other:?}, expected 'pass' or 'fail'"),
    }
}

/// Core validates structure; the UI translates errors to user-readable messages.
/// Non-empty messages verify that an error was produced; empty messages verify success.
#[then(expr = "I should see message {string}")]
fn should_see_message(world: &mut VauchiWorld, message: String) {
    if message.is_empty() {
        assert!(
            world.last_result.is_ok(),
            "expected no error (empty message) but got: {:?}",
            world.last_result
        );
    } else {
        assert!(
            world.last_result.is_err(),
            "expected an error (message: {message:?}) but validation passed"
        );
    }
}

#[then("the field should not be saved")]
fn field_not_saved(world: &mut VauchiWorld) {
    assert!(
        world.last_result.is_err(),
        "expected field to not be saved (validation error)"
    );
}

// ── Social network fields (offline-cache scenario) ─────────────

/// Stands for the copy the content CDN served; the bundled list until a
/// step gives a network a rule.
#[given("the networks list from the content CDN has been loaded")]
fn networks_list_loaded(world: &mut VauchiWorld) {
    world.social_networks = vauchi_core::social::SocialNetworkRegistry::with_defaults();
}

/// A list holding only `network`, whose username rule is data in that list
/// (private#631): Core has no rule of its own to fall back on.
#[given(expr = "it gives {string} a username of at most {int} letters, digits or underscores")]
fn list_gives_username_rule(world: &mut VauchiWorld, network: String, max_len: usize) {
    let data = serde_json::json!([{
        "id": network.to_lowercase().replace(' ', ""),
        "name": network,
        "url": "https://example.net/{username}",
        "username": {"max_len": max_len, "charset": "alnum_underscore", "strip_at": true},
    }]);
    world.social_networks = vauchi_core::social::SocialNetworkRegistry::from_data_bytes(
        &serde_json::to_vec(&data).unwrap(),
    )
    .expect("valid network data");
}

// ── Field edit & remove (contact_card_management.feature §Edit/Remove) ──────

/// Adds a phone field with the given label and value to the own card.
#[given(expr = "my contact card has a phone field {string} with value {string}")]
fn own_card_has_phone_with_value(world: &mut VauchiWorld, label: String, value: String) {
    use vauchi_core::{ContactField, FieldType};
    // Put another phone first so a lookup by type alone selects the wrong entry.
    world
        .vauchi
        .add_own_field(ContactField::new(
            FieldType::Phone,
            &format!("Other {label}"),
            "+1-555-0100",
            0,
        ))
        .unwrap();
    world
        .vauchi
        .add_own_field(ContactField::new(FieldType::Phone, &label, &value, 0))
        .unwrap();
}

/// Adds a phone field with the given label to the own card (no specific value).
#[given(expr = "my contact card has a phone field {string}")]
fn own_card_has_phone_labeled(world: &mut VauchiWorld, label: String) {
    use vauchi_core::{ContactField, FieldType};
    world
        .vauchi
        .add_own_field(ContactField::new(
            FieldType::Phone,
            &label,
            "+1-555-000-0000",
            0,
        ))
        .unwrap();
}

#[when(expr = "I edit the {string} phone field")]
fn edit_phone_field(world: &mut VauchiWorld, label: String) {
    open_phone_detail(world, &label);
    press(world, "Edit");
}

#[when(expr = "I change the value to {string}")]
fn change_value_to(world: &mut VauchiWorld, value: String) {
    enter_text(world, "Value", value);
}

#[when("I cancel the edit")]
fn cancel_edit(world: &mut VauchiWorld) {
    press(world, "Cancel");
    answer_confirmation(world, true);
    assert!(matches!(
        engine(world).current_app_screen(),
        AppScreen::MyInfoEntryDetail { .. }
    ));
}

#[when(expr = "I remove the {string} phone field")]
fn remove_phone_field(world: &mut VauchiWorld, label: String) {
    open_phone_detail(world, &label);
    tap_row(world, "Delete");
}

#[when(expr = "I attempt to remove the {string} phone field")]
fn attempt_remove_phone_field(world: &mut VauchiWorld, label: String) {
    open_phone_detail(world, &label);
    tap_row(world, "Delete");
}

#[when("I confirm the removal")]
fn confirm_removal(world: &mut VauchiWorld) {
    answer_confirmation(world, true);
}

#[when("I cancel the removal")]
fn cancel_removal(world: &mut VauchiWorld) {
    answer_confirmation(world, false);
}

#[then("the last modified timestamp should be updated")]
fn last_modified_updated(world: &mut VauchiWorld) {
    let before = world.current_card.as_ref().expect("card before edit");
    let label = world.pending_label.as_deref().expect("edited phone field");
    let after = world
        .engine
        .as_ref()
        .unwrap()
        .vauchi()
        .own_card()
        .unwrap()
        .unwrap();
    assert_phone_edit_time_advanced(before, &after, label);
    let other = before
        .fields()
        .iter()
        .find(|field| field.field_type() == vauchi_core::FieldType::Phone && field.label() != label)
        .expect("card edit fixture includes a second phone");
    assert_eq!(phone_field(&after, other.label()), other);
}

#[then(expr = "the {string} phone field should have value {string}")]
fn labeled_phone_field_has_value(world: &mut VauchiWorld, label: String, expected: String) {
    let saved = engine(world).vauchi().own_card().unwrap().unwrap();
    assert_eq!(phone_field(&saved, &label).value(), expected);
}

#[then(expr = "the {string} phone field should still have value {string}")]
fn labeled_phone_field_still_has_value(world: &mut VauchiWorld, label: String, expected: String) {
    let saved = engine(world).vauchi().own_card().unwrap().unwrap();
    assert_eq!(phone_field(&saved, &label).value(), expected);
}

#[then(expr = "my contact card should not have a field labeled {string}")]
fn card_has_no_field_labeled(world: &mut VauchiWorld, label: String) {
    let card = engine(world).vauchi().own_card().unwrap().unwrap();
    assert!(
        !card.fields().iter().any(|f| f.label() == label),
        "field {label:?} survived removal"
    );
}

#[then(expr = "my contact card should still have the {string} phone field")]
fn card_still_has_phone_field(world: &mut VauchiWorld, label: String) {
    let saved = engine(world).vauchi().own_card().unwrap().unwrap();
    let before = world.current_card.as_ref().expect("card before removal");
    assert_eq!(phone_field(&saved, &label), phone_field(before, &label));
}

// ── Display name, picture and profile link (vauchi_core_testkit own_card) ──

#[when(expr = "I try to change my display name to {string}")]
fn try_change_display_name(world: &mut VauchiWorld, name: String) {
    let result = own_card::try_rename(super::duress::vauchi(world), &name);
    world.last_error_message = result.clone().err();
    world.last_result = result;
}

#[then(expr = "my display name should remain {string}")]
fn display_name_remains(world: &mut VauchiWorld, name: String) {
    own_card::assert_display_name(super::duress::vauchi(world), &name);
}

#[given("my contact card has no avatar")]
fn card_has_no_avatar(world: &mut VauchiWorld) {
    own_card::assert_no_avatar(own_card::avatar(super::duress::vauchi(world)).as_deref());
}

#[given("my contact card has an avatar")]
fn card_has_an_avatar(world: &mut VauchiWorld) {
    let vauchi = super::duress::vauchi(world);
    own_card::add_avatar(vauchi, &own_card::bmp_image(16));
    own_card::assert_has_avatar(own_card::avatar(vauchi).as_deref());
}

#[given("I am adding an avatar")]
fn adding_an_avatar(world: &mut VauchiWorld) {
    let vauchi = super::duress::vauchi(world);
    assert!(
        vauchi.own_card().unwrap().is_some(),
        "there is no card to add a picture to"
    );
}

#[when("I add an avatar image")]
fn add_avatar_image(world: &mut VauchiWorld) {
    own_card::add_avatar(super::duress::vauchi(world), &own_card::bmp_image(16));
}

#[when("I select an image larger than 32KB")]
fn select_large_image(world: &mut VauchiWorld) {
    let image = own_card::bmp_image(200);
    assert!(
        image.len() > 32 * 1024,
        "the image takes {} bytes",
        image.len()
    );
    own_card::add_avatar(super::duress::vauchi(world), &image);
}

#[when("I remove the avatar")]
fn remove_avatar(world: &mut VauchiWorld) {
    own_card::remove_avatar(super::duress::vauchi(world));
}

#[then("my contact card should display the avatar")]
#[then("the normalized avatar should be saved")]
fn card_shows_avatar(world: &mut VauchiWorld) {
    own_card::assert_has_avatar(own_card::avatar(super::duress::vauchi(world)).as_deref());
}

#[then("the stored avatar should be lossy WebP of at most 8192 bytes (ADR-042)")]
#[then("core should convert and resize it to lossy WebP of at most 8192 bytes")]
fn avatar_is_small_lossy_webp(world: &mut VauchiWorld) {
    own_card::assert_small_lossy_webp(own_card::avatar(super::duress::vauchi(world)).as_deref());
}

#[then("my contact card should not display an avatar")]
fn card_shows_no_avatar(world: &mut VauchiWorld) {
    own_card::assert_no_avatar(own_card::avatar(super::duress::vauchi(world)).as_deref());
}

#[given(expr = "I have a social field for {string} with value {string}")]
fn have_social_field(world: &mut VauchiWorld, network: String, handle: String) {
    super::duress::vauchi(world)
        .add_own_field(own_card::social_entry(&network, &handle))
        .unwrap();
}

#[when("I view the field details")]
fn view_field_details(world: &mut VauchiWorld) {
    let card = super::duress::vauchi(world).own_card().unwrap().unwrap();
    let [entry] = card.fields() else {
        panic!("the card holds {} entries, not one", card.fields().len());
    };
    world.profile_link = own_card::profile_link(entry);
}

#[then(expr = "I should see the profile URL {string}")]
fn see_profile_url(world: &mut VauchiWorld, url: String) {
    own_card::assert_profile_link(world.profile_link.as_deref(), &url);
}

#[then("I should be able to open the profile link")]
fn can_open_profile_link(world: &mut VauchiWorld) {
    own_card::assert_openable(world.profile_link.as_deref());
}
