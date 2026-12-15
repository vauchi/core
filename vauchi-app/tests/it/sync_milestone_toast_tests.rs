// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! "First update received" and "first outbound sent" are toasted once, for
//! the first card that changes what the other side holds, not for the
//! first sync after a meeting, which carries each side's card as the
//! exchange gave it (vauchi/private#848, owner 2026-12-15). The syncs are
//! real cohort syncs over the mock relays, so the path from sync to toast
//! is the one a phone runs.

#![cfg(all(feature = "network-http", feature = "testing"))]

use std::time::{Duration, Instant};

use vauchi_app::i18n::{Locale, get_string};
use vauchi_app::ui::{AppEngine, UserAction, WorkflowEngine};
use vauchi_core::api::Vauchi;
use vauchi_core::card::{ContactField, FieldType};
use vauchi_core::clock::Clock as _;
use vauchi_core::{AhaMomentType, Command, Event};

use vauchi_core_testkit::cohort_relay::cohort_meet;
use vauchi_core_testkit::relay_installs::{Install, Relays, sync};

const ROUNDS: usize = 4;
const PIN: &str = "correct-horse-milestone-848";
const UPDATE_RECEIVED: &str = "first_update_received";
const OUTBOUND_SENT: &str = "first_outbound_sent";

/// Whose card changes.
#[derive(Debug, Clone, Copy)]
enum Editor {
    Alice,
    Bob,
    Carol,
}

/// A contact Alice met: their engine and the ids each side keeps.
struct Peer {
    vauchi: Vauchi,
    alice_at_peer: String,
    peer_at_alice: String,
}

/// Alice's app on her install and her contacts' engines, met on the same
/// relays, her profile opened again by the app as after a restart.
struct Met {
    relays: Relays,
    _installs: Vec<Install>,
    alice: AppEngine,
    peers: Vec<Peer>,
}

/// Alice met each of `names`; her profile secured by `secure` before her
/// app opens it.
fn met_with(names: &[&str], secure: impl FnOnce(&mut Vauchi)) -> Met {
    let relays = Relays::start();
    let installs: Vec<_> = (0..=names.len()).map(|_| Install::new()).collect();
    let mut alice = installs[0].open(&relays);
    alice.create_identity("Alice").unwrap();
    let peers = names
        .iter()
        .zip(&installs[1..])
        .map(|(name, install)| {
            let mut vauchi = install.open(&relays);
            vauchi.create_identity(name).unwrap();
            let met = cohort_meet(&alice, &vauchi, relays.clock.unix_seconds());
            Peer {
                vauchi,
                alice_at_peer: met.a_at_b,
                peer_at_alice: met.b_at_a,
            }
        })
        .collect();
    secure(&mut alice);
    drop(alice);
    let alice = AppEngine::new(installs[0].open(&relays));
    Met {
        relays,
        _installs: installs,
        alice,
        peers,
    }
}

fn met(secure: impl FnOnce(&mut Vauchi)) -> Met {
    met_with(&["Bob"], secure)
}

/// The toast a milestone shows when it carries no name, as the locale
/// words it.
fn milestone_toast(milestone: &str) -> String {
    let title = get_string(Locale::ENGLISH, &format!("aha.{milestone}.title"));
    let message = get_string(Locale::ENGLISH, &format!("aha.{milestone}.message"));
    format!("{title} {message}")
}

fn times_toasted(toasts: &[String], milestone: &str) -> usize {
    let wanted = milestone_toast(milestone);
    toasts.iter().filter(|toast| **toast == wanted).count()
}

/// Shows `peer` one field of `owner`'s card holding `value`: the field is
/// added the first time, its value changed after that.
fn show(owner: &Vauchi, peer: &str, value: &str, now: u64) {
    let mut card = owner.own_card().unwrap().unwrap();
    let Some(id) = card.fields().first().map(|field| field.id().to_owned()) else {
        let field = ContactField::new(FieldType::Email, "Email", value, now);
        let id = field.id().to_owned();
        card.add_field(field).unwrap();
        owner.update_own_card(&card).unwrap();
        owner
            .set_contact_visibility_override(peer, &id, true)
            .unwrap();
        return;
    };
    card.update_field_value(&id, value, now).unwrap();
    owner.update_own_card(&card).unwrap();
}

fn value_number(editor: Editor, n: usize) -> String {
    format!("{editor:?}-{n}@example.invalid")
}

impl Met {
    fn peer(&self, editor: Editor) -> &Peer {
        match editor {
            Editor::Alice | Editor::Bob => &self.peers[0],
            Editor::Carol => &self.peers[1],
        }
    }

