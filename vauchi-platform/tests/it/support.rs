// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Shared arrange helpers for the platform integration tests: an in-memory
//! platform keychain and complete legacy identity fixtures.

use std::collections::HashMap;
use std::sync::Mutex;

use vauchi_platform::{KeychainError, MobilePlatformKeychain, PlatformAppEngine};

pub struct FakeKeychain {
    pub store: Mutex<HashMap<String, Vec<u8>>>,
}

impl FakeKeychain {
    pub fn new() -> Self {
        Self {
            store: Mutex::new(HashMap::new()),
        }
    }
}

impl MobilePlatformKeychain for FakeKeychain {
    fn save_key(&self, name: String, key: Vec<u8>) -> Result<(), KeychainError> {
        self.store.lock().unwrap().insert(name, key);
        Ok(())
    }
    fn load_key(&self, name: String) -> Result<Option<Vec<u8>>, KeychainError> {
        Ok(self.store.lock().unwrap().get(&name).cloned())
    }
    fn delete_key(&self, name: String) -> Result<(), KeychainError> {
        self.store.lock().unwrap().remove(&name);
        Ok(())
    }
}

/// Arrange a complete legacy identity for non-onboarding protocol tests.
pub fn drive_onboarding(engine: &PlatformAppEngine) {
    engine
        .dispatch_domain_command(vauchi_platform::DomainCommand::CreateIdentity {
            display_name: "Alice".to_string(),
        })
        .expect("create legacy identity");
    for _ in 0..5 {
        engine
            .dispatch_domain_command(vauchi_platform::DomainCommand::AdvanceOnboarding)
            .expect("complete legacy onboarding progress");
    }
}

/// A handle to a [`FakeKeychain`] the test keeps reading after handing it
/// to Core, which takes the keychain by value.
#[derive(Clone)]
pub struct SharedKeychain(pub std::sync::Arc<FakeKeychain>);

impl SharedKeychain {
    pub fn new() -> Self {
        Self(std::sync::Arc::new(FakeKeychain::new()))
    }

    pub fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.0.store.lock().unwrap().keys().cloned().collect();
        names.sort();
        names
    }
}

impl MobilePlatformKeychain for SharedKeychain {
    fn save_key(&self, name: String, key: Vec<u8>) -> Result<(), KeychainError> {
        self.0.save_key(name, key)
    }
    fn load_key(&self, name: String) -> Result<Option<Vec<u8>>, KeychainError> {
        self.0.load_key(name)
    }
    fn delete_key(&self, name: String) -> Result<(), KeychainError> {
        self.0.delete_key(name)
    }
}

/// The sibling `locales` checkout. Prefers `VAUCHI_LOCALES_DIR` (exported by
/// CI and `just mutants-diff`) because cargo-mutants builds a temp copy where
/// the relative sibling does not exist.
pub fn locales_dir() -> std::path::PathBuf {
    let (dir, source) = match std::env::var_os("VAUCHI_LOCALES_DIR") {
        Some(dir) => (std::path::PathBuf::from(dir), "VAUCHI_LOCALES_DIR"),
        None => (
            std::path::PathBuf::from(
                std::env::var("CARGO_MANIFEST_DIR")
                    .expect("CARGO_MANIFEST_DIR is set by cargo test and cargo nextest"),
            )
            .join("../../locales"),
            "the sibling checkout beside core",
        ),
    };
    // Same check and wording as vauchi-core's tests/it/common (private#879).
    assert!(
        dir.join("en.json").is_file(),
        "no locales checkout at {dir} ({source}): en.json is missing.\n  \
         Clone it: git clone git@gitlab.com:vauchi/locales.git {dir}\n  \
         or run `just setup` from the workspace root, \
         or set VAUCHI_LOCALES_DIR to a locales checkout",
        dir = dir.display(),
    );
    dir
}
