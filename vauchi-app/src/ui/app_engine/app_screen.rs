// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `AppScreen` — the navigable screen space and its id/parent/
//! presentation metadata. Pure data + lookups; no `AppEngine` state.

use serde::{Deserialize, Serialize};

/// Top-level screens in the application.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
pub enum AppScreen {
    Onboarding,
    GuidedOnboarding,
    MyInfo,
    Contacts,
    /// The contact list opened from My Card's "Preview as..." row. A row
    /// chosen here previews my card as that contact instead of opening
    /// them (private#858).
    ContactPicker,
    ContactDetail {
        contact_id: String,
    },
    ContactEdit {
        contact_id: String,
    },
    ContactVisibility {
        contact_id: String,
    },
    Exchange,
    Settings,
    /// Settings → Advanced sub-screen (M6 D6.1): network, delivery
    /// status, and emergency wipe, behind deliberate navigation.
    SettingsAdvanced,
    /// Settings → Appearance & Language sub-screen: theme, language
    /// and help-icon choices.
    SettingsAppearance,
    /// Settings → Accessibility sub-screen: motion and touch-target
    /// toggles.
    SettingsAccessibility,
    Help,
    Backup,
    Lock,
    DeviceLinking,
    DeviceManagement,
    DuressPin,
    /// Change-app-password form (Settings → Change Password).
    ChangePassword,
    DecoyContacts,
    /// Trusted contacts, message and Send for the emergency alert (ADR-036).
    EmergencyBroadcast,
    EmergencyShred,
    DeliveryStatus,
    Recovery,
    /// Helper-side recovery — vouch for a contact who lost their device.
    RecoveryHelp,
    /// ADR-089 2-of-3 local guardian recovery health and readiness.
    GuardianHealth,
    Groups,
    /// Owner-private tag management list (ADR-051).
    Tags,
    /// Named-place management list (ADR-051).
    Places,
    /// Tag→group promotion review (ADR-051).
    TagPromotion {
        tag_id: String,
    },
    GroupDetail {
        group_id: String,
    },
    Privacy,
    Support,
    FormDialog {
        dialog_type: crate::ui::form_dialog::FormDialogType,
    },
    MyInfoEntryDetail {
        field_id: String,
    },
    ContactDuplicates,
    ContactMerge {
        primary_name: String,
        primary_fields: Vec<String>,
        secondary_name: String,
        secondary_fields: Vec<String>,
    },
    VerifyFingerprint {
        contact_id: String,
    },
    ActivityLog,
    ArchivedContacts,
    DeviceReplacement,
    AvatarEditor,
    RecoveryClaimReview,
    /// Consent gate for an incoming `vauchi://exchange?...` deep link.
    /// Holds the parsed payload until the user grants or denies. Per
    /// `_private/docs/problems/2026-04-25-deeplink-consent-orchestrator`.
    DeepLinkConsent {
        payload: vauchi_core::exchange::link_mode::DeepLinkPayload,
    },
    /// Post-grant link-mode responder flow — drives the cycle thread
    /// through Polling / Retrieving until a contact is finalized.
    /// Per `_private/docs/problems/2026-04-27-deep-link-responder-flow`.
    DeepLinkResponder {
        payload: vauchi_core::exchange::link_mode::DeepLinkPayload,
    },
    /// Device-link join flow for a fresh device that has received a
    /// `DeviceLinkJoinInvitation` (QR scan, deep link, or pasted URL).
    /// Core parses the invitation, owns the responder machine, and
    /// navigates through name entry → confirmation code → adoption.
    DeviceLinkJoin {
        invitation_url: String,
    },
    /// Multi-stage face-to-face exchange.
    ///
    /// Renders the simultaneous bilateral QR + camera flow that
    /// `MobileMultiStageSession` drives via cycle-thread callbacks. The
    /// screen state mirrors `vauchi_core::exchange::ProtocolState`; the
    /// AppEngine bridge converts session listener callbacks into engine
    /// state mutations (see `multi_stage_exchange.rs` for the contract).
    ///
    /// `mode` carries the user's exchange-mode selection so the screen
    /// factory picks the right `MultiStageExchangeEngine` constructor
    /// (`new_hover` for `ExchangeMode::Hover`, `new_glance` for
    /// `ExchangeMode::Glance`). Pair 4 of
    /// `2026-04-28-pure-humble-ui-retire-native-screens` introduced
    /// the screen for Glance; Phase 1.E of
    /// `2026-05-11-hover-graduation-plan.md` added Hover and made the
    /// constructor mode-aware. Other modes (`Magic`, `Bump`, `Shake`,
    /// `Broadcast`, `TapHoverShake`, `Link`) continue to use the
    /// legacy `ExchangeStep::Qr`/`Ble`/`Link` sub-flows until their
    /// per-mode graduations land.
    MultiStageExchange {
        mode: vauchi_core::exchange::mode::ExchangeMode,
    },
    /// Link-mode **initiator** flow — generate a share URL, wait for the
    /// responder to open it, then retrieve + persist their card. The
    /// engine-owned `LinkInitiatorSession` (built on screen entry) drives
    /// the relay-escrow two-gate handshake; the `LinkExchangeEngine`
    /// renders the share-url / waiting / retrieving / terminal screens.
    /// Replaces the retired `ExchangeStep::Link` sub-flow (slice 32l
    /// Phase 3). Per
    /// `_private/docs/problems/2026-05-11-link-exchange-engine-graduation`.
    LinkExchange,
    /// BLE in-person exchange (Magic/Bump/Shake) — the dedicated
    /// `BleExchangeEngine` drives discovery → handshake → exchange →
    /// proximity from a pure ScreenModel. `mode` selects the proximity
    /// signal layer. Replaces the legacy `ExchangeStep::Ble` sub-flow.
    /// Per `2026-05-11-ble-exchange-engine-graduation`.
    BleExchange {
        mode: vauchi_core::exchange::mode::ExchangeMode,
    },
    /// NFC in-person exchange (TapTap) — the dedicated `NfcExchangeEngine`
    /// drives the Send/Receive role choice → 3-phase tap handshake from a pure
    /// ScreenModel. Replaces the legacy `ExchangeStep::NfcRoleSelection` +
    /// `ExchangeStep::Nfc` sub-flow. Per the exchange-engine graduation program.
    NfcExchange,
    /// Cable (USB / direct-TCP) exchange — the dedicated `DirectTransportEngine`
    /// owns a `new_usb` `ExchangeSession` and drives the two-phase card-exchange
    /// ceremony from a pure ScreenModel. Replaces the legacy
    /// `ExchangeStep::DirectTransport` sub-flow. Per
    /// `2026-05-11-direct-transport-engine-graduation`.
    DirectTransport,
}

