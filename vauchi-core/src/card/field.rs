// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Contact Field Types
//!
//! Handles individual contact fields like phone, email, social media, etc.

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::social::{SocialNetworkRegistry, is_valid_network_key};
use crate::text::normalize_text;

/// Validation error types for contact field values.
#[derive(Error, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ValidationError {
    #[error("Invalid phone number format")]
    InvalidPhone,
    #[error("Invalid email format")]
    InvalidEmail,
    #[error("Invalid URL format")]
    InvalidUrl,
    #[error("Value too long (max {max} characters)")]
    ValueTooLong { max: usize },
    #[error("Value cannot be empty")]
    EmptyValue,
    #[error("Invalid social network username format")]
    InvalidSocialUsername,
    #[error("Invalid social network id")]
    InvalidNetworkId,
}

/// Maximum length for field values.
pub const MAX_VALUE_LENGTH: usize = 1000;

/// Maximum length for field labels (#192).
pub const MAX_LABEL_LENGTH: usize = 64;

/// Maximum length for field notes.
pub const MAX_FIELD_NOTE_LEN: usize = 500;

/// Type of contact field.
///
/// Note: Social networks are handled generically via `Social` type.
/// The label field identifies the specific network (e.g., "Twitter", "LinkedIn").
/// Future: A configurable social network registry will provide validation rules
/// and identity verification methods for each network.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
pub enum FieldType {
    Phone,
    Email,
    Social,
    Address,
    Website,
    Birthday,
    Custom,
}

impl FieldType {
    /// The slot a card holds a field of this type in, for a type a card
    /// holds once: a later field of the type replaces the held one, and
    /// own devices order writes to it under the slot (vauchi/private#1486).
    pub fn one_per_card_slot(&self) -> Option<&'static str> {
        match self {
            FieldType::Birthday => Some("birthday"),
            _ => None,
        }
    }

    /// Returns `true` if this is a social network field type.
    pub fn is_social(&self) -> bool {
        matches!(self, FieldType::Social)
    }

    /// Returns the platform-neutral icon token for this field type.
    ///
    /// The vocabulary follows the SF Symbols core set (`phone`, `envelope`,
    /// `globe`, `mappin`, `at`, `gift`) which has direct equivalents in
    /// Material Symbols. Non-semantic renderers should fall back to `"tag"`
    /// for unknown field types.
    pub fn icon(&self) -> &'static str {
        match self {
            FieldType::Phone => "phone",
            FieldType::Email => "envelope",
            FieldType::Website => "globe",
            FieldType::Address => "mappin",
            FieldType::Social => "at",
            FieldType::Birthday => "gift",
            FieldType::Custom => "tag",
        }
    }

    /// Resolves a human-friendly alias to a `FieldType` and optional label.
    ///
    /// A network's id, alias or name in `registry` (e.g. "twitter", "ig")
    /// returns the network's name as the field label. Generic aliases
    /// (e.g. "phone", "email") return `None` for the label.
    ///
    /// Returns `None` if the alias is not recognized.
    pub fn from_alias(
        s: &str,
        registry: &SocialNetworkRegistry,
    ) -> Option<(FieldType, Option<String>)> {
        match s.to_lowercase().as_str() {
            "phone" | "tel" | "telephone" => Some((FieldType::Phone, None)),
            "email" | "mail" => Some((FieldType::Email, None)),
            "address" | "addr" | "home" => Some((FieldType::Address, None)),
            "website" | "web" | "url" => Some((FieldType::Website, None)),
            "birthday" | "bday" | "dob" => Some((FieldType::Birthday, None)),
            "social" => Some((FieldType::Social, None)),
            "custom" | "other" | "note" => Some((FieldType::Custom, None)),
            _ => registry
                .resolve(s)
                .map(|n| (FieldType::Social, Some(n.display_name().to_string()))),
        }
    }
}

