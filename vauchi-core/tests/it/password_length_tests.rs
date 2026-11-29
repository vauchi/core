// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The password minimum is 8 characters, not 8 bytes: seven characters
//! outside ASCII are still seven (vauchi/private#949, SC-22).

use vauchi_core::identity::password::validate_password;

// @internal
#[test]
fn password_length_counts_characters() {
    let seven_ascii = "Ae3!xY7";
    let seven_in_nine_bytes = "Äé3!xY7";
    let eight_in_ten_bytes = "Äé3!xY7q";

    assert_eq!(
        (
            seven_in_nine_bytes.len(),
            validate_password(seven_ascii).is_ok(),
            validate_password(seven_in_nine_bytes).is_ok(),
            validate_password(eight_in_ten_bytes).is_ok(),
        ),
        (9, false, false, true)
    );
}
