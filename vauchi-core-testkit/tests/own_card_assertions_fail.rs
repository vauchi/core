// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Every own-card assertion the Contact Card Management steps lean on fails
//! when the behaviour it names is missing (CC-27): each test breaks one
//! property and expects the assertion's own message.

mod common;

use common::assert_refuses_with;
use vauchi_core::api::Vauchi;
use vauchi_core_testkit::scenarios::own_card as card;

/// A RIFF WebP holding the given chunks, each of the given payload size.
fn webp(chunks: &[([u8; 4], usize)]) -> Vec<u8> {
    let mut bytes = b"RIFF\0\0\0\0WEBP".to_vec();
    for (id, size) in chunks {
        bytes.extend_from_slice(id);
        bytes.extend_from_slice(&(*size as u32).to_le_bytes());
        bytes.resize(bytes.len() + size + size % 2, 0);
    }
    bytes
}

// @internal
#[test]
fn another_display_name_is_refused() {
    let mut alice = Vauchi::in_memory().unwrap();
    alice.create_identity("Alice S.").unwrap();

    assert_refuses_with(
        || card::assert_display_name(&alice, "Alice Smith"),
        "the card carries another name",
    );
}

// @internal
#[test]
fn a_missing_or_present_picture_is_refused_where_the_other_is_named() {
    assert_refuses_with(|| card::assert_has_avatar(None), "the card has no picture");
    assert_refuses_with(
        || card::assert_has_avatar(Some(&[])),
        "the card has no picture",
    );
    assert_refuses_with(
        || card::assert_no_avatar(Some(&webp(&[(*b"VP8 ", 50)]))),
        "the card still has a picture",
    );
}

// @internal
#[test]
fn a_picture_not_webp_lossless_or_too_large_is_refused() {
    let png = b"\x89PNG\r\n\x1a\n\0\0\0\0\0\0\0\0".to_vec();
    assert_refuses_with(
        || card::assert_small_lossy_webp(Some(&png)),
        "the picture is not a WebP",
    );
    assert_refuses_with(
        || card::assert_small_lossy_webp(Some(&webp(&[(*b"VP8L", 50)]))),
        "the picture is not lossy",
    );
    assert_refuses_with(
        || card::assert_small_lossy_webp(Some(&webp(&[(*b"VP8X", 10), (*b"VP8L", 50)]))),
        "the picture is not lossy",
    );
    assert_refuses_with(
        || card::assert_small_lossy_webp(Some(&webp(&[(*b"VP8 ", 8174)]))),
        "the picture takes 8194 bytes",
    );
    card::assert_small_lossy_webp(Some(&webp(&[
        (*b"VP8X", 10),
        (*b"ICCP", 5),
        (*b"VP8 ", 8140),
    ])));
}

// @internal
#[test]
fn a_link_elsewhere_or_one_core_would_not_open_is_refused() {
    assert_refuses_with(
        || {
            card::assert_profile_link(
                Some("https://github.com/someone"),
                "https://github.com/octocat",
            )
        },
        "the entry links elsewhere",
    );
    assert_refuses_with(|| card::assert_openable(None), "the entry has no link");
    assert_refuses_with(
        || card::assert_openable(Some("javascript:alert(1)")),
        "Core would not open",
    );
}

// @internal
#[test]
fn the_noise_image_is_a_bmp_of_the_size_asked() {
    let image = card::bmp_image(200);

    assert_eq!(&image[..2], b"BM");
    assert_eq!(image.len(), 54 + 600 * 200);
    assert_eq!(
        u32::from_le_bytes(image[2..6].try_into().unwrap()) as usize,
        image.len()
    );
}