impl AppScreen {
    /// Whether this screen is a navigation root — a top-level entry
    /// point where pressing back should exit the app rather than pop
    /// `nav_history`. Drives `AppEngine::can_go_back`.
    ///
    /// The set is `Onboarding` plus the five tab-bar destinations (see
    /// [`Self::nav_tab_id`]): the tab bar lands on them directly, and the
    /// Android Material norm is that tab roots are back-stoppers. Screens
    /// reached from a tab, such as Groups from Contacts, are not roots, so
    /// they offer Back (#534).
    pub fn is_root(&self) -> bool {
        matches!(
            self,
            Self::Onboarding
                | Self::GuidedOnboarding
                | Self::MyInfo
                | Self::Contacts
                | Self::Exchange
                | Self::DeviceManagement
                | Self::Settings
        )
    }

    /// The picker and the screens of an exchange it starts: the groups and
    /// name picked there hold until the app leaves these screens.
    pub(super) fn is_exchange_flow(&self) -> bool {
        matches!(
            self,
            Self::Exchange
                | Self::LinkExchange
                | Self::BleExchange { .. }
                | Self::MultiStageExchange { .. }
                | Self::NfcExchange
                | Self::DirectTransport
        )
    }

    /// Screens that hold an active peer, recovery hand-back, or device-link
    /// session. On an auth-mode change the app leaves these screens for
    /// [`Self::MyInfo`] with back history cleared instead of rebuilding them
    /// in place (owner decision 2026-12-06, vauchi/private#1536).
    pub fn is_session_screen(&self) -> bool {
        matches!(
            self,
            Self::LinkExchange
                | Self::DeepLinkResponder { .. }
                | Self::DeepLinkConsent { .. }
                | Self::BleExchange { .. }
                | Self::MultiStageExchange { .. }
                | Self::NfcExchange
                | Self::DirectTransport
                | Self::RecoveryHelp
                | Self::Recovery
                | Self::DeviceLinking
                | Self::DeviceLinkJoin { .. }
        )
    }

