// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The words a Bluetooth exchange failure shows for a reason the person can
//! act on or should know (vauchi/private#1572).

use crate::i18n::{Locale, get_string};
use vauchi_core::exchange::ExchangeError;

/// The failure screen's detail for `error` in `locale`; `None` for an error
/// with no words of its own.
pub(crate) fn ble_failure_text(error: &ExchangeError, locale: Locale) -> Option<String> {
    let key = match error {
        ExchangeError::BleCardTooLarge { .. } => "exchange.ble.card_too_large",
        ExchangeError::DeviceRegistryUnavailable => "exchange.ble.glance_unavailable",
        ExchangeError::BleDeviceRegistryInvalid => "exchange.ble.peer_unverified",
        ExchangeError::OwnDeviceRegistryInvalid => "exchange.ble.devices_not_set_up",
        ExchangeError::OwnDeviceNotSynced => "exchange.link.device_not_set_up",
        ExchangeError::DeviceRegistryMissing => return Some(error.user_message().to_owned()),
        _ => return None,
    };
    Some(get_string(locale, key))
}
