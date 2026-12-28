// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Link-mode exchange as a domain API (private#670): share a link or accept
//! one, then advance until the exchange completes. Lets a shell without the
//! presentation protocol (the CLI) run the same ceremony the apps run, over
//! the same core pieces: the initiator and responder state machines, the
//! relay escrow round trip ([`Vauchi::run_escrow_command`]) and
//! [`Vauchi::complete_link_exchange`].

use super::ProfileEngine;
use crate::api::error::{VauchiError, VauchiResult};
use crate::card::ContactCard;
use crate::exchange::X25519KeyPair;
use crate::exchange::link_initiator::{
    LinkInitiatorFailureReason, LinkInitiatorSession, LinkInitiatorState,
};
#[cfg(not(feature = "notice-core"))]
use crate::exchange::link_mode::link_card_payload;
#[cfg(feature = "notice-core")]
use crate::exchange::link_mode::link_card_payload_with_registry;
use crate::exchange::link_mode::{
    LinkExchangeBinding, OwnCardFault, initiator_generate_named, parse_exchange_deep_link,
    parse_link_card_payload_for_relay, responder_open,
};
use crate::exchange::link_pake::LinkCode;
use crate::exchange::link_responder::{
    LinkResponderFailureReason, LinkResponderSession, LinkResponderState,
};
use crate::platform::{Command, Event};
use vauchi_protocol::escrow::MAX_BLOB_BYTES;

/// How long either side waits for the other, as the apps do (ADR-035's
/// five-minute link window).
const LINK_EXCHANGE_DEADLINE_SECS: u64 = 300;

/// A link-mode exchange in progress on this device.
pub struct LinkExchange {
    role: Role,
    /// Fresh per exchange: its public half is signed into our bootstrap,
    /// its secret completes the exchange (ADR-050).
    exchange_keypair: X25519KeyPair,
    /// Our card as it was when the exchange started, the most it may send.
    /// Each side signs its card only once its escrow keys exist (#942), cut
    /// again by the owner's choice then, so a field hidden meanwhile stays
    /// out (vauchi/private#1602).
    card: ContactCard,
    /// The groups the owner picked for this exchange: the card is cut to
    /// them, and a new contact is put in them (vauchi/private#1602).
    groups: Vec<String>,
    /// The name the owner chose for this exchange, which the card carries
    /// when it is signed (vauchi/private#1606).
    display_name: Option<String>,
    finished: Option<LinkExchangeProgress>,
}

enum Role {
    Initiator(Box<LinkInitiatorSession>),
    Responder(Box<LinkResponderSession>),
}

/// Where a link-mode exchange stands after an advance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkExchangeProgress {
    /// Still waiting for the other side or the relay.
    Waiting,
    /// Both cards arrived; the contact exists. `already_held` says it
    /// existed before this exchange, which then changed nothing about it:
    /// a Link exchange never refreshes or rekeys a held contact
    /// (vauchi/private#1285).
    Completed {
        contact_id: String,
        already_held: bool,
    },
    /// The exchange ended without a contact (a stable failure id).
    Failed { reason: String },
}

impl LinkExchange {
    /// Still waiting on the other side or the relay.
    pub fn is_live(&self) -> bool {
        self.finished.is_none() && matches!(outcome(&self.role), Outcome::Waiting)
    }

    /// The code the initiator sends another way than the link. `None` for the
    /// responder, who typed it.
    pub fn code(&self) -> Option<&LinkCode> {
        match &self.role {
            Role::Initiator(session) => Some(session.code()),
            Role::Responder(_) => None,
        }
    }

    /// The other side's card is being fetched.
    pub fn is_retrieving(&self) -> bool {
        match &self.role {
            Role::Initiator(session) => {
                matches!(session.current_state(), LinkInitiatorState::Retrieving)
            }
            Role::Responder(session) => {
                matches!(session.current_state(), LinkResponderState::Retrieving)
            }
        }
    }
}

impl ProfileEngine {
    /// Start a link-mode exchange as the initiator: returns the link to send
    /// and the exchange to advance.
    /// No group picked: the card carries the Everyone fields no group
    /// governs.
    pub fn start_link_exchange(&self) -> VauchiResult<(String, LinkExchange)> {
        self.start_link_exchange_for(&[], None)
    }

