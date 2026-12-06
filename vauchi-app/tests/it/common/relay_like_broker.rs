// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A device-link broker with the relay's semantics, shared by the tests
//! that drive both link machines against one broker.

use std::collections::HashMap;
use std::sync::Mutex;

use vauchi_app::orchestrator::device_link_relay::DeviceLinkBroker;
use vauchi_core::network::NetworkError;

/// A broker with the relay's semantics rather than a stub's.
///
/// Two rules matter and both are enforced here, because production hit
/// each of them: the relay **mints** every code
/// (`relay/src/exchange_broker.rs`), and it rejects any code that is not
/// exactly six digits (`relay/src/http_api.rs:1250`). A broker that
/// accepts whatever string it is handed cannot observe a peer inventing
/// its own channel name, which is what shipped.
#[derive(Default)]
pub struct RelayLikeBroker {
    slots: Mutex<HashMap<String, Slot>>,
    next_code: Mutex<u32>,
}

#[derive(Default)]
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
        let mut slots = self.slots.lock().expect("uncontended");
        // The relay creates the slot on first claim, so a peer may claim
        // a code before anything was offered under it.
        let slot = slots.entry(code.to_string()).or_default();
        if slot.response.is_some() {
            return Err(NetworkError::RelayRejected("already claimed".into()));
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
        Ok(self
            .slots
            .lock()
            .expect("uncontended")
            .get(code)
            .and_then(|s| s.response.clone()))
    }
}
