// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! ContactDetail toggle intercepts: proposal-trust, recovery-trust, and
//! hide/unhide, each persisted to storage before the engine flips its
//! optimistic in-memory state. Split out of `intercept.rs` (cohesion).
//! `impl AppEngine` methods, dispatched from `dispatch.rs`.

use super::super::AppEngine;
use crate::ui::action::{ActionResult, UserAction};
use crate::ui::contact_detail_guardian_group::{
    GROUP_ROW_PREFIX, GUARDIAN_GROUP_LIST, NEW_GROUP_ROW,
};

/// The group a picked row stands for: `Some(Some(n))` for group `n`,
/// `Some(None)` for a new group, `None` for a row the picker never made.
fn picked_group(row_id: &str) -> Option<Option<u8>> {
    if row_id == NEW_GROUP_ROW {
        return Some(None);
    }
    row_id
        .strip_prefix(GROUP_ROW_PREFIX)?
        .parse()
        .ok()
        .map(Some)
}

/// The refusal of a designation the screen does not offer
/// (vauchi/private#1509). Its message is never shown, so it is empty:
/// `ScreenModel::with_validation_error` marks only a text input, a PIN
/// input or an editable text, and the toggle and the group list are none.
/// English text here would count against the `audit-ui-literals` ratchet
/// (vauchi/private#1549).
fn designation_refused(component_id: &str) -> ActionResult {
    ActionResult::ValidationError {
        component_id: component_id.to_string(),
        message: String::new(),
    }
}

impl AppEngine {
    /// Intercept proposal_trusted toggle on ContactDetail and persist to storage.
    ///
    /// When the user toggles the "proposal_trusted" item in the "trust_permissions"
    /// SettingsGroup, we load the contact, flip the flag, save it, then let the
    /// engine update its own local state.
    pub(in crate::ui::app_engine) fn intercept_proposal_trust_toggle(
        &mut self,
        contact_id: &str,
        action: &UserAction,
    ) -> Option<ActionResult> {
        let UserAction::SettingsToggled {
            component_id,
            item_id,
        } = action
        else {
            return None;
        };
        if component_id != "trust_permissions" || item_id != "proposal_trusted" {
            return None;
        }

        // Load the contact, flip the flag, save it back.
        // best-effort: the engine's optimistic flip below will revert
        // on the next ContactDetail engine read if storage didn't change.
        if let Ok(Some(mut contact)) = self.vauchi.get_contact(contact_id) {
            #[allow(clippy::let_underscore_must_use)]
            let _ = contact.set_proposal_trusted(!contact.is_proposal_trusted());
            if let Err(e) = self.vauchi.update_contact(&contact) {
                // Drop the error explicitly — same best-effort rationale.
                #[allow(clippy::let_underscore_must_use)]
                let _ = e;
            }
        }

        // Let the engine update its in-memory state and return the new screen.
        self.engine
            .apply_update(crate::ui::EngineUpdate::ContactDetail(
                crate::ui::ContactDetailUpdate::ToggleProposalTrusted,
            ))
            .then(|| ActionResult::UpdateScreen(self.engine.current_screen()))
    }

    /// Intercept save_to_address_book toggle on ContactDetail, persist to
    /// storage, and queue the matching OS address book Command (private#1659).
    pub(in crate::ui::app_engine) fn intercept_save_to_address_book_toggle(
        &mut self,
        contact_id: &str,
        action: &UserAction,
    ) -> Option<ActionResult> {
        let UserAction::SettingsToggled {
            component_id,
            item_id,
        } = action
        else {
            return None;
        };
        if component_id != "trust_permissions" || item_id != "save_to_address_book" {
            return None;
        }
        if self.vauchi.auth_mode() == vauchi_core::api::AuthMode::Duress {
            return Some(ActionResult::UpdateScreen(self.engine.current_screen()));
        }

        let mut contact = match self.vauchi.get_contact(contact_id) {
            Ok(Some(c)) => c,
            Ok(None) => return Some(ActionResult::UpdateScreen(self.engine.current_screen())),
            Err(e) => {
                return Some(ActionResult::ShowAlert {
                    title: self.t("error.title"),
                    message: e.to_string(),
                });
            }
        };
        if !contact.is_save_to_address_book() && contact.is_blocked() {
            return Some(ActionResult::UpdateScreen(self.engine.current_screen()));
        }
        contact.set_save_to_address_book(!contact.is_save_to_address_book());
        if let Err(e) = self.vauchi.update_contact(&contact) {
            return Some(ActionResult::ShowAlert {
                title: self.t("error.title"),
                message: e.to_string(),
            });
        }
        self.record_and_queue_address_book_command(&contact);

        self.engine
            .apply_update(crate::ui::EngineUpdate::ContactDetail(
                crate::ui::ContactDetailUpdate::ToggleSaveToAddressBook,
            ))
            .then(|| ActionResult::UpdateScreen(self.engine.current_screen()))
    }

