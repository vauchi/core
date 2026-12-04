// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! AppEngine C ABI functions.

use std::os::raw::c_char;
use std::sync::Arc;

use vauchi_app::ui::*;
use vauchi_core::api::Vauchi;
use vauchi_core::storage::SecureStorage;
use vauchi_core::storage::local_keys::load_or_generate_fallback_key;

use super::app_import_warnings::warnings_to_json;
use super::{VauchiApp, from_c_str, to_c_string};

pub(crate) fn open_with_file_fallback(
    data_path: &std::path::Path,
    config: vauchi_core::api::VauchiConfig,
) -> Option<Vauchi> {
    open_with_file_key(data_path, config).ok()
}

/// Opens under the durable file-backed key in `data_path`.
pub(crate) fn open_with_file_key(
    data_path: &std::path::Path,
    config: vauchi_core::api::VauchiConfig,
) -> Result<Vauchi, vauchi_core::VauchiError> {
    let storage_key = load_or_generate_fallback_key(data_path)?;
    Vauchi::new(config.with_storage_key(storage_key))
}

pub(crate) use crate::app_locked::open_app;

/// Create a new AppEngine with in-memory storage and default relay.
///
/// Returns null on initialization failure.
///
/// # Safety
/// No special requirements.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vauchi_app_create() -> *mut VauchiApp {
    // SAFETY: Delegates to vauchi_app_create_with_relay; catch_unwind prevents panics from unwinding into C.
    unsafe {
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            vauchi_app_create_with_relay(std::ptr::null())
        })) {
            Ok(result) => result,
            Err(_) => std::ptr::null_mut(),
        }
    }
}

/// Create a new AppEngine with a custom relay URL.
///
/// If `relay_url` is null, uses the default (`https://relay.vauchi.app`).
/// The caller retains ownership of the `relay_url` string.
///
/// Returns null on initialization failure.
///
/// # Safety
/// `relay_url` must be a valid null-terminated C string, or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vauchi_app_create_with_relay(relay_url: *const c_char) -> *mut VauchiApp {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let vauchi = match Vauchi::in_memory() {
            Ok(v) => v,
            Err(_) => return std::ptr::null_mut(),
        };
        let mut engine = AppEngine::new(vauchi);
        if let Some(url) = from_c_str(relay_url) {
            engine.vauchi_mut().config_mut().relay.server_url = url;
        }
        Box::into_raw(Box::new(VauchiApp::opened(engine)))
    })) {
        Ok(result) => result,
        Err(_) => std::ptr::null_mut(),
    }
}

/// Create a new AppEngine with persistent storage and custom relay URL.
///
/// Unlike `vauchi_app_create` (in-memory), this stores data on disk at
/// `data_dir/vauchi.db`, encrypted with the file-backed key in `data_dir`
/// that `vauchi_app_create_with_keyring` falls back to, so either
/// constructor reopens the other's data. Pass null for `relay_url` to use
/// the default.
///
/// Returns null on initialization failure.
///
/// # Safety
/// `data_dir` must be a valid null-terminated C string pointing to a
/// writable directory. `relay_url` must be a valid null-terminated C
/// string, or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vauchi_app_create_with_config(
    data_dir: *const c_char,
    relay_url: *const c_char,
) -> *mut VauchiApp {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let dir = match from_c_str(data_dir) {
            Some(d) => d,
            None => return std::ptr::null_mut(),
        };

        let data_path = std::path::PathBuf::from(&dir);
        if std::fs::create_dir_all(&data_path).is_err() {
            return std::ptr::null_mut();
        }

        let mut config = vauchi_core::api::VauchiConfig::with_profile_directory(&data_path);
        if let Some(url) = from_c_str(relay_url) {
            config = config.with_relay_url(url);
        }

        let vauchi = match open_with_file_fallback(&data_path, config) {
            Some(v) => v,
            None => return std::ptr::null_mut(),
        };

        crate::content_updates::load_cached_content(&data_path);
        Box::into_raw(Box::new(
            VauchiApp::opened(AppEngine::new(vauchi)).with_content_dir(&data_path),
        ))
    })) {
        Ok(result) => result,
        Err(_) => std::ptr::null_mut(),
    }
}

