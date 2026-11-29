// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Onboarding workflow engine — a pure state machine for the 6-step
//! onboarding flow (2 pre-gate + 4 main).  No Storage or Vauchi
//! dependency; the caller persists results when [`ActionResult::Complete`]
//! is returned.
//! Copy resolves through `i18n::get_string` in the locale set via
//! [`OnboardingEngine::with_locale`] (M3 S4a of
//! `2026-07-03-core-screens-bypass-i18n`); keys are the live-copy flat
//! `onboarding.*` family + shared `action.*` / `field_type.*`.

mod pre_gate;

use crate::i18n::{Locale, get_string};
use crate::ui::*;
use vauchi_core::contact::labels::SUGGESTED_LABELS;
use vauchi_core::contact_card::{FieldType, validate_value};
use vauchi_core::onboarding::OnboardingStep as Step;
use vauchi_core::{Command, FilePickPurpose};

/// Body lists mirroring the overflow choices of the two onboarding steps
/// that used to render empty (`2026-08-07-onboarding-steps-render-empty-
/// bodies`). Their item ids are the same action ids the context bar
/// dispatches, so `handle_action` folds a row tap into that one path.
const CONTACT_INFO_CHOICES: &str = "contact_info_choices";
const WHAT_NEXT_CHOICES: &str = "what_next_choices";

/// Welcome-screen rows for bringing an existing identity along. They
/// used to be secondary contextual actions, which the context bar folds
/// into its "Actions" launcher, so the surface's initial batch showed no
/// way in (ADR-066: shells render only what Core batches).
const HAVE_IDENTITY_CHOICES: &str = "have_identity_choices";
const HAVE_IDENTITY_SECTION: &str = "have_identity";

/// The prepared-surface projection dispatches a sectioned list's rows as
/// `{list}.{section}` while the screen walker dispatches them as `{list}`,
/// so a welcome row is recognised under both spellings.
fn is_choice_list(component_id: &str) -> bool {
    component_id == CONTACT_INFO_CHOICES
        || component_id == WHAT_NEXT_CHOICES
        || component_id
            .strip_prefix(HAVE_IDENTITY_CHOICES)
            .and_then(|rest| rest.strip_prefix('.').or(Some("")))
            .is_some_and(|section| section.is_empty() || section == HAVE_IDENTITY_SECTION)
}

fn choices_as_list<'a>(id: &str, choices: impl Iterator<Item = &'a ScreenAction>) -> Component {
    Component::ActionList {
        id: id.into(),
        items: choices
            .map(|choice| ActionListItem {
                id: choice.id.clone(),
                label: choice.label.clone(),
                icon: None,
                detail: None,
                a11y: choice.a11y.clone(),
                info_key: None,
            })
            .collect(),
    }
}

/// The name a group is shown and created under. A suggestion's
/// canonical English name stays its id; the user reads, and keeps, the
/// translation (vauchi/private#721).
pub fn group_display_name(locale: Locale, name: &str) -> String {
    if SUGGESTED_LABELS.contains(&name) {
        get_string(locale, &format!("labels.{}", name.to_lowercase()))
    } else {
        name.to_string()
    }
}

// ── Public data types ───────────────────────────────────────────────

/// Data collected during onboarding.
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct OnboardingData {
    pub display_name: String,
    pub selected_groups: Vec<GroupSetup>,
    pub fields: Vec<FieldSetup>,
}

/// A group the user can toggle during onboarding.
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct GroupSetup {
    pub name: String,
    pub selected: bool,
    pub name_override: Option<String>,
}

/// A contact field configured during onboarding.
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct FieldSetup {
    pub field_type: String,
    pub label: String,
    pub value: String,
    pub visible_to_groups: Vec<String>,
    pub shown: bool,
}

// ── OnboardingEngine ────────────────────────────────────────────────

