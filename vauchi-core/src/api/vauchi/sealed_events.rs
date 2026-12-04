// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What a sealed profile raises stays with it (vauchi/private#1503 slice 2):
//! the sealed engine has an event dispatcher of its own, which no handler in
//! front listens on, and Core writes what it heard to that profile's own
//! activity log, as the duress worker records what the real profile
//! received (ADR-080). The front learns two things only: that something
//! arrived, and that an emergency alert arrived (owner, 2026-12-04).

use std::sync::{Arc, Mutex, PoisonError};

use super::{ProfileEngine, Vauchi};
use crate::activity_log::{ActivityLogEntry, RETENTION_SECS};
use crate::api::{ActivityLogWriter, EventDispatcher, VauchiEvent};
use crate::exchange_types::EventOrigin;

/// What the sealed engine raised and Core has not yet written, each with
/// the second it was heard.
pub(super) type Heard = Arc<Mutex<Vec<(VauchiEvent, u64)>>>;

/// What arrived while the profile was sealed, as much as a locked app may
/// announce: whether anything did, and whether an emergency alert did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct ArrivalsWhileSealed {
    /// Something arrived that an open app would announce.
    pub something: bool,
    /// An emergency alert arrived.
    pub emergency_alert: bool,
}

impl Vauchi {
    /// What arrived since the last call, while sealed, that an open app
    /// would announce. Those activity entries count as announced: the
    /// unlock does not announce them again. Nothing while not sealed.
    pub fn take_arrivals_while_sealed(&mut self) -> ArrivalsWhileSealed {
        let Some(sealed) = self.sealed.as_ref() else {
            return ArrivalsWhileSealed::default();
        };
        write_heard(&self.heard_while_sealed, sealed);
        let log = sealed.storage.activity_log();
        let rows = match log
            .activity_log_prune(sealed.clock.unix_seconds(), RETENTION_SECS)
            .and_then(|_| log.claim_notifications())
        {
            Ok(rows) => rows,
            Err(error) => {
                tracing::warn!(%error, "[Seal] claiming what arrived failed");
                return ArrivalsWhileSealed::default();
            }
        };
        rows.iter()
            .filter_map(|row| serde_json::from_str(&row.payload).ok())
            .fold(ArrivalsWhileSealed::default(), |arrivals, entry| {
                sealed.announced(arrivals, &entry)
            })
    }

    /// A dispatcher for the sealed engine: what it raises is kept for Core
    /// to write, and no handler in front hears it.
    pub(super) fn dispatcher_for_the_seal(&self) -> Arc<EventDispatcher> {
        let dispatcher = Arc::new(EventDispatcher::new());
        let heard = self.heard_while_sealed.clone();
        let clock = self.foreground.clock.clone();
        dispatcher.add_handler(Arc::new(move |event| {
            heard
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push((event, clock.unix_seconds()));
        }));
        dispatcher
    }

    /// Writes what the seal heard to `real`'s activity log as it leaves the
    /// seal; an open app announces it as it would have.
    pub(super) fn write_what_the_seal_heard_to(&self, real: &ProfileEngine) {
        write_heard(&self.heard_while_sealed, real);
    }

    /// Drops what the seal heard: the profile it belonged to is wiped.
    pub(super) fn forget_what_the_seal_heard(&self) {
        self.heard_while_sealed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }
}

/// Writes `heard` to `engine`'s activity log, unannounced, each event at
/// the second it was heard: a card update's key carries that second, so a
/// retry logs nothing twice. An event whose write failed stays for the
/// next try.
pub(super) fn write_heard(heard: &Heard, engine: &ProfileEngine) {
    heard
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .retain(|(event, heard_at)| {
            let written =
                ActivityLogWriter::write(&engine.storage, std::slice::from_ref(event), *heard_at);
            if let Err(error) = &written {
                tracing::warn!(%error, "[Seal] recording what arrived failed");
            }
            written.is_err()
        });
}

impl ProfileEngine {
    /// `arrivals` with `entry` added, by the rules an open app announces
    /// by: every emergency alert, a contact added on another device and a
    /// card update when their notifications are on, never an ignored
    /// contact's update.
    fn announced(
        &self,
        arrivals: ArrivalsWhileSealed,
        entry: &ActivityLogEntry,
    ) -> ArrivalsWhileSealed {
        let announced = match entry {
            ActivityLogEntry::EmergencyAlertReceived { .. } => {
                return ArrivalsWhileSealed {
                    something: true,
                    emergency_alert: true,
                };
            }
            ActivityLogEntry::ContactAdded {
                origin: EventOrigin::Synced,
                ..
            } => self.config.contact_added_notifications,
            ActivityLogEntry::CardUpdateReceived { contact_id, .. } => {
                self.config.card_update_notifications
                    && !self
                        .storage
                        .contacts()
                        .load_contact(contact_id)
                        .ok()
                        .flatten()
                        .is_some_and(|contact| contact.is_ignored())
            }
            _ => false,
        };
        ArrivalsWhileSealed {
            something: arrivals.something || announced,
            ..arrivals
        }
    }
}