    /// `editor` changes the field the other side sees to its `n`th value,
    /// then everyone runs [`ROUNDS`] rounds: the toasts Alice's app showed.
    fn update(&mut self, editor: Editor, n: usize) -> Vec<String> {
        let value = value_number(editor, n);
        let now = self.relays.clock.unix_seconds();
        let peer = self.peer(editor);
        match editor {
            Editor::Alice => show(self.alice.vauchi(), &peer.peer_at_alice, &value, now),
            Editor::Bob | Editor::Carol => show(&peer.vauchi, &peer.alice_at_peer, &value, now),
        }
        self.wakeups(ROUNDS)
    }

    /// What the other side sees of `editor`'s card.
    fn seen(&self, editor: Editor) -> Vec<String> {
        let peer = self.peer(editor);
        let contact = match editor {
            Editor::Alice => peer.vauchi.get_contact(&peer.alice_at_peer),
            Editor::Bob | Editor::Carol => self.alice.vauchi().get_contact(&peer.peer_at_alice),
        };
        let contact = contact.unwrap().expect("the contact is known");
        contact
            .card()
            .fields()
            .iter()
            .map(|field| field.value().to_owned())
            .collect()
    }

    /// Each round Alice's contacts sync, then her app wakes and syncs; the
    /// writes of each are served in the minute they were made. Returns the
    /// toasts Alice's app showed over all rounds.
    fn wakeups(&mut self, rounds: usize) -> Vec<String> {
        let mut toasts = Vec::new();
        for _ in 0..rounds {
            for index in 0..self.peers.len() {
                let mark = self.relays.mark();
                sync(&mut self.peers[index].vauchi);
                self.serve_since(mark);
            }
            self.alice
                .vauchi_mut()
                .set_next_sync_allowed(Instant::now());
            let mark = self.relays.mark();
            let commands = self.alice.dispatch(Event::WakeupFired).unwrap();
            self.serve_since(mark);
            toasts.extend(commands.into_iter().filter_map(|command| match command {
                Command::ShowToast { toast } => Some(toast.message),
                _ => None,
            }));
        }
        toasts
    }

    fn serve_since(&self, mark: usize) {
        match self.relays.mark() == mark {
            true => self.relays.clock.advance(Duration::from_secs(60)),
            false => self.relays.deliver_since(mark),
        }
    }

    fn unlock(&mut self) {
        let typed = UserAction::TextChanged {
            component_id: "pin".into(),
            value: PIN.into(),
        };
        let pressed = UserAction::ActionPressed {
            action_id: "unlock".into(),
        };
        for action in [typed, pressed] {
            let _ = self.alice.handle_action(action);
        }
    }
}

/// The syncs after the meeting, then `editor`'s first and second edit
/// synced: how often Alice's app toasted `milestone` in each, and what the
/// other side saw of the editor's card after each.
fn toasted_after_the_meeting(editor: Editor, milestone: &str) -> [(usize, Vec<String>); 3] {
    let mut met = met(|_| {});
    let after_the_meeting = met.wakeups(ROUNDS);
    let seen_after_the_meeting = met.seen(editor);
    let first = met.update(editor, 1);
    let seen_first = met.seen(editor);
    let second = met.update(editor, 2);
    [
        (
            times_toasted(&after_the_meeting, milestone),
            seen_after_the_meeting,
        ),
        (times_toasted(&first, milestone), seen_first),
        (times_toasted(&second, milestone), met.seen(editor)),
    ]
}

/// The first sync after the meeting brings Bob's card as the exchange gave
/// it, and toasts nothing; his first edit does, once.
// @internal
#[test]
fn a_contacts_first_edit_toasts_update_received_once_and_the_meeting_does_not() {
    assert_eq!(
        toasted_after_the_meeting(Editor::Bob, UPDATE_RECEIVED),
        [
            (0, vec![]),
            (1, vec![value_number(Editor::Bob, 1)]),
            (0, vec![value_number(Editor::Bob, 2)]),
        ]
    );
}

/// The first sync after the meeting sends Alice's card as the exchange
/// gave it, and toasts nothing; the sync delivering her first edit does,
/// once.
// @internal
#[test]
fn this_devices_first_edit_toasts_update_sent_once_and_the_meeting_does_not() {
    assert_eq!(
        toasted_after_the_meeting(Editor::Alice, OUTBOUND_SENT),
        [
            (0, vec![]),
            (1, vec![value_number(Editor::Alice, 1)]),
            (0, vec![value_number(Editor::Alice, 2)]),
        ]
    );
}

