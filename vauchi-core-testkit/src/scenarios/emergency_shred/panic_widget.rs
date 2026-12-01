// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The home-screen widget's shred on a device whose app is locked: the lock
//! is a real `Vauchi` on the device's database, and its state is read before
//! and after the shred.

use vauchi_core::AuthMode;
use vauchi_core::api::{Vauchi, VauchiConfig, widget_panic_shred};
use vauchi_core::storage::DeletionState;

use super::ShredDevice;

const APP_PASSWORD: &str = "an app password nobody types";

/// What the app guarding a device's data said of itself.
pub(super) struct AppLock {
    pub(super) guarded: bool,
    pub(super) mode: AuthMode,
}

impl ShredDevice {
    fn app_config(&self) -> VauchiConfig {
        VauchiConfig::with_storage_path(self.path("vauchi.db"))
            .with_storage_key(self.storage_key.clone())
    }

    /// The app asks for a password: one is set on this device's database,
    /// and the app, opened again, waits for it.
    pub fn lock_the_app(&mut self) {
        {
            let mut setting_up = Vauchi::new(self.app_config()).unwrap();
            setting_up.create_identity("Me").unwrap();
            setting_up.setup_app_password(APP_PASSWORD).unwrap();
        }
        let app = Vauchi::new(self.app_config()).unwrap();
        assert!(
            app.is_password_enabled().unwrap(),
            "the app has no password to wait for"
        );
        assert_eq!(
            app.auth_mode(),
            AuthMode::Unauthenticated,
            "the reopened app is already unlocked"
        );
        self.app = Some(Box::new(app));
    }

    /// Breaks one property for the tests that show an assertion refusing
    /// it: the app is unlocked with its password before the widget runs.
    pub fn unlock_the_app(&mut self) {
        let app = self.app.as_mut().expect("the app is not locked");
        assert_eq!(app.authenticate(APP_PASSWORD).unwrap(), AuthMode::Normal);
    }

    /// The shred the home-screen widget runs: it is given a data directory
    /// and a keychain, and no password.
    pub fn widget_shred(&mut self) {
        self.widget_shred_while(|_| {});
    }

    /// Breaks one property for the tests that show an assertion refusing
    /// it: the app is unlocked while the widget shred runs.
    pub fn widget_shred_while_the_app_unlocks(&mut self) {
        self.widget_shred_while(|app| {
            app.authenticate(APP_PASSWORD).unwrap();
        });
    }

    fn widget_shred_while(&mut self, meanwhile: impl FnOnce(&mut Vauchi)) {
        self.deletion_scheduled_before_panic = Some(matches!(
            self.deletion_state(),
            DeletionState::Scheduled { .. }
        ));
        self.app_when_the_widget_ran = self.app.as_ref().map(|app| AppLock {
            guarded: app.is_password_enabled().unwrap(),
            mode: app.auth_mode(),
        });
        if let Some(app) = self.app.as_mut() {
            meanwhile(app);
        }
        self.report = Some(widget_panic_shred(self.dir.path(), &self.keys).unwrap());
    }

    /// The widget shred ran against an app that asked for its password, and
    /// left it asking: the app's lock state is the same after the shred as
    /// before it, with nothing typed in between.
    pub fn assert_widget_needed_no_unlock(&self) {
        assert!(self.report.is_some(), "the widget shred did not run");
        let before = self
            .app_when_the_widget_ran
            .as_ref()
            .expect("the app was not locked when the widget ran");
        assert!(
            before.guarded && before.mode == AuthMode::Unauthenticated,
            "the app was not locked when the widget ran"
        );
        assert_eq!(
            self.app.as_ref().unwrap().auth_mode(),
            before.mode,
            "the lock state changed while the widget shred ran"
        );
    }

    /// The lock stood in the widget's way no further than a password the
    /// widget never had: everything it protected is gone and the app is
    /// still locked.
    pub fn assert_lock_did_not_hold_back_the_widget_shred(&self) {
        self.assert_widget_needed_no_unlock();
        self.assert_every_key_destroyed();
        self.assert_all_local_data_wiped();
    }
}
