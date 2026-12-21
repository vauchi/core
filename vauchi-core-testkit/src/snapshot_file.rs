// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A version 8 or 9 full-backup file opened with its password, and sealed again
//! after a test changed what it holds (vauchi/private#1500): `header ||
//! payload_0 || payload_1`, each payload a length-framed, zero-padded zlib
//! snapshot sealed under its own Argon2id key with the header as associated
//! data.

use std::io::{Read, Write};

use flate2::{Compression, read::ZlibDecoder, write::ZlibEncoder};
use vauchi_core::crypto::{
    HKDF, SymmetricKey, decrypt_with_ad, derive_key_argon2id, encrypt_with_ad,
};

/// Version, file id and the two salts.
pub const HEADER_LENGTH: usize = 1 + 16 + 16 + 16;
const PAYLOAD_LABEL: &[u8] = b"vauchi-backup-v7-payload";

struct Opened {
    slot: usize,
    key: SymmetricKey,
    framed_length: usize,
    json: Vec<u8>,
}

fn payloads(backup: &[u8]) -> (&[u8], [&[u8]; 2]) {
    let (header, payloads) = backup.split_at(HEADER_LENGTH);
    let (first, second) = payloads.split_at(payloads.len() / 2);
    (header, [first, second])
}

fn open(backup: &[u8], password: &str) -> Opened {
    let (header, payloads) = payloads(backup);
    (0..2)
        .find_map(|slot| {
            let salt = &header[1 + 16 + 16 * slot..1 + 32 + 16 * slot];
            let base = derive_key_argon2id(password.as_bytes(), salt).unwrap();
            let prk = HKDF::extract(None, base.as_bytes());
            let bytes = HKDF::expand(&prk, PAYLOAD_LABEL, 32).unwrap();
            let key = SymmetricKey::from_bytes(bytes.try_into().unwrap());
            let framed = decrypt_with_ad(&key, payloads[slot], header).ok()?;
            let length = u32::from_be_bytes(framed[..4].try_into().unwrap()) as usize;
            let mut json = Vec::new();
            ZlibDecoder::new(&framed[4..4 + length])
                .read_to_end(&mut json)
                .unwrap();
            Some(Opened {
                slot,
                key,
                framed_length: framed.len(),
                json,
            })
        })
        .expect("one payload opens under the password")
}

/// The snapshot JSON `password` opens.
pub fn snapshot_json(backup: &[u8], password: &str) -> String {
    String::from_utf8(open(backup, password).json).unwrap()
}

/// `backup` with the snapshot `password` opens changed by `change`, sealed
/// again in its slot, at its size, under the same header and key.
pub fn with_changed_snapshot(
    backup: &[u8],
    password: &str,
    change: impl FnOnce(&mut serde_json::Value),
) -> Vec<u8> {
    let opened = open(backup, password);
    let mut snapshot: serde_json::Value = serde_json::from_slice(&opened.json).unwrap();
    change(&mut snapshot);
    let mut compressor = ZlibEncoder::new(Vec::new(), Compression::best());
    compressor
        .write_all(&serde_json::to_vec(&snapshot).unwrap())
        .unwrap();
    let compressed = compressor.finish().unwrap();
    let mut framed = (compressed.len() as u32).to_be_bytes().to_vec();
    framed.extend(compressed);
    assert!(
        framed.len() <= opened.framed_length,
        "the change fits the bucket"
    );
    framed.resize(opened.framed_length, 0);

    let (header, payloads) = payloads(backup);
    let resealed = encrypt_with_ad(&opened.key, &framed, header).unwrap();
    let mut file = header.to_vec();
    for (slot, payload) in payloads.into_iter().enumerate() {
        if slot == opened.slot {
            file.extend(&resealed);
        } else {
            file.extend(payload);
        }
    }
    file
}
