// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Single-ceremony rendezvous for local device linking (ADR-070 Phase 1).
//!
//! The relay is a third party that mints a code and holds a payload until
//! the peer claims it. A LAN has no third party, so the QR-displaying
//! device hosts the rendezvous itself — it already minted the ceremony and
//! already sees the peer's payload by virtue of being the peer, so hosting
//! adds no exposure.
//!
//! # One ceremony, two legs
//!
//! A device-link ceremony is not one code. The initiator offers under its
//! own code and the joiner claims it; the joiner separately offers a
//! *response channel*, whose code it embeds in that claim, and the
//! initiator claims **that** to deliver its response
//! (`device_link_machine.rs` `Finalizing`). Both legs need a rendezvous,
//! and on a LAN there is only this one — so it holds up to
//! [`MAX_CEREMONY_SLOTS`] offers.
//!
//! That bound is the security posture: only codes someone explicitly
//! offered exist, there is no space to enumerate, each is claimable once,
//! and a ceremony cannot grow past its two legs.
//!
//! Payloads are opaque base64 (ADR-004). This type never interprets them,
//! which is what lets a non-relay broker be safe at all.
//!
//! Codes are supplied rather than minted here so the type stays pure and
//! deterministic under test; callers mint them from the app's secure RNG.
//!
//! The rendezvous is plain `std` and always available. The
//! [`DeviceLinkBroker`] implementation below is gated on `network-http`,
//! because the trait it satisfies lives behind that feature.

use std::collections::VecDeque;
use std::sync::Mutex;

use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

/// Maximum concurrent slots held by a single local ceremony (ADR-070,
/// vauchi/private#1528 Slice 9a): covers the initial QR offer, return
/// channel, and a two-slot pull window while slots are freed once read.
pub const MAX_CEREMONY_SLOTS: usize = 4;

/// Bounded ring of recently completed `(code, sha256(response))` receipts so
/// an idempotent retry of `exchange_claim` after a lost TCP answer succeeds
/// even if the peer already polled and freed the slot (T62).
const MAX_COMPLETED_RECEIPTS: usize = 8;

/// Why a rendezvous operation was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RendezvousError {
    /// All ceremony slots are occupied, or this code was already offered.
    #[error("rendezvous is full or already holds this code")]
    AlreadyOffered,

    /// No offer exists under this code.
    #[error("unknown rendezvous code")]
    UnknownCode,

    /// A peer already claimed this code with a different response.
    #[error("rendezvous already claimed")]
    AlreadyClaimed,
}

struct Slot {
    code: String,
    offered: String,
    response: Option<String>,
}

#[derive(Default)]
struct RendezvousState {
    active: Vec<Slot>,
    completed: VecDeque<(String, [u8; 32])>,
}

/// Host-side state for one local device-link ceremony.
#[derive(Default)]
pub struct SingleCeremonyRendezvous {
    state: Mutex<RendezvousState>,
}

impl SingleCeremonyRendezvous {
    /// Empty rendezvous, holding no offers.
    pub fn new() -> Self {
        Self::default()
    }

    /// Post `payload` under `code`. Mirrors `exchange_offer`.
    ///
    /// Refuses a duplicate code and refuses to grow past [`MAX_CEREMONY_SLOTS`]
    /// live slots, so this never becomes an open relay.
    pub fn offer(&self, code: String, payload: String) -> Result<(), RendezvousError> {
        let mut state = self.state();
        let duplicate = state.active.iter().any(|s| s.code == code)
            || state.completed.iter().any(|(c, _)| c == &code);
        if state.active.len() >= MAX_CEREMONY_SLOTS || duplicate {
            return Err(RendezvousError::AlreadyOffered);
        }
        state.active.push(Slot {
            code,
            offered: payload,
            response: None,
        });
        Ok(())
    }

    /// Deposit `response` and return the offered payload. Mirrors
    /// `exchange_claim`.
    ///
    /// A claim with a different response is refused rather than allowed to
    /// overwrite: once this is on a socket, two peers racing is reachable,
    /// and the winner's response must survive the loser. Re-posting the exact
    /// same response (constant-time match) is idempotent so a lost TCP reply
    /// does not restart the ceremony (T62).
    pub fn claim(&self, code: &str, response: &str) -> Result<String, RendezvousError> {
        let mut state = self.state();
        if let Some(slot) = state.active.iter_mut().find(|s| s.code == code) {
            if let Some(existing) = &slot.response {
                if bool::from(existing.as_bytes().ct_eq(response.as_bytes())) {
                    return Ok(slot.offered.clone());
                }
                return Err(RendezvousError::AlreadyClaimed);
            }
            slot.response = Some(response.to_string());
            return Ok(slot.offered.clone());
        }
        if let Some((_, expected_hash)) = state.completed.iter().find(|(c, _)| c == code) {
            let digest: [u8; 32] = Sha256::digest(response.as_bytes()).into();
            if bool::from(digest.ct_eq(expected_hash)) {
                return Ok(String::new());
            }
            return Err(RendezvousError::AlreadyClaimed);
        }
        Err(RendezvousError::UnknownCode)
    }