    /// [`Self::start_link_exchange`] with `group_ids` picked: the card is
    /// cut to them and the new contact is put in them (vauchi/private#1602).
    /// The card and the name the link claims are `display_name` when the
    /// owner chose one for it (vauchi/private#1606).
    pub fn start_link_exchange_for(
        &self,
        group_ids: &[String],
        display_name: Option<&str>,
    ) -> VauchiResult<(String, LinkExchange)> {
        let card = self.exchange_card(group_ids, display_name)?;
        let exchange_keypair = X25519KeyPair::generate();
        let link_name = match display_name {
            Some(name) => name.to_owned(),
            None => self
                .identity()
                .map(|identity| identity.display_name().to_string())
                .unwrap_or_default(),
        };
        let (initiation, presence) = initiator_generate_named(&link_name);
        let link = initiation.url.clone();
        let deadline = self.clock().unix_seconds() + LINK_EXCHANGE_DEADLINE_SECS;
        let session = LinkInitiatorSession::new(initiation, presence, deadline);
        Ok((
            link,
            LinkExchange {
                role: Role::Initiator(Box::new(session)),
                exchange_keypair,
                card,
                groups: group_ids.to_vec(),
                display_name: display_name.map(str::to_owned),
                finished: None,
            },
        ))
    }

    /// Accept another person's exchange link as the responder, with the code
    /// they sent another way.
    pub fn accept_link_exchange_with_code(
        &self,
        link: &str,
        code: &str,
    ) -> VauchiResult<LinkExchange> {
        let payload = parse_exchange_deep_link(link.trim())
            .map_err(|e| VauchiError::InvalidState(format!("not an exchange link: {e}")))?;
        let code = LinkCode::parse(code)
            .map_err(|e| VauchiError::InvalidState(format!("link exchange: {e}")))?;
        self.accept_link_exchange_payload(&payload, &code)
    }

    /// Accept an already parsed (and consented) exchange link, with no group
    /// picked.
    pub fn accept_link_exchange_payload(
        &self,
        payload: &crate::exchange::link_mode::DeepLinkPayload,
        code: &LinkCode,
    ) -> VauchiResult<LinkExchange> {
        self.accept_link_exchange_payload_for(payload, code, &[], None)
    }

    /// [`Self::accept_link_exchange_payload`] with `group_ids` picked: the
    /// card is cut to them and the new contact is put in them
    /// (vauchi/private#1602). The card carries `display_name` when the
    /// owner chose one for it (vauchi/private#1606).
    pub fn accept_link_exchange_payload_for(
        &self,
        payload: &crate::exchange::link_mode::DeepLinkPayload,
        code: &LinkCode,
        group_ids: &[String],
        display_name: Option<&str>,
    ) -> VauchiResult<LinkExchange> {
        let card = self.exchange_card(group_ids, display_name)?;
        let exchange_keypair = X25519KeyPair::generate();
        let opening = responder_open(payload.as_parsed(), code)
            .map_err(|e| VauchiError::InvalidState(format!("link exchange: {e}")))?;
        let deadline = self.clock().unix_seconds() + LINK_EXCHANGE_DEADLINE_SECS;
        Ok(LinkExchange {
            role: Role::Responder(Box::new(LinkResponderSession::new(opening, deadline))),
            exchange_keypair,
            card,
            groups: group_ids.to_vec(),
            display_name: display_name.map(str::to_owned),
            finished: None,
        })
    }

    /// Feed one relay event to the exchange, run what it queues, and report
    /// progress. For events that arrive from outside the advance loop.
    pub fn feed_link_exchange_event(
        &self,
        exchange: &mut LinkExchange,
        event: Event,
    ) -> VauchiResult<LinkExchangeProgress> {
        if let Some(done) = &exchange.finished {
            return Ok(done.clone());
        }
        self.apply_and_follow(exchange, event);
        Ok(self.settle(exchange))
    }

