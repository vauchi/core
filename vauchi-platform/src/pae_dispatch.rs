// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Dispatch body for [`PlatformAppEngine::dispatch_domain_command`].

use vauchi_app::ui::{AppEngine, AppScreen};

use crate::domain_command::{DomainCommand, DomainCommandResult};
use crate::error::MobileError;
use crate::platform_app_engine::PlatformAppEngine;

impl PlatformAppEngine {
    pub(crate) fn dispatch_domain_command_inner(
        &self,
        engine: &mut AppEngine,
        command: DomainCommand,
    ) -> Result<DomainCommandResult, MobileError> {
        match command {
            DomainCommand::RunContentUpdateCycle => {
                if !engine.content_updates_allowed() {
                    return Ok(DomainCommandResult::ContentUpdateCycle {
                        outcome: crate::content::content_cycle_outcome(
                            &crate::content::MobileUpdateStatus::Disabled,
                            None,
                        ),
                    });
                }
                let outcome = self.run_content_update_cycle_dispatch(
                    engine.render_context().wanted_locale_codes(),
                    crate::platform_app_engine_internals::content_source_for(engine),
                );
                if outcome.applied {
                    invalidate_content_screens(engine, &outcome);
                }
                Ok(DomainCommandResult::ContentUpdateCycle { outcome })
            }
            DomainCommand::CreateIdentity { display_name } => {
                engine
                    .vauchi_mut()
                    .create_identity(&display_name)
                    .map_err(|e| MobileError::Other {
                        detail: e.to_string(),
                    })?;
                engine.invalidate_all();
                Ok(DomainCommandResult::Unit)
            }
            DomainCommand::GetPublicId => {
                let value = engine
                    .vauchi()
                    .identity()
                    .ok_or_else(|| MobileError::Other {
                        detail: "Identity not initialized".into(),
                    })?
                    .public_id();
                Ok(DomainCommandResult::Text { value })
            }
            DomainCommand::GetDisplayName => {
                let value = engine
                    .vauchi()
                    .storage()
                    .contacts()
                    .load_own_card()
                    .map_err(|e| MobileError::StorageError {
                        detail: e.to_string(),
                    })?
                    .ok_or(MobileError::Other {
                        detail: "Identity not found".into(),
                    })?
                    .display_name()
                    .to_string();
                Ok(DomainCommandResult::Text { value })
            }
            DomainCommand::GetOwnFingerprint => {
                let identity = engine
                    .vauchi()
                    .identity()
                    .ok_or_else(|| MobileError::Other {
                        detail: "Identity not initialized".into(),
                    })?;
                let hex = hex::encode(identity.signing_public_key());
                let formatted = hex
                    .chars()
                    .collect::<Vec<_>>()
                    .chunks(4)
                    .map(|c| c.iter().collect::<String>())
                    .collect::<Vec<_>>()
                    .join(" ")
                    .to_uppercase();
                Ok(DomainCommandResult::Text { value: formatted })
            }
            DomainCommand::SetDisplayName { name } => {
                engine
                    .vauchi_mut()
                    .update_display_name(&name)
                    .map_err(|e| MobileError::Other {
                        detail: e.to_string(),
                    })?;
                #[allow(clippy::let_underscore_must_use)]
                let _ = engine.vauchi().run_owed_repropagation();
                engine.invalidate_screen(&AppScreen::MyInfo);
                Ok(DomainCommandResult::Unit)
            }
            DomainCommand::GetOwnCard => {
                let card = engine
                    .vauchi()
                    .storage()
                    .contacts()
                    .load_own_card()
                    .map_err(|e| MobileError::StorageError {
                        detail: e.to_string(),
                    })?
                    .ok_or(MobileError::Other {
                        detail: "Identity not found".into(),
                    })?;
                Ok(DomainCommandResult::ContactCardPayload {
                    card: crate::types::MobileContactCard::from(&card),
                })
            }
            DomainCommand::ContactCount => {
                let count = engine
                    .vauchi()
                    .storage()
                    .contacts()
                    .list_contacts()
                    .map_err(|e| MobileError::StorageError {
                        detail: e.to_string(),
                    })?
                    .len() as u32;
                Ok(DomainCommandResult::Count { value: count })
            }
            DomainCommand::ListContacts => {
                let storage = engine.vauchi().storage();
                let contacts =
                    storage
                        .contacts()
                        .list_contacts()
                        .map_err(|e| MobileError::StorageError {
                            detail: e.to_string(),
                        })?;
                Ok(DomainCommandResult::Contacts {
                    contacts: crate::mobile_contacts::enrich_contacts_batch(storage, &contacts),
                })
            }
            DomainCommand::Authenticate { password } => {
                let mode = engine.vauchi_mut().authenticate(&password).map_err(|e| {
                    MobileError::Other {
                        detail: e.to_string(),
                    }
                })?;
                let mapped = match mode {
                    vauchi_core::AuthMode::Normal => crate::types::MobileAuthMode::Normal,
                    vauchi_core::AuthMode::Duress => crate::types::MobileAuthMode::Duress,
                    _ => crate::types::MobileAuthMode::Normal,
                };
                Ok(DomainCommandResult::AuthMode { mode: mapped })
            }
            DomainCommand::SetupAppPassword { password } => {
                engine
                    .vauchi_mut()
                    .setup_app_password(&password)
                    .map_err(|e| MobileError::Other {
                        detail: e.to_string(),
                    })?;
                engine.invalidate_screen(&AppScreen::Lock);
                engine.invalidate_screen(&AppScreen::Settings);
                engine.invalidate_screen(&AppScreen::Privacy);
                Ok(DomainCommandResult::Unit)
            }
            DomainCommand::SetupDuressPassword { duress_password } => {
                engine
                    .vauchi_mut()
                    .setup_duress_pin_with_biometric_unlock(&duress_password)
                    .map_err(|e| MobileError::Other {
                        detail: e.to_string(),
                    })?;
                engine.invalidate_screen(&AppScreen::DuressPin);
                engine.invalidate_screen(&AppScreen::Settings);
                engine.invalidate_screen(&AppScreen::Privacy);
                Ok(DomainCommandResult::Unit)
            }
            DomainCommand::PanicShred => {
                let bridge = self.shred_keychain_bridge()?;
                let data_dir = self.shred_data_dir();
                let report = {
                    let vauchi = engine.vauchi();
                    let identity = vauchi.identity().ok_or_else(|| MobileError::Other {
                        detail: "Identity not initialized".into(),
                    })?;
                    let manager = vauchi_core::api::ShredManager::new(
                        vauchi.storage(),
                        &bridge,
                        identity,
                        data_dir,
                    );
                    manager.panic_shred().map_err(|e| MobileError::Other {
                        detail: e.to_string(),
                    })?
                };
                engine.invalidate_screen(&AppScreen::Settings);
                engine.invalidate_screen(&AppScreen::Privacy);
                engine.invalidate_screen(&AppScreen::EmergencyShred);
                engine.mark_storage_shredded();
                Ok(DomainCommandResult::ShredCompleted {
                    report: crate::types::MobileShredReport::from(&report),
                })
            }
            DomainCommand::ImportContactsFromVcf { data } => {
                let result = engine
                    .vauchi()
                    .import_contacts_from_vcf(&data)
                    .map_err(|e| MobileError::Other {
                        detail: e.to_string(),
                    })?;
                engine.invalidate_screen(&AppScreen::Contacts);
                Ok(DomainCommandResult::ImportResult {
                    result: crate::mobile_import::MobileImportResult {
                        imported: result.imported as u32,
                        skipped: result.skipped as u32,
                        warnings: result.warnings.into_iter().map(Into::into).collect(),
                    },
                })
            }
            DomainCommand::GetAllDeliveryRecords => {
                let records = engine
                    .vauchi()
                    .storage()
                    .deliveries()
                    .get_all_delivery_records()
                    .map_err(|e| MobileError::StorageError {
                        detail: e.to_string(),
                    })?;
                Ok(DomainCommandResult::DeliveryRecords {
                    records: records
                        .iter()
                        .map(crate::types::MobileDeliveryRecord::from)
                        .collect(),
                })
            }
            DomainCommand::GetFailedDeliveryRecords => {
                let records = engine
                    .vauchi()
                    .storage()
                    .deliveries()
                    .get_delivery_records_by_status(&vauchi_core::storage::DeliveryStatus::Failed {
                        reason: String::new(),
                    })
                    .map_err(|e| MobileError::StorageError {
                        detail: e.to_string(),
                    })?;
                Ok(DomainCommandResult::DeliveryRecords {
                    records: records
                        .iter()
                        .map(crate::types::MobileDeliveryRecord::from)
                        .collect(),
                })
            }
        }
    }
}

/// A completed `RunContentUpdateCycle` refreshes the on-disk content
/// cache; every screen reading social-network labels re-renders, and new
/// themes ask the shell to apply its theme again.
pub(crate) fn invalidate_content_screens(
    engine: &mut AppEngine,
    outcome: &crate::content::MobileContentCycleOutcome,
) {
    crate::cached_content::reload_cached_networks();
    engine.reload_social_networks();
    engine.reload_locales();
    engine.invalidate_screen(&AppScreen::Settings);
    engine.invalidate_screen(&AppScreen::MyInfo);
    if outcome.refresh_appearance {
        engine.themes_updated();
    }
}
