// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The Contact Card Management scenarios on the owner's own card, through
//! the phases the Gherkin steps run: the display name, the picture and the
//! profile link of a social entry.

use vauchi_core::api::Vauchi;
use vauchi_core_testkit::scenarios::own_card as card;

fn alice_smith() -> Vauchi {
    let mut alice = Vauchi::in_memory().unwrap();
    alice.create_identity("Alice Smith").unwrap();
    alice
}

// @scenario: contact_card_management :: Display name cannot be empty
#[test]
fn an_empty_display_name_is_refused_and_the_name_kept() {
    let mut alice = alice_smith();

    let refusal = card::try_rename(&mut alice, "");

    assert_eq!(refusal, Err("Display name cannot be empty".to_string()));
    card::assert_display_name(&alice, "Alice Smith");
}

// @scenario: contact_card_management :: Add avatar to contact card
#[test]
fn an_added_picture_is_kept_as_a_small_lossy_webp() {
    let alice = alice_smith();
    card::assert_no_avatar(card::avatar(&alice).as_deref());

    card::add_avatar(&alice, &card::bmp_image(16));

    card::assert_has_avatar(card::avatar(&alice).as_deref());
    card::assert_small_lossy_webp(card::avatar(&alice).as_deref());
}

// @scenario: contact_card_management :: Oversized avatar input is normalized, not rejected
#[test]
fn a_picture_past_32_kib_is_shrunk_not_refused() {
    let alice = alice_smith();
    let image = card::bmp_image(200);
    assert!(
        image.len() > 32 * 1024,
        "the input takes {} bytes",
        image.len()
    );

    card::add_avatar(&alice, &image);

    card::assert_small_lossy_webp(card::avatar(&alice).as_deref());
}

// @scenario: contact_card_management :: Remove avatar from contact card
#[test]
fn a_removed_picture_leaves_the_card() {
    let alice = alice_smith();
    card::add_avatar(&alice, &card::bmp_image(16));
    card::assert_has_avatar(card::avatar(&alice).as_deref());

    card::remove_avatar(&alice);

    card::assert_no_avatar(card::avatar(&alice).as_deref());
}

// @scenario: contact_card_management :: Generate profile URL from social field
#[test]
fn a_github_entry_links_to_the_profile() {
    let alice = alice_smith();
    alice
        .add_own_field(card::social_entry("github", "octocat"))
        .unwrap();
    let entry = alice.own_card().unwrap().unwrap().fields()[0].clone();

    let link = card::profile_link(&entry);

    card::assert_profile_link(link.as_deref(), "https://github.com/octocat");
    card::assert_openable(link.as_deref());
}
