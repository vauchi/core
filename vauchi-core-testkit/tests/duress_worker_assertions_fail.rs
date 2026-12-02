// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The sync, update and wipe assertions behind the duress Gherkin
//! steps fail when the behaviour they name is missing (CC-27).

mod common;

use common::assert_refuses_with;
use vauchi_core::api::AuthMode;
use vauchi_core::notice::session::FAST;
use vauchi_core::sync::SyncItem;
use vauchi_core::{ContactField, FieldType};
use vauchi_core_testkit::scenarios::duress_mode::cover::{self, JournaledAfterTheSameEdits};
use vauchi_core_testkit::scenarios::duress_mode::worker::{
    self, AfterAWipeFromTheTablet, DeviceSync, DeviceSyncInBothModes, EditAndSync,
    EditAndSyncInBothModes, UpdateUnderDuress, WireMessage,
};

fn cover_of_a_field(value: &str) -> SyncItem {
    let item = SyncItem::CardFieldSynced {
        field: ContactField::new(FieldType::Custom, "Note", value, 0),
        field_visibility: None,
        timestamp: 7,
    };
    SyncItem::cover_of(&item, |buffer| buffer.fill(0xa5)).unwrap()
}

// @internal
#[test]
fn a_duress_journal_with_a_real_item_or_no_item_at_all_is_named() {
    let journaled = cover::the_same_edits_in_both_modes();
    cover::assert_nothing_real_is_journaled(&journaled);
    cover::assert_cover_has_the_real_items_lengths(&journaled);
    cover::assert_a_received_cover_item_changes_nothing();

    let leaking = JournaledAfterTheSameEdits {
        real: journaled.real.clone(),
        under_duress: journaled.real.clone(),
    };
    assert_refuses_with(
        || cover::assert_nothing_real_is_journaled(&leaking),
        "journaled for the tablet under duress",
    );
    let silent = JournaledAfterTheSameEdits {
        real: journaled.real.clone(),
        under_duress: Vec::new(),
    };
    assert_refuses_with(
        || cover::assert_nothing_real_is_journaled(&silent),
        "the duress session journaled nothing",
    );
    let nothing_hidden = JournaledAfterTheSameEdits {
        real: journaled.under_duress.clone(),
        under_duress: journaled.under_duress.clone(),
    };
    assert_refuses_with(
        || cover::assert_nothing_real_is_journaled(&nothing_hidden),
        "nothing was hidden",
    );
}

// @internal
#[test]
fn cover_of_another_length_or_number_than_the_real_items_is_named() {
    let journaled = cover::the_same_edits_in_both_modes();

    let mut fewer = journaled.under_duress.clone();
    fewer.pop();
    assert_refuses_with(
        || {
            cover::assert_cover_has_the_real_items_lengths(&JournaledAfterTheSameEdits {
                real: journaled.real.clone(),
                under_duress: fewer.clone(),
            });
        },
        "a different number of items",
    );
    let mut longer = journaled.under_duress.clone();
    longer[0] = cover_of_a_field(&"x".repeat(900));
    assert_refuses_with(
        || {
            cover::assert_cover_has_the_real_items_lengths(&JournaledAfterTheSameEdits {
                real: journaled.real.clone(),
                under_duress: longer.clone(),
            });
        },
        "another length than the real item it stands for",
    );
}

fn message(size: usize, shape: &str) -> WireMessage {
    WireMessage {
        ciphertext_len: size,
        shape: serde_json::json!({ "action": "send", "kind": shape }),
        ciphertext: format!("ciphertext-of-{size}-{shape}-{}", rand_tag(size)),
    }
}

fn rand_tag(size: usize) -> usize {
    size.wrapping_mul(2654435761) % 1000
}

fn run(sent: usize, sizes: &[usize], shape: &str, bob: &[&str]) -> EditAndSync {
    EditAndSync {
        sent,
        on_the_wire: sizes.iter().map(|size| message(*size, shape)).collect(),
        bob_holds_of_alice: bob.iter().map(|v| (*v).to_string()).collect(),
        ordinary_sent: 1,
    }
}

