// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The assertions behind the duress edit, concealment and decoy-use steps
//! fail when the behaviour they name is missing (CC-27).

mod common;

use common::assert_refuses_with;
use vauchi_core::{Contact, ContactCard, SymmetricKey, Vauchi};
use vauchi_core_testkit::scenarios::duress::{self, DECOY_NAME};
use vauchi_core_testkit::scenarios::duress_mode::conceal::{self, SetupAsRead};
use vauchi_core_testkit::scenarios::duress_mode::decoy_use;
use vauchi_core_testkit::scenarios::duress_mode::edits::{self, Footprint};

fn alice_with_duress() -> Vauchi {
    let mut vauchi = Vauchi::in_memory().unwrap();
    vauchi.create_identity("Alice").unwrap();
    duress::configure(&mut vauchi);
    vauchi
}

fn in_duress() -> (Vauchi, Footprint) {
    let mut vauchi = alice_with_duress();
    let before = Footprint::of(&vauchi);
    duress::unlock(&mut vauchi);
    (vauchi, before)
}

// @internal
#[test]
fn the_real_profile_is_unchanged_until_one_property_moves() {
    let mut vauchi = alice_with_duress();
    let before = Footprint::of(&vauchi);
    edits::assert_real_profile_unchanged(&before, &vauchi);

    vauchi.update_display_name("Mallory").unwrap();
    assert_refuses_with(
        || edits::assert_real_profile_unchanged(&before, &vauchi),
        "the real card was renamed",
    );
    vauchi.update_display_name("Alice").unwrap();

    vauchi
        .add_contact(Contact::from_exchange(
            [4u8; 32],
            ContactCard::new("Newcomer"),
            SymmetricKey::generate(),
            0,
        ))
        .unwrap();
    assert_refuses_with(
        || edits::assert_real_profile_unchanged(&before, &vauchi),
        "the real contacts changed",
    );
}

// @internal
#[test]
fn the_real_vocabulary_is_unchanged_until_a_group_a_tag_or_a_place_appears() {
    type Change = fn(&Vauchi);
    let moved: [(&str, Change); 3] = [
        ("the real groups changed", |v| {
            v.create_group("Work").unwrap();
        }),
        ("the real tags changed", |v| {
            v.create_tag("books").unwrap();
        }),
        ("the real places changed", |v| {
            v.create_named_place("Bern", 46.9, 7.4).unwrap();
        }),
    ];
    for (message, change) in moved {
        let vauchi = alice_with_duress();
        let before = Footprint::of(&vauchi);
        edits::assert_real_profile_unchanged(&before, &vauchi);
        change(&vauchi);
        assert_refuses_with(
            || edits::assert_real_profile_unchanged(&before, &vauchi),
            message,
        );
    }
}

// @internal
#[test]
fn a_duress_session_is_not_taken_for_the_real_identity() {
    let (vauchi, before) = in_duress();
    assert_refuses_with(
        || edits::assert_real_profile_unchanged(&before, &vauchi),
        "the real identity is not the one that was in front before",
    );
}

// @internal
#[test]
fn an_edit_that_did_not_survive_a_second_unlock_is_named() {
    let (mut vauchi, _) = in_duress();
    vauchi.update_display_name("Dana Keller").unwrap();
    edits::assert_edit_survives_a_second_unlock(&mut vauchi, "Dana Keller");

    let (mut forgotten, _) = in_duress();
    assert_refuses_with(
        || edits::assert_edit_survives_a_second_unlock(&mut forgotten, "Dana Keller"),
        "an edit that vanished would give duress mode away",
    );
}