/// Create a new AppEngine with persistent storage and caller-provided key.
///
/// The caller manages key storage (e.g., Windows PasswordVault, platform keychain).
/// `key_bytes` must point to exactly `key_len` bytes. `key_len` must be 32.
///
/// Returns null on initialization failure or invalid parameters.
///
/// # Safety
/// `data_dir` must be a valid null-terminated C string pointing to a writable directory.
/// `relay_url` must be a valid null-terminated C string, or null.
/// `key_bytes` must point to at least `key_len` valid bytes, or be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vauchi_app_create_with_key(
    data_dir: *const c_char,
    relay_url: *const c_char,
    key_bytes: *const u8,
    key_len: usize,
) -> *mut VauchiApp {
    // SAFETY: key_bytes/key_len validated inside closure; from_raw_parts requires valid ptr checked above. Box::into_raw transfers ownership to C caller.
    unsafe {
        use vauchi_core::crypto::SymmetricKey;
        use zeroize::Zeroize;

        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            if key_bytes.is_null() || key_len != 32 {
                return std::ptr::null_mut();
            }

            let dir = match from_c_str(data_dir) {
                Some(d) => d,
                None => return std::ptr::null_mut(),
            };

            let data_path = std::path::PathBuf::from(&dir);
            if std::fs::create_dir_all(&data_path).is_err() {
                return std::ptr::null_mut();
            }

            let mut arr = [0u8; 32];
            arr.copy_from_slice(std::slice::from_raw_parts(key_bytes, 32));
            let key = match SymmetricKey::try_from_bytes(arr) {
                Ok(k) => k,
                Err(_) => return std::ptr::null_mut(),
            };
            arr.zeroize();

            let mut config = vauchi_core::api::VauchiConfig::with_profile_directory(&data_path)
                .with_storage_key(key);
            if let Some(url) = from_c_str(relay_url) {
                config = config.with_relay_url(url);
            }

            let vauchi = match Vauchi::new(config) {
                Ok(v) => v,
                Err(_) => return std::ptr::null_mut(),
            };

            crate::content_updates::load_cached_content(&data_path);
            Box::into_raw(Box::new(
                VauchiApp::opened(AppEngine::new(vauchi)).with_content_dir(&data_path),
            ))
        })) {
            Ok(result) => result,
            Err(_) => std::ptr::null_mut(),
        }
    }
}

/// Destroy an AppEngine instance.
///
/// # Safety
/// `handle` must be a pointer returned by `vauchi_app_create`, or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vauchi_app_destroy(handle: *mut VauchiApp) {
    // SAFETY: handle was created by Box::into_raw in a _create function. Caller must not use the handle after this call.
    unsafe {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if !handle.is_null() {
                // The shell frees the callback's user_data next: no callback
                // may still run, or be registered again, once this returns
                // (vauchi/private#1218).
                (*handle).event_callback.close();
                drop(Box::from_raw(handle));
            }
        }));
    }
}

/// Poll for any new OS notifications produced by the app engine.
///
/// Returns a JSON-encoded array of `PendingNotification` objects, or
/// null if there are no new notifications.
///
/// # Safety
/// `app` must be a valid pointer created by `vauchi_app_create*`.
/// The caller must free the returned string via `vauchi_string_free`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vauchi_app_poll_notifications(app: *mut VauchiApp) -> *mut c_char {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if app.is_null() {
            return std::ptr::null_mut();
        }

        let app = unsafe { &*app };
        let Ok(mut engine_slot) = app.lock_engine() else {
            return std::ptr::null_mut();
        };
        let Some(engine) = engine_slot.as_mut() else {
            return std::ptr::null_mut();
        };

        let notifications = engine.poll_notifications();

        if notifications.is_empty() {
            return std::ptr::null_mut();
        }

        match serde_json::to_string(&notifications) {
            Ok(json) => to_c_string(&json),
            Err(_) => std::ptr::null_mut(),
        }
    })) {
        Ok(result) => result,
        Err(_) => std::ptr::null_mut(),
    }
}

