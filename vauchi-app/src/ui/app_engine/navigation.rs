// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Navigation methods for `AppEngine` — screen stack management, back-navigation.

use serde::{Deserialize, Serialize};

use super::AppEngine;
use super::AppScreen;
use crate::i18n::{Locale, get_string};
use crate::ui::screen::{ScreenModel, TabInfo};
use crate::ui::{OnboardingEngine, WorkflowEngine};

/// Form-factor lens for tab-resolution queries.
///
/// Sub-screens collapse differently on mobile (5 bottom tabs, with
/// everything else routed to More) vs desktop (14 first-class sidebar
/// items including Settings, Recovery, Help, Backup, etc.). Frontends
/// pass the layout matching their nav surface; core returns the
/// canonical parent for that layout.
///
/// `Mobile` matches the set returned by `tab_info(locale)`;
/// `Desktop` matches the set returned by `sidebar_items(locale)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TabLayout {
    Mobile,
    Desktop,
}

impl AppScreen {
    /// Returns the parent tab this screen belongs to, given the
    /// frontend's tab layout. `None` for transient overlays
    /// (`Lock`, `FormDialog`) that do not select any tab.
    ///
    /// Replaces per-frontend `screenIdPrefixToAppScreen` /
    /// `MapScreenToParentId` tables (§1D pure-renderer remediation in
    /// `_private/docs/problems/2026-04-16-frontend-pure-renderer-violations`).
    /// Exhaustive — adding a new variant without a mapping is a
    /// compile error, which is the forcing function we want here.
    pub fn parent_tab_for(&self, layout: TabLayout) -> Option<AppScreen> {
        // First reduce parameterized variants to their non-parameter
        // canonical form so the layout match has fewer arms.
        let canonical = match self {
            Self::ContactDetail { .. }
            | Self::ContactEdit { .. }
            | Self::ContactVisibility { .. }
            | Self::VerifyFingerprint { .. }
            | Self::ContactMerge { .. } => Self::Contacts,
            Self::ContactDuplicates | Self::ArchivedContacts => Self::Contacts,
            Self::MyInfoEntryDetail { .. } | Self::AvatarEditor | Self::ContactPicker => {
                Self::MyInfo
            }
            Self::GroupDetail { .. } => Self::Groups,
            Self::TagPromotion { .. } => Self::Tags,
            // Without this the Advanced sub-screen reduced to itself and
            // fell through to `None`, so the sidebar cleared its selection
            // on entry. `parent_screen_id` has always said `settings`.
            Self::SettingsAdvanced | Self::SettingsAppearance | Self::SettingsAccessibility => {
                Self::Settings
            }
            Self::RecoveryHelp | Self::RecoveryClaimReview | Self::GuardianHealth => Self::Recovery,
            Self::DeviceLinking | Self::DeviceReplacement => Self::DeviceManagement,
            Self::FormDialog { .. } => return None,
            Self::Lock => return None,
            // Deep-link consent + responder + device-link join are modal-shaped — no parent tab.
            Self::DeepLinkConsent { .. }
            | Self::DeepLinkResponder { .. }
            | Self::DeviceLinkJoin { .. } => return None,
            other => other.clone(),
        };

        // Both layouts resolve identically since the More overflow tab was
        // retired: every shell renders the same flat destination list, so
        // there is no longer a screen that is top-level on one and folded
        // away on the other. `TabLayout` is kept because it is on the
        // binding surface.
        let _ = layout;
        Some(match canonical {
            // Must mirror `AppEngine::primary_destinations` — this id is
            // handed to shells as a selection target, so naming a screen the
            // nav never rendered selects nothing at all.
            Self::MyInfo
            | Self::Contacts
            | Self::Exchange
            | Self::Settings
            | Self::DeviceManagement
            | Self::Onboarding
            | Self::GuidedOnboarding => canonical,
            // The contact-book vocabularies are reached from Contacts.
            Self::Groups | Self::Tags | Self::Places => Self::Contacts,
            // Everything else the nav demoted is reached from Settings.
            Self::Recovery
            | Self::Backup
            | Self::Privacy
            | Self::Support
            | Self::Help
            | Self::ActivityLog => Self::Settings,
            // Settings sub-flows collapse under Settings.
            Self::DuressPin
            | Self::ChangePassword
            | Self::EmergencyBroadcast
            | Self::EmergencyShred => Self::Settings,
            // Exchange-side sync indicator.
            Self::DeliveryStatus => Self::Exchange,
            // Multi-stage face-to-face exchange is an active sub-flow,
            // not a top-level destination.
            Self::MultiStageExchange { .. } => Self::Exchange,
            // Defensive default — should never trip thanks to the
            // canonical reduction above; kept so the match stays total
            // even if AppScreen grows.
            _ => return None,
        })
    }
}

