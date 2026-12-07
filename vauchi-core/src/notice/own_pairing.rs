// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Own-device notice directions with Rule E and per-device Ed25519 signatures
//! (vauchi/private#1486 slice 4b).
//!
//! Each ordered pair of active, enrolled own devices gets a directional seed
//! derived from the X25519 shared secret of their device exchange keys, the
//! identity public key, their ordered device IDs, and their ordered exchange
//! key [`Label`]. Refreshes and openings are signed with each device's random
//! per-device signing key (SC-62) and carried in paired 96-byte signature
//! notices addressed by the sealed record's SHA-256 and slot context.

use std::collections::{BTreeSet, HashMap};

use super::direction::{Receiver, Sender};
use super::keys::{Keyed, Label, own_device_seed_epoch};
use super::seal::{NOTICE_BYTES, TAG_BYTES, open};
use crate::crypto::{DhError, PublicKey, Signature, SigningKeyPair, X25519KeyPair};

const OWN_REFRESH_SIGN_DOMAIN: &[u8] = b"Vauchi_OwnNotice_Refresh_v1|";
const OWN_OPENING_SIGN_DOMAIN: &[u8] = b"Vauchi_OwnNotice_Opening_v1|";

/// Runtime authentication context for one ordered own-device direction
/// `(sender_device_id -> receiver_device_id)`.
///
/// Passed at runtime rather than persisted inside [`Sender`] or [`Receiver`]
/// so `notice/saved.rs::FORMAT_VERSION` stays unchanged (10) and peer signing
/// keys are always taken from the device's own pinned registry.
pub struct OwnDeviceAuth<'a> {
    pub identity_public: [u8; 32],
    pub sender_device_id: [u8; 32],
    pub receiver_device_id: [u8; 32],
    /// This device's per-device Ed25519 signing key (`None` in locked receive).
    pub own_signing: Option<&'a SigningKeyPair>,
    /// The sibling's pinned per-device Ed25519 verifying key.
    pub peer_signing: PublicKey,
}

/// Opens the outgoing [`Sender`] and incoming [`Receiver`] for an own-device
/// sibling pair.
pub fn open_own_directions(
    identity_public: &[u8; 32],
    own_device_id: &[u8; 32],
    own_exchange: &X25519KeyPair,
    peer_device_id: &[u8; 32],
    peer_exchange_public: &[u8; 32],
    now: u64,
) -> Result<(Sender, Receiver), DhError> {
    let dh = own_exchange.diffie_hellman(peer_exchange_public)?;
    let own_public = *own_exchange.public_key();
    let outgoing = Label::new(&own_public, peer_exchange_public);
    let incoming = Label::new(peer_exchange_public, &own_public);
    let sender_seed = own_device_seed_epoch(
        &dh,
        identity_public,
        own_device_id,
        peer_device_id,
        &outgoing,
    );
    let receiver_seed = own_device_seed_epoch(
        &dh,
        identity_public,
        peer_device_id,
        own_device_id,
        &incoming,
    );
    let sender = Sender::new(
        sender_seed,
        outgoing,
        X25519KeyPair::from_bytes(*own_exchange.secret_bytes()),
        *peer_exchange_public,
        now,
    );
    let receiver = Receiver::new(
        receiver_seed,
        incoming,
        X25519KeyPair::from_bytes(*own_exchange.secret_bytes()),
        *peer_exchange_public,
        now,
    );
    Ok((sender, receiver))
}

/// Canonical fixed-length transcript for an own-device refresh sealed at
/// `(base_epoch_id, week, attempt)`, signed by the receiver's device key.
pub struct OwnRefreshTranscript<'a> {
    pub identity_public: &'a [u8; 32],
    pub sender_device_id: &'a [u8; 32],
    pub receiver_device_id: &'a [u8; 32],
    pub base_epoch_id: &'a [u8; 16],
    pub week: u32,
    pub attempt: u8,
    pub number: u32,
    pub refresh_public: &'a [u8; 32],
    pub proof_tag: &'a [u8; 16],
    pub send_again: bool,
}

