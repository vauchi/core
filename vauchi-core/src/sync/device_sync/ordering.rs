// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Monotonicity check for per-target pending sequence numbers.

use super::DeviceSyncError;

fn invalid() -> DeviceSyncError {
    DeviceSyncError::Deserialization("invalid authenticated device ordering metadata".into())
}

pub(crate) fn validate_sequences(sequences: &[Option<u64>]) -> Result<(), DeviceSyncError> {
    let mut previous = 0;
    for sequence in sequences.iter().flatten() {
        if *sequence <= previous {
            return Err(invalid());
        }
        previous = *sequence;
    }
    Ok(())
}