impl AppEngine {
    pub fn navigate_to(&mut self, screen: AppScreen) -> ScreenModel {
        if self.refuses_while_locked(&screen) {
            return self.engine.current_screen();
        }
        // Clear stale undo data — PII should not linger after user-initiated navigation
        self.pending_field_undo = None;
        self.pending_contact_undo = None;
        // Push the current screen to nav history before switching
        self.nav_history.push(self.screen.clone());
        self.navigate_to_internal(screen)
    }

    /// Set the initial screen during frontend bootstrap **without**
    /// pushing the prior screen to nav history.
    ///
    /// `AppEngine::new` initializes `screen = AppScreen::Onboarding`
    /// when no identity exists. Frontends that detect identity at
    /// startup (TUI, iOS, Android) then need to swap to MyInfo / Lock /
    /// Contacts. Using `navigate_to` for that swap pollutes
    /// `nav_history` with a stale Onboarding entry, so the user's
    /// first `navigate_back` lands on Onboarding instead of the
    /// expected parent. This method is the bootstrap-only entry point.
    ///
    /// **Do not call this for user-driven navigation.** Use
    /// `navigate_to` for that.
    pub fn set_initial_screen(&mut self, screen: AppScreen) -> ScreenModel {
        self.navigate_to_internal(screen)
    }

    /// Resolve and apply the bootstrap screen from Core-owned state.
    ///
    /// Prefer this over `set_initial_screen` in shells. Choosing between
    /// onboarding, lock and the default landing screen is a navigation
    /// decision derived from domain state (identity presence, password
    /// enablement), and ADR-066 reserves those to Core — a shell that
    /// derives it must import `AppScreen`, which is retired from the shell
    /// boundary. The TUI did exactly that before this existed.
    pub fn bootstrap(&mut self) -> ScreenModel {
        let screen = if !self.vauchi().has_identity() {
            AppScreen::Onboarding
        } else if super::startup::password_guards_the_app(self.vauchi())
            && self.vauchi().auth_mode() == vauchi_core::api::AuthMode::Unauthenticated
        {
            AppScreen::Lock
        } else {
            self.default_screen()
        };
        self.set_initial_screen(screen)
    }

    /// Whether the app is sitting behind the password gate.
    ///
    /// Surface composition withholds every destination while this holds, and
    /// dispatch refuses `NavigateToTab`. Both consult this so the two guards
    /// cannot disagree about what "locked" means
    /// (`problems/2026-08-12-android-app-password-bypass`).
    pub(super) fn is_locked(&self) -> bool {
        self.session_locked
    }

    /// Whether a move to `screen` must be refused: the session is locked
    /// and the target is not the lock screen (vauchi/private#639).
    fn refuses_while_locked(&self, screen: &AppScreen) -> bool {
        self.session_locked && !matches!(screen, AppScreen::Lock)
    }

    /// Opens the session after the password or a biometric unlock without
    /// a duress PIN; the only way `session_locked` is cleared. The start-up
    /// work and the language and theme picked in Settings wait for the real
    /// profile: a duress session leaves them pending.
    pub(super) fn unlock_session(&mut self) {
        self.session_locked = false;
        if self.start_up_work_pending
            && self.vauchi.auth_mode() != vauchi_core::api::AuthMode::Duress
        {
            self.start_up_work_pending = false;
            // The pick kept in the vault could not be read while sealed.
            self.set_render_context(self.render_context.clone());
            super::startup::run_start_up_work(&self.vauchi);
        }
    }

    /// Locks the session; Core seals the profile until the next unlock.
    fn lock_session(&mut self) {
        self.session_locked = true;
        self.address_book_synced.clear();
        self.cancel_file_pick();
        super::startup::seal(&mut self.vauchi);
    }

