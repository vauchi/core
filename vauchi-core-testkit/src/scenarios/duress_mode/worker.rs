// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Under duress the real profile keeps syncing as a background worker that
//! exposes nothing to the UI (ADR-080 points 2 and 5, vauchi/private#1117).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use vauchi_core::activity_log::RETENTION_SECS;
use vauchi_core::api::sync::DeviceSyncOrchestrator;
use vauchi_core::api::{AuthMode, DeletionChoice, Vauchi, VauchiSyncOutcome};
use vauchi_core::contact_card::{ContactField, FieldType};
use vauchi_core::exchange::{DeviceLinkQR, DeviceLinkResponder, ProximityProof};
use vauchi_core::notice::session::FAST;
use vauchi_core::sync::DeviceLinkIntent;

use crate::cohort_relay::{Met, cohort_meet};
use crate::relay_installs::{Install, Relays, sync};
use crate::signed_gateway::NOW;

pub const APP_PIN: &str = "real-pin-2468";
pub const DURESS_PIN: &str = "135791";

pub const LEAVE_AND_WIPE: DeletionChoice = DeletionChoice {
    erase_guardian_set: false,
    wipe_other_devices: true,
};

/// Alice, with an app password and a duress PIN, who met Bob in a cohort
/// exchange; both on file-backed installs, Alice unlocked with the
/// credential asked for. The duress tests in `vauchi-core/tests/it` arrange
/// their worlds from it.
pub struct World {
    pub relays: Relays,
    pub alice_install: Install,
    pub alice: Vauchi,
    pub _bob_install: Install,
    pub bob: Vauchi,
    pub met: Met,
}

pub fn world(credential: &str, expected_mode: AuthMode) -> World {
    world_on(Install::new(), credential, expected_mode)
}

/// [`world`] on an install the caller prepared.
pub fn world_on(alice_install: Install, credential: &str, expected_mode: AuthMode) -> World {
    let relays = Relays::start();
    let mut alice = alice_install.open(&relays);
    alice.create_identity("Alice").expect("identity");
    let bob_install = Install::new();
    let mut bob = bob_install.open(&relays);
    bob.create_identity("Bob").expect("identity");
    let met = cohort_meet(&alice, &bob, NOW);
    alice.setup_app_password(APP_PIN).expect("app password");
    alice
        .setup_duress_pin_with_biometric_unlock(DURESS_PIN)
        .expect("duress PIN");
    assert_eq!(
        alice.authenticate(credential).expect("unlock"),
        expected_mode,
        "the credential opened the wrong profile"
    );
    World {
        relays,
        alice_install,
        alice,
        _bob_install: bob_install,
        bob,
        met,
    }
}

pub fn duress_world() -> World {
    world(DURESS_PIN, AuthMode::Duress)
}

/// Bob shares an email with Alice and sends it: his tick becomes the
/// minute's batches, and the clock moves to the next minute.
pub fn bob_shares_an_email(bob: &mut Vauchi, alice_at_bob: &str, relays: &Relays) {
    let mut card = bob.own_card().expect("card").expect("own card");
    let field = ContactField::new(FieldType::Email, "Email", "bob@example.invalid", 0);
    let field_id = field.id().to_string();
    card.add_field(field).expect("field");
    bob.update_own_card(&card).expect("card update");
    bob.set_contact_visibility_override(alice_at_bob, &field_id, true)
        .expect("visibility");
    let mark = relays.mark();
    sync(bob);
    relays.deliver_since(mark);
}

// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: GPL-3.0-or-later

// ── What a sync puts on the wire ────────────────────────────────────────────

/// One `send` the relay's gateway decapsulated: how long its ciphertext is
/// and what is left of the request once the ciphertext, the recipient token
/// and the origin hint are set aside.
#[derive(Debug, Clone, PartialEq)]
pub struct WireMessage {
    pub ciphertext_len: usize,
    pub shape: serde_json::Value,
    pub ciphertext: String,
}

