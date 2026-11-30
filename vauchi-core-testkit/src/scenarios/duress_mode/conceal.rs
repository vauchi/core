// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A duress session reads the duress setup as not set up, and what it does
//! to that setup looks done for the session and never reaches the real one
//! (ADR-032, vauchi/private#462).

use vauchi_core::{ContactCard, Vauchi};

use super::edits::{unlock_duress, unlock_real};
use crate::scenarios::duress::DECOY_NAME;

const PIN_SET_UNDER_DURESS: &str = "999999";
const DECOY_ADDED_UNDER_DURESS: &str = "Xavier";

/// What the duress settings, the decoy list and the emergency status say.
#[derive(Debug, Clone, PartialEq)]
pub struct SetupAsRead {
    pub duress_enabled: bool,
    pub duress_branch_known: bool,
    pub decoys: Vec<String>,
    pub emergency_duress_configured: bool,
    pub emergency_broadcast_configured: bool,
    pub emergency_trusted_contacts: usize,
}

pub fn read_the_setup(vauchi: &Vauchi) -> SetupAsRead {
    let status = vauchi
        .get_emergency_wipe_status()
        .expect("emergency status");
    SetupAsRead {
        duress_enabled: vauchi.is_duress_enabled().expect("duress state"),
        duress_branch_known: vauchi.duress_unlock().expect("branch").is_some(),
        decoys: vauchi
            .list_decoy_contacts()
            .expect("decoys")
            .into_iter()
            .map(|(_, name, _)| name)
            .collect(),
        emergency_duress_configured: status.duress_configured,
        emergency_broadcast_configured: status.broadcast_configured,
        emergency_trusted_contacts: status.trusted_contact_count,
    }
}

pub fn assert_duress_pin_reads_as_not_set_up(read: &SetupAsRead) {
    assert!(
        !read.duress_enabled,
        "the duress PIN reads as set up in the session"
    );
    assert!(
        !read.duress_branch_known,
        "the session reports which way duress was set up"
    );
}

pub fn assert_decoys_not_named(read: &SetupAsRead) {
    assert!(
        read.decoys.is_empty(),
        "the session names its decoys: {:?}",
        read.decoys
    );
}

pub fn assert_emergency_status_shows_no_protection(read: &SetupAsRead) {
    assert!(
        !read.emergency_duress_configured,
        "the emergency status shows duress protection"
    );
    assert!(
        !read.emergency_broadcast_configured,
        "the emergency status shows a broadcast"
    );
    assert_eq!(
        read.emergency_trusted_contacts, 0,
        "the emergency status counts trusted contacts"
    );
}

/// What a coercer might try in the duress settings.
pub fn change_the_setup(vauchi: &mut Vauchi) {
    vauchi
        .setup_duress_pin_with_biometric_unlock(PIN_SET_UNDER_DURESS)
        .expect("a duress change looks like it worked");
    vauchi
        .add_decoy_contact(
            "decoy-x",
            DECOY_ADDED_UNDER_DURESS,
            &ContactCard::new(DECOY_ADDED_UNDER_DURESS),
        )
        .expect("adding a decoy looks like it worked");
    vauchi
        .remove_decoy_contact("decoy-dana")
        .expect("removing a decoy looks like it worked");
    vauchi
        .clear_decoy_contacts()
        .expect("clearing the decoys looks like it worked");
    vauchi
        .disable_duress()
        .expect("disabling looks like it worked");
}

pub fn assert_real_setup_unchanged(vauchi: &mut Vauchi) {
    unlock_real(vauchi);
    assert!(
        vauchi.is_duress_enabled().expect("duress state"),
        "the real duress setup was disabled from the session"
    );
    let decoys: Vec<String> = vauchi
        .list_decoy_contacts()
        .expect("decoys")
        .into_iter()
        .map(|(_, name, _)| name)
        .collect();
    assert_eq!(
        decoys,
        [DECOY_NAME],
        "the real decoys were changed from the session"
    );
}

pub fn assert_real_duress_pin_still_works(vauchi: &mut Vauchi) {
    unlock_duress(vauchi);
}

pub fn assert_pin_set_under_duress_never_stored(vauchi: &mut Vauchi) {
    unlock_real(vauchi);
    assert!(
        vauchi.authenticate(PIN_SET_UNDER_DURESS).is_err(),
        "the PIN set in the session opens the app"
    );
}

/// Set a PIN and add a decoy, as a coercer who wants to see it work might.
pub fn change_the_setup_and_the_decoys(vauchi: &mut Vauchi) {
    vauchi
        .setup_duress_pin_with_biometric_unlock(PIN_SET_UNDER_DURESS)
        .expect("a duress change looks like it worked");
    vauchi
        .add_decoy_contact(
            "decoy-x",
            DECOY_ADDED_UNDER_DURESS,
            &ContactCard::new(DECOY_ADDED_UNDER_DURESS),
        )
        .expect("adding a decoy looks like it worked");
}

pub fn assert_changes_read_back_as_done(vauchi: &Vauchi) {
    let read = read_the_setup(vauchi);
    assert!(
        read.duress_enabled,
        "the new duress PIN does not read back as set up"
    );
    assert_eq!(
        read.decoys,
        [DECOY_ADDED_UNDER_DURESS],
        "the decoy added in the session does not read back"
    );
}

pub fn assert_added_decoy_stays_out_of_the_contact_list(vauchi: &Vauchi) {
    let listed: Vec<String> = vauchi
        .list_contacts()
        .expect("contacts")
        .iter()
        .map(|contact| contact.display_name().to_string())
        .collect();
    assert_eq!(
        listed,
        [DECOY_NAME],
        "a decoy added in the session appears among the contacts"
    );
}