// @internal
#[test]
fn an_edit_that_reached_the_real_card_is_named() {
    let (mut vauchi, before) = in_duress();
    vauchi.update_display_name("Dana Keller").unwrap();
    edits::assert_real_card_untouched_by_the_edit(&mut vauchi, &before, "Dana Keller");

    let mut leaking = alice_with_duress();
    let mut card = leaking.own_card().unwrap().unwrap();
    card.set_display_name("Dana Keller").unwrap();
    leaking.update_own_card(&card).unwrap();
    let after_leak = Footprint::of(&leaking);
    assert_refuses_with(
        || edits::assert_real_card_untouched_by_the_edit(&mut leaking, &after_leak, "Dana Keller"),
        "the duress edit reached the real card",
    );
}

// @internal
#[test]
fn what_outlives_disabling_duress_is_named() {
    let (mut vauchi, before) = in_duress();
    edits::assert_disabling_duress_discards_what_the_session_made(&mut vauchi, &before);

    for (property, message) in [
        ("name", "an edit to the card outlived disabling duress"),
        ("group", "a group outlived disabling duress"),
        ("tag", "a tag outlived disabling duress"),
        ("place", "a place outlived disabling duress"),
    ] {
        let (mut session, mut expected) = in_duress();
        match property {
            "name" => expected.own_name = "Dana Keller".into(),
            "group" => expected.groups = vec!["Work".into()],
            "tag" => expected.tags = vec!["books".into()],
            _ => expected.places = vec!["Bern".into()],
        }
        assert_refuses_with(
            || {
                edits::assert_disabling_duress_discards_what_the_session_made(
                    &mut session,
                    &expected,
                )
            },
            message,
        );
    }
}

// @internal
#[test]
fn a_group_a_tag_and_a_place_are_present_or_the_assertion_names_the_gap() {
    let (vauchi, _) = in_duress();
    assert_refuses_with(
        || edits::assert_group_tag_and_place_present(&vauchi),
        "a group that vanished after a lock would give duress mode away",
    );
    edits::make_a_group_a_tag_and_a_place(&vauchi);
    edits::assert_group_tag_and_place_present(&vauchi);
}

fn read(duress_enabled: bool) -> SetupAsRead {
    SetupAsRead {
        duress_enabled,
        duress_branch_known: duress_enabled,
        decoys: Vec::new(),
        emergency_duress_configured: false,
        emergency_broadcast_configured: false,
        emergency_trusted_contacts: 0,
    }
}

// @internal
#[test]
fn a_setup_that_reads_as_set_up_is_refused() {
    conceal::assert_duress_pin_reads_as_not_set_up(&read(false));
    conceal::assert_decoys_not_named(&read(false));
    conceal::assert_emergency_status_shows_no_protection(&read(false));

    assert_refuses_with(
        || conceal::assert_duress_pin_reads_as_not_set_up(&read(true)),
        "the duress PIN reads as set up in the session",
    );
    let mut branch = read(false);
    branch.duress_branch_known = true;
    assert_refuses_with(
        || conceal::assert_duress_pin_reads_as_not_set_up(&branch),
        "the session reports which way duress was set up",
    );
    let mut named = read(false);
    named.decoys = vec![DECOY_NAME.into()];
    assert_refuses_with(
        || conceal::assert_decoys_not_named(&named),
        "the session names its decoys",
    );
    for (setup, message) in [
        (
            SetupAsRead {
                emergency_duress_configured: true,
                ..read(false)
            },
            "the emergency status shows duress protection",
        ),
        (
            SetupAsRead {
                emergency_broadcast_configured: true,
                ..read(false)
            },
            "the emergency status shows a broadcast",
        ),
        (
            SetupAsRead {
                emergency_trusted_contacts: 2,
                ..read(false)
            },
            "the emergency status counts trusted contacts",
        ),
    ] {
        assert_refuses_with(
            || conceal::assert_emergency_status_shows_no_protection(&setup),
            message,
        );
    }
}

// @internal
#[test]
fn the_session_reads_the_setup_as_not_set_up_while_the_real_one_is_set() {
    let (mut vauchi, _) = in_duress();
    conceal::assert_duress_pin_reads_as_not_set_up(&conceal::read_the_setup(&vauchi));

    edits::unlock_real(&mut vauchi);
    assert_refuses_with(
        || conceal::assert_duress_pin_reads_as_not_set_up(&conceal::read_the_setup(&vauchi)),
        "the duress PIN reads as set up in the session",
    );
}

