// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

use vauchi_core::{AuthMode, ContactCard, Vauchi};

use crate::helpers::setup_alice_bob_exchange;

pub const APP_PIN: &str = "normal-pin-1234";
pub const DURESS_PIN: &str = "112233";
pub const DECOY_NAME: &str = "Decoy Dana";
const REAL_ALERT: &str = "REAL-DISTRESS-MARKER";

pub struct DuressSession {
    pub vauchi: Vauchi,
    pub real_public_id: String,
    pub real_contact_id: String,
}

/// Sets the app password and the duress PIN on this identity.
pub fn configure_credentials(vauchi: &mut Vauchi) {
    vauchi.setup_app_password(APP_PIN).expect("app password");
    vauchi
        .setup_duress_pin_with_biometric_unlock(DURESS_PIN)
        .expect("duress PIN");
}

pub fn add_decoy(vauchi: &Vauchi) {
    vauchi
        .add_decoy_contact("decoy-dana", DECOY_NAME, &ContactCard::new(DECOY_NAME))
        .expect("decoy");
}

/// Sets the app password, the duress PIN and one decoy contact on this identity.
pub fn configure(vauchi: &mut Vauchi) {
    configure_credentials(vauchi);
    add_decoy(vauchi);
}

/// Alice has exchanged with Bob, configured duress and listed him for the emergency broadcast.
pub fn configured_profile() -> DuressSession {
    let (mut alice, _bob, _secret, bob_id, _alice_id) = setup_alice_bob_exchange();
    let real_public_id = alice.public_id().expect("public id");
    configure(&mut alice);
    alice
        .configure_emergency_broadcast(vec![bob_id.clone()], REAL_ALERT.into(), false)
        .expect("emergency broadcast");
    DuressSession {
        vauchi: alice,
        real_public_id,
        real_contact_id: bob_id,
    }
}

pub fn unlock(vauchi: &mut Vauchi) {
    assert_eq!(
        vauchi.authenticate(DURESS_PIN).expect("unlock"),
        AuthMode::Duress
    );
}

pub fn duress_session() -> DuressSession {
    let mut session = configured_profile();
    unlock(&mut session.vauchi);
    session
}
