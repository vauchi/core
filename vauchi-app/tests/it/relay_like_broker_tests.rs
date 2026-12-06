// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The relay-like link broker answers as the relay does, seen through the
//! client (`HttpTransport`): the relay refuses a claim or a poll on a code
//! it holds no offer under (`relay/src/exchange_broker.rs`,
//! `CodeNotFound`, shown as "invalid or expired code"), and forgets an
//! offer once its response is collected.

#![cfg(feature = "network-http")]

use vauchi_app::orchestrator::device_link_relay::DeviceLinkBroker;
use vauchi_core::network::NetworkError;

use crate::common::relay_like_broker::RelayLikeBroker;

fn not_found(action: &str) -> NetworkError {
    NetworkError::InvalidMessage(format!("{action} failed: invalid or expired code"))
}

// @internal
#[test]
fn a_code_no_offer_minted_is_refused() {
    let broker = RelayLikeBroker::new();

    let claimed = broker.exchange_claim("123456", "eA==");
    let polled = broker.exchange_complete("123456");

    assert_eq!(
        (format!("{claimed:?}"), format!("{polled:?}")),
        (
            format!("{:?}", Err::<String, _>(not_found("exchange_claim"))),
            format!(
                "{:?}",
                Err::<Option<String>, _>(not_found("exchange_complete"))
            )
        ),
    );
}

// @internal
#[test]
fn an_offer_is_forgotten_once_its_response_is_collected() {
    let broker = RelayLikeBroker::new();
    let code = broker.exchange_offer("b2ZmZXI=", None).expect("offered");

    let waiting = broker.exchange_complete(&code);
    let claimed = broker.exchange_claim(&code, "YW5zd2Vy");
    let collected = broker.exchange_complete(&code);
    let again = broker.exchange_complete(&code);

    assert_eq!(
        format!("{waiting:?} {claimed:?} {collected:?} {again:?}"),
        format!(
            "{:?} {:?} {:?} {:?}",
            Ok::<Option<String>, NetworkError>(None),
            Ok::<String, NetworkError>("b2ZmZXI=".into()),
            Ok::<Option<String>, NetworkError>(Some("YW5zd2Vy".into())),
            Err::<Option<String>, _>(not_found("exchange_complete")),
        ),
    );
}