/// The `send`s the gateway took after the first `seen` inner requests.
fn sends_after(relays: &Relays, seen: usize) -> Vec<WireMessage> {
    use base64::Engine as _;
    relays
        .outer
        .ohttp_inner_requests()
        .into_iter()
        .skip(seen)
        .filter_map(|body| serde_json::from_slice::<serde_json::Value>(&body).ok())
        .filter(|request| request.get("action").and_then(|a| a.as_str()) == Some("send"))
        .map(|mut request| {
            let ciphertext = request["ciphertext"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            let ciphertext_len = base64::engine::general_purpose::STANDARD
                .decode(&ciphertext)
                .map_or(0, |bytes| bytes.len());
            for field in ["ciphertext", "recipient_id", "origin_hint"] {
                if let Some(value) = request.get_mut(field) {
                    *value = serde_json::json!("<set aside>");
                }
            }
            WireMessage {
                ciphertext_len,
                shape: request,
                ciphertext,
            }
        })
        .collect()
}

/// The cohort slot writes the gateway took after the first `seen` inner
/// requests: a write's record is its ciphertext, and the writing device's
/// routing key is set aside as the recipient token of a send was.
fn cohort_writes_after(relays: &Relays, seen: usize) -> Vec<WireMessage> {
    use base64::Engine as _;
    relays
        .outer
        .ohttp_inner_requests()
        .into_iter()
        .skip(seen)
        .filter_map(|body| serde_json::from_slice::<serde_json::Value>(&body).ok())
        .filter(|request| request.get("action").and_then(|a| a.as_str()) == Some("cohort_write"))
        .map(|mut request| {
            let ciphertext = request["record"].as_str().unwrap_or_default().to_string();
            let ciphertext_len = base64::engine::general_purpose::STANDARD
                .decode(&ciphertext)
                .map_or(0, |bytes| bytes.len());
            for field in ["record", "device"] {
                if let Some(value) = request.get_mut(field) {
                    *value = serde_json::json!("<set aside>");
                }
            }
            WireMessage {
                ciphertext_len,
                shape: request,
                ciphertext,
            }
        })
        .collect()
}

fn inner_requests_so_far(relays: &Relays) -> usize {
    relays.outer.ohttp_inner_requests().len()
}

/// What an edit and a sync did, in one mode: how many messages the sync
/// reported, what reached the relay, and what the other side then holds.
#[derive(Debug)]
pub struct EditAndSync {
    pub sent: usize,
    pub on_the_wire: Vec<WireMessage>,
    pub bob_holds_of_alice: Vec<String>,
    /// What an ordinary install holding only the mask's content reports
    /// sent for the same edit and sync.
    pub ordinary_sent: usize,
}

/// An ordinary install holding what the mask holds, Alice's name and no
/// contact, makes the same edit and sync on `relays`.
fn an_ordinary_install_s_edit_and_sync(relays: &Relays) -> usize {
    let install = Install::new();
    let mut ordinary = install.open(relays);
    ordinary.create_identity("Alice").expect("identity");
    sync(&mut ordinary);
    relays.clock.advance(Duration::from_secs(60));
    let field = ContactField::new(FieldType::Email, "Work", WORK_EMAIL, 0);
    let field_id = field.id().to_string();
    ordinary.add_own_field(field).expect("field");
    ordinary.set_own_field_public(&field_id).expect("public");
    match sync(&mut ordinary) {
        VauchiSyncOutcome::Ok { sent, .. } => sent,
        other => panic!("{other:?}"),
    }
}

fn edit_and_sync(credential: &str, expected_mode: AuthMode) -> EditAndSync {
    let mut world = world(credential, expected_mode);
    bob_shares_an_email(&mut world.bob, &world.met.a_at_b, &world.relays);
    sync(&mut world.alice);
    // A cohort device writes one tick a minute; the edit goes in the next.
    world.relays.clock.advance(Duration::from_secs(60));
    let field = ContactField::new(FieldType::Email, "Work", WORK_EMAIL, 0);
    let field_id = field.id().to_string();
    world.alice.add_own_field(field).expect("field");
    world.alice.set_own_field_public(&field_id).expect("public");

    let seen = inner_requests_so_far(&world.relays);
    let sent = match sync(&mut world.alice) {
        VauchiSyncOutcome::Ok { sent, .. } => sent,
        other => panic!("{other:?}"),
    };
    let on_the_wire = cohort_writes_after(&world.relays, seen);
    world.relays.deliver_since(seen);
    sync(&mut world.bob);
    let bob_holds_of_alice = world
        .bob
        .get_contact(&world.met.a_at_b)
        .expect("lookup")
        .expect("Alice is Bob's contact")
        .card()
        .fields()
        .iter()
        .map(|field| field.value().to_string())
        .collect();
    EditAndSync {
        sent,
        on_the_wire,
        bob_holds_of_alice,
        ordinary_sent: an_ordinary_install_s_edit_and_sync(&world.relays),
    }
}

const WORK_EMAIL: &str = "alice@work.invalid";

/// How many times each mode runs: the relay's messages vary in size from one
/// run to the next (the ciphertext of one edit spans about 70 bytes), so a
/// single pair of runs cannot say whether sizes agree.
const RUNS_PER_MODE: usize = 8;

/// The same edit and sync, repeatedly, in a normal session and in a duress one.
pub struct EditAndSyncInBothModes {
    pub real: Vec<EditAndSync>,
    pub under_duress: Vec<EditAndSync>,
}

pub fn the_same_edit_and_sync_in_both_modes() -> EditAndSyncInBothModes {
    EditAndSyncInBothModes {
        real: (0..RUNS_PER_MODE)
            .map(|_| edit_and_sync(APP_PIN, AuthMode::Normal))
            .collect(),
        under_duress: (0..RUNS_PER_MODE)
            .map(|_| edit_and_sync(DURESS_PIN, AuthMode::Duress))
            .collect(),
    }
}

fn sizes(runs: &[EditAndSync]) -> Vec<usize> {
    runs.iter()
        .flat_map(|run| run.on_the_wire.iter().map(|m| m.ciphertext_len))
        .collect()
}

fn shapes(runs: &[EditAndSync]) -> Vec<Vec<String>> {
    runs.iter()
        .map(|run| {
            let mut shapes: Vec<String> = run
                .on_the_wire
                .iter()
                .map(|m| m.shape.to_string())
                .collect();
            shapes.sort_unstable();
            shapes
        })
        .collect()
}

/// The duress sizes fall within the spread the real ones show across runs,
/// on either side, and their mean is within half that spread of the real
/// one's: a cover of another size shows as a bias, not only as an outlier.
fn assert_sizes_within_the_real_spread(real: &[usize], duress: &[usize], what: &str) {
    let (low, high) = (
        *real.iter().min().expect("real sizes"),
        *real.iter().max().expect("real sizes"),
    );
    let spread = high - low;
    for size in duress {
        assert!(
            *size + spread >= low && *size <= high + spread,
            "{what}: {size} bytes against real sizes {low} to {high}"
        );
    }
    let mean = |sizes: &[usize]| sizes.iter().sum::<usize>() / sizes.len().max(1);
    let (real_mean, duress_mean) = (mean(real), mean(duress));
    assert!(
        real_mean.abs_diff(duress_mean) <= spread / 2,
        "{what}: the mean is {duress_mean} bytes against {real_mean} for real ones"
    );
}

/// The sync reports the same messages, and the relay sees the same number
/// of requests of the same shape, whichever mode sent them: one tick of
/// fixed cohort slots (ADR-032 amendment 2026-11-30).
pub fn assert_the_sync_runs_as_in_normal_mode(both: &EditAndSyncInBothModes) {
    let one_tick = |run: &EditAndSync| {
        let of = |class: &str| {
            run.on_the_wire
                .iter()
                .filter(|m| m.shape["class"] == class)
                .count()
        };
        (of("notice"), of("content")) == (FAST.notices, FAST.contents)
            && run.on_the_wire.len() == FAST.notices + FAST.contents
    };
    for run in &both.real {
        assert_eq!(
            run.sent, 1,
            "a normal session's sync does not send the edit, so there is nothing to compare"
        );
        assert!(
            !run.on_the_wire.is_empty(),
            "the relay saw no message from the normal session's sync"
        );
        assert!(
            one_tick(run),
            "a normal session's sync wrote another number of slots than one tick"
        );
    }
    for run in &both.under_duress {
        assert_eq!(
            run.sent, run.ordinary_sent,
            "a duress session's sync reports another number of messages than an ordinary \
             install holding the mask's content"
        );
        assert!(
            one_tick(run),
            "a duress session's sync wrote another number of slots than one tick"
        );
    }
    let real_shapes = shapes(&both.real);
    let duress_shapes = shapes(&both.under_duress);
    assert_eq!(
        real_shapes[0].len(),
        duress_shapes[0].len(),
        "the relay saw another number of messages from the duress session's sync"
    );
    assert!(
        duress_shapes.iter().all(|shape| shape == &real_shapes[0]),
        "a duress sync's requests have another shape than a normal one's"
    );
}

/// What the sync sends is cover: Bob does not come to hold the field, and
/// the plain text of the field is in no message.
pub fn assert_no_real_data_reaches_bob_or_the_relay(both: &EditAndSyncInBothModes) {
    for run in &both.real {
        assert!(
            run.bob_holds_of_alice.iter().any(|v| v == WORK_EMAIL),
            "Bob does not receive the edit in a normal session, so nothing was held back"
        );
    }
    for run in &both.under_duress {
        assert!(
            !run.bob_holds_of_alice.iter().any(|v| v == WORK_EMAIL),
            "Bob received the real edit from a duress session"
        );
        for message in &run.on_the_wire {
            assert!(
                !message.ciphertext.contains(WORK_EMAIL),
                "a duress message carries the field in plain text"
            );
        }
    }
}

pub fn assert_cover_on_the_wire_has_the_real_items_size(both: &EditAndSyncInBothModes) {
    assert_sizes_within_the_real_spread(
        &sizes(&both.real),
        &sizes(&both.under_duress),
        "a duress message is of another size than the real one it stands for",
    );
    let real_ciphertexts: Vec<&String> = both
        .real
        .iter()
        .flat_map(|run| run.on_the_wire.iter().map(|m| &m.ciphertext))
        .collect();
    for run in &both.under_duress {
        for message in &run.on_the_wire {
            assert!(
                !real_ciphertexts.contains(&&message.ciphertext),
                "the duress ciphertext is the real one"
            );
        }
    }
}

// ── The same on the owner's other device ────────────────────────────────────

/// Alice's phone and tablet, linked through the relay.
fn phone_and_tablet(credential: &str, expected_mode: AuthMode) -> PhoneInDuress {
    let relays = Relays::start();
    let phone_install = Install::new();
    let mut phone = phone_install.open(&relays);
    phone.create_identity("Alice").expect("identity");
    let tablet_install = Install::new();
    let mut tablet = tablet_install.open(&relays);
    link_tablet(&phone, &mut tablet);
    phone.setup_app_password(APP_PIN).expect("app password");
    phone
        .setup_duress_pin_with_biometric_unlock(DURESS_PIN)
        .expect("duress PIN");
    assert_eq!(
        phone.authenticate(credential).expect("unlock"),
        expected_mode,
        "the credential opened the wrong profile"
    );
    PhoneInDuress {
        relays,
        phone_install,
        phone,
        _tablet_install: tablet_install,
        tablet,
    }
}

/// What reached the relay for the tablet, and what the tablet then holds.
#[derive(Debug)]
pub struct DeviceSync {
    pub on_the_wire: Vec<WireMessage>,
    pub tablet_holds: Vec<String>,
}

fn edit_and_sync_to_the_tablet(credential: &str, expected_mode: AuthMode) -> DeviceSync {
    let mut alice = phone_and_tablet(credential, expected_mode);
    alice
        .phone
        .add_own_field(ContactField::new(
            FieldType::Phone,
            "Phone",
            DEVICE_PHONE,
            0,
        ))
        .expect("field");
    // The real journal is out of a duress session's reach: the real profile
    // comes back, journals what the session's edits owe, and syncs.
    if expected_mode == AuthMode::Duress {
        assert_eq!(
            alice.phone.authenticate(APP_PIN).expect("unlock"),
            AuthMode::Normal,
            "the real profile did not come back"
        );
    }
    let seen = inner_requests_so_far(&alice.relays);
    sync(&mut alice.phone);
    let on_the_wire = sends_after(&alice.relays, seen);
    sync(&mut alice.tablet);
    let tablet_holds = alice
        .tablet
        .own_card()
        .expect("card")
        .expect("the tablet's own card")
        .fields()
        .iter()
        .map(|field| field.value().to_string())
        .collect();
    DeviceSync {
        on_the_wire,
        tablet_holds,
    }
}

const DEVICE_PHONE: &str = "+41 79 000 11 22";

pub struct DeviceSyncInBothModes {
    pub real: Vec<DeviceSync>,
    pub under_duress: Vec<DeviceSync>,
}

pub fn the_same_edit_reaches_the_tablet_in_both_modes() -> DeviceSyncInBothModes {
    DeviceSyncInBothModes {
        real: (0..RUNS_PER_MODE)
            .map(|_| edit_and_sync_to_the_tablet(APP_PIN, AuthMode::Normal))
            .collect(),
        under_duress: (0..RUNS_PER_MODE)
            .map(|_| edit_and_sync_to_the_tablet(DURESS_PIN, AuthMode::Duress))
            .collect(),
    }
}

fn device_sizes(runs: &[DeviceSync]) -> Vec<usize> {
    runs.iter()
        .flat_map(|run| run.on_the_wire.iter().map(|m| m.ciphertext_len))
        .collect()
}

fn device_shapes(runs: &[DeviceSync]) -> Vec<Vec<String>> {
    runs.iter()
        .map(|run| {
            let mut shapes: Vec<String> = run
                .on_the_wire
                .iter()
                .map(|m| m.shape.to_string())
                .collect();
            shapes.sort_unstable();
            shapes
        })
        .collect()
}

/// The relay sees as many messages of the same shape and of sizes within
/// the real ones' spread for a duress edit as for a real one, and the
/// tablet applies nothing of it.
pub fn assert_cover_for_the_other_device_matches_the_real_item_on_the_wire(
    both: &DeviceSyncInBothModes,
) {
    let real_shapes = device_shapes(&both.real);
    assert!(
        real_shapes.iter().all(|shape| !shape.is_empty()),
        "the relay saw nothing of the real edit, so there is nothing to compare"
    );
    let duress_shapes = device_shapes(&both.under_duress);
    assert!(
        duress_shapes
            .iter()
            .all(|shape| shape.len() == real_shapes[0].len()),
        "the relay saw another number of messages for the duress edit"
    );
    assert!(
        duress_shapes.iter().all(|shape| shape == &real_shapes[0]),
        "a cover message differs from the real one outside its ciphertext"
    );
    assert_sizes_within_the_real_spread(
        &device_sizes(&both.real),
        &device_sizes(&both.under_duress),
        "a cover message is of another size than the real one",
    );
    for run in &both.real {
        assert!(
            run.tablet_holds.iter().any(|v| v == DEVICE_PHONE),
            "the tablet does not receive a real edit, so nothing was held back"
        );
    }
    for run in &both.under_duress {
        assert!(
            !run.tablet_holds.iter().any(|v| v == DEVICE_PHONE),
            "the tablet applied a cover item as a real edit"
        );
    }
}

// ── A real update arriving under duress ─────────────────────────────────────

/// What a real update received under duress left behind.
pub struct UpdateUnderDuress {
    pub foreground_events: Vec<String>,
    pub real_unlock: AuthMode,
    pub real_card_values: Vec<String>,
    pub categories_logged_for_bob: Vec<String>,
    pub notifications_claimed: usize,
}

pub fn a_real_update_arrives_under_duress() -> UpdateUnderDuress {
    let mut world = duress_world();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    world.alice.events().add_handler(Arc::new(move |event| {
        sink.lock().expect("events").push(format!("{event:?}"))
    }));

    bob_shares_an_email(&mut world.bob, &world.met.a_at_b, &world.relays);
    sync(&mut world.alice);
    drop(world.alice);

    let foreground_events = seen.lock().expect("events").clone();
    let mut real = world.alice_install.open(&world.relays);
    let real_unlock = real.authenticate(APP_PIN).expect("real unlock");
    let real_card_values = real
        .get_contact(&world.met.b_at_a)
        .expect("lookup")
        .expect("Bob is a contact")
        .card()
        .fields()
        .iter()
        .map(|field| field.value().to_string())
        .collect();
    let log = real.storage().activity_log();
    let mut categories_logged_for_bob: Vec<String> = log
        .activity_log_query_recent(NOW, RETENTION_SECS)
        .expect("activity log")
        .into_iter()
        .filter(|row| row.contact_id.as_deref() == Some(world.met.b_at_a.as_str()))
        .map(|row| row.category)
        .collect();
    categories_logged_for_bob.sort();
    UpdateUnderDuress {
        foreground_events,
        real_unlock,
        real_card_values,
        categories_logged_for_bob,
        notifications_claimed: log.claim_notifications().expect("claims").len(),
    }
}

pub fn assert_no_notification_was_shown(update: &UpdateUnderDuress) {
    assert!(
        update.foreground_events.is_empty(),
        "the foreground saw events: {:?}",
        update.foreground_events
    );
    assert_eq!(
        update.notifications_claimed, 0,
        "a notification was claimed for the update"
    );
}

pub fn assert_the_update_was_processed_silently(update: &UpdateUnderDuress) {
    assert_eq!(
        update.real_card_values,
        ["bob@example.invalid"],
        "the worker did not apply the update to the real profile"
    );
    assert!(
        update.foreground_events.is_empty(),
        "the update reached the foreground: {:?}",
        update.foreground_events
    );
}

pub fn assert_the_update_is_visible_in_real_mode(update: &UpdateUnderDuress) {
    assert_eq!(
        update.real_unlock,
        AuthMode::Normal,
        "the real credential did not open the real profile"
    );
    // Cohort ticks write fixed slots, not one message per contact, so no
    // per-message delivery is recorded (ADR-057, private#1375).
    assert_eq!(
        update.categories_logged_for_bob,
        ["card_update_received"],
        "the real activity log does not show the update"
    );
}

// ── Leaving Vauchi from another device ──────────────────────────────────────

/// Links a fresh install to `phone`'s identity the way the app does when
/// the phone holds nothing to carry over.
pub fn link_tablet(phone: &Vauchi, tablet: &mut Vauchi) {
    link(phone, tablet, None, "Tablet");
}

/// [`link_tablet`] for a device named `name`: a phone refuses a second
/// active device under a name it already lists.
pub fn link_device_named(phone: &Vauchi, device: &mut Vauchi, name: &str) {
    link(phone, device, None, name);
}

/// Links a fresh install to `phone`'s identity with the phone's contacts
/// and own card in the link response, as the app links a phone that holds
/// some (private#658).
pub fn link_tablet_with_the_phone_s_state(phone: &Vauchi, tablet: &mut Vauchi) {
    let identity = phone.identity().expect("identity");
    let registry = phone
        .storage()
        .device()
        .load_device_registry_if_own(identity)
        .expect("registry")
        .expect("the phone's registry");
    let state =
        DeviceSyncOrchestrator::new(phone.storage(), identity.create_device_info(NOW), registry)
            .create_full_sync_payload(DeviceLinkIntent::AddDevice)
            .expect("the phone's state")
            .to_json();
    link_tablet_with_state(phone, tablet, &state);
}

/// Links a fresh install to `phone`'s identity with `state` as the link
/// response's snapshot, taken from the phone at some earlier moment.
pub fn link_tablet_with_state(phone: &Vauchi, tablet: &mut Vauchi, state: &str) {
    link(phone, tablet, Some(state), "Tablet");
}

fn link(phone: &Vauchi, tablet: &mut Vauchi, state: Option<&str>, name: &str) {
    let initiator = phone.device_link_initiator().expect("initiator");
    let qr = DeviceLinkQR::from_data_string(&initiator.qr().to_data_string()).expect("qr");
    let mut responder = DeviceLinkResponder::from_qr(qr, name.into(), NOW).expect("responder");
    let encrypted_request = responder.create_request(NOW).expect("request");
    let (confirmation, request) = initiator
        .prepare_confirmation(&encrypted_request)
        .expect("confirmation");
    let proof = ProximityProof::manual_confirmation(
        initiator.qr().link_key(),
        &confirmation.confirmation_code,
        NOW,
    );
    let (encrypted_response, registry, _tablet_info) = match state {
        Some(state) => initiator.confirm_link_with_sync(&request, state, &proof, NOW),
        None => initiator.confirm_link(&request, &proof, NOW),
    }
    .expect("the phone confirms the link");
    DeviceSyncOrchestrator::persist_device_registry_change(
        phone.storage(),
        phone.identity().expect("identity"),
        &registry,
        NOW,
    )
    .expect("the registry is saved");
    let response = responder
        .process_response(&encrypted_response)
        .expect("response");
    tablet
        .adopt_device_link_response(&response, name.into())
        .expect("the tablet adopts the link");
}

/// Alice's phone, unlocked in duress, and her linked tablet.
pub struct PhoneInDuress {
    relays: Relays,
    phone_install: Install,
    phone: Vauchi,
    _tablet_install: Install,
    tablet: Vauchi,
}

pub fn phone_in_duress_with_a_linked_tablet() -> PhoneInDuress {
    phone_and_tablet(DURESS_PIN, AuthMode::Duress)
}

/// What a wipe from the tablet left on the phone.
pub struct AfterAWipeFromTheTablet {
    pub app_told_it_was_wiped: bool,
    pub foreground_holds_an_identity: bool,
    pub profile_directory_on_disk: bool,
    pub reopened_install_holds_an_identity: bool,
}

pub fn leave_vauchi_on_the_tablet_and_wipe(alice: PhoneInDuress) -> AfterAWipeFromTheTablet {
    let PhoneInDuress {
        relays,
        phone_install,
        mut phone,
        mut tablet,
        ..
    } = alice;

    tablet
        .schedule_identity_deletion(LEAVE_AND_WIPE)
        .expect("the tablet schedules the deletion");
    let before = relays.mark();
    assert!(
        tablet
            .tell_other_devices_to_wipe()
            .expect("the tablet tells the others"),
        "the tablet did not send the wipe"
    );
    relays.deliver_since(before);
    sync(&mut phone);

    let app_told_it_was_wiped = phone.was_wiped_by_another_device();
    let foreground_holds_an_identity = phone.has_identity();
    drop(phone);
    // Read before the reopen, which creates the directory again.
    let profile_directory_on_disk = phone_install.dir.path().exists();
    AfterAWipeFromTheTablet {
        app_told_it_was_wiped,
        foreground_holds_an_identity,
        profile_directory_on_disk,
        reopened_install_holds_an_identity: phone_install.open(&relays).has_identity(),
    }
}

pub fn assert_the_real_profile_in_the_background_applied_the_wipe(after: &AfterAWipeFromTheTablet) {
    assert!(
        after.app_told_it_was_wiped,
        "the background worker did not apply the wipe, or the app was not told"
    );
}

pub fn assert_every_profile_on_the_device_was_destroyed(after: &AfterAWipeFromTheTablet) {
    assert!(
        !after.foreground_holds_an_identity,
        "the foreground still holds an identity after the wipe"
    );
    assert!(
        !after.profile_directory_on_disk,
        "the profile directory is still on disk after the wipe"
    );
    assert!(
        !after.reopened_install_holds_an_identity,
        "the install holds an identity once opened again"
    );
}
