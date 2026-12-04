// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A desktop whose keyring holds the storage keys but does not answer, or
//! whose data no key opens, starts on Core's storage-lock screens instead of
//! a null handle (vauchi/private#581). The keyring is platform secure
//! storage, so an in-memory double is the right one; the crypto is real.
//!
//! Traces to: features/storage_key_upgrade.feature

use std::collections::HashMap;
use std::ffi::{CStr, CString};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use vauchi_core::StorageError;
use vauchi_core::api::VauchiConfig;
use vauchi_core::storage::SecureStorage;

use crate::VauchiApp;
use crate::app::open_app;
use crate::app_presentation::{
    vauchi_app_dispatch, vauchi_app_initial_commands, vauchi_app_set_render_context_json,
};

/// A keyring that can stop answering, as the Secret Service does when D-Bus
/// is not up yet.
struct SwitchableKeyring {
    keys: Mutex<HashMap<String, Vec<u8>>>,
    reachable: AtomicBool,
    /// Reads answer and writes do not, as a keyring that is still unlocking.
    writable: AtomicBool,
}

impl SwitchableKeyring {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            keys: Mutex::new(HashMap::new()),
            reachable: AtomicBool::new(true),
            writable: AtomicBool::new(true),
        })
    }

    fn check(&self) -> Result<(), StorageError> {
        if self.reachable.load(Ordering::SeqCst) {
            Ok(())
        } else {
            Err(StorageError::Encryption(
                "Keyring error: service not reachable".into(),
            ))
        }
    }
}

impl SecureStorage for SwitchableKeyring {
    fn save_key(&self, name: &str, key: &[u8]) -> Result<(), StorageError> {
        self.check()?;
        if !self.writable.load(Ordering::SeqCst) {
            return Err(StorageError::Encryption(
                "Keyring error: item is locked".into(),
            ));
        }
        self.keys.lock().unwrap().insert(name.into(), key.to_vec());
        Ok(())
    }
    fn load_key(&self, name: &str) -> Result<Option<Vec<u8>>, StorageError> {
        self.check()?;
        Ok(self.keys.lock().unwrap().get(name).cloned())
    }
    fn delete_key(&self, name: &str) -> Result<(), StorageError> {
        self.check()?;
        self.keys.lock().unwrap().remove(name);
        Ok(())
    }
}

fn open(dir: &tempfile::TempDir, keyring: Arc<dyn SecureStorage>) -> *mut VauchiApp {
    let config = VauchiConfig::with_profile_directory(dir.path());
    let app = open_app(dir.path(), config, Some(keyring));
    assert!(
        !app.is_null(),
        "a storage-key problem must not yield a null handle"
    );
    app
}

fn take_string(ptr: *mut std::ffi::c_char) -> String {
    assert!(!ptr.is_null());
    // SAFETY: the C ABI returned an owned, NUL-terminated string.
    let text = unsafe { CStr::from_ptr(ptr) }.to_str().unwrap().to_owned();
    // SAFETY: freed exactly once, here.
    unsafe { crate::vauchi_string_free(ptr) };
    text
}

fn initial(app: *mut VauchiApp) -> serde_json::Value {
    // SAFETY: `app` is a live handle owned by the test.
    let batch = take_string(unsafe { vauchi_app_initial_commands(app) });
    serde_json::from_str(&batch).unwrap()
}

fn press_primary(app: *mut VauchiApp, batch: &serde_json::Value) -> serde_json::Value {
    let bar = batch["commands"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|c| c.get("SetContextBar"))
        .expect("a context bar");
    let event = serde_json::json!({
        "ActionActivated": {
            "surface_id": bar["surface_id"],
            "interaction_id": bar["bar"]["primary"]["interaction_id"],
        }
    });
    let event = CString::new(event.to_string()).unwrap();
    // SAFETY: `app` is live and `event` is NUL-terminated.
    let reply = take_string(unsafe { vauchi_app_dispatch(app, event.as_ptr()) });
    serde_json::from_str(&reply).unwrap()
}

