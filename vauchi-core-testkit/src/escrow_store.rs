// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The mock relay's `/v2/escrow` gate store, mirroring `relay/src/escrow.rs`.

use super::mock_relay::CannedResponse;

/// Serve one `/v2/escrow` request from the stateful gate store. The client
/// sends `EscrowMessage` with the serde tag renamed `action → escrow_action`
/// (see `http_transport::escrow`); the reply is a bare `EscrowResponse`.
pub(super) fn serve_escrow(
    store: &mut std::collections::HashMap<String, Vec<(String, String)>>,
    body: &[u8],
) -> CannedResponse {
    use vauchi_protocol::escrow::{EscrowResponse, MAX_SLOTS_PER_GATE};

    let value: serde_json::Value = match serde_json::from_slice(body) {
        Ok(value) => value,
        Err(_) => return CannedResponse::ok_json(br#"{"status":"NotFound"}"#.to_vec()),
    };
    let action = value
        .get("escrow_action")
        .and_then(|a| a.as_str())
        .unwrap_or("");
    let gate = value
        .get("gate_hash")
        .and_then(|g| g.as_str())
        .unwrap_or("")
        .to_string();
    let slot = value
        .get("slot_hash")
        .and_then(|s| s.as_str())
        .unwrap_or("")
        .to_string();

    let response = match action {
        "Put" => {
            let blob = value
                .get("blob")
                .and_then(|b| b.as_str())
                .unwrap_or("")
                .to_string();
            let slots = store.entry(gate).or_default();
            if slots.iter().any(|(s, _)| s == &slot) {
                EscrowResponse::AlreadyExists
            } else if slots.len() >= usize::from(MAX_SLOTS_PER_GATE) {
                EscrowResponse::GateFull
            } else {
                slots.push((slot, blob));
                EscrowResponse::Stored
            }
        }
        // Mirror `relay/src/escrow.rs::get`: a gate only releases once both
        // slots are filled, the requester is authenticated by naming its own
        // slot, and the blob returned is the *other* slot's — never the
        // caller's own deposit. Returning the named slot (the earlier bug
        // here) let each party read back only its own deposit, so the
        // initiator/responder never exchanged epk or card and never converged.
        "Get" => match store.get(&gate) {
            None => EscrowResponse::NotFound,
            Some(slots) if slots.len() < usize::from(MAX_SLOTS_PER_GATE) => {
                EscrowResponse::NotReady {
                    count: slots.len() as u8,
                }
            }
            Some(slots) if !slots.iter().any(|(s, _)| s == &slot) => EscrowResponse::NotFound,
            Some(slots) => match slots.iter().find(|(s, _)| s != &slot) {
                Some((_, blob)) => EscrowResponse::Blob { blob: blob.clone() },
                None => EscrowResponse::NotFound,
            },
        },
        "Count" => EscrowResponse::Count {
            count: store.get(&gate).map_or(0, |slots| slots.len() as u8),
        },
        _ => EscrowResponse::NotFound,
    };
    CannedResponse::ok_json(serde_json::to_vec(&response).expect("EscrowResponse serializes"))
}