    /// Navigate without pushing to history (used by back-navigation and completion routing).
    pub(super) fn navigate_to_internal(&mut self, screen: AppScreen) -> ScreenModel {
        self.end_sessions_from_another_auth_mode();
        if matches!(screen, AppScreen::Lock) {
            self.lock_session();
        } else if self.session_locked {
            return self.engine.current_screen();
        }
        self.pending_first_password = None;
        self.drop_pending_credential_change();
        // Refresh identity from storage if a sibling `Vauchi` instance
        // (e.g. `VauchiPlatform` on iOS/Android) wrote one to disk after
        // this AppEngine was constructed. Without this, screen builders
        // that read `vauchi.identity` directly (MyInfo, Contacts, etc.)
        // would still see `None` and render the unauthenticated/onboarding
        // variant — even after `has_identity()` correctly returned true
        // via the storage fallback. Idempotent.
        self.vauchi.refresh_identity_from_storage();
        self.retained_detail_screen = screen.parent_screen_id().is_some().then(|| screen.clone());

        if screen != self.screen {
            self.end_recovery_link_on_leaving();
        }
        // Swap in the new screen, get the old one back
        self.invalidate_file_pick_for_navigation(&screen);
        let old_screen = std::mem::replace(&mut self.screen, screen.clone());

        // A fresh attempt token per BLE exchange screen entry: the phones put
        // its prefix on the air, and a stable value would let a bystander
        // re-recognise this device across sightings (vauchi/private#726).
        // Glance replaces it below with the one its QR implies.
        if old_screen != screen && matches!(screen, AppScreen::BleExchange { .. }) {
            self.ble_attempt_token = vauchi_core::exchange::fresh_attempt_token();
        }

        // Glance's one-sided QR must exist BEFORE `create_engine` builds the
        // engine that renders it — the post-build lifecycle sync below runs too
        // late. Generate it ONCE on entry (a stable nonce for the whole attempt;
        // `BleExchange` is not cacheable, so each entry rebuilds).
        if old_screen != screen
            && let AppScreen::BleExchange { mode } = &screen
            && *mode == vauchi_core::exchange::mode::ExchangeMode::Glance
        {
            self.glance_display_qr = self.begin_glance_display();
        }

        // Build or restore the engine for the new screen.
        // Pass preview_as_contact so MyInfo is built in PreviewAs mode when active.
        let preview_as = self.preview_as_contact.as_deref();
        let new_engine = if screen == AppScreen::GuidedOnboarding {
            if let Some(pending) = self.pending_root_onboarding.as_ref() {
                Box::new(crate::ui::GuidedOnboardingEngine::new(
                    &pending.setup,
                    pending.destination.clone(),
                )) as Box<dyn WorkflowEngine>
            } else if let Ok(Some(record)) = self.vauchi.load_pending_root_recovery_setup() {
                let paper_root = record.paper_root();
                Box::new(crate::ui::GuidedOnboardingEngine::from_pending_setup(
                    &record.identity_id,
                    &paper_root,
                    crate::ui::PostOnboardingDestination::MainScreen,
                )) as Box<dyn WorkflowEngine>
            } else {
                Box::new(OnboardingEngine::new())
            }
        } else {
            self.engine_cache.remove(&screen).unwrap_or_else(|| {
                Self::create_engine(
                    &self.vauchi,
                    &screen,
                    preview_as,
                    &self.device_capabilities,
                    &self.transport_readiness,
                    &self.render_context,
                    &self.pending_exchange_groups,
                    self.glance_display_qr.as_deref(),
                    &self.ble_attempt_token,
                    self.guardian_designation_offered,
                )
            })
        };

        // Swap in the new engine, get the old one back
        let mut old_engine = std::mem::replace(&mut self.engine, new_engine);
        // A cached recovery engine keeps what was typed, but who is still
        // waiting for the rekey changes with time and syncs (#796).
        if screen == AppScreen::Recovery {
            self.engine.apply_update(crate::ui::EngineUpdate::Recovery(
                crate::ui::RecoveryUpdate::RekeyWaiting(
                    super::screens_security::rekey_waiting_rows(&self.vauchi),
                ),
            ));
        }

        // Entering the Exchange screen afresh starts a new legacy-QR exchange:
        // clear the persist-at-Complete guard so the next completion persists.
        // Sub-steps (mode → group → field preview) stay under `Exchange`, so
        // this only fires on a genuine (re)entry, never mid-flow
        // (2026-06-04-exchange-terminal-screens).
        if old_screen != screen && matches!(screen, AppScreen::Exchange) {
            self.legacy_exchange_persisted = None;
        }
        self.drop_exchange_choice_on_leaving(&screen);

        // Phase 2b: drive screen-presentation lifecycle hooks. The
        // outgoing engine emits its exit `Command`s (e.g. restore
        // brightness), then the incoming engine emits its entry
        // `Command`s (e.g. dim brightness for QR contrast). Both
        // accumulate in the AppEngine's `pending_commands` queue
        // which the frontend drains via `drain_pending_commands()`.
        // Same-screen swaps (which happen e.g. when an engine cache
        // miss rebuilds the same screen) skip both hooks — the
        // platform state should not flap.
        if old_screen != screen {
            self.pending_commands.extend(old_engine.screen_exited());
            self.pending_commands.extend(self.engine.screen_entered());
            // Slice 32l Phase 2: build / drop the engine-owned link-mode
            // responder machine on entry / exit of the responder screen.
            // Its initial deposit commands ride out on the same drain.
            self.sync_link_responder_lifecycle(&old_screen, &screen);
            // Slice 32l Phase 3: build / drop the engine-owned link-mode
            // initiator machine on entry / exit of the LinkExchange screen.
            self.sync_link_initiator_lifecycle(&old_screen, &screen);
            // Slice 32l T3.1b: build / drop the engine-owned device-link
            // initiator machine on entry / exit of the DeviceLinking screen.
            #[cfg(all(feature = "network-http", feature = "storage"))]
            self.sync_device_link_lifecycle(&old_screen, &screen);
            // M5 B3 Slice 3: tear down the engine-owned device-link join
            // (responder) machine on exit of the DeviceLinkJoin screen.
            #[cfg(all(feature = "network-http", feature = "storage"))]
            if matches!(old_screen, AppScreen::GuardianHealth)
                && screen != AppScreen::GuardianHealth
            {
                self.pending_guardian_enrollment = None;
            }
            self.sync_device_link_responder_lifecycle(&old_screen, &screen);
            // Slice 32m T1.2b: build / drop the engine-owned multi-stage
            // machine on entry / exit of the MultiStageExchange screen.
            // T1.2c removes the parallel cycle-thread bridge in
            // PlatformAppEngine to avoid double-driving the engine on
            // mobile.
            self.sync_multi_stage_lifecycle(&old_screen, &screen);
            // BLE/Magic completion P2: tear down the engine-owned BLE
            // handshake machine on exit of the BleExchange screen (the
            // session is built lazily on peer discovery, not on entry,
            // because its initiator/responder role is unknown until the
            // tiebreak tokens are compared).
            self.sync_ble_handshake_lifecycle(&old_screen, &screen);
        }

        // Cache the old engine if its screen is cacheable
        if Self::is_cacheable(&old_screen) {
            self.engine_cache.insert(old_screen, old_engine);
        }

        // Decorate the inner engine's screen for the wire (Tier-0 (c)
        // canonical `screen_id` stamp + parent_screen_id/presentation_kind)
        // so the direct `navigate_to` / `navigate_back` / `set_initial_screen`
        // returns — which CABI/UniFFI frontends read — agree with
        // `current_screen()`. Idempotent: the route_result path re-decorates
        // via `apply_update_overlay_to_result`.
        self.apply_screen_id_metadata(self.engine.current_screen())
    }

