// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Shared payload bounds used by backup and presentation.

/// Maximum accepted password-based full backup size (32 MiB). A backup
/// arrives through a file pick, so this must not exceed the shell
/// protocol's `MAX_FILE_PICK_BYTES`; `tests/it/payload_bounds_tests.rs` pins
/// the two equal, because `limits` sits below `platform` in the layer graph
/// (VRS06) and may not import it.
pub const MAX_FULL_BACKUP_BYTES: usize = 32 * 1024 * 1024;

/// Most characters a personal note on a contact may hold.
pub const MAX_PERSONAL_NOTE_CHARS: usize = 10_000;
/// Most characters a note on one of a contact's fields may hold.
pub const MAX_FIELD_NOTE_CHARS: usize = 1_000;
/// Most characters a tag name may hold.
pub const MAX_TAG_NAME_CHARS: usize = 50;
/// Most characters a place name may hold.
pub const MAX_PLACE_NAME_CHARS: usize = 100;

/// Text the owner types about contacts, each kind with its own limit in
/// characters (owner decision "Limit at typing", vauchi/private#1514).
/// The storage write of each kind refuses a longer value, so no path
/// stores what a backup would refuse.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum OwnerText {
    PersonalNote,
    FieldNote,
    TagName,
    PlaceName,
}

impl OwnerText {
    /// The most characters this kind of text may hold.
    pub const fn max_chars(self) -> usize {
        match self {
            Self::PersonalNote => MAX_PERSONAL_NOTE_CHARS,
            Self::FieldNote => MAX_FIELD_NOTE_CHARS,
            Self::TagName => MAX_TAG_NAME_CHARS,
            Self::PlaceName => MAX_PLACE_NAME_CHARS,
        }
    }

    /// Whether `text` is within the limit, counted in characters; reads at
    /// most one character past the limit.
    pub fn fits(self, text: &str) -> bool {
        text.chars().nth(self.max_chars()).is_none()
    }

    /// The locale key of the sentence shown when a value is too long.
    pub const fn too_long_i18n_key(self) -> &'static str {
        match self {
            Self::PersonalNote => "contact_detail.personal_note_too_long",
            Self::FieldNote => "contact_detail.field_note_too_long",
            Self::TagName => "contact_detail.tag_name_too_long",
            Self::PlaceName => "contact_detail.place_name_too_long",
        }
    }
}