/// Pure state-machine driving the 6-step onboarding flow.
#[derive(Clone, Debug)]
pub struct OnboardingEngine {
    step: Step,
    data: OnboardingData,
    custom_group_input: String,
    /// Focus left the custom-group field with text still uncommitted, so
    /// the commit is offered on the context bar instead of staying
    /// collapsed in its overflow
    /// (`2026-08-13-custom-group-add-is-hidden-in-the-overflow`).
    custom_group_awaiting_add: bool,
    phone_input_visible: bool,
    email_input_visible: bool,
    phone_value: String,
    email_value: String,
    /// When true, info icon keys are set on components that have help content.
    show_help_icons: bool,
    /// Bytes of the encrypted backup file picked via
    /// `Command::FilePickFromUser` while restoring an identity.
    /// Set by `set_pending_backup_bytes` from the AppEngine
    /// `handle_file_picked` Onboarding arm; consumed by the routing
    /// layer's completion path when the user submits the password.
    pending_backup_bytes: Option<Vec<u8>>,
    /// Password the user typed on the BackupPasswordEntry screen.
    /// Used in concert with `pending_backup_bytes` at submit time.
    pending_backup_password: String,
    /// Without a camera the invitation of the device to join cannot be
    /// scanned, so its screen takes it pasted (vauchi/private#1233).
    has_camera: bool,
    pasted_invitation: String,
    locale: Locale,
}

impl Default for OnboardingEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl OnboardingEngine {
    /// Creates a new engine starting at the IdentityCheck screen.
    ///
    /// Help icons are disabled by default. Use [`with_help_icons`](Self::with_help_icons)
    /// to enable them.
    pub fn new() -> Self {
        let groups = SUGGESTED_LABELS
            .iter()
            .map(|&name| GroupSetup {
                name: name.to_string(),
                selected: false,
                name_override: None,
            })
            .collect();

        Self {
            step: Step::IdentityCheck,
            data: OnboardingData {
                display_name: String::new(),
                selected_groups: groups,
                fields: Vec::new(),
            },
            custom_group_input: String::new(),
            custom_group_awaiting_add: false,
            phone_input_visible: false,
            email_input_visible: false,
            phone_value: String::new(),
            email_value: String::new(),
            show_help_icons: false,
            pending_backup_bytes: None,
            pending_backup_password: String::new(),
            has_camera: true,
            pasted_invitation: String::new(),
            locale: Locale::ENGLISH,
        }
    }

    /// Whether the device can scan a code (defaults to yes).
    pub fn with_camera(mut self, has_camera: bool) -> Self {
        self.has_camera = has_camera;
        self
    }

    /// Sets the render locale (defaults to English). Threaded from the
    /// frontend-pushed RenderContext at the AppEngine factory.
    pub fn with_locale(mut self, locale: Locale) -> Self {
        self.locale = locale;
        self
    }

    fn t(&self, key: &str) -> String {
        get_string(self.locale, key)
    }

    /// Stores the picked backup bytes and transitions the wizard to
    /// the password-entry step. Called by `AppEngine::handle_file_picked`
    /// (Onboarding arm) when the user picks a file via the
    /// `Command::FilePickFromUser{purpose:ImportBackup}` flow.
    pub fn set_pending_backup_bytes(&mut self, bytes: Vec<u8>) {
        self.pending_backup_bytes = Some(bytes);
        self.pending_backup_password.clear();
        self.step = Step::BackupPasswordEntry;
    }

    /// Returns `Some(bytes, password)` when the user has submitted the
    /// password on `BackupPasswordEntry`. Both the bytes and the
    /// password are taken (cleared on the engine), so re-submitting
    /// without re-picking the file is impossible. Used by the AppEngine
    /// completion path to call `Vauchi::import_full_backup`.
    pub fn take_pending_backup(&mut self) -> Option<(Vec<u8>, String)> {
        let bytes = self.pending_backup_bytes.take()?;
        let password = std::mem::take(&mut self.pending_backup_password);
        Some((bytes, password))
    }

