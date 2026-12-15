// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! File-backed installs on one mock relay pair with an OHTTP gateway and
//! mailboxes, on a fake clock: the arrange phase of tests where an install
//! is closed and opened again, or where installs sync through the relay.

use std::sync::Arc;
use std::time::{Duration, Instant, UNIX_EPOCH};

use crate::mock_relay::MockRelay;
use crate::request_limit::TestRequestLimit as _;
use crate::signed_gateway::{NOW, SignedGateway};
use vauchi_core::api::locked_receive::{LockedRunOutcome, receive_while_locked_with_ohttp};
use vauchi_core::api::{Vauchi, VauchiConfig, VauchiSyncOutcome};
use vauchi_core::clock::FakeClock;
use vauchi_core::crypto::SymmetricKey;
use vauchi_core::network::OhttpClient;
use vauchi_core::rng::OsSecureRng;
use vauchi_core::sleeper::FakeSleeper;
use vauchi_core::storage::{LockedReceiveStorage, SecureStorage};

use crate::keychain::Keychain;
use vauchi_protocol::ohttp_key::window_of;

pub struct Relays {
    pub outer: MockRelay,
    pub application: MockRelay,
    pub clock: Arc<FakeClock>,
}

impl Relays {
    pub fn start() -> Self {
        let outer = MockRelay::start();
        let clock = Arc::new(FakeClock::new(UNIX_EPOCH + Duration::from_secs(NOW)));
        outer.enable_ohttp_gateway(&SignedGateway::new(0x71), window_of(NOW));
        outer.enable_gateway_mailboxes(clock.clone(), 4);
        crate::cohort_relay::accept_cohort_writes(&outer);
        Relays {
            outer,
            application: MockRelay::start(),
            clock,
        }
    }

    /// How many requests the gateway has decapsulated, to mark where a
    /// sender's tick starts.
    pub fn mark(&self) -> usize {
        self.outer.ohttp_inner_requests().len()
    }

    /// Serves the writes since `mark` as this minute's batches, then moves
    /// the clock to the next minute, when a reader can download them.
    pub fn deliver_since(&self, mark: usize) {
        use vauchi_core::clock::Clock as _;
        crate::cohort_relay::serve_publication_since(
            &self.outer,
            self.clock.unix_seconds() / 60,
            mark,
        );
        self.clock.advance(Duration::from_secs(60));
    }

    /// As [`Self::deliver_since`] for a tick whose sync failed partway:
    /// serves the writes the gateway stored, however many, and returns the
    /// notice and content records served.
    pub fn deliver_stored_since(&self, mark: usize) -> [usize; 2] {
        use vauchi_core::clock::Clock as _;
        let served = crate::cohort_relay::serve_stored_since(
            &self.outer,
            self.clock.unix_seconds() / 60,
            mark,
        );
        self.clock.advance(Duration::from_secs(60));
        served
    }

    /// Serves the writes stored between marks `start` and `end` again, as
    /// this minute's batches, then moves the clock to the next minute: what
    /// a reader then reads is those minutes a second time. Returns the
    /// notice and content records served.
    pub fn deliver_again(&self, start: usize, end: usize) -> [usize; 2] {
        self.deliver_writes(&self.stored_between(start, end))
    }

    /// The writes the gateway stored between marks `start` and `end`, in
    /// the order they came; marks out of order fail the test.
    pub fn stored_between(&self, start: usize, end: usize) -> Vec<serde_json::Value> {
        assert!(start <= end, "marks out of order: {start} after {end}");
        self.outer.stored_cohort_writes_between(start, end)
    }

    /// Serves `writes` as this minute's batches, then moves the clock to
    /// the next minute. Returns the notice and content records served.
    pub fn deliver_writes(&self, writes: &[serde_json::Value]) -> [usize; 2] {
        use vauchi_core::clock::Clock as _;
        let served =
            crate::cohort_relay::serve_writes(&self.outer, self.clock.unix_seconds() / 60, writes);
        self.clock.advance(Duration::from_secs(60));
        served
    }
}

/// One install's profile directory and keys, opened as often as a test
/// needs. It owns the directory, so a wipe may delete it.
pub struct Install {
    pub dir: tempfile::TempDir,
    key: SymmetricKey,
    /// The OS keychain's test double, held apart from the directory, so
    /// putting the directory's files back leaves it as it was. With it the
    /// install keeps its keys there, the Background Receive Key among them,
    /// as a phone does (vauchi/private#1093, #1492).
    keychain: Option<Arc<Keychain>>,
}

impl Default for Install {
    fn default() -> Self {
        Self::new()
    }
}

impl Install {
    /// An install with a keychain: secure storage is a hard dependency on
    /// every platform (owner, 2026-12-03, vauchi/private#1492).
    pub fn new() -> Self {
        Install {
            keychain: Some(Arc::new(Keychain::new())),
            ..Install::without_keychain()
        }
    }

