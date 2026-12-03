// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Unified AppEngine wrapper for mobile/desktop platforms via UniFFI.
//!
//! `PlatformAppEngine` wraps `AppEngine` and exposes the same
//! JSON-based transport format used by `Mobile*Workflow` objects. Unlike those
//! individual workflow wrappers, `PlatformAppEngine` manages navigation, engine
//! lifecycle, and data persistence as a single unified entry point.
//!
//! Mobile apps create this alongside `VauchiPlatform`:
//! - `VauchiPlatform` handles lifecycle, storage, and hardware-bound operations
//! - `PlatformAppEngine` handles navigation, screen rendering, and user actions
//!
//! After external mutations, dispatch
//! [`vauchi_core::Event::PresentationInvalidated`] and apply the returned
//! replacement batch.

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Condvar, Mutex};

use crate::types::{
    MobileNotificationCategory, MobileNotificationPriority, MobilePendingNotification,
    MobileTabInfo, MobileTabLayout,
};
use vauchi_app::notification_types::{
    NotificationCategory as CoreNotificationCategory,
    NotificationPriority as CoreNotificationPriority,
};
use vauchi_app::ui::{AppEngine, AppScreen};
use vauchi_core::api::{HandlerId, Vauchi, VauchiConfig, VauchiEvent};
use vauchi_core::crypto::SymmetricKey;

use crate::error::MobileError;
use crate::platform_app_engine_internals::self_heal_post_auth;

use crate::json_helpers::{commands_envelope_to_json, wakeup_envelope_to_json};

// ── PlatformEventListener ──────────────────────────────────────────

/// Callback interface for async state-change notifications from core.
///
/// Frontends implement this trait (in Swift/Kotlin via UniFFI) and register
/// it with [`PlatformAppEngine::set_event_listener`]. Core calls
/// `on_presentation_invalidated` when background operations (sync, delivery,
/// device link) change data that affects the prepared presentation.
///
/// On receiving the callback, frontends return
/// [`vauchi_core::Event::PresentationInvalidated`] through `dispatch_json`.
/// Core invalidates its caches and returns a complete replacement batch.
#[uniffi::export(callback_interface)]
pub trait PlatformEventListener: Send + Sync {
    /// Called when background state has made the prepared presentation stale.
    fn on_presentation_invalidated(&self);
}

/// Shared slot for the registered `PlatformEventListener`. Used both
/// by `set_event_listener` (to mirror the listener arc) and by the
/// Pair 4 multi-stage bridge listener (cycle thread side) to fire
/// invalidation callbacks for the multi-stage screen.
pub(crate) type DirectListenerSlot = Arc<Mutex<Option<Arc<Box<dyn PlatformEventListener>>>>>;

// ── PlatformAppEngine ───────────────────────────────────────────────

/// Unified navigation and screen engine for mobile/desktop platforms.
///
/// Wraps `AppEngine` with JSON-based FFI transport.
/// Manages screen navigation, engine lifecycle, and form dialog persistence.
///
/// # Usage from Swift/Kotlin
///
/// ```swift
/// let engine = try PlatformAppEngine(
///     dataDir: dataDir,
///     relayUrl: "https://relay.vauchi.app",
///     storageKeyBytes: keyBytes
/// )
///
/// // Render Core's complete initial reducer batch.
/// let commandsJson = try engine.initialCommandsJson()
///
/// // Reduce a prepared interaction into the next command batch.
/// let nextCommandsJson = try engine.dispatchJson(
///     eventJson: "{\"ActionActivated\":{\"surface_id\":\"main\",\"interaction_id\":\"get_started\"}}"
/// )
///
/// // After VauchiPlatform mutations, invalidate
/// try engine.invalidateAll()
/// ```
#[derive(uniffi::Object)]
pub struct PlatformAppEngine {
    /// Held in `Mutex` because every UniFFI-exported method takes `&self`
    /// but many mutate engine state (navigation, screen invalidation,
    /// session lifecycle). The `Mutex` serializes these mutations on the
    /// frontend thread. There is no background thread access — the
    /// cycle-thread bridge was retired in Slice 32m.
    /// `None` while the locked start below holds storage closed.
    pub(crate) engine: Mutex<Option<AppEngine>>,
    /// Set while a shredded engine is out of `engine` being reopened; it
    /// changes only under the `engine` lock, so `reopened` never misses a
    /// waiter (vauchi/private#293).
    pub(crate) reopening: AtomicBool,
    /// Signalled, with the `engine` lock, when a reopen ends.
    pub(crate) reopened: Condvar,
    /// Core's storage-lock screens until storage opens (vauchi/private#580);
    /// `None` once it has.
    pub(crate) locked: Mutex<Option<crate::platform_app_engine_locked::LockedStart>>,
    /// The handle of a handed-over secret to release in the next batch,
    /// once storage is open (vauchi/private#580).
    pub(crate) pending_release: Mutex<Option<String>>,
    /// Active event listener handler ID, used to unregister on replacement.
    event_handler_id: Mutex<Option<HandlerId>>,
    /// Direct handle to the active `PlatformEventListener`. The
    /// existing `set_event_listener` path routes via `VauchiEvent` →
    /// `affected_screens(...)`; the multi-stage cycle thread does not
    /// emit `VauchiEvent`s, so this slot lets the bridge call
    /// `on_presentation_invalidated` directly when the engine state changes
    /// from a listener callback (Pair 4 of pure-humble-ui-retire-native-screens).
    pub(crate) direct_listener: DirectListenerSlot,
    /// Delivers to the registered listener from its own thread, so the
    /// listener never runs under the engine lock (vauchi/private#677).
    pub(crate) event_notifier: Mutex<Option<Arc<vauchi_app::event_notifier::EventNotifier>>>,
    /// This engine, for the content scheduler's thread to reach without
    /// keeping it alive.
    pub(crate) self_ref: std::sync::Weak<PlatformAppEngine>,
    /// Core's own content update cycle, started once a shell listens
    /// (vauchi/private#733 D10).
    #[cfg(feature = "content-updates")]
    pub(crate) content_scheduler: Mutex<Option<vauchi_app::content::ContentScheduler>>,
    /// Storage path retained for in-place session creation. Mirrors
    /// `VauchiPlatform::storage_path` so content-update internals can
    /// resolve the data directory without a sibling `VauchiPlatform`.
    pub(crate) storage_path: PathBuf,
    /// Platform keychain for crypto-shred `DomainCommand`s (B7), the one
    /// `open_with_keychain` was given. `None` only for an install opened
    /// under a shell-held key (vauchi/private#580).
    pub(crate) platform_keychain: Mutex<Option<Arc<dyn crate::MobilePlatformKeychain>>>,
    /// Relay URL retained for building shred purge/revocation senders
    /// (B7 Phase 1b) — PAE can't reopen a fresh relay `Vauchi` (no stored
    /// storage key), so hard/panic shred builds senders off the live engine
    /// `Vauchi` + this URL.
    pub(crate) relay_url: String,
}