    /// Run the exchange's pending relay steps once and report progress. Once
    /// finished, keeps reporting the same outcome.
    pub fn advance_link_exchange(
        &self,
        exchange: &mut LinkExchange,
    ) -> VauchiResult<LinkExchangeProgress> {
        if let Some(done) = &exchange.finished {
            return Ok(done.clone());
        }
        let queued = match &mut exchange.role {
            Role::Initiator(session) => session.drain_pending_commands(),
            Role::Responder(session) => session.drain_pending_commands(),
        };
        for command in queued {
            // A failed deposit ends the exchange; the rest of the batch
            // (our encrypted card) must not reach the relay after it.
            if !matches!(outcome(&exchange.role), Outcome::Waiting) {
                break;
            }
            self.run_and_feed(exchange, &command);
        }
        // The machines queue a Check only on a transition; poll the gate
        // they are watching once per advance.
        if let Some(gate_hash) = watched_gate(&exchange.role) {
            self.run_and_feed(
                exchange,
                &Command::RelayEscrowCheck {
                    gate_hash,
                    suggested_interval_ms: 0,
                },
            );
        }
        let now = self.clock().unix_seconds();
        match &mut exchange.role {
            Role::Initiator(session) => session.tick(now),
            Role::Responder(session) => session.tick(now),
        }

        Ok(self.settle(exchange))
    }

    /// Report progress; on a terminal state, complete the exchange once and
    /// remember the outcome.
    fn settle(&self, exchange: &mut LinkExchange) -> LinkExchangeProgress {
        let progress = match outcome(&exchange.role) {
            Outcome::Waiting => return LinkExchangeProgress::Waiting,
            Outcome::Finalized(card_bytes) => match binding(exchange) {
                Some(binding) => {
                    match self.complete_link_exchange_reporting(
                        &card_bytes,
                        &exchange.exchange_keypair,
                        &binding,
                    ) {
                        Ok((contact_id, already_held)) => {
                            // A held contact is left as it was (#1285).
                            if !already_held {
                                self.file_new_link_contact(&exchange.groups, &contact_id);
                            }
                            LinkExchangeProgress::Completed {
                                contact_id,
                                already_held,
                            }
                        }
                        Err(error) => LinkExchangeProgress::Failed {
                            reason: completion_failure(&error),
                        },
                    }
                }
                None => LinkExchangeProgress::Failed {
                    reason: "completion_failed".to_string(),
                },
            },
            Outcome::Failed(reason) => LinkExchangeProgress::Failed { reason },
        };
        exchange.finished = Some(progress.clone());
        progress
    }

    /// Put a contact this exchange made in the groups picked for it, then
    /// record what it may see as the revocation baseline, as the in-person
    /// modes do: without one, a field revoked before the first update would
    /// never be removed from the peer's card. A step that fails is logged
    /// and skipped: the contact exists either way.
    fn file_new_link_contact(&self, group_ids: &[String], contact_id: &str) {
        for group_id in group_ids {
            if let Err(error) = self.add_contact_to_group(group_id, contact_id) {
                tracing::warn!(%error, "[Exchange] link contact not put in a picked group");
            }
        }
        if let Err(error) = self.initialize_sent_baseline(contact_id) {
            tracing::warn!(%error, "[Exchange] link contact's sent baseline not recorded");
        }
    }

    /// Run one escrow command, feed its event to the machine, and run the
    /// follow-ups it queues.
    fn run_and_feed(&self, exchange: &mut LinkExchange, command: &Command) {
        if let Some(event) = self.run_escrow_command(command) {
            self.apply_and_follow(exchange, event);
        }
    }

