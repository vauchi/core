// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What a locked run does with a contact's blob (ADR-033 amendment
//! 2026-11-07 and addendum 2026-11-09, vauchi/private#1093 slice 6). It
//! opens the blob on a session it already holds, then saves the advanced
//! ratchet and seals the opened update into the inbox in one transaction,
//! so the ratchet never moves past an update that was not kept. Signature,
//! replay and version checks need the contact, under the storage key; the
//! merge at the unlock runs them.

use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, Zeroizing};

use crate::crypto::RatchetMessage;
use crate::storage::{LockedReceiveStorage, StorageError};

/// A fetch page is capped under the OHTTP forward limit, so a larger blob
/// is not one the relay delivered.
const MAX_BLOB_LEN: usize = 128 * 1024;

/// What became of one blob.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockedReceipt {
    /// In the inbox, the ratchet saved with it: the blob can be
    /// acknowledged.
    Stored,
    /// Not opened on any session held, not a ratchet message, or the inbox
    /// is full: it stays on the relay for the unlock.
    LeftForUnlock,
}

/// An update a locked run opened, as the inbox keeps it.
#[derive(Serialize, Deserialize)]
pub struct LockedInboxItem {
    contact_id: String,
    peer_device_id: [u8; 32],
    plaintext: Vec<u8>,
    received_at: u64,
}

impl Drop for LockedInboxItem {
    fn drop(&mut self) {
        self.plaintext.zeroize();
    }
}

impl LockedInboxItem {
    /// Reads an item from the bytes the inbox opened.
    pub fn decode(bytes: &[u8]) -> Result<Self, StorageError> {
        serde_json::from_slice(bytes).map_err(|e| StorageError::Serialization(e.to_string()))
    }

    fn encode(&self) -> Result<Zeroizing<Vec<u8>>, StorageError> {
        serde_json::to_vec(self)
            .map(Zeroizing::new)
            .map_err(|e| StorageError::Serialization(e.to_string()))
    }

    /// The contact whose session opened it.
    pub fn contact_id(&self) -> &str {
        &self.contact_id
    }

    /// The contact's device whose session opened it; all zeros for the
    /// shared session.
    pub fn peer_device_id(&self) -> &[u8; 32] {
        &self.peer_device_id
    }

    /// The opened update, not yet verified.
    pub fn plaintext(&self) -> &[u8] {
        &self.plaintext
    }

    /// Unix seconds when the locked run received it.
    pub fn received_at(&self) -> u64 {
        self.received_at
    }
}

/// Opens `ciphertext`, the relay's blob `blob_id` routed to `contact_id`, on
/// the first session with that contact that opens it, and keeps it for the
/// unlock, recording the blob as kept.
///
/// A failed trial is not saved, so it advances no session. A session still
/// under the storage key is skipped like one that does not open.
pub fn store_locked_update(
    storage: &LockedReceiveStorage,
    blob_id: &str,
    contact_id: &str,
    ciphertext: &[u8],
    received_at: u64,
) -> Result<LockedReceipt, StorageError> {
    if ciphertext.len() > MAX_BLOB_LEN {
        return Ok(LockedReceipt::LeftForUnlock);
    }
    let Ok(message) = serde_json::from_slice::<RatchetMessage>(ciphertext) else {
        return Ok(LockedReceipt::LeftForUnlock);
    };
    for peer_device_id in storage.ratchets().peer_devices(contact_id)? {
        let session = match storage
            .ratchets()
            .load_ratchet_state_for_device(contact_id, &peer_device_id)
        {
            Ok(Some(session)) => session,
            Ok(None) | Err(StorageError::StorageKeyUnavailable) => continue,
            Err(e) => return Err(e),
        };
        let (mut ratchet, is_initiator) = session;
        let Ok(plaintext) = ratchet.decrypt(&message) else {
            continue;
        };
        let item = LockedInboxItem {
            contact_id: contact_id.to_string(),
            peer_device_id,
            plaintext,
            received_at,
        }
        .encode()?;
        let kept = storage.in_transaction(|storage| {
            storage.ratchets().save_ratchet_state_for_device(
                contact_id,
                &peer_device_id,
                &ratchet,
                is_initiator,
            )?;
            storage.receive_inbox().put(&item)?;
            storage.kept_blobs().record(blob_id, received_at)
        });
        return match kept {
            Ok(()) => Ok(LockedReceipt::Stored),
            Err(StorageError::ReceiveInboxFull) => Ok(LockedReceipt::LeftForUnlock),
            Err(e) => Err(e),
        };
    }
    Ok(LockedReceipt::LeftForUnlock)
}

