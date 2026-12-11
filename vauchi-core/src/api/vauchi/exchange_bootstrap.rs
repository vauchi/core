// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::{ProfileEngine, VauchiError, VauchiResult};
use crate::crypto::SigningKeyPair;
use crate::identity::RegistryBroadcast;

impl ProfileEngine {
    /// The signed device registry an exchange carries, and the device key
    /// that proves it over the exchange, so the peer can address this
    /// device's cohort with card updates (vauchi/private#1572). Enrols this
    /// device in its cohort first, as Hover does; a device that has not
    /// finished its first sync cannot exchange.
    pub fn cohort_exchange_bootstrap(&self) -> VauchiResult<(RegistryBroadcast, SigningKeyPair)> {
        let identity = self.identity().ok_or(VauchiError::IdentityNotInitialized)?;
        self.storage.with_transaction(|| {
            let registry = self.enroll_own_notice_cohort(identity)?;
            let own_device = registry.find_device(identity.device_id());
            if own_device.is_some_and(|device| device.pending) {
                return Err(VauchiError::InvalidState(
                    "this device must complete its first sync before exchanging contacts".into(),
                ));
            }
            let device_key = self
                .storage
                .device()
                .load_or_create_device_signing_key(identity)?;
            let now = self.clock.unix_seconds();
            let signer = *identity.device_id();
            let broadcast = RegistryBroadcast::signed_by_device(
                &registry,
                identity.signing_keypair(),
                signer,
                &device_key,
                now,
            );
            Ok((broadcast, device_key))
        })
    }
}