fn surface(batch: &serde_json::Value) -> String {
    batch["commands"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|c| c.get("SetContextBar"))
        .and_then(|bar| bar["surface_id"].as_str())
        .unwrap_or_default()
        .to_owned()
}

fn destroy(app: *mut VauchiApp) {
    // SAFETY: `app` came from `open_app` and is destroyed exactly once.
    unsafe { crate::vauchi_app_destroy(app) };
}

// @internal
#[test]
fn keyring_held_data_with_the_keyring_not_answering_offers_try_again() {
    let dir = tempfile::tempdir().unwrap();
    let keyring = SwitchableKeyring::new();
    destroy(open(&dir, keyring.clone()));
    keyring.reachable.store(false, Ordering::SeqCst);

    let app = open(&dir, keyring.clone());

    assert_eq!(surface(&initial(app)), "storage_lock.unavailable");
    destroy(app);
}

// @internal
#[test]
fn try_again_opens_once_the_keyring_answers() {
    let dir = tempfile::tempdir().unwrap();
    let keyring = SwitchableKeyring::new();
    destroy(open(&dir, keyring.clone()));
    keyring.reachable.store(false, Ordering::SeqCst);
    let app = open(&dir, keyring.clone());
    let locked = initial(app);

    keyring.reachable.store(true, Ordering::SeqCst);
    let opened = press_primary(app, &locked);

    assert!(
        !surface(&opened).starts_with("storage_lock"),
        "expected the opened app, got {opened}"
    );
    destroy(app);
}

// @internal
#[test]
fn data_no_key_opens_shows_the_unreadable_screen() {
    let dir = tempfile::tempdir().unwrap();
    destroy(open(&dir, SwitchableKeyring::new()));

    let app = open(&dir, SwitchableKeyring::new());

    assert_eq!(surface(&initial(app)), "storage_lock.unreadable");
    destroy(app);
}

// @internal
#[test]
fn data_under_the_file_key_still_opens_with_a_keyring() {
    let dir = tempfile::tempdir().unwrap();
    let config = || VauchiConfig::with_storage_path(dir.path().join("vauchi.db"));
    drop(crate::app::open_with_file_fallback(dir.path(), config()).expect("file-key install"));

    let app = open(&dir, SwitchableKeyring::new());

    assert!(!surface(&initial(app)).starts_with("storage_lock"));
    destroy(app);
}

/// Opens the action menu and activates its only item, Start over.
fn choose_start_over(app: *mut VauchiApp, batch: &serde_json::Value) -> serde_json::Value {
    let bar = batch["commands"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|c| c.get("SetContextBar"))
        .expect("a context bar")
        .clone();
    let dispatch = |interaction: &serde_json::Value| {
        let event = serde_json::json!({
            "ActionActivated": { "surface_id": bar["surface_id"], "interaction_id": interaction }
        });
        let event = CString::new(event.to_string()).unwrap();
        // SAFETY: `app` is live and `event` is NUL-terminated.
        let reply = take_string(unsafe { vauchi_app_dispatch(app, event.as_ptr()) });
        serde_json::from_str::<serde_json::Value>(&reply).unwrap()
    };
    let menu = dispatch(&bar["bar"]["secondary"]["interaction_id"]);
    let item = menu["commands"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|c| c.get("PresentOverlay"))
        .expect("the action menu")["overlay"]["items"][0]["interaction_id"]
        .clone();
    dispatch(&item)
}

// @internal
#[test]
fn starting_over_on_the_desktop_opens_a_fresh_install() {
    let dir = tempfile::tempdir().unwrap();
    let first = open(&dir, SwitchableKeyring::new());
    // SAFETY: `first` is live; a null display name means the default.
    assert_eq!(
        unsafe { crate::vauchi_app_create_identity(first, std::ptr::null()) },
        0
    );
    destroy(first);
    let app = open(&dir, SwitchableKeyring::new());
    let confirm = choose_start_over(app, &initial(app));
    assert_eq!(surface(&confirm), "storage_lock.confirm_start_over");

    let fresh = press_primary(app, &confirm);

    assert!(!surface(&fresh).starts_with("storage_lock"), "got {fresh}");
    // SAFETY: `app` is live.
    assert_eq!(unsafe { crate::vauchi_app_has_identity(app) }, 0);
    destroy(app);
}

