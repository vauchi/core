// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Steps of duress_mode.feature that sync through a relay: what a duress
//! session sends, what the real profile receives behind it, and a wipe from
//! another device (vauchi/private#1448).
//!
//! The profile in the world is in memory and has no relay, so these steps
//! run their own installs, set up as the scenario's Given says: Alice with
//! an app password and a duress PIN, unlocked with the duress credential.

use cucumber::{given, then, when};
use vauchi_core_testkit::scenarios::duress_mode::{cover, worker};

use crate::VauchiWorld;

// ── The sync ────────────────────────────────────────────────────────────────

#[when("the app syncs")]
fn the_app_syncs(world: &mut VauchiWorld) {
    world.duress.sent = Some(worker::the_same_edit_and_sync_in_both_modes());
    world.duress.device_sync = Some(worker::the_same_edit_reaches_the_tablet_in_both_modes());
    world.duress.journaled = Some(cover::the_same_edits_in_both_modes());
}

fn synced(world: &VauchiWorld) -> &worker::EditAndSyncInBothModes {
    world.duress.sent.as_ref().expect("the app did not sync")
}

fn journaled(world: &VauchiWorld) -> &cover::JournaledAfterTheSameEdits {
    world
        .duress
        .journaled
        .as_ref()
        .expect("the app did not sync")
}

#[then("the sync should run as it does in normal mode")]
fn sync_runs_as_in_normal_mode(world: &mut VauchiWorld) {
    worker::assert_the_sync_runs_as_in_normal_mode(synced(world));
}

#[then("no real contact data should be synced")]
fn no_real_data_synced(world: &mut VauchiWorld) {
    worker::assert_no_real_data_reaches_bob_or_the_relay(synced(world));
    cover::assert_nothing_real_is_journaled(journaled(world));
}

#[then("what it sends should be cover items of the real items' lengths")]
fn sends_cover_of_the_real_lengths(world: &mut VauchiWorld) {
    worker::assert_cover_on_the_wire_has_the_real_items_size(synced(world));
    cover::assert_cover_has_the_real_items_lengths(journaled(world));
}

#[then("the other device should treat a cover item as nothing")]
fn other_device_treats_cover_as_nothing(world: &mut VauchiWorld) {
    let device_sync = world
        .duress
        .device_sync
        .as_ref()
        .expect("the app did not sync");
    worker::assert_cover_for_the_other_device_matches_the_real_item_on_the_wire(device_sync);
    cover::assert_a_received_cover_item_changes_nothing();
}

// ── A real update arriving ──────────────────────────────────────────────────

#[given("a real update arrives in the background")]
fn a_real_update_arrives(world: &mut VauchiWorld) {
    world.duress.update = Some(Box::new(worker::a_real_update_arrives_under_duress()));
}

fn update(world: &VauchiWorld) -> &worker::UpdateUnderDuress {
    world
        .duress
        .update
        .as_deref()
        .expect("no real update arrived")
}

#[then("no notification should be shown")]
fn no_notification_shown(world: &mut VauchiWorld) {
    worker::assert_no_notification_was_shown(update(world));
}

#[then("the update should be processed silently")]
fn update_processed_silently(world: &mut VauchiWorld) {
    worker::assert_the_update_was_processed_silently(update(world));
}

#[then("it will be visible in real mode later")]
fn update_visible_in_real_mode(world: &mut VauchiWorld) {
    worker::assert_the_update_is_visible_in_real_mode(update(world));
}

// ── A wipe from another device ──────────────────────────────────────────────

#[given("I am in duress mode on this device")]
fn in_duress_mode_on_this_device(world: &mut VauchiWorld) {
    world.duress.phone = Some(Box::new(worker::phone_in_duress_with_a_linked_tablet()));
}

#[when("I leave Vauchi on another of my devices and choose to wipe my other devices")]
fn leave_vauchi_on_the_tablet(world: &mut VauchiWorld) {
    let phone = world.duress.phone.take().expect("no phone in duress mode");
    world.duress.after_wipe = Some(worker::leave_vauchi_on_the_tablet_and_wipe(*phone));
}

#[then("the real profile running in the background should apply the wipe")]
fn background_profile_applies_the_wipe(world: &mut VauchiWorld) {
    let after = world
        .duress
        .after_wipe
        .as_ref()
        .expect("no wipe was asked for");
    worker::assert_the_real_profile_in_the_background_applied_the_wipe(after);
}

#[then("every profile on this device should be destroyed")]
fn every_profile_destroyed(world: &mut VauchiWorld) {
    let after = world
        .duress
        .after_wipe
        .as_ref()
        .expect("no wipe was asked for");
    worker::assert_every_profile_on_the_device_was_destroyed(after);
}
