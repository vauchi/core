// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The arrange phase of the saved-state loss tests (vauchi/private#1486):
//! Alice and Bob, met over cohorts, take turns writing one tick a minute
//! and editing their cards, so their chains advance and each opens an epoch
//! toward the other. A test then loses one side's saved notice state the
//! way an upgrade could, and the world records what each side writes and
//! reads afterwards.

use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use vauchi_core::Vauchi;
use vauchi_core::api::{VauchiError, VauchiSyncOutcome};
use vauchi_core::card::{ContactField, FieldType};
use vauchi_core::clock::Clock as _;
use vauchi_core::crypto::hkdf::HKDF;
use vauchi_core::crypto::{SymmetricKey, decrypt, encrypt};
use vauchi_core::notice::direction::{Alarm, Receiver, Sender};
use vauchi_core::storage::{NoticeStateKind, StorageError};

use crate::common::cohort_relay::{Met, cohort_meet};
use crate::common::keychain::Keychain;
use crate::common::relay_installs::{Install, Relays};
use crate::common::signed_gateway::NOW;

pub(super) const ALICE: usize = 0;
pub(super) const BOB: usize = 1;
/// What a sync refused for untrusted notice state reports here: the
/// variant is matched, not its text (vauchi/private#1492).
pub(super) const REFUSED: &str = "refused: notice state untrusted";

/// One record a device wrote, and its 16 clear bytes (a notice's tag, a
/// content record's id).
#[derive(Clone)]
pub(super) struct Clear {
    pub(super) bytes: [u8; 16],
    pub(super) record: Vec<u8>,
}

pub(super) struct World {
    pub(super) relays: Relays,
    installs: [Install; 2],
    pub(super) clients: Vec<Vauchi>,
    pub(super) met: Met,
    /// Every record each side wrote, in order.
    pub(super) written: [Vec<Clear>; 2],
    edits: [u32; 2],
}

impl World {
    pub(super) fn met() -> Self {
        Self::met_on([Install::new(), Install::new()])
    }

    /// Alice and Bob met on the installs given, Alice's first.
    pub(super) fn met_on(installs: [Install; 2]) -> Self {
        let relays = Relays::start();
        let clients: Vec<Vauchi> = installs
            .iter()
            .zip(["Alice", "Bob"])
            .map(|(install, name)| {
                let mut client = install.open(&relays);
                client.create_identity(name).unwrap();
                client
            })
            .collect();
        let met = cohort_meet(&clients[ALICE], &clients[BOB], NOW);
        Self {
            relays,
            installs,
            clients,
            met,
            written: [Vec::new(), Vec::new()],
            edits: [0, 0],
        }
    }

    /// Closes `side`'s install, runs `change` on its profile directory
    /// while nothing holds it open, then opens it again.
    pub(super) fn with_closed(&mut self, side: usize, change: impl FnOnce(&std::path::Path)) {
        drop(self.clients.remove(side));
        change(self.installs[side].dir.path());
        let reopened = self.installs[side].open(&self.relays);
        self.clients.insert(side, reopened);
    }

    /// `side`'s keychain test double.
    pub(super) fn keychain(&self, side: usize) -> Arc<Keychain> {
        self.installs[side]
            .keychain()
            .expect("the world's installs hold a keychain")
            .clone()
    }

    /// A second engine on `side`'s install, beside the one the world holds,
    /// as a second process of the app would open it.
    pub(super) fn second_engine(&self, side: usize) -> Vauchi {
        self.installs[side].open(&self.relays)
    }

    /// A fresh install on this world's relays, not yet holding an identity.
    pub(super) fn fresh_install(&self) -> (Install, Vauchi) {
        let install = Install::new();
        let client = install.open(&self.relays);
        (install, client)
    }

    /// `side` goes on as `client` on `install`; its old install is gone.
    pub(super) fn move_to(&mut self, side: usize, (install, client): (Install, Vauchi)) {
        self.clients[side] = client;
        self.installs[side] = install;
    }

