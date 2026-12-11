// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Contact Actions' phases: what a field of Bob's opens when it is tapped,
//! and the menu of actions Core gives the field, the one the CLI offers when
//! a field has more than one (cli-display `open_interactive`).
//!
//! An opening is the label of the action and the link the app asks the shell
//! to open; the app tests and steps produce it through the contact screen.

use vauchi_core::contact_card::{ContactAction, ContactCard, ContactField, FieldType};
use vauchi_core::exchange::capability::Platform;
use vauchi_core::social::SocialNetworkRegistry;

/// A link the app asks the shell to open, and the label of the action.
pub type Opening = (String, String);

/// What a Contact Actions scenario carries between its steps.
#[derive(Default)]
pub struct Notes {
    pub field: Option<ContactField>,
    pub platform: Option<Platform>,
    pub tap: Option<Opening>,
    pub choices: Vec<Opening>,
    pub menu: Vec<ContactAction>,
    pub selected: Option<ContactAction>,
}

impl Notes {
    pub fn field(&self) -> &ContactField {
        self.field.as_ref().expect("the scenario gave Bob no field")
    }

    /// The platform a step named, Android when none did.
    pub fn platform(&self) -> Platform {
        self.platform.clone().unwrap_or(Platform::Android)
    }
}

/// A field of Bob's, of the kind the scenario names it by.
pub fn bobs_field(kind: &str, label: Option<&str>, value: &str) -> ContactField {
    let (field_type, default_label) = match kind {
        "phone" => (FieldType::Phone, "Phone"),
        "email" => (FieldType::Email, "Email"),
        "website" => (FieldType::Website, "Website"),
        "address" => (FieldType::Address, "Address"),
        "social" => (FieldType::Social, "Social"),
        "custom" => (FieldType::Custom, "Custom"),
        other => panic!("no field kind {other:?}"),
    };
    ContactField::new(field_type, label.unwrap_or(default_label), value, 0)
}

/// Whether Core keeps the field on a card; a value its kind refuses never
/// reaches a contact screen.
pub fn card_accepts(field: &ContactField) -> bool {
    ContactCard::new("Bob").add_field(field.clone()).is_ok()
}

/// The actions Core offers for the field, in its order.
pub fn menu(field: &ContactField) -> Vec<ContactAction> {
    field.to_secondary_actions(&SocialNetworkRegistry::with_defaults())
}

/// The scenario's name for an action.
fn option_of(action: &ContactAction) -> &'static str {
    match action {
        ContactAction::Call(_) => "Call",
        ContactAction::SendSms(_) => "Send SMS",
        ContactAction::SendEmail(_) => "Compose Email",
        ContactAction::OpenUrl(_) => "Open",
        ContactAction::OpenMap(_) => "Open in Maps",
        ContactAction::GetDirections(_) => "Get Directions",
        ContactAction::CopyToClipboard => "Copy to Clipboard",
        _ => "an action the scenarios do not name",
    }
}

/// The menu offers exactly these options in this order, and each acts on
/// the field's own value.
pub fn assert_menu_offers(field: &ContactField, menu: &[ContactAction], options: &[&str]) {
    let offered: Vec<&str> = menu.iter().map(option_of).collect();
    assert_eq!(offered, options, "the menu of {:?} differs", field.label());
    let value = field.value().trim();
    for action in menu {
        match action {
            ContactAction::Call(acted_on)
            | ContactAction::SendSms(acted_on)
            | ContactAction::SendEmail(acted_on)
            | ContactAction::OpenMap(acted_on)
            | ContactAction::GetDirections(acted_on) => assert_eq!(
                acted_on, value,
                "{action:?} acts on another value than {value:?}"
            ),
            _ => {}
        }
    }
}

/// The option the user picks from the menu.
pub fn select(menu: &[ContactAction], option: &str) -> ContactAction {
    menu.iter()
        .find(|action| option_of(action) == option)
        .cloned()
        .unwrap_or_else(|| panic!("the menu has no {option:?}: {menu:?}"))
}

/// The picked action writes a text message.
pub fn assert_messages(selected: Option<&ContactAction>) {
    assert!(
        matches!(selected, Some(ContactAction::SendSms(_))),
        "the picked action writes no message: {selected:?}"
    );
}

/// The picked action writes a text message to `recipient`.
pub fn assert_messages_to(selected: Option<&ContactAction>, recipient: &str) {
    assert_messages(selected);
    assert_eq!(
        selected,
        Some(&ContactAction::SendSms(recipient.to_string())),
        "the message goes to someone else"
    );
}

/// Core reads the field's value as a value of `kind`.
pub fn assert_detected_as(field: &ContactField, kind: FieldType) {
    assert_eq!(
        field.detect_value_type(),
        Some(kind.clone()),
        "Core does not read {:?} as {kind:?}",
        field.value()
    );
}

fn tapped(opening: Option<&Opening>) -> &Opening {
    opening.expect("the field's row is not tappable")
}

/// The tap opened exactly `link`.
pub fn assert_opens(opening: Option<&Opening>, link: &str) {
    assert_eq!(tapped(opening).1, link, "the tap opened another link");
}

/// The tap opened a link of one of `schemes`, as the app for that kind of
/// link receives it.
pub fn assert_opens_scheme(opening: Option<&Opening>, schemes: &[&str]) {
    let link = &tapped(opening).1;
    assert!(
        schemes
            .iter()
            .any(|scheme| link.starts_with(&format!("{scheme}:"))),
        "{link} is none of {schemes:?}"
    );
}

/// The tap dialled `number`, spaces dropped as a dialler takes it.
pub fn assert_dials(opening: Option<&Opening>, number: &str) {
    assert_opens_scheme(opening, &["tel"]);
    let dialable: String = number.chars().filter(|c| !c.is_whitespace()).collect();
    assert_opens(opening, &format!("tel:{dialable}"));
}

/// The tap writes a mail to `address`.
pub fn assert_mails(opening: Option<&Opening>, address: &str) {
    assert_opens(opening, &format!("mailto:{address}"));
}

/// The tap opened a link searching `parameter` for `place`, and the link is
/// `prefix` followed by its query.
pub fn assert_opened_place(opening: Option<&Opening>, prefix: &str, parameter: &str, place: &str) {
    let link = &tapped(opening).1;
    assert!(
        link.starts_with(prefix),
        "{link} does not start with {prefix}"
    );
    assert_eq!(
        query_value(link, parameter).as_deref(),
        Some(place),
        "{link} searches another place"
    );
}

/// The row offers exactly these extra choices, in this order.
pub fn assert_offers(choices: &[Opening], labels: &[&str]) {
    let offered: Vec<&str> = choices.iter().map(|(label, _)| label.as_str()).collect();
    assert_eq!(offered, labels, "the row offers other choices");
}

/// The value of the link's query parameter `name`, decoded as a maps app
/// decodes a form query.
pub fn query_value(link: &str, name: &str) -> Option<String> {
    let query = link.split_once('?')?.1;
    query.split('&').find_map(|pair| {
        let (key, value) = pair.split_once('=')?;
        (key == name).then(|| decode(value))
    })
}

fn decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).expect("ASCII escape");
                out.push(u8::from_str_radix(hex, 16).expect("a hex escape"));
                i += 2;
            }
            byte => out.push(byte),
        }
        i += 1;
    }
    String::from_utf8(out).expect("the query decodes to UTF-8")
}