    pub(super) fn activate_surface_engine(&mut self, screen: AppScreen) {
        self.end_sessions_from_another_auth_mode();
        if self.screen == screen || self.refuses_while_locked(&screen) {
            return;
        }
        self.invalidate_file_pick_for_navigation(&screen);
        if matches!(screen, AppScreen::Lock) {
            self.lock_session();
        }
        self.drop_pending_credential_change();
        let new_engine = self.engine_cache.remove(&screen).unwrap_or_else(|| {
            Self::create_engine(
                &self.vauchi,
                &screen,
                self.preview_as_contact.as_deref(),
                &self.device_capabilities,
                &self.transport_readiness,
                &self.render_context,
                &self.pending_exchange_groups,
                self.glance_display_qr.as_deref(),
                &self.ble_attempt_token,
                self.guardian_designation_offered,
            )
        });
        let old_screen = std::mem::replace(&mut self.screen, screen);
        let old_engine = std::mem::replace(&mut self.engine, new_engine);
        let entered = self.screen.clone();
        self.drop_exchange_choice_on_leaving(&entered);
        if Self::is_cacheable(&old_screen) {
            self.engine_cache.insert(old_screen, old_engine);
        }
    }

    /// The groups and name picked for an exchange belong to it: entering a
    /// screen outside the exchange flow drops them, so an exchange started
    /// later without the picker shares no group picked before.
    fn drop_exchange_choice_on_leaving(&mut self, entered: &AppScreen) {
        if !entered.is_exchange_flow() {
            self.pending_exchange_groups.clear();
            self.pending_exchange_display_name = None;
        }
    }

    /// Navigate back using the history stack. Falls back to Home if empty.
    ///
    /// The active engine gets first refusal: engines that host a
    /// multi-step flow under a single `AppScreen` (the exchange flow)
    /// rewind one internal step here, keeping the *same* engine instance
    /// and re-rendering it. Only when the engine reports it is at its
    /// root step do we pop the AppScreen `nav_history`. Without this, a
    /// BACK from an exchange sub-step would tear down the whole Exchange
    /// screen instead of stepping back to mode selection.
    pub fn navigate_back(&mut self) -> ScreenModel {
        if self.reset_guided_onboarding() {
            return self.engine.current_screen();
        }
        // Refused here as well as in `can_go_back`, so a caller that skips
        // the check still cannot pop past the lock (vauchi/private#639).
        if self.is_locked() {
            return self.engine.current_screen();
        }
        if self.end_sessions_from_another_auth_mode()
            == super::auth_mode_sessions::AuthModeChange::LeftSessionScreen
        {
            return self.apply_screen_id_metadata(self.engine.current_screen());
        }
        self.pending_first_password = None;
        self.drop_pending_credential_change();
        if self.engine.navigate_back_within() {
            // Re-decorate the same engine's screen exactly as
            // `navigate_to_internal` does for its final return, so the
            // `screen_id` / parent metadata stays consistent. No engine
            // rebuild, no `nav_history` mutation, no lifecycle hooks.
            return self.apply_screen_id_metadata(self.engine.current_screen());
        }
        let target = self.nav_history.pop().unwrap_or(AppScreen::MyInfo);
        self.navigate_to_internal(target)
    }