impl PlatformAppEngine {
    /// Compute the screen-invalidation targets that must fire after a
    /// `poll_notifications`/`on_wakeup` tick. Mirrors the old cycle-thread
    /// bridge so the frontend re-fetches the current screen when a machine
    /// advanced. Returns `None` when no invalidation is needed.
    fn poll_tick_invalidation_targets(&self, engine: &AppEngine) -> Option<Vec<String>> {
        let multi_stage_active = engine.multi_stage_session_active()
            && matches!(
                engine.current_app_screen(),
                AppScreen::MultiStageExchange { .. }
            );
        Self::screen_poll_invalidation_targets(engine.current_app_screen(), multi_stage_active)
    }

    /// Pure screen → poll-tick invalidation mapping. Any screen whose
    /// engine-owned relay/exchange machine advances in the background
    /// (`AppEngine::advance_relay_sessions`) must be re-fetched by the shell
    /// after each wakeup tick, or its background transitions never render.
    fn screen_poll_invalidation_targets(
        screen: &AppScreen,
        multi_stage_active: bool,
    ) -> Option<Vec<String>> {
        if multi_stage_active {
            return Some(vec!["multi_stage_exchange".into()]);
        }
        match screen {
            s @ (AppScreen::BleExchange { .. }
            | AppScreen::NfcExchange
            | AppScreen::DirectTransport
            // Device-link + link-mode flows advance an engine-owned relay
            // machine each wakeup tick (QrPending -> WaitingForRequest on a
            // successful offer, or -> LinkFailed on a relay error). Without
            // invalidation the shell never re-fetches, so it is stuck on the
            // "Generating link..." spinner forever — the failure (and the
            // success QR) never render (F1b, backlog
            // 2026-07-27-device-link-exchange-rendezvous-hang).
            | AppScreen::DeviceLinking
            | AppScreen::DeviceLinkJoin { .. }
            | AppScreen::LinkExchange
            | AppScreen::DeepLinkResponder { .. }) => Some(vec![s.screen_id().to_string()]),
            _ => None,
        }
    }
}

// INLINE_TEST_REQUIRED: exercises the private screen_poll_invalidation_targets
// mapping (poll-tick screen invalidation) which is not part of the UniFFI surface.
#[cfg(test)]
mod poll_invalidation_tests {
    use super::*;
    use vauchi_app::ui::AppScreen;

    // @internal
    #[test]
    fn device_link_and_link_screens_invalidate_on_poll_tick() {
        // Regression (F1b): these advance a relay machine in the background;
        // without invalidation the shell never leaves "Generating link...".
        assert_eq!(
            PlatformAppEngine::screen_poll_invalidation_targets(&AppScreen::DeviceLinking, false),
            Some(vec!["device_linking".to_string()]),
        );
        assert_eq!(
            PlatformAppEngine::screen_poll_invalidation_targets(&AppScreen::LinkExchange, false),
            Some(vec!["link_exchange".to_string()]),
        );
    }

    // @internal
    #[test]
    fn static_screen_does_not_invalidate() {
        assert_eq!(
            PlatformAppEngine::screen_poll_invalidation_targets(&AppScreen::Help, false),
            None,
        );
    }

    // @internal
    #[test]
    fn multi_stage_active_takes_precedence() {
        assert_eq!(
            PlatformAppEngine::screen_poll_invalidation_targets(&AppScreen::DeviceLinking, true),
            Some(vec!["multi_stage_exchange".to_string()]),
        );
    }
}

#[uniffi::export]
impl PlatformAppEngine {
    /// Opens the engine with the platform keychain from the first call, so
    /// every key that opens the database lives in the keychain and a shred
    /// deletes them all (ADR-033, vauchi/private#580).
    ///
    /// `shell_storage_key` is the storage key a shell kept before keys
    /// moved to the keychain, with the shell's name for it. Core adopts it
    /// and emits `ForgetStoredSecret { handle }` in the first batch after
    /// storage opened; the shell deletes its copy then, never earlier — a
    /// locked start has not stored the key yet.
    #[uniffi::constructor]
    pub fn open_with_keychain(
        data_dir: String,
        relay_url: String,
        shell_storage_key: Option<HandedOverSecret>,
        keychain: Box<dyn crate::MobilePlatformKeychain>,
    ) -> Result<Arc<Self>, MobileError> {
        use crate::platform_app_engine_locked::{LockedStart, OpenParams, Opened};

        let (release_handle, shell_storage_key) = match shell_storage_key {
            Some(handed_over) => (
                Some(handed_over.handle),
                Some(parse_storage_key(handed_over.secret)?),
            ),
            None => (None, None),
        };
        let data_path = PathBuf::from(&data_dir);
        std::fs::create_dir_all(&data_path).map_err(|e| MobileError::StorageError {
            detail: e.to_string(),
        })?;
        let keychain: Arc<dyn crate::MobilePlatformKeychain> = Arc::from(keychain);
        let params = OpenParams {
            storage_path: data_path.join("vauchi.db"),
            relay_url: relay_url.clone(),
            shell_storage_key,
            release_handle,
            keychain: keychain.clone(),
        };
        let storage_path = params.storage_path.clone();
        Ok(match params.open()? {
            Opened::Engine(vauchi) => {
                let engine = Self::from_vauchi(*vauchi, storage_path, relay_url, Some(keychain));
                if let Ok(mut release) = engine.pending_release.lock() {
                    *release = params.release_handle;
                }
                engine
            }
            Opened::Locked(reason) => Self::build(
                None,
                Some(LockedStart::new(reason, params)),
                storage_path,
                relay_url,
                Some(keychain),
            ),
        })
    }
}

