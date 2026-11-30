// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

use std::ffi::{CStr, c_char};

fn assert_static_version(get_version: extern "C" fn() -> *const c_char, expected: &str) {
    let ptr = get_version();
    assert!(!ptr.is_null());
    assert_eq!(ptr, get_version());
    // SAFETY: The ABI promises a static, NUL-terminated string.
    let version = unsafe { CStr::from_ptr(ptr) };
    assert_eq!(version.to_bytes(), expected.as_bytes());
}

// @internal
#[test]
fn test_cabi_version_reports_linked_core() {
    assert_static_version(crate::vauchi_core_version, vauchi_core::VERSION);
}

// @internal
#[test]
fn test_cabi_version_reports_linked_contract() {
    assert_static_version(
        crate::vauchi_contract_version,
        vauchi_core::platform::VERSION,
    );
}