/// Wake-up tick: run due work and return the next OS notifications plus
/// any commands emitted (in practice the next `Command::ScheduleWakeup`).
///
/// Returns a JSON-encoded `{"notifications": [...], "commands": [...]}` object,
/// or null on error. The caller must free the returned string via
/// `vauchi_string_free`.
///
/// # Safety
/// `app` must be a valid pointer created by `vauchi_app_create*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vauchi_app_on_wakeup(app: *mut VauchiApp) -> *mut c_char {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if app.is_null() {
            return std::ptr::null_mut();
        }

        let app = unsafe { &*app };
        let Ok(mut engine_slot) = app.lock_engine() else {
            return std::ptr::null_mut();
        };
        let Some(engine) = engine_slot.as_mut() else {
            return std::ptr::null_mut();
        };

        let notifications = engine.on_wakeup();
        let commands = engine.drain_pending_commands();

        let envelope = serde_json::json!({
            "notifications": notifications,
            "commands": commands,
        });

        to_c_string(&crate::app_presentation::batch_json(
            envelope,
            engine.drain_hardware_commands(),
        ))
    })) {
        Ok(result) => result,
        Err(_) => std::ptr::null_mut(),
    }
}

/// Compose the canonical batch after a test-only navigation.
///
/// Mirrors `vauchi_app_initial_commands`: `initial_commands` re-composes the
/// surface and appends the lifecycle commands the navigation queued, so the
/// seams report the same shape a frontend gets from `vauchi_app_dispatch`.
#[cfg(test)]
fn batch_after_navigation(engine: &mut AppEngine) -> *mut c_char {
    match engine.initial_commands() {
        Ok(commands) => to_c_string(&serde_json::json!({ "commands": commands }).to_string()),
        Err(error) => to_c_string(&serde_json::json!({ "error": error.to_string() }).to_string()),
    }
}

/// Navigate to a screen by name. Returns the resulting Core command batch.
///
/// Supported screen names: "home", "contacts", "exchange", "settings",
/// "help", "backup", "lock", "onboarding", "emergency_shred",
/// "device_linking", "device_management", "duress_pin", "delivery_status",
/// "sync", "recovery", "groups", "privacy", "support",
/// "contact_duplicates", "more".
///
/// Test-only arrange seam: it lets the suite land on a screen without
/// replaying the interactions that lead there. Frontends never construct
/// domain targets — they activate a Core-minted interaction id and render
/// the batch `vauchi_app_dispatch` returns (ADR-066).
///
/// # Safety
/// `handle` must be a valid app handle or null.
/// `screen_name` must be a valid null-terminated C string, or null.
// INLINE_TEST_REQUIRED: cdylib crate-type prevents integration tests in
// tests/; the remaining #[cfg(test)] exports in this file are the test-only
// navigation and lifecycle seams the lib.rs suite drives, kept until the
// suite itself moves to the generic dispatch path.
#[cfg(test)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vauchi_app_navigate_to(
    handle: *mut VauchiApp,
    screen_name: *const c_char,
) -> *mut c_char {
    // SAFETY: handle is checked non-null; screen_name read via from_c_str which checks null and requires NUL-terminated string.
    unsafe {
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if handle.is_null() {
                return std::ptr::null_mut();
            }
            let name = match from_c_str(screen_name) {
                Some(s) => s,
                None => return to_c_string(r#"{"error":"null screen name"}"#),
            };
            let screen = match AppScreen::from_shell_screen_id(&name) {
                Some(s) => s,
                None => return to_c_string(&format!(r#"{{"error":"unknown screen: {}"}}"#, name)),
            };
            let app = &*handle;
            match app
                .lock_engine()
                .ok()
                .as_mut()
                .and_then(|slot| slot.as_mut())
            {
                Some(engine) => {
                    engine.navigate_to(screen);
                    batch_after_navigation(engine)
                }
                None => to_c_string(r#"{"error":"lock poisoned"}"#),
            }
        })) {
            Ok(result) => result,
            Err(_) => std::ptr::null_mut(),
        }
    }
}

/// Navigate back one step. Returns the resulting Core command batch.
///
/// Pops the engine's `AppScreen` nav history, or rewinds one in-engine
/// sub-flow step (the exchange flow). Test-only: frontends forward the OS
/// back gesture as a generic `BackRequested` event through
/// `vauchi_app_dispatch`.
///
/// # Safety
/// `handle` must be a valid app handle or null.
#[cfg(test)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vauchi_app_navigate_back(handle: *mut VauchiApp) -> *mut c_char {
    // SAFETY: handle is checked non-null; ptr was created by Box::into_raw and has not been freed.
    unsafe {
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if handle.is_null() {
                return std::ptr::null_mut();
            }
            let app = &*handle;
            match app
                .lock_engine()
                .ok()
                .as_mut()
                .and_then(|slot| slot.as_mut())
            {
                Some(engine) => {
                    engine.navigate_back();
                    batch_after_navigation(engine)
                }
                None => to_c_string(r#"{"error":"lock poisoned"}"#),
            }
        })) {
            Ok(result) => result,
            Err(_) => std::ptr::null_mut(),
        }
    }
}

