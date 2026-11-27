// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Bound embedded image dimensions before the WebP decoder allocates pixels.

use super::ContactCardError;

fn invalid() -> ContactCardError {
    ContactCardError::AvatarInvalidFormat
}

fn dimensions(bytes: &[u8], lossless: bool) -> Result<(u32, u32), ContactCardError> {
    if lossless {
        let [0x2f, a, b, c, d, ..] = bytes else {
            return Err(invalid());
        };
        let bits = u32::from_le_bytes([*a, *b, *c, *d]);
        Ok(((bits & 0x3fff) + 1, ((bits >> 14) & 0x3fff) + 1))
    } else {
        let [tag, _, _, 0x9d, 0x01, 0x2a, a, b, c, d, ..] = bytes else {
            return Err(invalid());
        };
        if tag & 1 != 0 {
            return Err(invalid());
        }
        Ok((
            u32::from(u16::from_le_bytes([*a, *b]) & 0x3fff),
            u32::from(u16::from_le_bytes([*c, *d]) & 0x3fff),
        ))
    }
}

fn bounded(size: (u32, u32), edge: u32, pixels: u32) -> bool {
    size.0 != 0
        && size.1 != 0
        && size.0 <= edge
        && size.1 <= edge
        && size.0.checked_mul(size.1).is_some_and(|n| n <= pixels)
}

pub(super) fn check_dimensions(
    bytes: &[u8],
    edge: u32,
    pixels: u32,
    allow_lossless: bool,
) -> Result<(), ContactCardError> {
    let [
        b'R',
        b'I',
        b'F',
        b'F',
        a,
        b,
        c,
        d,
        b'W',
        b'E',
        b'B',
        b'P',
        rest @ ..,
    ] = bytes
    else {
        return Err(invalid());
    };
    let declared = u32::from_le_bytes([*a, *b, *c, *d]);
    if usize::try_from(declared)
        .ok()
        .and_then(|n| n.checked_add(8))
        != Some(bytes.len())
    {
        return Err(invalid());
    }
    let mut rest = rest;
    let mut canvas = None;
    let mut image = None;
    while !rest.is_empty() {
        let [kind @ .., a, b, c, d] = rest.get(..8).ok_or_else(invalid)? else {
            return Err(invalid());
        };
        let len = usize::try_from(u32::from_le_bytes([*a, *b, *c, *d])).map_err(|_| invalid())?;
        let end = 8usize.checked_add(len).ok_or_else(invalid)?;
        let chunk = rest.get(8..end).ok_or_else(invalid)?;
        match kind {
            b"VP8X" => {
                let [flags, _, _, _, a, b, c, d, e, f] = chunk else {
                    return Err(invalid());
                };
                if canvas.is_some() || image.is_some() || flags & 0x02 != 0 {
                    return Err(invalid());
                }
                let size = (
                    u32::from_le_bytes([*a, *b, *c, 0]) + 1,
                    u32::from_le_bytes([*d, *e, *f, 0]) + 1,
                );
                if !bounded(size, edge, pixels) {
                    return Err(invalid());
                }
                canvas = Some(size);
            }
            b"VP8 " | b"VP8L" => {
                let lossless = kind == b"VP8L";
                if image.is_some() || (lossless && !allow_lossless) {
                    return Err(invalid());
                }
                let size = dimensions(chunk, lossless)?;
                if !bounded(size, edge, pixels) {
                    return Err(invalid());
                }
                image = Some(size);
            }
            b"ANIM" | b"ANMF" => return Err(invalid()),
            _ => {}
        }
        let padded_end = end.checked_add(len % 2).ok_or_else(invalid)?;
        if len % 2 != 0 && rest.get(end) != Some(&0) {
            return Err(invalid());
        }
        rest = rest.get(padded_end..).ok_or_else(invalid)?;
    }
    let image = image.ok_or_else(invalid)?;
    if canvas.is_some_and(|canvas| canvas != image) {
        return Err(invalid());
    }
    Ok(())
}
