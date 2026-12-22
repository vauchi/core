// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

use std::collections::VecDeque;

use zeroize::Zeroizing;

use super::{GenesisRecordError, genesis_operation_id, seal_genesis_record};
use crate::notice::saved::{self, Kind};
use crate::notice::seal::NOTICE_BYTES;

const TRANSMISSIONS: u8 = 1;
const RETENTION_SECONDS: u64 = 21 * 86_400;

#[derive(serde::Serialize, serde::Deserialize)]
struct Operation {
    id: [u8; 7],
    body: Zeroizing<Vec<u8>>,
    next_transmission: Vec<u8>,
    written: Vec<u16>,
    created_at: u64,
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct GenesisOutbox {
    operations: VecDeque<Operation>,
    bootstrap_device: [u8; 32],
}

impl GenesisOutbox {
    pub fn enqueue(&mut self, body: Vec<u8>) -> Result<[u8; 7], GenesisRecordError> {
        self.enqueue_at(body, 0)
    }

    pub fn enqueue_at(&mut self, body: Vec<u8>, now: u64) -> Result<[u8; 7], GenesisRecordError> {
        let count = super::record::record_count(body.len())?;
        let id = genesis_operation_id();
        self.operations.push_back(Operation {
            id,
            body: Zeroizing::new(body),
            next_transmission: vec![0; usize::from(count)],
            written: Vec::new(),
            created_at: now,
        });
        Ok(id)
    }

    pub fn write(
        &mut self,
        routing_key: &[u8; 32],
        slots: usize,
        now: u64,
    ) -> Result<Vec<[u8; NOTICE_BYTES]>, GenesisRecordError> {
        self.expire(now);
        let mut candidates = Vec::new();
        for (operation_index, operation) in self.operations.iter().enumerate() {
            for (index, transmission) in operation.next_transmission.iter().copied().enumerate() {
                if transmission < TRANSMISSIONS {
                    candidates.push((
                        transmission,
                        operation.created_at,
                        operation_index,
                        index as u16,
                    ));
                }
            }
        }
        candidates.sort();
        let mut records = Vec::with_capacity(slots.min(candidates.len()));
        for (_, _, operation_index, index) in candidates.into_iter().take(slots) {
            let operation = &mut self.operations[operation_index];
            records.push(seal_genesis_record(
                routing_key,
                &operation.id,
                &operation.body,
                u8::try_from(index).map_err(|_| GenesisRecordError::InvalidRecord)?,
                crate::notice::direction::week(now),
            )?);
            if !operation.written.contains(&index) {
                operation.written.push(index);
            }
        }
        Ok(records)
    }

    pub fn acknowledge(&mut self, now: u64) {
        for operation in &mut self.operations {
            for index in operation.written.drain(..) {
                let next = &mut operation.next_transmission[usize::from(index)];
                *next = next.saturating_add(1);
            }
        }
        let before = self.operations.len();
        self.operations.retain(|operation| {
            operation
                .next_transmission
                .iter()
                .any(|next| *next < TRANSMISSIONS)
        });
        if self.operations.len() != before {
            self.expire(now);
        }
    }

    pub fn initial_transmission_pending(&self) -> bool {
        self.operations
            .iter()
            .any(|operation| operation.next_transmission.contains(&0))
    }

    pub fn bootstrap_device(&self) -> &[u8; 32] {
        &self.bootstrap_device
    }

    pub fn note_bootstrap_device(&mut self, device: [u8; 32]) {
        self.bootstrap_device = device;
    }

    pub fn is_empty(&self) -> bool {
        self.operations.is_empty()
    }

    pub fn has_pending_operation(&self, id: [u8; 7]) -> bool {
        self.operations.iter().any(|operation| operation.id == id)
    }

    pub fn save(&self) -> Result<Zeroizing<Vec<u8>>, saved::SavedError> {
        saved::save(Kind::GenesisOutbox, self)
    }

    pub fn load(bytes: &[u8], now: u64) -> Result<Self, saved::SavedError> {
        let mut outbox: Self = saved::load(Kind::GenesisOutbox, bytes)?;
        outbox.expire(now);
        Ok(outbox)
    }

    fn expire(&mut self, now: u64) {
        self.operations.retain_mut(|operation| {
            if operation.created_at > now {
                operation.created_at = now;
            }
            now - operation.created_at < RETENTION_SECONDS
        });
    }
}