    /// Whether the user should be offered a back affordance from the
    /// current screen.
    ///
    /// Frontends query this for their back affordance / `BackHandler`
    /// instead of inferring "is this a core-driven screen?" from a
    /// frontend-side screen-id map (ADR-043: no constructed nav targets).
    ///
    /// The rule is a property of the current screen, not just history:
    /// declared roots (`AppScreen::is_root`) are back-stoppers — back at
    /// a root must exit, not pop `nav_history`. This makes the
    /// post-onboarding handoff safe (crumbs left in history at MyInfo
    /// don't produce a phantom back arrow) without mutating history,
    /// so `navigate_back` itself remains unchanged.
    pub fn can_go_back(&self) -> bool {
        // The lock screen is a back-stopper: locking pushes the screen it
        // covers onto `nav_history`, so popping it returned there without
        // the password (vauchi/private#639).
        if self.is_locked() {
            return false;
        }
        // Engine-internal step history (exchange sub-flow) makes BACK
        // available even at an AppScreen root: the flow lives under one
        // screen but carries its own back-stack.
        self.engine.can_navigate_back_within()
            || (!self.screen.is_root() && !self.nav_history.is_empty())
    }

    /// Screens that should never be cached — always start fresh.
    /// Onboarding IS cacheable: user navigates to FormDialog (add field)
    /// and back, must return to their current step with accumulated data.
    ///
    /// `DirectTransport`, `BleExchange`, `NfcExchange` and
    /// `MultiStageExchange` are excluded: each owns a live hardware
    /// exchange engine with a `tick`-driven stall deadline stamped at
    /// construction / step entry. Caching one across a navigate-away
    /// would carry a stale timestamp and fire a spurious timeout on
    /// return; a fresh engine restarts the handshake cleanly (hardware
    /// can't be paused)
    /// (2026-06-11-exchange-waits-forever-without-capabilities).
    /// `MultiStageExchange` additionally latches `cancelled` on Cancel,
    /// so a cached engine revives as an un-repaintable zombie frozen on
    /// its mid-transfer chrome
    /// (2026-07-02-multistage-zombie-engine-across-mode-reentry).
    /// `ContactEdit` is a form like `FormDialog`: a cached engine would
    /// reopen on the last visit's draft and its Save/Discard exit instead
    /// of what is stored (#451).
    /// `Privacy` holds a verified export: a cached engine reopened on the
    /// format choice without asking again, for whoever picked the phone up
    /// later (#750).
    fn is_cacheable(screen: &AppScreen) -> bool {
        !matches!(
            screen,
            AppScreen::Lock
                // Rebuilt on entry, so the contact-list cache invalidations
                // need not know the picker exists.
                | AppScreen::ContactPicker
                | AppScreen::Privacy
                | AppScreen::FormDialog { .. }
                | AppScreen::ContactEdit { .. }
                | AppScreen::DeepLinkConsent { .. }
                | AppScreen::DeepLinkResponder { .. }
                | AppScreen::DeviceLinkJoin { .. }
                | AppScreen::DirectTransport
                | AppScreen::BleExchange { .. }
                | AppScreen::NfcExchange
                | AppScreen::MultiStageExchange { .. }
                // Its exchange is dropped on exit; a kept screen would show
                // that exchange's link over the next one.
                | AppScreen::LinkExchange
                | AppScreen::GuidedOnboarding
        )
    }

    /// Drops cached engines that copied the group list when they were
    /// built. Exchange stays cached across tab switches, so without this a
    /// group created, renamed or deleted meanwhile never reaches its group
    /// choices until the app restarts (#653).
    pub(super) fn evict_group_snapshots(&mut self) {
        self.engine_cache.remove(&AppScreen::Exchange);
    }

    /// Invalidates a cached engine for a specific screen.
    /// Next navigation to this screen will create a fresh engine.
    /// When the invalidated screen IS the current one, the live engine is
    /// rebuilt too — eviction alone would leave the user parked on a stale
    /// snapshot until a navigate-away-and-back round trip
    /// (2026-07-01-android-contacts-list-stale-after-mutation).
    pub fn invalidate_screen(&mut self, screen: &AppScreen) {
        self.engine_cache.remove(screen);
        if *screen == self.screen {
            self.rebuild_current_engine();
        }
    }