/// What a locked run did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockedRunOutcome {
    /// No unlocked sync stored today's registration.
    NothingStored,
    /// The day after the last unlocked sync has passed, or the clock reads
    /// earlier than that sync; the unlock catches up (ADR-033 addendum
    /// 2026-11-09, point 3).
    WindowEnded,
    /// The outer relay offers delayed fetches, whose answers a short
    /// background run cannot wait for; the unlock fetches (owner
    /// 2026-11-09).
    DelayedFetchesOffered,
    /// No OHTTP key the gateway still accepts is held; a locked run fetches
    /// none.
    NoOhttpKey,
    /// Fetched: `stored` blobs kept and acknowledged, `left` on the relay
    /// for the unlock.
    Received { stored: usize, left: usize },
}

/// Receives on a locked phone: registers the sets the last unlocked sync
/// stored for yesterday and today, fetches over OHTTP with the held signed
/// key, keeps what a held session opens and acknowledges it. It sends
/// nothing else (ADR-033 amendment 2026-11-07, point 6) and moves no
/// receive checkpoint, so the unlock's catch-up still covers the days.
#[cfg(feature = "network-http")]
pub fn receive_while_locked(
    storage: &LockedReceiveStorage,
    relay: &crate::api::RelayConfig,
    clock: std::sync::Arc<dyn crate::clock::Clock>,
    rng: &dyn crate::rng::SecureRng,
) -> Result<LockedRunOutcome, crate::api::VauchiError> {
    network::receive(storage, relay, clock, rng, None)
}

/// [`receive_while_locked`] with an in-memory OHTTP key, for a relay
/// without an anchor.
#[cfg(all(feature = "network-http", feature = "testing"))]
pub fn receive_while_locked_with_ohttp(
    storage: &LockedReceiveStorage,
    relay: &crate::api::RelayConfig,
    clock: std::sync::Arc<dyn crate::clock::Clock>,
    rng: &dyn crate::rng::SecureRng,
    ohttp: crate::network::OhttpClient,
) -> Result<LockedRunOutcome, crate::api::VauchiError> {
    network::receive(storage, relay, clock, rng, Some(ohttp))
}

#[cfg(all(feature = "network-http", feature = "testing"))]
/// The real locked receive path with explicit request pacing for deterministic tests.
pub fn receive_while_locked_with_ohttp_and_pacer(
    storage: &LockedReceiveStorage,
    relay: &crate::api::RelayConfig,
    clock: std::sync::Arc<dyn crate::clock::Clock>,
    ohttp: crate::network::OhttpClient,
    pacer: std::sync::Arc<crate::network::request_pacer::RequestPacer>,
) -> Result<LockedRunOutcome, crate::api::VauchiError> {
    network::receive_with_pacer(storage, relay, clock, Some(ohttp), pacer)
}

#[cfg(feature = "network-http")]
mod network {
    use super::LockedRunOutcome;
    use crate::api::{RelayConfig, VauchiError};
    use crate::clock::Clock;
    use crate::network::{OhttpClient, request_pacer::RequestPacer};
    use crate::rng::SecureRng;
    use crate::storage::LockedReceiveStorage;
    use std::sync::Arc;

    pub(super) fn receive(
        storage: &LockedReceiveStorage,
        relay: &RelayConfig,
        clock: Arc<dyn Clock>,
        _rng: &dyn SecureRng,
        unanchored: Option<OhttpClient>,
    ) -> Result<LockedRunOutcome, VauchiError> {
        receive_with_pacer(
            storage,
            relay,
            clock,
            unanchored,
            Arc::new(RequestPacer::ohttp()),
        )
    }

    pub(super) fn receive_with_pacer(
        storage: &LockedReceiveStorage,
        relay: &RelayConfig,
        clock: Arc<dyn Clock>,
        unanchored: Option<OhttpClient>,
        pacer: Arc<RequestPacer>,
    ) -> Result<LockedRunOutcome, VauchiError> {
        #[cfg(feature = "notice-core")]
        {
            crate::api::vauchi::cohort_runtime::receive_locked(
                storage, relay, clock, unanchored, pacer,
            )
        }
        #[cfg(not(feature = "notice-core"))]
        {
            let _ = (storage, relay, clock, unanchored, pacer);
            Err(VauchiError::InvalidState(
                "cohort receive is unavailable".into(),
            ))
        }
    }
}
