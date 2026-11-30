// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Tests for avatar normalization (ADR-042).
//!
//! Verifies that `normalize_avatar` converts PNG, JPEG, BMP, and WebP inputs
//! to WebP output within the MAX_AVATAR_SIZE budget.

use image::{ImageBuffer, Rgb, RgbImage};
use std::io::Cursor;
use vauchi_core::contact_card::{ContactCardError, MAX_AVATAR_SIZE, normalize_avatar};

/// Helper: encode an RgbImage to PNG bytes.
fn encode_png(img: &RgbImage) -> Vec<u8> {
    let mut buf = Vec::new();
    img.write_to(&mut Cursor::new(&mut buf), image::ImageFormat::Png)
        .expect("PNG encoding should succeed");
    buf
}

/// Helper: encode an RgbImage to JPEG bytes.
fn encode_jpeg(img: &RgbImage) -> Vec<u8> {
    let mut buf = Vec::new();
    img.write_to(&mut Cursor::new(&mut buf), image::ImageFormat::Jpeg)
        .expect("JPEG encoding should succeed");
    buf
}

/// Helper: encode an RgbImage to WebP bytes.
fn encode_webp(img: &RgbImage) -> Vec<u8> {
    let mut buf = Vec::new();
    img.write_to(&mut Cursor::new(&mut buf), image::ImageFormat::WebP)
        .expect("WebP encoding should succeed");
    buf
}

/// Helper: create a 1x1 pixel image with a specific color.
fn tiny_image() -> RgbImage {
    ImageBuffer::from_pixel(1, 1, Rgb([42u8, 128, 200]))
}

/// Helper: verify the output bytes start with the RIFF/WebP magic.
fn assert_webp_magic(data: &[u8]) {
    assert!(data.len() >= 12, "Output too short to be WebP");
    assert_eq!(&data[0..4], b"RIFF", "Missing RIFF header");
    assert_eq!(&data[8..12], b"WEBP", "Missing WEBP magic");
}

fn webp_image_chunk(data: &[u8]) -> Option<[u8; 4]> {
    let mut offset = 12usize;
    while let Some(header) = data.get(offset..offset.checked_add(8)?) {
        let kind: [u8; 4] = header.get(..4)?.try_into().ok()?;
        if kind == *b"VP8 " || kind == *b"VP8L" {
            return Some(kind);
        }
        let length = u32::from_le_bytes(header.get(4..8)?.try_into().ok()?) as usize;
        offset = offset.checked_add(8 + length + length % 2)?;
    }
    None
}

// @scenario: contact_card_management.feature :: Oversized avatar input is normalized, not rejected
#[test]
fn test_normalize_photo_fits_eight_kib_budget() {
    let mut state = 0x806_u32;
    let img: RgbImage = ImageBuffer::from_fn(512, 512, |_, _| {
        Rgb(std::array::from_fn(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state as u8
        }))
    });

    let normalized = normalize_avatar(&encode_png(&img)).expect("Photo normalization");

    assert_webp_magic(&normalized);
    assert!(
        normalized.len() <= 8_192,
        "Normalized photo uses {} bytes, above the agreed 8 KiB budget",
        normalized.len()
    );
    let decoded = image::load_from_memory(&normalized).expect("Decodable normalized photo");
    assert_eq!(decoded.width(), decoded.height());
    assert!((32..=192).contains(&decoded.width()));
}

// @scenario: contact_card_management.feature :: Add avatar to contact card
#[test]
fn test_normalize_keeps_flat_avatar_resolution_when_budget_allows() {
    let image = ImageBuffer::from_pixel(512, 512, Rgb([90u8, 140, 200]));
    let bytes = normalize_avatar(&encode_png(&image)).unwrap();
    assert!(bytes.len() <= 8_192);
    assert_eq!(
        image::load_from_memory(&bytes)
            .unwrap()
            .to_rgb8()
            .dimensions(),
        (512, 512)
    );
}

// @scenario: contact_card_management.feature :: Add avatar to contact card
#[test]
fn test_normalize_avatar_uses_lossy_webp() {
    let normalized = normalize_avatar(&encode_png(&tiny_image())).expect("Normalize tiny avatar");

    assert_eq!(webp_image_chunk(&normalized), Some(*b"VP8 "));
    let decoded = image::load_from_memory(&normalized)
        .expect("Decodable normalized avatar")
        .into_rgb8();
    assert_eq!(decoded.dimensions(), (1, 1));
    for (actual, expected) in decoded.get_pixel(0, 0).0.into_iter().zip([42u8, 128, 200]) {
        assert!(actual.abs_diff(expected) <= 8);
    }
}

// @scenario: contact_card_management.feature :: Add avatar to contact card
#[test]
fn test_normalize_png_to_webp() {
    let png_bytes = encode_png(&tiny_image());

    let result = normalize_avatar(&png_bytes).expect("PNG normalization should succeed");

    assert_webp_magic(&result);
    assert!(
        result.len() <= MAX_AVATAR_SIZE,
        "Output {} bytes exceeds MAX_AVATAR_SIZE {}",
        result.len(),
        MAX_AVATAR_SIZE
    );
}