    /// Apply one event to the machine and run the follow-ups it queues. A side
    /// that has just derived its escrow keys gets our card signed for the
    /// exchange binding (#942).
    fn apply_and_follow(&self, exchange: &mut LinkExchange, event: Event) {
        let own_card = |binding: &LinkExchangeBinding| {
            let card = self
                .card_at_signing(
                    &exchange.card,
                    &exchange.groups,
                    exchange.display_name.as_deref(),
                )
                .map_err(|error| OwnCardFault::Failed {
                    detail: error.to_string(),
                })?;
            self.checked_own_card(&exchange.exchange_keypair, &card, binding)
        };
        let follow_ups = match &mut exchange.role {
            Role::Initiator(session) => {
                session.apply_hardware_event(event);
                if let Some(binding) = session.binding().copied()
                    && matches!(session.current_state(), LinkInitiatorState::AwaitingCard)
                {
                    match own_card(&binding) {
                        Ok(signed) => session.deposit_card(&signed),
                        Err(fault) => session.refuse_own_card(fault),
                    }
                }
                session.drain_pending_commands()
            }
            Role::Responder(session) => {
                session.apply_hardware_event(event);
                if matches!(session.current_state(), LinkResponderState::AwaitingCard) {
                    match own_card(session.binding()) {
                        Ok(signed) => session.deposit_card(&signed),
                        Err(fault) => session.refuse_own_card(fault),
                    }
                }
                session.drain_pending_commands()
            }
        };
        for command in follow_ups {
            self.run_and_feed(exchange, &command);
        }
    }

    /// The card to sign: what the picked groups may see now, within what
    /// the exchange started with, so it never sends a field granted after
    /// the start nor one hidden since, under the name chosen at the start.
    fn card_at_signing(
        &self,
        started_with: &ContactCard,
        group_ids: &[String],
        display_name: Option<&str>,
    ) -> VauchiResult<ContactCard> {
        let started: std::collections::HashSet<String> = started_with
            .fields()
            .iter()
            .map(|field| field.id().to_owned())
            .collect();
        Ok(self
            .exchange_card(group_ids, display_name)?
            .filtered_to(&started))
    }

    /// Our card signed for `binding`, opened as the peer will open it, so a
    /// card the peer would refuse ends the exchange here, saying why, and
    /// never reaches the peer (as Glance does since 6329986d2,
    /// vauchi/private#1572). A card over the deposit limit is left to the
    /// session, which refuses it on the sealed size the relay counts.
    fn checked_own_card(
        &self,
        exchange_keypair: &X25519KeyPair,
        card: &ContactCard,
        binding: &LinkExchangeBinding,
    ) -> Result<Vec<u8>, OwnCardFault> {
        let signed = self.signed_card(exchange_keypair, card, binding)?;
        if signed.len() <= MAX_BLOB_BYTES {
            parse_link_card_payload_for_relay(
                &signed,
                binding,
                Some(&self.config.relay.server_url),
            )
            .map_err(|error| OwnCardFault::Failed {
                detail: error.to_string(),
            })?;
        }
        Ok(signed)
    }

    /// Our card signed for `binding`, carrying this device's registry so
    /// the peer can send it card updates (vauchi/private#1572). The registry
    /// is checked as the peer checks it first, so a refusal of it is told
    /// apart from any other (#1585).
    #[cfg(feature = "notice-core")]
    fn signed_card(
        &self,
        exchange_keypair: &X25519KeyPair,
        card: &ContactCard,
        binding: &LinkExchangeBinding,
    ) -> Result<Vec<u8>, OwnCardFault> {
        let identity = self.identity().ok_or_else(no_identity)?;
        let (registry, device_key) =
            self.cohort_exchange_bootstrap()
                .map_err(|error| match error {
                    VauchiError::Exchange(crate::exchange::ExchangeError::OwnDeviceNotSynced) => {
                        OwnCardFault::Unsigned {
                            detail: error.to_string(),
                        }
                    }
                    other => OwnCardFault::Failed {
                        detail: other.to_string(),
                    },
                })?;
        crate::exchange::registry_bootstrap::open(
            registry.to_json().as_bytes(),
            identity.signing_public_key(),
        )
        .map_err(|_| OwnCardFault::Refused {
            detail: crate::exchange::ExchangeError::OwnDeviceRegistryInvalid.to_string(),
        })?;
        Ok(link_card_payload_with_registry(
            identity.signing_keypair(),
            exchange_keypair.public_key(),
            self.relay_server_url(),
            card,
            binding,
            &registry,
            &device_key,
        ))
    }