    /// Returns the current step. Used by the AppEngine completion path
    /// to detect a `BackupPasswordEntry` submit (the engine re-uses
    /// `ActionResult::Complete` for the submit signal — completion
    /// handler routes by step).
    pub fn current_step(&self) -> Step {
        self.step
    }

    /// Enable or disable help icons on onboarding components.
    ///
    /// When `true`, components that have associated help content will have
    /// `info_key` set so the frontend can render an info icon that opens a
    /// help overlay.
    pub fn with_help_icons(mut self, enabled: bool) -> Self {
        self.show_help_icons = enabled;
        self
    }

    /// Returns a reference to the collected onboarding data.
    pub fn data(&self) -> &OnboardingData {
        &self.data
    }

    // ── Screen builders ─────────────────────────────────────────────

    fn progress(&self, step: u8) -> Option<Progress> {
        Some(Progress {
            current_step: step,
            total_steps: 4,
            label: None,
        })
    }

    fn build_default_name(&self) -> ScreenModel {
        let name_filled = !self.data.display_name.trim().is_empty();
        ScreenModel {
            screen_id: "default_name".into(),
            title: self.t("onboarding.name_title"),
            subtitle: Some(self.t("onboarding.name_subtitle")),
            components: vec![
                Component::Text {
                    a11y: None,
                    id: "name_instruction".into(),
                    content: self.t("onboarding.name_instruction"),
                    style: TextStyle::Body,
                },
                Component::TextInput {
                    id: "display_name".into(),
                    label: self.t("onboarding.name_label"),
                    value: self.data.display_name.clone(),
                    placeholder: Some(self.t("onboarding.name_placeholder")),
                    max_length: Some(100),
                    validation_error: None,
                    input_type: InputType::Text,
                    a11y: Some(A11y {
                        label: Some(self.t("onboarding.name_a11y")),
                        hint: Some(self.t("onboarding.name_a11y_hint")),
                        role: None,
                    }),
                    info_key: None,
                },
            ],
            contextual_actions: vec![ScreenAction {
                id: "continue".into(),
                label: self.t("action.continue"),
                style: ActionStyle::Primary,
                enabled: name_filled,
                a11y: Some(A11y::labeled(self.t("action.continue"))),
            }],
            progress: self.progress(1),
            ..Default::default()
        }
    }

