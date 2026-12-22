// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

use std::sync::Arc;
use zeroize::Zeroizing;

use super::{fetch::BatchWindow, inbox::CohortInboxItem, lease::Lease, state::unavailable};
use crate::api::locked_receive::LockedRunOutcome;
use crate::api::relay_transport::{
    TransportOhttpKey, gateway_still_holds, http_relay_url, relay_transport,
};
use crate::api::{RelayConfig, VauchiResult};
use crate::clock::Clock;
use crate::crypto::PublicKey;
use crate::network::{DelayWindowAdvert, OhttpClient, request_pacer::RequestPacer};
use crate::notice::{direction::Receiver, own_pairing::OwnDeviceAuth, publish::Pending};
use crate::storage::{
    LockedReceiveStorage, NoticeSnapshot, NoticeStateKind, NoticeWrite, OwnDeviceNoticeKind,
    OwnDeviceNoticeSnapshot, OwnDeviceNoticeWrite, StorageError,
};

pub(in crate::api) fn receive(
    storage: &LockedReceiveStorage,
    relay: &RelayConfig,
    clock: Arc<dyn Clock>,
    unanchored: Option<OhttpClient>,
    pacer: Arc<RequestPacer>,
) -> VauchiResult<LockedRunOutcome> {
    let Some(_writer) = storage.try_notice_writer()? else {
        return Err(StorageError::InvalidData("cohort receiver is busy".into()).into());
    };
    let now = clock.unix_seconds();
    let Some((lease, observed)) = Lease::load(&storage.receive_tokens(), now)? else {
        return Ok(LockedRunOutcome::NothingStored);
    };
    if !lease.valid_at(now) {
        return Ok(LockedRunOutcome::WindowEnded);
    }
    super::context::check_scope(Some(lease.scope), relay)?;
    if relay.ohttp_delayed
        || storage
            .ohttp_cache()
            .load_delay_window(&relay.ohttp_endpoint())?
            .is_some()
    {
        return Ok(LockedRunOutcome::DelayedFetchesOffered);
    }
    let key = match (relay.ohttp_trust_anchor(), unanchored) {
        (Some(_), _) => {
            match storage
                .ohttp_cache()
                .load_held_ohttp_key(&http_relay_url(relay))?
            {
                Some(key)
                    if gateway_still_holds(
                        key.window,
                        vauchi_protocol::ohttp_key::window_of(now),
                    ) =>
                {
                    TransportOhttpKey::Signed(key)
                }
                _ => return Ok(LockedRunOutcome::NoOhttpKey),
            }
        }
        (None, Some(client)) => TransportOhttpKey::Unanchored(client),
        _ => return Ok(LockedRunOutcome::NoOhttpKey),
    };
    let transport = relay_transport(
        relay,
        &relay.server_url,
        relay.connect_timeout_ms,
        pacer,
        key,
        clock.clone(),
    )
    .with_request_window(clock.clone(), lease.unlocked_at, 86_400);
    let downloaded = BatchWindow::download(
        &transport,
        &lease.cursors,
        lease.created_at,
        now,
        false,
        None,
    );
    if let Some(DelayWindowAdvert::Advertised(window)) = transport.delay_window_advert() {
        storage
            .ohttp_cache()
            .save_delay_window(&relay.ohttp_endpoint(), window)?;
    }
    let window = match downloaded {
        Ok(window) => window,
        Err(_) if !lease.valid_at(clock.unix_seconds()) => {
            return Ok(LockedRunOutcome::WindowEnded);
        }
        Err(error) => return Err(error),
    };
    commit(storage, lease, observed, window, clock.as_ref())
}

type Advanced = (NoticeSnapshot, Zeroizing<Vec<u8>>);
type OwnAdvanced = (OwnDeviceNoticeSnapshot, Zeroizing<Vec<u8>>);

