// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Screen building and engine creation for `AppEngine`.

use std::collections::HashMap;

use super::AppEngine;
use super::AppScreen;
use super::help_catalog;
use crate::ui::activity_log::{ActivityLogEngine, ActivityLogItem};
use crate::ui::change_password::ChangePasswordEngine;
use crate::ui::component::{A11y, Field, Item, Status, UiFieldVisibility, initials};
use crate::ui::contact_detail::{ContactNotFoundEngine, SharedInfoView};
use crate::ui::decoy_contacts::{DecoyContactItem, DecoyContactsEngine};
use crate::ui::delivery::{DeliveryItem, DeliveryStatusEngine, RetryEntry};
use crate::ui::device_linking::DeviceLinkingEngine;
use crate::ui::device_management::{DeviceListItem, DeviceManagementEngine};
use crate::ui::emergency_shred::EmergencyShredEngine;
use crate::ui::engine::WorkflowEngine;
use crate::ui::form_dialog::FormDialogEngine;
use crate::ui::gdpr::GdprEngine;
use crate::ui::group_detail::GroupDetailEngine;
use crate::ui::groups_list::{GroupInfo, GroupsEngine, entries_seen_by_member};
use crate::ui::help::HelpEngine;
use crate::ui::lock_screen::{DEFAULT_LOCK_MAX_ATTEMPTS, LockScreenEngine};
use crate::ui::my_info::{MyInfoEngine, MyInfoGroupTab, MyInfoProgress, OwnFieldInfo};
use crate::ui::my_info_entry_detail::MyInfoEntryDetailEngine;
use crate::ui::onboarding::OnboardingEngine;
use crate::ui::places_list::{PlaceSummary, PlacesEngine, UnnamedPlace};
use crate::ui::recovery_claim_review::{
    ClaimContext, Confidence, RecoveryClaimReviewEngine, ReviewMode,
};
use crate::ui::settings::{DelayedFetching, SettingsConfig, SettingsEngine, SettingsMode};
use crate::ui::support::SupportEngine;
use crate::ui::tag_promotion::{PromotionField, TagPromotionEngine};
use crate::ui::tags_list::{TagSummary, TagsEngine};
use vauchi_core::api::Vauchi;
use vauchi_core::api::emergency::emergency_alerts_are_delivered;