    /// The id under which `side` holds the other.
    pub(super) fn other_at(&self, side: usize) -> &str {
        if side == ALICE {
            &self.met.b_at_a
        } else {
            &self.met.a_at_b
        }
    }

    /// `side` changes the one field the other sees, and returns its value.
    pub(super) fn edit(&mut self, side: usize) -> String {
        self.edits[side] += 1;
        let value = format!("{side}-{}@example.invalid", self.edits[side]);
        let client = &self.clients[side];
        let mut card = client.own_card().unwrap().unwrap();
        let now = self.relays.clock.unix_seconds();
        match card.fields().first().map(|field| field.id().to_owned()) {
            Some(id) => {
                card.update_field_value(&id, &value, now).unwrap();
                client.update_own_card(&card).unwrap();
            }
            None => {
                let field = ContactField::new(FieldType::Email, "Email", &value, now);
                let id = field.id().to_owned();
                card.add_field(field).unwrap();
                client.update_own_card(&card).unwrap();
                let other = self.other_at(side).to_owned();
                client
                    .set_contact_visibility_override(&other, &id, true)
                    .unwrap();
            }
        }
        value
    }

    /// `side` syncs once in this minute. A sync that wrote has its tick
    /// served as this minute's batch; the clock then moves one minute on.
    pub(super) fn tick(&mut self, side: usize) -> Result<VauchiSyncOutcome, String> {
        let mark = self.relays.mark();
        let (outcome, wrote) = self.sync_in_place(side);
        if wrote == 0 {
            self.relays.clock.advance(Duration::from_secs(60));
        } else {
            self.relays.deliver_since(mark);
        }
        outcome
    }

    /// `side` syncs once and its writes are kept, but nothing is served and
    /// the minute stays: returns the outcome and how many records it wrote.
    pub(super) fn sync_in_place(
        &mut self,
        side: usize,
    ) -> (Result<VauchiSyncOutcome, String>, usize) {
        let mark = self.relays.mark();
        let client = &mut self.clients[side];
        client.set_next_sync_allowed(Instant::now());
        let outcome = client.sync().map_err(|error| match error {
            VauchiError::Storage(StorageError::NoticeStateUntrusted) => REFUSED.to_owned(),
            other => other.to_string(),
        });
        let device = STANDARD.encode(client.identity().unwrap().device_id());
        let wrote: Vec<Clear> = self.relays.outer.ohttp_inner_requests()[mark..]
            .iter()
            .map(|bytes| serde_json::from_slice::<serde_json::Value>(bytes).unwrap())
            .filter(|request| request["action"] == "cohort_write" && request["device"] == device)
            .map(|request| {
                let record = STANDARD
                    .decode(request["record"].as_str().unwrap())
                    .unwrap();
                Clear {
                    bytes: record[..16].try_into().unwrap(),
                    record,
                }
            })
            .collect();
        let count = wrote.len();
        self.written[side].extend(wrote);
        if let Ok(VauchiSyncOutcome::Ok { errors, .. }) = &outcome {
            assert!(errors.is_empty(), "{errors:?}");
        }
        (outcome, count)
    }

    /// Alice and Bob each sync once, Alice first.
    pub(super) fn round(&mut self) -> [Result<VauchiSyncOutcome, String>; 2] {
        [self.tick(ALICE), self.tick(BOB)]
    }

    /// How many records `side` wrote after its `mark`th. A scan for reused
    /// addresses over none of them would find none and prove nothing.
    pub(super) fn wrote_since(&self, side: usize, mark: usize) -> usize {
        self.written[side].len().saturating_sub(mark)
    }

    /// The values `side` holds on the other's card.
    pub(super) fn sees(&self, side: usize) -> Vec<String> {
        self.clients[side]
            .get_contact(self.other_at(side))
            .unwrap()
            .unwrap()
            .card()
            .fields()
            .iter()
            .map(|field| field.value().to_string())
            .collect()
    }

