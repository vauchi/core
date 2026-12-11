// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The device registry a BLE exchange carries and the save that keeps it
//! (vauchi/private#1572), per build: with the notice core every BLE
//! exchange carries one; without it Glance does not start.

use super::{AppEngine, AppScreen};
use vauchi_core::Contact;
use vauchi_core::crypto::{DoubleRatchetState, SigningKeyPair};
use vauchi_core::exchange::{BleExchangeResult, ExchangeError};
use vauchi_core::identity::RegistryBroadcast;

/// The signed device registry a BLE exchange carries and the device key
/// that proves it over the handshake.
pub(super) type BleBootstrap = (RegistryBroadcast, SigningKeyPair);

impl AppEngine {
    /// The device registry a BLE exchange carries, so the peer can send this
    /// device card updates (vauchi/private#1572). An exchange refusal keeps
    /// its type, so the failure screen can put it in words (#1585).
    #[cfg(feature = "notice-core")]
    pub(super) fn ble_exchange_bootstrap(
        &self,
        _glance: bool,
    ) -> Result<Option<BleBootstrap>, ExchangeError> {
        self.vauchi
            .cohort_exchange_bootstrap()
            .map(Some)
            .map_err(|error| match error {
                vauchi_core::VauchiError::Exchange(error) => error,
                other => ExchangeError::InvalidState(other.to_string()),
            })
    }

    /// A build without the notice core makes no device registry, so a Glance
    /// contact could never receive its card updates: Glance does not start.
    /// The radio-only modes keep the registry-less save, as Hover does here.
    #[cfg(not(feature = "notice-core"))]
    pub(super) fn ble_exchange_bootstrap(
        &self,
        glance: bool,
    ) -> Result<Option<BleBootstrap>, ExchangeError> {
        if glance {
            return Err(ExchangeError::DeviceRegistryUnavailable);
        }
        Ok(None)
    }

    pub(super) fn on_glance_screen(&self) -> bool {
        matches!(
            self.screen,
            AppScreen::BleExchange {
                mode: vauchi_core::exchange::mode::ExchangeMode::Glance
            }
        )
    }

    /// Saves the contact with the registry the peer proved over the
    /// handshake, so card updates can reach its devices. The session, which
    /// carries ours, has already refused a peer that sent none
    /// (`ble_envelope::open_peer`, vauchi/private#1572). `true`: BLE has no
    /// step before the peer saved, as it had none before.
    #[cfg(feature = "notice-core")]
    pub(super) fn save_ble_contact(
        &self,
        contact: &Contact,
        ratchet: &DoubleRatchetState,
        is_initiator: bool,
        result: &BleExchangeResult,
    ) -> Result<(), String> {
        let registry = result
            .remote_registry
            .as_ref()
            .ok_or_else(|| ExchangeError::DeviceRegistryMissing.to_string())?;
        self.vauchi
            .save_exchanged_cohort_contact(contact, ratchet, is_initiator, registry, true)
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    #[cfg(not(feature = "notice-core"))]
    pub(super) fn save_ble_contact(
        &self,
        contact: &Contact,
        ratchet: &DoubleRatchetState,
        is_initiator: bool,
        _result: &BleExchangeResult,
    ) -> Result<(), String> {
        self.vauchi
            .save_exchanged_contact(contact, ratchet, is_initiator)
            .map_err(|error| error.to_string())
    }
}
