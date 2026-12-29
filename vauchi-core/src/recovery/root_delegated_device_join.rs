// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

use std::fmt;

use zeroize::ZeroizeOnDrop;

use crate::crypto::hybrid_kem::{HybridKemError, HybridKemPublicKey};
use crate::crypto::pq_signing::{MlDsa44PublicKey, PqSigningError};
use crate::crypto::random_bytes;
use crate::recovery::root_delegated_certificates::issue::RecoveryChallengeParams;
use crate::recovery::root_delegated_certificates::issue::issue_recovery_challenge;
use crate::recovery::root_delegated_certificates::{PinnedIdentityState, RootDelegatedCertError};
use crate::recovery::root_delegated_setup::{NewOrdinaryDeviceKeys, OrdinaryDevicePublicBundle};
use crate::recovery::root_delegated_wire::RootRecoveryChallenge;
use crate::recovery::root_delegated_wire::{
    DeviceCertificate, FORMAT_VERSION_V1, RegistryCertificate, RootDelegatedWireError, SUITE_PQ_V1,
};

const OFFER_MAGIC: &[u8; 4] = b"VDJO";
const RESPONSE_MAGIC: &[u8; 4] = b"VDJR";
const MAX_PAYLOAD_BYTES: usize = 65_536;
const MAX_DISPLAY_NAME_CHARS: usize = 100;

#[derive(Debug)]
pub struct DeviceJoinChallengeAuthorization {
    pub offer: Vec<u8>,
    pub response: Vec<u8>,
}

#[derive(ZeroizeOnDrop)]
pub struct DeviceJoinSession {
    device_keys: Option<NewOrdinaryDeviceKeys>,
    #[zeroize(skip)]
    challenge: RootRecoveryChallenge,
    #[zeroize(skip)]
    sas: String,
}

impl fmt::Debug for DeviceJoinSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceJoinSession")
            .field(
                "device_keys",
                &self.device_keys.as_ref().map(|_| "[REDACTED]"),
            )
            .field("challenge_id_len", &self.challenge.challenge_id.len())
            .finish()
    }
}

impl DeviceJoinSession {
    #[cfg_attr(not(feature = "storage"), allow(dead_code))]
    pub(crate) fn start(now: u64, ttl_secs: u64) -> Result<Self, DeviceJoinError> {
        let expires_at = now
            .checked_add(ttl_secs)
            .filter(|expires| *expires > now)
            .ok_or(DeviceJoinError::InvalidPayload)?;
        let device_keys = NewOrdinaryDeviceKeys::generate();
        let bundle = device_keys.public_bundle();
        let (challenge, sas) = issue_recovery_challenge(RecoveryChallengeParams {
            challenge_id: random_bytes::<16>(),
            created_at: now,
            expires_at,
            new_device_id: bundle.device_id,
            new_device_kem_pk: bundle.device_kem_pk,
            new_device_signing_pk: bundle.device_signing_pk,
        })?;
        Ok(Self {
            device_keys: Some(device_keys),
            challenge,
            sas,
        })
    }

    pub fn challenge(&self) -> &RootRecoveryChallenge {
        &self.challenge
    }

    pub fn sas(&self) -> &str {
        &self.sas
    }

