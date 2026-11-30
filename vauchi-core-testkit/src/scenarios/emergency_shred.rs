// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! One device's data directory and keychain, and the shred phases run on
//! them: a soft shred waits out its week, a hard shred tells everyone
//! while it still can and then destroys everything, and a panic shred
//! sends nothing and still leaves nothing.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use tempfile::TempDir;
use vauchi_core::api::{
    DeletionError, DeletionManager, PreSignedPurgeRequest, PurgeSender, RevocationSender,
    ShredError, ShredManager, ShredReport, ShredToken, ShredVerification, widget_panic_shred,
};
use vauchi_core::clock::{Clock, FakeClock};
use vauchi_core::contact::Contact;
use vauchi_core::contact_card::ContactCard;
use vauchi_core::crypto::{ShreddingMasterKey, SymmetricKey};
use vauchi_core::identity::Identity;
use vauchi_core::storage::{DeletionState, KeyAccess, MemoryKeyStorage, SecureStorage, Storage};

pub const SMK: &str = "smk";
pub const BACKGROUND_RECEIVE_KEY: &str = "brk";
pub const START: u64 = 1_700_000_000;
pub const GRACE_PERIOD: Duration = Duration::from_secs(7 * 24 * 60 * 60);
pub const DAY: Duration = Duration::from_secs(24 * 60 * 60);
const IDENTITY_FILE_CONTENT: &[u8] = b"identity backup";
const KEY_FILE_NAMES: [&str; 2] = ["key1", "key2"];

/// What the network was asked to carry, and whether the SMK still existed
/// at that moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Send {
    RelayPurge { smk_present: bool },
    ContactNotice { smk_present: bool },
}

struct Network<'a> {
    keys: &'a MemoryKeyStorage,
    online: bool,
    sends: Vec<Send>,
}

impl Network<'_> {
    fn carry(&mut self, send: fn(bool) -> Send) -> Result<bool, ShredError> {
        self.sends
            .push(send(self.keys.load_key(SMK).unwrap().is_some()));
        if self.online {
            Ok(true)
        } else {
            Err(ShredError::Deletion(DeletionError::DeletionFailed(
                "offline".into(),
            )))
        }
    }
}

struct PurgeNetwork<'a>(Network<'a>);
struct NoticeNetwork<'a>(Network<'a>);

impl PurgeSender for PurgeNetwork<'_> {
    fn send_purge(&mut self, _: &PreSignedPurgeRequest, _: u64) -> Result<bool, ShredError> {
        self.0.carry(|smk_present| Send::RelayPurge { smk_present })
    }
}

impl RevocationSender for NoticeNetwork<'_> {
    fn send_revocation_delivery(&mut self, _: &str, _: &str, _: u64) -> Result<bool, ShredError> {
        self.0
            .carry(|smk_present| Send::ContactNotice { smk_present })
    }
}

pub struct HardShred {
    pub report: ShredReport,
    pub sends: Vec<Send>,
}

/// A file held open across a shred: its name goes, but the handle still
/// reads what the shred left in the file.
struct Watched {
    path: PathBuf,
    original: Vec<u8>,
    handle: File,
}

pub struct ShredDevice {
    dir: TempDir,
    clock: Arc<FakeClock>,
    storage: Storage,
    keys: MemoryKeyStorage,
    me: Identity,
    contacts: usize,
    token: Option<ShredToken>,
    watched: Vec<Watched>,
    pub report: Option<ShredReport>,
    pub hard_shred: Option<HardShred>,
    pub refusal: Option<Result<ShredReport, ShredError>>,
    expected_refusal: Option<Refusal>,
    deletion_scheduled_before_panic: Option<bool>,
}

#[derive(Debug, Clone, Copy)]
enum Refusal {
    GracePeriodNotElapsed,
    InventedToken,
}

