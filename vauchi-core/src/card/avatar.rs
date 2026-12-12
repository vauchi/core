// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

use std::io::Cursor;

use super::{ContactCardError, MAX_AVATAR_DIMENSION, MAX_AVATAR_SIZE, avatar_webp};
use image::ImageDecoder;

const MAX_IMPORT_PIXELS: u32 = 16 * 1024 * 1024;
const MAX_IMPORT_OUTPUT_BYTES: u64 = 64 * 1024 * 1024;

pub(crate) fn validate_avatar(data: &[u8]) -> Result<(), ContactCardError> {
    if data.len() > MAX_AVATAR_SIZE {
        return Err(ContactCardError::AvatarTooLarge {
            max: MAX_AVATAR_SIZE,
            size: data.len(),
        });
    }
    avatar_webp::check_dimensions(
        data,
        MAX_AVATAR_DIMENSION,
        MAX_AVATAR_DIMENSION * MAX_AVATAR_DIMENSION,
        false,
    )?;
    let mut reader = image::ImageReader::with_format(Cursor::new(data), image::ImageFormat::WebP);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_AVATAR_DIMENSION);
    limits.max_image_height = Some(MAX_AVATAR_DIMENSION);
    limits.max_alloc = Some(4 * 1024 * 1024);
    reader.limits(limits);
    reader
        .decode()
        .map_err(|_| ContactCardError::AvatarInvalidFormat)?;
    Ok(())
}

/// Normalize a local PNG, JPEG, BMP, or WebP image to lossy WebP within 8 KiB.
#[tracing::instrument(level = "debug", skip_all, fields(in_len = data.len()), name = "avatar.normalize")]
pub fn normalize_avatar(data: &[u8]) -> Result<Vec<u8>, ContactCardError> {
    normalize_avatar_within(data, MAX_AVATAR_SIZE)
}

/// [`normalize_avatar`] to at most `max` bytes, for a picture that must fit
/// a smaller place than a stored one.
pub(crate) fn normalize_avatar_within(
    data: &[u8],
    max: usize,
) -> Result<Vec<u8>, ContactCardError> {
    let max = max.min(MAX_AVATAR_SIZE);
    let mut reader = image::ImageReader::new(Cursor::new(data))
        .with_guessed_format()
        .map_err(|_| ContactCardError::AvatarInvalidFormat)?;
    if reader.format() == Some(image::ImageFormat::WebP) {
        avatar_webp::check_dimensions(data, 8_192, MAX_IMPORT_PIXELS, true)?;
    }
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8_192);
    limits.max_image_height = Some(8_192);
    limits.max_alloc = Some(64 * 1024 * 1024);
    reader.limits(limits);
    let decoder = reader
        .into_decoder()
        .map_err(|_| ContactCardError::AvatarInvalidFormat)?;
    let (width, height) = decoder.dimensions();
    if width
        .checked_mul(height)
        .is_none_or(|n| n > MAX_IMPORT_PIXELS)
        || decoder.total_bytes() > MAX_IMPORT_OUTPUT_BYTES
    {
        return Err(ContactCardError::AvatarInvalidFormat);
    }
    let image = image::DynamicImage::from_decoder(decoder)
        .map_err(|_| ContactCardError::AvatarInvalidFormat)?;

    let mut last_size = 0;
    // Flat generated images can retain full resolution within the same byte cap.
    for dimension in [MAX_AVATAR_DIMENSION, 256, 192, 160, 128, 96, 64, 32] {
        let resized = if image.width() > dimension || image.height() > dimension {
            image.resize(dimension, dimension, image::imageops::FilterType::Lanczos3)
        } else {
            image.clone()
        }
        .into_rgba8();
        let quality_floor = if dimension == MAX_AVATAR_DIMENSION {
            100
        } else {
            70
        };
        for quality in (quality_floor..=100).rev() {
            let output = zenwebp::EncoderConfig::new()
                .lossless(false)
                .quality(quality as f32)
                .method(6)
                .encode_rgba(resized.as_raw(), resized.width(), resized.height())
                .map_err(|_| ContactCardError::AvatarInvalidFormat)?;
            last_size = output.len();
            if last_size <= max {
                validate_avatar(&output)?;
                return Ok(output);
            }
        }
    }
    Err(ContactCardError::AvatarTooLarge {
        max,
        size: last_size,
    })
}