/// Get available screens as a JSON array of strings.
///
/// # Safety
/// `handle` must be a valid app handle or null.
#[cfg(test)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vauchi_app_available_screens(handle: *mut VauchiApp) -> *mut c_char {
    // SAFETY: handle is checked non-null; ptr was created by Box::into_raw and has not been freed.
    unsafe {
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if handle.is_null() {
                return std::ptr::null_mut();
            }
            let app = &*handle;
            match app
                .lock_engine()
                .ok()
                .as_mut()
                .and_then(|slot| slot.as_mut())
            {
                Some(engine) => {
                    let screens: Vec<&str> = engine
                        .available_screens()
                        .iter()
                        .map(|s| s.screen_id())
                        .collect();
                    serde_json::to_string(&screens).map_or_else(
                        |e| to_c_string(&format!(r#"{{"error":"{}"}}"#, e)),
                        |j| to_c_string(&j),
                    )
                }
                None => to_c_string(r#"{"error":"lock poisoned"}"#),
            }
        })) {
            Ok(result) => result,
            Err(_) => std::ptr::null_mut(),
        }
    }
}

/// Returns the default landing screen as a C string ("my_info" or "contacts").
///
/// # Safety
/// `handle` must be a valid app handle or null.
#[cfg(test)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vauchi_app_default_screen(handle: *mut VauchiApp) -> *mut c_char {
    // SAFETY: handle is checked non-null; ptr was created by Box::into_raw and has not been freed.
    unsafe {
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if handle.is_null() {
                return std::ptr::null_mut();
            }
            let app = &*handle;
            match app
                .lock_engine()
                .ok()
                .as_mut()
                .and_then(|slot| slot.as_mut())
            {
                Some(engine) => to_c_string(engine.default_screen().screen_id()),
                None => to_c_string("my_info"),
            }
        })) {
            Ok(result) => result,
            Err(_) => std::ptr::null_mut(),
        }
    }
}