impl ShredDevice {
    pub fn with_contacts(names: &[&str]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let clock = Arc::new(FakeClock::new(UNIX_EPOCH + Duration::from_secs(START)));
        let storage = Storage::open(dir.path().join("vauchi.db"), SymmetricKey::generate())
            .unwrap()
            .with_clock(clock.clone());
        let keys = MemoryKeyStorage::new();
        keys.save_key(
            SMK,
            ShreddingMasterKey::derive_from_seed(&[0x42; 32]).as_bytes(),
        )
        .unwrap();
        std::fs::write(dir.path().join("identity.json"), IDENTITY_FILE_CONTENT).unwrap();
        std::fs::create_dir(dir.path().join("keys")).unwrap();
        for name in KEY_FILE_NAMES {
            std::fs::write(dir.path().join("keys").join(name), b"secret key material").unwrap();
        }
        for name in names {
            let peer = Identity::create(name, 0);
            storage
                .contacts()
                .save_contact(&Contact::from_exchange(
                    *peer.signing_public_key(),
                    ContactCard::new(name),
                    SymmetricKey::generate(),
                    0,
                ))
                .unwrap();
        }
        Self {
            dir,
            clock,
            storage,
            keys,
            me: Identity::create("Me", 0),
            contacts: names.len(),
            token: None,
            watched: Vec::new(),
            report: None,
            hard_shred: None,
            refusal: None,
            expected_refusal: None,
            deletion_scheduled_before_panic: None,
        }
    }

    pub fn with_stored_data() -> Self {
        Self::with_contacts(&["Alice", "Bob"])
    }

    pub fn clock(&self) -> Arc<FakeClock> {
        self.clock.clone()
    }

    pub fn data_dir(&self) -> &Path {
        self.dir.path()
    }