// @internal
#[test]
fn a_fresh_install_whose_keyring_refuses_writes_offers_try_again() {
    let dir = tempfile::tempdir().unwrap();
    let keyring = SwitchableKeyring::new();
    keyring.writable.store(false, Ordering::SeqCst);

    let app = open(&dir, keyring.clone());

    assert_eq!(surface(&initial(app)), "storage_lock.unavailable");
    assert!(keyring.keys.lock().unwrap().is_empty());
    destroy(app);
}

// @internal
#[test]
fn try_again_opens_the_fresh_install_once_the_keyring_takes_writes() {
    let dir = tempfile::tempdir().unwrap();
    let keyring = SwitchableKeyring::new();
    keyring.writable.store(false, Ordering::SeqCst);
    let app = open(&dir, keyring.clone());
    let locked = initial(app);

    keyring.writable.store(true, Ordering::SeqCst);
    let opened = press_primary(app, &locked);

    assert!(
        !surface(&opened).starts_with("storage_lock"),
        "got {opened}"
    );
    assert!(
        keyring
            .keys
            .lock()
            .unwrap()
            .contains_key("storage_bootstrap")
    );
    destroy(app);
}

/// The in-app wipe, as `AppEngine` runs it for the wipe screens.
fn wipe(app: *mut VauchiApp) {
    // SAFETY: `app` is a live handle owned by the test.
    let app = unsafe { &*app };
    let mut slot = app.engine.lock().unwrap();
    let engine = slot.as_mut().expect("an open engine");
    engine.vauchi_mut().perform_emergency_wipe(true).unwrap();
    engine.mark_storage_shredded();
}

// @internal
#[test]
fn after_a_wipe_the_next_identity_survives_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let keyring = SwitchableKeyring::new();
    let app = open(&dir, keyring.clone());
    // SAFETY: `app` is live; a null display name means the default.
    assert_eq!(
        unsafe { crate::vauchi_app_create_identity(app, std::ptr::null()) },
        0
    );

    wipe(app);
    // SAFETY: `app` is live; a null display name means the default.
    let created = unsafe { crate::vauchi_app_create_identity(app, std::ptr::null()) };
    destroy(app);
    let restarted = open(&dir, keyring.clone());

    assert_eq!(created, 0, "no identity could be created after the wipe");
    // SAFETY: `restarted` is live.
    assert_eq!(
        unsafe { crate::vauchi_app_has_identity(restarted) },
        1,
        "the identity created after the wipe did not survive a restart"
    );
    destroy(restarted);
}

