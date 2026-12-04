// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A profile with an app password stays sealed until the real unlock
//! (vauchi/private#1503): the foreground holds a closed stand-in, so
//! nothing reached through it, the raw handles included, holds anything of
//! the profile.

#![cfg(all(feature = "network-http", feature = "testing"))]

use vauchi_core::api::Vauchi;

use vauchi_core::clock::Clock as _;

use crate::common::cohort_relay::cohort_meet;
use crate::common::relay_installs::{Install, Relays};

const APP_PASSWORD: &str = "correct-horse-battery-staple-seal";
const ALICE: &str = "Alice Sealmarker";

/// Alice on a file-backed install, met with Bob, with an app password,
/// opened again as the app opens her after a restart.
struct Reopened {
    relays: Relays,
    install: Install,
    alice: Vauchi,
    public_id: String,
    bob_at_alice: String,
    _bob_install: Install,
}

fn reopened() -> Reopened {
    let relays = Relays::start();
    let install = Install::new();
    let bob_install = Install::new();
    let mut alice = install.open(&relays);
    alice.create_identity(ALICE).unwrap();
    let mut bob = bob_install.open(&relays);
    bob.create_identity("Bob").unwrap();
    let bob_at_alice = cohort_meet(&alice, &bob, relays.clock.unix_seconds()).b_at_a;
    alice.setup_app_password(APP_PASSWORD).unwrap();
    let public_id = alice.public_id().unwrap();
    drop(alice);
    Reopened {
        alice: install.open(&relays),
        relays,
        install,
        public_id,
        bob_at_alice,
        _bob_install: bob_install,
    }
}

/// What the raw handles reach: the identity, the stored identity, the own
/// card, the contacts, the password, the database file, the keychain and
/// the storage key.
fn raw_handles(alice: &Vauchi) -> (Option<String>, bool, bool, usize, bool, bool, bool, bool) {
    let storage = alice.storage();
    (
        alice
            .identity()
            .map(|identity| identity.display_name().to_owned()),
        matches!(storage.identity().load_identity(), Ok(Some(_))),
        matches!(storage.contacts().load_own_card(), Ok(Some(_))),
        storage.contacts().list_contacts().map_or(0, |c| c.len()),
        matches!(storage.identity().load_password_config(), Ok(Some(_))),
        storage.db_path().is_some(),
        alice.secure_storage().is_some(),
        alice.config().storage_key.is_some(),
    )
}

// @internal
#[test]
fn the_raw_handles_of_a_sealed_profile_reach_nothing_of_it() {
    let reopened = reopened();

    assert_eq!(
        raw_handles(&reopened.alice),
        (None, false, false, 0, false, false, false, false)
    );
}

// @internal
#[test]
fn the_real_unlock_opens_the_raw_handles_to_the_profile() {
    let mut reopened = reopened();
    let alice = &mut reopened.alice;

    alice.authenticate(APP_PASSWORD).unwrap();

    assert_eq!(
        (
            raw_handles(alice),
            alice.public_id().unwrap(),
            alice.get_contact(&reopened.bob_at_alice).unwrap().is_some()
        ),
        (
            (
                Some(ALICE.to_owned()),
                true,
                true,
                1,
                true,
                true,
                true,
                true
            ),
            reopened.public_id,
            true
        )
    );
}
