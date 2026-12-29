// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Core-driven UI types.
//!
//! Core describes what to render via ScreenModel and Component types.
//! Frontends implement a component library and ScreenRenderer.
//! User interactions flow back as UserAction.

mod action;
mod activity_log;
#[cfg(feature = "network-rustls")]
mod app_engine;
mod archived_contacts;
pub mod avatar_editor;
mod backup_recovery;
mod change_password;
mod channel;
mod component;
mod contact_detail;
mod contact_detail_guardian_group;
mod contact_detail_rules;
mod contact_edit;
mod contact_field_links;
pub(crate) mod contact_list;
mod contact_merge;
mod contact_visibility;
mod contextual_actions;
mod contextual_surface;
mod decoy_contacts;
mod deep_link_consent;
pub mod delivery;
mod demo_presentation;
mod device_link_join;
mod device_link_pin;
mod device_linking;
mod device_management;
mod device_replacement;
mod display_hint;
mod duplicate_detection;
mod duress_pin;
mod emergency_broadcast;
mod emergency_shred;
mod engine;
pub mod envelope_outline;
mod exchange;
mod fingerprint_verify;
mod form_dialog;
mod gdpr;
pub mod group_detail;
mod groups_list;
pub mod guardian_health;
pub mod guided_onboarding;
pub(crate) mod hardware_route;
mod help;
pub mod info_content;
#[cfg(feature = "network-rustls")]
pub mod invocation;
pub mod link_exchange;
mod link_responder;
mod lock_screen;
mod missed_background_run;
pub mod multi_stage_exchange;
mod multi_stage_status;
mod my_info;
mod my_info_entry_detail;
mod onboarding;
mod places_list;
mod prepared_surface;
mod presentation;
pub mod reciprocity_confirmer;
pub mod recovery_claim_review;
mod recovery_help;
mod recovery_passphrase_step;
mod recovery_restore;
mod recovery_status;
mod rejection;
pub mod render_context;
mod restorable_state;
pub mod root_device_join;
mod screen;
#[cfg(feature = "network-rustls")]
mod session_pin;
mod settings;
mod storage_lock;
mod support;
mod tag_promotion;
mod tags_list;
#[cfg(any(test, feature = "test-support"))]
pub mod testing;
pub use action::{
    ActionResult, ContactActionKind, DeviceLinkRole, PostOnboardingDestination, UserAction,
};
pub use activity_log::{ActivityLogEngine, ActivityLogItem};
#[cfg(feature = "content-updates")]
pub use app_engine::ContentRunOptions;
#[cfg(feature = "network-rustls")]
pub use app_engine::{AppEngine, AppPresentationError, AppScreen, SyncChromeStatus, TabLayout};
pub use archived_contacts::ArchivedContactsEngine;
pub use avatar_editor::AvatarEditorEngine;
pub use backup_recovery::{BackupLevel, BackupMode, BackupRecoveryEngine};
pub use change_password::ChangePasswordEngine;
pub use channel::{
    BackupFormSnapshot, BackupRecoveryUpdate, ContactDetailUpdate, ContactListUpdate,
    DeviceLinkJoinUpdate, DeviceLinkUpdate, DuressPinSetup, EngineOutput, EngineUpdate, FormInput,
    GdprChoice, GdprExportUpdate, GuardianHealthUpdate, HandBackTransfer, LinkExchangeUpdate,
    LinkResponderUpdate, MultiStageUpdate, MyInfoEntryDetailUpdate, OnboardingSnapshot,
    OnboardingUpdate, PendingBackup, RecoveryHelpUpdate, RecoveryUpdate,
};
pub use component::{
    A11y, AccessibilityRole, ActionListItem, Component, DropdownOption, Field, FieldRowAction,
    IndicatorKind, InfoItem, InputType, Item, ListItemAction, ListItemActionKind, PreviewVariant,
    QrMode, ScanQuality, Section, SettingsItem, SettingsItemKind, Status, TextStyle, ToggleItem,
    UiFieldVisibility, VisibilityMode, visibility_label,
};
pub use contact_detail::{
    ContactDetailEngine, ContactNotFoundEngine, ContactViewMode, DeliverySummary, SharedInfoView,
};
pub use contact_detail_guardian_group::GuardianGroupRow;
pub(crate) use contact_detail_guardian_group::{
    GUARDIAN_GROUP_CANCEL_LIST, guardian_group_components,
};
pub use contact_detail_rules::{
    ContactPlace, ContactTag, ReciprocityBannerKind, displayed_reciprocity,
    footer_action_id as contact_detail_footer_action_id, place_components, reciprocity_banner,
    show_recovery_trusted_indicator, show_verified_badge, tag_components, verify_button_visible,
};
pub use contact_edit::{ContactEditEngine, EditableContact};
pub use contact_list::{ContactListEngine, IndexedItem};
pub use contact_merge::{ContactMergeEngine, MergePreview};
pub use contact_visibility::ContactVisibilityEngine;
pub use contextual_actions::{
    ContextualActionCoordinator, ContextualActionCoordinatorError, ContextualActionTransition,
};
pub use contextual_surface::{ContextualSurface, ContextualSurfaceError, ContextualSurfaceRoute};
pub use decoy_contacts::{DecoyContactItem, DecoyContactsEngine};
pub use deep_link_consent::{
    ACTION_DENY as DEEP_LINK_ACTION_DENY, ACTION_GRANT as DEEP_LINK_ACTION_GRANT, ConsentDecision,
    DeepLinkConsentEngine,
};
pub use delivery::{DeliveryItem, DeliveryStatusEngine};
pub use demo_presentation::DemoPresentationEngine;
pub use storage_lock::{StorageLockPresentation, StorageLockReason, StorageLockStep};

