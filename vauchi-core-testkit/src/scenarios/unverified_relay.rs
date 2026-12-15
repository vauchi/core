// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! An OHTTP relay whose certificate a test CA issued, so the app cannot
//! verify it (vauchi/private#896), and Alice with one contact pointed at it.
//! No bundled root trusts that CA, so every request meets the chain check.

use std::net::TcpListener;
use std::thread::JoinHandle;

use vauchi_core::ImportSource;
use vauchi_core::api::{Vauchi, VauchiConfig};
use vauchi_core::contact::Contact;
use vauchi_core::contact_card::ContactCard;
use vauchi_core::crypto::SymmetricKey;
use vauchi_core::network::tls_pinning::serve_one_connection_with_the_test_certificate;

use crate::signed_gateway::SignedGateway;

/// The gateway whose anchor an anchored Alice trusts.
pub const GATEWAY_SEED: u8 = 0x41;

/// A relay address with nothing answering yet.
pub struct UnverifiedRelay {
    pub url: String,
    listener: TcpListener,
}

impl UnverifiedRelay {
    pub fn bind() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!(
            "https://localhost:{}",
            listener.local_addr().unwrap().port()
        );
        Self { url, listener }
    }

    /// Alice with one contact, her OHTTP relay this one; with an OHTTP
    /// anchor when `anchored`, so a connect fetches the signed key here.
    pub fn alice_with_a_contact(&self, anchored: bool) -> (Vauchi, tempfile::TempDir) {
        alice_with_a_contact_at(&self.url, anchored)
    }

    /// Answers the next connection with the test certificate; the handle
    /// gives the application bytes it read.
    pub fn serve_the_test_certificate(self) -> JoinHandle<Vec<u8>> {
        std::thread::spawn(move || serve_one_connection_with_the_test_certificate(&self.listener))
    }

    /// Closes the next connection unanswered, then answers the one after
    /// with the test certificate.
    pub fn close_one_then_serve_the_test_certificate(self) -> JoinHandle<Vec<u8>> {
        std::thread::spawn(move || {
            drop(self.listener.accept().unwrap());
            serve_one_connection_with_the_test_certificate(&self.listener)
        })
    }

    /// Closes the next connection unanswered.
    pub fn close_one(self) -> JoinHandle<()> {
        std::thread::spawn(move || drop(self.listener.accept().unwrap()))
    }
}

/// Alice with one contact, her OHTTP relay at `ohttp_relay_url`; with an
/// OHTTP anchor when `anchored`, so a connect fetches the signed key there.
pub fn alice_with_a_contact_at(
    ohttp_relay_url: &str,
    anchored: bool,
) -> (Vauchi, tempfile::TempDir) {
    let dir = tempfile::tempdir().expect("tempdir");
    let config = VauchiConfig::with_storage_path(dir.path().join("vauchi.db"))
        .with_storage_key(SymmetricKey::generate());
    let config = if anchored {
        config.with_relay(
            "http://127.0.0.1:1",
            SignedGateway::new(GATEWAY_SEED).anchor(),
        )
    } else {
        config.with_relay_url("http://127.0.0.1:1")
    }
    .with_ohttp_relay_url(ohttp_relay_url.to_string());
    let mut vauchi = Vauchi::new(config).expect("vauchi");
    vauchi.create_identity("Alice").expect("identity");
    vauchi
        .add_contact(Contact::from_import(
            "contact-Bob".into(),
            ContactCard::new("Bob"),
            ImportSource::VcardFile,
            None,
            0,
        ))
        .expect("contact");
    (vauchi, dir)
}