    /// An install whose shell keeps the storage key itself, as one did before
    /// keys moved to secure storage.
    pub fn without_keychain() -> Self {
        Install {
            dir: tempfile::tempdir().unwrap(),
            key: SymmetricKey::generate(),
            keychain: None,
        }
    }

    /// A second install on a copy of this one's directory files, sharing
    /// its keys and keychain: the profile copied to another path on the same
    /// machine. Take it while nothing holds this install open.
    pub fn copy_sharing_keychain(&self) -> Self {
        let dir = tempfile::tempdir().unwrap();
        for entry in std::fs::read_dir(self.dir.path()).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_file() {
                std::fs::copy(entry.path(), dir.path().join(entry.file_name())).unwrap();
            }
        }
        Install {
            dir,
            key: self.key.clone(),
            keychain: self.keychain.clone(),
        }
    }

    /// A copy of this install's files and of its keychain as they are now:
    /// a second machine restored from one full backup, whose opening
    /// changes nothing of this one. Take it while nothing holds this
    /// install open.
    pub fn copy_with_keychain(&self) -> Self {
        let mut copy = self.copy_sharing_keychain();
        copy.keychain = self
            .keychain
            .as_ref()
            .map(|keychain| Arc::new(keychain.snapshot()));
        copy
    }

    /// The install's keychain, for a test that empties it or reads what it
    /// holds; `None` for [`Install::without_keychain`].
    pub fn keychain(&self) -> Option<&Arc<Keychain>> {
        self.keychain.as_ref()
    }

    pub fn open(&self, relays: &Relays) -> Vauchi {
        self.try_open(relays).unwrap()
    }

    /// The install opened, or the error it opened with, such as a profile
    /// the notice rollback guard refuses (vauchi/private#1492).
    pub fn try_open(&self, relays: &Relays) -> vauchi_core::api::VauchiResult<Vauchi> {
        self.try_open_with_clock(relays, relays.clock.clone())
    }

    /// The install opened on `clock` instead of the relays' clock, as a
    /// device whose user set its clock.
    pub fn open_with_clock(
        &self,
        relays: &Relays,
        clock: Arc<dyn vauchi_core::clock::Clock>,
    ) -> Vauchi {
        self.try_open_with_clock(relays, clock).unwrap()
    }

    fn try_open_with_clock(
        &self,
        relays: &Relays,
        clock: Arc<dyn vauchi_core::clock::Clock>,
    ) -> vauchi_core::api::VauchiResult<Vauchi> {
        let mut config = VauchiConfig::with_profile_directory(self.dir.path())
            .with_relay_url(relays.application.url())
            .with_ohttp_relay_url(relays.outer.url())
            .with_test_request_limit();
        if self.keychain.is_none() {
            config = config.with_storage_key(self.key.clone());
        }
        let keychain = self
            .keychain
            .clone()
            .map(|keychain| keychain as Arc<dyn SecureStorage>);
        let mut client = Vauchi::new_with(config, clock, OsSecureRng::shared(), keychain)?
            .with_sleeper(Arc::new(FakeSleeper::new()));
        client
            .set_ohttp_key_for_testing(OhttpClient::new(relays.outer.ohttp_key_config()).unwrap());
        Ok(client)
    }
}

impl Install {
    /// The background run of a locked phone on this install, while nothing
    /// holds it open: the locked receive opens the profile with the
    /// Background Receive Key from the install's keychain.
    pub fn receive_while_locked(
        &self,
        relays: &Relays,
    ) -> vauchi_core::api::VauchiResult<LockedRunOutcome> {
        let keychain = self.keychain.as_ref().expect("an install with a keychain");
        let key: [u8; 32] = keychain
            .load_key("brk")
            .expect("keychain")
            .expect("a background receive key")
            .try_into()
            .expect("32 bytes");
        let config = VauchiConfig::with_profile_directory(self.dir.path())
            .with_relay_url(relays.application.url())
            .with_ohttp_relay_url(relays.outer.url());
        let storage =
            LockedReceiveStorage::open(&config.storage_path, SymmetricKey::from_bytes(key))?
                .with_clock(relays.clock.clone());
        receive_while_locked_with_ohttp(
            &storage,
            &config.relay,
            relays.clock.clone(),
            OsSecureRng::shared().as_ref(),
            OhttpClient::new(relays.outer.ohttp_key_config()).unwrap(),
        )
    }
}

/// Syncs now, past the timing gate, and asserts the sync reported no error.
pub fn sync(client: &mut Vauchi) -> VauchiSyncOutcome {
    client.set_next_sync_allowed(Instant::now());
    let outcome = client.sync().unwrap();
    assert!(
        matches!(&outcome, VauchiSyncOutcome::Ok { errors, .. } if errors.is_empty()),
        "{outcome:?}"
    );
    outcome
}
