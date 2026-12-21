// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

use zeroize::Zeroizing;

use super::{GENESIS_CHUNK_BYTES, GenesisRecordError, MAX_GENESIS_BODY_BYTES, MAX_GENESIS_RECORDS};
use crate::crypto::HKDF;
use crate::notice::keys::Keyed;
use crate::notice::seal::{
    NOTICE_BYTES, PLAINTEXT_BYTES, open as open_notice, seal as seal_notice,
};

const HEADER_BYTES: usize = 11;
const OPERATION_BYTES: usize = 7;

pub(super) struct Chunk {
    pub operation: [u8; OPERATION_BYTES],
    pub index: u8,
    pub count: u8,
    pub length: u16,
    pub bytes: Zeroizing<Vec<u8>>,
}

pub(super) fn seal(
    routing_key: &[u8; 32],
    operation: &[u8; OPERATION_BYTES],
    body: &[u8],
    index: u8,
    week: u32,
) -> Result<[u8; NOTICE_BYTES], GenesisRecordError> {
    let count = record_count(body.len())?;
    if index >= count {
        return Err(GenesisRecordError::InvalidRecord);
    }
    let length = u16::try_from(body.len()).map_err(|_| GenesisRecordError::BodySize)?;
    let start = usize::from(index) * GENESIS_CHUNK_BYTES;
    let end = (start + GENESIS_CHUNK_BYTES).min(body.len());
    let mut plaintext = [0u8; PLAINTEXT_BYTES];
    plaintext[..OPERATION_BYTES].copy_from_slice(operation);
    plaintext[7] = index;
    plaintext[8] = count;
    plaintext[9..HEADER_BYTES].copy_from_slice(&length.to_be_bytes());
    plaintext[HEADER_BYTES..HEADER_BYTES + end - start].copy_from_slice(&body[start..end]);
    Ok(seal_notice(
        &keyed(routing_key, operation, index, week),
        &plaintext,
    ))
}

pub(super) fn open(routing_key: &[u8; 32], week: u32, record: &[u8]) -> Option<Chunk> {
    if record.len() != NOTICE_BYTES {
        return None;
    }
    let record: &[u8; NOTICE_BYTES] = record.try_into().ok()?;
    let at = keyed_from_tag(routing_key, &record[..16]);
    let plaintext = open_notice(&at, record)?;
    let index = plaintext[7];
    let count = plaintext[8];
    let length = u16::from_be_bytes(plaintext[9..HEADER_BYTES].try_into().ok()?);
    let operation: [u8; OPERATION_BYTES] = plaintext[..OPERATION_BYTES].try_into().ok()?;
    let expected = record_count(usize::from(length)).ok()?;
    if count != expected
        || index >= count
        || keyed(routing_key, &operation, index, week).tag != at.tag
    {
        return None;
    }
    let used = usize::from(length)
        .saturating_sub(usize::from(index) * GENESIS_CHUNK_BYTES)
        .min(GENESIS_CHUNK_BYTES);
    let bytes = &plaintext[HEADER_BYTES..];
    if !bytes.iter().skip(used).all(|byte| *byte == 0) {
        return None;
    }
    Some(Chunk {
        operation,
        index,
        count,
        length,
        bytes: Zeroizing::new(bytes.to_vec()),
    })
}

pub(super) fn has_marker(routing_key: &[u8; 32], week: u32, record: &[u8]) -> bool {
    record.len() == NOTICE_BYTES && record[..2] == routing_marker(routing_key, week)
}

pub(super) fn record_count(length: usize) -> Result<u8, GenesisRecordError> {
    if length == 0 || length > MAX_GENESIS_BODY_BYTES {
        return Err(GenesisRecordError::BodySize);
    }
    u8::try_from(length.div_ceil(GENESIS_CHUNK_BYTES))
        .ok()
        .filter(|count| *count <= MAX_GENESIS_RECORDS)
        .ok_or(GenesisRecordError::BodySize)
}

fn keyed(routing_key: &[u8; 32], operation: &[u8; OPERATION_BYTES], index: u8, week: u32) -> Keyed {
    let mut tag_info = b"Vauchi_Cohort_Genesis_Record_v1|id".to_vec();
    tag_info.push(index);
    let operation_tag = *HKDF::derive_array::<14>(None, operation, &tag_info);
    let mut full_tag = [0u8; 16];
    full_tag[..2].copy_from_slice(&routing_marker(routing_key, week));
    full_tag[2..].copy_from_slice(&operation_tag);
    keyed_from_tag(routing_key, &full_tag)
}

fn keyed_from_tag(routing_key: &[u8; 32], tag: &[u8]) -> Keyed {
    let mut info = b"Vauchi_Cohort_Genesis_Record_v1|tag".to_vec();
    info.extend_from_slice(tag);
    Keyed {
        tag: tag.try_into().unwrap_or([0; 16]),
        key: Zeroizing::new(*HKDF::derive_array::<32>(None, routing_key, &info)),
    }
}

fn routing_marker(routing_key: &[u8; 32], week: u32) -> [u8; 2] {
    let mut info = b"Vauchi_Cohort_Genesis_Record_v1|marker".to_vec();
    info.extend_from_slice(&week.to_be_bytes());
    *HKDF::derive_array::<2>(None, routing_key, &info)
}