    /// The one way the live engine is rebuilt in place, whatever asked for
    /// it: an invalidation, content applied in the background, or a new
    /// language. A screen holding unsaved input or a live machine keeps its
    /// engine and only takes the current language; any other is built
    /// again. The revision moves only when the fields change, so a late
    /// event for fields that are gone is dropped as stale, and a kept page
    /// keeps its keyboard (vauchi/private#1339, #821).
    pub(super) fn rebuild_current_engine(&mut self) {
        let before = self.projected_visible_surface();
        if Self::holds_live_machine_state(&self.screen) || Self::holds_unsaved_input(&self.screen) {
            let _ = self.engine.apply_update(crate::ui::EngineUpdate::Locale(
                self.render_context.resolved_locale(),
            ));
        } else {
            self.engine = Self::create_engine(
                &self.vauchi,
                &self.screen,
                self.preview_as_contact.as_deref(),
                &self.device_capabilities,
                &self.transport_readiness,
                &self.render_context,
                &self.pending_exchange_groups,
                self.glance_display_qr.as_deref(),
                &self.ble_attempt_token,
                self.guardian_designation_offered,
            );
        }
        if let Err(error) = self.renew_revision_unless_bindings_kept(before.as_ref()) {
            tracing::warn!(?error, "rebuilt screen keeps its revision");
        }
    }

    /// Screens whose engine holds state advanced by a background machine
    /// rather than derived from storage.
    ///
    /// Rebuilding one discards the transition the invalidation was fired to
    /// publish. The device-link poll tick pushes `QrReady` into the cached
    /// engine and fires invalidation so the shell re-reads it; the shell
    /// echoes `PresentationInvalidated`, and rebuilding here reset the
    /// engine to its default `QrPending`. Linking therefore sat on
    /// "Generating link..." forever while Core held a valid QR — observed on
    /// a Pixel 3a with `applied=true screen_id=link_waiting` followed 20ms
    /// later by `screen_id=link_qr_pending`.
    ///
    /// These are the same screens `poll_tick_invalidation_targets` re-fetches
    /// on every wakeup: needing the re-fetch and surviving it are two halves
    /// of the same property.
    fn holds_live_machine_state(screen: &AppScreen) -> bool {
        matches!(
            screen,
            AppScreen::DeviceLinking
                | AppScreen::DeviceLinkJoin { .. }
                | AppScreen::LinkExchange
                | AppScreen::DeepLinkResponder { .. }
                | AppScreen::MultiStageExchange { .. }
                | AppScreen::BleExchange { .. }
                | AppScreen::NfcExchange
                | AppScreen::DirectTransport
        )
    }

    /// Form screens whose engine holds what the user typed and has not
    /// saved yet.
    ///
    /// A background sync that reports a delivery invalidates every screen,
    /// and rebuilding an open form from storage put the stored value back
    /// under the user's hands: Save then wrote the old one (#799). A form
    /// is left by Save or Back, both of which reload what it edits. The
    /// password and duress PIN setups lost their input the same way, the
    /// duress one falling back to its overview mid-setup.
    ///
    /// Onboarding holds the step and the name typed so far: a language
    /// catalogue arriving mid-way sent the person back to Welcome
    /// (vauchi/private#821, #1339).
    fn holds_unsaved_input(screen: &AppScreen) -> bool {
        matches!(
            screen,
            AppScreen::Onboarding
                | AppScreen::GuidedOnboarding
                | AppScreen::FormDialog { .. }
                | AppScreen::ContactEdit { .. }
                | AppScreen::ChangePassword
                | AppScreen::DuressPin
        )
    }

    /// Invalidates all cached engines. Use after bulk mutations.
    /// Rebuilds the live current engine too, same as `invalidate_screen`.
    ///
    /// A rebuilt engine may stand on another step (onboarding starts again
    /// at Welcome), so the revision moves with the fields: a late event for
    /// the step just left is then dropped as stale, not refused as unknown
    /// (vauchi/private#1339).
    pub fn invalidate_all(&mut self) {
        self.engine_cache.clear();
        self.rebuild_current_engine();
    }

    /// Returns the default landing screen.
    /// Onboarding when no identity, Contacts when >=1 contact, MyInfo otherwise.
    pub fn default_screen(&self) -> AppScreen {
        if !self.vauchi.has_identity() {
            return AppScreen::Onboarding;
        }
        let has_contacts = self
            .vauchi
            .list_contacts()
            .map(|c| !c.is_empty())
            .unwrap_or(false);
        if has_contacts {
            AppScreen::Contacts
        } else {
            AppScreen::MyInfo
        }
    }