    /// The epochs `side`'s sender toward the other keeps, if it has one.
    pub(super) fn sender_epochs(&self, side: usize) -> Option<Vec<u32>> {
        let peer = *self.clients[1 - side].identity().unwrap().device_id();
        let saved = self.clients[side]
            .storage()
            .notices()
            .snapshot(self.other_at(side), NoticeStateKind::Sender, &peer)
            .unwrap();
        saved
            .state()
            .map(|bytes| Sender::load(bytes, NOW).unwrap().kept_numbers())
    }

    /// The alarms `side`'s receiver and sender toward the other hold.
    pub(super) fn alarms(&self, side: usize) -> (Vec<Alarm>, Vec<Alarm>) {
        let peer = *self.clients[1 - side].identity().unwrap().device_id();
        let notices = self.clients[side].storage().notices();
        let state = |kind| {
            notices
                .snapshot(self.other_at(side), kind, &peer)
                .unwrap()
                .state()
                .map(<[u8]>::to_vec)
        };
        let now = self.relays.clock.unix_seconds();
        (
            state(NoticeStateKind::Receiver).map_or_else(Vec::new, |bytes| {
                Receiver::load(&bytes, now).unwrap().alarms().to_vec()
            }),
            state(NoticeStateKind::Sender).map_or_else(Vec::new, |bytes| {
                Sender::load(&bytes, now).unwrap().alarms().to_vec()
            }),
        )
    }

    /// Closes `side`'s install, applies `loss` to its database, opens it
    /// again: what an upgrade that discards saved state leaves behind.
    pub(super) fn lose(&mut self, side: usize, loss: Loss) {
        let other = self.other_at(side).to_owned();
        let client = &self.clients[side];
        let connection = client.storage().connection();
        match loss {
            Loss::Everything => {
                connection
                    .execute("DELETE FROM notice_states WHERE contact_id = ?1", [&other])
                    .unwrap();
                connection
                    .execute("DELETE FROM notice_runtime", [])
                    .unwrap();
            }
            Loss::Checkpoint => {
                connection
                    .execute("DELETE FROM notice_runtime", [])
                    .unwrap();
            }
            Loss::CheckpointVersion(version) => {
                let device = *client.identity().unwrap().device_id();
                let mut info = b"vauchi-notice-runtime-storage-v1:".to_vec();
                info.extend_from_slice(&device);
                let key = SymmetricKey::from_bytes(*HKDF::derive_key(
                    None,
                    client.storage().key().as_bytes(),
                    &info,
                ));
                let sealed: Vec<u8> = connection
                    .query_row("SELECT state_encrypted FROM notice_runtime", [], |row| {
                        row.get(0)
                    })
                    .unwrap();
                let mut state = decrypt(&key, &sealed).unwrap();
                assert_eq!(state[0], 8, "the runtime checkpoint's kind byte");
                state[1] = version;
                connection
                    .execute(
                        "UPDATE notice_runtime SET state_encrypted = ?1",
                        [encrypt(&key, &state).unwrap()],
                    )
                    .unwrap();
            }
        }
        let reopened = self.installs[side].open(&self.relays);
        self.clients[side] = reopened;
    }
}

#[derive(Clone, Copy)]
pub(super) enum Loss {
    /// The checkpoint and every direction row toward the other side.
    Everything,
    /// The checkpoint alone; the direction rows stay.
    Checkpoint,
    /// The checkpoint kept, under another format version byte.
    CheckpointVersion(u8),
}

/// Copies the files of the profile directory `from` into `to`.
pub(super) fn copy_files(from: &std::path::Path, to: &std::path::Path) {
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_file() {
            std::fs::copy(entry.path(), to.join(entry.file_name())).unwrap();
        }
    }
}

/// Replaces the files of the profile directory `dir` with those in `saved`.
pub(super) fn put_back(saved: &std::path::Path, dir: &std::path::Path) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_file() {
            std::fs::remove_file(entry.path()).unwrap();
        }
    }
    copy_files(saved, dir);
}
