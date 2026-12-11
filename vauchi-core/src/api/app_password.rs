// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! App-Level Password / Duress PIN Authentication
//!
//! Provides Argon2id-based password hashing and verification for the
//! app-level password and duress PIN features.
//!
//! Uses constant-time comparison via the `subtle` crate to prevent
//! timing side-channel attacks. Every check runs two hashes, against the
//! normal salt and against the duress salt, or a stand-in when no duress
//! PIN is set, so neither a match nor the install shows in its time
//! (vauchi/private#1594).

use subtle::{Choice, ConstantTimeEq};

use super::error::{VauchiError, VauchiResult};
use crate::crypto::password_kdf::{ARGON2_M_COST, ARGON2_P_COST, ARGON2_T_COST};

/// Result of password verification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum AuthResult {
    /// The normal (real) password was entered.
    Normal,
    /// The duress PIN was entered — activate duress mode.
    Duress,
    /// Neither password matched.
    Invalid,
}

pub use crate::identity::password_config::AppPasswordConfig;

impl AppPasswordConfig {
    /// Creates a new password configuration by hashing the given password.
    ///
    /// Generates a random 16-byte salt and derives a 32-byte hash
    /// using Argon2id with OWASP-recommended parameters.
    pub fn create(password: &str) -> VauchiResult<Self> {
        let salt = generate_salt()?;
        let hash = hash_password(password, &salt)?;

        Ok(Self::from_stored(hash, salt, None, None, false))
    }

    /// What a duress session confirms: this configuration's duress PIN, and
    /// in place of the real password a random hash no password matches, so
    /// verifying still hashes twice (ADR-080 point 4).
    pub(crate) fn duress_session_password(&self) -> VauchiResult<Self> {
        let (Some(duress_hash), Some(duress_salt)) = (self.duress_hash(), self.duress_salt())
        else {
            return Err(VauchiError::InvalidState("no duress PIN is set".into()));
        };
        Ok(Self::from_stored(
            crate::crypto::random_bytes(),
            generate_salt()?,
            Some(*duress_hash),
            Some(*duress_salt),
            true,
        ))
    }

    /// Sets up a duress PIN on this configuration.
    ///
    /// The duress password must differ from the normal password.
    /// Generates a separate salt and Argon2id hash.
    pub fn setup_duress(&mut self, duress_password: &str) -> VauchiResult<()> {
        // Verify the duress password is different from the normal password
        let candidate_hash = hash_password(duress_password, self.password_salt())?;
        if bool::from(candidate_hash.ct_eq(self.password_hash())) {
            return Err(VauchiError::InvalidState(
                "duress password must differ from normal password".into(),
            ));
        }

        let salt = generate_salt()?;
        let hash = hash_password(duress_password, &salt)?;

        *self = Self::from_stored(
            *self.password_hash(),
            *self.password_salt(),
            Some(hash),
            Some(salt),
            true,
        );

        Ok(())
    }

    /// Verifies a password attempt against the stored hashes.
    ///
    /// Both the normal and the duress hash are always checked, even if the
    /// first matches. The one exception is an input Argon2id refuses before
    /// any work, a password over `u32::MAX` bytes: the first hash refuses
    /// it on every install alike, and it is answered as no match. Without a duress PIN the second check runs against
    /// a fixed salt and hash and is masked so it can
    /// never match: an install without a duress PIN takes as long as one
    /// with it. Returns `AuthResult::Normal` if the normal password
    /// matches, `AuthResult::Duress` if the duress PIN matches, or
    /// `AuthResult::Invalid` if neither matches.
    pub fn verify(&self, password: &str) -> AuthResult {
        // Always hash against the normal salt
        let normal_hash = match hash_password(password, self.password_salt()) {
            Ok(h) => h,
            Err(_) => return AuthResult::Invalid,
        };
        let normal_match = bool::from(normal_hash.ct_eq(self.password_hash()));

        // Always a second hash, even if normal matched, with the same
        // parameters whether or not a duress PIN is set.
        let (duress_salt, duress_hash, duress_set) = match (self.duress_salt(), self.duress_hash())
        {
            (Some(salt), Some(hash)) => (salt, hash, Choice::from(1)),
            _ => (&NO_DURESS_SALT, &NO_DURESS_HASH, Choice::from(0)),
        };
        let duress_match = match hash_password(password, duress_salt) {
            Ok(h) => bool::from(h.ct_eq(duress_hash) & duress_set),
            Err(_) => false,
        };

        // Determine result — normal takes priority over duress
        if normal_match {
            AuthResult::Normal
        } else if duress_match {
            AuthResult::Duress
        } else {
            AuthResult::Invalid
        }
    }