const WORK_EMAIL: &str = "alice@work.invalid";

/// Three real runs spanning 120 to 126 bytes, and three duress runs inside.
fn alike() -> EditAndSyncInBothModes {
    EditAndSyncInBothModes {
        real: [120, 126, 123]
            .map(|size| run(1, &[size], "a", &[WORK_EMAIL]))
            .into(),
        under_duress: [121, 124, 122].map(|size| run(1, &[size], "a", &[])).into(),
    }
}

/// One run whose sync wrote one cohort tick, every slot of shape `shape`.
fn tick(sent: usize, shape: &str, bob: &[&str]) -> EditAndSync {
    let slot = |class: &str, slot: usize, size: usize| WireMessage {
        ciphertext_len: size,
        shape: serde_json::json!({ "action": "cohort_write", "class": class, "slot": slot, "kind": shape }),
        ciphertext: format!("ciphertext-of-{class}-{slot}-{shape}"),
    };
    EditAndSync {
        sent,
        on_the_wire: (0..FAST.notices)
            .map(|index| slot("notice", index, 96))
            .chain((0..FAST.contents).map(|index| slot("content", index, 576)))
            .collect(),
        bob_holds_of_alice: bob.iter().map(|v| (*v).to_string()).collect(),
        ordinary_sent: 1,
    }
}

/// Three real and three duress syncs, each one full tick.
fn ticks_alike() -> EditAndSyncInBothModes {
    EditAndSyncInBothModes {
        real: (0..3).map(|_| tick(1, "a", &[WORK_EMAIL])).collect(),
        under_duress: (0..3).map(|_| tick(1, "a", &[])).collect(),
    }
}

// @internal
#[test]
fn a_duress_sync_that_differs_on_the_wire_is_named() {
    worker::assert_the_sync_runs_as_in_normal_mode(&ticks_alike());
    worker::assert_no_real_data_reaches_bob_or_the_relay(&alike());

    let silent = EditAndSyncInBothModes {
        under_duress: vec![tick(0, "a", &[])],
        ..ticks_alike()
    };
    assert_refuses_with(
        || worker::assert_the_sync_runs_as_in_normal_mode(&silent),
        "reports another number of messages",
    );
    let nothing_to_compare = EditAndSyncInBothModes {
        real: vec![tick(0, "a", &[])],
        ..ticks_alike()
    };
    assert_refuses_with(
        || worker::assert_the_sync_runs_as_in_normal_mode(&nothing_to_compare),
        "nothing to compare",
    );
    let unseen = EditAndSyncInBothModes {
        real: vec![run(1, &[], "a", &[])],
        ..ticks_alike()
    };
    assert_refuses_with(
        || worker::assert_the_sync_runs_as_in_normal_mode(&unseen),
        "the relay saw no message from the normal session's sync",
    );
    let short_of_a_tick = EditAndSyncInBothModes {
        real: vec![run(1, &[120], "a", &[WORK_EMAIL])],
        ..ticks_alike()
    };
    assert_refuses_with(
        || worker::assert_the_sync_runs_as_in_normal_mode(&short_of_a_tick),
        "a normal session's sync wrote another number of slots than one tick",
    );
    let mut more_requests = tick(1, "a", &[]);
    more_requests.on_the_wire.push(message(80, "a"));
    let more_requests = EditAndSyncInBothModes {
        under_duress: vec![more_requests],
        ..ticks_alike()
    };
    assert_refuses_with(
        || worker::assert_the_sync_runs_as_in_normal_mode(&more_requests),
        "a duress session's sync wrote another number of slots than one tick",
    );
    let other_shape = EditAndSyncInBothModes {
        under_duress: vec![tick(1, "b", &[])],
        ..ticks_alike()
    };
    assert_refuses_with(
        || worker::assert_the_sync_runs_as_in_normal_mode(&other_shape),
        "another shape",
    );
}

