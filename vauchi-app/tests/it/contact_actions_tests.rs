// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The Contact Actions tap scenarios as a shell drives them: a field of
//! Bob's is tapped on his contact screen, and the link the app asks the
//! shell to open is checked with the phases the Gherkin steps run.

use vauchi_core::contact_card::FieldType;
use vauchi_core::exchange::capability::Platform;
use vauchi_core_testkit::scenarios::contact_actions as actions;

use crate::common::presentation_flow::field_openings;

fn tap(platform: Platform, kind: &str, value: &str) -> Option<actions::Opening> {
    field_openings(platform, actions::bobs_field(kind, None, value)).0
}

// @scenario: contact_actions :: Tap phone number opens dialer
#[test]
fn tapping_a_phone_number_dials_it() {
    let opening = tap(Platform::Android, "phone", "+1-555-123-4567");

    actions::assert_opens_scheme(opening.as_ref(), &["tel"]);
    actions::assert_dials(opening.as_ref(), "+1-555-123-4567");
}

// @scenario: contact_actions :: Phone number with international format
#[test]
fn the_dialler_receives_the_number_without_its_spaces() {
    for (shown, link) in [
        ("+1-555-123-4567", "tel:+1-555-123-4567"),
        ("(555) 123-4567", "tel:(555)123-4567"),
        ("+44 20 7946 0958", "tel:+442079460958"),
    ] {
        actions::assert_opens(tap(Platform::Ios, "phone", shown).as_ref(), link);
    }
}

// @scenario: contact_actions :: Tap email opens mail client
// @scenario: contact_actions :: Email with special characters
#[test]
fn tapping_an_email_address_writes_to_it() {
    for address in ["bob@company.com", "bob+work@company.com"] {
        let opening = tap(Platform::Desktop, "email", address);

        actions::assert_opens_scheme(opening.as_ref(), &["mailto"]);
        actions::assert_mails(opening.as_ref(), address);
    }
}

// @scenario: contact_actions :: Tap website opens browser
// @scenario: contact_actions :: Website without protocol prefix
// @scenario: contact_actions :: HTTP website preserves protocol
#[test]
fn tapping_a_website_browses_it_over_its_own_protocol() {
    for (value, link) in [
        ("https://bobsmith.com", "https://bobsmith.com"),
        ("bobsmith.com", "https://bobsmith.com"),
        ("http://legacy-site.com", "http://legacy-site.com"),
    ] {
        let opening = tap(Platform::Android, "website", value);

        actions::assert_opens_scheme(opening.as_ref(), &["https", "http"]);
        actions::assert_opens(opening.as_ref(), link);
    }
}

// @scenario: contact_actions :: Tap address opens maps application
// @scenario: contact_actions :: Address opens Google Maps on Android
#[test]
fn on_android_an_address_opens_the_systems_maps_and_offers_three_more() {
    let address = actions::bobs_field("address", None, "123 Main St, City, ST 12345");

    let (opening, choices) = field_openings(Platform::Android, address);

    actions::assert_opens(
        opening.as_ref(),
        "geo:0,0?q=123+Main+St%2C+City%2C+ST+12345",
    );
    actions::assert_opened_place(opening.as_ref(), "geo:", "q", "123 Main St, City, ST 12345");
    actions::assert_offers(
        &choices,
        &[
            "Open in Google Maps",
            "Open in OpenStreetMap",
            "Open in Organic Maps",
        ],
    );
}

// @scenario: contact_actions :: Address opens Apple Maps on iOS
#[test]
fn on_ios_an_address_opens_apple_maps_and_offers_the_open_maps() {
    let address = actions::bobs_field("address", None, "123 Main St, City, ST 12345");

    let (opening, choices) = field_openings(Platform::Ios, address);

    actions::assert_opened_place(
        opening.as_ref(),
        "https://maps.apple.com/",
        "q",
        "123 Main St, City, ST 12345",
    );
    actions::assert_offers(&choices, &["Open in OpenStreetMap", "Open in Organic Maps"]);
}

// @scenario: contact_actions :: Custom field with phone-like value offers call
#[test]
fn tapping_a_custom_field_holding_a_number_dials_it() {
    let signal = actions::bobs_field("custom", Some("Signal"), "+1-555-987-6543");
    actions::assert_detected_as(&signal, FieldType::Phone);

    let (opening, _) = field_openings(Platform::Android, signal);

    actions::assert_dials(opening.as_ref(), "+1-555-987-6543");
}

// @scenario: contact_actions :: Custom field with URL-like value offers browser
#[test]
fn tapping_a_custom_field_holding_a_link_browses_it() {
    let opening = tap(Platform::Desktop, "custom", "https://portfolio.bob.com");

    actions::assert_opens(opening.as_ref(), "https://portfolio.bob.com");
}
