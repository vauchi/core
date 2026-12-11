// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Contact Card Management's phases for the owner's own card: renaming it,
//! giving it a picture or taking the picture away, and the profile link a
//! social entry opens.

use vauchi_core::api::{Vauchi, VauchiError};
use vauchi_core::card::MAX_AVATAR_SIZE;
use vauchi_core::contact_card::{ContactField, FieldType};
use vauchi_core::social::SocialNetworkRegistry;

/// Asks Core to rename the owner; a refusal comes back as the text Core
/// gives the user.
pub fn try_rename(owner: &mut Vauchi, name: &str) -> Result<(), String> {
    owner.update_display_name(name).map_err(|e| match e {
        VauchiError::InvalidState(message) => message,
        other => other.to_string(),
    })
}

pub fn assert_display_name(owner: &Vauchi, name: &str) {
    let card = owner.own_card().unwrap().expect("the owner has no card");
    assert_eq!(card.display_name(), name, "the card carries another name");
}

/// An uncompressed 24-bit BMP of `side` by `side` pixels, filled with noise
/// so no encoder can shrink it for free.
pub fn bmp_image(side: u32) -> Vec<u8> {
    let row = (side * 3).next_multiple_of(4);
    let pixels = row * side;
    let mut image = Vec::with_capacity(54 + pixels as usize);
    image.extend_from_slice(b"BM");
    image.extend_from_slice(&(54 + pixels).to_le_bytes());
    image.extend_from_slice(&[0; 4]);
    image.extend_from_slice(&54u32.to_le_bytes());
    image.extend_from_slice(&40u32.to_le_bytes());
    image.extend_from_slice(&side.to_le_bytes());
    image.extend_from_slice(&side.to_le_bytes());
    image.extend_from_slice(&1u16.to_le_bytes());
    image.extend_from_slice(&24u16.to_le_bytes());
    image.extend_from_slice(&[0; 4]);
    image.extend_from_slice(&pixels.to_le_bytes());
    image.extend_from_slice(&[0; 16]);
    let mut noise = 0x2545_f491_u32;
    for _ in 0..pixels {
        noise ^= noise << 13;
        noise ^= noise >> 17;
        noise ^= noise << 5;
        image.push(noise as u8);
    }
    image
}

pub fn add_avatar(owner: &Vauchi, image: &[u8]) {
    owner.set_own_avatar(image).unwrap();
}

/// Takes the picture off the card the way the app's avatar editor does.
pub fn remove_avatar(owner: &Vauchi) {
    let mut card = owner.own_card().unwrap().expect("the owner has no card");
    card.clear_avatar();
    owner.update_own_card(&card).unwrap();
}

pub fn avatar(owner: &Vauchi) -> Option<Vec<u8>> {
    let card = owner.own_card().unwrap().expect("the owner has no card");
    card.avatar().map(<[u8]>::to_vec)
}

pub fn assert_has_avatar(avatar: Option<&[u8]>) {
    assert!(
        avatar.is_some_and(|bytes| !bytes.is_empty()),
        "the card has no picture"
    );
}

pub fn assert_no_avatar(avatar: Option<&[u8]>) {
    assert!(avatar.is_none(), "the card still has a picture");
}

/// The picture is a lossy WebP of at most 8192 bytes (ADR-042): a RIFF
/// `WEBP` whose image chunk is `VP8 `, not the lossless `VP8L`, whether or
/// not an extended `VP8X` header comes first.
pub fn assert_small_lossy_webp(avatar: Option<&[u8]>) {
    let bytes = avatar.expect("the card has no picture");
    assert!(
        bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP",
        "the picture is not a WebP"
    );
    assert_eq!(
        image_chunk(&bytes[12..]),
        Some(*b"VP8 "),
        "the picture is not lossy"
    );
    assert!(
        bytes.len() <= MAX_AVATAR_SIZE,
        "the picture takes {} bytes",
        bytes.len()
    );
}

fn image_chunk(mut chunks: &[u8]) -> Option<[u8; 4]> {
    while chunks.len() >= 8 {
        let id: [u8; 4] = chunks[..4].try_into().unwrap();
        if &id == b"VP8 " || &id == b"VP8L" {
            return Some(id);
        }
        let size = u32::from_le_bytes(chunks[4..8].try_into().unwrap()) as usize;
        chunks = chunks.get(8 + size + size % 2..)?;
    }
    None
}

/// The owner's social entry for `network`, as the add-field form saves it.
pub fn social_entry(network: &str, handle: &str) -> ContactField {
    ContactField::new(FieldType::Social, network, handle, 0)
}

/// The link Core opens for an entry, from the networks it knows.
pub fn profile_link(entry: &ContactField) -> Option<String> {
    entry.to_uri(&SocialNetworkRegistry::with_defaults())
}

pub fn assert_profile_link(link: Option<&str>, expected: &str) {
    assert_eq!(link, Some(expected), "the entry links elsewhere");
}

pub fn assert_openable(link: Option<&str>) {
    let link = link.expect("the entry has no link");
    assert!(
        vauchi_core::contact_card::is_safe_url(link),
        "Core would not open {link:?}"
    );
}