/// Get the canonical screen-id of the parent tab the active screen
/// belongs to under the requested layout.
///
/// `layout` selects the tab universe:
/// - `0` = Mobile (5-tab bottom nav, matches `vauchi_app_tab_info`)
/// - `1` = Desktop (14-tab sidebar, matches `vauchi_app_sidebar_items`)
///
/// Returns:
/// - A C string with the parent tab's screen_id (caller must free
///   with `vauchi_string_free`)
/// - Null when the active screen is a transient overlay (Lock,
///   FormDialog) — frontend should leave selection unchanged.
///
/// # Safety
/// `handle` must be a valid app handle or null.
#[cfg(test)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vauchi_app_current_tab_id(
    handle: *mut VauchiApp,
    layout: i32,
) -> *mut c_char {
    // SAFETY: handle is checked non-null; engine lock prevents concurrent access.
    unsafe {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if handle.is_null() {
                return std::ptr::null_mut();
            }
            let layout = match layout {
                0 => TabLayout::Mobile,
                1 => TabLayout::Desktop,
                _ => return std::ptr::null_mut(),
            };
            let app = &*handle;
            let Ok(mut engine_slot) = app.lock_engine() else {
                return std::ptr::null_mut();
            };
            let Some(engine) = engine_slot.as_mut() else {
                return std::ptr::null_mut();
            };
            match engine.current_tab_id(layout) {
                Some(id) => to_c_string(id),
                None => std::ptr::null_mut(),
            }
        }))
        .unwrap_or(std::ptr::null_mut())
    }
}

/// Check whether the app has an identity.
///
/// Returns 1 if an identity exists, 0 if not, -1 on error (null handle, lock failure).
///
/// # Safety
/// `handle` must be a valid app handle or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vauchi_app_has_identity(handle: *mut VauchiApp) -> i32 {
    // SAFETY: handle is checked non-null; engine lock prevents concurrent access.
    unsafe {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if handle.is_null() {
                return -1;
            }
            let app = &*handle;
            app.lock_engine()
                .ok()
                .and_then(|slot| {
                    slot.as_ref()
                        .map(|engine| i32::from(engine.vauchi().has_identity()))
                })
                .unwrap_or(-1)
        }))
        .unwrap_or(-1)
    }
}

/// Create a test identity (DEBUG/testing only).
///
/// Creates an identity with the given display name. No-op if an identity
/// already exists. Returns 0 on success, -1 on error.
///
/// # Safety
/// `handle` must be a valid app handle or null.
/// `display_name` must be a valid null-terminated C string, or null (defaults to "Test User").
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vauchi_app_create_identity(
    handle: *mut VauchiApp,
    display_name: *const c_char,
) -> i32 {
    // SAFETY: handle is checked non-null; display_name is checked null or valid C string.
    unsafe {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if handle.is_null() {
                return -1;
            }
            let app = &mut *handle;
            let name = if display_name.is_null() {
                "Test User".to_string()
            } else {
                from_c_str(display_name).unwrap_or_else(|| "Test User".to_string())
            };
            app.lock_engine()
                .ok()
                .and_then(|mut slot| {
                    slot.as_mut().map(|engine| {
                        if engine.vauchi().has_identity() {
                            return 0; // Already has identity — true no-op
                        }
                        engine
                            .vauchi_mut()
                            .create_identity(&name)
                            .map(|()| 0)
                            .unwrap_or(-1)
                    })
                })
                .unwrap_or(-1)
        }))
        .unwrap_or(-1)
    }
}

/// Notify the engine that the app moved to the background.
///
/// If a password is set and the app is not already locked or in
/// onboarding, navigates to the lock screen and returns the lock
/// screen JSON. Otherwise returns null.
///
/// # Safety
/// `handle` must be a valid app handle or null.
#[unsafe(no_mangle)]
#[cfg(test)]
pub unsafe extern "C" fn vauchi_app_handle_app_backgrounded(handle: *mut VauchiApp) -> *mut c_char {
    // SAFETY: handle is checked non-null; ptr was created by Box::into_raw and has not been freed.
    unsafe {
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if handle.is_null() {
                return std::ptr::null_mut();
            }
            let app = &*handle;
            match app
                .lock_engine()
                .ok()
                .as_mut()
                .and_then(|slot| slot.as_mut())
            {
                Some(engine) => match engine.handle_app_backgrounded() {
                    Some(screen) => serde_json::to_string(&screen).map_or_else(
                        |e| to_c_string(&format!(r#"{{"error":"{}"}}"#, e)),
                        |j| to_c_string(&j),
                    ),
                    None => std::ptr::null_mut(),
                },
                None => to_c_string(r#"{"error":"lock poisoned"}"#),
            }
        })) {
            Ok(result) => result,
            Err(_) => std::ptr::null_mut(),
        }
    }
}

