// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The activation-handshake snapshots in the device-link full sync: they
//! ride along so the joining device inherits handshake progress instead of
//! restarting every contact (ADR-064 Amendment 2026-07-25, review F2).

use crate::storage::{Storage, StorageError};
use crate::sync::device_sync::ContactActivationSyncData;

/// Each contact's handshake progress, to hand a newly linked device.
pub(super) fn activation_snapshot(
    storage: &Storage,
) -> Result<Vec<ContactActivationSyncData>, StorageError> {
    Ok(storage
        .registry_activation()
        .list_activations()?
        .into_iter()
        .map(|(contact_id, tracker)| {
            let (push_nonce, pushed_version) = match tracker.outstanding_push() {
                Some((nonce, version)) => (Some(nonce.to_vec()), Some(version)),
                None => (None, None),
            };
            ContactActivationSyncData {
                contact_id,
                push_nonce,
                pushed_version,
                our_version_acked: tracker.our_version_acked(),
                peer_version_held: tracker.peer_version_held(),
            }
        })
        .collect())
}
