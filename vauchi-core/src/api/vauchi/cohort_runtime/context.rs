// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

use serde::Serialize;
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use super::super::ProfileEngine;
use super::state::{PairId, unavailable};
use crate::api::{RelayConfig, VauchiError, VauchiResult};
use crate::card::ContactCard;
use crate::contact::Contact;
use crate::contact::labels::ResolvedPresentation;
use crate::crypto::{PublicKey, SigningKeyPair};
use crate::notice::keys::{Label, own_device_seed_epoch, seed_epoch};
use crate::storage::WipeState;

pub(super) struct Peer {
    pub(super) id: PairId,
    pub(super) public: [u8; 32],
    pub(super) signing: [u8; 32],
    capability: u64,
    registry: u64,
}

pub(super) struct View {
    pub(super) contact: Contact,
    pub(super) card: ContactCard,
    pub(super) peers: Vec<Peer>,
}

/// How long each device publishes a wipe, from its first tick of it
/// (owner, 2026-12-15, ADR-056 amendment).
pub(super) const WIPE_SECONDS: u64 = 28 * 86_400;

/// A contact blocked with the wipe, inside this device's window: the
/// empty card the tick publishes to them, and the bytes this device signed
/// for it on its first tick, which every later tick publishes unchanged.
pub(super) struct Wiping {
    pub(super) view: View,
    pub(super) signed: Option<Zeroizing<Vec<u8>>>,
}

/// Cohort-capable active sibling device of this identity, with its directional
/// own-device `PairId` and pinned per-device signing key (vauchi/private#1486
/// slices 4a/4b).
#[derive(Serialize)]
pub(super) struct OwnPeer {
    pub(super) id: PairId,
    pub(super) device_id: [u8; 32],
    pub(super) public: [u8; 32],
    pub(super) signing: [u8; 32],
    pub(super) capability: u64,
}

pub(super) struct Context {
    pub(super) identity_public: [u8; 32],
    pub(super) device: [u8; 32],
    pub(super) own_signing: SigningKeyPair,
    pub(super) own_pending: bool,
    /// True when this device still owes its own card picture from a link
    /// snapshot (Slice 9e, T52/OQ15): suppresses own-card publication while
    /// keeping contact receive and own-device text-edit sync active.
    pub(super) own_picture_owed: bool,
    pub(super) cohort: u32,
    pub(super) created_at: u64,
    pub(super) views: Vec<View>,
    pub(super) wiping: Vec<Wiping>,
    /// Contacts whose wipe window ended by this device's clock, still
    /// holding their signed card.
    pub(super) wipes_ended: Vec<String>,
    pub(super) own_peers: Vec<OwnPeer>,
    pub(super) own_device_ids: std::collections::BTreeSet<[u8; 32]>,
    pub(super) contacts: std::collections::BTreeSet<String>,
    /// The contacts blocked now.
    pub(super) blocked: std::collections::BTreeSet<String>,
    pub(super) projection: [u8; 32],
    pub(super) digest: [u8; 32],
    pub(super) scope: [u8; 32],
}

impl Context {
    /// Where a device with no cursor starts reading: its first cohort
    /// exchange, never before the device existed, so a restored or linked
    /// device starts at its own creation; with no cohort contact and no linked
    /// own sibling, `now`, since nothing can be addressed to it yet
    /// (maintainer, 2026-12-03, vauchi/private#1489; #1486 slice 4b).
    /// Never after `now`: an exchange stamped by a clock set forward would
    /// otherwise move the cursor past periods still to come.
    pub(super) fn read_from(&self, now: u64) -> u64 {
        let earliest_contact = self
            .views
            .iter()
            .filter_map(|view| view.contact.exchange_timestamp())
            .min();
        if !self.own_peers.is_empty() {
            return self.created_at.min(now);
        }
        match earliest_contact {
            Some(first) => first.max(self.created_at).min(now),
            None => now,
        }
    }