/// A secret the shell kept itself, handed over to Core with the shell's own
/// opaque name for it. Core answers `ForgetStoredSecret { handle }` once it
/// holds what the secret protected (vauchi/private#580).
#[derive(uniffi::Record)]
pub struct HandedOverSecret {
    pub handle: String,
    pub secret: Vec<u8>,
}

/// Validates a storage key handed over by a shell: 32 bytes, not all zeros.
fn parse_storage_key(bytes: Vec<u8>) -> Result<SymmetricKey, MobileError> {
    let key_array: [u8; 32] = bytes.try_into().map_err(|_| MobileError::StorageError {
        detail: "Storage key must be exactly 32 bytes".to_string(),
    })?;
    SymmetricKey::try_from_bytes(key_array).map_err(|_| MobileError::StorageError {
        detail: "Degenerate storage key rejected".to_string(),
    })
}

impl PlatformAppEngine {
    /// An engine over a database under a storage key the shell kept, with
    /// no platform keychain: how the shells opened Core before
    /// vauchi/private#580. Off the binding since T4.3; Core's tests reach
    /// it through `PlatformAppEngineTestHelpers::open_under_shell_key`.
    pub(crate) fn open_under_shell_key(
        data_dir: String,
        relay_url: String,
        storage_key_bytes: Vec<u8>,
    ) -> Result<Arc<Self>, MobileError> {
        let data_path = PathBuf::from(&data_dir);

        std::fs::create_dir_all(&data_path).map_err(|e| MobileError::StorageError {
            detail: e.to_string(),
        })?;

        let storage_path = data_path.join("vauchi.db");
        let storage_key = parse_storage_key(storage_key_bytes)?;

        let config = VauchiConfig::with_profile_directory(&data_path)
            .with_relay_url(&relay_url)
            .with_storage_key(storage_key);

        let vauchi = Vauchi::new(config).map_err(|e| MobileError::Other {
            detail: e.to_string(),
        })?;

        Ok(Self::from_vauchi(vauchi, storage_path, relay_url, None))
    }

    fn from_vauchi(
        vauchi: Vauchi,
        storage_path: PathBuf,
        relay_url: String,
        platform_keychain: Option<Arc<dyn crate::MobilePlatformKeychain>>,
    ) -> Arc<Self> {
        Self::build(
            Some(crate::platform_app_engine_locked::engine_keeping_pick(
                vauchi,
                &storage_path,
            )),
            None,
            storage_path,
            relay_url,
            platform_keychain,
        )
    }

    fn build(
        engine: Option<AppEngine>,
        locked: Option<crate::platform_app_engine_locked::LockedStart>,
        storage_path: PathBuf,
        relay_url: String,
        platform_keychain: Option<Arc<dyn crate::MobilePlatformKeychain>>,
    ) -> Arc<Self> {
        crate::cached_content::load_at_start(storage_path.parent().unwrap_or(&storage_path));
        let mut engine = engine;
        if let Some(engine) = engine.as_mut() {
            engine.reload_social_networks();
        }
        Arc::new_cyclic(|self_ref| Self {
            engine: Mutex::new(engine),
            reopening: AtomicBool::new(false),
            reopened: Condvar::new(),
            locked: Mutex::new(locked),
            pending_release: Mutex::new(None),
            event_handler_id: Mutex::new(None),
            direct_listener: Arc::new(Mutex::new(None)),
            event_notifier: Mutex::new(None),
            self_ref: self_ref.clone(),
            #[cfg(feature = "content-updates")]
            content_scheduler: Mutex::new(None),
            storage_path,
            platform_keychain: Mutex::new(platform_keychain),
            relay_url,
        })
    }
}

#[uniffi::export]
impl PlatformAppEngine {
    /// Return Core's complete initial presentation command batch.
    pub fn initial_commands_json(&self) -> Result<String, MobileError> {
        crate::json_helpers::log_entry("initial_commands", None);
        self.lock_an_untrusted_profile()?;
        if let Some(commands) = self.locked_initial_commands()? {
            return crate::json_helpers::batch_to_json(
                &commands,
                &self.drain_hardware_after_locked()?,
            );
        }
        let release: Vec<_> = self.take_release()?.into_iter().collect();
        let mut engine_slot = self.lock_engine()?;
        let engine = crate::platform_app_engine_internals::open_engine(&mut engine_slot)?;
        self_heal_post_auth(engine);
        let mut commands = engine.initial_commands().map_err(|e| MobileError::Other {
            detail: format!("Failed to compose initial presentation: {e}"),
        })?;
        commands.extend(engine.route_to_shells(release));
        let hardware = engine.drain_hardware_commands();
        drop(engine_slot);
        crate::json_helpers::batch_to_json(&commands, &hardware)
    }

