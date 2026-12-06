// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! An engine that sends straight to an in-process relay. It sets
//! `allow_direct`, so it lives under `tests/`, where the allow-direct guard
//! (`scripts/check-no-allow-direct.sh`, ADR-037) knows the code is test-only.

use vauchi_core::Vauchi;
use vauchi_core::api::{VauchiBuilder, VauchiConfig};

use super::request_limit::TestRequestLimit as _;

/// `name`'s engine in a fresh directory, sending straight to the relay at
/// `relay_url` without an OHTTP gateway, under the test request limit.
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