    pub(super) fn read(engine: &ProfileEngine) -> VauchiResult<Option<Self>> {
        let identity = engine.identity.as_ref().ok_or_else(unavailable)?;
        let devices = engine.storage.device();
        let Some(registry) = devices.load_own_device_registry(identity)? else {
            return Ok(None);
        };
        let Some(own) = registry.find_device(identity.device_id()) else {
            return Ok(None);
        };
        if own.revoked || own.notice_cohort != Some(1) || own.notice_capability_version == 0 {
            return Ok(None);
        }
        let signing = devices.load_or_create_device_signing_key(identity)?;
        if own.signing_public_key != Some(*signing.public_key().as_bytes()) {
            return Err(unavailable());
        }
        let own_card = engine.storage.own_card().load()?.ok_or_else(unavailable)?;
        let groups = engine.storage.labels().load_group_manager()?;
        let default = ResolvedPresentation {
            display_name: own_card.display_name().to_owned(),
            bio: own_card.bio().map(str::to_owned),
            avatar: own_card.avatar().map(<[u8]>::to_vec),
        };
        // MC-10 M5 (Codex A1 F5): read all non-deleted contacts in one query so
        // `context.contacts` retains archived contacts' IDs across archive -> tick -> unarchive,
        // while `views` still excludes archived contacts from active publishing.
        let mut all_contacts = engine.storage.contacts().list_non_deleted_contacts()?;
        all_contacts.sort_by(|left, right| left.id().cmp(right.id()));
        let ids: std::collections::BTreeSet<String> = all_contacts
            .iter()
            .map(|contact| contact.id().to_owned())
            .collect();
        // MC-10 M6 + Claude F7 / Kimi F2: build `blocked` before filtering out
        // archived contacts so a blocked+archived contact still has its Sender
        // row scrubbed of superseded group keys.
        let blocked = all_contacts
            .iter()
            .filter(|contact| contact.is_blocked())
            .map(|contact| contact.id().to_owned())
            .collect();
        let (wiping, wipes_ended) = wiping(engine, &all_contacts, &own_card)?;
        let contacts: Vec<_> = all_contacts
            .into_iter()
            .filter(|contact| !contact.is_archived())
            .collect();
        let mut views = Vec::new();
        for contact in contacts {
            if !contact.is_exchanged()
                || contact.is_blocked()
                || engine.restored_waiting_for_rekey(contact.id())?
            {
                continue;
            }
            let peers = peers(engine, &contact)?;
            if peers.is_empty() {
                continue;
            }
            let mut fields = std::collections::HashSet::new();
            for field in own_card.fields() {
                if engine.field_visible_to_contact(contact.id(), Some(&own_card), field.id())? {
                    fields.insert(field.id().to_owned());
                }
            }
            let presentation = groups.resolve_presentation(contact.id(), &default);
            let mut card = own_card.filtered_to(&fields);
            card.set_display_name(&presentation.display_name)
                .map_err(|_| unavailable())?;
            card.set_bio(presentation.bio.as_deref().unwrap_or_default())
                .map_err(|_| unavailable())?;
            match presentation.avatar {
                Some(avatar) => card
                    .set_received_avatar(avatar)
                    .map_err(|_| unavailable())?,
                None => card.clear_avatar(),
            }
            let card = crate::notice::card::shared_card(&card);
            views.push(View {
                contact,
                card,
                peers,
            });
        }
        let projection = digest(
            &views
                .iter()
                .map(|view| (view.contact.id(), &view.card))
                .collect::<Vec<_>>(),
        )?;
        let identity_public = *identity.signing_public_key();
        let own_exchange = identity.device_info().exchange_keypair();
        let own_public = *own_exchange.public_key();
        let own_id = *identity.device_id();
        let mut own_peers: Vec<OwnPeer> = registry
            .active_devices()
            .into_iter()
            .filter(|device| {
                device.device_id != own_id
                    && device.notice_cohort == Some(1)
                    && device.notice_capability_version > 0
                    && device.signing_public_key.is_some()
            })
            .filter_map(|device| {
                let dh = own_exchange
                    .diffie_hellman(&device.exchange_public_key)
                    .ok()?;
                let outgoing_label = Label::new(&own_public, &device.exchange_public_key);
                let incoming_label = Label::new(&device.exchange_public_key, &own_public);
                let outgoing = own_device_seed_epoch(
                    &dh,
                    &identity_public,
                    &own_id,
                    &device.device_id,
                    &outgoing_label,
                )
                .id();
                let incoming = own_device_seed_epoch(
                    &dh,
                    &identity_public,
                    &device.device_id,
                    &own_id,
                    &incoming_label,
                )
                .id();
                Some(OwnPeer {
                    id: PairId::own_device(device.device_id, outgoing, incoming),
                    device_id: device.device_id,
                    public: device.exchange_public_key,
                    signing: device.signing_public_key?,
                    capability: device.notice_capability_version,
                })
            })
            .collect();
        own_peers.sort_by_key(|peer| peer.device_id);
        let own_device_ids: std::collections::BTreeSet<[u8; 32]> = registry
            .active_devices()
            .into_iter()
            .filter(|device| device.device_id != own_id)
            .map(|device| device.device_id)
            .collect();
        let routing: Vec<_> = views
            .iter()
            .flat_map(|view| {
                view.peers
                    .iter()
                    .map(|peer| (&peer.id, peer.capability, peer.registry))
            })
            .collect();
        let wiping_routing: Vec<_> = wiping
            .iter()
            .map(|wiping| {
                let peers: Vec<_> = wiping.view.peers.iter().map(|peer| &peer.id).collect();
                (wiping.view.contact.id(), peers, wiping.signed.is_some())
            })
            .collect();
        let own_picture_owed = engine.is_own_picture_owed()?;
        let scope = relay_scope(&engine.config.relay)?;
        let digest = digest(&(
            scope,
            identity.device_id(),
            own.notice_capability_version,
            own.pending,
            own_picture_owed,
            registry.version(),
            &projection,
            routing,
            &own_peers,
        ))?;
        let digest = match wiping_routing.is_empty() {
            true => digest,
            false => self::digest(&(digest, wiping_routing))?,
        };
        Ok(Some(Self {
            identity_public,
            device: own_id,
            own_signing: signing,
            own_pending: own.pending,
            own_picture_owed,
            cohort: 1,
            created_at: own.created_at,
            views,
            wiping,
            wipes_ended,
            own_peers,
            own_device_ids,
            contacts: ids,
            blocked,
            projection,
            digest,
            scope,
        }))
    }
}

