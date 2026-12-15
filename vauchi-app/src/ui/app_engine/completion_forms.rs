// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Form-dialog completion handlers for `AppEngine` — split from
//! `completion.rs` (file-size hard limit) along the existing seam:
//! `complete_form_dialog` + the per-`FormDialogType` helpers and the
//! shared `form_saved` tail.

use super::error_type::ErrorType;
use super::{AppEngine, AppScreen};
use crate::ui::action::ActionResult;
use crate::ui::form_dialog::FormDialogType;
use vauchi_core::contact_card::FieldType;
use vauchi_core::{VauchiError, VauchiResult, storage::StorageError};

/// The most characters Core's group store takes in a group name. A longer
/// one is refused there with no error of its own to tell it by, so the
/// form refuses it first, on its input.
const MAX_GROUP_NAME_CHARS: usize = 50;

impl AppEngine {
    /// Form dialog complete: dispatch by dialog type, then the common
    /// save-and-navigate-back tail (`form_saved`). Cancel navigates back.
    pub(super) fn complete_form_dialog(&mut self, dialog_type: &FormDialogType) -> ActionResult {
        // Cancel navigates back without saving
        if self.engine.was_cancelled() {
            let screen = self.navigate_back();
            return ActionResult::NavigateTo(screen);
        }
        use crate::ui::FormInput;
        let input = match self.engine.engine_output() {
            Some(crate::ui::EngineOutput::Form(input)) => Some(input),
            other => {
                tracing::warn!(?other, "form-dialog completion without Form output");
                None
            }
        };
        match dialog_type {
            FormDialogType::EditName { .. } => {
                let name = match input {
                    Some(FormInput::EditName { name }) => Some(name),
                    _ => None,
                };
                self.form_edit_name(name)
            }
            FormDialogType::EditField { field_id, .. } => {
                let (value, note) = match input {
                    Some(FormInput::EditField { value, note }) => (value, note),
                    _ => (String::new(), String::new()),
                };
                self.form_edit_field(field_id, value, note)
            }
            FormDialogType::AddField { .. } => self.form_add_field(input),
            FormDialogType::CreateGroup => {
                let name = match input {
                    Some(FormInput::CreateGroup { name }) => Some(name),
                    _ => None,
                };
                self.form_create_group(name)
            }
            FormDialogType::NamePlace { contact_ids } => {
                let name = match input {
                    Some(FormInput::NamePlace { name }) => name,
                    _ => String::new(),
                };
                self.form_name_place(contact_ids, &name)
            }
            FormDialogType::RenameGroup { group_id, .. } => {
                let name = match input {
                    Some(FormInput::RenameGroup { name }) => Some(name),
                    _ => None,
                };
                self.form_rename_group(group_id, name)
            }
            FormDialogType::EditRelayUrl { .. } => match input {
                // Persist durably via core so the change survives a restart on
                // every frontend (mobile had no Backend, so this was a no-op).
                Some(FormInput::EditRelayUrl { url, anchor }) => {
                    if vauchi_core::relay_url::validate_configured_relay_url(url.trim()).is_err() {
                        return ActionResult::ValidationError {
                            component_id: "relay_url".into(),
                            message: self.t("validation.relay_url_https"),
                        };
                    }
                    match relay_anchor_input(&url, &anchor) {
                        Ok(_) if !self.vauchi.config().relay.has_ohttp_route(url.trim()) => {
                            ActionResult::ValidationError {
                                component_id: "relay_url".into(),
                                message: self.t("validation.relay_ohttp_route_missing"),
                            }
                        }
                        Ok(anchor) => {
                            let result = self.vauchi.set_relay(&url, anchor);
                            self.form_saved(result)
                        }
                        Err(message_key) => ActionResult::ValidationError {
                            component_id: "relay_anchor".into(),
                            message: self.t(message_key),
                        },
                    }
                }
                _ => self.form_saved(Ok(())),
            },
        }
    }

