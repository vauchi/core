// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A password backup of one install restored on a fresh one: the identity
//! that comes back, the keypairs rebuilt from its seed, and the name it
//! carried.

use vauchi_core::api::Vauchi;
use vauchi_core::crypto::SigningKeyPair;

pub const NAME: &str = "Alice Smith";
pub const PASSWORD: &str = "C0mpl3x!P@$$w0rd";

pub struct IdentityRestore {
    original: Option<Vauchi>,
    backup: Option<String>,
    provided: bool,
    fresh: Vauchi,
    restored: Option<Result<(), String>>,
}

impl IdentityRestore {
    /// A fresh install that has no identity.
    pub fn fresh_install() -> Self {
        let fresh = Vauchi::in_memory().unwrap();
        assert!(
            fresh.identity().is_none(),
            "the fresh install already has an identity"
        );
        Self {
            original: None,
            backup: None,
            provided: false,
            fresh,
            restored: None,
        }
    }

    /// Another install's identity, named [`NAME`], backed up under
    /// [`PASSWORD`].
    pub fn have_a_valid_backup(&mut self) {
        self.have_a_valid_backup_of(NAME);
    }

    /// Breaks one property for the tests that show an assertion refusing
    /// it: the identity backed up is named `name`.
    pub fn have_a_valid_backup_of(&mut self, name: &str) {
        let mut original = Vauchi::in_memory().unwrap();
        original.create_identity(name).unwrap();
        self.backup = Some(original.export_backup(PASSWORD).unwrap());
        self.original = Some(original);
    }

    /// The backup file is handed to the fresh install.
    pub fn provide_the_backup_file(&mut self) {
        assert!(self.backup.is_some(), "there is no backup file to provide");
        self.provided = true;
    }

    /// Breaks one property for the tests that show an assertion refusing
    /// it, and is what a corrupted file is: the file's last hex digit
    /// changes.
    pub fn corrupt_the_backup(&mut self) {
        let backup = self.backup.as_mut().expect("there is no backup file");
        let last = backup.pop().expect("the backup file is empty");
        backup.push(if last == '0' { '1' } else { '0' });
    }

    pub fn restore_with(&mut self, password: &str) {
        assert!(self.provided, "no backup file was provided");
        self.restored = Some(
            self.fresh
                .import_backup(self.backup.as_ref().unwrap(), password)
                .map_err(|error| error.to_string()),
        );
    }

    pub fn the_restore_error(&self) -> Option<String> {
        self.restored
            .as_ref()
            .and_then(|result| result.clone().err())
    }

    /// The fresh install, to open the app on.
    pub fn into_fresh_install(self) -> Vauchi {
        self.fresh
    }

    pub fn assert_nothing_restored(&self) {
        assert!(
            matches!(self.restored, Some(Err(_))),
            "the restore did not fail"
        );
        assert!(
            self.fresh.identity().is_none(),
            "the install holds an identity after the failed restore"
        );
        assert!(
            self.fresh.own_card().unwrap().is_none(),
            "the install holds a card after the failed restore"
        );
    }

    fn restored_identity(&self) -> &vauchi_core::Identity {
        match &self.restored {
            None => panic!("no restore was tried"),
            Some(Err(error)) => panic!("the restore failed: {error}"),
            Some(Ok(())) => self
                .fresh
                .identity()
                .expect("the restore left the install without an identity"),
        }
    }

    pub fn assert_identity_restored(&self) {
        let restored = self.restored_identity();
        let original = self.original.as_ref().unwrap().identity().unwrap();
        assert_eq!(
            restored.public_id(),
            original.public_id(),
            "the restored identity is not the original's"
        );
    }

    /// Both keypairs of the restored identity are the ones the seed alone
    /// makes, and the restored private half signs for the original's public
    /// key.
    pub fn assert_keypairs_regenerated_from_the_master_seed(&self) {
        let restored = self.restored_identity();
        let original = self.original.as_ref().unwrap().identity().unwrap();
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

    pub fn assert_previous_display_name_shown(&self) {
        self.restored_identity();
        let card = self
            .fresh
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
