// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::*;
use vauchi_core::api::{
    BiometricUnlockOutcome,
    locked_receive::{LockedRunOutcome, receive_while_locked_with_ohttp_and_pacer},
};
use vauchi_core::crypto::ShreddingMasterKey;
use vauchi_core::storage::{LockedReceiveStorage, MemoryKeyStorage, SecureStorage, Storage};

pub(super) struct Cold {
    pub(super) alice: Vauchi,
    pub(super) gateway: MockRelay,
    pub(super) application: MockRelay,
    _directory: tempfile::TempDir,
    pub(super) config: VauchiConfig,
    pub(super) clock: Arc<FakeClock>,
    pub(super) monotonic: Arc<FakeMonotonicClock>,
    keys: Arc<MemoryKeyStorage>,
}

impl Cold {
    pub(super) fn new() -> Self {
        let Meeting {
            mut alice,
            bob,
            gateway,
            application,
            _directory,
            bob_config,
            clock,
            monotonic,
            ..
        } = meeting();
        alice.sync().unwrap();
        super::install::serve_publication(&gateway, NOW / 60);
        drop(bob);
        let cold = Self {
            alice,
            gateway,
            application,
            _directory,
            config: bob_config,
            clock,
            monotonic,
            keys: Arc::new(MemoryKeyStorage::new()),
        };
        let mut bob = cold.open();
        assert_eq!(
            bob.biometric_unlock_check().unwrap(),
            BiometricUnlockOutcome::Unlocked
        );
        bob.sync().unwrap();
        drop(bob);
        cold.clock.advance(Duration::from_secs(60));
        cold.monotonic.advance(Duration::from_secs(60));
        cold
    }

    pub(super) fn open(&self) -> Vauchi {
        self.try_open().unwrap()
    }

    /// Bob's app opened, or the refusal it opened with.
    pub(super) fn try_open(&self) -> vauchi_core::api::VauchiResult<Vauchi> {
        let mut bob = Vauchi::new_with(
            self.config.clone(),
            self.clock.clone(),
            OsSecureRng::shared(),
            Some(self.keys.clone()),
        )?
        .with_monotonic(self.monotonic.clone())
        .with_sleeper(Arc::new(FakeSleeper::new()));
        bob.set_ohttp_key_for_testing(OhttpClient::new(self.gateway.ohttp_key_config()).unwrap());
        Ok(bob)
    }

    pub(super) fn locked(&self) -> LockedReceiveStorage {
        LockedReceiveStorage::open(
            &self.config.storage_path,
            SymmetricKey::from_bytes(self.key("brk")),
        )
        .unwrap()
        .with_clock(self.clock.clone())
    }

    pub(super) fn sek_only(&self) -> Storage {
        Storage::open(
            &self.config.storage_path,
            ShreddingMasterKey::from_bytes(self.key("smk")).derive_sek(),
        )
        .unwrap()
    }

    fn key(&self, name: &str) -> [u8; 32] {
        self.keys
            .load_key(name)
            .unwrap()
            .unwrap()
            .try_into()
            .unwrap()
    }

    pub(super) fn receive(&self) -> vauchi_core::api::VauchiResult<LockedRunOutcome> {
        receive_while_locked_with_ohttp_and_pacer(
            &self.locked(),
            &self.config.relay,
            self.clock.clone(),
            OhttpClient::new(self.gateway.ohttp_key_config()).unwrap(),
            Arc::new(
                vauchi_core::network::request_pacer::RequestPacer::ohttp_with(
                    self.monotonic.clone(),
                    Arc::new(FakeSleeper::new()),
                ),
            ),
        )
    }

    pub(super) fn writes(&self) -> usize {
        self.gateway
            .ohttp_actions()
            .iter()
            .filter(|action| action.as_str() == "cohort_write")
            .count()
    }
}