    /// Localized inline message for a field-value validation failure,
    /// anchored on the value input.
    ///
    /// Validating before the save is what keeps the error out of the UI as
    /// a `Display` chain: letting `update_own_card` fail surfaced
    /// `invalid state: Validation error: Invalid phone number format` to
    /// users (verification 2026-08-07, TUI-12/QT-5). Core owns the
    /// error-to-copy translation (ADR-045 Amendment 1) — a shell must
    /// never receive the chain and never classify it.
    ///
    /// `network` names a social field's network (its id or label); the
    /// username rule comes from the active network data (#734).
    fn field_value_validation_error(
        &self,
        field_type: &FieldType,
        network: &str,
        value: &str,
    ) -> Option<ActionResult> {
        use vauchi_core::contact_card::ValidationError as Ve;
        let checked = vauchi_core::contact_card::validate_value(field_type, value).and_then(|()| {
            if *field_type == FieldType::Social {
                vauchi_core::contact_card::validate_social_username(
                    &crate::social::active_registry(),
                    network,
                    value,
                )
            } else {
                Ok(())
            }
        });
        let message = match checked {
            Ok(()) => return None,
            Err(Ve::InvalidPhone) => self.t("validation.invalid_phone"),
            Err(Ve::InvalidEmail) => self.t("validation.invalid_email"),
            Err(Ve::InvalidUrl) => self.t("validation.invalid_url"),
            Err(Ve::EmptyValue) => self.t("validation.field_empty"),
            Err(Ve::ValueTooLong { max }) => crate::i18n::get_string_with_args(
                self.render_context.resolved_locale(),
                "validation.too_long",
                &[("max", &max.to_string())],
            ),
            Err(Ve::InvalidSocialUsername) => self.t("validation.invalid_format"),
            // ValidationError is #[non_exhaustive]: a variant added later
            // must degrade to generic copy here rather than fall through to
            // the save and reach the user as a Display chain.
            Err(_) => self.t("validation.invalid_format"),
        };
        Some(ActionResult::ValidationError {
            component_id: "field_value".into(),
            message,
        })
    }

    /// Common tail for a saved form dialog: invalidate the parent cache
    /// (except Onboarding, whose state must survive round-trips) and
    /// navigate back, or surface the save error.
    fn form_saved(&mut self, result: VauchiResult<()>) -> ActionResult {
        match result {
            Ok(()) => {
                self.invalidate_parent_screen_cache();
                let screen = self.navigate_back();
                ActionResult::NavigateTo(screen)
            }
            Err(error) => self.form_not_saved((&error).into()),
        }
    }

    /// A refused save with no sentence of its own: the shared one on
    /// screen, the error's type in the log. An error's text is English
    /// written for developers and can name a contact, so it reaches
    /// neither (vauchi/private#888).
    fn form_not_saved(&self, error_type: ErrorType) -> ActionResult {
        tracing::warn!(%error_type, "[Form] Failed: save refused");
        ActionResult::ShowAlert {
            title: self.t("error.title"),
            message: self.t("form.save_failed"),
        }
    }

    /// The inline refusal on `component_id` for a value longer than `max`
    /// characters once trimmed, counted as Core counts it.
    fn too_long(&self, component_id: &str, value: &str, max: usize) -> Option<ActionResult> {
        (value.trim().chars().count() > max).then(|| ActionResult::ValidationError {
            component_id: component_id.into(),
            message: crate::i18n::get_string_with_args(
                self.render_context.resolved_locale(),
                "validation.too_long",
                &[("max", &max.to_string())],
            ),
        })
    }

    /// The inline refusal for a group name Core would refuse: empty, or
    /// longer than a group name may be.
    fn group_name_invalid(&self, name: &str) -> Option<ActionResult> {
        if name.trim().is_empty() {
            return Some(ActionResult::ValidationError {
                component_id: "group_name".into(),
                message: self.t("groups.error_empty_name"),
            });
        }
        self.too_long("group_name", name, MAX_GROUP_NAME_CHARS)
    }

    /// The alert for a group save Core refused because another group is
    /// already called `name`.
    fn group_name_taken(&self, name: &str, result: &VauchiResult<()>) -> Option<ActionResult> {
        matches!(
            result,
            Err(VauchiError::Storage(StorageError::AlreadyExists(_)))
        )
        .then(|| ActionResult::ShowAlert {
            title: self.t("error.title"),
            message: crate::i18n::get_string_with_args(
                self.render_context.resolved_locale(),
                "groups.error_name_taken",
                &[("name", name)],
            ),
        })
    }

    /// A save Core refused because the card, or what a contact receives of
    /// it, would grow past the size the contact accepts, shown on
    /// `component_id` (vauchi/private#1589, #1618).
    fn card_too_large(
        &mut self,
        component_id: &str,
        result: &VauchiResult<()>,
    ) -> Option<ActionResult> {
        match result {
            Err(
                e @ (VauchiError::Storage(StorageError::OwnCardTooLarge { .. })
                | VauchiError::UpdateTooLarge { .. }),
            ) => Some(self.annotation_refused(component_id, e)),
            _ => None,
        }
    }

    /// Drop the parent screen's cached engine so it refreshes with the
    /// data the form just wrote.
    ///
    /// Exception: don't invalidate Onboarding — its state machine (step,
    /// groups, name) must survive FormDialog round-trips. The onboarding
    /// ContactInfo screen syncs fields from storage.
    fn invalidate_parent_screen_cache(&mut self) {
        if let Some(parent) = self.nav_history.last()
            && !matches!(parent, AppScreen::Onboarding)
        {
            self.engine_cache.remove(parent);
        }
    }