/// Type alias for the C event callback function pointer.
///
/// Called by core when background operations invalidate screen data.
/// `screen_ids_json` is a JSON array of screen ID strings, e.g. `["contacts","sync"]`.
/// `user_data` is the opaque pointer passed to `vauchi_app_set_event_callback`.
///
/// The string is owned by core and must NOT be freed by the caller.
pub type VauchiEventCallback =
    Option<unsafe extern "C" fn(screen_ids_json: *const c_char, user_data: *mut std::ffi::c_void)>;

/// Register a callback for async state-change notifications.
///
/// Core calls `callback` when background operations (sync, delivery,
/// device link) change data that affects rendered screens. Pass null
/// to unregister. `user_data` is forwarded to each callback invocation.
///
/// # Threading
///
/// The callback runs on a dedicated core thread, never under the engine
/// lock, so it may call back into `vauchi_app_*` (vauchi/private#677).
/// Events that arrive before it runs are merged into one call whose
/// `screen_ids_json` lists every affected screen. Calls never overlap. UI
/// work still belongs on the shell's own UI thread.
///
/// # Lifetime
///
/// When this returns, the callback it replaced (or removed, with null) is
/// not running on any other thread and will not be called again, so its
/// `user_data` may be freed. The same holds once `vauchi_app_destroy`
/// returns (vauchi/private#1218).
///
/// Both may therefore block until a running callback returns. A callback
/// must not wait for a thread that might be inside either call (for
/// example, synchronously for the UI thread that destroys the app): post
/// the work and return instead.
///
/// Called from inside the callback itself, neither waits for that call:
/// it continues after they return, and core touches neither the app nor
/// `user_data` once it does. What that invocation still uses must stay
/// valid until it returns.
///
/// # Safety
/// `handle` must be a valid `VauchiApp` pointer. `callback` (if non-null)
/// must be safe to call from any thread. `user_data` must remain valid
/// until the callback is replaced or removed, or the app destroyed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vauchi_app_set_event_callback(
    handle: *mut VauchiApp,
    callback: VauchiEventCallback,
    user_data: *mut std::ffi::c_void,
) {
    if handle.is_null() {
        return;
    }
    // Wrap in Send+Sync wrapper before entering catch_unwind closure
    let handler = callback.map(|cb| EventCallbackHandler { cb, user_data });
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: handle is checked for null above
        let app = unsafe { &*handle };
        // Before any lock is taken: a running callback this waits for may
        // itself need the engine or the locked-start lock.
        app.event_callback.replace(handler);
        if app.is_locked() {
            // Storage still closed: the open wires the engine to the gate.
            return;
        }
        wire_engine_events(app);
    }));
}

