// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The relay's exchange broker (`relay/src/exchange_broker.rs`) for engines
//! that reach the mock relay through their own `HttpTransport`: the relay
//! mints six-digit codes, takes one claim per offer, hands the claim over
//! once on complete and then forgets the offer, and refuses a payload over
//! 64 KiB. Answers are what the relay puts inside an OHTTP reply, so the
//! client reads them as it does in production. An explicit lifetime is
//! checked against the relay's bounds, but offers never expire here; the
//! offer cap and rate limits are not modeled either.

use std::collections::HashMap;

use serde_json::{Value, json};
use vauchi_protocol::v2::{
    V2ExchangeClaimRequest, V2ExchangeCompleteRequest, V2ExchangeOfferRequest,
};

/// `MAX_EXCHANGE_PAYLOAD_BYTES` (`relay/src/exchange_broker.rs:48`).
const MAX_PAYLOAD_BYTES: usize = 64 * 1024;
const BAD_PAYLOAD: &str = "bad exchange payload";
/// The relay's bounds on an explicit offer lifetime
/// (`relay/src/exchange_broker.rs:39-43`).
const MIN_LIFETIME_SECS: u64 = 30;
const MAX_LIFETIME_SECS: u64 = 3_600;

#[derive(Default)]
pub(super) struct ExchangeStore {
    offers: HashMap<String, Offer>,
    minted: u32,
}

struct Offer {
    payload: String,
    response: Option<String>,
}

impl ExchangeStore {
    /// The answer to `POST /v2/exchange_<action>`; `None` for a path the
    /// relay does not serve.
    pub(super) fn reply(&mut self, action: &str, body: &[u8]) -> Option<Value> {
        let answer = match action {
            "offer" => serde_json::from_slice::<V2ExchangeOfferRequest>(body)
                .map_err(|_| BAD_PAYLOAD)
                .and_then(|r| self.offer(r.payload, r.expires_secs)),
            "claim" => serde_json::from_slice::<V2ExchangeClaimRequest>(body)
                .map_err(|_| BAD_PAYLOAD)
                .and_then(|r| self.claim(&r.code, r.response)),
            "complete" => serde_json::from_slice::<V2ExchangeCompleteRequest>(body)
                .map_err(|_| BAD_PAYLOAD)
                .and_then(|r| self.complete(&r.code)),
            _ => return None,
        };
        Some(answer.unwrap_or_else(|error| json!({ "status": "error", "error": error })))
    }

    fn offer(&mut self, payload: String, lifetime: Option<u64>) -> Result<Value, &'static str> {
        fits(&payload)?;
        if lifetime.is_some_and(|secs| !(MIN_LIFETIME_SECS..=MAX_LIFETIME_SECS).contains(&secs)) {
            return Err("TTL must be between 30 and 3600 seconds");
        }
        let code = loop {
            self.minted = (self.minted + 1) % 1_000_000;
            let code = format!("{:06}", self.minted);
            if !self.offers.contains_key(&code) {
                break code;
            }
        };
        self.offers.insert(
            code.clone(),
            Offer {
                payload,
                response: None,
            },
        );
        Ok(json!({ "status": "ok", "code": code }))
    }

    fn claim(&mut self, code: &str, response: String) -> Result<Value, &'static str> {
        six_digits(code)?;
        fits(&response)?;
        let offer = self.offers.get_mut(code).ok_or("invalid or expired code")?;
        if offer.response.is_some() {
            return Err("already claimed");
        }
        offer.response = Some(response);
        Ok(json!({ "status": "ok", "payload": offer.payload }))
    }

    fn complete(&mut self, code: &str) -> Result<Value, &'static str> {
        six_digits(code)?;
        let offer = self.offers.get(code).ok_or("invalid or expired code")?;
        let response = offer.response.clone().ok_or("not yet claimed")?;
        self.offers.remove(code);
        Ok(json!({ "status": "ok", "response": response }))
    }
}

fn fits(payload: &str) -> Result<(), &'static str> {
    match payload.len() > MAX_PAYLOAD_BYTES {
        true => Err("payload too large"),
        false => Ok(()),
    }
}

fn six_digits(code: &str) -> Result<(), &'static str> {
    match code.len() == 6 && code.bytes().all(|b| b.is_ascii_digit()) {
        true => Ok(()),
        false => Err("code must be exactly 6 digits"),
    }
}

// INLINE_TEST_REQUIRED: the mint test starts the private counter `minted`
// near the end of the six-digit range, where no test reaches by offers.
#[cfg(test)]
mod tests {
    use super::*;

    fn offer(store: &mut ExchangeStore, expires_secs: Option<u64>) -> Value {
        let body = json!({ "payload": "eA==", "expires_secs": expires_secs });
        store
            .reply("offer", body.to_string().as_bytes())
            .expect("the offer action is served")
    }

    // @internal
    #[test]
    fn every_code_the_store_mints_is_one_its_claim_takes() {
        for minted_before in [799_999, 999_999] {
            let mut store = ExchangeStore {
                minted: minted_before,
                ..ExchangeStore::default()
            };
            let code = offer(&mut store, None)["code"].clone();
            let claim = json!({ "code": code, "response": "eQ==" });

            let claimed = store.reply("claim", claim.to_string().as_bytes());

            assert_eq!(
                claimed,
                Some(json!({ "status": "ok", "payload": "eA==" })),
                "the code minted after {minted_before} was {code}"
            );
        }
    }

    // @internal
    #[test]
    fn an_offer_lifetime_outside_the_relays_bounds_is_refused_as_the_relay_does() {
        let refused = json!({
            "status": "error",
            "error": "TTL must be between 30 and 3600 seconds",
        });
        for expires_secs in [Some(0), Some(29), Some(3_601)] {
            let answer = offer(&mut ExchangeStore::default(), expires_secs);
            assert_eq!(answer, refused, "an offer living {expires_secs:?} seconds");
        }
        for expires_secs in [None, Some(30), Some(3_600)] {
            let answer = offer(&mut ExchangeStore::default(), expires_secs);
            assert_eq!(
                answer["status"], "ok",
                "an offer living {expires_secs:?} seconds: {answer}"
            );
        }
    }
}
