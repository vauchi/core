// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::super::receive_routing::resolve_reciprocity_confirm;
use super::super::{ProfileEngine, VauchiError, VauchiResult};
use super::context::{Context, View};
use super::receive::ReadResult;
use crate::contact::Contact;
use crate::exchange::reciprocity::Reciprocity;
use crate::notice::stream::{
    EnqueueRequest, KIND_RECIPROCITY_ANSWER, KIND_RECIPROCITY_CONFIRM, OutboxError,
    StreamDirectionId, StreamEnvelopeV1, StreamOutbox, direction_label_digest,
};
use crate::sync::delta::{ReciprocityConfirmPayload, VersionedPayload};

pub(super) fn maintain_reciprocity(
    engine: &ProfileEngine,
    context: &Context,
    outbox: &mut StreamOutbox,
    now: u64,
) -> VauchiResult<()> {
    for view in &context.views {
        if view.contact.reciprocity(now) != Reciprocity::Pending {
            continue;
        }
        match enqueue_reciprocity(engine, context, view, true, outbox, now)? {
            Ok(_) => {}
            Err(OutboxError::OutboxFull) => {}
            Err(error) => return Err(envelope_error(error)),
        }
    }
    Ok(())
}

pub(super) fn handle_reciprocity(
    engine: &ProfileEngine,
    context: &Context,
    contact: &Contact,
    env: &StreamEnvelopeV1,
    now: u64,
    result: &mut ReadResult,
) -> VauchiResult<()> {
    let sender_waiting = env.kind == KIND_RECIPROCITY_CONFIRM;
    let Ok(VersionedPayload::ReciprocityConfirm(confirmation)) =
        VersionedPayload::decode(&env.payload)
    else {
        return Ok(());
    };
    if confirmation.sender_waiting() != sender_waiting {
        return Ok(());
    }
    let identity = engine
        .identity
        .as_ref()
        .ok_or(VauchiError::IdentityNotInitialized)?;
    if !confirmation.verify(
        contact
            .public_key()
            .ok_or(VauchiError::IdentityNotInitialized)?,
        &context.identity_public,
    ) {
        return Ok(());
    }
    if !resolve_reciprocity_confirm(
        identity,
        &engine.storage,
        contact.id(),
        confirmation.token(),
    ) {
        return Ok(());
    }
    result.incoming.push(contact.id().to_owned());
    if sender_waiting {
        let view = context
            .views
            .iter()
            .find(|view| view.contact.id() == contact.id())
            .ok_or(VauchiError::IdentityNotInitialized)?;
        let mut snapshot = engine.storage.stream().load_outbox_snapshot()?;
        enqueue_reciprocity(engine, context, view, false, &mut snapshot.outbox, now)?.map_err(
            |error| match error {
                OutboxError::OutboxFull => VauchiError::SendDeferred,
                error => envelope_error(error),
            },
        )?;
        engine.storage.stream().save_outbox_cas(&snapshot)?;
    }
    Ok(())
}

fn enqueue_reciprocity(
    engine: &ProfileEngine,
    context: &Context,
    view: &View,
    sender_waiting: bool,
    outbox: &mut StreamOutbox,
    now: u64,
) -> VauchiResult<Result<bool, OutboxError>> {
    let identity = engine
        .identity
        .as_ref()
        .ok_or(VauchiError::IdentityNotInitialized)?;
    let Some((our_token, _expected)) = view
        .contact
        .derive_reciprocity_tokens(identity.signing_public_key())
    else {
        return Ok(Ok(false));
    };
    let Some(recipient_pk) = view.contact.public_key().copied() else {
        return Ok(Ok(false));
    };
    let confirmation = if sender_waiting {
        ReciprocityConfirmPayload::new(*our_token, identity, &recipient_pk)
    } else {
        ReciprocityConfirmPayload::answer(*our_token, identity, &recipient_pk)
    };
    let kind = if sender_waiting {
        KIND_RECIPROCITY_CONFIRM
    } else {
        KIND_RECIPROCITY_ANSWER
    };
    let payload = VersionedPayload::encode_reciprocity(&confirmation);
    let own_exchange_pk = *identity.device_info().exchange_keypair().public_key();
    let mut queued = false;
    for peer in &view.peers {
        let direction = StreamDirectionId::Contact(peer.id.peer());
        if outbox.has_active_kind(&direction, kind) {
            continue;
        }
        if let Err(error) = outbox.enqueue_v1(
            direction,
            direction_label_digest(&own_exchange_pk, &peer.public),
            &context.own_signing,
            EnqueueRequest {
                kind,
                barrier_key: [0; 16],
                subject_key: [0; 16],
                payload: payload.clone(),
                coalesce: false,
                bypass_admission: false,
            },
            now,
        ) {
            return Ok(Err(error));
        }
        queued = true;
    }
    Ok(Ok(queued))
}

fn envelope_error(error: OutboxError) -> VauchiError {
    VauchiError::InvalidState(format!("reciprocity stream envelope failed: {error:?}"))
}
