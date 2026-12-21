// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Authenticated genesis operations carried in ordinary cohort notice slots.
//! A fresh operation ID separates restores and every transmission has a fresh
//! record ID, so bootstrap never reuses an earlier direction's addresses.

use zeroize::Zeroizing;

use super::seal::NOTICE_BYTES;
use crate::crypto::{HKDF, random_bytes};

mod outbox;
mod pending;
mod record;

pub use outbox::GenesisOutbox;
pub use pending::GenesisPending;

pub const GENESIS_CHUNK_BYTES: usize = 53;
pub const MAX_GENESIS_RECORDS: u8 = 79;
pub const MAX_GENESIS_BODY_BYTES: usize = 4_174;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GenesisRecordError {
    BodySize,
    InvalidRecord,
}

pub struct CompletedGenesis {
    pub operation: [u8; 7],
    pub body: Zeroizing<Vec<u8>>,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct GenesisAssembly {
    operation: [u8; 7],
    shape: Option<(u8, u16)>,
    chunks: Vec<Option<Zeroizing<Vec<u8>>>>,
}

impl GenesisAssembly {
    pub fn new(operation: [u8; 7]) -> Self {
        Self {
            operation,
            shape: None,
            chunks: Vec::new(),
        }
    }

    pub fn operation(&self) -> [u8; 7] {
        self.operation
    }

    pub fn add(
        &mut self,
        routing_key: &[u8; 32],
        record: &[u8],
    ) -> Result<Option<CompletedGenesis>, GenesisRecordError> {
        self.add_at(routing_key, 0, record)
    }

    pub fn add_at(
        &mut self,
        routing_key: &[u8; 32],
        week: u32,
        record: &[u8],
    ) -> Result<Option<CompletedGenesis>, GenesisRecordError> {
        let Some(chunk) = record::open(routing_key, week, record) else {
            return Ok(None);
        };
        if chunk.operation != self.operation {
            return Ok(None);
        }
        if let Some(shape) = self.shape
            && shape != (chunk.count, chunk.length)
        {
            return Ok(None);
        }
        if self.shape.is_none() {
            self.shape = Some((chunk.count, chunk.length));
            self.chunks = (0..chunk.count).map(|_| None).collect();
        }
        let Some(slot) = self.chunks.get_mut(usize::from(chunk.index)) else {
            return Ok(None);
        };
        if slot.is_none() {
            *slot = Some(chunk.bytes);
        }
        if !self.chunks.iter().all(Option::is_some) {
            return Ok(None);
        }
        let mut body = Zeroizing::new(Vec::with_capacity(chunk.length as usize));
        for chunk in &self.chunks {
            let Some(chunk) = chunk else {
                return Ok(None);
            };
            body.extend_from_slice(chunk);
        }
        body.truncate(chunk.length as usize);
        Ok(Some(CompletedGenesis {
            operation: self.operation,
            body,
        }))
    }
}

pub fn seal_genesis_records(
    routing_key: &[u8; 32],
    operation: &[u8; 7],
    body: &[u8],
) -> Result<Vec<[u8; NOTICE_BYTES]>, GenesisRecordError> {
    if body.is_empty() || body.len() > MAX_GENESIS_BODY_BYTES {
        return Err(GenesisRecordError::BodySize);
    }
    let count = body.len().div_ceil(GENESIS_CHUNK_BYTES);
    (0..count)
        .map(|index| {
            let index = u8::try_from(index).map_err(|_| GenesisRecordError::BodySize)?;
            record::seal(routing_key, operation, body, index, 0)
        })
        .collect()
}

pub(crate) fn seal_genesis_record(
    routing_key: &[u8; 32],
    operation: &[u8; 7],
    body: &[u8],
    index: u8,
    week: u32,
) -> Result<[u8; NOTICE_BYTES], GenesisRecordError> {
    record::seal(routing_key, operation, body, index, week)
}

pub fn genesis_routing_key(
    shared_key: &[u8; 32],
    sender_identity: &[u8; 32],
    recipient_identity: &[u8; 32],
) -> [u8; 32] {
    let mut info = b"Vauchi_Cohort_Genesis_Record_v1|routing".to_vec();
    info.extend_from_slice(sender_identity);
    info.extend_from_slice(recipient_identity);
    *HKDF::derive_array::<32>(None, shared_key, &info)
}

pub(crate) fn genesis_operation_id() -> [u8; 7] {
    random_bytes()
}