/// The wipes inside this device's window, as views of an empty card with
/// the name stored at the block (ADR-056 amendment 2026-12-15); and the
/// contacts whose window ended by the clock now. The card is the own card
/// filtered to no field, so it keeps the card id every view carries.
fn wiping(
    engine: &ProfileEngine,
    contacts: &[Contact],
    own_card: &ContactCard,
) -> VauchiResult<(Vec<Wiping>, Vec<String>)> {
    let now = engine.clock.unix_seconds();
    let mut wiping = Vec::new();
    let mut ended = Vec::new();
    for wipe in engine.storage.block_wipes().list()? {
        let signed = match wipe.state {
            WipeState::Requested => None,
            WipeState::Frozen { card, started_at } => {
                if now >= started_at.saturating_add(WIPE_SECONDS) {
                    ended.push(wipe.contact_id);
                    continue;
                }
                Some(card)
            }
            WipeState::Ended => continue,
        };
        let Some(contact) = contacts
            .iter()
            .find(|contact| contact.id() == wipe.contact_id)
        else {
            continue;
        };
        if !contact.is_exchanged()
            || !contact.is_blocked()
            || engine.restored_waiting_for_rekey(contact.id())?
        {
            continue;
        }
        let peers = peers(engine, contact)?;
        if peers.is_empty() {
            continue;
        }
        let mut card = own_card.filtered_to(&std::collections::HashSet::new());
        card.set_display_name(&wipe.name)
            .map_err(|_| unavailable())?;
        card.set_bio("").map_err(|_| unavailable())?;
        card.clear_avatar();
        wiping.push(Wiping {
            view: View {
                contact: contact.clone(),
                card: crate::notice::card::shared_card(&card),
                peers,
            },
            signed,
        });
    }
    Ok((wiping, ended))
}

