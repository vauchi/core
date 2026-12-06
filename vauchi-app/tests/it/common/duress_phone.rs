// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A phone with an app PIN and a duress PIN on its own storage, reaching
//! the testkit's mock relay the way the engine reaches a relay
//! (vauchi/private#1530, #1536).

use std::time::{SystemTime, UNIX_EPOCH};

use vauchi_app::ui::AppEngine;
use vauchi_core::api::{AuthMode, Vauchi, VauchiConfig};
use vauchi_core::contact::Contact;
use vauchi_core::contact_card::{ContactCard, ContactField, FieldType};
use vauchi_core::crypto::SymmetricKey;
use vauchi_core_testkit::request_limit::TestRequestLimit as _;

use super::mock_relay::MockRelay;

pub const APP_PIN: &str = "real-pin-2468";
pub const DURESS_PIN: &str = "135791";

pub struct Device {
    pub _dir: tempfile::TempDir,
    pub vauchi: Vauchi,
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("after 1970")
        .as_secs()
}

pub fn device_at(mock: &MockRelay, file: &str) -> Device {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut config = VauchiConfig::with_storage_path(dir.path().join(file))
        .with_storage_key(SymmetricKey::generate())
        .with_relay_url(mock.url())
        .with_test_request_limit();
    config.ohttp.allow_direct = true;
    let vauchi = Vauchi::new(config).expect("engine opens");
    Device { _dir: dir, vauchi }
}

/// Alice's phone, holding one contact and unlocked in the normal mode.
pub fn phone_at(mock: &MockRelay) -> (AppEngine, tempfile::TempDir) {
    let Device { _dir, mut vauchi } = device_at(mock, "phone.db");
    vauchi.create_identity("Alice").expect("identity");
    let at = now();
    let mut card = ContactCard::new("Bob");
    card.add_field(ContactField::new(
        FieldType::Phone,
        "Mobile",
        "+41791234567",
        at,
    ))
    .expect("field");
    let contact = Contact::from_exchange([0xB0; 32], card, SymmetricKey::generate(), at);
    vauchi.add_contact(contact).expect("contact");
    vauchi.setup_app_password(APP_PIN).expect("app PIN");
    vauchi
        .setup_duress_pin_with_biometric_unlock(DURESS_PIN)
        .expect("duress PIN");
    assert_eq!(
        vauchi.authenticate(APP_PIN).expect("unlock"),
        AuthMode::Normal
    );
    (AppEngine::new(vauchi), _dir)
}