    /// Rotates the normal password.
    ///
    /// Generates a fresh salt and Argon2id hash for `new_password`,
    /// preserving any configured duress PIN byte-for-byte. Errors if
    /// the new password collides with an existing duress PIN — that
    /// would silently disable the duress branch since `verify` returns
    /// `Normal` before checking duress, so we keep the same invariant
    /// `setup_duress` enforces (normal != duress).
    ///
    /// On error the config state is unchanged.
    pub fn change_password(&mut self, new_password: &str) -> VauchiResult<()> {
        if let (Some(duress_salt), Some(duress_hash)) = (self.duress_salt(), self.duress_hash()) {
            let candidate = hash_password(new_password, duress_salt)?;
            if bool::from(candidate.ct_eq(duress_hash)) {
                return Err(VauchiError::InvalidState(
                    "new password must differ from duress PIN".into(),
                ));
            }
        }

        let new_salt = generate_salt()?;
        let new_hash = hash_password(new_password, &new_salt)?;
        *self = Self::from_stored(
            new_hash,
            new_salt,
            self.duress_hash().copied(),
            self.duress_salt().copied(),
            self.duress_enabled(),
        );
        Ok(())
    }
}

/// The salt of the second hash when no duress PIN is set. A public
/// constant: its output is only compared, masked to never match, and then
/// dropped, so nothing about the password or the install leaves the check.
const NO_DURESS_SALT: [u8; 16] = *b"vauchi:noduress!";

/// What the second hash is compared with when no duress PIN is set.
const NO_DURESS_HASH: [u8; 32] = [0; 32];

/// Generates a cryptographically random 16-byte salt.
fn generate_salt() -> VauchiResult<[u8; 16]> {
    Ok(crate::crypto::random_bytes())
}

/// Hashes a password with Argon2id using the given salt.
///
/// Parameters: m=64MB, t=3, p=4 (OWASP recommended).
fn hash_password(password: &str, salt: &[u8]) -> VauchiResult<[u8; 32]> {
    #[cfg(any(test, feature = "testing"))]
    hashes_for_testing::starting_a_hash();
    let params = argon2::Params::new(ARGON2_M_COST, ARGON2_T_COST, ARGON2_P_COST, Some(32))
        .map_err(|e| VauchiError::Crypto(format!("argon2 params: {}", e)))?;
    #[cfg(any(test, feature = "testing"))]
    let run = PasswordHashRun::of(&params, salt);

    let argon2 = argon2::Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params);

    let mut hash = [0u8; 32];
    argon2
        .hash_password_into(password.as_bytes(), salt, &mut hash)
        .map_err(|e| VauchiError::Crypto(format!("argon2 hash: {}", e)))?;

    #[cfg(any(test, feature = "testing"))]
    hashes_for_testing::finished_a_hash(run);
    Ok(hash)
}

#[cfg(any(test, feature = "testing"))]
pub use hashes_for_testing::{
    PasswordHashRun, on_password_hash_for_testing, password_hash_runs, password_hashes_run,
};

/// What a test sees of the app password's Argon2id runs on its thread: each
/// run that completed and the work it was given, and a hook that runs as
/// each starts, so a test can stop the app in the middle of a check
/// (vauchi/private#1593). A run is noted only once Argon2id returned its
/// hash, so a call that does no Argon2id work is not counted
/// (vauchi/private#1594).
#[cfg(any(test, feature = "testing"))]
mod hashes_for_testing {
    use std::cell::RefCell;

    type Hook = Box<dyn Fn()>;

    /// The work one completed Argon2id run was given.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct PasswordHashRun {
        pub memory_kib: u32,
        pub passes: u32,
        pub lanes: u32,
        pub output_len: Option<usize>,
        pub salt_len: usize,
    }

    impl PasswordHashRun {
        pub(super) fn of(params: &argon2::Params, salt: &[u8]) -> Self {
            Self {
                memory_kib: params.m_cost(),
                passes: params.t_cost(),
                lanes: params.p_cost(),
                output_len: params.output_len(),
                salt_len: salt.len(),
            }
        }
    }

    thread_local! {
        static RUNS: RefCell<Vec<PasswordHashRun>> = const { RefCell::new(Vec::new()) };
        static HOOK: RefCell<Option<Hook>> = const { RefCell::new(None) };
    }

    pub(super) fn starting_a_hash() {
        HOOK.with(|hook| {
            if let Some(hook) = hook.borrow().as_ref() {
                hook();
            }
        });
    }

    pub(super) fn finished_a_hash(run: PasswordHashRun) {
        RUNS.with(|runs| runs.borrow_mut().push(run));
    }

    /// The app password hashes completed on this thread so far.
    pub fn password_hashes_run() -> u64 {
        RUNS.with(|runs| runs.borrow().len() as u64)
    }

    /// Each app password hash completed on this thread so far, in order.
    pub fn password_hash_runs() -> Vec<PasswordHashRun> {
        RUNS.with(|runs| runs.borrow().clone())
    }

    /// Runs `hook` as each app password hash on this thread starts; `None`
    /// removes it.
    pub fn on_password_hash_for_testing(hook: Option<Hook>) {
        HOOK.with(|slot| *slot.borrow_mut() = hook);
    }
}
