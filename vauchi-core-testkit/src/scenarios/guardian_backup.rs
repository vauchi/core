// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A backup whose key is split among named guardians in groups: recovery
//! needs one member from each group, and members of a group count as one
//! (vauchi/private#815).

use vauchi_core::backup::{FullBackupEnvelope, GuardianGroups};
use vauchi_core::{Vauchi, VauchiError, VauchiResult};

pub struct GuardianBackup {
    groups: Vec<Vec<String>>,
    guardians: Vec<Vauchi>,
    backup_hex: Option<String>,
    sealed: Vec<Vec<Vec<u8>>>,
    recovering: Box<Vauchi>,
    owner_display_name: String,
    threshold: u8,
}

fn signing_key(vauchi: &Vauchi) -> [u8; 32] {
    *vauchi.identity().expect("identity").signing_public_key()
}

impl GuardianBackup {
    /// Guardians, each with an identity of their own, in `groups` order.
    pub fn with_guardians_in_groups(groups: &[&[&str]]) -> Self {
        let named: Vec<Vec<String>> = groups
            .iter()
            .map(|group| group.iter().map(|name| name.to_string()).collect())
            .collect();
        let guardians = named
            .iter()
            .flatten()
            .map(|name| {
                let mut guardian = Vauchi::in_memory().unwrap();
                guardian.create_identity(name).unwrap();
                guardian
            })
            .collect();
        let mut recovering = Vauchi::in_memory().unwrap();
        recovering.create_identity("Recovering").unwrap();
        Self {
            groups: named,
            guardians,
            backup_hex: None,
            sealed: Vec::new(),
            recovering: Box::new(recovering),
            owner_display_name: String::new(),
            threshold: 0,
        }
    }

    /// `count` guardians who each form a group of their own.
    pub fn with_single_guardians(count: usize) -> Self {
        let names: Vec<String> = (1..=count).map(|n| format!("Guardian{n}")).collect();
        let groups: Vec<[&str; 1]> = names.iter().map(|name| [name.as_str()]).collect();
        let groups: Vec<&[&str]> = groups.iter().map(|group| group.as_slice()).collect();
        Self::with_guardians_in_groups(&groups)
    }

    pub fn guardian_signing_keys(&self) -> Vec<[u8; 32]> {
        self.guardians.iter().map(signing_key).collect()
    }

    fn guardian(&self, name: &str) -> (usize, usize, &Vauchi) {
        let mut flat = 0;
        for (group, members) in self.groups.iter().enumerate() {
            for (member, candidate) in members.iter().enumerate() {
                if candidate == name {
                    return (group, member, &self.guardians[flat]);
                }
                flat += 1;
            }
        }
        panic!("no guardian named {name:?}");
    }

    /// The owner's backup, its key split into one share per group, each
    /// share sealed to every member of its group.
    pub fn back_up_for_groups(&mut self, owner: &Vauchi) {
        let keys: Vec<Vec<[u8; 32]>> = {
            let mut flat = self.guardians.iter().map(signing_key);
            self.groups
                .iter()
                .map(|members| members.iter().map(|_| flat.next().unwrap()).collect())
                .collect()
        };
        let groups = GuardianGroups::new(keys).unwrap();
        let (backup_hex, sealed) = owner.export_guardian_backup_for_groups(&groups).unwrap();
        self.backup_hex = Some(backup_hex);
        self.sealed = sealed;
        self.threshold = u8::try_from(self.groups.len()).unwrap();
        self.owner_display_name = owner.identity().unwrap().display_name().to_string();
    }

    /// The owner's backup split in the plain threshold way, one share per guardian.
    pub fn back_up_needing(&mut self, owner: &Vauchi, threshold: u8) {
        let (backup_hex, sealed) = owner
            .export_guardian_backup_with_shards(&self.guardian_signing_keys(), threshold)
            .unwrap();
        self.backup_hex = Some(backup_hex);
        self.sealed = sealed.into_iter().map(|share| vec![share]).collect();
        self.threshold = threshold;
        self.owner_display_name = owner.identity().unwrap().display_name().to_string();
    }

    fn header(&self) -> Vec<u8> {
        hex::decode(self.backup_hex.as_ref().expect("a backup was made")).unwrap()
    }

    /// Breaks one property of a backup for the tests that show an assertion
    /// refusing it: the threshold its header names.
    pub fn tamper_with_the_headers_threshold(&mut self, threshold: u8) {
        let mut header = self.header();
        header[2] = threshold;
        self.backup_hex = Some(hex::encode(header));
    }

    pub fn assert_split_into_shards(&self, shards: usize) {
        assert_eq!(
            usize::from(self.header()[1]),
            shards,
            "the header counts another number of shards"
        );
        assert_eq!(
            self.sealed.len(),
            shards,
            "the sealed shares differ in number from the shards"
        );
        assert_eq!(
            self.header()[2],
            self.threshold,
            "the header's threshold is not the one requested"
        );
    }

    pub fn assert_one_share_per_group_sealed_to_each_member(&self) {
        let per_group: Vec<usize> = self.sealed.iter().map(Vec::len).collect();
        let expected: Vec<usize> = self.groups.iter().map(Vec::len).collect();
        assert_eq!(
            per_group, expected,
            "the sealed shares per group differ from the group sizes"
        );
        self.assert_split_into_shards(self.groups.len());
    }

    /// Each of `names` returns the share sealed to them, re-sealed to the
    /// recovering identity.
    fn responses(&self, names: &[&str]) -> Vec<Vec<u8>> {
        let recovering_key = signing_key(&self.recovering);
        names
            .iter()
            .map(|name| {
                let (group, member, guardian) = self.guardian(name);
                guardian
                    .respond_to_recovery(&self.sealed[group][member], &recovering_key)
                    .unwrap()
            })
            .collect()
    }

    pub fn recover_with(&self, names: &[&str]) -> VauchiResult<FullBackupEnvelope> {
        self.recovering.recover_guardian_backup(
            self.backup_hex.as_ref().expect("a backup was made"),
            &self.responses(names),
        )
    }

    /// What recovery with `names` fails with; panics when it succeeds.
    pub fn recovery_error(&self, names: &[&str]) -> String {
        match self.recover_with(names) {
            Err(error) => error.to_string(),
            Ok(_) => panic!("recovery with {names:?} should have failed"),
        }
    }

    pub fn assert_recovery_fails_with(&self, names: &[&str], message: &str) {
        match self.recover_with(names) {
            Err(VauchiError::Configuration(actual)) => {
                assert_eq!(actual, message, "recovery failed with another message")
            }
            other => panic!("recovery with {names:?} should have failed, got {other:?}"),
        }
    }

    pub fn assert_recovers_with(&self, names: &[&str]) {
        let envelope = self
            .recover_with(names)
            .unwrap_or_else(|error| panic!("{names:?} should recover the backup: {error}"));
        assert_eq!(
            envelope.sections.identity.display_name, self.owner_display_name,
            "the recovered backup is someone else's"
        );
    }

    pub fn guardian_names(&self) -> Vec<&str> {
        self.groups.iter().flatten().map(String::as_str).collect()
    }
}
