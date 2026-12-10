// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The OS keychain's test double: an in-memory secure store that counts the
//! writes to each entry and can be told to refuse the next write to one, as
//! a keychain that is full or unreachable does, or run a hook at one
//! (vauchi/private#1492).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

use vauchi_core::storage::{SecureStorage, StorageError};

/// What runs at the next write to one entry, before the write.
type Hook = Box<dyn FnOnce() + Send>;

#[derive(Default)]
pub struct Keychain {
    entries: Mutex<BTreeMap<String, Vec<u8>>>,
    writes: Mutex<BTreeMap<String, usize>>,
    refusing: Mutex<BTreeSet<String>>,
    before_write: Mutex<BTreeMap<String, Hook>>,
    before_access: Mutex<BTreeMap<String, Hook>>,
    refusing_delete: Mutex<BTreeSet<String>>,
    refusing_read: Mutex<BTreeSet<String>>,
}

impl Keychain {
    pub fn new() -> Self {
        Self::default()
    }

    /// A new keychain holding the entries this one holds now, without its
    /// counts, hooks or refusals.
    pub fn snapshot(&self) -> Self {
        Self {
            entries: Mutex::new(self.entries.lock().unwrap().clone()),
            ..Self::default()
        }
    }

    /// The names of the entries it holds, in order.
    pub fn names(&self) -> Vec<String> {
        self.entries.lock().unwrap().keys().cloned().collect()
    }

    /// How many writes to `name` succeeded.
    pub fn writes(&self, name: &str) -> usize {
        self.writes.lock().unwrap().get(name).copied().unwrap_or(0)
    }

    /// How many writes succeeded, to every entry.
    pub fn all_writes(&self) -> usize {
        self.writes.lock().unwrap().values().sum()
    }

    /// The next write to `name` fails with the keychain unavailable, and
    /// leaves the entry as it was.
    pub fn refuse_next_write_to(&self, name: &str) {
        self.refusing.lock().unwrap().insert(name.to_owned());
    }

    /// Runs `hook` once, at the next write to `name` and before it: a
    /// moment inside the round that writes it, to act from.
    pub fn before_next_write_to(&self, name: &str, hook: impl FnOnce() + Send + 'static) {
        self.before_write
            .lock()
            .unwrap()
            .insert(name.to_owned(), Box::new(hook));
    }

    /// Runs `hook` once, at the next read or write of `name` and before
    /// it.
    pub fn before_next_access_to(&self, name: &str, hook: impl FnOnce() + Send + 'static) {
        self.before_access
            .lock()
            .unwrap()
            .insert(name.to_owned(), Box::new(hook));
    }

    /// The next delete of `name` fails with the keychain unavailable, and
    /// leaves the entry as it was.
    pub fn refuse_next_delete_of(&self, name: &str) {
        self.refusing_delete.lock().unwrap().insert(name.to_owned());
    }

    /// The next read of `name` fails with the keychain unavailable, as a
    /// locked or unreachable keychain answers.
    pub fn refuse_next_read_of(&self, name: &str) {
        self.refusing_read.lock().unwrap().insert(name.to_owned());
    }

    fn accessed(&self, name: &str) {
        let hook = self.before_access.lock().unwrap().remove(name);
        if let Some(hook) = hook {
            hook();
        }
    }

    /// Takes `name` out, as a keychain reset or a restore without it would.
    pub fn forget(&self, name: &str) {
        self.entries.lock().unwrap().remove(name);
    }
}

impl SecureStorage for Keychain {
    fn save_key(&self, name: &str, key: &[u8]) -> Result<(), StorageError> {
        self.accessed(name);
        let hook = self.before_write.lock().unwrap().remove(name);
        if let Some(hook) = hook {
            hook();
        }
        if self.refusing.lock().unwrap().remove(name) {
            return Err(StorageError::SecureStorageUnavailable);
        }
        self.entries
            .lock()
            .unwrap()
            .insert(name.to_owned(), key.to_vec());
        *self
            .writes
            .lock()
            .unwrap()
            .entry(name.to_owned())
            .or_default() += 1;
        Ok(())
    }

    fn load_key(&self, name: &str) -> Result<Option<Vec<u8>>, StorageError> {
        self.accessed(name);
        if self.refusing_read.lock().unwrap().remove(name) {
            return Err(StorageError::SecureStorageUnavailable);
        }
        Ok(self.entries.lock().unwrap().get(name).cloned())
    }

    fn delete_key(&self, name: &str) -> Result<(), StorageError> {
        if self.refusing_delete.lock().unwrap().remove(name) {
            return Err(StorageError::SecureStorageUnavailable);
        }
        self.entries.lock().unwrap().remove(name);
        Ok(())
    }
}
