// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The words Hover's failure screen shows when this phone cannot start a
//! cohort exchange: the owner's sentence where there is one, otherwise the
//! exchange's generic one, never the error's name (vauchi/private#1585).

use crate::i18n::{Locale, get_string};
use vauchi_core::VauchiError;
use vauchi_core::exchange::ExchangeError;

pub(crate) fn hover_refusal_text(error: &VauchiError, locale: Locale) -> String {
    let error = match error {
        VauchiError::Exchange(error) => error.clone(),
        other => ExchangeError::InvalidState(other.to_string()),
    };
    match error {
        ExchangeError::OwnDeviceRegistryInvalid => {
            get_string(locale, "exchange.link.devices_not_set_up")
        }
        ExchangeError::OwnDeviceNotSynced => get_string(locale, "exchange.link.device_not_set_up"),
        other => other.user_message().to_owned(),
    }
}
