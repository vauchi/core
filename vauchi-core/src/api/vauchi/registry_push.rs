// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Registry push and acknowledgement production over the ordered contact stream.

use super::ProfileEngine;
use crate::api::error::VauchiResult;
use crate::api::sync::RegistryReplyNeeded;

impl ProfileEngine {
    /// Queue the current registry for every contact that has not acknowledged it.
    /// Returns how many contacts newly entered the pushed state.
    #[cfg(all(feature = "notice-core", feature = "network-http"))]
    pub fn queue_registry_pushes(&self) -> VauchiResult<usize> {
        super::cohort_runtime::queue_registry_pushes(self)
    }

    #[cfg(not(all(feature = "notice-core", feature = "network-http")))]
    pub fn queue_registry_pushes(&self) -> VauchiResult<usize> {
        Ok(0)
    }

    /// Queue the no-echo acknowledgement for a received registry push.
    #[cfg(all(feature = "notice-core", feature = "network-http"))]
    pub fn queue_registry_ack(&self, reply: &RegistryReplyNeeded) -> VauchiResult<()> {
        super::cohort_runtime::queue_registry_ack(self, reply)
    }

    #[cfg(not(all(feature = "notice-core", feature = "network-http")))]
    pub fn queue_registry_ack(&self, _reply: &RegistryReplyNeeded) -> VauchiResult<()> {
        Ok(())
    }
}