    #[cfg_attr(not(feature = "storage"), allow(dead_code))]
    pub(crate) fn take_device_keys(&mut self) -> Result<NewOrdinaryDeviceKeys, DeviceJoinError> {
        self.device_keys
            .take()
            .ok_or(DeviceJoinError::InvalidPayload)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum DeviceJoinError {
    #[error("invalid device join payload")]
    InvalidPayload,
    #[error("device join identity or registry mismatch")]
    IdentityMismatch,
    #[error("device join certificate error: {0}")]
    Certificate(#[from] RootDelegatedCertError),
    #[error("device join signing error: {0}")]
    PqSigning(#[from] PqSigningError),
    #[error("device join hybrid KEM error: {0}")]
    HybridKem(#[from] HybridKemError),
    #[error("device join wire error: {0}")]
    Wire(#[from] RootDelegatedWireError),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceJoinOffer {
    format_version: u8,
    suite_version: u8,
    identity_id: [u8; 32],
    root_pk: Vec<u8>,
    emergency_pk: Vec<u8>,
    new_device_id: [u8; 32],
    new_device_signing_pk: Vec<u8>,
    new_device_x25519_pk: [u8; 32],
    new_device_mlkem_ek: Vec<u8>,
    lost_device_id: Option<[u8; 32]>,
    display_name: String,
}

impl DeviceJoinOffer {
    pub fn new(
        identity_id: [u8; 32],
        root_pk: &MlDsa44PublicKey,
        emergency_pk: &MlDsa44PublicKey,
        new_device: &OrdinaryDevicePublicBundle,
        lost_device_id: Option<[u8; 32]>,
        display_name: String,
    ) -> Result<Self, DeviceJoinError> {
        let offer = Self {
            format_version: FORMAT_VERSION_V1,
            suite_version: SUITE_PQ_V1,
            identity_id,
            root_pk: root_pk.as_bytes().to_vec(),
            emergency_pk: emergency_pk.as_bytes().to_vec(),
            new_device_id: new_device.device_id,
            new_device_signing_pk: new_device.device_signing_pk.as_bytes().to_vec(),
            new_device_x25519_pk: *new_device.device_kem_pk.x25519_pk(),
            new_device_mlkem_ek: new_device.device_kem_pk.mlkem_ek().to_vec(),
            lost_device_id,
            display_name,
        };
        offer.validate()?;
        Ok(offer)
    }

    pub fn identity_id(&self) -> &[u8; 32] {
        &self.identity_id
    }

    pub fn root_pk(&self) -> Result<MlDsa44PublicKey, DeviceJoinError> {
        MlDsa44PublicKey::from_bytes(&self.root_pk).map_err(Into::into)
    }

    pub fn emergency_pk(&self) -> Result<MlDsa44PublicKey, DeviceJoinError> {
        MlDsa44PublicKey::from_bytes(&self.emergency_pk).map_err(Into::into)
    }

    pub fn lost_device_id(&self) -> Option<&[u8; 32]> {
        self.lost_device_id.as_ref()
    }

    pub fn display_name(&self) -> &str {
        &self.display_name
    }

    pub fn new_device_bundle(&self) -> Result<OrdinaryDevicePublicBundle, DeviceJoinError> {
        Ok(OrdinaryDevicePublicBundle {
            device_id: self.new_device_id,
            device_signing_pk: MlDsa44PublicKey::from_bytes(&self.new_device_signing_pk)?,
            device_kem_pk: HybridKemPublicKey::from_parts(
                self.new_device_x25519_pk,
                &self.new_device_mlkem_ek,
            )?,
        })
    }

    pub fn to_bytes(&self) -> Result<Vec<u8>, DeviceJoinError> {
        self.validate()?;
        let mut out = Vec::new();
        out.extend_from_slice(OFFER_MAGIC);
        out.push(self.format_version);
        out.push(self.suite_version);
        out.extend_from_slice(&self.identity_id);
        out.extend_from_slice(&self.root_pk);
        out.extend_from_slice(&self.emergency_pk);
        out.extend_from_slice(&self.new_device_id);
        out.extend_from_slice(&self.new_device_signing_pk);
        out.extend_from_slice(&self.new_device_x25519_pk);
        out.extend_from_slice(&self.new_device_mlkem_ek);
        out.push(u8::from(self.lost_device_id.is_some()));
        if let Some(id) = self.lost_device_id {
            out.extend_from_slice(&id);
        }
        put_u16(&mut out, self.display_name.len())?;
        out.extend_from_slice(self.display_name.as_bytes());
        Ok(out)
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, DeviceJoinError> {
        if bytes.len() > MAX_PAYLOAD_BYTES {
            return Err(DeviceJoinError::InvalidPayload);
        }
        let mut reader = Reader::new(bytes);
        reader.magic(OFFER_MAGIC)?;
        let format_version = reader.u8()?;
        let suite_version = reader.u8()?;
        let identity_id = reader.array::<32>()?;
        let root_pk = reader.take(1_312)?.to_vec();
        let emergency_pk = reader.take(1_312)?.to_vec();
        let new_device_id = reader.array::<32>()?;
        let new_device_signing_pk = reader.take(1_312)?.to_vec();
        let new_device_x25519_pk = reader.array::<32>()?;
        let new_device_mlkem_ek = reader.take(1_184)?.to_vec();
        let lost_device_id = match reader.u8()? {
            0 => None,
            1 => Some(reader.array::<32>()?),
            _ => return Err(DeviceJoinError::InvalidPayload),
        };
        let name_len = reader.u16()? as usize;
        let display_name = String::from_utf8(reader.take(name_len)?.to_vec())
            .map_err(|_| DeviceJoinError::InvalidPayload)?;
        reader.finish()?;
        let offer = Self {
            format_version,
            suite_version,
            identity_id,
            root_pk,
            emergency_pk,
            new_device_id,
            new_device_signing_pk,
            new_device_x25519_pk,
            new_device_mlkem_ek,
            lost_device_id,
            display_name,
        };
        offer.validate()?;
        Ok(offer)
    }

    fn validate(&self) -> Result<(), DeviceJoinError> {
        if self.format_version != FORMAT_VERSION_V1
            || self.suite_version != SUITE_PQ_V1
            || self.display_name.trim().is_empty()
            || self.display_name.chars().count() > MAX_DISPLAY_NAME_CHARS
        {
            return Err(DeviceJoinError::InvalidPayload);
        }
        let root = self.root_pk()?;
        let emergency = self.emergency_pk()?;
        if root == emergency {
            return Err(DeviceJoinError::IdentityMismatch);
        }
        let _ = self.new_device_bundle()?;
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceAuthorizationResponse {
    format_version: u8,
    suite_version: u8,
    registry_cert: Vec<u8>,
    active_device_certs: Vec<Vec<u8>>,
    new_device_cert: Vec<u8>,
    root_pk: Vec<u8>,
    emergency_pk: Vec<u8>,
    display_name: String,
}

impl DeviceAuthorizationResponse {
    pub fn new(
        registry_cert: &RegistryCertificate,
        active_device_certs: &[DeviceCertificate],
        new_device_cert: &DeviceCertificate,
        root_pk: &MlDsa44PublicKey,
        emergency_pk: &MlDsa44PublicKey,
        display_name: String,
    ) -> Result<Self, DeviceJoinError> {
        let response = Self {
            format_version: FORMAT_VERSION_V1,
            suite_version: SUITE_PQ_V1,
            registry_cert: registry_cert.to_bytes()?,
            active_device_certs: active_device_certs
                .iter()
                .map(|cert| cert.to_bytes().map_err(DeviceJoinError::from))
                .collect::<Result<Vec<_>, _>>()?,
            new_device_cert: new_device_cert.to_bytes()?,
            root_pk: root_pk.as_bytes().to_vec(),
            emergency_pk: emergency_pk.as_bytes().to_vec(),
            display_name,
        };
        response.validate()?;
        Ok(response)
    }

    pub fn registry_certificate(&self) -> Result<RegistryCertificate, DeviceJoinError> {
        RegistryCertificate::from_bytes(&self.registry_cert).map_err(Into::into)
    }

    pub fn root_pk(&self) -> Result<MlDsa44PublicKey, DeviceJoinError> {
        MlDsa44PublicKey::from_bytes(&self.root_pk).map_err(Into::into)
    }

    pub fn emergency_pk(&self) -> Result<MlDsa44PublicKey, DeviceJoinError> {
        MlDsa44PublicKey::from_bytes(&self.emergency_pk).map_err(Into::into)
    }

    pub fn display_name(&self) -> &str {
        &self.display_name
    }

    pub fn active_certificates(&self) -> Result<Vec<DeviceCertificate>, DeviceJoinError> {
        self.active_device_certs
            .iter()
            .map(|bytes| DeviceCertificate::from_bytes(bytes).map_err(DeviceJoinError::from))
            .collect()
    }

    pub fn to_bytes(&self) -> Result<Vec<u8>, DeviceJoinError> {
        self.validate()?;
        let mut out = Vec::new();
        out.extend_from_slice(RESPONSE_MAGIC);
        out.push(self.format_version);
        out.push(self.suite_version);
        put_u16(&mut out, self.registry_cert.len())?;
        out.extend_from_slice(&self.registry_cert);
        out.push(
            u8::try_from(self.active_device_certs.len())
                .map_err(|_| DeviceJoinError::InvalidPayload)?,
        );
        for cert in &self.active_device_certs {
            put_u16(&mut out, cert.len())?;
            out.extend_from_slice(cert);
        }
        put_u16(&mut out, self.new_device_cert.len())?;
        out.extend_from_slice(&self.new_device_cert);
        out.extend_from_slice(&self.root_pk);
        out.extend_from_slice(&self.emergency_pk);
        put_u16(&mut out, self.display_name.len())?;
        out.extend_from_slice(self.display_name.as_bytes());
        Ok(out)
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, DeviceJoinError> {
        if bytes.len() > MAX_PAYLOAD_BYTES {
            return Err(DeviceJoinError::InvalidPayload);
        }
        let mut reader = Reader::new(bytes);
        reader.magic(RESPONSE_MAGIC)?;
        let format_version = reader.u8()?;
        let suite_version = reader.u8()?;
        let registry_len = reader.u16()? as usize;
        let registry_cert = reader.take(registry_len)?.to_vec();
        let active_count = reader.u8()? as usize;
        if active_count > 10 {
            return Err(DeviceJoinError::InvalidPayload);
        }
        let mut active_device_certs = Vec::with_capacity(active_count);
        for _ in 0..active_count {
            let len = reader.u16()? as usize;
            active_device_certs.push(reader.take(len)?.to_vec());
        }
        let new_cert_len = reader.u16()? as usize;
        let new_device_cert = reader.take(new_cert_len)?.to_vec();
        let root_pk = reader.take(1_312)?.to_vec();
        let emergency_pk = reader.take(1_312)?.to_vec();
        let name_len = reader.u16()? as usize;
        let display_name = String::from_utf8(reader.take(name_len)?.to_vec())
            .map_err(|_| DeviceJoinError::InvalidPayload)?;
        reader.finish()?;
        let response = Self {
            format_version,
            suite_version,
            registry_cert,
            active_device_certs,
            new_device_cert,
            root_pk,
            emergency_pk,
            display_name,
        };
        response.validate()?;
        Ok(response)
    }

    fn validate(&self) -> Result<(), DeviceJoinError> {
        if self.format_version != FORMAT_VERSION_V1
            || self.suite_version != SUITE_PQ_V1
            || self.display_name.trim().is_empty()
            || self.display_name.chars().count() > MAX_DISPLAY_NAME_CHARS
        {
            return Err(DeviceJoinError::InvalidPayload);
        }
        let registry = self.registry_certificate()?;
        let root_pk = self.root_pk()?;
        let emergency_pk = self.emergency_pk()?;
        let active = self.active_certificates()?;
        let new_cert = DeviceCertificate::from_bytes(&self.new_device_cert)?;
        if !active.iter().any(|cert| cert == &new_cert) {
            return Err(DeviceJoinError::IdentityMismatch);
        }
        let now = u64::MAX;
        let pin = PinnedIdentityState::from_initial_pin(
            registry.identity_id,
            root_pk.clone(),
            emergency_pk.clone(),
            &registry,
            &active,
            now,
        )?;
        if pin.emergency_pk() != &emergency_pk || pin.root_pk() != &root_pk {
            return Err(DeviceJoinError::IdentityMismatch);
        }
        Ok(())
    }
}

fn put_u16(out: &mut Vec<u8>, value: usize) -> Result<(), DeviceJoinError> {
    let value = u16::try_from(value).map_err(|_| DeviceJoinError::InvalidPayload)?;
    out.extend_from_slice(&value.to_be_bytes());
    Ok(())
}

struct Reader<'a> {
    bytes: &'a [u8],
    offset: usize,
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, offset: 0 }
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], DeviceJoinError> {
        let end = self
            .offset
            .checked_add(len)
            .ok_or(DeviceJoinError::InvalidPayload)?;
        let value = self
            .bytes
            .get(self.offset..end)
            .ok_or(DeviceJoinError::InvalidPayload)?;
        self.offset = end;
        Ok(value)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], DeviceJoinError> {
        self.take(N)?
            .try_into()
            .map_err(|_| DeviceJoinError::InvalidPayload)
    }

    fn u8(&mut self) -> Result<u8, DeviceJoinError> {
        Ok(self.array::<1>()?[0])
    }

    fn u16(&mut self) -> Result<u16, DeviceJoinError> {
        Ok(u16::from_be_bytes(self.array::<2>()?))
    }

    fn magic(&mut self, expected: &[u8; 4]) -> Result<(), DeviceJoinError> {
        if self.take(4)? != expected {
            return Err(DeviceJoinError::InvalidPayload);
        }
        Ok(())
    }

    fn finish(&self) -> Result<(), DeviceJoinError> {
        if self.offset != self.bytes.len() {
            return Err(DeviceJoinError::InvalidPayload);
        }
        Ok(())
    }
}