// @internal
#[test]
fn a_real_edit_reaching_bob_or_the_relay_is_named() {
    let delivered = EditAndSyncInBothModes {
        under_duress: vec![run(1, &[121], "a", &[WORK_EMAIL])],
        ..alike()
    };
    assert_refuses_with(
        || worker::assert_no_real_data_reaches_bob_or_the_relay(&delivered),
        "Bob received the real edit from a duress session",
    );
    let withheld_anyway = EditAndSyncInBothModes {
        real: vec![run(1, &[120], "a", &[])],
        ..alike()
    };
    assert_refuses_with(
        || worker::assert_no_real_data_reaches_bob_or_the_relay(&withheld_anyway),
        "nothing was held back",
    );
    let mut plain = run(1, &[121], "a", &[]);
    plain.on_the_wire[0].ciphertext = "xx alice@work.invalid xx".into();
    let leaking = EditAndSyncInBothModes {
        under_duress: vec![plain],
        ..alike()
    };
    assert_refuses_with(
        || worker::assert_no_real_data_reaches_bob_or_the_relay(&leaking),
        "carries the field in plain text",
    );
}

// @internal
#[test]
fn cover_of_another_size_or_the_real_ciphertext_on_the_wire_is_named() {
    worker::assert_cover_on_the_wire_has_the_real_items_size(&alike());

    for (size, within) in [
        (64, false),
        (400, false),
        (131, false),
        (115, false),
        (125, true),
        (121, true),
    ] {
        let candidate = EditAndSyncInBothModes {
            under_duress: vec![run(1, &[size], "a", &[])],
            ..alike()
        };
        if within {
            worker::assert_cover_on_the_wire_has_the_real_items_size(&candidate);
        } else {
            assert_refuses_with(
                || worker::assert_cover_on_the_wire_has_the_real_items_size(&candidate),
                "of another size than the real one",
            );
        }
    }
    let same_ciphertext = EditAndSyncInBothModes {
        under_duress: vec![alike().real.remove(0)],
        ..alike()
    };
    assert_refuses_with(
        || worker::assert_cover_on_the_wire_has_the_real_items_size(&same_ciphertext),
        "the duress ciphertext is the real one",
    );
}

fn device(sizes: &[usize], shape: &str, tablet: &[&str]) -> DeviceSync {
    DeviceSync {
        on_the_wire: sizes.iter().map(|size| message(*size, shape)).collect(),
        tablet_holds: tablet.iter().map(|v| (*v).to_string()).collect(),
    }
}

// @internal
#[test]
fn cover_for_the_other_device_that_differs_on_the_wire_or_is_applied_is_named() {
    let phone = "+41 79 000 11 22";
    let real = || {
        vec![
            device(&[200], "a", &[phone]),
            device(&[206], "a", &[phone]),
            device(&[203], "a", &[phone]),
        ]
    };
    worker::assert_cover_for_the_other_device_matches_the_real_item_on_the_wire(
        &DeviceSyncInBothModes {
            real: real(),
            under_duress: vec![device(&[202], "a", &[]), device(&[205], "a", &[])],
        },
    );

    let cases: Vec<(Vec<DeviceSync>, Vec<DeviceSync>, &str)> = vec![
        (
            vec![device(&[], "a", &[phone])],
            vec![device(&[], "a", &[])],
            "nothing to compare",
        ),
        (
            real(),
            vec![device(&[], "a", &[])],
            "another number of messages",
        ),
        (
            real(),
            vec![device(&[90], "a", &[])],
            "of another size than the real one",
        ),
        (
            real(),
            vec![device(&[201], "b", &[])],
            "outside its ciphertext",
        ),
        (
            vec![device(&[200], "a", &[])],
            vec![device(&[200], "a", &[])],
            "nothing was held back",
        ),
        (
            real(),
            vec![device(&[202], "a", &[phone])],
            "applied a cover item as a real edit",
        ),
    ];
    for (real, under_duress, expected) in cases {
        let both = DeviceSyncInBothModes { real, under_duress };
        assert_refuses_with(
            || worker::assert_cover_for_the_other_device_matches_the_real_item_on_the_wire(&both),
            expected,
        );
    }
}