    /// Reduce one canonical event into the next ordered command batch.
    ///
    /// The one hardware-event entry (ADR-066 split_dispatch_api): the
    /// multi-stage QR auto-route, BLE discovery session-building, the
    /// handshake-machine gate, and the terminal-event invalidation all
    /// live in `AppEngine::dispatch`. Native callers encode a
    /// `vauchi_core::Event` with the `hardware_event_json` codec and feed
    /// the result here; the retired typed hardware-event shim had no
    /// other behavior this path doesn't already cover.
    pub fn dispatch_json(&self, event_json: String) -> Result<String, MobileError> {
        let event = match vauchi_core::event_from_json(&event_json) {
            Ok(event) => {
                crate::json_helpers::log_entry("dispatch", Some(&event));
                event
            }
            Err(error) => {
                if let Some(commands) = self.locked_reject_event_json(&error)? {
                    return commands_envelope_to_json(&commands);
                }
                let mut engine_slot = self.lock_engine()?;
                let engine = crate::platform_app_engine_internals::open_engine(&mut engine_slot)?;
                return commands_envelope_to_json(&engine.reject_event_json(&error));
            }
        };
        self.lock_an_untrusted_profile()?;
        if let Some(commands) = self.locked_dispatch(event.clone())? {
            return crate::json_helpers::batch_to_json(
                &commands,
                &self.drain_hardware_after_locked()?,
            );
        }
        let (commands, hardware, fire_invalidation, wanted_changed) = {
            let mut engine_slot = self.lock_engine()?;
            let engine = crate::platform_app_engine_internals::open_engine(&mut engine_slot)?;
            self_heal_post_auth(engine);
            let commands = engine
                .dispatch(event)
                .unwrap_or_else(|rejection| engine.reject_dispatch(&rejection));
            (
                commands,
                engine.drain_hardware_commands(),
                engine.take_pending_presentation_invalidation(),
                engine.take_wanted_locales_changed(),
            )
        };
        // An unlock or a sync the guard refused shows the reset, never what
        // the engine answered (vauchi/private#1492).
        if self.lock_an_untrusted_profile()? {
            let commands = self.locked_initial_commands()?.unwrap_or_default();
            return crate::json_helpers::batch_to_json(
                &commands,
                &self.drain_hardware_after_locked()?,
            );
        }
        if fire_invalidation {
            self.fire_presentation_invalidated();
        }
        if wanted_changed {
            self.request_content_cycle();
        }
        crate::json_helpers::batch_to_json(&commands, &hardware)
    }
}

impl PlatformAppEngine {
    /// Returns the navigation chrome for `layout` — the mobile bottom-tab
    /// bar (`Mobile`) or the desktop sidebar (`Desktop`) — with labels
    /// resolved from `locale`.
    ///
    /// Merges the former `tab_info` / `sidebar_items` wrappers: the
    /// frontend passes its layout (the value it already gives
    /// `current_tab_id`) instead of picking a form-factor-named method,
    /// so the form-factor decision stays in core (ADR-023 Amendment 1).
    /// The engine peers `tab_info()` / `sidebar_items()` remain — cabi
    /// serves the C-ABI desktop frontends through them.
    pub(crate) fn nav_items_for_test(
        &self,
        layout: MobileTabLayout,
        locale: String,
    ) -> Result<Vec<MobileTabInfo>, MobileError> {
        let mut engine_slot = self.lock_engine()?;
        let engine = crate::platform_app_engine_internals::open_engine(&mut engine_slot)?;
        self_heal_post_auth(engine);
        let items = match layout {
            MobileTabLayout::Mobile => engine.tab_info(crate::types::locale_from_code(&locale)),
            MobileTabLayout::Desktop => {
                engine.sidebar_items(crate::types::locale_from_code(&locale))
            }
        };
        Ok(items.into_iter().map(MobileTabInfo::from).collect())
    }
}

impl PlatformAppEngine {
    /// Pop the history stack so a test can leave the current screen.
    ///
    /// Returns no presentation: the screen-exit/entry lifecycle commands stay
    /// queued so the next canonical batch carries them, the same way
    /// `AppEngine::initial_commands` drains them for a real shell.
    pub(crate) fn navigate_back_for_test(&self) -> Result<(), MobileError> {
        let mut engine_slot = self.lock_engine()?;
        let engine = crate::platform_app_engine_internals::open_engine(&mut engine_slot)?;
        engine.navigate_back();
        Ok(())
    }
}

#[uniffi::export]
impl PlatformAppEngine {
    /// Returns whether the user has created an identity.
    ///
    /// Used by frontends to decide between onboarding and main UI.
    pub fn has_identity(&self) -> Result<bool, MobileError> {
        let mut engine_slot = self.lock_engine()?;
        let engine = crate::platform_app_engine_internals::open_engine(&mut engine_slot)?;
        Ok(engine.has_identity())
    }

    /// Run one periodic sync tick.
    ///
    /// Frontends call this from their platform-scheduler handler
    /// (`BGTaskScheduler` on iOS, `WorkManager` on Android). Per-tick
    /// behaviour lives in core: gate on identity / OHTTP key,
    /// honour the throttle window, delegate to `Vauchi::sync()`.
    /// Frontends do not duplicate the "sync if due" logic.
    ///
    /// Returns the `on_wakeup` envelope holding the `ScheduleWakeup` for the
    /// scheduler's next run, drawn from the background schedule (#603); a
    /// scheduler re-arms from it, never from the heartbeat's.
    ///
    /// Audit `2026-04-28-lifecycle-session-residue-umbrella` P2-C.
    pub fn periodic_sync_tick(&self) -> Result<String, MobileError> {
        self.scheduler_tick()
    }