/// Connects the open engine's events to the registered callback, or
/// disconnects them when none is registered. The callback itself lives in
/// the gate; this only (re)installs the engine side, so it never waits.
pub(crate) fn wire_engine_events(app: &VauchiApp) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let Ok(mut engine_slot) = app.lock_engine() else {
            return;
        };
        let Some(engine) = engine_slot.as_mut() else {
            return;
        };
        let Ok(mut handler_id_slot) = app.event_handler_id.lock() else {
            return;
        };
        // Read under the engine lock: two wirings that overlap then run one
        // after the other, and the last sees the gate as it is now, so a
        // callback set meanwhile is never left disconnected.
        let registered = app.event_callback.is_set();

        if let Some(old_id) = handler_id_slot.take() {
            engine.vauchi().remove_event_handler(old_id);
        }

        if registered {
            // The engine handler only records the event; the notifier's
            // thread calls the C callback, outside the engine lock, so a
            // callback may call back into vauchi_app_* (vauchi/private#677).
            // It reads the callback from the gate at each delivery, never a
            // copy, so a replaced callback is not called (vauchi/private#1218).
            let gate = std::sync::Arc::clone(&app.event_callback);
            let Ok(notifier) = vauchi_app::event_notifier::EventNotifier::spawn(move |screens| {
                gate.dispatch(&screens);
            }) else {
                return;
            };
            let new_id = engine
                .vauchi()
                .add_event_handler(std::sync::Arc::new(move |event| {
                    notifier.notify(vauchi_app::ui::affected_screens(&event));
                }));
            *handler_id_slot = Some(new_id);
            app.start_content_scheduler();
        }
    }));
}

/// Bundles a C callback function pointer and user_data for cross-thread use.
///
/// # Safety
/// The caller of `vauchi_app_set_event_callback` guarantees that both the
/// callback and `user_data` remain valid and thread-safe for the lifetime
/// of the registration.
#[derive(Clone, Copy)]
pub(crate) struct EventCallbackHandler {
    cb: unsafe extern "C" fn(*const c_char, *mut std::ffi::c_void),
    user_data: *mut std::ffi::c_void,
}

// SAFETY: caller of vauchi_app_set_event_callback guarantees thread-safety
unsafe impl Send for EventCallbackHandler {}
// SAFETY: caller of vauchi_app_set_event_callback guarantees thread-safety
unsafe impl Sync for EventCallbackHandler {}

impl EventCallbackHandler {
    #[cfg(test)]
    pub(crate) fn new(
        cb: unsafe extern "C" fn(*const c_char, *mut std::ffi::c_void),
        user_data: *mut std::ffi::c_void,
    ) -> Self {
        Self { cb, user_data }
    }

    /// Calls the C callback. Only [`crate::callback_gate::CallbackGate`]
    /// calls this, so no call can outlive a replacement.
    pub(crate) fn dispatch(&self, screens: &[String]) {
        // Defensive: validate callback pointer before dereferencing (C14).
        // The C API contract says the caller guarantees validity, but
        // a null check is cheap and prevents UB on misbehaving callers.
        if self.cb as usize == 0 {
            return;
        }
        let screen_ids = crate::platform_event::screens_json(screens);
        if let Ok(json) = std::ffi::CString::new(screen_ids) {
            // SAFETY: caller guarantees callback + user_data are valid;
            // we verified cb is non-null above.
            unsafe {
                (self.cb)(json.as_ptr(), self.user_data);
            }
        }
    }
}

/// Create a new AppEngine with persistent storage and platform keyring.
///
/// Uses `PlatformKeyring` (D-Bus Secret Service on Linux, Keychain on macOS)
/// for secure key storage. Falls back to file-based key storage if the
/// keyring is unavailable.
///
/// Returns null on initialization failure.
///
/// # Safety
/// `data_dir` must be a valid null-terminated C string pointing to a
/// writable directory. `relay_url` must be a valid null-terminated C
/// string, or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vauchi_app_create_with_keyring(
    data_dir: *const c_char,
    relay_url: *const c_char,
) -> *mut VauchiApp {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let dir = match from_c_str(data_dir) {
            Some(d) => d,
            None => return std::ptr::null_mut(),
        };

        let data_path = std::path::PathBuf::from(&dir);
        if std::fs::create_dir_all(&data_path).is_err() {
            return std::ptr::null_mut();
        }

        let mut config = vauchi_core::api::VauchiConfig::with_profile_directory(&data_path);
        if let Some(url) = from_c_str(relay_url) {
            config = config.with_relay_url(url);
        }

        #[cfg(feature = "secure-storage")]
        let keyring: Option<Arc<dyn SecureStorage>> = Some(Arc::new(
            vauchi_core::storage::PlatformKeyring::new("vauchi"),
        ));
        #[cfg(not(feature = "secure-storage"))]
        let keyring: Option<Arc<dyn SecureStorage>> = None;

        open_app(&data_path, config, keyring)
    })) {
        Ok(result) => result,
        Err(_) => std::ptr::null_mut(),
    }
}