    fn build_groups_setup(&self) -> ScreenModel {
        let groups_info_key = if self.show_help_icons {
            Some("groups_purpose".into())
        } else {
            None
        };
        let items = self
            .data
            .selected_groups
            .iter()
            .map(|g| (g, group_display_name(self.locale, &g.name)))
            .map(|(g, label)| ToggleItem {
                id: g.name.clone(),
                selected: g.selected,
                subtitle: g.name_override.clone(),
                a11y: Some(A11y {
                    label: Some(format!(
                        "{}, {}",
                        label,
                        if g.selected {
                            self.t("onboarding.a11y_selected")
                        } else {
                            self.t("onboarding.a11y_not_selected")
                        }
                    )),
                    hint: Some(self.t("onboarding.a11y_toggle_hint")),
                    role: Some(AccessibilityRole::Toggle),
                }),
                info_key: groups_info_key.clone(),
                label,
            })
            .collect();

        ScreenModel {
            screen_id: "groups_setup".into(),
            title: self.t("onboarding.groups_title"),
            subtitle: Some(self.t("onboarding.groups_subtitle")),
            components: vec![
                Component::Text {
                    a11y: None,
                    id: "groups_recommendation".into(),
                    content: self.t("onboarding.groups_recommendation"),
                    style: TextStyle::Body,
                },
                Component::ToggleList {
                    id: "groups".into(),
                    label: self.t("onboarding.groups_suggested"),
                    items,
                    a11y: Some(A11y {
                        label: Some(self.t("onboarding.groups_suggested_a11y")),
                        hint: Some(self.t("onboarding.groups_suggested_a11y_hint")),
                        role: None,
                    }),
                },
                Component::TextInput {
                    id: "custom_group".into(),
                    label: self.t("onboarding.groups_custom_label"),
                    value: self.custom_group_input.clone(),
                    placeholder: Some(self.t("onboarding.groups_custom_placeholder")),
                    max_length: Some(50),
                    validation_error: None,
                    input_type: InputType::Text,
                    a11y: Some(A11y {
                        label: Some(self.t("onboarding.groups_custom_a11y")),
                        hint: Some(self.t("onboarding.groups_custom_a11y_hint")),
                        role: None,
                    }),
                    info_key: None,
                },
            ],
            contextual_actions: vec![
                // Commit the pending `custom_group` TextInput on the
                // current screen, keeping the user on groups_setup so
                // they can see the entry appear and optionally add
                // another. Wired to the existing `submit_custom_group`
                // handler at `handle_groups_setup`. Resolves
                // `_private/docs/problems/2026-04-20-onboarding-custom-group-add-invisible`.
                ScreenAction {
                    id: "submit_custom_group".into(),
                    label: self.t("onboarding.groups_add"),
                    // Primary only while a typed name is waiting to be
                    // committed: the context bar keeps the primary on the
                    // bar and collapses the rest, so this is what makes
                    // Add visible at the moment it is wanted.
                    style: if self.custom_group_awaiting_add {
                        ActionStyle::Primary
                    } else {
                        ActionStyle::Secondary
                    },
                    enabled: !self.custom_group_input.trim().is_empty(),
                    a11y: Some(A11y::labeled(self.t("onboarding.groups_add"))),
                },
                ScreenAction {
                    id: "continue".into(),
                    label: self.t("action.continue"),
                    style: if self.custom_group_awaiting_add {
                        ActionStyle::Secondary
                    } else {
                        ActionStyle::Primary
                    },
                    enabled: true,
                    a11y: Some(A11y::labeled(self.t("action.continue"))),
                },
                ScreenAction {
                    id: "skip".into(),
                    label: self.t("onboarding.skip"),
                    style: ActionStyle::Secondary,
                    enabled: true,
                    a11y: Some(A11y::labeled(self.t("onboarding.skip"))),
                },
            ],
            progress: self.progress(2),
            ..Default::default()
        }
    }

    fn build_contact_info(&self) -> ScreenModel {
        let contact_info_key = if self.show_help_icons {
            Some("contact_info_optional".into())
        } else {
            None
        };
        let mut components: Vec<Component> = Vec::new();

        if self.phone_input_visible {
            components.push(Component::TextInput {
                id: "phone_input".into(),
                label: self.t("onboarding.phone_placeholder"),
                value: self.phone_value.clone(),
                placeholder: Some("+1 555 123 4567".into()),
                max_length: Some(30),
                validation_error: None,
                input_type: InputType::Phone,
                a11y: Some(A11y {
                    label: Some(self.t("onboarding.phone_a11y")),
                    hint: Some(self.t("onboarding.phone_a11y_hint")),
                    role: None,
                }),
                info_key: contact_info_key.clone(),
            });
        }

        if self.email_input_visible {
            components.push(Component::TextInput {
                id: "email_input".into(),
                label: self.t("onboarding.email_placeholder"),
                value: self.email_value.clone(),
                placeholder: Some(self.t("onboarding.email_example")),
                max_length: Some(254),
                validation_error: None,
                input_type: InputType::Email,
                a11y: Some(A11y {
                    label: Some(self.t("onboarding.email_a11y")),
                    hint: Some(self.t("onboarding.email_a11y_hint")),
                    role: None,
                }),
                info_key: contact_info_key,
            });
        }

        for field in &self.data.fields {
            components.push(Component::Text {
                a11y: None,
                id: format!("social_{}", field.label.to_lowercase()),
                content: format!("{}: {}", field.label, field.value),
                style: TextStyle::Body,
            });
        }

        let mut choices = Vec::new();
        if !self.phone_input_visible {
            choices.push(self.secondary_action("show_phone", "onboarding.add_phone"));
        }
        if !self.email_input_visible {
            choices.push(self.secondary_action("show_email", "onboarding.add_email"));
        }
        choices.push(self.secondary_action("add_social", "onboarding.add_social"));
        let skip = self.secondary_action("skip", "onboarding.skip");
        let list = choices_as_list(
            CONTACT_INFO_CHOICES,
            choices.iter().chain(std::iter::once(&skip)),
        );
        components.push(list);

        let mut actions = choices;
        actions.push(ScreenAction {
            id: "continue".into(),
            label: self.t("action.continue"),
            style: ActionStyle::Primary,
            enabled: true,
            a11y: Some(A11y::labeled(self.t("action.continue"))),
        });
        actions.push(skip);

        ScreenModel {
            screen_id: "contact_info".into(),
            title: self.t("onboarding.info_title"),
            subtitle: Some(self.t("onboarding.info_subtitle")),
            components,
            contextual_actions: actions,
            progress: self.progress(3),
            ..Default::default()
        }
    }