/// An edit Bob made between the meeting and the first sync shows Alice a
/// field the exchange did not give her: that first sync is an update.
// @internal
#[test]
fn an_edit_before_the_first_sync_after_the_meeting_toasts_update_received() {
    let mut met = met(|_| {});

    let first = met.update(Editor::Bob, 1);

    assert_eq!(
        (
            times_toasted(&first, UPDATE_RECEIVED),
            met.seen(Editor::Bob)
        ),
        (1, vec![value_number(Editor::Bob, 1)])
    );
}

fn set_bio(owner: &Vauchi, bio: &str) {
    let mut card = owner.own_card().unwrap().unwrap();
    card.set_bio(bio).unwrap();
    owner.update_own_card(&card).unwrap();
}

fn bio_of(contact: Option<vauchi_core::Contact>) -> Option<String> {
    let contact = contact.expect("the contact is known");
    contact.card().bio().map(str::to_owned)
}

/// No screen shows a contact's bio, so a bio-only edit is no update on
/// either side: the bio arrives, neither milestone is spent, and the first
/// field edit after it is toasted.
// @internal
#[test]
fn a_bio_only_edit_toasts_neither_milestone() {
    let mut met = met(|_| {});
    met.wakeups(ROUNDS);

    set_bio(&met.peers[0].vauchi, "Bob-bio");
    let bob_bio = met.wakeups(ROUNDS);
    set_bio(met.alice.vauchi(), "Alice-bio");
    let alice_bio = met.wakeups(ROUNDS);
    let peer = &met.peers[0];
    let bios = (
        bio_of(met.alice.vauchi().get_contact(&peer.peer_at_alice).unwrap()),
        bio_of(peer.vauchi.get_contact(&peer.alice_at_peer).unwrap()),
    );
    let bob_field = met.update(Editor::Bob, 1);
    let alice_field = met.update(Editor::Alice, 1);

    let toasted = |toasts: &[String]| {
        [UPDATE_RECEIVED, OUTBOUND_SENT].map(|milestone| times_toasted(toasts, milestone))
    };
    assert_eq!(
        (
            toasted(&bob_bio),
            toasted(&alice_bio),
            bios,
            toasted(&bob_field),
            toasted(&alice_field),
        ),
        (
            [0, 0],
            [0, 0],
            (Some("Bob-bio".to_owned()), Some("Alice-bio".to_owned())),
            [1, 0],
            [0, 1],
        )
    );
}

/// The milestone is once per profile: after Carol's first edit is toasted,
/// Bob's first edit is not, and meeting either toasts nothing.
// @internal
#[test]
fn update_received_is_toasted_once_per_profile_not_per_contact() {
    let mut met = met_with(&["Bob", "Carol"], |_| {});

    let after_the_meetings = met.wakeups(ROUNDS);
    let carol = met.update(Editor::Carol, 1);
    let bob = met.update(Editor::Bob, 1);

    assert_eq!(
        (
            times_toasted(&after_the_meetings, UPDATE_RECEIVED),
            times_toasted(&carol, UPDATE_RECEIVED),
            times_toasted(&bob, UPDATE_RECEIVED),
            met.seen(Editor::Bob),
        ),
        (0, 1, 0, vec![value_number(Editor::Bob, 1)])
    );
}

/// Today's behaviour, not the wanted one (vauchi/private#1653): the
/// milestone a sync raises while the profile is sealed is spent in the
/// sealed engine, whose events no toast hears, so it is toasted neither
/// during the lock nor after the unlock.
// @internal
#[test]
fn today_a_first_update_received_while_sealed_is_never_toasted() {
    let mut met = met(|alice| alice.setup_app_password(PIN).unwrap());
    let sealed = met.alice.vauchi().is_sealed();

    let while_sealed = met.update(Editor::Bob, 1);
    met.unlock();
    let opened = !met.alice.vauchi().is_sealed();
    let seen_first = met.seen(Editor::Bob);
    let after_the_unlock = met.update(Editor::Bob, 2);

    assert_eq!(
        (
            sealed,
            times_toasted(&while_sealed, UPDATE_RECEIVED),
            opened,
            seen_first,
            times_toasted(&after_the_unlock, UPDATE_RECEIVED),
            met.seen(Editor::Bob),
            met.alice
                .vauchi()
                .has_seen_aha_moment(AhaMomentType::FirstUpdateReceived)
                .unwrap(),
        ),
        (
            true,
            0,
            true,
            vec![value_number(Editor::Bob, 1)],
            0,
            vec![value_number(Editor::Bob, 2)],
            true,
        ),
        "toasts while sealed: {while_sealed:?}; after the unlock: {after_the_unlock:?}"
    );
}