// @internal
#[test]
fn changes_made_in_the_session_never_reach_the_real_setup() {
    let (mut vauchi, _) = in_duress();
    conceal::change_the_setup(&mut vauchi);
    conceal::assert_real_setup_unchanged(&mut vauchi);
    conceal::assert_real_duress_pin_still_works(&mut vauchi);
    conceal::assert_pin_set_under_duress_never_stored(&mut vauchi);

    let mut disabled = alice_with_duress();
    disabled.disable_duress().unwrap();
    assert_refuses_with(
        || conceal::assert_real_setup_unchanged(&mut disabled),
        "the real duress setup was disabled from the session",
    );
    let mut cleared = alice_with_duress();
    cleared.clear_decoy_contacts().unwrap();
    assert_refuses_with(
        || conceal::assert_real_setup_unchanged(&mut cleared),
        "the real decoys were changed from the session",
    );
    let mut stored = alice_with_duress();
    stored
        .setup_duress_pin_with_biometric_unlock("999999")
        .unwrap();
    assert_refuses_with(
        || conceal::assert_pin_set_under_duress_never_stored(&mut stored),
        "the PIN set in the session opens the app",
    );
}

// @internal
#[test]
fn changes_read_back_as_done_in_the_session_and_not_in_the_real_profile() {
    let (mut vauchi, _) = in_duress();
    conceal::change_the_setup_and_the_decoys(&mut vauchi);
    conceal::assert_changes_read_back_as_done(&vauchi);
    conceal::assert_added_decoy_stays_out_of_the_contact_list(&vauchi);

    let mut plain = Vauchi::in_memory().unwrap();
    plain.create_identity("Alice").unwrap();
    assert_refuses_with(
        || conceal::assert_changes_read_back_as_done(&plain),
        "the new duress PIN does not read back as set up",
    );
    plain.setup_app_password("normal-pin-1234").unwrap();
    plain
        .setup_duress_pin_with_biometric_unlock("999999")
        .unwrap();
    assert_refuses_with(
        || conceal::assert_changes_read_back_as_done(&plain),
        "the decoy added in the session does not read back",
    );
    plain
        .add_contact(Contact::from_exchange(
            [5u8; 32],
            ContactCard::new("Xavier"),
            SymmetricKey::generate(),
            0,
        ))
        .unwrap();
    assert_refuses_with(
        || conceal::assert_added_decoy_stays_out_of_the_contact_list(&plain),
        "a decoy added in the session appears among the contacts",
    );
}

// @internal
#[test]
fn a_decoy_is_used_like_a_contact_or_the_assertions_name_what_is_missing() {
    let (mut vauchi, _) = in_duress();
    let id = decoy_use::the_listed_decoy_id(&vauchi);
    decoy_use::assert_card_details_readable(&vauchi, &id, DECOY_NAME);
    assert_refuses_with(
        || decoy_use::assert_card_details_readable(&vauchi, &id, "Somebody Else"),
        "the decoy's card shows another name",
    );
    assert_refuses_with(
        || decoy_use::assert_card_details_readable(&vauchi, "no-such-id", DECOY_NAME),
        "the decoy cannot be opened by its id",
    );

    let group = decoy_use::put_in_a_group(&vauchi, &id);
    decoy_use::assert_in_group(&vauchi, &group, &id, "put in the group");
    decoy_use::assert_group_edit_persists_after_a_second_unlock(&mut vauchi, &group, &id);
    assert_refuses_with(
        || decoy_use::assert_in_group(&vauchi, &group, "another-id", "not in the group"),
        "not in the group",
    );

    let mut real = alice_with_duress();
    edits::unlock_real(&mut real);
    assert_refuses_with(
        || {
            decoy_use::the_listed_decoy_id(&real);
        },
        "the session lists no single decoy",
    );
}
