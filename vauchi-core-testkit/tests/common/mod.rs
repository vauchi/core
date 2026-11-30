// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

use std::panic::{AssertUnwindSafe, catch_unwind};

fn panic_message(payload: Box<dyn std::any::Any + Send>) -> String {
    match payload.downcast::<String>() {
        Ok(message) => *message,
        Err(payload) => match payload.downcast::<&'static str>() {
            Ok(message) => (*message).to_string(),
            Err(_) => "a panic with no message".to_string(),
        },
    }
}

/// `check` must panic with a message holding `expected`: a refusal for
/// another reason (an `.expect`, a missing fixture) fails the test.
pub fn assert_refuses_with(check: impl FnOnce(), expected: &str) {
    match catch_unwind(AssertUnwindSafe(check)) {
        Ok(()) => panic!("the assertion accepted a state that lacks: {expected}"),
        Err(payload) => {
            let message = panic_message(payload);
            assert!(
                message.contains(expected),
                "refused for the wrong reason\n  wanted a message with: {expected}\n  got: {message}"
            );
        }
    }
}
