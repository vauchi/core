// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The Link card payload a profile deposits, signed as its app signs it:
//! carrying the profile's device registry, proved by its device key
//! (vauchi/private#1572).

use vauchi_core::Vauchi;
use vauchi_core::contact_card::ContactCard;
use vauchi_core::exchange::link_mode::{
    LinkExchangeBinding, serialize_link_card_payload_with_registry,
};

/// `profile`'s card payload for `binding`, depositing `exchange_public`.
pub fn signed_link_card(
    profile: &Vauchi,
    exchange_public: &[u8; 32],
    relay_url: &str,
    card: &ContactCard,
    binding: &LinkExchangeBinding,
) -> Vec<u8> {
    let (registry, device_key) = profile
        .cohort_exchange_bootstrap()
        .expect("the profile can carry its registry");
    serialize_link_card_payload_with_registry(
        profile.identity().expect("identity").signing_keypair(),
        exchange_public,
        relay_url,
        card,
        binding,
        &registry,
        &device_key,
    )
}
