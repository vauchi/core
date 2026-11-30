// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

use std::ffi::c_char;
use vauchi_contract::VERSION as CONTRACT_VERSION;
use vauchi_core::VERSION as CORE_VERSION;

const fn nul_terminated<const N: usize>(version: &str) -> [u8; N] {
    let mut bytes = [0; N];
    let (text, _) = bytes.split_at_mut(N - 1);
    text.copy_from_slice(version.as_bytes());
    bytes
}

/// Version of the linked vauchi-core crate. The library owns this static string.
#[unsafe(no_mangle)]
pub extern "C" fn vauchi_core_version() -> *const c_char {
    static VERSION: [u8; CORE_VERSION.len() + 1] = nul_terminated(CORE_VERSION);
    VERSION.as_ptr().cast()
}

/// Version of the linked vauchi-contract crate. The library owns this static string.
#[unsafe(no_mangle)]
pub extern "C" fn vauchi_contract_version() -> *const c_char {
    static VERSION: [u8; CONTRACT_VERSION.len() + 1] = nul_terminated(CONTRACT_VERSION);
    VERSION.as_ptr().cast()
}