    /// Every screen reachable as a top-level destination.
    ///
    /// Wider than [`Self::primary_destinations`], which is what the nav
    /// actually offers: the difference is the set demoted into Settings.
    /// Kept as the full set because it is what
    /// `nav_primary_destinations_tests` subtracts from to derive the
    /// demoted screens — a screen added here without a Settings row fails
    /// that test rather than shipping orphaned.
    pub fn available_screens(&self) -> Vec<AppScreen> {
        if !self.vauchi.has_identity() {
            return vec![AppScreen::Onboarding];
        }
        vec![
            AppScreen::MyInfo,
            AppScreen::Contacts,
            AppScreen::Exchange,
            AppScreen::Groups,
            AppScreen::Settings,
            AppScreen::Recovery,
            AppScreen::DeviceManagement,
            AppScreen::Backup,
            AppScreen::Privacy,
            AppScreen::Support,
            AppScreen::Help,
            AppScreen::ActivityLog,
            AppScreen::Tags,
            AppScreen::Places,
        ]
    }

    /// The destinations the navigation offers.
    ///
    /// Deliberately **not** [`Self::available_screens`]. Mapping the nav
    /// over the full set rendered fourteen identical pills in which a
    /// daily destination looked exactly like a rare and destructive one —
    /// ten-plus of them on a phone. Five destinations: the daily pair
    /// (Contacts, My Card) around the primary action (Exchange), then the
    /// two the user administers rather than uses (Devices, Settings).
    ///
    /// Everything demoted from here keeps a Settings row as its route;
    /// `nav_primary_destinations_tests` derives that demoted set from
    /// these two methods and taps every one of those rows, so cutting the
    /// nav cannot silently orphan a screen.
    pub fn primary_destinations(&self) -> Vec<AppScreen> {
        if !self.vauchi.has_identity() {
            return vec![AppScreen::Onboarding];
        }
        vec![
            AppScreen::Contacts,
            AppScreen::MyInfo,
            AppScreen::Exchange,
            AppScreen::DeviceManagement,
            AppScreen::Settings,
        ]
    }

    /// Returns metadata for the mobile bottom-tab bar — every screen in
    /// [`Self::primary_destinations`] after identity creation, just
    /// Onboarding before. Labels resolve via `i18n::get_string(locale,
    /// "nav.*")` with English fallback.
    ///
    /// Identical to [`Self::sidebar_items`] since the More overflow tab was
    /// retired; both names are kept because both are on the binding surface.
    ///
    /// Frontends render the returned `TabInfo` directly — no local
    /// screen-to-tab map or label lookup needed.
    pub fn tab_info(&self, locale: Locale) -> Vec<TabInfo> {
        self.primary_destinations()
            .into_iter()
            .map(|screen| Self::tab_info_for(screen, locale))
            .collect()
    }

    /// Returns metadata for a desktop sidebar — every screen in
    /// [`Self::primary_destinations`], which is the same list
    /// [`Self::tab_info`] returns. Labels resolve via
    /// `i18n::get_string(locale, "nav.*")`.
    ///
    /// Used by linux-gtk, linux-qt, Windows, macOS sidebars so those
    /// frontends can stop maintaining their own `AppScreen`-to-label
    /// match tables (§6 pure-renderer remediation).
    pub fn sidebar_items(&self, locale: Locale) -> Vec<TabInfo> {
        self.primary_destinations()
            .into_iter()
            .map(|s| Self::tab_info_for(s, locale))
            .collect()
    }