    /// Push render-context preferences (locale + theme_id) from
    /// frontend OS-native storage to core.
    ///
    /// Category-1 settings per
    /// [ADR-047](../../../../_private/docs/decisions/adr-047-settings-storage-by-sensitivity.md):
    /// frontends own the canonical copy in OS-native sandboxed
    /// storage (`SharedPreferences`, `UserDefaults`, …) and push
    /// the active values to core at app boot + on every Settings
    /// dropdown change. Core uses them to prepare selected values and
    /// localized presentation commands.
    ///
    /// JSON shape: `{ "locale": "de", "system_locale": "fr-CH",
    /// "theme_id": "cyber" }`. All fields optional. A missing `locale`
    /// or `theme_id` is "Follow system"; `system_locale` is the OS
    /// language tag, sent on every push, which Core renders when no
    /// language was picked (vauchi/private#721). Field names are
    /// UI-shaped to preserve the humble-allowlist invariant (no domain
    /// words).
    pub fn set_render_context_json(&self, json: String) -> Result<(), MobileError> {
        crate::json_helpers::log_entry("set_render_context", None);
        let ctx: vauchi_app::ui::RenderContext =
            serde_json::from_str(&json).map_err(|e| MobileError::Other {
                detail: format!("Invalid render context JSON: {e}"),
            })?;
        let Some(ctx) = self.keep_while_locked(ctx, |start, ctx| start.keep_render_context(ctx))?
        else {
            return Ok(());
        };
        let mut engine_slot = self.lock_engine()?;
        let engine = crate::platform_app_engine_internals::open_engine(&mut engine_slot)?;
        engine.set_render_context(ctx);
        let wanted_changed = engine.take_wanted_locales_changed();
        drop(engine_slot);
        if wanted_changed {
            self.request_content_cycle();
        }
        Ok(())
    }

    /// Report frontend-observed network reachability to core.
    ///
    /// Frontends call this from their platform reachability monitor
    /// (`NWPathMonitor` on iOS, `ConnectivityManager` on Android)
    /// callback. Core owns any resulting offline presentation and sync
    /// policy; shells do not mirror the state or select a banner.
    ///
    /// Audit `2026-04-28-lifecycle-session-residue-umbrella` P2-D.
    pub fn set_network_online(&self, online: bool) -> Result<(), MobileError> {
        let Some(online) = self.keep_while_locked(online, |start, online| {
            start.pending.network_online = Some(online)
        })?
        else {
            return Ok(());
        };
        let mut engine_slot = self.lock_engine()?;
        let engine = crate::platform_app_engine_internals::open_engine(&mut engine_slot)?;
        engine.set_network_online(online);
        Ok(())
    }

    /// Poll core for pending OS notifications to render.
    pub fn poll_notifications(&self) -> Result<Vec<MobilePendingNotification>, MobileError> {
        let mut engine_slot = self.lock_engine()?;
        let engine = crate::platform_app_engine_internals::open_engine(&mut engine_slot)?;
        let items = engine.poll_notifications();
        // T1.2c: the multi-stage machine just advanced inside
        // `engine.poll_notifications`. The cycle-thread bridge that
        // used to fire a presentation invalidation on every state change
        // is dead, so fire one ourselves whenever a machine is held —
        // the frontend re-fetches `current_screen_json` and reflects
        // the new QR / state. Cheap over-fire (frontend renders are
        // idempotent against the same screen JSON), correct in every
        // case the cycle thread used to cover.
        //
        // Bounded-wait exchange engines (BLE / NFC / cable) fail a stalled
        // step from their own `tick` inside `poll_notifications` above — but,
        // unlike the multi-stage machine, nothing fired an invalidation, so
        // the timed-out `Failed` screen never reached the frontend and the
        // "Searching…" screen waited forever. This is the second half of
        // `2026-06-11-exchange-waits-forever`: the frontend pump now ticks
        // the engine, but the resulting screen change must also be surfaced.
        // Fire one here so the listener's unconditional `loadScreen()`
        // re-fetches the post-timeout screen.
        let invalidation_targets = self.poll_tick_invalidation_targets(engine);
        drop(engine_slot);
        if invalidation_targets.is_some() {
            self.fire_presentation_invalidated();
        }
        let mapped = items
            .into_iter()
            .map(|n| MobilePendingNotification {
                event_key: n.event_key,
                category: match n.category {
                    CoreNotificationCategory::EmergencyAlert => {
                        MobileNotificationCategory::EmergencyAlert
                    }
                    CoreNotificationCategory::ContactAdded => {
                        MobileNotificationCategory::ContactAdded
                    }
                    CoreNotificationCategory::CardUpdate => MobileNotificationCategory::CardUpdate,
                },
                title: n.title,
                body: n.body,
                contact_id: n.contact_id,
                deep_link_uri: n.deep_link_uri,
                os_category_id: n.os_category_id,
                os_channel_id: n.os_channel_id,
                priority: match n.priority {
                    CoreNotificationPriority::Default => MobileNotificationPriority::Default,
                    CoreNotificationPriority::High => MobileNotificationPriority::High,
                    CoreNotificationPriority::Urgent => MobileNotificationPriority::Urgent,
                },
                os_category_options: n.os_category_options,
            })
            .collect();
        Ok(mapped)
    }