    /// Screens whose `AppScreen` variant carries embedded copies of profile
    /// text (names, field values, private notes) that rebuilding in place
    /// under another auth session would redisplay (vauchi/private#1538).
    pub(super) fn carries_profile_data(&self) -> bool {
        matches!(self, Self::ContactMerge { .. } | Self::FormDialog { .. })
    }

    /// Canonical navigation-level string ID for this screen.
    ///
    /// Used by CABI to convert between `AppScreen` and the string IDs
    /// that frontends pass to `navigate_to` / receive from `available_screens`.
    /// Exhaustive — adding a new variant without a mapping is a compile error.
    pub fn screen_id(&self) -> &'static str {
        match self {
            Self::Onboarding => "onboarding",
            Self::GuidedOnboarding => "guided_onboarding",
            Self::MyInfo => "my_info",
            Self::Contacts => "contacts",
            Self::ContactPicker => "contact_picker",
            Self::ContactDetail { .. } => "contact_detail",
            Self::ContactEdit { .. } => "contact_edit",
            Self::ContactVisibility { .. } => "contact_visibility",
            Self::Exchange => "exchange",
            Self::Settings => "settings",
            Self::SettingsAdvanced => "settings_advanced",
            Self::SettingsAppearance => "settings_appearance",
            Self::SettingsAccessibility => "settings_accessibility",
            Self::Help => "help",
            Self::Backup => "backup",
            Self::Lock => "lock",
            Self::DeviceLinking => "device_linking",
            Self::DeviceManagement => "device_management",
            Self::DuressPin => "duress_pin",
            Self::ChangePassword => "change_password",
            Self::DecoyContacts => "decoy_contacts",
            Self::EmergencyBroadcast => "emergency_broadcast",
            Self::EmergencyShred => "emergency_shred",
            Self::DeliveryStatus => "delivery_status",
            Self::Recovery => "recovery",
            Self::RecoveryHelp => "recovery_help",
            Self::GuardianHealth => "guardian_health",
            Self::Groups => "groups",
            Self::Tags => "tags",
            Self::Places => "places",
            Self::TagPromotion { .. } => "tag_promotion",
            Self::GroupDetail { .. } => "group_detail",
            Self::Privacy => "privacy",
            Self::Support => "support",
            Self::FormDialog { .. } => "form_dialog",
            Self::MyInfoEntryDetail { .. } => "entry_detail",
            Self::ContactDuplicates => "contact_duplicates",
            Self::ContactMerge { .. } => "contact_merge",
            Self::VerifyFingerprint { .. } => "verify_fingerprint",
            Self::ActivityLog => "activity_log",
            Self::ArchivedContacts => "archived_contacts",
            Self::DeviceReplacement => "device_replacement",
            Self::AvatarEditor => "avatar_editor",
            Self::RecoveryClaimReview => "recovery_claim_review",
            Self::DeepLinkConsent { .. } => "deep_link_consent",
            Self::DeepLinkResponder { .. } => "deep_link_responder",
            Self::DeviceLinkJoin { .. } => "device_link_join",
            Self::MultiStageExchange { .. } => "multi_stage_exchange",
            Self::LinkExchange => "link_exchange",
            Self::BleExchange { .. } => "ble_exchange",
            Self::NfcExchange => "nfc_exchange",
            Self::DirectTransport => "direct_transport",
        }
    }

    /// Parse a navigation-level screen ID string into an `AppScreen`.
    ///
    /// Only handles simple (non-parameterized) screens. Parameterized screens
    /// like `ContactDetail` require additional data and return `None`.
    /// The Settings screen and its sub-screens: the surfaces whose
    /// rows route through `intercept_settings_action` and whose
    /// toggles persist through `persist_settings_toggle`.
    pub fn is_settings_surface(&self) -> bool {
        matches!(
            self,
            Self::Settings
                | Self::SettingsAdvanced
                | Self::SettingsAppearance
                | Self::SettingsAccessibility
        )
    }

    /// Whether a shell may be sent to this screen. The emergency broadcast
    /// stays hidden while its alerts are not delivered (private#1509); direct
    /// `AppEngine::navigate_to` calls are not gated.
    pub fn is_offered_to_shells(&self) -> bool {
        !matches!(self, Self::EmergencyBroadcast)
            || vauchi_core::api::emergency::emergency_alerts_are_delivered()
    }

    /// `from_screen_id` for ids a shell sent: a screen not offered to shells
    /// resolves like an unknown id.
    pub fn from_shell_screen_id(id: &str) -> Option<Self> {
        Self::from_screen_id(id).filter(Self::is_offered_to_shells)
    }

    pub fn from_screen_id(id: &str) -> Option<Self> {
        Some(match id {
            "onboarding" => Self::Onboarding,
            "guided_onboarding" => Self::GuidedOnboarding,
            "home" | "my_info" => Self::MyInfo,
            "contacts" => Self::Contacts,
            "contact_picker" => Self::ContactPicker,
            "exchange" => Self::Exchange,
            "settings" => Self::Settings,
            "settings_advanced" => Self::SettingsAdvanced,
            "settings_appearance" => Self::SettingsAppearance,
            "settings_accessibility" => Self::SettingsAccessibility,
            "help" => Self::Help,
            "backup" => Self::Backup,
            "lock" => Self::Lock,
            "device_linking" => Self::DeviceLinking,
            "device_management" => Self::DeviceManagement,
            "duress_pin" => Self::DuressPin,
            "change_password" => Self::ChangePassword,
            "decoy_contacts" => Self::DecoyContacts,
            "emergency_broadcast" => Self::EmergencyBroadcast,
            "emergency_shred" => Self::EmergencyShred,
            "delivery_status" => Self::DeliveryStatus,
            "recovery" => Self::Recovery,
            "recovery_help" => Self::RecoveryHelp,
            "guardian_health" => Self::GuardianHealth,
            "groups" => Self::Groups,
            "tags" => Self::Tags,
            "places" => Self::Places,
            "privacy" => Self::Privacy,
            "support" => Self::Support,
            "contact_duplicates" => Self::ContactDuplicates,
            "activity_log" => Self::ActivityLog,
            "archived_contacts" => Self::ArchivedContacts,
            "device_replacement" => Self::DeviceReplacement,
            "avatar_editor" => Self::AvatarEditor,
            "recovery_claim_review" => Self::RecoveryClaimReview,
            // MultiStageExchange is parameterized ({ mode }) so it cannot
            // be constructed from the screen-id alone — falls through to
            // None like other parameterized screens (ContactDetail, etc.).
            _ => return None,
        })
    }
    /// The sidebar/tab this screen belongs to, if it is a sub-screen of
    /// a top-level tab. `None` for top-level tabs themselves and for
    /// transient/global screens (lock, onboarding, deep-link consent).
    /// Surfaced through `ScreenModel.parent_screen_id` per
    /// `2026-05-01-screen-id-metadata-in-core` G1; replaces
    /// `MapScreenToParentId`-style switch statements in frontends.
    pub fn parent_screen_id(&self) -> Option<&'static str> {
        match self {
            Self::MyInfoEntryDetail { .. } | Self::ContactPicker => Some("my_info"),
            Self::ContactDetail { .. }
            | Self::ContactEdit { .. }
            | Self::ContactVisibility { .. }
            | Self::ContactDuplicates
            | Self::ContactMerge { .. }
            | Self::ArchivedContacts
            | Self::VerifyFingerprint { .. } => Some("contacts"),
            Self::GroupDetail { .. } => Some("groups"),
            Self::Tags => Some("more"),
            Self::Places => Some("more"),
            Self::TagPromotion { .. } => Some("tags"),
            Self::RecoveryHelp | Self::RecoveryClaimReview | Self::GuardianHealth => {
                Some("recovery")
            }
            Self::GuidedOnboarding => Some("onboarding"),
            Self::DeviceLinking | Self::DeviceReplacement => Some("device_management"),
            Self::SettingsAdvanced | Self::SettingsAppearance | Self::SettingsAccessibility => {
                Some("settings")
            }
            _ => None,
        }
    }

    /// The bottom-nav tab that owns this screen, surfaced through
    /// `ScreenModel.nav_tab_id` so the mobile / TUI shells highlight the
    /// active tab without hand-maintaining a `match AppScreen -> tab
    /// index`. Returns one of the five primary destinations (`contacts` /
    /// `my_info` / `exchange` / `device_management` / `settings`), or
    /// `None` for pre-auth and transient overlay screens that show no
    /// bottom nav.
    ///
    /// Every arm must name a destination `AppEngine::primary_destinations`
    /// actually offers — a tab the shell never rendered is a highlight on
    /// nothing, with no error to say so. The old `groups` and `more` roots
    /// went away with that cut, so what used to bucket under More now
    /// resolves to whichever primary destination routes to it: the
    /// contact-book vocabularies to `contacts`, the rest to `settings`.
    ///
    /// Distinct from [`Self::parent_screen_id`], which stops at the
    /// immediate parent (`settings`, `recovery`, `tags`, `device_management`)
    /// for the *desktop sidebar* highlight — widening that to the tab would
    /// move the sidebar wrongly. This method instead resolves transitively
    /// to a destination root.
    ///
    /// Exhaustive — a new variant without a mapping is a compile error.
    pub fn nav_tab_id(&self) -> Option<String> {
        let tab = match self {
            // Pre-auth / transient overlays show no bottom nav — the shell
            // leaves the current highlight alone rather than force a tab.
            Self::Onboarding
            | Self::GuidedOnboarding
            | Self::Lock
            | Self::FormDialog { .. }
            | Self::DeepLinkConsent { .. }
            | Self::DeepLinkResponder { .. }
            | Self::DeviceLinkJoin { .. } => return None,
            Self::MyInfo
            | Self::MyInfoEntryDetail { .. }
            | Self::AvatarEditor
            | Self::ContactPicker => "my_info",
            Self::Contacts
            | Self::ContactDetail { .. }
            | Self::ContactEdit { .. }
            | Self::ContactVisibility { .. }
            | Self::ContactDuplicates
            | Self::ContactMerge { .. }
            | Self::ArchivedContacts
            | Self::VerifyFingerprint { .. } => "contacts",
            Self::Exchange
            | Self::MultiStageExchange { .. }
            | Self::LinkExchange
            | Self::BleExchange { .. }
            | Self::NfcExchange
            | Self::DirectTransport => "exchange",
            // The contact-book vocabularies are reached from the Contacts
            // screen, so that is the destination that stays selected while
            // the user is inside one.
            Self::Groups
            | Self::GroupDetail { .. }
            | Self::Tags
            | Self::Places
            | Self::TagPromotion { .. } => "contacts",
            Self::DeviceLinking | Self::DeviceManagement | Self::DeviceReplacement => {
                "device_management"
            }
            Self::Settings
            | Self::SettingsAdvanced
            | Self::SettingsAppearance
            | Self::SettingsAccessibility
            | Self::Help
            | Self::Backup
            | Self::DuressPin
            | Self::ChangePassword
            | Self::DecoyContacts
            | Self::EmergencyBroadcast
            | Self::EmergencyShred
            | Self::DeliveryStatus
            | Self::Recovery
            | Self::RecoveryHelp
            | Self::GuardianHealth
            | Self::RecoveryClaimReview
            | Self::Privacy
            | Self::Support
            | Self::ActivityLog => "settings",
        };
        Some(tab.to_string())
    }

    /// How the frontend should present this screen. Surfaced through
    /// `ScreenModel.presentation_kind` per
    /// `2026-05-01-screen-id-metadata-in-core` G2; replaces frontend-side
    /// substring checks (e.g. windows `screen_id == "form_dialog"`).
    pub fn presentation_kind(&self) -> crate::ui::screen::ScreenPresentationKind {
        use crate::ui::screen::ScreenPresentationKind;
        match self {
            Self::FormDialog { .. } => ScreenPresentationKind::Modal,
            _ => ScreenPresentationKind::Page,
        }
    }
}
