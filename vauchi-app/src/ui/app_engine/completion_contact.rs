// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Contact- and group-screen completion handlers for `AppEngine`.
//!
//! Split out of `completion.rs` to keep that dispatcher file under the
//! size limit. These are the `complete_<screen>` handlers for the
//! contact-detail / contact-edit / contact-merge / group screens; the
//! `routing::handle_completion` dispatcher delegates here the same way it
//! does for the handlers that remain in `completion.rs`.

use super::{AppEngine, AppScreen};
use crate::ui::action::ActionResult;

impl AppEngine {
    /// Contact-detail complete: hard-delete the imported contact, navigate back.
    pub(super) fn complete_contact_detail(&mut self, contact_id: &str) -> ActionResult {
        // InlineConfirm → hard delete the imported contact and navigate back.
        // best-effort: plain "back" also routes through this
        // completion handler (no pending-confirm flag yet), so a
        // "not found" / non-imported contact is expected and we
        // navigate-back regardless. Propagating would force every
        // plain back press to surface ShowAlert — the user-intent
        // gate belongs in the InlineConfirm engine, not here.
        let was_opted_in = self
            .vauchi
            .get_contact(contact_id)
            .ok()
            .flatten()
            .is_some_and(|c| c.is_save_to_address_book());
        if self.vauchi.hard_delete_imported_contact(contact_id).is_ok() && was_opted_in {
            self.queue_remove_address_book_contact(contact_id);
        }
        self.engine_cache.remove(&AppScreen::Contacts);
        let screen = self.navigate_back();
        ActionResult::NavigateTo(screen)
    }

    /// Contact-edit complete: persist what changed — the name as a local
    /// nickname (`set_contact_display_name`, which clears the nickname when
    /// the name matches their card) and the personal note, stored like the
    /// contact screen's note editor — then return to the contact detail.
    /// The values are read off the engine BEFORE `navigate_back` replaces it
    /// (same ordering constraint as `complete_exchange`). The note's limit is
    /// checked before the name is written, so a refused save stores nothing
    /// (vauchi/private#1514).
    pub(super) fn complete_contact_edit(&mut self, contact_id: &str) -> ActionResult {
        let (edited_name, edited_note) = match self.engine.engine_output() {
            Some(crate::ui::EngineOutput::ContactEdit {
                display_name,
                personal_note,
            }) => (display_name, personal_note),
            other => {
                tracing::warn!(?other, "contact-edit completion without ContactEdit output");
                (None, None)
            }
        };

        let note_kind = vauchi_core::limits::OwnerText::PersonalNote;
        if edited_note
            .as_deref()
            .is_some_and(|note| !note_kind.fits(note))
        {
            return self.contact_edit_refused(note_kind);
        }
        let saved = edited_name
            .map_or(Ok(()), |name| {
                self.vauchi.set_contact_display_name(contact_id, &name)
            })
            .and_then(|()| {
                edited_note.map_or(Ok(()), |note| {
                    self.vauchi.add_personal_note(contact_id, &note)
                })
            });
        if let Err(e) = saved {
            if let Some(kind) = e.owner_text_too_long() {
                return self.contact_edit_refused(kind);
            }
            self.engine
                .apply_update(crate::ui::EngineUpdate::ContactEditSaveRefused { note_error: None });
            return ActionResult::ShowAlert {
                title: self.t("contact_edit.error_title"),
                message: format!("{e}"),
            };
        }
        self.engine_cache.remove(&AppScreen::Contacts);
        self.engine_cache.remove(&AppScreen::ContactDetail {
            contact_id: contact_id.to_string(),
        });
        if let Ok(Some(contact)) = self.vauchi.get_contact(contact_id)
            && contact.is_save_to_address_book()
            && !contact.is_blocked()
        {
            self.record_and_queue_address_book_command(&contact);
        }
        let screen = self.navigate_back();
        ActionResult::NavigateTo(screen)
    }

    /// Edit Contact stays open with the note's refusal on its input.
    fn contact_edit_refused(&mut self, kind: vauchi_core::limits::OwnerText) -> ActionResult {
        let message = self.t(kind.too_long_i18n_key());
        self.engine
            .apply_update(crate::ui::EngineUpdate::ContactEditSaveRefused {
                note_error: Some(message.clone()),
            });
        self.resolve_validation_error(ActionResult::ValidationError {
            component_id: "personal_note".into(),
            message,
        })
    }

    /// Group-detail complete: delete the group, navigate back.
    pub(super) fn complete_group_detail(&mut self, group_id: &str) -> ActionResult {
        if let Err(e) = self.vauchi.delete_group(group_id) {
            return ActionResult::ShowAlert {
                title: self.t("group_detail.delete_error_title"),
                message: format!("{e}"),
            };
        }
        self.engine_cache.remove(&AppScreen::Groups);
        self.evict_group_snapshots();
        let screen = self.navigate_back();
        ActionResult::NavigateTo(screen)
    }

    /// Groups list complete: defensive navigate-back (deletion lives on
    /// GroupDetail, where the target group is unambiguous).
    pub(super) fn complete_groups(&mut self) -> ActionResult {
        let screen = self.navigate_back();
        ActionResult::NavigateTo(screen)
    }

    /// Contact-merge complete: merge the pending pair if present.
    pub(super) fn complete_contact_merge(&mut self) -> ActionResult {
        match self.pending_merge.take() {
            Some((primary_id, secondary_id)) => {
                let secondary_opted_in = self
                    .vauchi
                    .get_contact(&secondary_id)
                    .ok()
                    .flatten()
                    .is_some_and(|c| c.is_save_to_address_book());
                match self.vauchi.merge_contacts(&primary_id, &secondary_id) {
                    Ok(merged) => {
                        if secondary_opted_in {
                            self.queue_remove_address_book_contact(&secondary_id);
                        }
                        if merged.is_save_to_address_book() && !merged.is_blocked() {
                            self.record_and_queue_address_book_command(&merged);
                        }
                        self.engine_cache.remove(&AppScreen::Contacts);
                        self.engine_cache.remove(&AppScreen::ContactDuplicates);
                        // Navigate back to ContactDuplicates (or wherever we came from).
                        // navigate_back() mutates nav state; ShowToast causes the
                        // frontend to re-query current_screen() for the updated view.
                        self.navigate_back();
                        ActionResult::ShowToast {
                            message: self.t("contacts.toast_merged"),
                            undo_action_id: None,
                            undo_label: None,
                        }
                    }
                    Err(e) => ActionResult::ShowAlert {
                        title: self.t("contact_merge.error_title"),
                        message: format!("{e}"),
                    },
                }
            }
            None => {
                // No pending merge state — just navigate back
                let screen = self.navigate_back();
                ActionResult::NavigateTo(screen)
            }
        }
    }
}