    fn build_what_next(&self) -> ScreenModel {
        let choices = [
            self.secondary_action("exchange", "onboarding.exchange_cards"),
            self.secondary_action("import_contacts", "onboarding.import_existing"),
        ];
        let list = choices_as_list(WHAT_NEXT_CHOICES, choices.iter());
        // The final onboarding step's job is to land the user
        // in the app — "Start using the app" is the natural
        // exit, so it owns the primary affordance. Exchange
        // and Import remain as optional shortcuts for users
        // who know exactly what they want to do first.
        //
        // "Read about security" and "Read about backup" were
        // peers here until 2026-05-21; they came off this
        // screen because the docs reading list belonged in
        // Help, not on the onboarding finish line — the
        // 5-button flat menu hid which option actually
        // ended onboarding. See
        // _private/docs/problems/2026-05-21-mobile-onboarding-
        // final-step-and-skip-fold G2/G3.
        let mut actions = vec![ScreenAction {
            id: "start_app".into(),
            label: self.t("onboarding.start_app"),
            style: ActionStyle::Primary,
            enabled: true,
            a11y: Some(A11y::labeled(self.t("onboarding.start_app"))),
        }];
        actions.extend(choices);

        ScreenModel {
            screen_id: "what_next".into(),
            title: self.t("onboarding.done_title"),
            subtitle: Some(self.t("onboarding.done_subtitle")),
            components: vec![list],
            contextual_actions: actions,
            progress: self.progress(4),
            ..Default::default()
        }
    }

    fn secondary_action(&self, id: &str, label_key: &str) -> ScreenAction {
        let label = self.t(label_key);
        ScreenAction {
            id: id.into(),
            a11y: Some(A11y::labeled(label.clone())),
            label,
            style: ActionStyle::Secondary,
            enabled: true,
        }
    }

    // ── Action handlers ─────────────────────────────────────────────

    fn navigate_to(&mut self, step: Step) -> ActionResult {
        self.step = step;
        ActionResult::NavigateTo(self.current_screen())
    }

    fn handle_default_name(&mut self, action: &UserAction) -> ActionResult {
        match action {
            UserAction::TextChanged {
                component_id,
                value,
            } if component_id == "display_name" => {
                self.data.display_name = value.clone();
                ActionResult::UpdateScreen(self.current_screen())
            }
            UserAction::ActionPressed { action_id }
                if action_id == "continue" || action_id == "submit_display_name" =>
            {
                self.continue_from_the_name()
            }
            // The keyboard's Done key; on a phone Continue can sit under the
            // keyboard (vauchi/private#1362).
            UserAction::TextSubmitted { component_id } if component_id == "display_name" => {
                self.continue_from_the_name()
            }
            _ => ActionResult::UpdateScreen(self.current_screen()),
        }
    }

