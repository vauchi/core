// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! Core's TLS connections offer the hybrid post-quantum key-exchange group
//! first and send its key share in the first flight (vauchi/private#1564).
//! Each test reads the ClientHello a real agent sends to a local port; no
//! certificate is needed to read it, and the agent's request then fails.

use std::io::Read;
use std::net::{TcpListener, TcpStream};
use std::time::Duration;

use rustls::NamedGroup;
use vauchi_core::network::pinning::PinnedCertificate;
use vauchi_core::network::tls_pinning::build_pinned_agent;

/// How a TLS 1.3 key share for X25519MLKEM768 starts: the group's number
/// (0x11EC) and the length of a client's share, 1216 bytes, ML-KEM-768's
/// 1184-byte key and X25519's 32 (draft-ietf-tls-ecdhe-mlkem).
const HYBRID_KEY_SHARE: [u8; 4] = [0x11, 0xEC, 0x04, 0xC0];

/// The next TLS client to connect: the groups its ClientHello offers, in
/// its order, and whether it carries a hybrid key share.
fn client_hello(listener: TcpListener) -> (Vec<NamedGroup>, bool) {
    let (mut stream, _) = listener.accept().expect("a connection");
    let mut received = Vec::new();
    let mut acceptor = rustls::server::Acceptor::default();
    loop {
        let mut chunk = [0u8; 4096];
        let read = stream.read(&mut chunk).expect("TLS bytes");
        assert!(read > 0, "the client closed before its ClientHello");
        received.extend_from_slice(&chunk[..read]);
        let mut rest = &chunk[..read];
        while !rest.is_empty() {
            acceptor.read_tls(&mut rest).expect("TLS bytes taken");
            if let Some(accepted) = acceptor.accept().expect("a ClientHello") {
                let offered = accepted
                    .client_hello()
                    .named_groups()
                    .expect("the supported groups extension")
                    .to_vec();
                let sends_hybrid_share = received
                    .windows(HYBRID_KEY_SHARE.len())
                    .any(|window| window == HYBRID_KEY_SHARE);
                return (offered, sends_hybrid_share);
            }
        }
    }
}

/// What an agent built with `pins` sends when it connects: the first group
/// it offers, whether it sends a hybrid key share, whether it still offers
/// X25519, and whether its request failed.
fn what_an_agent_sends(pins: &[PinnedCertificate]) -> (Option<NamedGroup>, bool, bool, bool) {
    vauchi_core::network::ensure_rustls_provider_installed();
    let listener = TcpListener::bind("127.0.0.1:0").expect("a local port");
    let address = listener.local_addr().expect("its address");
    let relay = std::thread::spawn(move || client_hello(listener));
    let agent = build_pinned_agent(pins, Duration::from_secs(5), None).expect("an agent");

    let answer = agent
        .get(format!("https://localhost:{}/", address.port()))
        .call();

    // An agent that never reached the listener must fail the test, not
    // leave it waiting: this connection ends the wait with no ClientHello.
    drop(TcpStream::connect(address));
    let (offered, sends_hybrid_share) = relay.join().expect("the relay read a ClientHello");
    (
        offered.first().copied(),
        sends_hybrid_share,
        offered.contains(&NamedGroup::X25519),
        answer.is_err(),
    )
}

// @scenario: relay_transport_security :: Defense in depth
#[test]
fn the_pinned_agent_offers_the_hybrid_group_first_and_sends_its_key_share() {
    let pins = [PinnedCertificate {
        sha256_fingerprint: [0x5a; 32],
    }];

    assert_eq!(
        what_an_agent_sends(&pins),
        (Some(NamedGroup::X25519MLKEM768), true, true, true),
        "(the first group offered, a hybrid key share sent, X25519 still offered, the request \
         failed)"
    );
}

// @scenario: relay_transport_security :: Defense in depth
#[test]
fn the_agent_without_pins_offers_the_hybrid_group_first_and_sends_its_key_share() {
    assert_eq!(
        what_an_agent_sends(&[]),
        (Some(NamedGroup::X25519MLKEM768), true, true, true),
        "(the first group offered, a hybrid key share sent, X25519 still offered, the request \
         failed)"
    );
}