impl OwnRefreshTranscript<'_> {
    /// Serializes the domain-separated canonical signing payload.
    pub fn payload(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(
            OWN_REFRESH_SIGN_DOMAIN.len() + 32 + 32 + 32 + 16 + 4 + 1 + 4 + 32 + 16 + 1,
        );
        out.extend_from_slice(OWN_REFRESH_SIGN_DOMAIN);
        out.extend_from_slice(self.identity_public);
        out.extend_from_slice(self.sender_device_id);
        out.extend_from_slice(self.receiver_device_id);
        out.extend_from_slice(self.base_epoch_id);
        out.extend_from_slice(&self.week.to_be_bytes());
        out.push(self.attempt);
        out.extend_from_slice(&self.number.to_be_bytes());
        out.extend_from_slice(self.refresh_public);
        out.extend_from_slice(self.proof_tag);
        out.push(u8::from(self.send_again));
        out
    }

    /// Signs this refresh transcript with `signing_key`.
    pub fn sign(&self, signing_key: &SigningKeyPair) -> [u8; 64] {
        *signing_key.sign(&self.payload()).as_bytes()
    }
}

/// Canonical fixed-length transcript for an own-device opening sealed at
/// `(base_epoch_id, number, attempt)`, covering the full 32-byte
/// `refresh_public` key as in `own_device_directions.spthy`.
pub struct OwnOpeningTranscript<'a> {
    pub identity_public: &'a [u8; 32],
    pub sender_device_id: &'a [u8; 32],
    pub receiver_device_id: &'a [u8; 32],
    pub base_epoch_id: &'a [u8; 16],
    pub number: u32,
    pub attempt: u8,
    pub ephemeral_public: &'a [u8; 32],
    pub refresh_public: &'a [u8; 32],
    pub key_id: &'a [u8; 8],
    pub confirmation: &'a [u8; 16],
}

impl OwnOpeningTranscript<'_> {
    /// Serializes the domain-separated canonical signing payload.
    pub fn payload(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(
            OWN_OPENING_SIGN_DOMAIN.len() + 32 + 32 + 32 + 16 + 4 + 1 + 32 + 32 + 8 + 16,
        );
        out.extend_from_slice(OWN_OPENING_SIGN_DOMAIN);
        out.extend_from_slice(self.identity_public);
        out.extend_from_slice(self.sender_device_id);
        out.extend_from_slice(self.receiver_device_id);
        out.extend_from_slice(self.base_epoch_id);
        out.extend_from_slice(&self.number.to_be_bytes());
        out.push(self.attempt);
        out.extend_from_slice(self.ephemeral_public);
        out.extend_from_slice(self.refresh_public);
        out.extend_from_slice(self.key_id);
        out.extend_from_slice(self.confirmation);
        out
    }

    /// Signs this opening transcript with `signing_key`.
    pub fn sign(&self, signing_key: &SigningKeyPair) -> [u8; 64] {
        *signing_key.sign(&self.payload()).as_bytes()
    }
}

/// Builds an O(N) tag index over a notice batch so companion signature
/// lookups are O(1) per candidate record (consult F3).
pub(crate) fn index_notices_by_tag<'a>(
    notices: &'a [[u8; NOTICE_BYTES]],
) -> HashMap<[u8; TAG_BYTES], Vec<&'a [u8; NOTICE_BYTES]>> {
    let mut index: HashMap<[u8; TAG_BYTES], Vec<&'a [u8; NOTICE_BYTES]>> =
        HashMap::with_capacity(notices.len());
    for notice in notices {
        let mut tag = [0u8; TAG_BYTES];
        tag.copy_from_slice(&notice[..TAG_BYTES]);
        index.entry(tag).or_default().push(notice);
    }
    index
}

/// Returns `true` iff `by_tag` contains a notice at `sig_at` whose decrypted
/// 64-byte plaintext is a valid Ed25519 signature by `peer_signing` over
/// `payload`. Deduplicates identical signature bytes before verifying.
pub(crate) fn has_valid_signature(
    by_tag: &HashMap<[u8; TAG_BYTES], Vec<&[u8; NOTICE_BYTES]>>,
    sig_at: &Keyed,
    peer_signing: &PublicKey,
    payload: &[u8],
) -> bool {
    let Some(candidates) = by_tag.get(&sig_at.tag) else {
        return false;
    };
    let mut checked: BTreeSet<[u8; 64]> = BTreeSet::new();
    for notice in candidates {
        let Some(plaintext) = open(sig_at, notice) else {
            continue;
        };
        if !checked.insert(*plaintext) {
            continue;
        }
        let signature = Signature::from_bytes(*plaintext);
        if peer_signing.verify(payload, &signature) {
            return true;
        }
    }
    false
}
