// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Ordering metadata remains an unknown item to the released tolerant reader.

use super::{DeviceSyncError, MAX_SYNC_ITEMS_PER_BATCH, SyncItem};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const SENTINEL: &str = "_VauchiDeviceSyncOrder";
pub(crate) const MAX_DEVICE_SYNC_BYTES: usize = 48 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct OrderMetadata {
    version: u32,
    sender: [u8; 32],
    recipient: [u8; 32],
    sequences: Vec<Option<u64>>,
}

fn invalid() -> DeviceSyncError {
    DeviceSyncError::Deserialization("invalid authenticated device ordering metadata".into())
}

pub(crate) fn validate_sequences(sequences: &[Option<u64>]) -> Result<(), DeviceSyncError> {
    let mut previous = 0;
    for sequence in sequences.iter().flatten() {
        if *sequence <= previous {
            return Err(invalid());
        }
        previous = *sequence;
    }
    Ok(())
}

fn encode(
    items: &[Value],
    sequences: &[Option<u64>],
    sender: &[u8; 32],
    recipient: &[u8; 32],
) -> Result<Vec<u8>, DeviceSyncError> {
    let metadata = OrderMetadata {
        version: 1,
        sender: *sender,
        recipient: *recipient,
        sequences: sequences.to_vec(),
    };
    let mut values = Vec::with_capacity(items.len().checked_add(1).ok_or_else(invalid)?);
    values.push(json!({SENTINEL: metadata}));
    values.extend_from_slice(items);
    serde_json::to_vec(&values).map_err(|error| DeviceSyncError::Serialization(error.to_string()))
}

pub(crate) fn batches(
    items: &[SyncItem],
    sequences: &[Option<u64>],
    sender: &[u8; 32],
    recipient: &[u8; 32],
) -> Result<Vec<Vec<u8>>, DeviceSyncError> {
    if items.len() != sequences.len() {
        return Err(invalid());
    }
    validate_sequences(sequences)?;
    let mut output = Vec::new();
    let mut batch = Vec::new();
    let mut orders = Vec::new();
    for (item, sequence) in items.iter().zip(sequences) {
        let value = serde_json::to_value(item)
            .map_err(|error| DeviceSyncError::Serialization(error.to_string()))?;
        batch.push(value);
        orders.push(*sequence);
        let candidate = encode(&batch, &orders, sender, recipient)?;
        if batch.len() > 1
            && (candidate.len() > MAX_DEVICE_SYNC_BYTES || batch.len() >= MAX_SYNC_ITEMS_PER_BATCH)
        {
            let item = batch.pop().ok_or_else(invalid)?;
            let sequence = orders.pop().ok_or_else(invalid)?;
            output.push(encode(&batch, &orders, sender, recipient)?);
            batch.clear();
            orders.clear();
            batch.push(item);
            orders.push(sequence);
        }
    }
    if !batch.is_empty() {
        output.push(encode(&batch, &orders, sender, recipient)?);
    }
    Ok(output)
}
