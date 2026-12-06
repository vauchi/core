// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The wall time a test's client gives one request to an in-process relay.

use vauchi_core::Vauchi;
use vauchi_core::api::{VauchiBuilder, VauchiConfig};

/// The wall time one request between a test's client and an in-process
/// relay may take, in a test whose subject is not a timeout. Such a test
/// asserts nothing about wall time, yet the production default (10 s) and
/// shorter test limits failed tests whenever a loaded runner stalled every
/// test at once, for 17 s and 33 s on the coverage runner
/// (vauchi/private#1527). Ten minutes is past nextest's slow-timeout
/// termination (3 x 60 s), so a request that truly hangs is ended by
/// nextest, which names the test.
pub const TEST_REQUEST_LIMIT_MS: u64 = 600_000;

/// A client configuration for a test against an in-process relay.
pub trait TestRequestLimit {
    /// The configuration with [`TEST_REQUEST_LIMIT_MS`] as its request limit.
    fn with_test_request_limit(self) -> Self;
}

impl TestRequestLimit for VauchiConfig {
    fn with_test_request_limit(mut self) -> Self {
        self.relay.connect_timeout_ms = TEST_REQUEST_LIMIT_MS;
        self
    }
}

/// `name`'s engine in a fresh directory, sending straight to the relay at
/// `relay_url` without an OHTTP gateway, under [`TEST_REQUEST_LIMIT_MS`].
pub fn direct_engine(relay_url: impl Into<String>, name: &str) -> (Vauchi, tempfile::TempDir) {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut config = VauchiConfig::with_storage_path(dir.path().join("vauchi.db"))
        .with_relay_url(relay_url)
        .with_test_request_limit();
    config.ohttp.allow_direct = true;
    let mut engine = VauchiBuilder::new()
        .config(config)
        .build()
        .expect("build vauchi");
    engine.create_identity(name).expect("create identity");
    (engine, dir)
}