// @scenario: contact_card_management :: Normalize JPEG avatar to WebP
#[test]
fn test_normalize_jpeg_to_webp() {
    let jpeg_bytes = encode_jpeg(&tiny_image());

    let result = normalize_avatar(&jpeg_bytes).expect("JPEG normalization should succeed");

    assert_webp_magic(&result);
    assert!(
        result.len() <= MAX_AVATAR_SIZE,
        "Output {} bytes exceeds MAX_AVATAR_SIZE {}",
        result.len(),
        MAX_AVATAR_SIZE
    );
}

// @scenario: contact_card_management :: Normalize WebP avatar passthrough
#[test]
fn test_normalize_webp_passthrough() {
    let webp_bytes = encode_webp(&tiny_image());

    let result = normalize_avatar(&webp_bytes).expect("WebP normalization should succeed");

    assert_webp_magic(&result);
    assert!(
        result.len() <= MAX_AVATAR_SIZE,
        "Output {} bytes exceeds MAX_AVATAR_SIZE {}",
        result.len(),
        MAX_AVATAR_SIZE
    );
}

// @scenario: contact_card_management.feature :: Add avatar to contact card
#[test]
fn test_normalize_invalid_data_rejected() {
    let garbage = b"this is not an image at all";

    let result = normalize_avatar(garbage);

    assert!(result.is_err(), "Garbage data should be rejected");
    let err = result.unwrap_err();
    assert!(
        matches!(err, ContactCardError::AvatarInvalidFormat),
        "Expected AvatarInvalidFormat, got: {err}"
    );
}

// @scenario: contact_card_management :: Reject empty avatar data
#[test]
fn test_normalize_empty_data_rejected() {
    let result = normalize_avatar(b"");

    assert!(result.is_err(), "Empty data should be rejected");
    let err = result.unwrap_err();
    assert!(
        matches!(err, ContactCardError::AvatarInvalidFormat),
        "Expected AvatarInvalidFormat, got: {err}"
    );
}

// @scenario: contact_card_management :: Resize large avatar image
#[test]
fn test_normalize_large_image_resized() {
    // Create an 800x800 image with varying pixel data to prevent trivial compression.
    let img: RgbImage = ImageBuffer::from_fn(800, 800, |x, y| {
        Rgb([
            ((x * 7 + y * 13) % 256) as u8,
            ((x * 11 + y * 3) % 256) as u8,
            ((x * 5 + y * 17) % 256) as u8,
        ])
    });
    let png_bytes = encode_png(&img);

    let result = normalize_avatar(&png_bytes).expect("Large image normalization should succeed");

    assert_webp_magic(&result);
    assert!(
        result.len() <= MAX_AVATAR_SIZE,
        "Output {} bytes exceeds MAX_AVATAR_SIZE {}",
        result.len(),
        MAX_AVATAR_SIZE
    );
}

// @scenario: contact_card_management.feature :: Oversized avatar input is normalized, not rejected
#[test]
fn test_normalize_output_always_within_limit() {
    // Create a 2000x2000 image with high-entropy pixel data.
    let img: RgbImage = ImageBuffer::from_fn(2000, 2000, |x, y| {
        Rgb([
            ((x.wrapping_mul(31).wrapping_add(y.wrapping_mul(97))) % 256) as u8,
            ((x.wrapping_mul(53).wrapping_add(y.wrapping_mul(41))) % 256) as u8,
            ((x.wrapping_mul(79).wrapping_add(y.wrapping_mul(67))) % 256) as u8,
        ])
    });
    let png_bytes = encode_png(&img);

    let result =
        normalize_avatar(&png_bytes).expect("Very large image normalization should succeed");

    assert_webp_magic(&result);
    assert!(
        result.len() <= MAX_AVATAR_SIZE,
        "Output {} bytes exceeds MAX_AVATAR_SIZE {}",
        result.len(),
        MAX_AVATAR_SIZE
    );
}

/// A grey PNG of `width` by `height` pixels.
fn grey_png(width: u32, height: u32) -> Vec<u8> {
    let mut encoded = std::io::Cursor::new(Vec::new());
    image::GrayImage::new(width, height)
        .write_to(&mut encoded, image::ImageFormat::Png)
        .unwrap();
    encoded.into_inner()
}

/// The import bound is 16,777,216 pixels inclusive: 4096 by 4096 is the
/// largest square a phone camera crop produces (vauchi/private#1444).
// @internal
#[test]
fn an_image_of_exactly_the_pixel_bound_is_accepted_and_one_row_more_is_not() {
    let at_the_bound = vauchi_core::avatar::normalize_avatar(&grey_png(4_096, 4_096)).is_ok();
    let one_row_more = vauchi_core::avatar::normalize_avatar(&grey_png(4_096, 4_097)).is_ok();

    assert_eq!((at_the_bound, one_row_more), (true, false));
}
