// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The arrange phase of the crash sweep (vauchi/private#1632): Alice and
//! Bob on file-backed installs with a keychain each, met over cohorts, and
//! syncing through a store that files and publishes records as the relay
//! does, so what one writes the other reads. The world is kept once before
//! the swept tick (both installs, the relay's records and the clock) and
//! each place starts from it again.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant, UNIX_EPOCH};

use vauchi_core::Vauchi;
use vauchi_core::api::events::VauchiEvent;
use vauchi_core::api::{VauchiError, VauchiSyncOutcome};
use vauchi_core::card::{ContactField, FieldType};
use vauchi_core::clock::Clock;
use vauchi_core::crash_point::{Ended, end_at};

use crate::common::cohort_relay::{Met, cohort_meet};
use crate::common::relay_installs::{Install, Relays};
use crate::common::signed_gateway::NOW;
use vauchi_core_testkit::cohort_store::Filed;

pub(super) const ALICE: usize = 0;
pub(super) const BOB: usize = 1;

/// The world as it was before the swept tick.
pub(super) struct Kept {
    installs: [Install; 2],
    filed: Filed,
    at: u64,
}

/// How a sync that was to end at a place went.
pub(super) enum Run {
    /// It ended at a place of this kind.
    Ended(&'static str),
    /// It ran through every place.
    Complete(Result<VauchiSyncOutcome, VauchiError>),
}

/// One cohort write the relay was offered: the minute it came in, the
/// device, class and slot it names, and the record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Offered {
    pub(super) minute: u64,
    pub(super) device: String,
    pub(super) class: String,
    pub(super) slot: u64,
    pub(super) record: String,
}

pub(super) struct CrashWorld {
    relays: Relays,
    installs: [Install; 2],
    clients: [Option<Vauchi>; 2],
    met: Met,
    /// `ContactUpdated` events each side dispatched since the world was
    /// last put back, its ended engine's included.
    updates: [Arc<AtomicUsize>; 2],
    /// The first request of each sync and the minute it ran in.
    syncs: Vec<(usize, u64)>,
    edits: [u32; 2],
}