fn quiet_update() -> UpdateUnderDuress {
    UpdateUnderDuress {
        foreground_events: Vec::new(),
        real_unlock: AuthMode::Normal,
        real_card_values: vec!["bob@example.invalid".into()],
        categories_logged_for_bob: vec!["card_update_received".into()],
        notifications_claimed: 0,
    }
}

// @internal
#[test]
fn an_update_that_reached_the_foreground_or_was_lost_is_named() {
    let quiet = quiet_update();
    worker::assert_no_notification_was_shown(&quiet);
    worker::assert_the_update_was_processed_silently(&quiet);
    worker::assert_the_update_is_visible_in_real_mode(&quiet);

    let seen = UpdateUnderDuress {
        foreground_events: vec!["CardUpdated".into()],
        ..quiet_update()
    };
    assert_refuses_with(
        || worker::assert_no_notification_was_shown(&seen),
        "the foreground saw events",
    );
    assert_refuses_with(
        || worker::assert_the_update_was_processed_silently(&seen),
        "the update reached the foreground",
    );
    let claimed = UpdateUnderDuress {
        notifications_claimed: 1,
        ..quiet_update()
    };
    assert_refuses_with(
        || worker::assert_no_notification_was_shown(&claimed),
        "a notification was claimed",
    );
    let lost = UpdateUnderDuress {
        real_card_values: Vec::new(),
        ..quiet_update()
    };
    assert_refuses_with(
        || worker::assert_the_update_was_processed_silently(&lost),
        "did not apply the update",
    );
    let unlogged = UpdateUnderDuress {
        categories_logged_for_bob: Vec::new(),
        ..quiet_update()
    };
    assert_refuses_with(
        || worker::assert_the_update_is_visible_in_real_mode(&unlogged),
        "does not show the update",
    );
    let locked_out = UpdateUnderDuress {
        real_unlock: AuthMode::Duress,
        ..quiet_update()
    };
    assert_refuses_with(
        || worker::assert_the_update_is_visible_in_real_mode(&locked_out),
        "did not open the real profile",
    );
}

fn nothing_left() -> AfterAWipeFromTheTablet {
    AfterAWipeFromTheTablet {
        app_told_it_was_wiped: true,
        foreground_holds_an_identity: false,
        profile_directory_on_disk: false,
        reopened_install_holds_an_identity: false,
    }
}

// @internal
#[test]
fn a_wipe_that_leaves_a_profile_behind_is_named() {
    let gone = nothing_left();
    worker::assert_the_real_profile_in_the_background_applied_the_wipe(&gone);
    worker::assert_every_profile_on_the_device_was_destroyed(&gone);

    let unannounced = AfterAWipeFromTheTablet {
        app_told_it_was_wiped: false,
        ..nothing_left()
    };
    assert_refuses_with(
        || worker::assert_the_real_profile_in_the_background_applied_the_wipe(&unannounced),
        "did not apply the wipe",
    );
    for (left, message) in [
        (
            AfterAWipeFromTheTablet {
                foreground_holds_an_identity: true,
                ..nothing_left()
            },
            "the foreground still holds an identity",
        ),
        (
            AfterAWipeFromTheTablet {
                profile_directory_on_disk: true,
                ..nothing_left()
            },
            "the profile directory is still on disk",
        ),
        (
            AfterAWipeFromTheTablet {
                reopened_install_holds_an_identity: true,
                ..nothing_left()
            },
            "the install holds an identity once opened again",
        ),
    ] {
        assert_refuses_with(
            || worker::assert_every_profile_on_the_device_was_destroyed(&left),
            message,
        );
    }
}
