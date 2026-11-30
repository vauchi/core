// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A password backup of one install, and what a fresh install that restored
//! it holds: the identity that comes back, the keypairs rebuilt from its
//! seed, and the name it carried.

use vauchi_core::api::Vauchi;
use vauchi_core::crypto::SigningKeyPair;

pub const NAME: &str = "Alice Smith";
pub const PASSWORD: &str = "C0mpl3x!P@$$w0rd";

pub struct IdentityRestore {
    original: Vauchi,
    backup: Vec<u8>,
}

impl IdentityRestore {
    /// Another install's identity, named [`NAME`], backed up under
    /// [`PASSWORD`].
    pub fn with_a_valid_backup() -> Self {
        Self::with_a_valid_backup_of(NAME)
    }

    /// Breaks one property for the tests that show an assertion refusing
    /// it: the identity backed up is named `name`.
    pub fn with_a_valid_backup_of(name: &str) -> Self {
        let mut original = Vauchi::in_memory().unwrap();
        original.create_identity(name).unwrap();
        let backup = original.export_backup(PASSWORD).unwrap().into_bytes();
        Self { original, backup }
    }

    /// The backup file as the app's picker hands it over.
    pub fn backup_file(&self) -> Vec<u8> {
        self.backup.clone()
    }

    fn restored_identity(restored: &Vauchi) -> &vauchi_core::Identity {
        restored
            .identity()
            .expect("the restore left the install without an identity")
    }

    pub fn assert_identity_restored(&self, restored: &Vauchi) {
        assert_eq!(
            Self::restored_identity(restored).public_id(),
            self.original.identity().unwrap().public_id(),
            "the restored identity is not the original's"
        );
    }

    /// Both keypairs of the restored identity are the ones the seed alone
    /// makes, and the restored private half signs for the original's public
    /// key.
    pub fn assert_keypairs_regenerated_from_the_master_seed(&self, restored: &Vauchi) {
        let restored = Self::restored_identity(restored);
        let original = self.original.identity().unwrap();
        assert_eq!(
            restored.master_seed(),
            original.master_seed(),
            "the restored master seed differs"
        );
        assert_eq!(
            SigningKeyPair::from_seed(original.master_seed())
                .public_key()
                .as_bytes(),
            restored.signing_public_key(),
            "the seed alone does not reproduce the restored signing key"
        );
        assert_eq!(
            restored.exchange_public_key(),
            original.exchange_public_key(),
            "the restored exchange key differs"
        );
        let message = b"a restored identity signs as the original";
        assert!(
            original
                .signing_keypair()
                .public_key()
                .verify(message, &restored.sign(message)),
            "the restored private key does not sign for the original's public key"
        );
    }

    pub fn assert_previous_display_name_shown(&self, restored: &Vauchi) {
        Self::restored_identity(restored);
        let card = restored
            .own_card()
            .unwrap()
            .expect("the restored install shows no card");
        assert_eq!(
            card.display_name(),
            NAME,
            "the restored card shows another name"
        );
    }
}
