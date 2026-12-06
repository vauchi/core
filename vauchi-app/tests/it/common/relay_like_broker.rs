// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A device-link broker with the relay's semantics, shared by the tests
//! that drive both link machines against one broker.

use std::collections::HashMap;
use std::sync::Mutex;

use vauchi_app::orchestrator::device_link_relay::DeviceLinkBroker;
use vauchi_core::network::NetworkError;

/// The relay's `MAX_EXCHANGE_PAYLOAD_BYTES` (`relay/src/exchange_broker.rs:48`),
/// checked against the posted base64 string on offer (`:162`) and on
/// claim (`:211`). The relay is not a dependency of these tests, so the
/// number is restated here.
pub const RELAY_MAX_EXCHANGE_PAYLOAD_BYTES: usize = 64 * 1024;

/// A broker with the relay's semantics rather than a stub's.
///
/// These rules are enforced here: the relay **mints** every code and
/// refuses a claim or a poll on a code it holds no offer under
/// (`relay/src/exchange_broker.rs`, `CodeNotFound`), it forgets an offer
/// once its response is collected (`complete_offer_at` removes it), it
/// rejects any code that is not exactly six digits
/// (`relay/src/http_api.rs:1250`), and it refuses an offer or a claim
/// whose payload exceeds [`RELAY_MAX_EXCHANGE_PAYLOAD_BYTES`]. Errors read
/// as `HttpTransport` reports the relay's (`response_error`). A broker that accepts whatever
/// string it is handed cannot observe a peer inventing its own channel
/// name, which is what shipped, nor a link response too large to send
/// (vauchi/private#1528).
#[derive(Default)]
pub struct RelayLikeBroker {
    slots: Mutex<HashMap<String, Slot>>,
    next_code: Mutex<u32>,
}

struct Slot {
    offered: String,
    response: Option<String>,
}

impl RelayLikeBroker {
    pub fn new() -> Self {
        Self::default()
    }
}

impl DeviceLinkBroker for RelayLikeBroker {
    fn exchange_offer(
        &self,
        payload_b64: &str,
        _expires_secs: Option<u64>,
    ) -> Result<String, NetworkError> {
        too_large("exchange_offer", payload_b64)?;
        let mut n = self.next_code.lock().expect("uncontended");
        *n += 1;
        let code = format!("{:06}", 100_000 + *n);
        self.slots.lock().expect("uncontended").insert(
            code.clone(),
            Slot {
                offered: payload_b64.to_string(),
                response: None,
            },
        );
        Ok(code)
    }

    fn exchange_claim(&self, code: &str, response_b64: &str) -> Result<String, NetworkError> {
        // Mirrors the relay's own guard, verbatim in effect.
        if code.len() != 6 || !code.chars().all(|c| c.is_ascii_digit()) {
            return Err(NetworkError::InvalidMessage(
                "exchange_claim failed: code must be exactly 6 digits".into(),
            ));
        }
        too_large("exchange_claim", response_b64)?;
        let mut slots = self.slots.lock().expect("uncontended");
        let slot = slots
            .get_mut(code)
            .ok_or_else(|| refused("exchange_claim", "invalid or expired code"))?;
        if slot.response.is_some() {
            return Err(refused("exchange_claim", "already claimed"));
        }
        slot.response = Some(response_b64.to_string());
        Ok(slot.offered.clone())
    }

    fn exchange_complete(&self, code: &str) -> Result<Option<String>, NetworkError> {
        if code.len() != 6 || !code.chars().all(|c| c.is_ascii_digit()) {
            return Err(NetworkError::InvalidMessage(
                "exchange_complete failed: code must be exactly 6 digits".into(),
            ));
        }
        let mut slots = self.slots.lock().expect("uncontended");
        let slot = slots
            .get(code)
            .ok_or_else(|| refused("exchange_complete", "invalid or expired code"))?;
        if slot.response.is_none() {
            // `HttpTransport` reads the relay's "not yet claimed" as pending.
            return Ok(None);
        }
        Ok(slots.remove(code).and_then(|slot| slot.response))
    }
}

/// The relay answers `ExchangeError::PayloadTooLarge` as a bad request
/// (`relay/src/http_api.rs:1639`), which the client reports as
/// `InvalidMessage("<action> failed: payload too large")`.
fn too_large(action: &str, payload_b64: &str) -> Result<(), NetworkError> {
    match payload_b64.len() > RELAY_MAX_EXCHANGE_PAYLOAD_BYTES {
        true => Err(refused(action, "payload too large")),
        false => Ok(()),
    }
}

/// The relay's refusal `error` as the client reports it.
fn refused(action: &str, error: &str) -> NetworkError {
    NetworkError::InvalidMessage(format!("{action} failed: {error}"))
}