    fn continue_from_the_name(&mut self) -> ActionResult {
        if self.data.display_name.trim().is_empty() {
            ActionResult::ValidationError {
                component_id: "display_name".into(),
                message: self.t("onboarding.error_name_required"),
            }
        } else {
            self.navigate_to(Step::GroupsSetup)
        }
    }

    fn handle_groups_setup(&mut self, action: &UserAction) -> ActionResult {
        match action {
            UserAction::ItemToggled {
                component_id,
                item_id,
            } if component_id == "groups" => {
                if let Some(group) = self
                    .data
                    .selected_groups
                    .iter_mut()
                    .find(|g| g.name == *item_id)
                {
                    group.selected = !group.selected;
                }
                ActionResult::UpdateScreen(self.current_screen())
            }
            UserAction::TextChanged {
                component_id,
                value,
            } if component_id == "custom_group" => {
                self.custom_group_input = value.clone();
                // Typing again means Return is back on the table, so the
                // bar returns to Continue until focus leaves once more.
                self.custom_group_awaiting_add = false;
                ActionResult::UpdateScreen(self.current_screen())
            }
            UserAction::TextChanged {
                component_id,
                value,
            } if component_id.starts_with("group_name_override_") => {
                let Some(id) = component_id.strip_prefix("group_name_override_") else {
                    return ActionResult::UpdateScreen(self.current_screen());
                };
                if let Some(group) = self.data.selected_groups.iter_mut().find(|g| g.name == id) {
                    group.name_override = if value.trim().is_empty() {
                        None
                    } else {
                        Some(value.clone())
                    };
                }
                ActionResult::UpdateScreen(self.current_screen())
            }
            UserAction::ActionPressed { action_id } if action_id == "submit_custom_group" => {
                self.commit_pending_custom_group();
                ActionResult::UpdateScreen(self.current_screen())
            }
            // Return in the field is a commit: the user said "done" with
            // the platform's own affordance, so no button is needed.
            UserAction::TextSubmitted { component_id } if component_id == "custom_group" => {
                self.commit_pending_custom_group();
                ActionResult::UpdateScreen(self.current_screen())
            }
            // Focus left with text still uncommitted. Committing for the
            // user would be a silent write; instead the bar offers the
            // commit, where it can actually be seen.
            UserAction::TextFocusEnded { component_id } if component_id == "custom_group" => {
                self.custom_group_awaiting_add = !self.custom_group_input.trim().is_empty();
                ActionResult::UpdateScreen(self.current_screen())
            }
            UserAction::ActionPressed { action_id }
                if action_id == "continue" || action_id == "skip" =>
            {
                // Advancing with text still in the field commits it too,
                // so a name the user typed is never silently discarded.
                self.commit_pending_custom_group();
                self.navigate_to(Step::ContactInfo)
            }
            _ => ActionResult::UpdateScreen(self.current_screen()),
        }
    }

    /// Commit whatever is pending in the custom-group field: add it as a
    /// selected group, clear the field so the next one can be typed, and
    /// drop the context bar back to Continue.
    ///
    /// Shared by the Add action, Return in the field, and Continue/Skip,
    /// so the three ways to commit cannot drift apart. Duplicates are
    /// ignored case-insensitively rather than rejected — re-typing an
    /// existing group is a no-op, not an error worth interrupting for.
    fn commit_pending_custom_group(&mut self) {
        let name = self.custom_group_input.trim().to_string();
        if !name.is_empty()
            && !self.data.selected_groups.iter().any(|g| {
                g.name.eq_ignore_ascii_case(&name)
                    || group_display_name(self.locale, &g.name).to_lowercase()
                        == name.to_lowercase()
            })
        {
            self.data.selected_groups.push(GroupSetup {
                name,
                selected: true,
                name_override: None,
            });
        }
        self.custom_group_input.clear();
        self.custom_group_awaiting_add = false;
    }