    /// Intercept the recovery-trust SettingsToggled on ContactDetail and
    /// persist to storage. Mirror of `intercept_proposal_trust_toggle`,
    /// added 2026-04-28 for the Pair 3 (ContactDetail) Pure Humble UI
    /// retirement work.
    pub(in crate::ui::app_engine) fn intercept_recovery_trust_toggle(
        &mut self,
        contact_id: &str,
        action: &UserAction,
    ) -> Option<ActionResult> {
        let UserAction::SettingsToggled {
            component_id,
            item_id,
        } = action
        else {
            return None;
        };
        if component_id != "recovery_permissions" || item_id != "recovery_trusted" {
            return None;
        }
        if !self.offers_guardian_designation() {
            return Some(designation_refused(component_id));
        }

        if let Some(groups) = self.guardian_groups_to_ask(contact_id) {
            return self
                .engine
                .apply_update(crate::ui::EngineUpdate::ContactDetail(
                    crate::ui::ContactDetailUpdate::AskGuardianGroup(groups),
                ))
                .then(|| ActionResult::UpdateScreen(self.engine.current_screen()));
        }

        // A refused toggle (a tenth guardian, private#929) must not flip the
        // switch on screen only to revert on the next read: the person
        // reads why instead.
        if let Err(refused) = self.vauchi.toggle_recovery_trust(contact_id) {
            return Some(ActionResult::ValidationError {
                component_id: component_id.clone(),
                message: refused.to_string(),
            });
        }

        self.engine
            .apply_update(crate::ui::EngineUpdate::ContactDetail(
                crate::ui::ContactDetailUpdate::ToggleRecoveryTrusted,
            ))
            .then(|| ActionResult::UpdateScreen(self.engine.current_screen()))
    }

    /// The groups to ask about as recovery trust turns on for `contact_id`;
    /// `None` when it is turning off or no group exists yet, since the
    /// first guardian can only start one (vauchi/private#796, D17).
    fn guardian_groups_to_ask(&self, contact_id: &str) -> Option<Vec<crate::ui::GuardianGroupRow>> {
        let contact = self.vauchi.get_contact(contact_id).ok().flatten()?;
        if contact.is_recovery_trusted() {
            return None;
        }
        let groups = self.vauchi.guardian_groups().ok()?;
        if groups.is_empty() {
            return None;
        }
        let name_of = |id: &String| {
            self.vauchi
                .get_contact(id)
                .ok()
                .flatten()
                .map(|member| member.display_name().to_string())
        };
        Some(
            groups
                .into_iter()
                .map(|(group_id, members)| crate::ui::GuardianGroupRow {
                    group_id,
                    member_names: members.iter().filter_map(name_of).collect(),
                })
                .collect(),
        )
    }

    /// Intercept the group picked in the guardian group question: trust
    /// the contact in it, or say why not and keep the question open.
    pub(in crate::ui::app_engine) fn intercept_guardian_group_pick(
        &mut self,
        contact_id: &str,
        action: &UserAction,
    ) -> Option<ActionResult> {
        let UserAction::ListItemSelected {
            component_id,
            item_id,
        } = action
        else {
            return None;
        };
        if component_id != GUARDIAN_GROUP_LIST {
            return None;
        }
        if !self.offers_guardian_designation() {
            return Some(designation_refused(component_id));
        }
        let refused = |message: String| {
            Some(ActionResult::ValidationError {
                component_id: component_id.clone(),
                message,
            })
        };
        let Some(group) = picked_group(item_id) else {
            return refused(crate::i18n::get_string(
                self.render_context.resolved_locale(),
                "contact_detail.guardian_group_unknown",
            ));
        };
        if let Err(error) = self.vauchi.trust_for_recovery_in_group(contact_id, group) {
            return refused(error.to_string());
        }
        self.engine
            .apply_update(crate::ui::EngineUpdate::ContactDetail(
                crate::ui::ContactDetailUpdate::CloseGuardianGroup,
            ));
        self.engine
            .apply_update(crate::ui::EngineUpdate::ContactDetail(
                crate::ui::ContactDetailUpdate::ToggleRecoveryTrusted,
            ))
            .then(|| ActionResult::UpdateScreen(self.engine.current_screen()))
    }