    /// The shell's platform wakeup fired — a desktop in-process interval, an
    /// iOS `BGAppRefreshTask`, or an Android `WorkManager` task. Runs the same
    /// relay/exchange advance + activity-log poll as `poll_notifications`, then
    /// emits the next `Command::ScheduleWakeup` in the returned envelope so the
    /// shell re-arms. Core owns *when* the heartbeat is due (ADR-044 Am2a
    /// Option C); the shell owns only the native wakeup mechanism.
    ///
    /// Returns a JSON envelope:
    /// `{"notifications": [<MobilePendingNotification>, ...], "commands": [...]}`.
    /// The `commands` array carries the next `ScheduleWakeup` (and any other
    /// commands produced by the tick); the shell schedules it and calls this
    /// method again when it fires.
    pub fn on_wakeup(&self) -> Result<String, MobileError> {
        crate::json_helpers::log_entry("on_wakeup", None);
        let (items, pending_commands, hardware, invalidation_targets) = {
            let mut engine_slot = self.lock_engine()?;
            let engine = crate::platform_app_engine_internals::open_engine(&mut engine_slot)?;
            let items = engine.on_wakeup();
            let invalidation_targets = self.poll_tick_invalidation_targets(engine);
            let pending_commands = engine.drain_pending_commands();
            let hardware = engine.drain_hardware_commands();
            (items, pending_commands, hardware, invalidation_targets)
        };
        if invalidation_targets.is_some() {
            self.fire_presentation_invalidated();
        }
        let mapped: Vec<MobilePendingNotification> = items
            .into_iter()
            .map(|n| MobilePendingNotification {
                event_key: n.event_key,
                category: match n.category {
                    CoreNotificationCategory::EmergencyAlert => {
                        MobileNotificationCategory::EmergencyAlert
                    }
                    CoreNotificationCategory::ContactAdded => {
                        MobileNotificationCategory::ContactAdded
                    }
                    CoreNotificationCategory::CardUpdate => MobileNotificationCategory::CardUpdate,
                },
                title: n.title,
                body: n.body,
                contact_id: n.contact_id,
                deep_link_uri: n.deep_link_uri,
                os_category_id: n.os_category_id,
                os_channel_id: n.os_channel_id,
                priority: match n.priority {
                    CoreNotificationPriority::Default => MobileNotificationPriority::Default,
                    CoreNotificationPriority::High => MobileNotificationPriority::High,
                    CoreNotificationPriority::Urgent => MobileNotificationPriority::Urgent,
                },
                os_category_options: n.os_category_options,
            })
            .collect();
        wakeup_envelope_to_json(&mapped, &pending_commands, &hardware)
    }

    /// Report device hardware capabilities.
    ///
    /// Call once at startup after querying platform hardware APIs.
    /// Determines which exchange modes are available.
    pub fn set_device_capabilities_json(
        &self,
        capabilities_json: String,
    ) -> Result<(), MobileError> {
        let caps: vauchi_core::exchange::capability::types::DeviceCapabilities =
            serde_json::from_str(&capabilities_json).map_err(|e| MobileError::Other {
                detail: format!("Invalid capabilities JSON: {e}"),
            })?;
        let Some(caps) =
            self.keep_while_locked(caps, |start, caps| start.pending.capabilities = Some(caps))?
        else {
            return Ok(());
        };
        let mut engine_slot = self.lock_engine()?;
        let engine = crate::platform_app_engine_internals::open_engine(&mut engine_slot)?;
        engine.set_device_capabilities(caps);
        Ok(())
    }

    /// Register a listener for async state-change notifications.
    ///
    /// Core calls `on_presentation_invalidated` when background operations
    /// (sync, delivery receipts, device link) change prepared state. Replaces
    /// any previously registered listener.
    ///
    /// # Threading
    ///
    /// The callback runs on a dedicated core thread, never under the engine
    /// lock, so it may call back into `PlatformAppEngine` (vauchi/private#677).
    /// Events that arrive before it runs are merged into one call. UI work
    /// still belongs on the shell's own UI thread.
    ///
    /// # Usage from Swift
    ///
    /// ```swift
    /// class MyListener: PlatformEventListener {
    ///     func onPresentationInvalidated() {
    ///         DispatchQueue.main.async {  // UI work belongs on the main thread
    ///             try? engine.dispatchJson(eventJson: "\"PresentationInvalidated\"")
    ///         }
    ///     }
    /// }
    /// try engine.setEventListener(listener: MyListener())
    /// ```
    ///
    /// # Usage from Kotlin
    ///
    /// ```kotlin
    /// class MyListener : PlatformEventListener {
    ///     override fun onPresentationInvalidated() {
    ///         viewModelScope.launch {  // UI work belongs on the main dispatcher
    ///             engine.dispatchJson("\"PresentationInvalidated\"")
    ///         }
    ///     }
    /// }
    /// engine.setEventListener(MyListener())
    /// ```
    pub fn set_event_listener(
        &self,
        listener: Box<dyn PlatformEventListener>,
    ) -> Result<(), MobileError> {
        let Some(listener) = self.keep_while_locked(listener, |start, listener| {
            start.pending.listener = Some(Arc::new(listener))
        })?
        else {
            return Ok(());
        };
        self.register_event_listener(listener)
    }
}

impl PlatformAppEngine {
    /// Registers the listener on the open engine; called directly once a
    /// locked start opens storage.
    pub(crate) fn register_event_listener(
        &self,
        listener: Box<dyn PlatformEventListener>,
    ) -> Result<(), MobileError> {
        self.attach_event_listener(Arc::new(listener))
    }

    /// Registers `listener` on the open engine and mirrors it into the
    /// direct-call slot.
    pub(crate) fn attach_event_listener(
        &self,
        listener: Arc<Box<dyn PlatformEventListener>>,
    ) -> Result<(), MobileError> {
        let mut engine_slot = self.lock_engine()?;
        let engine = crate::platform_app_engine_internals::open_engine(&mut engine_slot)?;

        let mut handler_id_slot = self
            .event_handler_id
            .lock()
            .map_err(|e| MobileError::Other {
                detail: format!("Lock failed: {e}"),
            })?;
        if let Some(old_id) = handler_id_slot.take() {
            engine.vauchi().remove_event_handler(old_id);
        }

        // The engine handler only records the event; the notifier's thread
        // calls the listener, outside the engine lock (vauchi/private#677).
        let delivered_to = Arc::clone(&listener);
        let notifier = Arc::new(
            vauchi_app::event_notifier::EventNotifier::spawn(move |_screens| {
                delivered_to.on_presentation_invalidated();
            })
            .map_err(|e| MobileError::Other {
                detail: format!("Event thread failed to start: {e}"),
            })?,
        );
        let handler_notifier = Arc::clone(&notifier);
        let new_id = engine
            .vauchi()
            .add_event_handler(Arc::new(move |event: VauchiEvent| {
                let screens = vauchi_app::ui::affected_screens(&event);
                if !screens.is_empty() {
                    handler_notifier.notify(screens);
                }
            }));

        *handler_id_slot = Some(new_id);
        *self.event_notifier.lock().map_err(|e| MobileError::Other {
            detail: format!("Lock failed: {e}"),
        })? = Some(notifier);

        // Mirror the listener arc into the direct-call slot used by
        // bridges (Pair 4 multi-stage exchange) that bypass the
        // VauchiEvent path. Held under a separate lock so callers
        // observing one do not block the other.
        let mut direct = self
            .direct_listener
            .lock()
            .map_err(|e| MobileError::Other {
                detail: format!("Lock failed: {e}"),
            })?;
        *direct = Some(listener);
        #[cfg(feature = "content-updates")]
        self.start_content_scheduler();
        Ok(())
    }
}