// @internal
#[test]
fn a_render_context_pushed_while_locked_reaches_the_opened_app() {
    let dir = tempfile::tempdir().unwrap();
    let keyring = SwitchableKeyring::new();
    destroy(open(&dir, keyring.clone()));
    keyring.reachable.store(false, Ordering::SeqCst);
    let app = open(&dir, keyring.clone());
    let locked = initial(app);
    let json = CString::new(r#"{"system_locale":"fr-CH"}"#).unwrap();

    // SAFETY: `app` is live and `json` is NUL-terminated.
    assert_eq!(
        unsafe { vauchi_app_set_render_context_json(app, json.as_ptr()) },
        0
    );
    keyring.reachable.store(true, Ordering::SeqCst);
    press_primary(app, &locked);

    // SAFETY: `app` is live and owned by this test.
    let opened = unsafe { &*app };
    let engine = opened.lock_engine().unwrap();
    assert_eq!(
        engine.as_ref().unwrap().render_context().resolved_locale(),
        vauchi_app::i18n::Locale::FRENCH
    );
    drop(engine);
    destroy(app);
}

fn dispatch(app: *mut VauchiApp, event: serde_json::Value) -> serde_json::Value {
    let event = CString::new(event.to_string()).unwrap();
    // SAFETY: `app` is live and `event` is NUL-terminated.
    let reply = take_string(unsafe { vauchi_app_dispatch(app, event.as_ptr()) });
    serde_json::from_str(&reply).unwrap()
}

fn commands(batch: &serde_json::Value, field: &str) -> Vec<vauchi_core::Command> {
    serde_json::from_value(batch[field].clone()).unwrap_or_default()
}

fn only_display(commands: &[vauchi_core::Command]) -> bool {
    commands
        .iter()
        .all(|command| command.target() == vauchi_core::CommandTarget::Display)
}

// @internal — a hardware shell that reports before storage opens stays attached
// to the app that opens afterwards (ADR-077).
#[test]
fn a_hardware_report_made_while_locked_reaches_the_opened_app() {
    let dir = tempfile::tempdir().unwrap();
    let keyring = SwitchableKeyring::new();
    destroy(open(&dir, keyring.clone()));
    keyring.reachable.store(false, Ordering::SeqCst);
    let app = open(&dir, keyring.clone());
    let locked = initial(app);
    dispatch(
        app,
        serde_json::json!({"HardwareCapabilitiesReported": {"capabilities": {"has_ble": true}}}),
    );

    keyring.reachable.store(true, Ordering::SeqCst);
    let opened = press_primary(app, &locked);
    let wakeup = dispatch(app, serde_json::json!("WakeupFired"));

    assert!(
        !surface(&opened).starts_with("storage_lock"),
        "expected the opened app, got {opened}"
    );
    assert!(only_display(&commands(&opened, "commands")), "got {opened}");
    assert!(only_display(&commands(&wakeup, "commands")), "got {wakeup}");
    assert!(
        commands(&wakeup, "hardware")
            .iter()
            .any(|command| matches!(command, vauchi_core::Command::ScheduleWakeup { .. })),
        "got {wakeup}"
    );
    destroy(app);
}

/// A profile whose saved notice state cannot be trusted opens to Core's
/// reset, and confirming it leaves no anchor (vauchi/private#1492).
#[cfg(feature = "notice-core")]
// @internal
#[test]
fn a_profile_the_rollback_guard_refuses_opens_to_the_reset() {
    let dir = tempfile::tempdir().unwrap();
    let keyring = SwitchableKeyring::new();
    let mut profile = vauchi_core::api::Vauchi::with_secure_storage(
        VauchiConfig::with_profile_directory(dir.path()),
        keyring.clone(),
    )
    .unwrap();
    profile.create_identity("Alice").unwrap();
    drop(profile);
    let later_state = vauchi_core::notice::rollback_guard::Anchor::State([9; 16]);
    keyring
        .save_key("notice_anchor", &later_state.to_bytes())
        .unwrap();

    let app = open(&dir, keyring.clone());
    let reset = initial(app);
    let confirm = press_primary(app, &reset);
    let _started_over = press_primary(app, &confirm);

    assert_eq!(
        (
            surface(&reset),
            surface(&confirm),
            keyring.load_key("notice_anchor").unwrap().is_none()
        ),
        (
            "storage_lock.untrusted".to_owned(),
            "storage_lock.confirm_start_over".to_owned(),
            true
        )
    );
    destroy(app);
}

/// The real password refused by the guard while the app runs: the next
/// batch is the reset, not the app's screens (vauchi/private#1492).
#[cfg(feature = "notice-core")]
// @internal
#[test]
fn a_refused_real_password_replaces_the_running_app_with_the_reset() {
    const PASSWORD: &str = "correct-horse-battery-staple-app";
    let dir = tempfile::tempdir().unwrap();
    let keyring = SwitchableKeyring::new();
    let app = open(&dir, keyring.clone());
    // SAFETY: `app` is a live handle owned by the test.
    let running = unsafe { &*app };
    let with_engine = |act: &mut dyn FnMut(&mut vauchi_core::api::Vauchi)| {
        let mut slot = running.lock_engine().unwrap();
        act(slot.as_mut().expect("the app is open").vauchi_mut());
    };
    with_engine(&mut |vauchi| {
        vauchi.create_identity("Alice").unwrap();
        vauchi.setup_app_password(PASSWORD).unwrap();
    });
    keyring
        .save_key(
            "notice_anchor",
            &vauchi_core::notice::rollback_guard::Anchor::State([9; 16]).to_bytes(),
        )
        .unwrap();
    let mut unlocked = None;
    with_engine(&mut |vauchi| unlocked = Some(vauchi.authenticate(PASSWORD).is_ok()));

    let shown = initial(app);

    assert_eq!(
        (unlocked, surface(&shown)),
        (Some(false), "storage_lock.untrusted".to_owned())
    );
    destroy(app);
}

/// What a C ABI string answer said; `null` where it returned none.
#[cfg(feature = "notice-core")]
fn said(ptr: *mut std::ffi::c_char) -> String {
    if ptr.is_null() {
        "null".to_owned()
    } else {
        take_string(ptr)
    }
}

/// Every C ABI entry point that reaches the app, called between the refused
/// real password and the reset, answers with nothing of the profile:
/// neither its name nor its public id, and no identity (red-team F1,
/// vauchi/private#1492).
#[cfg(feature = "notice-core")]
// @internal
#[test]
fn no_c_abi_entry_point_reads_a_profile_refused_at_the_unlock() {
    const PASSWORD: &str = "correct-horse-battery-staple-app";
    let dir = tempfile::tempdir().unwrap();
    let keyring = SwitchableKeyring::new();
    let app = open(&dir, keyring.clone());
    // SAFETY: `app` is a live handle owned by the test.
    let running = unsafe { &*app };
    let mut marks = vec!["Alice".to_owned()];
    {
        let mut slot = running.lock_engine().unwrap();
        let vauchi = slot.as_mut().expect("the app is open").vauchi_mut();
        vauchi.create_identity("Alice").unwrap();
        vauchi.setup_app_password(PASSWORD).unwrap();
        marks.push(vauchi.public_id().unwrap());
    }
    keyring
        .save_key(
            "notice_anchor",
            &vauchi_core::notice::rollback_guard::Anchor::State([9; 16]).to_bytes(),
        )
        .unwrap();
    let unlocked = {
        let mut slot = running.lock_engine().unwrap();
        let vauchi = slot.as_mut().expect("the app is open").vauchi_mut();
        vauchi.authenticate(PASSWORD).is_ok()
    };

    let locale = CString::new("en").unwrap();
    let screen = CString::new("contacts").unwrap();
    // SAFETY: `app` is live; every pointer passed is NUL-terminated and
    // every string returned is freed once by `said`.
    let answers = unsafe {
        [
            (
                "has_identity",
                crate::vauchi_app_has_identity(app).to_string(),
            ),
            (
                "available_screens",
                said(crate::vauchi_app_available_screens(app)),
            ),
            (
                "default_screen",
                said(crate::vauchi_app_default_screen(app)),
            ),
            (
                "current_tab_id",
                said(crate::vauchi_app_current_tab_id(app, 0)),
            ),
            (
                "tab_info",
                said(crate::vauchi_app_tab_info(app, locale.as_ptr())),
            ),
            (
                "sidebar_items",
                said(crate::vauchi_app_sidebar_items(app, locale.as_ptr())),
            ),
            (
                "navigate_to",
                said(crate::vauchi_app_navigate_to(app, screen.as_ptr())),
            ),
            ("navigate_back", said(crate::vauchi_app_navigate_back(app))),
            (
                "poll_notifications",
                said(crate::vauchi_app_poll_notifications(app)),
            ),
            (
                "drain_notifications",
                said(crate::vauchi_app_drain_notifications(app)),
            ),
            ("on_wakeup", said(crate::vauchi_app_on_wakeup(app))),
            (
                "handle_app_backgrounded",
                said(crate::vauchi_app_handle_app_backgrounded(app)),
            ),
            ("initial_commands", said(vauchi_app_initial_commands(app))),
        ]
    };
    let reading: Vec<&str> = answers
        .iter()
        .filter(|(_, answer)| marks.iter().any(|mark| answer.contains(mark.as_str())))
        .map(|(entry, _)| *entry)
        .collect();

    assert_eq!(
        (unlocked, reading, answers[0].1.as_str()),
        (false, Vec::<&str>::new(), "0"),
        "{answers:#?}"
    );
    destroy(app);
}
