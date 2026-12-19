// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The resync request (vauchi/private#691, maintainer 2026-10-26).
//!
//! The relay keeps an envelope 120 days. A client away longer has lost
//! what its contacts sent meanwhile, and a contact's card only converges
//! on that contact's next edit — so a catch-up that began behind the
//! retention horizon ends by asking every exchanged contact to
//! repropagate its visible card now. The request is signed in the ordered
//! contact-stream envelope; the receiver honors it at most once per contact per day,
//! and a blocked contact's request never reaches this layer.

use crate::network::mailbox_token::current_day_epoch;

use super::super::error::VauchiResult;
use super::ProfileEngine;

impl ProfileEngine {
    /// Asks every exchanged contact this device can reach to repropagate
    /// its visible card. Returns how many contacts were newly asked; blocked
    /// contacts and directions already holding a request are skipped.
    #[cfg(all(feature = "notice-core", feature = "network-http"))]
    pub fn request_card_resync(&self) -> VauchiResult<usize> {
        super::cohort_runtime::request_resync(self, self.clock.unix_seconds())
    }

    #[cfg(not(all(feature = "notice-core", feature = "network-http")))]
    pub fn request_card_resync(&self) -> VauchiResult<usize> {
        Ok(0)
    }

    /// Honors `contact_id`'s resync request: queues our visible card for
    /// it, at most once a day. Returns whether it was honored.
    pub fn honor_resync_request(&self, contact_id: &str) -> VauchiResult<bool> {
        let today = current_day_epoch(self.clock.unix_seconds());
        if self.storage.sync().load_resync_honored_day(contact_id)? == Some(today) {
            return Ok(false);
        }
        self.repropagate_or_defer(contact_id)?;
        self.storage
            .sync()
            .save_resync_honored_day(contact_id, today)?;
        Ok(true)
    }
}
