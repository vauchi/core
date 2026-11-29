// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

// INLINE_TEST_REQUIRED: exercise the crate-private sync writer guard, including a real child process.
#[cfg(test)]
#[path = "notice_writer_tests.rs"]
mod tests;
