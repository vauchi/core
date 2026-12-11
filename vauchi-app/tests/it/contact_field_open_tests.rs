// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Tapping a contact's field opens it outside the app (vauchi/private#709).
//!
//! Drives the same path a shell does: project the contact screen, reduce the
//! row's opaque activation, dispatch it, and read the link the engine asks the
//! shell to open.

use vauchi_core::contact_card::{ContactField, FieldType};
use vauchi_core::exchange::capability::Platform;

use crate::common::presentation_flow::field_openings;

const ADDRESS: &str = "Bahnhofstrasse 1, 8001 Zürich";
const ENCODED: &str = "Bahnhofstrasse+1%2C+8001+Z%C3%BCrich";

/// Tap the field's row: its label and the link it opens.
fn tap(platform: Platform, field: ContactField) -> (String, String) {
    field_openings(platform, field)
        .0
        .expect("the field's row is tappable")
}

/// Every extra choice on the field's row: its label and the link it opens.
fn choices(platform: Platform, field: ContactField) -> Vec<(String, String)> {
    field_openings(platform, field).1
}

fn address() -> ContactField {
    ContactField::new(FieldType::Address, "Home", ADDRESS, 0)
}

// @scenario: navigation :: Tap phone number to call
#[test]
fn tapping_a_phone_number_calls_it() {
    let phone = ContactField::new(FieldType::Phone, "Mobile", "+44 20 7946 0958", 0);
    assert_eq!(
        tap(Platform::Android, phone),
        ("Call".to_string(), "tel:+442079460958".to_string())
    );
}

// @scenario: navigation :: Tap email to compose
#[test]
fn tapping_an_email_address_composes_a_mail() {
    let email = ContactField::new(FieldType::Email, "Work", "carol@example.com", 0);
    assert_eq!(
        tap(Platform::Ios, email),
        (
            "Send email".to_string(),
            "mailto:carol@example.com".to_string()
        )
    );
}

// @scenario: navigation :: Tap URL to open in browser
#[test]
fn tapping_a_website_opens_it() {
    let website = ContactField::new(FieldType::Website, "Blog", "example.org", 0);
    assert_eq!(
        tap(Platform::Desktop, website),
        (
            "Open website".to_string(),
            "https://example.org".to_string()
        )
    );
}

// @scenario: navigation :: Tap social handle to open in app
#[test]
fn tapping_a_social_handle_opens_the_profile() {
    let social = ContactField::new(FieldType::Social, "Twitter", "@bobsmith", 0);
    assert_eq!(
        tap(Platform::Android, social),
        (
            "Open on twitter.com".to_string(),
            "https://twitter.com/bobsmith".to_string()
        )
    );
}

/// CDN data can now rewrite where a profile link goes, so the action names
/// the host it opens, the user's own subdomain included
/// (vauchi/private#734 D9).
// @scenario: navigation :: Tap social handle to open in app
#[test]
fn a_profile_link_names_the_host_it_opens() {
    let substack = ContactField::new(FieldType::Social, "Substack", "bob", 0);
    assert_eq!(
        tap(Platform::Android, substack),
        (
            "Open on bob.substack.com".to_string(),
            "https://bob.substack.com".to_string()
        )
    );
}

// @scenario: navigation :: Tap address to open in maps
#[test]
fn tapping_an_address_opens_the_systems_maps_app() {
    assert_eq!(
        tap(Platform::Android, address()),
        ("Show on map".to_string(), format!("geo:0,0?q={ENCODED}"))
    );
}

// @scenario: contact_actions :: Address opens Apple Maps on iOS
#[test]
fn on_ios_tapping_an_address_opens_apple_maps() {
    assert_eq!(
        tap(Platform::Ios, address()),
        (
            "Show on map".to_string(),
            format!("https://maps.apple.com/?q={ENCODED}")
        )
    );
}

// @scenario: contact_actions :: Address opens Google Maps on Android
#[test]
fn on_android_an_address_also_offers_google_maps_and_the_open_maps() {
    assert_eq!(
        choices(Platform::Android, address()),
        vec![
            (
                "Open in Google Maps".to_string(),
                format!("https://www.google.com/maps/search/?api=1&query={ENCODED}")
            ),
            (
                "Open in OpenStreetMap".to_string(),
                format!("https://www.openstreetmap.org/search?query={ENCODED}")
            ),
            (
                "Open in Organic Maps".to_string(),
                format!("om://search?query={ENCODED}")
            ),
        ]
    );
}

// @internal
#[test]
fn elsewhere_an_address_also_offers_the_open_maps() {
    for platform in [Platform::Ios, Platform::Desktop] {
        assert_eq!(
            choices(platform.clone(), address()),
            vec![
                (
                    "Open in OpenStreetMap".to_string(),
                    format!("https://www.openstreetmap.org/search?query={ENCODED}")
                ),
                (
                    "Open in Organic Maps".to_string(),
                    format!("om://search?query={ENCODED}")
                ),
            ],
            "{platform:?}"
        );
    }
}

// @internal
#[test]
fn a_field_with_nothing_to_open_is_not_tappable() {
    for field in [
        ContactField::new(FieldType::Custom, "Note", "likes tea", 0),
        ContactField::new(FieldType::Birthday, "Birthday", "1990-05-01", 0),
    ] {
        let label = field.label().to_string();
        let (activation, secondary) = field_openings(Platform::Android, field);
        assert!(activation.is_none(), "{label} has no link, so no tap");
        assert!(secondary.is_empty(), "{label} has no link, so no choices");
    }
}
