// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The card an exchange sends, and the only calls in this crate that put
//! it on the wire (vauchi/private#1602). Each call takes an
//! [`ExchangeCard`], which only [`ExchangeCard::picked`] fills with fields,
//! so no mode can send the unfiltered own card;
//! `tests/it/exchange_card_source_tests.rs` fails a send written anywhere
//! else.

use std::sync::Arc;

use vauchi_core::clock::Clock;
use vauchi_core::contact_card::ContactCard;
use vauchi_core::exchange::{BleCardPayload, ExchangeSession, ManualConfirmationVerifier, UsbRole};
use vauchi_core::identity::Identity;

use crate::i18n::Locale;
use crate::ui::DirectTransportEngine;

/// This profile's card as one exchange shares it.
pub(crate) struct ExchangeCard(ContactCard);

impl ExchangeCard {
    /// The own card cut to what the picked groups may see, by the rule of
    /// [`vauchi_core::contact::labels::shared_field_ids`] (no group picked:
    /// the fields toggled Everyone that no group governs). `None` without
    /// an own card.
    pub(crate) fn picked(vauchi: &vauchi_core::api::Vauchi, group_ids: &[String]) -> Option<Self> {
        let card = vauchi.own_card().ok().flatten()?;
        let groups = vauchi.list_groups().unwrap_or_default();
        let allow = vauchi_core::contact::labels::shared_field_ids(
            group_ids,
            &groups,
            card.field_visibility(),
        );
        Some(Self(card.filtered_to(&allow)))
    }

    /// A name and no field, for a profile without its own card.
    pub(crate) fn bare(display_name: &str) -> Self {
        Self(ContactCard::new(display_name))
    }
}

pub(crate) fn ble_payload(
    identity_key: [u8; 32],
    display_name: String,
    exchange_key: [u8; 32],
    card: &ExchangeCard,
) -> BleCardPayload {
    let fields = card
        .0
        .fields()
        .iter()
        .map(|field| (field.label().to_string(), field.value().to_string()))
        .collect();
    let avatar = card.0.avatar().map(<[u8]>::to_vec);
    BleCardPayload::new(identity_key, display_name, exchange_key, fields, avatar)
}

pub(crate) fn multi_stage_session(
    vauchi: &vauchi_core::api::Vauchi,
    identity: &Identity,
    card: &ExchangeCard,
) -> vauchi_core::api::VauchiResult<vauchi_core::exchange::MultiStageSession> {
    #[cfg(feature = "notice-core")]
    {
        let _ = identity;
        vauchi.checked_cohort_exchange_session(&card.0)
    }
    #[cfg(not(feature = "notice-core"))]
    {
        let _ = vauchi;
        Ok(vauchi_core::exchange::MultiStageSession::for_identity(
            identity, &card.0, None,
        ))
    }
}

/// The Cable engine; the desktop is always the USB initiator. Without an
/// identity or a card it shows its failed screen.
pub(crate) fn cable_engine(
    identity: Option<Identity>,
    card: Option<ExchangeCard>,
    clock: Arc<dyn Clock>,
    locale: Locale,
) -> DirectTransportEngine {
    DirectTransportEngine::new(
        identity,
        card.map(|card| card.0),
        UsbRole::Initiator,
        clock,
        locale,
    )
}

pub(crate) fn qr_session(identity: Identity, card: ExchangeCard) -> ExchangeSession {
    ExchangeSession::new_qr(
        identity,
        card.0,
        ManualConfirmationVerifier::new(),
        vauchi_core::clock::SystemClock::shared(),
    )
}

#[cfg(all(feature = "network-http", feature = "storage"))]
pub(crate) fn start_link(
    vauchi: &vauchi_core::api::Vauchi,
    card: ExchangeCard,
) -> vauchi_core::api::VauchiResult<(String, vauchi_core::api::LinkExchange)> {
    vauchi.start_link_exchange_sharing(card.0)
}

#[cfg(all(feature = "network-http", feature = "storage"))]
pub(crate) fn accept_link(
    vauchi: &vauchi_core::api::Vauchi,
    payload: &vauchi_core::exchange::link_mode::DeepLinkPayload,
    code: &vauchi_core::exchange::link_pake::LinkCode,
    card: ExchangeCard,
) -> vauchi_core::api::VauchiResult<vauchi_core::api::LinkExchange> {
    vauchi.accept_link_exchange_payload_sharing(payload, code, card.0)
}