    /// `FormDialogType::EditName` — update the display name.
    fn form_edit_name(&mut self, input: Option<String>) -> ActionResult {
        let name = input.unwrap_or_default();
        if name.trim().is_empty() {
            return ActionResult::ValidationError {
                component_id: "display_name".into(),
                message: self.t("settings.error_empty_name"),
            };
        }
        if let Some(too_long) = self.too_long(
            "display_name",
            &name,
            vauchi_core::card::MAX_DISPLAY_NAME_LENGTH,
        ) {
            return too_long;
        }
        let result = self.vauchi.update_display_name(&name);
        if let Some(refused) = self.card_too_large("display_name", &result) {
            return refused;
        }
        self.form_saved(result)
    }

    /// `FormDialogType::EditField` — update a field's value + note.
    fn form_edit_field(&mut self, field_id: &str, value: String, note: String) -> ActionResult {
        let note = note.trim().to_string();
        let now = self.vauchi.clock().unix_seconds();
        let result = match self.vauchi.own_card() {
            Ok(Some(mut card)) => {
                if let Some(field) = card.fields().iter().find(|f| f.id() == field_id)
                    && let Some(invalid) = self.field_value_validation_error(
                        &field.field_type(),
                        field.label(),
                        &value,
                    )
                {
                    return invalid;
                }
                if let Err(e) = card.update_field_value(field_id, &value, now) {
                    return self.form_not_saved((&e).into());
                }
                let note_opt = if note.is_empty() { None } else { Some(note) };
                if let Err(e) = card.update_field_note(field_id, note_opt) {
                    return self.form_not_saved((&e).into());
                }
                self.vauchi.update_own_card(&card).map(|_| ())
            }
            Ok(None) => {
                return ActionResult::ShowAlert {
                    title: self.t("error.title"),
                    message: self.t("contact_detail.card_not_found"),
                };
            }
            Err(e) => Err(e),
        };
        if let Some(refused) = self.card_too_large("field_value", &result) {
            return refused;
        }
        self.form_saved(result)
    }

    /// `FormDialogType::AddField` — parse + add a new own-card field, then
    /// apply group visibility and buffer it into a cached onboarding engine.
    fn form_add_field(&mut self, input: Option<crate::ui::FormInput>) -> ActionResult {
        let (entry_type, label_input, value, note, groups) = match input {
            Some(crate::ui::FormInput::AddField {
                entry_type,
                label,
                value,
                note,
                groups,
            }) => (entry_type, label, value, note, groups),
            _ => (
                "custom".to_string(),
                String::new(),
                String::new(),
                String::new(),
                Vec::new(),
            ),
        };
        let entry_type = entry_type.trim();
        let label_input = label_input.trim();
        let value = value.trim();
        let note = note.trim();
        if value.is_empty() {
            return ActionResult::ValidationError {
                component_id: "field_value".into(),
                message: self.t("validation.field_empty"),
            };
        }
        let field_type = match entry_type {
            "phone" => FieldType::Phone,
            "email" => FieldType::Email,
            "social" => FieldType::Social,
            s if s.starts_with("social:") => FieldType::Social,
            "address" => FieldType::Address,
            "website" => FieldType::Website,
            "birthday" => FieldType::Birthday,
            _ => FieldType::Custom,
        };
        let network = entry_type.strip_prefix("social:").unwrap_or(label_input);
        if let Some(invalid) = self.field_value_validation_error(&field_type, network, value) {
            return invalid;
        }
        // Use label_input if provided, otherwise derive from catalog
        let label = if !label_input.is_empty() {
            label_input.to_string()
        } else if let Some(entry) = self.field_catalog.get(entry_type) {
            entry.display_name.clone()
        } else {
            entry_type
                .chars()
                .next()
                .map(|c| c.to_uppercase().to_string() + &entry_type[1..])
                .unwrap_or_else(|| "Custom".into())
        };
        let mut field = vauchi_core::contact_card::ContactField::new(
            field_type,
            &label,
            value,
            self.vauchi.clock().unix_seconds(),
        );
        if !note.is_empty() {
            field = field.with_note(note.to_string());
        }
        if let Some(network_id) = entry_type.strip_prefix("social:") {
            field = field.with_network_id(network_id);
        }
        let field_id = field.id().to_string();
        let group_list: Vec<String> = groups
            .into_iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        let result = self.vauchi.add_own_field(field);
        if let Some(refused) = self.card_too_large("field_value", &result) {
            return refused;
        }
        // A grant can fail on its own (e.g. the group was deleted while this
        // form was open). The field is still saved, so count the shortfall
        // instead of aborting, and report it below — a silently ungranted
        // field reads to the user as shared when nobody can see it.
        let mut ungranted_groups = 0_usize;
        if result.is_ok() {
            for group_id in &group_list {
                if self
                    .vauchi
                    .set_group_field_visibility(group_id, &field_id, true)
                    .is_err()
                {
                    ungranted_groups += 1;
                }
            }
        }
        // During onboarding, also buffer the field in the cached
        // OnboardingEngine so build_contact_info shows it.
        if result.is_ok()
            && let Some(parent) = self.nav_history.last()
            && matches!(parent, AppScreen::Onboarding)
            && let Some(engine) = self.engine_cache.get_mut(parent)
            && !engine.apply_update(crate::ui::EngineUpdate::Onboarding(
                crate::ui::OnboardingUpdate::PushField(crate::ui::onboarding::FieldSetup {
                    field_type: entry_type.to_string(),
                    label: label.clone(),
                    value: value.to_string(),
                    visible_to_groups: group_list,
                    shown: true,
                }),
            ))
        {
            tracing::warn!("onboarding PushField not consumed by cached engine");
        }
        if result.is_ok() && ungranted_groups > 0 {
            self.invalidate_parent_screen_cache();
            return ActionResult::ShowAlert {
                title: self.t("my_info.add_field.groups_not_shared_title"),
                message: crate::i18n::get_string_with_args(
                    self.render_context.resolved_locale(),
                    "my_info.add_field.groups_not_shared_message",
                    &[("count", &ungranted_groups.to_string())],
                ),
            };
        }
        self.form_saved(result)
    }

