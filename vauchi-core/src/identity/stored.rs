// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The identity a device stores: a root, which holds the seed, or an
//! ordinary device, which does not (vauchi/private#1392). Code that needs
//! the seed asks [`root`], which an ordinary device refuses. This type does
//! not hide a root's seed: the `Root` variant is public, and a root's blob
//! from [`StoredIdentity::to_storage_bytes`] carries it, as
//! [`Identity::to_storage_bytes`] does. A root's blob is the one Core wrote
//! before custody, byte for byte.
//!
//! [`root`]: StoredIdentity::root

use zeroize::Zeroizing;

use super::ordinary::ORDINARY_TAG;
use super::{DeviceInfo, Identity, IdentityError, OrdinaryIdentity};

/// A root or an ordinary device of an identity.
pub enum StoredIdentity {
    Root(Box<Identity>),
    Ordinary(Box<OrdinaryIdentity>),
}

impl StoredIdentity {
    /// The root, which holds the seed; an ordinary device answers
    /// [`IdentityError::NotRoot`].
    pub fn root(&self) -> Result<&Identity, IdentityError> {
        match self {
            Self::Root(identity) => Ok(identity),
            Self::Ordinary(_) => Err(IdentityError::NotRoot),
        }
    }

    pub fn display_name(&self) -> &str {
        match self {
            Self::Root(identity) => identity.display_name(),
            Self::Ordinary(identity) => identity.display_name(),
        }
    }

    /// The identity's signing public key, held by either.
    pub fn signing_public_key(&self) -> &[u8; 32] {
        match self {
            Self::Root(identity) => identity.signing_public_key(),
            Self::Ordinary(identity) => identity.signing_public_key(),
        }
    }

    pub fn public_id(&self) -> String {
        match self {
            Self::Root(identity) => identity.public_id(),
            Self::Ordinary(identity) => identity.public_id(),
        }
    }

    pub fn device_info(&self) -> &DeviceInfo {
        match self {
            Self::Root(identity) => identity.device_info(),
            Self::Ordinary(identity) => identity.device_info(),
        }
    }

    /// A root's blob as [`Identity::to_storage_bytes`] writes it; an
    /// ordinary device's under its own tag.
    pub fn to_storage_bytes(&self) -> Zeroizing<Vec<u8>> {
        match self {
            Self::Root(identity) => identity.to_storage_bytes(),
            Self::Ordinary(identity) => identity.to_storage_bytes(),
        }
    }

    /// Reads either blob; one that starts with the ordinary tag is never
    /// read as a root.
    pub fn from_storage_bytes(data: &[u8], now: u64) -> Result<Self, IdentityError> {
        if data.starts_with(&ORDINARY_TAG) {
            OrdinaryIdentity::from_storage_bytes(data)
                .map(|identity| Self::Ordinary(Box::new(identity)))
        } else {
            Identity::from_storage_bytes(data, now).map(|identity| Self::Root(Box::new(identity)))
        }
    }
}
