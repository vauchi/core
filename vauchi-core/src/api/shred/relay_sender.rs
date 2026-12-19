// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

use crate::network::{PurgeRequest, RelayClient, Transport};

impl<T: Transport> crate::api::PurgeSender for RelayClient<T> {
    fn send_purge(
        &mut self,
        purge: &crate::api::PreSignedPurgeRequest,
        now: u64,
    ) -> Result<bool, crate::api::ShredError> {
        let request = PurgeRequest {
            public_key: crate::identifiers::IdentityKey::from(purge.public_key),
            signature: purge.signature.clone(),
            purge_token: purge.purge_token,
            timestamp: purge.timestamp,
        };

        match self.send_purge_request(&request, now) {
            Ok(_) => Ok(true),
            Err(e) => Err(crate::api::ShredError::FileError(format!(
                "Relay purge failed: {}",
                e
            ))),
        }
    }
}
