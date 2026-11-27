// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

pub fn valid_avatar() -> Vec<u8> {
    vauchi_core::avatar::generate_initials_avatar([90, 140, 200], 32)
}

pub fn max_size_avatar() -> Vec<u8> {
    let mut bytes = valid_avatar();
    let padding = 8_192 - bytes.len() - 8;
    bytes.extend_from_slice(b"JUNK");
    bytes.extend_from_slice(&(padding as u32).to_le_bytes());
    bytes.resize(8_192, 0);
    bytes[4..8].copy_from_slice(&8_184_u32.to_le_bytes());
    bytes
}