/// The name a block's wipe of `contact` carries: the one their view shows
/// now. `None` when no device of theirs is in the cohort, since nothing
/// could reach them.
pub(in crate::api::vauchi) fn wipe_name(
    engine: &ProfileEngine,
    contact: &Contact,
) -> VauchiResult<Option<String>> {
    if !contact.is_exchanged() || peers(engine, contact)?.is_empty() {
        return Ok(None);
    }
    let display_name = match engine.storage.own_card().load()? {
        Some(card) => card.display_name().to_owned(),
        None => engine
            .identity
            .as_ref()
            .ok_or_else(unavailable)?
            .display_name()
            .to_owned(),
    };
    let default = ResolvedPresentation {
        display_name,
        bio: None,
        avatar: None,
    };
    let groups = engine.storage.labels().load_group_manager()?;
    Ok(Some(
        groups
            .resolve_presentation(contact.id(), &default)
            .display_name,
    ))
}

fn peers(engine: &ProfileEngine, contact: &Contact) -> VauchiResult<Vec<Peer>> {
    let devices = engine.storage.device();
    let Some(registry) = devices.load_contact_device_registry(contact.id())? else {
        return Ok(Vec::new());
    };
    let Some(pins) = devices.load_contact_device_pins(contact.id())? else {
        return Ok(Vec::new());
    };
    let Some(owner) = contact.public_key() else {
        return Ok(Vec::new());
    };
    if registry
        .verify_against_pinned(&PublicKey::from_bytes(*owner), &pins)
        .is_err()
    {
        return Ok(Vec::new());
    }
    let identity = engine.identity.as_ref().ok_or_else(unavailable)?;
    let own = identity.device_info().exchange_keypair();
    let shared = contact.shared_key().ok_or_else(unavailable)?;
    let mut peers = Vec::new();
    for device in registry.active_devices() {
        if device.notice_cohort != Some(1)
            || device.notice_capability_version == 0
            || device.signing_public_key.is_none()
            || pins.pinned(&device.device_id) != device.signing_public_key
            || own.diffie_hellman(&device.exchange_public_key).is_err()
        {
            continue;
        }
        let outgoing = seed_epoch(
            shared.as_bytes(),
            &Label::new(own.public_key(), &device.exchange_public_key),
        )
        .id();
        let incoming = seed_epoch(
            shared.as_bytes(),
            &Label::new(&device.exchange_public_key, own.public_key()),
        )
        .id();
        peers.push(Peer {
            id: PairId::contact(
                contact.id().to_owned(),
                device.device_id,
                outgoing,
                incoming,
            ),
            public: device.exchange_public_key,
            signing: device.signing_public_key.ok_or_else(unavailable)?,
            capability: device.notice_capability_version,
            registry: registry.version(),
        });
    }
    peers.sort_by_key(|peer| peer.id.peer());
    Ok(peers)
}

#[cfg(feature = "testing")]
impl ProfileEngine {
    /// The device ids of `contact_id`'s devices this device's writer
    /// addresses, as `peers` chooses them, for tests that must observe that
    /// choice rather than restate its rule (vauchi/private#1486).
    pub fn notice_peer_devices(&self, contact_id: &str) -> VauchiResult<Vec<[u8; 32]>> {
        let Some(contact) = self.storage.contacts().load_contact(contact_id)? else {
            return Ok(Vec::new());
        };
        Ok(peers(self, &contact)?
            .into_iter()
            .map(|peer| peer.id.peer())
            .collect())
    }
}

pub(super) fn digest(value: &impl Serialize) -> VauchiResult<[u8; 32]> {
    let encoded = Zeroizing::new(serde_json::to_vec(value).map_err(|_| unavailable())?);
    Ok(Sha256::digest(encoded.as_slice()).into())
}

pub(super) fn relay_scope(relay: &RelayConfig) -> VauchiResult<[u8; 32]> {
    digest(&(
        "vauchi-cohort-relay-scope-v1",
        &relay.server_url,
        relay.ohttp_endpoint(),
    ))
}

pub(super) fn check_scope(saved: Option<[u8; 32]>, relay: &RelayConfig) -> VauchiResult<()> {
    let Some(saved) = saved else {
        return Ok(());
    };
    if saved != relay_scope(relay)? {
        return Err(VauchiError::InvalidState(
            "cohort relay change requires explicit migration".into(),
        ));
    }
    Ok(())
}