    /// A build without the notice core has no registry to carry.
    #[cfg(not(feature = "notice-core"))]
    fn signed_card(
        &self,
        exchange_keypair: &X25519KeyPair,
        card: &ContactCard,
        binding: &LinkExchangeBinding,
    ) -> Result<Vec<u8>, OwnCardFault> {
        let identity = self.identity().ok_or_else(no_identity)?;
        Ok(link_card_payload(
            identity.signing_keypair(),
            exchange_keypair.public_key(),
            self.relay_server_url(),
            card,
            binding,
        ))
    }
}

/// The exchange both cards are signed for, once it is known.
fn binding(exchange: &LinkExchange) -> Option<LinkExchangeBinding> {
    match &exchange.role {
        Role::Initiator(session) => session.binding().copied(),
        Role::Responder(session) => Some(*session.binding()),
    }
}

fn watched_gate(role: &Role) -> Option<Vec<u8>> {
    match role {
        Role::Initiator(session) => match session.current_state() {
            LinkInitiatorState::Polling => Some(session.handshake_gate_bytes()),
            LinkInitiatorState::Retrieving => session.escrow_gate_bytes(),
            _ => None,
        },
        Role::Responder(session) => match session.current_state() {
            LinkResponderState::AwaitingPresence => Some(session.handshake_gate_bytes()),
            LinkResponderState::Polling => session.escrow_gate_bytes(),
            _ => None,
        },
    }
}

enum Outcome {
    Waiting,
    Finalized(Vec<u8>),
    Failed(String),
}

fn outcome(role: &Role) -> Outcome {
    match role {
        Role::Initiator(session) => match session.current_state() {
            LinkInitiatorState::Finalized { card_bytes } => Outcome::Finalized(card_bytes.clone()),
            LinkInitiatorState::Failed(reason) => Outcome::Failed(initiator_failure(reason)),
            _ => Outcome::Waiting,
        },
        Role::Responder(session) => match session.current_state() {
            LinkResponderState::Finalized { card_bytes } => Outcome::Finalized(card_bytes.clone()),
            LinkResponderState::Failed(reason) => Outcome::Failed(responder_failure(reason)),
            _ => Outcome::Waiting,
        },
    }
}

fn initiator_failure(reason: &LinkInitiatorFailureReason) -> String {
    match reason {
        LinkInitiatorFailureReason::PollingTimedOut => "polling_timed_out",
        LinkInitiatorFailureReason::HandshakeFailed { .. } => "handshake_failed",
        LinkInitiatorFailureReason::DecryptError { .. } => "decrypt_error",
        LinkInitiatorFailureReason::DepositRejected => "deposit_rejected",
        LinkInitiatorFailureReason::Cancelled => "cancelled",
        LinkInitiatorFailureReason::OwnCard(fault) => own_card_failure(fault),
    }
    .to_string()
}

fn responder_failure(reason: &LinkResponderFailureReason) -> String {
    match reason {
        LinkResponderFailureReason::PollingTimedOut => "polling_timed_out",
        LinkResponderFailureReason::DepositRejected => "deposit_rejected",
        LinkResponderFailureReason::LinkAlreadyUsed => "link_already_used",
        LinkResponderFailureReason::HandshakeFailed { .. } => "handshake_failed",
        LinkResponderFailureReason::DecryptError { .. } => "decrypt_error",
        LinkResponderFailureReason::Cancelled => "cancelled",
        LinkResponderFailureReason::OwnCard(fault) => own_card_failure(fault),
    }
    .to_string()
}

fn own_card_failure(fault: &OwnCardFault) -> &'static str {
    match fault {
        OwnCardFault::TooLarge { .. } => "card_too_large",
        OwnCardFault::Unsigned { .. } => "card_unsigned",
        OwnCardFault::Refused { .. } => "card_refused",
        OwnCardFault::Failed { .. } => "card_failed",
    }
}

fn no_identity() -> OwnCardFault {
    OwnCardFault::Failed {
        detail: VauchiError::IdentityNotInitialized.to_string(),
    }
}

fn completion_failure(error: &VauchiError) -> String {
    match error {
        VauchiError::Exchange(crate::exchange::ExchangeError::SelfExchange) => "self_exchange",
        VauchiError::ContactLimitReached(_) => "contact_limit",
        _ => "completion_failed",
    }
    .to_string()
}