    fn handle_contact_info(&mut self, action: &UserAction) -> ActionResult {
        match action {
            UserAction::ActionPressed { action_id } if action_id == "show_phone" => {
                self.phone_input_visible = true;
                ActionResult::UpdateScreen(self.current_screen())
            }
            UserAction::ActionPressed { action_id } if action_id == "show_email" => {
                self.email_input_visible = true;
                ActionResult::UpdateScreen(self.current_screen())
            }
            UserAction::TextChanged {
                component_id,
                value,
            } if component_id == "phone_input" => {
                self.phone_value = value.clone();
                ActionResult::UpdateScreen(self.current_screen())
            }
            UserAction::TextChanged {
                component_id,
                value,
            } if component_id == "email_input" => {
                self.email_value = value.clone();
                ActionResult::UpdateScreen(self.current_screen())
            }
            UserAction::ActionPressed { action_id } if action_id == "continue" => {
                if let Some(error) = self.quick_add_validation_error() {
                    return error;
                }
                self.sync_quick_add_fields();
                self.navigate_to(Step::WhatNext)
            }
            UserAction::ActionPressed { action_id } if action_id == "skip" => {
                self.navigate_to(Step::WhatNext)
            }
            _ => ActionResult::UpdateScreen(self.current_screen()),
        }
    }

    /// First validation error among the visible quick-add inputs, phone
    /// before email.
    ///
    /// Invalid values must block the step here: `complete_onboarding`
    /// persists `data.fields` best-effort, so an invalid value collected
    /// now would be dropped silently at completion (exploratory
    /// verification 2026-08-07, TUI-3). Gated on the input being visible
    /// because the shell boundary is untrusted (DC-02): a value reported
    /// for a hidden input has no component to anchor the error on, so it
    /// is ignored rather than validated or collected.
    fn quick_add_validation_error(&self) -> Option<ActionResult> {
        if self.phone_input_visible {
            let phone = self.phone_value.trim();
            if !phone.is_empty() && validate_value(&FieldType::Phone, phone).is_err() {
                return Some(ActionResult::ValidationError {
                    component_id: "phone_input".into(),
                    message: self.t("validation.invalid_phone"),
                });
            }
        }
        if self.email_input_visible {
            let email = self.email_value.trim();
            if !email.is_empty() && validate_value(&FieldType::Email, email).is_err() {
                return Some(ActionResult::ValidationError {
                    component_id: "email_input".into(),
                    message: self.t("validation.invalid_email"),
                });
            }
        }
        None
    }

    /// Sync non-empty phone/email values to OnboardingData.fields.
    /// Hidden inputs are ignored per the visibility gate documented on
    /// `quick_add_validation_error`.
    fn sync_quick_add_fields(&mut self) {
        if self.phone_input_visible && !self.phone_value.trim().is_empty() {
            self.data.fields.push(FieldSetup {
                field_type: "phone".into(),
                label: self.t("field_type.phone"),
                value: self.phone_value.trim().to_string(),
                visible_to_groups: Vec::new(),
                shown: true,
            });
        }
        if self.email_input_visible && !self.email_value.trim().is_empty() {
            self.data.fields.push(FieldSetup {
                field_type: "email".into(),
                label: self.t("field_type.email"),
                value: self.email_value.trim().to_string(),
                visible_to_groups: Vec::new(),
                shown: true,
            });
        }
    }