fn commit(
    storage: &LockedReceiveStorage,
    mut lease: Lease,
    observed: Zeroizing<Vec<u8>>,
    window: BatchWindow,
    clock: &dyn Clock,
) -> VauchiResult<LockedRunOutcome> {
    let notices = storage.notices();
    let own_notices = storage.own_device_notices();
    notices.with_notice_transaction(|| {
        let now = clock.unix_seconds();
        let current = storage
            .receive_tokens()
            .load_day(lease.unlocked_at / 86_400)?;
        if current.as_deref().map(Vec::as_slice) != Some(observed.as_slice()) {
            return Err(StorageError::NoticeMoved.into());
        }
        if !lease.valid_at(now) {
            return Ok(LockedRunOutcome::WindowEnded);
        }
        let mut writes: Vec<Advanced> = Vec::new();
        let mut own_writes: Vec<OwnAdvanced> = Vec::new();
        let mut stored = 0;
        for id in &lease.pairs {
            let peer_device = id.peer();
            if let Some(contact_id) = id.contact_id() {
                let receiver =
                    notices.snapshot(contact_id, NoticeStateKind::Receiver, &peer_device)?;
                let pending =
                    notices.snapshot(contact_id, NoticeStateKind::Pending, &peer_device)?;
                let (Some(receiving), Some(reading)) = (receiver.state(), pending.state()) else {
                    continue;
                };
                let mut receiving = Receiver::load(receiving, now).map_err(|_| unavailable())?;
                if receiving.seed_epoch() != id.incoming {
                    continue;
                }
                let mut reading = Pending::load(reading, now).map_err(|_| unavailable())?;
                for update in receiving.read(&window.notices, now) {
                    reading.note(&update.update_key, &update.commitment, now);
                }
                for body in reading.read(&window.contents, now, |_| true) {
                    let item = CohortInboxItem::new(id.clone(), body, now).encode()?;
                    storage.receive_inbox().put(&item)?;
                    stored += 1;
                }
                writes.push((receiver, receiving.save().map_err(|_| unavailable())?));
                writes.push((pending, reading.save().map_err(|_| unavailable())?));
            } else if let Some(peer_signing) = lease.own_peer_signing_key(&peer_device) {
                let receiver = own_notices.snapshot(&peer_device, OwnDeviceNoticeKind::Receiver)?;
                let pending = own_notices.snapshot(&peer_device, OwnDeviceNoticeKind::Pending)?;
                let (Some(receiving), Some(reading)) = (receiver.state(), pending.state()) else {
                    continue;
                };
                let mut receiving = Receiver::load(receiving, now).map_err(|_| unavailable())?;
                if receiving.seed_epoch() != id.incoming {
                    continue;
                }
                let mut reading = Pending::load(reading, now).map_err(|_| unavailable())?;
                let auth = OwnDeviceAuth {
                    identity_public: lease.identity_public,
                    sender_device_id: peer_device,
                    receiver_device_id: lease.device,
                    own_signing: None,
                    peer_signing: PublicKey::from_bytes(peer_signing),
                };
                for update in receiving.read_own(&window.notices, now, &auth) {
                    reading.note(&update.update_key, &update.commitment, now);
                }
                own_writes.push((receiver, receiving.save().map_err(|_| unavailable())?));
                own_writes.push((pending, reading.save().map_err(|_| unavailable())?));
            }
        }
        let writes: Vec<_> = writes
            .iter()
            .map(|(held, state)| NoticeWrite::new(held, state))
            .collect();
        notices.save_many_inner(&writes)?;
        let own_writes: Vec<_> = own_writes
            .iter()
            .map(|(held, state)| OwnDeviceNoticeWrite::new(held, state))
            .collect();
        own_notices.save_many_inner(&own_writes)?;
        lease.cursors = window.cursors;
        lease.store(&storage.receive_tokens())?;
        Ok(LockedRunOutcome::Received { stored, left: 0 })
    })
}