/// A single contact field (phone, email, etc.).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ContactField {
    /// Unique identifier for this field.
    id: String,
    /// Type of field.
    field_type: FieldType,
    /// User-defined label (e.g., "Work", "Mobile").
    label: String,
    /// The actual value (phone number, email address, etc.).
    value: String,
    /// Timestamp of the last update (Unix seconds). Defaults to 0 for backward compatibility.
    #[serde(default)]
    updated_at: u64,
    /// Private per-field annotation (never sent to other contacts).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    note: Option<String>,
    /// The registry id of a social field's network, so the network's
    /// current name is shown however the field was labelled (#734 D4).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    network_id: Option<String>,
}

impl ContactField {
    /// Creates a new contact field with a generated ID.
    ///
    /// `now` is the Unix-epoch timestamp stamped into
    /// `updated_at`. Production callers source it from
    /// `storage.clock().unix_seconds()` (Storage-side),
    /// `self.clock.unix_seconds()` (Vauchi-side), or
    /// `engine.vauchi().clock().unix_seconds()`
    /// (platform-side). Tests pass any fixed value.
    pub fn new(field_type: FieldType, label: &str, value: &str, now: u64) -> Self {
        let rand_id: [u8; 8] = crate::crypto::random_bytes();
        let id = hex::encode(rand_id);

        ContactField {
            id,
            field_type,
            label: normalize_text(label),
            value: normalize_text(value),
            updated_at: now,
            note: None,
            network_id: None,
        }
    }

    /// Reconstructs a field from its raw parts without re-normalizing, for
    /// lossless boundary re-encoding (vauchi/private#1528).
    #[cfg(feature = "storage")]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn from_raw_parts(
        id: String,
        field_type: FieldType,
        label: String,
        value: String,
        updated_at: u64,
        note: Option<String>,
        network_id: Option<String>,
    ) -> Self {
        ContactField {
            id,
            field_type,
            label,
            value,
            updated_at,
            note,
            network_id,
        }
    }

    /// Builder: name the network of a social field. Other field types
    /// have no network, so the id is ignored for them.
    pub fn with_network_id(mut self, network_id: &str) -> Self {
        if self.field_type == FieldType::Social {
            self.network_id = Some(network_id.to_string());
        }
        self
    }

    pub fn network_id(&self) -> Option<&str> {
        self.network_id.as_deref()
    }

    /// A social field stored before network ids existed takes the id of
    /// the network its label names, if any (#734 D6).
    #[cfg(feature = "storage")]
    pub(crate) fn resolve_network_id(&mut self, registry: &SocialNetworkRegistry) {
        if self.field_type == FieldType::Social && self.network_id.is_none() {
            self.network_id = registry.resolve(&self.label).map(|n| n.id().to_string());
        }
    }

    #[cfg(feature = "storage")]
    pub(crate) fn lacks_network_id(&self) -> bool {
        self.field_type == FieldType::Social && self.network_id.is_none()
    }

    /// The label to show: the named network's current name in `registry`,
    /// else the stored label (#734 D5).
    pub fn display_label<'a>(&'a self, registry: &'a SocialNetworkRegistry) -> &'a str {
        self.network_id
            .as_deref()
            .and_then(|id| registry.get(id))
            .map_or(&self.label, |network| network.display_name())
    }

    /// Returns the field's unique ID.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Returns the field type.
    pub fn field_type(&self) -> FieldType {
        self.field_type.clone()
    }

    /// Returns the field label.
    pub fn label(&self) -> &str {
        &self.label
    }

    /// Sets the field label. Truncates to MAX_LABEL_LENGTH chars (#192).
    pub fn set_label(&mut self, label: &str) {
        // `take(MAX)` is a no-op for inputs with ≤ MAX chars and a
        // truncation otherwise — no length-comparison branch needed.
        self.label = normalize_text(label)
            .chars()
            .take(MAX_LABEL_LENGTH)
            .collect();
    }

    /// Returns the field value.
    pub fn value(&self) -> &str {
        &self.value
    }

    /// Returns the timestamp of the last update (Unix seconds).
    pub fn updated_at(&self) -> u64 {
        self.updated_at
    }

    /// Sets the field value and stamps `updated_at`.
    pub fn set_value(&mut self, value: &str, now: u64) {
        self.value = normalize_text(value);
        self.updated_at = now;
    }

    /// Returns the private note, if any.
    pub fn note(&self) -> Option<&str> {
        self.note.as_deref()
    }

    /// Builder: set a private note on this field. Truncates to 500 chars.
    pub fn with_note(mut self, note: String) -> Self {
        self.set_note(Some(note));
        self
    }

    /// Mutably set (or clear) the private note. Truncates to 500 chars.
    pub fn set_note(&mut self, note: Option<String>) {
        // `take(MAX)` is a no-op for inputs with ≤ MAX chars and a
        // truncation otherwise — no length-comparison branch needed.
        self.note = match note {
            None => None,
            Some(n) if n.is_empty() => None,
            Some(n) => Some(n.chars().take(MAX_FIELD_NOTE_LEN).collect()),
        };
    }

    /// Returns a clone with all private fields stripped.
    ///
    /// Used before building outbound card deltas — notes must NEVER
    /// appear in data sent to other contacts.
    pub fn strip_private(&self) -> Self {
        let mut stripped = self.clone();
        stripped.note = None;
        stripped
    }

    /// Validates the field value based on its type.
    pub fn validate(&self) -> Result<(), ValidationError> {
        validate_parts(&self.field_type, &self.value)?;
        match &self.network_id {
            Some(id) if self.field_type != FieldType::Social || !is_valid_network_key(id) => {
                Err(ValidationError::InvalidNetworkId)
            }
            _ => Ok(()),
        }
    }
}

