// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The card every exchange sends: the own card cut to the groups its owner
//! picked for that exchange, by [`shared_field_ids`], the rule the card
//! updates read too (vauchi/private#1602, #1604). Each entry point here
//! takes the picked group ids, never a card, so a shell cannot send fields
//! the owner did not pick; an empty list is the no-group card, the
//! Everyone fields no group governs.

use super::super::error::{VauchiError, VauchiResult};
use super::ProfileEngine;
use crate::card::ContactCard;
use crate::contact::labels::shared_field_ids;
use crate::exchange::{
    BleCardPayload, ExchangeSession, ManualConfirmationVerifier, MultiStageSession, UsbRole,
};
use crate::identity::Identity;

impl ProfileEngine {
    /// The own card cut to `group_ids`, under `display_name` when the owner
    /// chose one for this exchange (vauchi/private#1606); without an own
    /// card, a bare card with that name or the identity's.
    pub(crate) fn exchange_card(
        &self,
        group_ids: &[String],
        display_name: Option<&str>,
    ) -> VauchiResult<ContactCard> {
        let identity = self
            .identity
            .as_ref()
            .ok_or(VauchiError::IdentityNotInitialized)?;
        let Some(card) = self.storage.contacts().load_own_card()? else {
            return Ok(ContactCard::new(
                display_name.unwrap_or(identity.display_name()),
            ));
        };
        let groups = self.storage.labels().load_all_groups()?;
        let shared = shared_field_ids(group_ids, &groups, card.field_visibility());
        let mut card = card.filtered_to(&shared);
        if let Some(name) = display_name {
            card.set_display_name(name)?;
        }
        Ok(card)
    }

    /// The identity, owned: the sessions below consume it.
    fn owned_identity(&self) -> VauchiResult<Identity> {
        let identity = self
            .identity
            .as_ref()
            .ok_or(VauchiError::IdentityNotInitialized)?;
        Identity::from_storage_bytes(&identity.to_storage_bytes(), self.clock.unix_seconds())
            .map_err(|e| VauchiError::InvalidState(format!("Failed to clone identity: {:?}", e)))
    }

    /// The Bluetooth card payload for an exchange with `group_ids` picked,
    /// under `display_name` when the owner chose one for it.
    pub fn ble_card_payload(
        &self,
        group_ids: &[String],
        display_name: Option<&str>,
    ) -> VauchiResult<BleCardPayload> {
        let identity = self
            .identity
            .as_ref()
            .ok_or(VauchiError::IdentityNotInitialized)?;
        let card = self.exchange_card(group_ids, display_name)?;
        let fields = card
            .fields()
            .iter()
            .map(|field| (field.label().to_string(), field.value().to_string()))
            .collect();
        Ok(BleCardPayload::with_fields(
            *identity.signing_public_key(),
            display_name.unwrap_or(identity.display_name()).to_string(),
            *identity.exchange_keypair().public_key(),
            fields,
            card.avatar().map(<[u8]>::to_vec),
        ))
    }

    /// The multi-stage (Hover, TapHoverShake) session for an exchange with
    /// `group_ids` picked, under `display_name` when the owner chose one for
    /// it. With the notice core it carries this device's
    /// registry, refused when the registry fails the check its peer runs:
    /// the peer's FAIL frame carries no reason, so the sender checks its
    /// own, as Glance and Link do (vauchi/private#1585).
    pub fn multi_stage_exchange_session(
        &self,
        group_ids: &[String],
        display_name: Option<&str>,
    ) -> VauchiResult<MultiStageSession> {
        let identity = self
            .identity
            .as_ref()
            .ok_or(VauchiError::IdentityNotInitialized)?;
        let card = self.exchange_card(group_ids, display_name)?;
        #[cfg(feature = "notice-core")]
        {
            let (broadcast, device_key) = self.cohort_exchange_bootstrap()?;
            crate::exchange::registry_bootstrap::open(
                broadcast.to_json().as_bytes(),
                identity.signing_public_key(),
            )
            .map_err(|_| crate::exchange::ExchangeError::OwnDeviceRegistryInvalid)?;
            Ok(MultiStageSession::for_identity_with_registry(
                identity,
                &card,
                None,
                &broadcast,
                &device_key,
            ))
        }
        #[cfg(not(feature = "notice-core"))]
        {
            Ok(MultiStageSession::signed_for(identity, &card, None))
        }
    }

    /// The Cable (USB) session for an exchange with `group_ids` picked.
    pub fn usb_exchange_session(
        &self,
        group_ids: &[String],
        role: UsbRole,
    ) -> VauchiResult<ExchangeSession> {
        let card = self.exchange_card(group_ids, None)?;
        Ok(ExchangeSession::usb_session(
            self.owned_identity()?,
            card,
            ManualConfirmationVerifier::new(),
            role,
            self.clock.clone(),
        ))
    }

    /// The QR session for an exchange with `group_ids` picked.
    pub fn qr_exchange_session(&self, group_ids: &[String]) -> VauchiResult<ExchangeSession> {
        let card = self.exchange_card(group_ids, None)?;
        Ok(ExchangeSession::qr_session(
            self.owned_identity()?,
            card,
            ManualConfirmationVerifier::new(),
            self.clock.clone(),
        ))
    }
}