    /// Returns the canonical screen-id of the parent tab the active
    /// screen belongs to, or `None` for transient overlays (`Lock`,
    /// `FormDialog`). The id matches one of the `id` values returned
    /// by `tab_info` (mobile) / `sidebar_items` (desktop) for the
    /// same layout, so frontends can use it directly to drive sidebar
    /// or bottom-tab selection state.
    ///
    /// Replaces per-frontend `screenIdPrefixToAppScreen` /
    /// `MapScreenToParentId` tables (§1D pure-renderer remediation).
    pub fn current_tab_id(&self, layout: TabLayout) -> Option<&'static str> {
        self.screen.parent_tab_for(layout).map(|s| s.screen_id())
    }

    /// The locale key, SF Symbol, and hardcoded English label for a
    /// screen. Split out from [`Self::tab_info_for`] so tests can assert
    /// every key still resolves: `tab_info_for` masks a missing key with
    /// `fallback`, which hides a renamed key in English and silently
    /// drops the translation everywhere else.
    fn tab_metadata(screen: &AppScreen) -> (&'static str, &'static str, &'static str) {
        match screen {
            AppScreen::MyInfo => ("nav.my_card", "person.crop.rectangle", "My Card"),
            AppScreen::Contacts => ("nav.contacts", "person.2", "Contacts"),
            AppScreen::Exchange => ("nav.exchange", "qrcode", "Exchange"),
            AppScreen::Groups => ("nav.groups", "folder", "Groups"),
            AppScreen::Tags => ("more.tags", "tag", "Tags"),
            AppScreen::Places => ("more.places", "mappin.and.ellipse", "Places"),
            AppScreen::Onboarding => ("nav.onboarding", "person.badge.plus", "Welcome"),
            AppScreen::Settings => ("nav.settings", "gearshape", "Settings"),
            AppScreen::Help => ("nav.help", "questionmark.circle", "Help"),
            AppScreen::Recovery => ("nav.recovery", "key.horizontal", "Recovery"),
            AppScreen::DeviceManagement => ("nav.devices", "laptopcomputer", "Devices"),
            AppScreen::Backup => ("nav.backup", "externaldrive", "Backup"),
            AppScreen::Privacy => ("nav.privacy", "hand.raised", "Privacy"),
            AppScreen::Support => ("nav.support", "bubble.left.and.bubble.right", "Support"),
            AppScreen::ActivityLog => ("nav.activity", "list.bullet.rectangle", "Activity"),
            _ => ("nav.home", "house", "Home"),
        }
    }

    /// Resolve a `TabInfo` for a single `AppScreen`: looks up the
    /// localized label, returns the SF Symbol icon name, and produces
    /// a zero badge count (callers can overlay badge counts separately).
    fn tab_info_for(screen: AppScreen, locale: Locale) -> TabInfo {
        let (key, icon, fallback) = Self::tab_metadata(&screen);
        // `get_string` returns the sentinel "Missing: <key>" when the key
        // is absent from both the requested locale and the English
        // fallback; fall back to the hardcoded English label so UIs
        // never display the sentinel.
        let label = get_string(locale, key);
        let label = if label.starts_with("Missing:") {
            fallback.to_string()
        } else {
            label
        };
        TabInfo {
            id: screen.screen_id().to_string(),
            action_id: screen.screen_id().to_string(),
            label,
            icon: icon.to_string(),
            badge_count: 0,
        }
    }
}

// INLINE_TEST_REQUIRED: asserts on the private tab_metadata table, which has
// no public accessor, and drives activate_surface_engine directly: while
// locked only the lock surface is presented, so no event reaches its guard
// (vauchi/private#639).
#[cfg(test)]
mod tests {
    use super::*;
    use vauchi_core::api::Vauchi;

    /// Defence in depth for the session lock: should a stale surface ever
    /// stay active, switching to it must not leave the lock screen.
    // @internal
    #[test]
    fn a_locked_session_refuses_a_surface_engine_switch() {
        let mut vauchi = Vauchi::in_memory().unwrap();
        vauchi.create_identity("Alice").unwrap();
        vauchi.setup_app_password("pass1234").unwrap();
        let mut engine = AppEngine::new(vauchi);
        assert!(engine.is_locked(), "precondition: starts locked");

        engine.activate_surface_engine(AppScreen::Settings);

        assert_eq!(engine.screen, AppScreen::Lock);
        assert!(engine.is_locked());
    }

    /// Activating the lock surface locks the session, so "locked" never
    /// depends on how the lock screen was reached.
    // @internal
    #[test]
    fn activating_the_lock_surface_locks_the_session() {
        let mut vauchi = Vauchi::in_memory().unwrap();
        vauchi.create_identity("Alice").unwrap();
        let mut engine = AppEngine::new(vauchi);
        assert!(!engine.is_locked(), "precondition: no password, unlocked");

        engine.activate_surface_engine(AppScreen::Lock);

        assert!(engine.is_locked());
    }

    /// Every screen `tab_metadata` names a key for, so the test covers the
    /// whole table rather than the handful of screens a tab bar shows.
    const SCREENS_WITH_NAV_LABELS: &[AppScreen] = &[
        AppScreen::MyInfo,
        AppScreen::Contacts,
        AppScreen::Exchange,
        AppScreen::Groups,
        AppScreen::Onboarding,
        AppScreen::Settings,
        AppScreen::Help,
        AppScreen::Recovery,
        AppScreen::DeviceManagement,
        AppScreen::Backup,
        AppScreen::Privacy,
        AppScreen::Support,
        AppScreen::ActivityLog,
    ];

    /// A renamed key in the catalogue leaves `tab_info_for` serving its
    /// hardcoded English fallback, which reads as correct in English and
    /// drops the translation in every other locale. Assert on the key
    /// resolving, because the label cannot tell the two cases apart.
    // @internal
    #[test]
    fn every_nav_label_key_resolves_in_the_catalogue() {
        let unresolved: Vec<&str> = SCREENS_WITH_NAV_LABELS
            .iter()
            .map(|screen| AppEngine::tab_metadata(screen).0)
            .filter(|key| get_string(Locale::ENGLISH, key).starts_with("Missing:"))
            .collect();

        assert!(
            unresolved.is_empty(),
            "nav label keys absent from the locale catalogue: {:?}",
            unresolved
        );
    }
}
