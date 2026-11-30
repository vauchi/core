// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

use vauchi_core::{AuthMode, ContactCard, Vauchi};

use crate::helpers::setup_alice_bob_exchange;

const REAL_ALERT: &str = "REAL-DISTRESS-MARKER";

pub struct DuressSession {
    pub vauchi: Vauchi,
    pub real_public_id: String,
    pub real_contact_id: String,
}

/// Sets the app password, the duress PIN and one decoy contact on this identity.
pub fn configure(vauchi: &mut Vauchi) {
    vauchi
        .setup_app_password("normal-pin-1234")
        .expect("app password");
    vauchi
        .setup_duress_pin_with_biometric_unlock("112233")
        .expect("duress PIN");
    vauchi
        .add_decoy_contact("decoy-dana", "Decoy Dana", &ContactCard::new("Decoy Dana"))
        .expect("decoy");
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
        vauchi.authenticate("112233").expect("unlock"),
        AuthMode::Duress
    );
}

pub fn duress_session() -> DuressSession {
    let mut session = configured_profile();
    unlock(&mut session.vauchi);
    session
}
