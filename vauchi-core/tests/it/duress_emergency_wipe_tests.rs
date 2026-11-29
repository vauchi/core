// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The emergency wipe destroys every profile on the device, from duress
//! too: the real profile's files go, not only the mask in front (ADR-080
//! decision 9; vauchi/private#1420).

use vauchi_core::api::{AuthMode, DeviceRemoval, Vauchi, VauchiConfig};
use vauchi_core::crypto::SymmetricKey;

const APP_PIN: &str = "real-pin-2468";
const DURESS_PIN: &str = "135791";

struct Install {
    dir: tempfile::TempDir,
    key: SymmetricKey,
}

impl Install {
    fn new() -> Self {
        Install {
            dir: tempfile::tempdir().unwrap(),
            key: SymmetricKey::generate(),
        }
    }

    /// Relay addresses that lead nowhere: a wipe sends nothing (#910), and
    /// the default relay is production.
    fn open(&self) -> Vauchi {
        let config = VauchiConfig::with_profile_directory(self.dir.path())
            .with_storage_key(self.key.clone())
            .with_relay_url("http://127.0.0.1:9")
            .with_ohttp_relay_url("http://127.0.0.1:9");
        Vauchi::new(config).unwrap()
    }

    fn phone_unlocked_with(&self, credential: &str, expected_mode: AuthMode) -> Vauchi {
        let mut phone = self.open();
        phone.create_identity("Alice").unwrap();
        phone.setup_app_password(APP_PIN).unwrap();
        phone
            .setup_duress_pin_with_biometric_unlock(DURESS_PIN)
            .unwrap();
        assert_eq!(phone.authenticate(credential).unwrap(), expected_mode);
        phone
    }

    /// Whether the profile directory is still on disk, and whether the
    /// install holds an identity once opened again.
    fn left_behind(&self, phone: Vauchi) -> (bool, bool) {
        drop(phone);
        // Read before the reopen, which creates the directory again.
        let directory_on_disk = self.dir.path().exists();
        (directory_on_disk, self.open().has_identity())
    }
}

// @internal
#[test]
fn an_emergency_wipe_after_a_normal_unlock_leaves_nothing() {
    let install = Install::new();
    let mut phone = install.phone_unlocked_with(APP_PIN, AuthMode::Normal);

    phone.perform_emergency_wipe(true).unwrap();

    assert_eq!(install.left_behind(phone), (false, false));
}

// @internal
#[test]
fn an_emergency_wipe_under_duress_destroys_the_real_profile_too() {
    let install = Install::new();
    let mut phone = install.phone_unlocked_with(DURESS_PIN, AuthMode::Duress);

    phone.perform_emergency_wipe(true).unwrap();

    assert_eq!(install.left_behind(phone), (false, false));
}

// @scenario: device_management :: Removing a device in duress mode is the emergency wipe
#[test]
fn removing_my_identity_under_duress_destroys_the_real_profile_too() {
    let install = Install::new();
    let mut phone = install.phone_unlocked_with(DURESS_PIN, AuthMode::Duress);

    let removal = phone.remove_identity_from_this_device(false).unwrap();

    assert_eq!(
        (removal, install.left_behind(phone)),
        (DeviceRemoval::Wiped, (false, false))
    );
}