impl CrashWorld {
    pub(super) fn met() -> Self {
        let relays = Relays::start();
        relays
            .outer
            .serve_cohort_reads_as_the_relay(relays.clock.clone() as Arc<dyn Clock>, 0);
        let installs = [Install::new(), Install::new()];
        let mut clients = [&installs[ALICE], &installs[BOB]].map(|install| install.open(&relays));
        clients[ALICE].create_identity("Alice").unwrap();
        clients[BOB].create_identity("Bob").unwrap();
        let met = cohort_meet(&clients[ALICE], &clients[BOB], NOW);
        let updates = [Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0))];
        for (client, updates) in clients.iter().zip(&updates) {
            observe_updates(client, updates.clone());
        }
        Self {
            relays,
            installs,
            clients: clients.map(Some),
            met,
            updates,
            syncs: Vec::new(),
            edits: [0, 0],
        }
    }

    fn client(&mut self, side: usize) -> &mut Vauchi {
        self.clients[side].as_mut().expect("the side is open")
    }

    pub(super) fn minute(&self) -> u64 {
        self.relays.clock.unix_seconds() / 60
    }

    pub(super) fn minute_passes(&self) {
        self.relays.clock.advance(Duration::from_secs(60));
    }

    /// How many requests the gateway has decapsulated.
    pub(super) fn mark(&self) -> usize {
        self.relays.mark()
    }

    /// `side` syncs now, past the app's own timing gate.
    pub(super) fn sync(&mut self, side: usize) -> Result<VauchiSyncOutcome, VauchiError> {
        self.syncs.push((self.mark(), self.minute()));
        let client = self.client(side);
        client.set_next_sync_allowed(Instant::now());
        client.sync()
    }

    /// `side` syncs, ended at its `place`th place.
    pub(super) fn sync_ending_at(&mut self, side: usize, place: u64) -> Run {
        end_at(place);
        let run = catch_unwind(AssertUnwindSafe(|| self.sync(side)));
        end_at(0);
        match run {
            Ok(outcome) => Run::Complete(outcome),
            Err(payload) => match payload.downcast::<Ended>() {
                Ok(ended) => Run::Ended(ended.0),
                Err(other) => std::panic::resume_unwind(other),
            },
        }
    }

    /// `side`'s engine is gone and its install opens again.
    pub(super) fn reopen(&mut self, side: usize) -> Result<(), VauchiError> {
        self.clients[side] = None;
        let client = self.installs[side].try_open(&self.relays)?;
        observe_updates(&client, self.updates[side].clone());
        self.clients[side] = Some(client);
        Ok(())
    }

    /// `side` shows the other a new value of its one field; the value.
    pub(super) fn edit(&mut self, side: usize) -> String {
        self.edits[side] += 1;
        let value = format!("{side}-{}@example.invalid", self.edits[side]);
        let now = self.relays.clock.unix_seconds();
        let other = self.other_at(side).to_owned();
        let client = self.client(side);
        let mut card = client.own_card().unwrap().unwrap();
        match card.fields().first().map(|field| field.id().to_owned()) {
            Some(id) => card.update_field_value(&id, &value, now).unwrap(),
            None => {
                let field = ContactField::new(FieldType::Email, "Email", &value, now);
                let id = field.id().to_owned();
                card.add_field(field).unwrap();
                client
                    .set_contact_visibility_override(&other, &id, true)
                    .unwrap();
            }
        }
        client.update_own_card(&card).unwrap();
        value
    }

    fn other_at(&self, side: usize) -> &str {
        if side == ALICE {
            &self.met.b_at_a
        } else {
            &self.met.a_at_b
        }
    }

    /// The values `side` holds on the other's card.
    pub(super) fn sees(&mut self, side: usize) -> Vec<String> {
        let other = self.other_at(side).to_owned();
        self.client(side)
            .get_contact(&other)
            .unwrap()
            .unwrap()
            .card()
            .fields()
            .iter()
            .map(|field| field.value().to_string())
            .collect()
    }

    /// `ContactUpdated` events `side` dispatched since the world was put
    /// back.
    pub(super) fn updates(&self, side: usize) -> usize {
        self.updates[side].load(Ordering::SeqCst)
    }

    /// The cohort writes the relay was offered from request `from` on.
    pub(super) fn offered_since(&self, from: usize) -> Vec<Offered> {
        let requests = self.relays.outer.ohttp_inner_requests();
        (from..requests.len())
            .filter_map(|index| {
                let request: serde_json::Value = serde_json::from_slice(&requests[index]).unwrap();
                (request["action"] == "cohort_write").then(|| Offered {
                    minute: self.minute_of(index),
                    device: request["device"].as_str().unwrap().to_owned(),
                    class: request["class"].as_str().unwrap().to_owned(),
                    slot: request["slot"].as_u64().unwrap(),
                    record: request["record"].as_str().unwrap().to_owned(),
                })
            })
            .collect()
    }

    fn minute_of(&self, request: usize) -> u64 {
        self.syncs
            .iter()
            .rev()
            .find(|(first, _)| *first <= request)
            .map(|(_, minute)| *minute)
            .expect("every request comes from a sync")
    }

    /// Both installs, the relay's records and the clock as they are now.
    pub(super) fn keep(&mut self) -> Kept {
        self.clients = [None, None];
        let kept = Kept {
            installs: [
                self.installs[ALICE].copy_with_keychain(),
                self.installs[BOB].copy_with_keychain(),
            ],
            filed: self.relays.outer.cohort_store_filed(),
            at: self.relays.clock.unix_seconds(),
        };
        self.put_back(&kept);
        kept
    }

    /// The world as `kept` holds it, both sides open again.
    pub(super) fn put_back(&mut self, kept: &Kept) {
        self.clients = [None, None];
        self.installs = [
            kept.installs[ALICE].copy_with_keychain(),
            kept.installs[BOB].copy_with_keychain(),
        ];
        self.relays.outer.put_back_cohort_store(kept.filed.clone());
        self.relays
            .clock
            .set(UNIX_EPOCH + Duration::from_secs(kept.at));
        for side in [ALICE, BOB] {
            self.updates[side].store(0, Ordering::SeqCst);
            self.reopen(side).unwrap();
        }
    }
}

fn observe_updates(client: &Vauchi, updates: Arc<AtomicUsize>) {
    client.add_event_handler(Arc::new(move |event| {
        if matches!(event, VauchiEvent::ContactUpdated { .. }) {
            updates.fetch_add(1, Ordering::SeqCst);
        }
    }));
}
