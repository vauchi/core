// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::*;

impl NoticeStore<'_> {
    pub(crate) fn save_runtime_many(
        &self,
        observed: &NoticeRuntimeSnapshot,
        state: &[u8],
        writes: &[NoticeWrite<'_>],
    ) -> Result<(), StorageError> {
        self.prepare_runtime(&observed.own_device_id, |current| {
            if !current.same_observation(observed) {
                return Err(StorageError::NoticeMoved);
            }
            Ok(NoticeRuntimeDraft {
                state: Zeroizing::new(state.to_vec()),
                writes: writes.iter().map(NoticeWrite::draft_for_test).collect(),
                own_writes: Vec::new(),
                value: (),
            })
        })
    }
}