/// Validates a raw value for a field type without constructing a
/// `ContactField`.
///
/// Step-level input validation (onboarding quick-add) must judge a value
/// before any field exists; constructing a throwaway field just to
/// validate would burn RNG on the unused id. The value is normalized the
/// same way `ContactField::new` normalizes, so both entry points judge the
/// same string. Social usernames have their own input check,
/// [`validate_social_username`].
pub fn validate_value(field_type: &FieldType, value: &str) -> Result<(), ValidationError> {
    validate_parts(field_type, &normalize_text(value))
}

fn validate_parts(field_type: &FieldType, value: &str) -> Result<(), ValidationError> {
    if value.len() > MAX_VALUE_LENGTH {
        return Err(ValidationError::ValueTooLong {
            max: MAX_VALUE_LENGTH,
        });
    }

    match field_type {
        FieldType::Phone => validate_phone_value(value),
        FieldType::Email => validate_email_value(value),
        FieldType::Website => validate_website_value(value),
        FieldType::Birthday => validate_birthday_value(value),
        _ => Ok(()), // Address, Custom accept any value
    }
}

fn validate_phone_value(value: &str) -> Result<(), ValidationError> {
    // Reasonable max phone length (international with formatting)
    if value.len() > 30 {
        return Err(ValidationError::InvalidPhone);
    }

    let digit_count = value.chars().filter(|c| c.is_ascii_digit()).count();
    if digit_count < 7 {
        return Err(ValidationError::InvalidPhone);
    }

    let valid_chars = value
        .chars()
        .all(|c| c.is_ascii_digit() || c == ' ' || c == '-' || c == '(' || c == ')' || c == '+');

    if !valid_chars {
        return Err(ValidationError::InvalidPhone);
    }

    Ok(())
}

fn validate_email_value(value: &str) -> Result<(), ValidationError> {
    if !value.contains('@') {
        return Err(ValidationError::InvalidEmail);
    }

    let parts: Vec<&str> = value.split('@').collect();
    if parts.len() != 2 {
        return Err(ValidationError::InvalidEmail);
    }

    let local = parts[0];
    let domain = parts[1];

    if local.is_empty() {
        return Err(ValidationError::InvalidEmail);
    }

    // Domain must be non-empty. We intentionally allow domains
    // without a dot (e.g. `user@localhost`) — only emptiness is
    // a hard reject.
    if domain.is_empty() {
        return Err(ValidationError::InvalidEmail);
    }

    Ok(())
}

