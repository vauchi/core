// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

use vauchi_core::crypto::ratchet::DoubleRatchetState;
use vauchi_core::exchange::X25519KeyPair;
use vauchi_core::{SymmetricKey, Vauchi};

use super::helpers::setup_alice_bob_exchange;

pub(crate) fn bob_initiator() -> (Vauchi, Vauchi, String, String) {
    let (alice, bob, _, bob_contact_id, alice_contact_id) = bob_initiator_with_secret();
    (alice, bob, bob_contact_id, alice_contact_id)
}

pub(crate) fn bob_initiator_with_secret() -> (Vauchi, Vauchi, SymmetricKey, String, String) {
    let (alice_wb, bob_wb, shared_secret, bob_contact_id, alice_contact_id) =
        setup_alice_bob_exchange();

    let alice_dh = X25519KeyPair::generate();
    let bob_ratchet =
        DoubleRatchetState::initialize_initiator(&shared_secret, *alice_dh.public_key()).unwrap();
    let alice_ratchet = DoubleRatchetState::initialize_responder(&shared_secret, alice_dh);

    alice_wb
        .storage()
        .ratchets()
        .save_ratchet_state(&bob_contact_id, &alice_ratchet, false)
        .unwrap();
    bob_wb
        .storage()
        .ratchets()
        .save_ratchet_state(&alice_contact_id, &bob_ratchet, true)
        .unwrap();

    (
        alice_wb,
        bob_wb,
        shared_secret,
        bob_contact_id,
        alice_contact_id,
    )
}
