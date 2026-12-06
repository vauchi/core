// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! An emergency wipe concerns this device only and sends nothing
//! (vauchi/private#910, ADR-033 amendment 2026-10-29).

use vauchi_core::api::{Vauchi, VauchiConfig};
use vauchi_core::contact::Contact;
use vauchi_core::contact_card::ContactCard;
use vauchi_core::crypto::SymmetricKey;
use vauchi_core::identity::Identity;
use vauchi_core::network::OhttpClient;
use vauchi_protocol::ohttp_key::window_of;

use crate::mock_relay::{MockRelay, ReceivedRequest};
use crate::request_limit::TestRequestLimit as _;
use crate::signed_gateway::{NOW, SignedGateway};

/// What the two relays were asked to carry after the wipe began.
pub struct WipeTraffic {
    pub to_the_ohttp_relay: Vec<String>,
    pub to_the_application_relay: Vec<String>,
    pub identity_removed: bool,
}

impl WipeTraffic {
    pub fn assert_nothing_sent(&self) {
        assert_eq!(
            self.to_the_ohttp_relay,
            Vec::<String>::new(),
            "a request reached the OHTTP relay"
        );
        assert_eq!(
            self.to_the_application_relay,
            Vec::<String>::new(),
            "a request reached the application relay"
        );
        assert!(self.identity_removed, "the wipe still removes the identity");
    }
}

/// One install with contacts and both relays configured, wiped through the
/// app's emergency wipe.
pub fn emergency_wipe_traffic(contact_names: &[&str]) -> WipeTraffic {
    let outer = MockRelay::start();
    outer.enable_ohttp_gateway(&SignedGateway::new(0x41), window_of(NOW));
    let application = MockRelay::start();
    let dir = tempfile::tempdir().expect("temp dir");
    let config = VauchiConfig::with_profile_directory(dir.path())
        .with_storage_key(SymmetricKey::generate())
        .with_relay_url(application.url())
        .with_ohttp_relay_url(outer.url())
        .with_test_request_limit();
    let mut vauchi = Vauchi::new(config).expect("create Vauchi");
    vauchi.create_identity("Me").expect("identity");
    vauchi.set_ohttp_key_for_testing(OhttpClient::new(outer.ohttp_key_config()).expect("key"));
    for name in contact_names {
        let peer = Identity::create(name, 0);
        vauchi
            .storage()
            .contacts()
            .save_contact(&Contact::from_exchange(
                *peer.signing_public_key(),
                ContactCard::new(name),
                SymmetricKey::generate(),
                0,
            ))
            .expect("contact");
    }
    let before = (outer.received().len(), application.received().len());

    vauchi.perform_emergency_wipe(true).expect("wipe");

    WipeTraffic {
        to_the_ohttp_relay: described(&outer.received()[before.0..]),
        to_the_application_relay: described(&application.received()[before.1..]),
        identity_removed: vauchi.identity().is_none(),
    }
}

fn described(requests: &[ReceivedRequest]) -> Vec<String> {
    requests
        .iter()
        .map(|request| format!("{} {}", request.method, request.path))
        .collect()
}