    /// `FormDialogType::CreateGroup` — create a new group.
    fn form_create_group(&mut self, input: Option<String>) -> ActionResult {
        let name = input.unwrap_or_default();
        if let Some(invalid) = self.group_name_invalid(&name) {
            return invalid;
        }
        let max = vauchi_core::contact::MAX_LABELS;
        if self
            .vauchi
            .list_groups()
            .is_ok_and(|groups| groups.len() >= max)
        {
            return ActionResult::ShowAlert {
                title: self.t("error.title"),
                message: crate::i18n::get_string_with_args(
                    self.render_context.resolved_locale(),
                    "groups.error_limit_reached",
                    &[("max", &max.to_string())],
                ),
            };
        }
        let result = self.vauchi.create_group(name.trim()).map(|_| ());
        if let Some(taken) = self.group_name_taken(name.trim(), &result) {
            return taken;
        }
        if result.is_ok() {
            self.evict_group_snapshots();
        }
        self.form_saved(result)
    }

    /// `FormDialogType::NamePlace` — name every exchange location in a spot.
    /// The first call creates the place; the rest find it by name.
    fn form_name_place(&mut self, contact_ids: &[String], name: &str) -> ActionResult {
        let name = name.trim();
        if name.is_empty() {
            return ActionResult::ValidationError {
                component_id: "place_name".into(),
                message: self.t("validation.field_empty"),
            };
        }
        let result = contact_ids
            .iter()
            .try_for_each(|id| self.vauchi.name_exchange_place(id, name).map(|_| ()));
        if let Err(e) = &result
            && e.owner_text_too_long().is_some()
        {
            return self.annotation_refused("place_name", e);
        }
        self.form_saved(result)
    }

    /// `FormDialogType::RenameGroup` — rename an existing group.
    fn form_rename_group(&mut self, group_id: &str, input: Option<String>) -> ActionResult {
        let name = input.unwrap_or_default();
        if let Some(invalid) = self.group_name_invalid(&name) {
            return invalid;
        }
        let result = self.vauchi.rename_group(group_id, name.trim());
        if let Some(taken) = self.group_name_taken(name.trim(), &result) {
            return taken;
        }
        if result.is_ok() {
            self.evict_group_snapshots();
        }
        self.form_saved(result)
    }
}

/// The relay editor's anchor input, parsed where it enters (DC-01): 64 hex
/// characters, or empty for Vauchi's relay only (#288, decision 0.9). A
/// refusal is the locale key of the inline message on the anchor input.
fn relay_anchor_input(url: &str, anchor: &str) -> Result<Option<[u8; 32]>, &'static str> {
    let anchor = anchor.trim();
    if anchor.is_empty() {
        return if vauchi_core::api::RelayConfig::requires_ohttp_anchor(url.trim()) {
            Err("validation.relay_anchor_required")
        } else {
            Ok(None)
        };
    }
    let mut bytes = [0u8; 32];
    hex::decode_to_slice(anchor, &mut bytes).map_err(|_| "validation.relay_anchor_format")?;
    Ok(Some(bytes))
}
