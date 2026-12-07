// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use super::super::ProfileEngine;
use super::{
    context::Context,
    receive::{self, ReadResult},
    state::{Checkpoint, PairId, unavailable},
};
use crate::api::{AuthMode, VauchiResult};
use crate::storage::NoticeRuntimeDraft;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CohortInboxItem {
    format: u8,
    pair: PairId,
    body: Zeroizing<Vec<u8>>,
    received_at: u64,
}

impl CohortInboxItem {
    pub(super) fn new(pair: PairId, body: Zeroizing<Vec<u8>>, received_at: u64) -> Self {
        Self {
            format: 2,
            pair,
            body,
            received_at,
        }
    }

    pub(super) fn encode(&self) -> VauchiResult<Zeroizing<Vec<u8>>> {
        if self.body.len() > 3_984 {
            return Err(unavailable());
        }
        let encoded = Zeroizing::new(serde_json::to_vec(self).map_err(|_| unavailable())?);
        if encoded.len() > 32_768 {
            return Err(unavailable());
        }
        Ok(encoded)
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() > 32_768 {
            return None;
        }
        let item: Self = serde_json::from_slice(bytes).ok()?;
        (item.format == 2 && item.body.len() <= 3_984).then_some(item)
    }
}

impl ProfileEngine {
    pub(in crate::api::vauchi) fn merge_cohort_inbox(&self) -> VauchiResult<usize> {
        if self.auth_mode() != AuthMode::Normal || self.is_mask() || !self.storage.has_receive_key()
        {
            return Ok(0);
        }
        let Some(_writer) = self.storage.try_notice_writer()? else {
            return Err(crate::storage::StorageError::InvalidData(
                "cohort receiver is busy".into(),
            )
            .into());
        };
        let items = self.storage.receive_inbox().items()?;
        if items.readable.is_empty() && items.unreadable.is_empty() {
            return Ok(0);
        }
        let identity = self.identity.as_ref().ok_or_else(unavailable)?;
        let now = self.clock.unix_seconds();
        let result = self.storage.notices().prepare_runtime(
            identity.device_id(),
            |observed| -> VauchiResult<_> {
                let mut state = Checkpoint::decode(observed.state())?;
                let context = Context::read(self)?.ok_or_else(unavailable)?;
                let items = self.storage.receive_inbox().items()?;
                let mut result = ReadResult::default();
                for item in items.readable {
                    if let Some(item_body) = CohortInboxItem::decode(&item.update)
                        && let Some(card) =
                            receive::verify(&context, &item_body.pair, &item_body.body)
                    {
                        receive::install(
                            self,
                            &mut state,
                            &item_body.pair,
                            card,
                            now,
                            &mut result,
                        )?;
                    }
                    self.storage.receive_inbox().remove(item.id)?;
                }
                for id in items.unreadable {
                    self.storage.receive_inbox().remove(id)?;
                }
                Ok(NoticeRuntimeDraft {
                    state: state.encode()?,
                    writes: Vec::new(),
                    own_writes: Vec::new(),
                    value: result,
                })
            },
        )?;
        self.finish_read(
            result.events,
            result.incoming,
            result.handshake_contacts,
            result.sync_events,
            result.wipe_requested,
            result.deferred_covers,
        );
        Ok(result.received)
    }
}