/// Import contacts from vCard (.vcf) data.
///
/// Returns a JSON object on success:
/// ```json
/// {
///   "imported": 3,
///   "skipped": 1,
///   "warnings": [
///     {"key": "import.warning.duplicate_uid", "args": {"uid": "abc"}, "legacy_text": "Skipped duplicate (UID: abc)"}
///   ]
/// }
/// ```
///
/// Each warning object carries the stable i18n `key`, a string map of
/// placeholder `args`, and a pre-rendered English `legacy_text` frontends
/// may use as a fallback. The shape matches the UniFFI
/// `MobileImportWarning` record so CABI + UniFFI consumers stay aligned
/// (G6 of the pure-renderer remediation).
///
/// Returns `{"error":"..."}` on failure. Returns null if `handle` or
/// `data` is null.
///
/// The caller must free the returned string with `vauchi_string_free`.
///
/// # Safety
/// `handle` must be a valid app handle or null.
/// `data` must point to at least `data_len` valid bytes, or be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vauchi_app_import_contacts_from_vcf(
    handle: *mut VauchiApp,
    data: *const u8,
    data_len: usize,
) -> *mut c_char {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if handle.is_null() || data.is_null() {
            return std::ptr::null_mut();
        }
        // SAFETY: caller guarantees data points to data_len valid bytes
        let bytes = unsafe { std::slice::from_raw_parts(data, data_len) };
        let app = unsafe { &*handle };
        match app
            .lock_engine()
            .ok()
            .as_mut()
            .and_then(|slot| slot.as_mut())
        {
            Some(engine) => match engine.vauchi().import_contacts_from_vcf(bytes) {
                Ok(result) => {
                    let json = serde_json::json!({
                        "imported": result.imported,
                        "skipped": result.skipped,
                        "warnings": warnings_to_json(&result.warnings),
                    });
                    to_c_string(&json.to_string())
                }
                Err(e) => to_c_string(&format!(r#"{{"error":"{}"}}"#, e)),
            },
            None => to_c_string(r#"{"error":"lock poisoned"}"#),
        }
    })) {
        Ok(result) => result,
        Err(_) => std::ptr::null_mut(),
    }
}

/// Drain pending OS notifications as a JSON array.
///
/// Returns a JSON array of notification objects, e.g.:
/// `[{"event_key":"...","category":"EmergencyAlert","title":"...","body":"...","contact_id":"..."}]`
///
/// Returns `"[]"` if no notifications are pending.
/// Returns null on error (null handle, lock poisoned).
///
/// Frontends should call this after receiving the event callback.
/// Each call clears the buffer — notifications are never returned twice.
///
/// # Safety
/// `handle` must be a valid app handle or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vauchi_app_drain_notifications(handle: *mut VauchiApp) -> *mut c_char {
    // SAFETY: handle is checked non-null; engine lock prevents concurrent access.
    unsafe {
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if handle.is_null() {
                return std::ptr::null_mut();
            }
            let app = &*handle;
            match app
                .lock_engine()
                .ok()
                .as_mut()
                .and_then(|slot| slot.as_mut())
            {
                Some(engine) => {
                    let notifications = engine.drain_pending_notifications();
                    match serde_json::to_string(&notifications) {
                        Ok(json) => to_c_string(&json),
                        Err(_) => to_c_string("[]"),
                    }
                }
                None => std::ptr::null_mut(),
            }
        })) {
            Ok(result) => result,
            Err(_) => std::ptr::null_mut(),
        }
    }
}