    fn shred(&self) -> ShredManager<'_> {
        ShredManager::new(&self.storage, &self.keys, &self.me, self.dir.path())
    }

    fn deletion_state(&self) -> DeletionState {
        DeletionManager::new(&self.storage)
            .deletion_state()
            .unwrap()
    }

    pub fn soft_shred(&mut self) {
        self.token = Some(self.shred().soft_shred().unwrap());
    }

    pub fn assert_deletion_scheduled(&self) {
        assert!(matches!(
            self.deletion_state(),
            DeletionState::Scheduled { .. }
        ));
    }

    pub fn assert_grace_period_is_a_week(&self) {
        let DeletionState::Scheduled {
            scheduled_at,
            execute_at,
            ..
        } = self.deletion_state()
        else {
            panic!("deletion is not scheduled");
        };
        assert_eq!(scheduled_at, START);
        assert_eq!(execute_at - scheduled_at, GRACE_PERIOD.as_secs());
    }

    pub fn assert_shred_token_issued(&self) {
        let token = self.token.as_ref().expect("a soft shred was initiated");
        assert_eq!(token.created_at(), START);
    }

    pub fn assert_soft_shred_scheduled(&self) {
        self.assert_deletion_scheduled();
        self.assert_grace_period_is_a_week();
        self.assert_shred_token_issued();
    }

    pub fn assert_data_still_accessible(&self) {
        assert_eq!(
            self.storage.contacts().list_contacts().unwrap().len(),
            self.contacts
        );
        assert!(self.keys.load_key(SMK).unwrap().is_some());
        for name in ["vauchi.db", "identity.json"] {
            assert!(self.dir.path().join(name).exists(), "{name} is gone");
        }
    }

    /// A day into the grace period: deletion is scheduled and its time has not come.
    pub fn let_a_day_of_grace_pass(&self) {
        self.clock.advance(DAY);
        let DeletionState::Scheduled { execute_at, .. } = self.deletion_state() else {
            panic!("deletion is not scheduled");
        };
        assert!(execute_at > self.clock.unix_seconds());
    }

    pub fn let_the_grace_period_expire(&self) {
        self.clock.advance(GRACE_PERIOD);
    }

    pub fn cancel_soft_shred(&mut self) {
        let token = self.token.take().expect("a soft shred was initiated");
        self.shred().cancel_shred(token).unwrap();
    }

    pub fn assert_deletion_cancelled(&self) {
        assert!(matches!(self.deletion_state(), DeletionState::None));
    }

    /// The identity keeps working: its data is intact and it still takes new contacts.
    pub fn assert_functions_normally(&self) {
        self.assert_data_still_accessible();
        let newcomer = Identity::create("Newcomer", 0);
        self.storage
            .contacts()
            .save_contact(&Contact::from_exchange(
                *newcomer.signing_public_key(),
                ContactCard::new("Newcomer"),
                SymmetricKey::generate(),
                0,
            ))
            .unwrap();
        assert_eq!(
            self.storage.contacts().list_contacts().unwrap().len(),
            self.contacts + 1
        );
    }

    /// Hard shred with the token of the soft shred.
    pub fn try_hard_shred(&mut self) {
        let token = self.token.clone().expect("a soft shred was initiated");
        self.refusal = Some(self.shred().hard_shred(token, None, None));
        self.expected_refusal = Some(Refusal::GracePeriodNotElapsed);
    }

    /// Hard shred with a token that was never issued by this deletion.
    pub fn try_hard_shred_with_an_invented_token(&mut self) {
        let invented = ShredToken::from_created_at(0);
        self.refusal = Some(self.shred().hard_shred(invented, None, None));
        self.expected_refusal = Some(Refusal::InventedToken);
    }

    /// The hard shred was refused for the reason its attempt called for, and
    /// nothing was destroyed.
    pub fn assert_refused_and_nothing_destroyed(&self) {
        let refusal = self.refusal.as_ref().expect("a hard shred was attempted");
        match self.expected_refusal.expect("a hard shred was attempted") {
            Refusal::GracePeriodNotElapsed => assert!(
                matches!(
                    refusal,
                    Err(ShredError::Deletion(DeletionError::GracePeriodNotElapsed))
                ),
                "{refusal:?}"
            ),
            Refusal::InventedToken => assert!(
                matches!(
                    refusal,
                    Err(ShredError::Deletion(DeletionError::DeletionFailed(reason)))
                        if reason.contains("ShredToken")
                ),
                "{refusal:?}"
            ),
        }
        self.assert_data_still_accessible();
    }

    /// A hard shred that carries every send through a network that is up or
    /// down, once the soft shred's grace period has passed.
    pub fn hard_shred(&mut self, network_online: bool) {
        let token = self.token.clone().expect("a soft shred was initiated");
        let mut relay = PurgeNetwork(Network {
            keys: &self.keys,
            online: network_online,
            sends: Vec::new(),
        });
        let mut contacts = NoticeNetwork(Network {
            keys: &self.keys,
            online: network_online,
            sends: Vec::new(),
        });
        let report = ShredManager::new(&self.storage, &self.keys, &self.me, self.dir.path())
            .hard_shred(token, Some(&mut relay), Some(&mut contacts))
            .unwrap();
        let mut sends = relay.0.sends;
        sends.extend(contacts.0.sends);
        self.hard_shred = Some(HardShred { report, sends });
    }

    pub fn panic_shred(&mut self) {
        self.deletion_scheduled_before_panic = Some(matches!(
            self.deletion_state(),
            DeletionState::Scheduled { .. }
        ));
        self.report = Some(self.shred().panic_shred().unwrap());
    }

    /// The panic shred destroyed everything at once: no deletion was
    /// scheduled first and no time passed.
    pub fn assert_panic_shred_needed_no_grace_period(&self) {
        assert_eq!(self.deletion_scheduled_before_panic, Some(false));
        assert_eq!(self.clock.unix_seconds(), START);
        let report = self.report.as_ref().expect("a panic shred ran");
        assert!(report.data_dir_deleted);
        self.assert_files_absent(&[self.dir.path().to_path_buf()]);
    }

    pub fn assert_every_key_destroyed(&self) {
        let report = self.shred_report();
        assert!(report.smk_destroyed && report.identity_file_destroyed);
        assert!(report.key_files_complete);
        assert_eq!(report.key_files_destroyed, KEY_FILE_NAMES.len());
        assert!(!self.smk_present());
        self.assert_files_absent(&self.key_files());
    }

    pub fn assert_all_local_data_wiped(&self) {
        let report = self.shred_report();
        assert!(report.sqlite_destroyed && report.data_dir_deleted);
        let mut leftovers = vec![self.path("vauchi.db"), self.identity_file()];
        leftovers.extend(self.journal_files());
        self.assert_files_absent(&leftovers);
        assert!(self.verify_shred().all_clear);
    }

    pub fn assert_nothing_notified(&self) {
        let report = self.shred_report();
        assert_eq!(
            (
                report.contacts_notified,
                report.devices_notified,
                report.relay_purge_sent
            ),
            (0, 0, false)
        );
    }

    pub fn assert_verification_fails_while_a_background_receive_key_remains(&self) {
        assert!(self.verify_shred().all_clear);
        self.hold_a_background_receive_key();
        let audit = self.verify_shred();
        assert!(!audit.brk_absent);
        assert!(!audit.all_clear);
    }

    /// Checks of the post-shred verification pass, by the wording of the feature.
    pub fn verification_confirms(&self, check: &str) -> bool {
        let audit = self.verify_shred();
        match check {
            "No identity file remains on disk" => {
                audit.data_dir_absent && !self.identity_file().exists()
            }
            "No database file remains on disk" => {
                audit.database_absent
                    && !self.path("vauchi.db").exists()
                    && self.journal_files().iter().all(|journal| !journal.exists())
            }
            "No key material remains in storage" => {
                audit.smk_absent
                    && audit.bootstrap_key_absent
                    && audit.brk_absent
                    && self.key_files().iter().all(|key| !key.exists())
            }
            "SMK is no longer accessible" => audit.smk_absent && !self.smk_present(),
            other => panic!("the verification pass has no check {other:?}"),
        }
    }

    pub fn assert_original_content_unrecoverable(&mut self, path: &Path) {
        let watched = self
            .watched
            .iter_mut()
            .find(|watched| watched.path == path)
            .unwrap_or_else(|| panic!("{} was not watched", path.display()));
        watched.handle.seek(SeekFrom::Start(0)).unwrap();
        let mut left = Vec::new();
        watched.handle.read_to_end(&mut left).unwrap();
        assert!(
            !left
                .windows(watched.original.len())
                .any(|window| window == watched.original),
            "{} still holds what it held",
            path.display()
        );
    }

    pub fn widget_shred(&mut self) {
        self.report = Some(widget_panic_shred(self.dir.path(), &self.keys).unwrap());
    }

    pub fn verify_shred(&self) -> ShredVerification {
        self.shred().verify_shred()
    }

    /// The report of the shred that ran, whichever kind it was.
    pub fn shred_report(&self) -> &ShredReport {
        self.hard_shred
            .as_ref()
            .map(|hard| &hard.report)
            .or(self.report.as_ref())
            .expect("a shred ran")
    }

    pub fn assert_no_contacts_to_notify(&self) {
        let hard = self.hard_shred.as_ref().expect("a hard shred ran");
        assert_eq!(self.contacts, 0);
        assert_eq!(hard.report.contacts_notified, 0);
        assert!(
            !hard
                .sends
                .iter()
                .any(|send| matches!(send, Send::ContactNotice { .. })),
            "{:?}",
            hard.sends
        );
    }

    pub fn assert_contacts_notified_while_keys_lived(&self) {
        let hard = self.hard_shred.as_ref().expect("a hard shred ran");
        assert_eq!(hard.report.contacts_notified, self.contacts);
        assert!(hard.report.relay_purge_sent);
        self.assert_notifications_attempted_before_key_destruction();
    }

    pub fn assert_relay_purge_attempted_before_key_destruction(&self) {
        let hard = self.hard_shred.as_ref().expect("a hard shred ran");
        let purges: Vec<_> = hard
            .sends
            .iter()
            .filter(|send| matches!(send, Send::RelayPurge { .. }))
            .collect();
        assert_eq!(purges, [&Send::RelayPurge { smk_present: true }]);
    }

    pub fn assert_contact_notices_attempted_before_key_destruction(&self) {
        let hard = self.hard_shred.as_ref().expect("a hard shred ran");
        let notices: Vec<_> = hard
            .sends
            .iter()
            .filter(|send| matches!(send, Send::ContactNotice { .. }))
            .collect();
        assert_eq!(notices.len(), self.contacts);
        assert!(
            notices
                .iter()
                .all(|send| **send == Send::ContactNotice { smk_present: true }),
            "{notices:?}"
        );
    }

    pub fn assert_notifications_attempted_before_key_destruction(&self) {
        let hard = self.hard_shred.as_ref().expect("a hard shred ran");
        let purges = hard
            .sends
            .iter()
            .filter(|send| matches!(send, Send::RelayPurge { smk_present: true }))
            .count();
        let notices = hard
            .sends
            .iter()
            .filter(|send| matches!(send, Send::ContactNotice { smk_present: true }))
            .count();
        assert_eq!(purges, 1, "{:?}", hard.sends);
        assert_eq!(notices, self.contacts, "{:?}", hard.sends);
        assert_eq!(
            hard.sends.len(),
            purges + notices,
            "a send came after the SMK was gone"
        );
    }

    pub fn assert_failed_notifications_are_reported(&self) {
        let hard = self.hard_shred.as_ref().expect("a hard shred ran");
        assert_eq!(hard.report.contacts_notified, 0);
        assert!(!hard.report.relay_purge_sent);
    }

    pub fn contacts(&self) -> usize {
        self.contacts
    }

    pub fn smk_present(&self) -> bool {
        self.keys.load_key(SMK).unwrap().is_some()
    }

    pub fn background_receive_key_present(&self) -> bool {
        self.keys
            .load_key_with_access(BACKGROUND_RECEIVE_KEY, KeyAccess::AfterFirstUnlock)
            .unwrap()
            .is_some()
    }

    pub fn hold_a_shredding_master_key(&self) {
        self.keys
            .save_key(
                SMK,
                ShreddingMasterKey::derive_from_seed(&[0x43; 32]).as_bytes(),
            )
            .unwrap();
    }

    pub fn hold_a_background_receive_key(&self) {
        self.keys
            .save_key_with_access(
                BACKGROUND_RECEIVE_KEY,
                SymmetricKey::generate().as_bytes(),
                KeyAccess::AfterFirstUnlock,
            )
            .unwrap();
    }

    pub fn path(&self, relative: &str) -> PathBuf {
        self.dir.path().join(relative)
    }

    pub fn identity_file(&self) -> PathBuf {
        self.path("identity.json")
    }

    pub fn key_files(&self) -> Vec<PathBuf> {
        KEY_FILE_NAMES
            .iter()
            .map(|name| self.path("keys").join(name))
            .collect()
    }

    pub fn journal_files(&self) -> [PathBuf; 2] {
        [self.path("vauchi.db-wal"), self.path("vauchi.db-shm")]
    }

    pub fn assert_files_exist(&self, paths: &[PathBuf]) {
        for path in paths {
            assert!(path.exists(), "{} does not exist", path.display());
        }
    }

    pub fn assert_files_absent(&self, paths: &[PathBuf]) {
        for path in paths {
            assert!(
                path.symlink_metadata().is_err(),
                "{} remains",
                path.display()
            );
        }
    }

    pub fn watch(&mut self, path: PathBuf) {
        let original = std::fs::read(&path).unwrap();
        assert!(
            original.iter().any(|byte| *byte != 0),
            "a file of zeros shows nothing"
        );
        let handle = File::open(&path).unwrap();
        self.watched.push(Watched {
            path,
            original,
            handle,
        });
    }

    /// Reads through the handle opened before the shred: the file's name is
    /// gone, so what it reads is what the shred overwrote the content with.
    pub fn assert_overwritten_with_zeros_and_unlinked(&mut self, path: &Path) {
        let watched = self
            .watched
            .iter_mut()
            .find(|watched| watched.path == path)
            .unwrap_or_else(|| panic!("{} was not watched", path.display()));
        watched.handle.seek(SeekFrom::Start(0)).unwrap();
        let mut left = Vec::new();
        watched.handle.read_to_end(&mut left).unwrap();
        assert_eq!(left.len(), watched.original.len(), "{}", path.display());
        assert!(
            left.iter().all(|byte| *byte == 0),
            "{} still holds {:?}",
            path.display(),
            left
        );
        assert!(
            path.symlink_metadata().is_err(),
            "{} is still on the filesystem",
            path.display()
        );
    }

    pub fn report_says_destroyed(&self, item: &str) -> bool {
        let report = self.shred_report();
        match item {
            "SMK" => report.smk_destroyed,
            "Identity file" => report.identity_file_destroyed,
            "Database" => report.sqlite_destroyed,
            "Key files" => report.key_files_complete && report.key_files_destroyed > 0,
            other => panic!("the shred report has no item {other:?}"),
        }
    }

    pub fn assert_smk_destroyed(&self) {
        assert!(self.shred_report().smk_destroyed);
        assert!(!self.smk_present());
    }

    pub fn assert_identity_file_overwritten_with_zeros(&mut self) {
        assert!(self.shred_report().identity_file_destroyed);
        let identity_file = self.identity_file();
        self.assert_overwritten_with_zeros_and_unlinked(&identity_file);
    }

    pub fn assert_identity_file_deleted(&self) {
        assert!(self.shred_report().identity_file_destroyed);
        self.assert_files_absent(&[self.identity_file()]);
    }

    pub fn assert_database_deleted(&self) {
        assert!(self.shred_report().sqlite_destroyed);
        self.assert_files_absent(&[self.path("vauchi.db")]);
    }

    pub fn assert_wal_deleted(&self) {
        self.assert_files_absent(&[self.journal_files()[0].clone()]);
    }

    pub fn assert_shm_deleted(&self) {
        self.assert_files_absent(&[self.journal_files()[1].clone()]);
    }

    pub fn assert_key_files_overwritten_and_removed(&mut self) {
        assert_eq!(
            self.shred_report().key_files_destroyed,
            KEY_FILE_NAMES.len()
        );
        for key_file in self.key_files() {
            self.assert_overwritten_with_zeros_and_unlinked(&key_file);
        }
    }

    pub fn assert_hard_shred_succeeded(&self) {
        let hard = self.hard_shred.as_ref().expect("a hard shred ran");
        assert!(hard.report.smk_destroyed && hard.report.sqlite_destroyed);
        assert!(hard.report.data_dir_deleted);
    }

    pub fn assert_no_key_in_the_keychain(&self) {
        assert!(!self.smk_present());
        assert!(!self.background_receive_key_present());
    }

    /// The report line for `item` reads `status`.
    pub fn assert_report_lists(&self, item: &str, status: &str) {
        let reported = if self.report_says_destroyed(item) {
            "Destroyed"
        } else {
            "Failed"
        };
        assert_eq!(status, reported, "{item}");
    }

    /// An identity file the shred refuses to overwrite: the report must say so.
    pub fn with_an_identity_file_that_cannot_be_shredded() -> Self {
        let device = Self::with_stored_data();
        std::fs::remove_file(device.identity_file()).unwrap();
        std::fs::create_dir(device.identity_file()).unwrap();
        device
    }
}
