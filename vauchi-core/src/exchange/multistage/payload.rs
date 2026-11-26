// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The payload a multi-stage session commits to and its peer opens:
//! `[3][identity key:32][signature:64][registry length:4][registry json][card json]`.
//!
//! The identity key signs the sender's own session id, ephemeral key, relay
//! URL and card, so a peer cannot claim an identity it does not hold
//! (vauchi/private#1217). The signature covers only the sender's side: a
//! payload is committed before the peer is known. Replaying one in another
//! session is stopped by the keyed confirmation, which only a holder of an
//! ephemeral secret of that session can compute (Tamarin
//! `verification/multistage_exchange.spthy`).

use crate::card::{ContactCard, MAX_CARD_SIZE_BYTES, MAX_FIELDS};
use crate::crypto::signing::{Signature, verify_signature};
use crate::identity::{Identity, RegistryBroadcast};

mod bootstrap;

pub const PAYLOAD_VERSION: u8 = 3;
const DOMAIN: &[u8] = b"vauchi-multistage-payload-v3";
const HEADER_LEN: usize = 1 + 32 + 64;
const BODY_HEADER_LEN: usize = 4;

/// A peer's opened and verified payload.
#[derive(Debug, Clone)]
pub struct PeerPayload {
    pub identity_pk: [u8; 32],
    pub card: ContactCard,
    pub registry: Option<RegistryBroadcast>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PayloadError {
    #[error("payload is not version {PAYLOAD_VERSION}")]
    Version,
    #[error("payload is shorter than its header")]
    Truncated,
    #[error("payload card exceeds the card size limit")]
    TooLarge,
    #[error("payload signature does not verify for the identity it carries")]
    Signature,
    #[error("payload carries our own identity")]
    OwnIdentity,
    #[error("payload card is invalid")]
    Card,
    #[error("payload device bootstrap is invalid")]
    Registry,
}

fn signed_message(
    session_id: &[u8; 16],
    ephemeral: &[u8; 32],
    identity_pk: &[u8; 32],
    relay_url: Option<&str>,
    card_json: &[u8],
) -> Vec<u8> {
    let relay = relay_url.unwrap_or("").as_bytes();
    let relay_len = u16::try_from(relay.len()).unwrap_or(u16::MAX);
    let mut out =
        Vec::with_capacity(DOMAIN.len() + 16 + 32 + 32 + 2 + relay.len() + card_json.len());
    out.extend_from_slice(DOMAIN);
    out.extend_from_slice(session_id);
    out.extend_from_slice(ephemeral);
    out.extend_from_slice(identity_pk);
    out.extend_from_slice(&relay_len.to_be_bytes());
    out.extend_from_slice(&relay[..usize::from(relay_len)]);
    out.extend_from_slice(card_json);
    out
}

/// Builds and signs our payload for this session's id, ephemeral and relay.
pub fn build(
    identity: &Identity,
    session_id: &[u8; 16],
    ephemeral: &[u8; 32],
    relay_url: Option<&str>,
    card: &ContactCard,
) -> Vec<u8> {
    build_payload(identity, session_id, ephemeral, relay_url, card, &[])
}

pub fn build_with_registry(
    identity: &Identity,
    session_id: &[u8; 16],
    ephemeral: &[u8; 32],
    relay_url: Option<&str>,
    card: &ContactCard,
    registry: &RegistryBroadcast,
) -> Vec<u8> {
    build_payload(
        identity,
        session_id,
        ephemeral,
        relay_url,
        card,
        registry.to_json().as_bytes(),
    )
}

fn build_payload(
    identity: &Identity,
    session_id: &[u8; 16],
    ephemeral: &[u8; 32],
    relay_url: Option<&str>,
    card: &ContactCard,
    registry: &[u8],
) -> Vec<u8> {
    let card_json = serde_json::to_vec(card).expect("ContactCard serialization should not fail");
    let mut body = u32::try_from(registry.len())
        .unwrap_or(u32::MAX)
        .to_be_bytes()
        .to_vec();
    body.extend_from_slice(registry);
    body.extend_from_slice(&card_json);
    let identity_pk = *identity.signing_public_key();
    let signature = identity.sign(&signed_message(
        session_id,
        ephemeral,
        &identity_pk,
        relay_url,
        &body,
    ));
    let mut out = Vec::with_capacity(HEADER_LEN + body.len());
    out.push(PAYLOAD_VERSION);
    out.extend_from_slice(&identity_pk);
    out.extend_from_slice(signature.as_bytes());
    out.extend_from_slice(&body);
    out
}

/// Opens the peer's payload and checks it against the peer's session id,
/// ephemeral and relay URL from its INIT: version, signature, that the
/// identity is not ours, and the card's size and fields.
pub fn open(
    bytes: &[u8],
    peer_session_id: &[u8; 16],
    peer_ephemeral: &[u8; 32],
    peer_relay_url: Option<&str>,
    own_identity: &[u8; 32],
) -> Result<PeerPayload, PayloadError> {
    if bytes.first() != Some(&PAYLOAD_VERSION) {
        return Err(PayloadError::Version);
    }
    if bytes.len() < HEADER_LEN + BODY_HEADER_LEN {
        return Err(PayloadError::Truncated);
    }
    let body = &bytes[HEADER_LEN..];
    let registry_len = u32::from_be_bytes(
        body[..BODY_HEADER_LEN]
            .try_into()
            .map_err(|_| PayloadError::Truncated)?,
    ) as usize;
    if registry_len > crate::identity::device::MAX_REGISTRY_BROADCAST_JSON_BYTES {
        return Err(PayloadError::TooLarge);
    }
    let registry_end = BODY_HEADER_LEN + registry_len;
    let registry_json = body
        .get(BODY_HEADER_LEN..registry_end)
        .ok_or(PayloadError::Truncated)?;
    let card_json = &body[registry_end..];
    if card_json.len() > MAX_CARD_SIZE_BYTES {
        return Err(PayloadError::TooLarge);
    }
    let identity_pk: [u8; 32] = bytes[1..33]
        .try_into()
        .map_err(|_| PayloadError::Truncated)?;
    let signature_bytes: [u8; 64] = bytes[33..HEADER_LEN]
        .try_into()
        .map_err(|_| PayloadError::Truncated)?;
    let message = signed_message(
        peer_session_id,
        peer_ephemeral,
        &identity_pk,
        peer_relay_url,
        body,
    );
    if !verify_signature(
        &identity_pk,
        &message,
        &Signature::from_bytes(signature_bytes),
    ) {
        return Err(PayloadError::Signature);
    }
    if identity_pk == *own_identity {
        return Err(PayloadError::OwnIdentity);
    }
    let card: ContactCard = serde_json::from_slice(card_json).map_err(|_| PayloadError::Card)?;
    if card.fields().len() > MAX_FIELDS || card.fields().iter().any(|f| f.validate().is_err()) {
        return Err(PayloadError::Card);
    }
    let registry = bootstrap::open(registry_json, &identity_pk)?;
    Ok(PeerPayload {
        identity_pk,
        card,
        registry,
    })
}