    /// Intercept hide/unhide toggle on ContactDetail and persist to storage.
    pub(in crate::ui::app_engine) fn intercept_hide_toggle(
        &mut self,
        contact_id: &str,
        action: &UserAction,
    ) -> Option<ActionResult> {
        let UserAction::ActionPressed { action_id } = action else {
            return None;
        };
        if action_id != "toggle_hidden" {
            return None;
        }

        let is_hidden = match self.engine.engine_output() {
            Some(crate::ui::EngineOutput::ContactDetail { is_hidden, .. }) => is_hidden,
            other => {
                tracing::warn!(?other, "hide toggle without ContactDetail output");
                false
            }
        };

        // best-effort: screen rebuild below reflects actual storage
        // state; an optimistic flip that diverges is recovered on next read
        if is_hidden {
            #[allow(clippy::let_underscore_must_use)]
            let _ = self.vauchi.unhide_contact(contact_id);
        } else {
            #[allow(clippy::let_underscore_must_use)]
            let _ = self.vauchi.hide_contact(contact_id);
        }

        self.engine
            .apply_update(crate::ui::EngineUpdate::ContactDetail(
                crate::ui::ContactDetailUpdate::ToggleHidden,
            ))
            .then(|| ActionResult::UpdateScreen(self.engine.current_screen()))
    }

    /// Intercept `ignore_contact` / `unignore_contact` on ContactDetail
    /// (ADR-072) and persist before the engine flips its in-memory flag.
    pub(in crate::ui::app_engine) fn intercept_ignore_toggle(
        &mut self,
        contact_id: &str,
        action: &UserAction,
    ) -> Option<ActionResult> {
        let UserAction::ActionPressed { action_id } = action else {
            return None;
        };
        let persisted = match action_id.as_str() {
            "ignore_contact" => self.vauchi.ignore_contact(contact_id),
            "unignore_contact" => self.vauchi.unignore_contact(contact_id),
            _ => return None,
        };
        if let Err(error) = persisted {
            tracing::warn!(%error, action_id, "ignore toggle not persisted");
            return Some(ActionResult::UpdateScreen(self.engine.current_screen()));
        }

        self.engine
            .apply_update(crate::ui::EngineUpdate::ContactDetail(
                crate::ui::ContactDetailUpdate::ToggleIgnored,
            ))
            .then(|| ActionResult::UpdateScreen(self.engine.current_screen()))
    }
}

/// Build the hardware `Command` to mirror (or remove) `contact` in the
/// phone's system address book (`vauchi/private#1659`, Option B).
pub(in crate::ui::app_engine) fn address_book_command_for_contact(
    contact: &vauchi_core::Contact,
) -> vauchi_core::Command {
    use vauchi_core::contact_card::FieldType;
    if !contact.is_save_to_address_book()
        || contact.is_blocked()
        || contact.deleted_at().is_some()
        || contact.is_archived()
    {
        return vauchi_core::Command::RemoveAddressBookContact {
            contact_id: contact.id().to_owned(),
        };
    }
    let fields: Vec<vauchi_core::AddressBookField> = contact
        .card()
        .fields()
        .iter()
        .map(|f| vauchi_core::AddressBookField {
            field_type: match f.field_type() {
                FieldType::Phone => "phone",
                FieldType::Email => "email",
                FieldType::Website => "website",
                FieldType::Address => "address",
                FieldType::Social => "social",
                FieldType::Birthday => "birthday",
                FieldType::Custom | _ => "custom",
            }
            .to_owned(),
            label: f.label().to_owned(),
            value: f.value().to_owned(),
        })
        .collect();
    vauchi_core::Command::UpsertAddressBookContact {
        contact_id: contact.id().to_owned(),
        display_name: contact.display_name().to_owned(),
        fields,
    }
}

impl AppEngine {
    /// Emit and cache the address-book command for `contact`, dropping the
    /// cache entry when removing.
    pub(in crate::ui::app_engine) fn record_and_queue_address_book_command(
        &mut self,
        contact: &vauchi_core::Contact,
    ) {
        let cmd = address_book_command_for_contact(contact);
        if matches!(cmd, vauchi_core::Command::RemoveAddressBookContact { .. }) {
            self.address_book_synced.remove(contact.id());
        } else {
            self.address_book_synced
                .insert(contact.id().to_owned(), cmd.clone());
        }
        self.extend_pending_commands(vec![cmd]);
    }

    /// Clear any cached sync state for `contact_id` and queue
    /// `RemoveAddressBookContact`.
    pub(in crate::ui::app_engine) fn queue_remove_address_book_contact(
        &mut self,
        contact_id: &str,
    ) {
        self.address_book_synced.remove(contact_id);
        self.extend_pending_commands(vec![vauchi_core::Command::RemoveAddressBookContact {
            contact_id: contact_id.to_owned(),
        }]);
    }
}