mod presentation_contract_fixture;
mod screen_catalog_fixture;
pub use device_link_join::{
    CANCEL_ACTION_ID as DEVICE_LINK_CANCEL_ACTION_ID, DeviceLinkJoinEngine,
    JOIN_ACTION_ID as DEVICE_LINK_JOIN_ACTION_ID,
};
pub use device_linking::DeviceLinkingEngine;
pub use device_management::{DeviceListItem, DeviceManagementEngine};
pub use device_replacement::{CompletionOutcome, DeviceReplacementEngine, ReplacementRole};
pub use display_hint::DisplayHint;
pub use duplicate_detection::{DuplicateDetectionEngine, DuplicatePair};
pub use duress_pin::{DuressConfig, DuressPinEngine};
pub use emergency_broadcast::{EmergencyBroadcastEngine, TrustedContactChoice};
pub use emergency_shred::EmergencyShredEngine;
pub use engine::WorkflowEngine;
pub use envelope_outline::{command_outline, event_outline_json, outline_json};
pub use exchange::ble_engine::{
    ACTION_CANCEL as BLE_EXCHANGE_ACTION_CANCEL,
    ACTION_CONNECT_CODE as BLE_EXCHANGE_ACTION_CONNECT_CODE,
    ACTION_DONE as BLE_EXCHANGE_ACTION_DONE, ACTION_ENTER_CODE as BLE_EXCHANGE_ACTION_ENTER_CODE,
    ACTION_RETRY as BLE_EXCHANGE_ACTION_RETRY,
    ACTION_SWITCH_CAMERA as BLE_EXCHANGE_ACTION_SWITCH_CAMERA, BleExchangeEngine,
    GLANCE_CODE_INPUT_ID, GLANCE_SCAN_COMPONENT_ID,
};
pub use exchange::direct_engine::{
    ACTION_CANCEL as DIRECT_TRANSPORT_ACTION_CANCEL, ACTION_DONE as DIRECT_TRANSPORT_ACTION_DONE,
    ACTION_RETRY as DIRECT_TRANSPORT_ACTION_RETRY, DirectTransportEngine,
};
pub use exchange::nfc_engine::{
    ACTION_CANCEL as NFC_EXCHANGE_ACTION_CANCEL, ACTION_DONE as NFC_EXCHANGE_ACTION_DONE,
    ACTION_RETRY as NFC_EXCHANGE_ACTION_RETRY, NfcExchangeEngine, ROLE_RECEIVE as NFC_ROLE_RECEIVE,
    ROLE_SEND as NFC_ROLE_SEND,
};
pub use exchange::{ExchangeConfig, ExchangeEngine};
pub use fingerprint_verify::{FingerprintVerifyEngine, VerifyAction};
pub use form_dialog::{FormDialogEngine, FormDialogType};
pub use gdpr::{DataInventory, DeletionSummary, GdprEngine};
pub use group_detail::{GroupDetailEngine, GroupFieldVisibility};
pub use groups_list::{GroupInfo, GroupsEngine};
pub use guardian_health::{
    GUARDIAN_ADD_RELEASE_ACTION_ID, GUARDIAN_APPROVE_RELEASE_ACTION_ID, GUARDIAN_CANCEL_ACTION_ID,
    GUARDIAN_CANDIDATES_LIST_ID, GUARDIAN_CHALLENGE_INPUT_ID, GUARDIAN_COMPLETE_ROTATION_ACTION_ID,
    GUARDIAN_CONFIRM_DESIGNATION_ACTION_ID, GUARDIAN_DISPLAY_NAME_INPUT_ID,
    GUARDIAN_DONE_ROTATION_ACTION_ID, GUARDIAN_HELP_RELEASE_ACTION_ID,
    GUARDIAN_IDENTITY_ID_INPUT_ID, GUARDIAN_PENDING_RECOVERY_ACTIONS_ID, GUARDIAN_RELEASE_INPUT_ID,
    GUARDIAN_SAS_INPUT_ID, GUARDIAN_SETUP_ACTION_ID, GUARDIAN_SLOT_ACTIONS_ID,
    GUARDIAN_START_RECOVERY_ACTION_ID, GUARDIAN_UNCERTAIN_PINS_ACTIONS_ID,
    GUARDIAN_VERIFY_ACTION_ID, GuardianHealthEngine, build_guardian_health_screen,
};
pub use guided_onboarding::{
    GUIDED_DELIVERY_ACTIONS_ID, GUIDED_ENROLL_OFFERS_ACTION_ID, GUIDED_FINISH_ACTION_ID,
    GUIDED_OFFER_INPUT_IDS, GuidedOnboardingEngine, PAPER_ROOT_RECORDED_ACTION_ID,
};
pub use help::{HelpEngine, HelpItem};
pub use link_exchange::{
    ACTION_CANCEL as LINK_EXCHANGE_ACTION_CANCEL, ACTION_DONE as LINK_EXCHANGE_ACTION_DONE,
    ACTION_OPEN_PEER_LINK as LINK_EXCHANGE_ACTION_OPEN_PEER_LINK,
    ACTION_RETRY as LINK_EXCHANGE_ACTION_RETRY, ACTION_SHARE as LINK_EXCHANGE_ACTION_SHARE,
    LinkExchangeEngine,
};
pub use link_responder::{
    ACTION_CANCEL as LINK_RESPONDER_ACTION_CANCEL,
    ACTION_CONFIRM_CODE as LINK_RESPONDER_ACTION_CONFIRM_CODE,
    LINK_CODE_INPUT_ID as LINK_RESPONDER_CODE_INPUT_ID, LinkResponderEngine,
};
pub use lock_screen::{DEFAULT_LOCK_MAX_ATTEMPTS, LockScreenEngine, LockScreenWait};
pub use missed_background_run::record_missed_background_run;
pub use multi_stage_exchange::{
    CANCEL_ACTION_ID as MULTI_STAGE_CANCEL_ACTION_ID, DONE_ACTION_ID as MULTI_STAGE_DONE_ACTION_ID,
    GRANT_CAMERA_PERMISSION_ACTION_ID as MULTI_STAGE_GRANT_CAMERA_PERMISSION_ACTION_ID,
    MultiStageExchangeEngine, PEER_SCAN_COMPONENT_ID as MULTI_STAGE_PEER_SCAN_COMPONENT_ID,
    RECONNECT_ACCEPT_ACTION_ID as MULTI_STAGE_RECONNECT_ACCEPT_ACTION_ID,
    RECONNECT_DECLINE_ACTION_ID as MULTI_STAGE_RECONNECT_DECLINE_ACTION_ID,
    RETRY_ACTION_ID as MULTI_STAGE_RETRY_ACTION_ID, RepeatEnding, RepeatExchange,
    SWITCH_CAMERA_ACTION_ID as MULTI_STAGE_SWITCH_CAMERA_ACTION_ID,
};
pub use my_info::{MyInfoEngine, MyInfoGroupTab, MyInfoProgress, MyInfoViewMode, OwnFieldInfo};
pub use my_info_entry_detail::{EntryContactInfo, EntryViewerVia, MyInfoEntryDetailEngine};
pub use onboarding::{FieldSetup, GroupSetup, OnboardingData, OnboardingEngine};
pub use places_list::{PlaceSummary, PlacesEngine, UnnamedPlace};
pub use prepared_surface::{PreparedSurface, PreparedSurfaceError};
pub use presentation::{PresentationCoordinator, PresentationCoordinatorError, ReportedWindow};
pub use presentation_contract_fixture::presentation_contract_fixture_json;
pub use recovery_help::{ParsedClaimSummary, RecoveryHelpEngine};
pub use recovery_status::RecoveryEngine;
pub use render_context::RenderContext;
pub use screen::{
    ActionStyle, CURRENT_SCHEMA_VERSION, MAX_PINNED_ACTIONS, NativeWrapperHint, PinnedList,
    Progress, ScreenAction, ScreenLayout, ScreenModel, ScreenPresentationKind, TabInfo,
};
pub use screen_catalog_fixture::{
    ScreenCatalogEntry, ScreenCatalogFixture, screen_catalog_fixture_json,
};
#[cfg(feature = "network-rustls")]
pub use session_pin::{SESSION_PIN_SCREEN_ID, SessionPinEngine};
pub use settings::{DelayedFetching, SettingsConfig, SettingsEngine, SettingsMode};
pub use support::SupportEngine;
pub use tag_promotion::{PromotionField, TagPromotionEngine};
pub use tags_list::{TagSummary, TagsEngine};