impl AppEngine {
    // Screen-dispatch factory: each argument is an independent input the
    // per-screen builders read (identity, preview mode, capabilities, transport
    // readiness, render context, pending groups, the Glance QR). Bundling them
    // into a struct would only relocate the argument list for a private factory.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn create_engine(
        vauchi: &Vauchi,
        screen: &AppScreen,
        preview_as: Option<&str>,
        device_capabilities: &vauchi_core::exchange::capability::types::DeviceCapabilities,
        transport_readiness: &vauchi_core::exchange::capability::TransportReadiness,
        render_context: &crate::ui::RenderContext,
        pending_groups: &[String],
        glance_qr: Option<&str>,
        ble_attempt_token: &[u8; 32],
        guardian_designation_offered: bool,
    ) -> Box<dyn WorkflowEngine> {
        match screen {
            AppScreen::Onboarding => Box::new(
                OnboardingEngine::new()
                    .with_camera(device_capabilities.has_camera)
                    .with_help_icons(true)
                    .with_locale(render_context.resolved_locale()),
            ),
            AppScreen::MyInfo => {
                // If a preview-as contact is active, build in PreviewAs view mode.
                if let Some(contact_id) = preview_as {
                    let contact_name = vauchi
                        .get_contact(contact_id)
                        .ok()
                        .flatten()
                        .map(|c| c.display_name().to_string())
                        .unwrap_or_else(|| contact_id.to_string());
                    let shared_info = Self::build_shared_info(
                        vauchi,
                        contact_id,
                        render_context.resolved_locale(),
                    );
                    let mut engine = MyInfoEngine::new(MyInfoProgress::default()).with_view_mode(
                        crate::ui::my_info::MyInfoViewMode::PreviewAs { contact_name },
                    );
                    if let Some(info) = shared_info {
                        engine = engine.with_preview(info);
                    }
                    return Box::new(engine);
                }

                let progress = MyInfoProgress::default();
                let all_groups = vauchi.list_groups().unwrap_or_default();

                let (display_name, own_fields, avatar_data) = match vauchi.own_card() {
                    Ok(Some(card)) => {
                        let name = card.display_name().to_string();
                        let avatar = card.avatar().map(|a| a.to_vec());
                        let fields: Vec<OwnFieldInfo> = card
                            .fields()
                            .iter()
                            .map(|f| {
                                let visible_groups: Vec<String> = all_groups
                                    .iter()
                                    .filter(|g| g.is_field_visible(f.id()))
                                    .map(|g| g.name().to_string())
                                    .collect();
                                // Count contacts across visible groups (deduplicated)
                                let registry = crate::social::active_registry();
                                let mut visible_contact_ids =
                                    std::collections::HashSet::<String>::new();
                                for g in &all_groups {
                                    if g.is_field_visible(f.id()) {
                                        for cid in g.contacts() {
                                            visible_contact_ids.insert(cid.to_string());
                                        }
                                    }
                                }
                                OwnFieldInfo {
                                    field_id: f.id().to_string(),
                                    field_type: format!("{:?}", f.field_type()),
                                    label: f.display_label(&registry).to_string(),
                                    value: f.value().to_string(),
                                    visible_groups,
                                    contact_count: visible_contact_ids.len(),
                                    shown: card.is_field_shown(f.id()),
                                }
                            })
                            .collect();
                        (name, fields, avatar)
                    }
                    _ => (String::new(), Vec::new(), None),
                };

                let group_tabs: Vec<MyInfoGroupTab> = all_groups
                    .iter()
                    .map(|g| {
                        let field_indices: Vec<usize> = own_fields
                            .iter()
                            .enumerate()
                            .filter(|(_, f)| g.is_field_visible(&f.field_id))
                            .map(|(i, _)| i)
                            .collect();
                        MyInfoGroupTab {
                            group_id: g.id().to_string(),
                            group_name: g.name().to_string(),
                            field_indices,
                        }
                    })
                    .collect();

                let contact_count = vauchi.contact_count().unwrap_or(0);
                let pending_updates = vauchi.pending_update_count().unwrap_or(0);
                let last_sync_seconds = vauchi.last_sync_time();
                let now_seconds = vauchi.clock().unix_seconds();
                Box::new(
                    MyInfoEngine::new(progress)
                        .with_locale(render_context.resolved_locale())
                        .with_own_card(display_name, own_fields)
                        .with_groups(group_tabs)
                        .with_contact_count(contact_count)
                        .with_exchange_prompt(contact_count == 0)
                        .with_avatar_data(avatar_data)
                        .with_pending_updates(pending_updates)
                        .with_last_sync_seconds(last_sync_seconds)
                        .with_missed_background_run_seconds(vauchi.missed_background_run())
                        .with_now_seconds(now_seconds),
                )
            }
            AppScreen::MyInfoEntryDetail { field_id } => {
                Self::create_entry_detail_engine(vauchi, field_id, render_context)
            }
            AppScreen::Contacts
            | AppScreen::ContactPicker
            | AppScreen::ContactDetail { .. }
            | AppScreen::ContactVisibility { .. }
            | AppScreen::ContactEdit { .. }
            | AppScreen::ContactDuplicates
            | AppScreen::ArchivedContacts
            | AppScreen::ContactMerge { .. }
            | AppScreen::VerifyFingerprint { .. } => Self::create_contacts_engine(
                vauchi,
                screen,
                &device_capabilities.platform,
                render_context,
                guardian_designation_offered,
            ),
            AppScreen::Settings
            | AppScreen::SettingsAdvanced
            | AppScreen::SettingsAppearance
            | AppScreen::SettingsAccessibility => {
                let card = vauchi.own_card().ok().flatten();
                let display_name = card
                    .map(|c| c.display_name().to_string())
                    .unwrap_or_default();
                let themes = crate::theme::active_themes();
                let available_themes: Vec<crate::ui::component::DropdownOption> = themes
                    .iter()
                    .map(|t| crate::ui::component::DropdownOption {
                        id: t.id.clone(),
                        label: t.name.clone(),
                    })
                    .collect();
                // S6 of 2026-05-16-settings-storage-by-sensitivity:
                // RenderContext is the single source of truth. When the
                // frontend hasn't pushed a value, render the reserved
                // "follow_system" Dropdown option — ADR-047
                // absence-is-follow-system semantic.
                let theme_id = render_context
                    .theme_id
                    .clone()
                    .unwrap_or_else(|| "follow_system".to_string());
                let available_languages: Vec<crate::ui::component::DropdownOption> =
                    crate::i18n::get_available_locales()
                        .into_iter()
                        .map(|l| {
                            let info = crate::i18n::get_locale_info(l);
                            crate::ui::component::DropdownOption {
                                id: info.code.to_string(),
                                label: info.name.to_string(),
                            }
                        })
                        .collect();
                let language_id = render_context
                    .locale
                    .clone()
                    .unwrap_or_else(|| "follow_system".to_string());
                let config = SettingsConfig {
                    display_name,
                    new_field_default_visible: vauchi.config().new_field_default_visible,
                    contact_added_notifications: vauchi.config().contact_added_notifications,
                    remember_where_met: vauchi.config().remember_where_met,
                    card_update_notifications: vauchi.config().card_update_notifications,
                    relay_url: vauchi.config().relay.server_url.clone(),
                    device_count: 1,
                    password_set: vauchi.is_password_enabled().unwrap_or(false),
                    theme_id,
                    available_themes,
                    language_id,
                    available_languages,
                    system_locale: render_context.system_locale.clone(),
                    // Category-2 accessibility flags, self-seeded from
                    // SettingsFlags so they follow the user (ADR-047 Addendum
                    // 2026-07-05). high_contrast deferred to M4 S1b (theme
                    // colors, frontend-applied) — removed, not shipped inert.
                    reduce_motion: vauchi.config().reduce_motion,
                    large_touch: vauchi.config().large_touch,
                    show_help_icons: vauchi.config().show_help_icons,
                    content_updates: vauchi.config().content_updates,
                    content_updates_in_background: vauchi.config().content_updates_in_background,
                    // Core/binding semver. Frontends may eventually pass their
                    // own app version + build hash through SettingsConfig —
                    // until then, every frontend renders the binding semver
                    // (matches the AAR/XCFramework pin and is the most
                    // user-actionable identifier we can ship today).
                    version: env!("CARGO_PKG_VERSION").into(),
                    build: String::new(),
                    // Real counters (M4 S2 — was hardcoded 0). The Failed
                    // Deliveries row links into the DeliveryStatus screen.
                    pending_updates: vauchi.pending_update_count().unwrap_or(0),
                    failed_deliveries: vauchi
                        .get_failed_deliveries()
                        .map(|v| v.len() as u32)
                        .unwrap_or(0),
                    debug_mode: false,
                    backup_reminder_frequency: vauchi
                        .load_backup_reminder_state()
                        .map(|s| s.frequency.label().to_string())
                        .unwrap_or_else(|_| "Weekly".to_string()),
                    last_backup_display: {
                        let now = vauchi.clock().unix_seconds();
                        let locale = render_context.resolved_locale();
                        vauchi
                            .load_backup_reminder_state()
                            .ok()
                            .and_then(|s| s.last_backup_timestamp)
                            .map(|t| crate::relative_time::format_relative_time(now, t, locale))
                    },
                    delayed_fetching: DelayedFetching::of(vauchi, render_context.resolved_locale()),
                    offline: vauchi.config().offline,
                    offers_emergency_broadcast: emergency_alerts_are_delivered(),
                };
                let mode = match screen {
                    AppScreen::SettingsAdvanced => SettingsMode::Advanced,
                    AppScreen::SettingsAppearance => SettingsMode::Appearance,
                    AppScreen::SettingsAccessibility => SettingsMode::Accessibility,
                    _ => SettingsMode::Main,
                };
                Box::new(SettingsEngine::with_mode(config, mode))
            }
            AppScreen::Exchange
            | AppScreen::DeepLinkConsent { .. }
            | AppScreen::DeepLinkResponder { .. }
            | AppScreen::LinkExchange
            | AppScreen::BleExchange { .. }
            | AppScreen::NfcExchange
            | AppScreen::DirectTransport
            | AppScreen::MultiStageExchange { .. } => Self::create_exchange_engine(
                vauchi,
                screen,
                device_capabilities,
                transport_readiness,
                pending_groups,
                glance_qr,
                ble_attempt_token,
                render_context.resolved_locale(),
            ),
            AppScreen::Help => Box::new(
                HelpEngine::new(help_catalog::default_help_items(
                    render_context.resolved_locale(),
                ))
                .with_locale(render_context.resolved_locale()),
            ),
            AppScreen::Backup | AppScreen::DuressPin | AppScreen::Recovery => {
                Self::create_security_engine(
                    vauchi,
                    screen,
                    render_context,
                    device_capabilities,
                    guardian_designation_offered,
                )
            }
            AppScreen::Lock => {
                let lock = LockScreenEngine::new(DEFAULT_LOCK_MAX_ATTEMPTS)
                    .with_device_capabilities(device_capabilities)
                    .with_locale(render_context.resolved_locale());
                // Core refuses a try during a wait whether or not the screen
                // could read it.
                Box::new(match vauchi.unlock_wait() {
                    Ok(unlock_wait) => lock.with_unlock_wait(unlock_wait.into()),
                    Err(_) => lock,
                })
            }
            AppScreen::DeviceLinking => Box::new(
                // Start at the generating-link spinner — never seed a bare,
                // relay-less `DeviceLinkQR`. The engine-owned initiator posts
                // the relay offer and supplies the real `vauchi://` invitation
                // via `QrReady`, or surfaces `link_failed` on relay error
                // (F1a/join-QR device-cert regression).
                // With an app password, the PIN is asked again first: a
                // completed link hands the new device the identity (#469).
                if vauchi.is_password_enabled().unwrap_or(true) {
                    DeviceLinkingEngine::pending()
                        .awaiting_pin()
                        .with_locale(render_context.resolved_locale())
                } else {
                    DeviceLinkingEngine::pending().with_locale(render_context.resolved_locale())
                },
            ),
            AppScreen::DeviceLinkJoin { .. } => {
                let default_name = device_capabilities
                    .device_name
                    .clone()
                    .unwrap_or_else(|| "New Device".to_string());
                Box::new(
                    crate::ui::device_link_join::DeviceLinkJoinEngine::new(default_name)
                        .with_locale(render_context.resolved_locale()),
                )
            }
            AppScreen::DeviceManagement => {
                let devices = vauchi
                    .list_devices()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|d| DeviceListItem {
                        device_index: d.device_index,
                        device_name: d.device_name,
                        public_key_prefix: d.public_key_prefix,
                        is_current: d.is_current,
                        is_active: d.is_active,
                        is_pending: d.is_pending,
                        created_at: d.created_at,
                    })
                    .collect();
                Box::new(
                    DeviceManagementEngine::new(devices)
                        .with_clock(vauchi.clock().clone())
                        .with_locale(render_context.resolved_locale()),
                )
            }
            AppScreen::DecoyContacts => {
                let decoys: Vec<DecoyContactItem> = vauchi
                    .list_decoy_contacts()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|(id, display_name, _card)| DecoyContactItem { id, display_name })
                    .collect();
                Box::new(
                    DecoyContactsEngine::new(decoys).with_locale(render_context.resolved_locale()),
                )
            }
            AppScreen::ChangePassword => Box::new(
                ChangePasswordEngine::new(vauchi.is_password_enabled().unwrap_or(false))
                    .with_locale(render_context.resolved_locale()),
            ),
            AppScreen::EmergencyBroadcast => {
                Self::build_emergency_broadcast_engine(vauchi, render_context)
            }
            AppScreen::EmergencyShred => {
                Box::new(EmergencyShredEngine::new(render_context.resolved_locale()))
            }
            AppScreen::DeliveryStatus => {
                let locale = render_context.resolved_locale();
                let items = Self::load_delivery_items(vauchi, locale);
                let retries = Self::load_retry_entries(vauchi);
                Box::new(
                    DeliveryStatusEngine::new(items)
                        .with_retries(retries)
                        .with_locale(render_context.resolved_locale()),
                )
            }
            AppScreen::RecoveryHelp => Box::new(
                crate::ui::recovery_help::RecoveryHelpEngine::new()
                    .with_locale(render_context.resolved_locale()),
            ),
            AppScreen::TagPromotion { tag_id } => match vauchi.begin_tag_promotion(tag_id) {
                Ok(draft) => {
                    let fields: Vec<PromotionField> = match vauchi.own_card() {
                        Ok(Some(card)) => card
                            .fields()
                            .iter()
                            .map(|f| PromotionField {
                                field_id: f.id().to_string(),
                                label: f.label().to_string(),
                                value: f.value().to_string(),
                                selected: draft.visible_fields.iter().any(|v| v == f.id()),
                            })
                            .collect(),
                        _ => Vec::new(),
                    };
                    Box::new(
                        TagPromotionEngine::new(
                            draft.tag_id,
                            draft.name,
                            draft.contact_ids.len(),
                            fields,
                        )
                        .with_locale(render_context.resolved_locale()),
                    )
                }
                // Tag vanished between navigation and build — fall back to the
                // generic not-found screen (keeps a Back affordance).
                Err(_) => Box::new(
                    ContactNotFoundEngine::new(tag_id.clone())
                        .with_locale(render_context.resolved_locale()),
                ),
            },
            AppScreen::Places => {
                let counts = vauchi.place_contact_counts().unwrap_or_default();
                let places: Vec<PlaceSummary> = vauchi
                    .list_places()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|p| PlaceSummary {
                        met_count: counts.get(&p.id).copied().unwrap_or(0),
                        id: p.id,
                        name: p.name,
                    })
                    .collect();
                let names: HashMap<String, String> = vauchi
                    .list_contacts()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|c| (c.id().to_string(), c.display_name().to_string()))
                    .collect();
                let unnamed: Vec<UnnamedPlace> = vauchi
                    .unnamed_exchange_spots()
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(|spot| {
                        let anchor_contact_id = spot.first()?.clone();
                        let met = spot
                            .iter()
                            .filter_map(|id| names.get(id).cloned())
                            .collect();
                        Some(UnnamedPlace {
                            anchor_contact_id,
                            met,
                        })
                    })
                    .collect();
                Box::new(
                    PlacesEngine::new(places)
                        .with_unnamed(unnamed)
                        .with_locale(render_context.resolved_locale()),
                )
            }
            AppScreen::Tags => {
                let tags: Vec<TagSummary> = vauchi
                    .list_tags()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|t| TagSummary {
                        id: t.id,
                        name: t.name,
                        member_count: t.contact_ids.len(),
                    })
                    .collect();
                Box::new(TagsEngine::new(tags).with_locale(render_context.resolved_locale()))
            }
            AppScreen::Groups => {
                let all_groups = vauchi.list_groups().unwrap_or_default();
                let contacts = Self::load_contact_items(vauchi, render_context.resolved_locale());
                let own_card = vauchi.own_card().ok().flatten();
                let group_infos: Vec<GroupInfo> = all_groups
                    .iter()
                    .map(|g| {
                        let member_count = contacts
                            .iter()
                            .filter(|c| g.contains_contact(&c.item.id))
                            .count();
                        GroupInfo {
                            id: g.id().to_string(),
                            name: g.name().to_string(),
                            member_count,
                            entries_seen: own_card
                                .as_ref()
                                .map_or(0, |card| entries_seen_by_member(card, &all_groups, g)),
                        }
                    })
                    .collect();
                let education = GroupsEngine::first_group_education(vauchi, group_infos.len());
                Box::new(
                    GroupsEngine::new(group_infos)
                        .with_education_banner(education)
                        .with_locale(render_context.resolved_locale()),
                )
            }
            AppScreen::GroupDetail { group_id } => {
                let group = vauchi.get_group(group_id).ok();
                let group_name = group
                    .as_ref()
                    .map(|g| g.name().to_string())
                    .unwrap_or_else(|| "Group".into());
                let mut members: Vec<Item> = vauchi
                    .get_group_members(group_id)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|c| Item {
                        id: c.id().to_string(),
                        name: c.display_name().to_string(),
                        subtitle: None,
                        initials: initials(c.display_name()),
                        status: None,
                        actions: vec![],
                        a11y: Some(A11y {
                            label: Some(format!("Contact: {}", c.display_name())),
                            hint: Some(crate::i18n::get_string(
                                render_context.resolved_locale(),
                                "contact_detail.double_tap_to_view_hint",
                            )),
                            role: None,
                        }),
                    })
                    .collect();
                members.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));

                // Field visibility — own card fields with their per-group
                // visible flag. Drives the LabelDetail field-toggle UI
                // (Pair 2 of Pure Humble UI retirement).
                let field_visibility: Vec<crate::ui::group_detail::GroupFieldVisibility> =
                    match (vauchi.own_card().ok().flatten(), group.as_ref()) {
                        (Some(card), Some(g)) => {
                            let all_groups = vauchi.list_groups().unwrap_or_default();
                            let outsiders: Vec<String> = vauchi
                                .list_contacts()
                                .unwrap_or_default()
                                .into_iter()
                                .map(|c| c.id().to_string())
                                .filter(|id| !g.contains_contact(id))
                                .collect();
                            card.fields()
                                .iter()
                                .map(|f| {
                                    let is_visible = g.is_field_visible(f.id());
                                    let shown_to_everyone =
                                        crate::ui::groups_list::shown_to_everyone(
                                            &card,
                                            &all_groups,
                                            f.id(),
                                        );
                                    let stop_seeing_if_granted = if shown_to_everyone && !is_visible
                                    {
                                        Self::outsiders_losing_entry(vauchi, &outsiders, f.id())
                                    } else {
                                        0
                                    };
                                    crate::ui::group_detail::GroupFieldVisibility {
                                        field_id: f.id().to_string(),
                                        label: f.label().to_string(),
                                        value: f.value().to_string(),
                                        is_visible,
                                        shown_to_everyone,
                                        stop_seeing_if_granted,
                                    }
                                })
                                .collect()
                        }
                        _ => Vec::new(),
                    };

                Box::new(
                    GroupDetailEngine::new(group_id.clone(), group_name, members)
                        .with_field_visibility(field_visibility)
                        .with_help_icons(vauchi.config().show_help_icons)
                        .with_locale(render_context.resolved_locale()),
                )
            }
            AppScreen::Privacy => {
                let contact_count = vauchi.contact_count().unwrap_or(0);
                let has_trusted_contacts = vauchi
                    .list_contacts()
                    .map(|contacts| contacts.iter().any(|c| c.is_recovery_trusted()))
                    .unwrap_or(false);
                let consent = crate::ui::gdpr::ConsentStatus::from_consent_records(
                    &vauchi.export_consent_log().unwrap_or_default(),
                );
                let state = vauchi_core::api::DeletionManager::new(vauchi.storage())
                    .deletion_state()
                    .unwrap_or(vauchi_core::storage::DeletionState::None);
                let now = vauchi.clock().unix_seconds();
                let (deletion_status, scheduled, executable) = match state {
                    vauchi_core::storage::DeletionState::Scheduled { execute_at, .. } => (
                        Some("Scheduled — cancel within the grace period".to_string()),
                        true,
                        now >= execute_at,
                    ),
                    vauchi_core::storage::DeletionState::Executed { .. } => {
                        (Some("Executed".to_string()), false, false)
                    }
                    vauchi_core::storage::DeletionState::None => (None, false, false),
                    _ => (None, false, false),
                };
                Box::new(
                    GdprEngine::new(
                        deletion_status,
                        "Active".into(),
                        render_context.resolved_locale(),
                    )
                    .with_deletion_summary(crate::ui::gdpr::DeletionSummary {
                        contact_count,
                        has_backup: false,
                        device_count: 1,
                    })
                    .with_consent(consent)
                    .with_app_password_set(vauchi.is_password_enabled().unwrap_or(false))
                    // A biometric device exports with its app password (#778).
                    .with_user_presence_available(
                        device_capabilities.can_seal_user_presence
                            && device_capabilities.biometric_type.is_none(),
                    )
                    .with_trusted_contacts(has_trusted_contacts)
                    // Duress mode lists only this device (#469).
                    .with_other_device_names(
                        vauchi
                            .list_devices()
                            .map(|devices| {
                                devices
                                    .into_iter()
                                    .filter(|d| !d.is_current && d.is_active)
                                    .map(|d| d.device_name)
                                    .collect()
                            })
                            .unwrap_or_default(),
                    )
                    .with_deletion_scheduled(scheduled)
                    .with_deletion_executable(executable)
                    .with_data_inventory(crate::ui::DataInventory::collect(vauchi)),
                )
            }
            AppScreen::Support => {
                Box::new(SupportEngine::new().with_locale(render_context.resolved_locale()))
            }
            AppScreen::FormDialog { dialog_type } => Box::new(
                FormDialogEngine::new(dialog_type.clone())
                    .with_locale(render_context.resolved_locale()),
            ),
            AppScreen::ActivityLog => {
                use crate::notification_types::ActivityLogEntry;
                let now = vauchi.clock().unix_seconds();
                let rows = vauchi
                    .storage()
                    .activity_log()
                    .activity_log_query_recent(now, 7 * 86400)
                    .unwrap_or_default();
                let contacts: std::collections::HashMap<String, String> = vauchi
                    .list_contacts()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|c| (c.id().to_string(), c.display_name().to_string()))
                    .collect();
                let items: Vec<ActivityLogItem> = rows
                    .into_iter()
                    .filter_map(|row| {
                        let entry: ActivityLogEntry = serde_json::from_str(&row.payload).ok()?;
                        let contact_name = contacts
                            .get(entry.contact_id())
                            .cloned()
                            .unwrap_or_else(|| entry.contact_id().to_string());
                        Some(ActivityLogItem {
                            event_key: row.event_key,
                            contact_name,
                            created_at: row.created_at,
                            entry,
                        })
                    })
                    .collect();
                Box::new(
                    ActivityLogEngine::new(items).with_locale(render_context.resolved_locale()),
                )
            }
            AppScreen::DeviceReplacement => {
                Box::new(
                    crate::ui::device_replacement::DeviceReplacementEngine::new_source()
                        .with_locale(render_context.resolved_locale()),
                )
                // Note: Settings "Set Up New Device" opens as Source (old device side).
                // Onboarding "Transfer from another device" bypasses this engine entirely
                // via ActionResult::StartDeviceLink. PostRestore is created by the backup
                // restore completion handler (future wiring).
            }
            AppScreen::AvatarEditor => {
                let card = vauchi.own_card().ok().flatten();
                let display_name = card
                    .as_ref()
                    .map(|c| c.display_name().to_string())
                    .unwrap_or_default();
                let has_existing_avatar = card.as_ref().is_some_and(|c| c.avatar().is_some());
                Box::new(
                    crate::ui::avatar_editor::AvatarEditorEngine::new(
                        display_name,
                        has_existing_avatar,
                    )
                    .with_locale(render_context.resolved_locale()),
                )
            }
            AppScreen::RecoveryClaimReview => {
                // No inbound proof reaches a reviewer yet, so nothing can be
                // reviewed here: the vouching path runs through RecoveryHelp.
                // vauchi/private#796 step 5 builds this context with
                // `ClaimContext::from_verified_proof` from the offer's proof.
                Box::new(
                    RecoveryClaimReviewEngine::new(
                        ReviewMode::Vouching,
                        ClaimContext {
                            contact_name: "Unknown".into(),
                            new_pk_fingerprint: String::new(),
                            mutual_voucher_count: 0,
                            threshold: 3,
                            confidence: Confidence::Low,
                        },
                    )
                    .with_locale(render_context.resolved_locale()),
                )
            }
        }
    }

    /// Builds a SharedInfoView for a contact — my fields as visible to them.
    pub(super) fn build_shared_info(
        vauchi: &Vauchi,
        contact_id: &str,
        locale: crate::i18n::Locale,
    ) -> Option<SharedInfoView> {
        let own_card = vauchi.own_card().ok()??;

        // Determine the display name this contact sees
        // Check groups the contact is in for a display_name_override
        let groups = vauchi
            .get_groups_for_contact(contact_id)
            .unwrap_or_default();
        let shared_display_name = groups
            .iter()
            .find_map(|g| g.display_name_override().map(|s| s.to_string()))
            .unwrap_or_else(|| own_card.display_name().to_string());

        // Build my fields with effective visibility for this contact
        let my_fields: Vec<Field> = own_card
            .fields()
            .iter()
            .map(|f| {
                let is_visible = vauchi
                    .get_effective_field_visibility(contact_id, f.id())
                    .unwrap_or(true);
                let field_type_str = format!("{:?}", f.field_type());
                let visibility = if is_visible {
                    UiFieldVisibility::Shown
                } else {
                    UiFieldVisibility::Hidden
                };
                Field {
                    id: f.id().to_string(),
                    icon: crate::ui::component::icon_for_field_type(&field_type_str).into(),
                    field_type: field_type_str,
                    label: f.label().to_string(),
                    value: f.value().to_string(),
                    visibility_label: crate::ui::component::visibility_label(&visibility, locale),
                    visibility,
                    a11y: None,
                }
            })
            .collect();

        let visible_groups: Vec<String> = groups.iter().map(|g| g.name().to_string()).collect();

        Some(SharedInfoView {
            shared_display_name,
            my_fields,
            visible_groups,
        })
    }

    fn create_entry_detail_engine(
        vauchi: &Vauchi,
        field_id: &str,
        render_context: &crate::ui::RenderContext,
    ) -> Box<dyn WorkflowEngine> {
        let card = vauchi.own_card().ok().flatten();
        let all_groups = vauchi.list_groups().unwrap_or_default();

        let field = card
            .as_ref()
            .and_then(|c| c.fields().iter().find(|f| f.id() == field_id).cloned());

        let Some(field) = field else {
            return Box::new(
                MyInfoEntryDetailEngine::new(
                    field_id.to_string(),
                    "Unknown".into(),
                    "Unknown".into(),
                    "Field not found".into(),
                    None,
                    vec![],
                    vec![],
                )
                .with_locale(render_context.resolved_locale()),
            );
        };

        let groups: Vec<(String, String, bool)> = all_groups
            .iter()
            .map(|g| {
                (
                    g.id().to_string(),
                    g.name().to_string(),
                    g.is_field_visible(field_id),
                )
            })
            .collect();

        let visible_contacts = super::entry_viewers::entry_viewers(vauchi, field_id);

        let shown = card.as_ref().is_some_and(|c| c.is_field_shown(field_id));
        Box::new(
            MyInfoEntryDetailEngine::new(
                field_id.to_string(),
                format!("{:?}", field.field_type()),
                field
                    .display_label(&crate::social::active_registry())
                    .to_string(),
                field.value().to_string(),
                field.note().map(|s| s.to_string()),
                groups,
                visible_contacts,
            )
            .with_shown(shown)
            .with_locale(render_context.resolved_locale()),
        )
    }

    /// Contacts outside a group who see `field_id` now and hold no override
    /// of their own for it: a grant to the group closes the entry to them.
    fn outsiders_losing_entry(vauchi: &Vauchi, outsiders: &[String], field_id: &str) -> usize {
        outsiders
            .iter()
            .filter(|id| {
                let overridden = vauchi
                    .get_contact_visibility_overrides(id)
                    .is_ok_and(|o| o.contains_key(field_id));
                !overridden
                    && vauchi
                        .get_effective_field_visibility(id, field_id)
                        .unwrap_or(false)
            })
            .count()
    }

    /// Delivery rows with localized details: the state, the devices reached
    /// when the per-device summary knows them, and how long ago (#445).
    fn load_delivery_items(vauchi: &Vauchi, locale: crate::i18n::Locale) -> Vec<DeliveryItem> {
        use crate::i18n::get_string_with_args;
        use vauchi_core::storage::DeliveryStatus;

        let records = vauchi
            .storage()
            .deliveries()
            .get_all_delivery_records()
            .unwrap_or_default();
        let contacts: HashMap<String, String> = vauchi
            .list_contacts()
            .unwrap_or_default()
            .into_iter()
            .map(|c| (c.id().to_string(), c.display_name().to_string()))
            .collect();
        let now = vauchi.clock().unix_seconds();

        records
            .into_iter()
            .map(|r| {
                let contact_name = contacts
                    .get(&r.recipient_id)
                    .cloned()
                    .unwrap_or_else(|| r.recipient_id.clone());
                let when = crate::relative_time::format_relative_time(now, r.updated_at, locale);
                let detail = |key: &str, extra: &[(&str, &str)]| {
                    let mut args = vec![("when", when.as_str())];
                    args.extend_from_slice(extra);
                    Some(get_string_with_args(locale, key, &args))
                };
                let (status, detail, retryable) = match &r.status {
                    DeliveryStatus::Queued => (
                        Status::Pending,
                        detail("delivery_status.detail_queued", &[]),
                        false,
                    ),
                    DeliveryStatus::Sent => (
                        Status::InProgress,
                        detail("delivery_status.detail_sent", &[]),
                        false,
                    ),
                    DeliveryStatus::Stored => (
                        Status::InProgress,
                        detail("delivery_status.detail_stored", &[]),
                        false,
                    ),
                    // ADR-057 amendment: Vauchi does not claim a contact's
                    // device received the update, only that the relay holds it.
                    DeliveryStatus::Delivered => (
                        Status::Success,
                        detail("delivery_status.detail_stored", &[]),
                        false,
                    ),
                    DeliveryStatus::Expired => (
                        Status::Warning,
                        detail("delivery_status.detail_expired", &[]),
                        true,
                    ),
                    DeliveryStatus::Failed { reason } => (
                        Status::Failed,
                        detail("delivery_status.detail_failed", &[("reason", reason)]),
                        true,
                    ),
                    _ => (
                        Status::Pending,
                        detail("delivery_status.detail_queued", &[]),
                        false,
                    ),
                };

                DeliveryItem {
                    message_id: r.message_id,
                    contact_id: r.recipient_id,
                    contact_name,
                    status,
                    detail,
                    retryable,
                }
            })
            .collect()
    }

    fn load_retry_entries(vauchi: &Vauchi) -> Vec<RetryEntry> {
        let now = vauchi.clock().unix_seconds();
        let entries = vauchi
            .storage()
            .retries()
            .get_all_retry_entries()
            .unwrap_or_default();

        let contacts: HashMap<String, String> = vauchi
            .list_contacts()
            .unwrap_or_default()
            .into_iter()
            .map(|c| (c.id().to_string(), c.display_name().to_string()))
            .collect();

        entries
            .into_iter()
            .map(|e| {
                let contact_name = contacts
                    .get(&e.recipient_id)
                    .cloned()
                    .unwrap_or_else(|| e.recipient_id.clone());
                let max_exceeded = e.is_max_attempts_exceeded();
                RetryEntry {
                    next_retry_in_secs: Some(e.next_retry.saturating_sub(now)),
                    message_id: e.message_id,
                    contact_id: e.recipient_id,
                    contact_name,
                    attempt: e.attempt,
                    max_attempts: e.max_attempts,
                    max_exceeded,
                }
            })
            .collect()
    }
}
