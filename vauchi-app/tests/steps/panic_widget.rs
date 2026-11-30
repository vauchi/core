// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Step definitions for panic_widget.feature: the home-screen widget's shred
//! runs on its own install, whose app may be locked.

use cucumber::{given, then, when};
use vauchi_core_testkit::scenarios::emergency_shred::ShredDevice;

use crate::VauchiWorld;

/// The install a scenario step sets up for the widget to shred.
fn widget_device(world: &mut VauchiWorld) -> &mut ShredDevice {
    world
        .widget_shred
        .get_or_insert_with(ShredDevice::with_stored_data)
}

/// The install the widget shredded, which a Then observes; it is never made
/// here, so a Then runs only after a step that triggered the widget.
fn shredded_device(world: &VauchiWorld) -> &ShredDevice {
    world
        .widget_shred
        .as_ref()
        .expect("the panic widget was not triggered on any install")
}

#[given("I have triggered panic via the widget")]
fn triggered_panic_via_widget(world: &mut VauchiWorld) {
    widget_device(world).widget_shred();
}

#[given("the app is locked")]
fn app_is_locked(world: &mut VauchiWorld) {
    widget_device(world).lock_the_app();
}

#[when("I trigger the panic widget")]
fn trigger_panic_widget(world: &mut VauchiWorld) {
    widget_device(world).widget_shred();
}

#[then("the panic shred process should execute per emergency_shred.feature")]
fn widget_ran_the_panic_shred(world: &mut VauchiWorld) {
    let device = shredded_device(world);
    device.assert_panic_shred_sends_nothing();
    device.assert_panic_shred_needed_no_grace_period();
}

#[then("all cryptographic keys should be destroyed")]
fn widget_destroyed_every_key(world: &mut VauchiWorld) {
    shredded_device(world).assert_every_key_destroyed();
}

/// Observes the install the panic widget shredded and panics when none was:
/// privacy_compliance.feature's "Deletion is thorough" shares the phrase and
/// stays unbound until its own steps exist.
#[then("all local data should be wiped")]
fn widget_wiped_all_local_data(world: &mut VauchiWorld) {
    shredded_device(world).assert_all_local_data_wiped();
}

#[then("the widget should NOT require unlocking the app")]
fn widget_needed_no_unlock(world: &mut VauchiWorld) {
    shredded_device(world).assert_widget_needed_no_unlock();
}

#[then("panic shred should proceed immediately")]
fn panic_shred_proceeded_at_once(world: &mut VauchiWorld) {
    shredded_device(world).assert_panic_shred_needed_no_grace_period();
}

#[then("this is intentional for emergency scenarios")]
fn lock_did_not_hold_back_the_shred(world: &mut VauchiWorld) {
    shredded_device(world).assert_lock_did_not_hold_back_the_widget_shred();
}