    /// Single-shot poll: `Ok(None)` until a peer has claimed, then returns
    /// `Ok(Some(response))` and frees the slot for subsequent pull rounds,
    /// mirroring the relay's consuming `exchange_complete` (Slice 9a).
    pub fn complete(&self, code: &str) -> Result<Option<String>, RendezvousError> {
        let mut state = self.state();
        let pos = state
            .active
            .iter()
            .position(|s| s.code == code)
            .ok_or(RendezvousError::UnknownCode)?;
        if state.active[pos].response.is_none() {
            return Ok(None);
        }
        let slot = state.active.swap_remove(pos);
        if let Some(ref response) = slot.response {
            if state.completed.len() >= MAX_COMPLETED_RECEIPTS {
                state.completed.pop_front();
            }
            let digest: [u8; 32] = Sha256::digest(response.as_bytes()).into();
            state.completed.push_back((slot.code, digest));
        }
        Ok(slot.response)
    }

    /// Nothing inside the lock can panic — only string moves, hashing, and
    /// comparisons — so poisoning would mean a bug elsewhere. Recovering
    /// keeps a network-reachable path from turning that into a hard
    /// failure (DC-01: fail closed, not loudly).
    fn state(&self) -> std::sync::MutexGuard<'_, RendezvousState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[cfg(feature = "network-http")]
mod broker {
    use super::{RendezvousError, SingleCeremonyRendezvous};
    use crate::orchestrator::device_link_relay::DeviceLinkBroker;
    use std::sync::{Arc, Mutex};
    use vauchi_core::network::NetworkError;

    /// A [`DeviceLinkBroker`] served by a local rendezvous, not the relay.
    ///
    /// The machines are indifferent to which one they hold — that
    /// indifference is the basis of ADR-070, and the tests exist to keep
    /// it true.
    ///
    /// The first `exchange_offer` uses the caller-supplied initial `code`
    /// (preserving deterministic test fixtures and invitation codes); every
    /// subsequent offer (e.g. pull-window control slots) mints a fresh
    /// 128-bit CSPRNG hex code so offers never collide (Slice 9a).
    pub struct LocalDeviceLinkBroker {
        initial_code: Mutex<Option<String>>,
        rendezvous: Arc<SingleCeremonyRendezvous>,
    }

    impl LocalDeviceLinkBroker {
        /// Serve `rendezvous`, using `code` for the initial offer and minting
        /// fresh CSPRNG codes for subsequent offers.
        pub fn new(code: String, rendezvous: Arc<SingleCeremonyRendezvous>) -> Self {
            Self {
                initial_code: Mutex::new(Some(code)),
                rendezvous,
            }
        }

        fn next_code(&self) -> String {
            let mut guard = self
                .initial_code
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(code) = guard.take() {
                return code;
            }
            hex::encode(vauchi_core::crypto::random_bytes::<16>())
        }
    }

    /// `RelayRejected` predates non-relay brokers; it is the refusal
    /// variant regardless of who is refusing.
    fn refused(e: RendezvousError) -> NetworkError {
        NetworkError::RelayRejected(e.to_string())
    }

    impl DeviceLinkBroker for LocalDeviceLinkBroker {
        /// `expires_secs` is ignored: the ceremony deadline belongs to the
        /// machine (ADR-035's QR window), not the pipe, so a local
        /// rendezvous has nothing to expire independently.
        fn exchange_offer(
            &self,
            payload_b64: &str,
            _expires_secs: Option<u64>,
        ) -> Result<String, NetworkError> {
            let code = self.next_code();
            self.rendezvous
                .offer(code.clone(), payload_b64.to_string())
                .map_err(refused)?;
            Ok(code)
        }

        fn exchange_claim(&self, code: &str, response_b64: &str) -> Result<String, NetworkError> {
            self.rendezvous.claim(code, response_b64).map_err(refused)
        }

        fn exchange_complete(&self, code: &str) -> Result<Option<String>, NetworkError> {
            self.rendezvous.complete(code).map_err(refused)
        }
    }
}

#[cfg(feature = "network-http")]
pub use broker::LocalDeviceLinkBroker;
