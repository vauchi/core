// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Network Error Types
//!
//! Error types for network and transport operations.

use thiserror::Error;

/// Network and transport error types.
#[derive(Error, Debug, Clone)]
#[non_exhaustive]
pub enum NetworkError {
    #[error("Connection failed: {0}")]
    ConnectionFailed(String),

    #[error("Connection closed")]
    ConnectionClosed,

    #[error("Connection timeout")]
    Timeout,

    #[error("Message send failed: {0}")]
    SendFailed(String),

    #[error("Message receive failed: {0}")]
    ReceiveFailed(String),

    #[error("Invalid message format: {0}")]
    InvalidMessage(String),

    #[error("Authentication failed: {0}")]
    AuthenticationFailed(String),

    #[error("Relay rejected message: {0}")]
    RelayRejected(String),

    #[error("No acknowledgment received")]
    NoAcknowledgment,

    #[error("Duplicate message: {0}")]
    DuplicateMessage(String),

    #[error("Encryption error: {0}")]
    Encryption(String),

    #[error("Serialization error: {0}")]
    Serialization(String),

    #[error("Transport not connected")]
    NotConnected,

    #[error("Max retries exceeded")]
    MaxRetriesExceeded,

    #[error("Rate limited (retry after {retry_after_secs}s)")]
    RateLimited {
        /// Seconds to wait before retrying. Defaults to 10 if server doesn't specify.
        retry_after_secs: u64,
    },

    #[error("Upgrade required: minimum version {min_version}")]
    UpgradeRequired {
        /// The minimum app compat version the relay requires.
        min_version: u16,
    },

    /// The relay's certificate failed verification: its chain, its name,
    /// its dates or its pin. The handshake stopped before any request byte
    /// was written. The exact cause is logged where it is detected and
    /// kept out of this text, which a shell may show.
    #[error("Relay not verified")]
    RelayNotVerified,
}