#[uniffi::export]
impl PlatformAppEngine {
    // ── Recovery (Phase B2 — collapse-vauchi-platform-into-app-engine) ──
    //
    // Wraps the recovery domain that previously only lived on
    // `VauchiPlatform`. Frontends migrating in Phase C1 / C7 stop
    // touching the legacy struct and route every recovery operation
    // through the engine. Cache invalidation targets the `Recovery`
    // and `RecoveryHelp` screens so reads after a write reflect the
    // mutation without an explicit `invalidate_*` call from the caller.

    // ── DomainCommand dispatch (Phase B7 — collapse-vauchi-platform-into-app-engine) ──
    //
    // Long-tail domain operations that don't justify their own typed
    // method. The R3 hybrid keeps Recovery / Emergency Broadcast /
    // Device Linking as direct typed methods (B2/B3/B4); everything
    // else collapses into `DomainCommand`. New domains are added
    // batch-by-batch in their own MRs.

    /// Dispatch a typed domain command. Pattern match on the
    /// returned [`DomainCommandResult`] in the calling code; see
    /// `core/vauchi-platform/src/domain_command.rs` for the
    /// variant set.
    pub fn dispatch_domain_command(
        &self,
        command: crate::domain_command::DomainCommand,
    ) -> Result<crate::domain_command::DomainCommandResult, MobileError> {
        use crate::domain_command::DomainCommand;

        let mut engine_slot = self.lock_engine()?;
        let engine = crate::platform_app_engine_internals::open_engine(&mut engine_slot)?;

        match command {
            cmd @ (DomainCommand::GrantConsent { .. }
            | DomainCommand::RevokeConsent { .. }
            | DomainCommand::CheckConsent { .. }
            | DomainCommand::GetConsentStatus { .. }
            | DomainCommand::GetConsentRecords
            | DomainCommand::RunContentUpdateCycle
            | DomainCommand::HasSeenAhaMoment { .. }
            | DomainCommand::TryTriggerAhaMoment { .. }
            | DomainCommand::TryTriggerAhaMomentWithContext { .. }
            | DomainCommand::AhaMomentsSeenCount
            | DomainCommand::AhaMomentsTotalCount
            | DomainCommand::ResetAhaMoments
            | DomainCommand::InitDemoContactIfNeeded
            | DomainCommand::GetDemoContact
            | DomainCommand::GetDemoContactState
            | DomainCommand::IsDemoUpdateAvailable
            | DomainCommand::TriggerDemoUpdate
            | DomainCommand::DismissDemoContact
            | DomainCommand::AutoRemoveDemoContact
            | DomainCommand::RestoreDemoContact) => self.dispatch_engagement(engine, cmd),
            cmd @ (DomainCommand::GetOwnCard
            | DomainCommand::AddField { .. }
            | DomainCommand::UpdateField { .. }
            | DomainCommand::RemoveField { .. }
            | DomainCommand::SetDisplayName { .. }
            | DomainCommand::SetOwnAvatar { .. }
            | DomainCommand::ClearOwnAvatar
            | DomainCommand::CreateIdentity { .. }
            | DomainCommand::GetPublicId
            | DomainCommand::GetDisplayName
            | DomainCommand::GetOwnFingerprint
            | DomainCommand::DisplayNameSuggestions { .. }
            | DomainCommand::ResetOnboarding
            | DomainCommand::GetOnboardingProgress
            | DomainCommand::CurrentOnboardingStep
            | DomainCommand::IsOnboardingComplete
            | DomainCommand::AdvanceOnboarding
            | DomainCommand::SkipOnboardingStep) => self.dispatch_own_card_identity(engine, cmd),
            cmd @ (DomainCommand::ListContacts
            | DomainCommand::GetContact { .. }
            | DomainCommand::SearchContacts { .. }
            | DomainCommand::ContactCount
            | DomainCommand::RemoveContact { .. }
            | DomainCommand::SoftDeleteImportedContact { .. }
            | DomainCommand::UndoDeleteImportedContact { .. }
            | DomainCommand::HardDeleteImportedContact { .. }
            | DomainCommand::ArchiveContact { .. }
            | DomainCommand::UnarchiveContact { .. }
            | DomainCommand::IgnoreContact { .. }
            | DomainCommand::UnignoreContact { .. }
            | DomainCommand::ListArchivedContacts
            | DomainCommand::HideContact { .. }
            | DomainCommand::UnhideContact { .. }
            | DomainCommand::VerifyContact { .. }
            | DomainCommand::SetProposalTrusted { .. }
            | DomainCommand::FindDuplicates
            | DomainCommand::DismissDuplicate { .. }
            | DomainCommand::SetContactNote { .. }
            | DomainCommand::GetContactNote { .. }
            | DomainCommand::DeleteContactNote { .. }
            | DomainCommand::SetContactFieldNote { .. }
            | DomainCommand::GetContactFieldNotes { .. }
            | DomainCommand::DeleteContactFieldNote { .. }
            | DomainCommand::SetContactNickname { .. }
            | DomainCommand::ClearContactNickname { .. }
            | DomainCommand::SetContactCustomAvatar { .. }
            | DomainCommand::ClearContactCustomAvatar { .. }
            | DomainCommand::GetContactCustomAvatar { .. }
            | DomainCommand::SearchSocialNetworks { .. }
            | DomainCommand::GetProfileUrl { .. }
            | DomainCommand::ListHiddenContacts
            | DomainCommand::ContactDetailFooterActionId { .. }
            | DomainCommand::SetDisplayNamePreference { .. }
            | DomainCommand::SetAvatarPreference { .. }
            | DomainCommand::MergeContacts { .. }
            | DomainCommand::GetContactDisplayOptions { .. }
            | DomainCommand::ListContactsPaginated { .. }
            | DomainCommand::ContactDetailViewState { .. }
            | DomainCommand::ListSocialNetworks) => self.dispatch_contacts(engine, cmd),
            cmd @ (DomainCommand::ListLabels
            | DomainCommand::CreateLabel { .. }
            | DomainCommand::GetLabel { .. }
            | DomainCommand::RenameLabel { .. }
            | DomainCommand::DeleteLabel { .. }
            | DomainCommand::AddContactToGroup { .. }
            | DomainCommand::RemoveContactFromGroup { .. }
            | DomainCommand::GetGroupsForContact { .. }
            | DomainCommand::SetGroupFieldVisibility { .. }
            | DomainCommand::SetContactFieldOverride { .. }
            | DomainCommand::RemoveContactFieldOverride { .. }
            | DomainCommand::HideFieldFromContact { .. }
            | DomainCommand::ShowFieldToContact { .. }
            | DomainCommand::IsFieldVisibleToContact { .. }
            | DomainCommand::GetSuggestedLabels) => self.dispatch_groups_visibility(engine, cmd),
            cmd @ (DomainCommand::ExportGdprData
            | DomainCommand::ScheduleIdentityDeletion
            | DomainCommand::CancelIdentityDeletion
            | DomainCommand::ExecuteIdentityDeletion
            | DomainCommand::GetDeletionState
            | DomainCommand::ShredStatus
            | DomainCommand::SoftShred
            | DomainCommand::CancelShred { .. }
            | DomainCommand::HardShred { .. }
            | DomainCommand::PanicShred
            | DomainCommand::SetupAppPassword { .. }
            | DomainCommand::SetupDuressPassword { .. }
            | DomainCommand::Authenticate { .. }
            | DomainCommand::IsPasswordEnabled
            | DomainCommand::IsDuressEnabled
            | DomainCommand::DisableDuress
            | DomainCommand::AddDecoyContact { .. }
            | DomainCommand::ListDecoyContacts
            | DomainCommand::DeleteDecoyContact { .. }
            | DomainCommand::SetPinnedCertificate { .. }
            | DomainCommand::IsCertificatePinningEnabled
            | DomainCommand::ConfigureEmergencyBroadcast { .. }
            | DomainCommand::SendEmergencyBroadcast
            | DomainCommand::GetEmergencyConfig
            | DomainCommand::DisableEmergencyBroadcast) => self.dispatch_security(engine, cmd),
            cmd @ (DomainCommand::VerifyRecoveryProof { .. }
            | DomainCommand::UploadGuardianEntries
            | DomainCommand::SaveRecoveryResponse { .. }
            | DomainCommand::TrustContactForRecovery { .. }
            | DomainCommand::UntrustContactForRecovery { .. }
            | DomainCommand::TrustedContactCount
            | DomainCommand::ExportBackup { .. }
            | DomainCommand::ImportBackup { .. }
            | DomainCommand::ExportFullBackup { .. }
            | DomainCommand::ImportFullBackup { .. }
            | DomainCommand::ImportContactsFromVcf { .. }
            | DomainCommand::ParseRecoveryClaim { .. }
            | DomainCommand::GetRecoveryProof
            | DomainCommand::GetRecoveryStatus
            | DomainCommand::CreateRecoveryVoucher { .. }
            | DomainCommand::AddRecoveryVoucher { .. }
            | DomainCommand::CreateRecoveryClaim { .. }) => {
                self.dispatch_recovery_backup(engine, cmd)
            }
            cmd @ (DomainCommand::Sync
            | DomainCommand::PendingUpdateCount
            | DomainCommand::GetDeliveryRecord { .. }
            | DomainCommand::GetAllDeliveryRecords
            | DomainCommand::GetDeliveryRecordsForContact { .. }
            | DomainCommand::CountFailedDeliveries
            | DomainCommand::GetFailedDeliveryRecords
            | DomainCommand::ManualRetry { .. }
            | DomainCommand::GetPendingDeliveries
            | DomainCommand::GetDeliveryCountByStatus { .. }
            | DomainCommand::GetDueRetries
            | DomainCommand::GetRetriesForContact { .. }
            | DomainCommand::GetRetryCount
            | DomainCommand::DeleteRetry { .. }
            | DomainCommand::CalculateRetryBackoff { .. }
            | DomainCommand::GetTotalPendingCount
            | DomainCommand::IsOfflineQueueFull
            | DomainCommand::GetOfflineQueueCapacity
            | DomainCommand::ClearPendingUpdatesForContact { .. }
            | DomainCommand::GetDeliverySummary { .. }
            | DomainCommand::GetDeviceDeliveries { .. }
            | DomainCommand::GetPendingDeviceDeliveries) => self.dispatch_delivery(engine, cmd),
            cmd @ (DomainCommand::IsPrimaryDevice
            | DomainCommand::GetDeviceCount
            | DomainCommand::GetDevices
            | DomainCommand::UnlinkDevice { .. }
            | DomainCommand::GenerateDeviceLinkQr
            | DomainCommand::ParseDeviceLinkQr { .. }
            | DomainCommand::EncodeMultipartQr { .. }) => self.dispatch_devices(engine, cmd),
        }
    }
}