fn validate_website_value(value: &str) -> Result<(), ValidationError> {
    let value = value.trim();
    if value.starts_with("http://") || value.starts_with("https://") {
        return Ok(());
    }
    if value.contains('.') && !value.contains(' ') {
        return Ok(());
    }
    Err(ValidationError::InvalidUrl)
}

/// Validates ISO 8601 birthday format (YYYY-MM-DD) and checks date validity.
fn validate_birthday_value(value: &str) -> Result<(), ValidationError> {
    if value.len() != 10 || value.as_bytes()[4] != b'-' || value.as_bytes()[7] != b'-' {
        return Err(ValidationError::InvalidEmail); // Reuse validation error for invalid birthday
    }

    let year_str = &value[0..4];
    let month_str = &value[5..7];
    let day_str = &value[8..10];

    let year: u16 = year_str
        .parse()
        .map_err(|_| ValidationError::InvalidEmail)?;
    let month: u8 = month_str
        .parse()
        .map_err(|_| ValidationError::InvalidEmail)?;
    let day: u8 = day_str.parse().map_err(|_| ValidationError::InvalidEmail)?;

    if !(1..=12).contains(&month) {
        return Err(ValidationError::InvalidEmail);
    }

    let days_in_month = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if year.is_multiple_of(400) {
                29
            } else if year.is_multiple_of(100) {
                28
            } else if year.is_multiple_of(4) {
                29
            } else {
                28
            }
        }
        _ => return Err(ValidationError::InvalidEmail),
    };

    if !(1..=days_in_month).contains(&day) {
        return Err(ValidationError::InvalidEmail);
    }

    Ok(())
}

/// Validates social network usernames when the label identifies a known network.
/// URL-formatted values (http/https) are accepted as-is; unknown networks accept any non-empty value.
/// Checks a social username the user typed against its network's rule
/// in `registry`. A full URL, a network the registry does not know, and a
/// network with no rule are accepted.
///
/// Only input paths call this. A received card is judged by type and
/// length, so network data from the CDN can never make a phone reject a
/// peer's card (vauchi/private#734).
pub fn validate_social_username(
    registry: &SocialNetworkRegistry,
    network: &str,
    value: &str,
) -> Result<(), ValidationError> {
    let value = value.trim();
    if value.starts_with("http://") || value.starts_with("https://") {
        return Ok(());
    }
    match registry.resolve(network).and_then(|n| n.username_rule()) {
        Some(rule) if !rule.accepts(value) => Err(ValidationError::InvalidSocialUsername),
        _ => Ok(()),
    }
}

// INLINE_TEST_REQUIRED: FieldType::icon is the single source of truth for the
// platform-neutral icon vocabulary; co-locate tests so new variants surface
// here and in vauchi-app's string-based wrapper at the same time.
#[cfg(test)]
mod field_type_icon_tests {
    use super::FieldType;

    // @internal
    #[test]
    fn icon_maps_known_field_types() {
        assert_eq!(FieldType::Phone.icon(), "phone");
        assert_eq!(FieldType::Email.icon(), "envelope");
        assert_eq!(FieldType::Website.icon(), "globe");
        assert_eq!(FieldType::Address.icon(), "mappin");
        assert_eq!(FieldType::Social.icon(), "at");
        assert_eq!(FieldType::Birthday.icon(), "gift");
        assert_eq!(FieldType::Custom.icon(), "tag");
    }

    // @internal
    #[test]
    fn icon_returns_static_str() {
        let a = FieldType::Email.icon();
        let b = FieldType::Email.icon();
        assert!(std::ptr::eq(a, b));
    }
}