/// Map a [`VauchiEvent`] to the screen IDs it invalidates.
///
/// This is the **single source of truth** for event→screen mapping.
/// All consumers (vauchi-platform, vauchi-cabi, linux-gtk, etc.) must call
/// this function rather than maintaining their own copy.
///
/// Returns an empty slice for events that don't affect any screen.
///
/// `VauchiEvent` is `#[non_exhaustive]` — unknown future variants return
/// an empty slice. When adding a new `VauchiEvent` variant, update this
/// function to include the relevant screen IDs.
#[cfg(feature = "network-rustls")]
pub fn affected_screens(event: &vauchi_core::api::VauchiEvent) -> Vec<&'static str> {
    use vauchi_core::api::VauchiEvent;

    match event {
        VauchiEvent::ContactAdded { .. }
        | VauchiEvent::ContactUpdated { .. }
        | VauchiEvent::ContactRemoved { .. }
        | VauchiEvent::ContactHidden { .. }
        | VauchiEvent::ContactUnhidden { .. }
        | VauchiEvent::ContactBlocked { .. }
        | VauchiEvent::ContactUnblocked { .. }
        | VauchiEvent::ContactSoftDeleted { .. }
        | VauchiEvent::ContactArchived { .. }
        | VauchiEvent::ContactUnarchived { .. }
        | VauchiEvent::ContactIgnored { .. }
        | VauchiEvent::ContactUnignored { .. } => {
            vec!["contacts", "contact_detail"]
        }
        VauchiEvent::OwnCardUpdated { .. } => vec!["my_info"],
        // Lifecycle chatter only — applied changes dispatch their own
        // precise per-item events (5d13a463), so "contacts" here would be
        // the retired pre-5d13a463 catch-all; keeping it would wipe live
        // list state (search/facets) on every background-sync tick now
        // that invalidate_screen rebuilds the current engine.
        VauchiEvent::SyncStateChanged { .. }
        | VauchiEvent::SyncProgress { .. }
        | VauchiEvent::LabelSyncCompleted { .. } => {
            // Sync screen retired (M4 S2); the chrome sync chip reflects
            // status via `sync_chrome_status`, updated in the sync handler
            // — not by invalidating a screen. Nothing to invalidate here.
            vec![]
        }
        VauchiEvent::MessageDelivered { .. }
        | VauchiEvent::MessageFailed { .. }
        | VauchiEvent::DeliveryStatusUpdate { .. }
        | VauchiEvent::PreExpiryWarning { .. } => {
            vec!["delivery_status"]
        }
        VauchiEvent::ConnectionStateChanged { .. }
        | VauchiEvent::RelayHealthChanged { .. }
        | VauchiEvent::RelayFailover { .. } => {
            // Sync screen retired (M4 S2); the chrome sync chip reflects
            // status via `sync_chrome_status`, updated in the sync handler
            // — not by invalidating a screen. Nothing to invalidate here.
            vec![]
        }
        VauchiEvent::IncomingUpdate { .. } => {
            vec!["contacts", "contact_detail"]
        }
        VauchiEvent::VisibilityChanged { .. } => {
            vec!["my_info", "contacts"]
        }
        VauchiEvent::EmergencyAlertReceived { .. } | VauchiEvent::EmergencyBroadcastSent { .. } => {
            vec!["contacts"]
        }
        VauchiEvent::ContentUpdated => {
            vec![
                "my_info",
                "contacts",
                "contact_detail",
                "exchange",
                "settings",
                "help",
            ]
        }
        VauchiEvent::DowngradeDetected { .. } | VauchiEvent::Error { .. } => vec![],
        // #[non_exhaustive] — unknown future variants don't invalidate screens.
        _ => vec![],
    }
}
