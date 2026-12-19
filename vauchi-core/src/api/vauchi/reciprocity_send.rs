// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Reciprocity confirmation over the ordered contact cohort stream.
//!
//! Pending contacts rebuild one signed confirmation per active peer device.
//! A peer whose confirmation reaches us while it still waits for ours gets an
//! answer, marked so it is never answered in turn (private#663).

use super::super::error::VauchiResult;
use super::ProfileEngine;

impl ProfileEngine {
    /// Queue a reciprocity confirmation for every still-`Pending` confirmable
    /// contact. Returns the number of contacts newly queued. An unacknowledged
    /// confirmation is not duplicated on later cycles.
    #[cfg(all(feature = "notice-core", feature = "network-http"))]
    pub fn queue_reciprocity_confirmations(&self) -> VauchiResult<usize> {
        super::cohort_runtime::queue_reciprocity(self, None, true, self.clock.unix_seconds())
    }

    #[cfg(not(all(feature = "notice-core", feature = "network-http")))]
    pub fn queue_reciprocity_confirmations(&self) -> VauchiResult<usize> {
        Ok(0)
    }

    /// Queue our confirmation, as an answer, for a peer still waiting for it
    /// (private#663). Returns whether it was newly queued.
    #[cfg(all(feature = "notice-core", feature = "network-http"))]
    pub fn queue_reciprocity_answer(&self, contact_id: &str) -> VauchiResult<usize> {
        super::cohort_runtime::queue_reciprocity(
            self,
            Some(contact_id),
            false,
            self.clock.unix_seconds(),
        )
    }

    #[cfg(not(all(feature = "notice-core", feature = "network-http")))]
    pub fn queue_reciprocity_answer(&self, _contact_id: &str) -> VauchiResult<usize> {
        Ok(0)
    }
}