    fn handle_what_next(&mut self, action: &UserAction) -> ActionResult {
        match action {
            UserAction::ActionPressed { action_id } => {
                let destination = match action_id.as_str() {
                    "exchange" => PostOnboardingDestination::Exchange,
                    "import_contacts" => PostOnboardingDestination::ImportContacts,
                    "start_app" => PostOnboardingDestination::MainScreen,
                    _ => return ActionResult::UpdateScreen(self.current_screen()),
                };
                // Signal onboarding completion with the chosen destination.
                // AppEngine routes this to identity creation + navigation so
                // frontends no longer enumerate onboarding screen ids to
                // detect completion (`2026-07-06-mobile-domain-shell-violations`
                // I7/A13).
                ActionResult::OnboardingComplete { destination }
            }
            _ => ActionResult::UpdateScreen(self.current_screen()),
        }
    }
}

impl OnboardingEngine {
    /// Add a field from external source (e.g., FormDialog save during onboarding).
    pub fn push_field(&mut self, field: FieldSetup) {
        self.data.fields.push(field);
    }

    /// Access onboarding data (groups, fields, name) for persistence at completion.
    pub fn onboarding_data(&self) -> &OnboardingData {
        &self.data
    }
}

impl WorkflowEngine for OnboardingEngine {
    fn engine_output(&self) -> Option<EngineOutput> {
        Some(EngineOutput::Onboarding(Box::new(
            crate::ui::OnboardingSnapshot {
                data: self.data.clone(),
                step: self.step,
                pending_backup: self.pending_backup_bytes.as_ref().map(|bytes| {
                    crate::ui::PendingBackup {
                        bytes: bytes.clone(),
                        password: self.pending_backup_password.clone(),
                    }
                }),
            },
        )))
    }

    fn apply_update(&mut self, update: crate::ui::EngineUpdate) -> bool {
        use crate::ui::OnboardingUpdate as U;
        let update = match update {
            crate::ui::EngineUpdate::Onboarding(update) => update,
            crate::ui::EngineUpdate::DeviceCapabilities(capabilities) => {
                self.has_camera = capabilities.has_camera;
                return true;
            }
            crate::ui::EngineUpdate::Locale(locale) => {
                self.locale = locale;
                return true;
            }
            _ => return false,
        };
        match update {
            U::PendingBackupBytes(bytes) => self.set_pending_backup_bytes(bytes),
            U::ClearPendingBackup => {
                let _ = self.take_pending_backup();
            }
            U::ResetToIdentityCheck => {
                // Re-emitting "back" from BackupPasswordEntry clears
                // pending bytes + password and routes to IdentityCheck.
                #[allow(clippy::let_underscore_must_use)]
                let _ = self.handle_action(UserAction::ActionPressed {
                    action_id: "back".into(),
                });
            }
            U::PushField(field) => self.push_field(field),
        }
        true
    }

    fn current_screen(&self) -> ScreenModel {
        match self.step {
            Step::IdentityCheck => self.build_identity_check(),
            Step::DeviceLinkInstructions => self.build_device_link_instructions(),
            Step::BackupPasswordEntry => self.build_backup_password_entry(),
            Step::DefaultName => self.build_default_name(),
            Step::GroupsSetup => self.build_groups_setup(),
            Step::ContactInfo => self.build_contact_info(),
            Step::WhatNext => self.build_what_next(),
            _ => self.build_identity_check(),
        }
    }

    fn handle_action(&mut self, action: UserAction) -> ActionResult {
        let action = match action {
            UserAction::ListItemSelected {
                component_id,
                item_id,
            } if is_choice_list(&component_id) => UserAction::ActionPressed { action_id: item_id },
            other => other,
        };
        match self.step {
            Step::IdentityCheck => self.handle_identity_check(&action),
            Step::DeviceLinkInstructions => self.handle_device_link_instructions(&action),
            Step::BackupPasswordEntry => self.handle_backup_password_entry(&action),
            Step::DefaultName => self.handle_default_name(&action),
            Step::GroupsSetup => self.handle_groups_setup(&action),
            Step::ContactInfo => self.handle_contact_info(&action),
            Step::WhatNext => self.handle_what_next(&action),
            _ => ActionResult::UpdateScreen(self.current_screen()),
        }
    }
}
