// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

use sha2::{Digest, Sha256};

use crate::crypto::hybrid_kem::{
    HybridKemEncapsulation, HybridKemError, HybridKemPublicKey, ML_KEM_768_CT_LEN,
};
use crate::crypto::pq_signing::{MlDsa44PublicKey, PqSigningError};
use crate::recovery::root_delegated_certificates::{PinnedIdentityState, RootDelegatedCertError};
use crate::recovery::root_delegated_guardians::GuardianShareEnvelope;
use crate::recovery::root_delegated_wire::{
    DeviceCertificate, FORMAT_VERSION_V1, RegistryCertificate, RootDelegatedWireError, SUITE_PQ_V1,
};

const MAX_PAYLOAD_BYTES: usize = 65_536;
const OFFER_MAGIC: &[u8; 4] = b"VGEO";
const RESPONSE_MAGIC: &[u8; 4] = b"VGER";
const MAX_DISPLAY_NAME_CHARS: usize = 100;
const CONTACT_KEY_CONTEXT: &[u8] = b"vauchi-guardian-enrollment-contact-v1";
const SAS_DOMAIN: &[u8] = b"vauchi-guardian-enrollment-sas-v1";

pub fn guardian_enrollment_ceremony_id(identity_id: &[u8; 32]) -> [u8; 16] {
    let digest = Sha256::new()
        .chain_update(b"vauchi-guardian-enrollment-ceremony-v1")
        .chain_update(identity_id)
        .finalize();
    let mut ceremony_id = [0_u8; 16];
    for (dest, src) in ceremony_id.iter_mut().zip(digest.iter()) {
        *dest = *src;
    }
    ceremony_id
}

#[derive(Debug, thiserror::Error)]
pub enum GuardianEnrollmentError {
    #[error("invalid guardian enrollment payload")]
    InvalidPayload,
    #[error("guardian enrollment ceremony mismatch")]
    CeremonyMismatch,
    #[error("guardian enrollment short authentication string mismatch")]
    SasMismatch,
    #[error("guardian enrollment certificate error: {0}")]
    Certificate(#[from] RootDelegatedCertError),
    #[error("guardian enrollment signing error: {0}")]
    PqSigning(#[from] PqSigningError),
    #[error("guardian enrollment wire error: {0}")]
    Wire(#[from] RootDelegatedWireError),
    #[error("guardian enrollment hybrid KEM error: {0}")]
    HybridKem(#[from] HybridKemError),
    #[error("guardian enrollment serialization error")]
    Serialization,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnrollmentIdentity {
    identity_id: [u8; 32],
    root_pk: Vec<u8>,
    emergency_pk: Vec<u8>,
    registry_cert: Vec<u8>,
    active_device_certs: Vec<Vec<u8>>,
    display_name: String,
}

impl EnrollmentIdentity {
    pub fn new(
        identity_id: [u8; 32],
        root_pk: &MlDsa44PublicKey,
        emergency_pk: &MlDsa44PublicKey,
        registry_cert: &RegistryCertificate,
        active_device_certs: &[DeviceCertificate],
        display_name: String,
    ) -> Result<Self, GuardianEnrollmentError> {
        let identity = Self {
            identity_id,
            root_pk: root_pk.as_bytes().to_vec(),
            emergency_pk: emergency_pk.as_bytes().to_vec(),
            registry_cert: registry_cert.to_bytes()?,
            active_device_certs: active_device_certs
                .iter()
                .map(|cert| cert.to_bytes().map_err(GuardianEnrollmentError::from))
                .collect::<Result<Vec<_>, _>>()?,
            display_name,
        };
        identity.validate(u64::MAX)?;
        Ok(identity)
    }

    pub fn identity_id(&self) -> &[u8; 32] {
        &self.identity_id
    }

    pub fn display_name(&self) -> &str {
        &self.display_name
    }

    fn to_bytes(&self) -> Result<Vec<u8>, GuardianEnrollmentError> {
        self.validate(u64::MAX)?;
        let mut out = Vec::new();
        out.extend_from_slice(&self.identity_id);
        out.extend_from_slice(&self.root_pk);
        out.extend_from_slice(&self.emergency_pk);
        put_u16(&mut out, self.registry_cert.len())?;
        out.extend_from_slice(&self.registry_cert);
        out.push(
            u8::try_from(self.active_device_certs.len())
                .map_err(|_| GuardianEnrollmentError::InvalidPayload)?,
        );
        for cert in &self.active_device_certs {
            put_u16(&mut out, cert.len())?;
            out.extend_from_slice(cert);
        }
        put_u16(&mut out, self.display_name.len())?;
        out.extend_from_slice(self.display_name.as_bytes());
        Ok(out)
    }

    fn from_bytes(reader: &mut Reader<'_>) -> Result<Self, GuardianEnrollmentError> {
        let identity_id = reader.array::<32>()?;
        let root_pk = reader.take(1_312)?.to_vec();
        let emergency_pk = reader.take(1_312)?.to_vec();
        let registry_len = reader.u16()? as usize;
        let registry_cert = reader.take(registry_len)?.to_vec();
        let active_count = reader.u8()? as usize;
        if active_count > 10 {
            return Err(GuardianEnrollmentError::InvalidPayload);
        }
        let mut active_device_certs = Vec::with_capacity(active_count);
        for _ in 0..active_count {
            let len = reader.u16()? as usize;
            active_device_certs.push(reader.take(len)?.to_vec());
        }
        let name_len = reader.u16()? as usize;
        let display_name = String::from_utf8(reader.take(name_len)?.to_vec())
            .map_err(|_| GuardianEnrollmentError::InvalidPayload)?;
        Ok(Self {
            identity_id,
            root_pk,
            emergency_pk,
            registry_cert,
            active_device_certs,
            display_name,
        })
    }

    pub(crate) fn validate(
        &self,
        now: u64,
    ) -> Result<ValidatedEnrollmentIdentity, GuardianEnrollmentError> {
        if self.display_name.trim().is_empty()
            || self.display_name.chars().count() > MAX_DISPLAY_NAME_CHARS
        {
            return Err(GuardianEnrollmentError::InvalidPayload);
        }
        let root_pk = MlDsa44PublicKey::from_bytes(&self.root_pk)?;
        let emergency_pk = MlDsa44PublicKey::from_bytes(&self.emergency_pk)?;
        let registry_cert = RegistryCertificate::from_bytes(&self.registry_cert)?;
        let active_device_certs = self
            .active_device_certs
            .iter()
            .map(|bytes| {
                DeviceCertificate::from_bytes(bytes).map_err(GuardianEnrollmentError::from)
            })
            .collect::<Result<Vec<_>, _>>()?;
        let pin = PinnedIdentityState::from_initial_pin(
            self.identity_id,
            root_pk.clone(),
            emergency_pk.clone(),
            &registry_cert,
            &active_device_certs,
            now,
        )?;
        Ok(ValidatedEnrollmentIdentity {
            pin,
            root_pk,
            emergency_pk,
            registry_cert,
            active_device_certs,
        })
    }
}

#[cfg_attr(not(feature = "storage"), allow(dead_code))]
pub(crate) struct ValidatedEnrollmentIdentity {
    pub pin: PinnedIdentityState,
    pub root_pk: MlDsa44PublicKey,
    pub emergency_pk: MlDsa44PublicKey,
    pub registry_cert: RegistryCertificate,
    pub active_device_certs: Vec<DeviceCertificate>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuardianEnrollmentOffer {
    format_version: u8,
    suite_version: u8,
    ceremony_id: [u8; 16],
    identity: EnrollmentIdentity,
    kem_x25519_pk: [u8; 32],
    kem_mlkem_ek: Vec<u8>,
}

impl GuardianEnrollmentOffer {
    pub fn new(
        ceremony_id: [u8; 16],
        identity: EnrollmentIdentity,
        kem_pk: &HybridKemPublicKey,
    ) -> Result<Self, GuardianEnrollmentError> {
        let offer = Self {
            format_version: FORMAT_VERSION_V1,
            suite_version: SUITE_PQ_V1,
            ceremony_id,
            identity,
            kem_x25519_pk: *kem_pk.x25519_pk(),
            kem_mlkem_ek: kem_pk.mlkem_ek().to_vec(),
        };
        offer.validate(u64::MAX)?;
        Ok(offer)
    }

    pub fn ceremony_id(&self) -> &[u8; 16] {
        &self.ceremony_id
    }

    pub fn identity(&self) -> &EnrollmentIdentity {
        &self.identity
    }

    pub fn kem_public_key(&self) -> Result<HybridKemPublicKey, GuardianEnrollmentError> {
        HybridKemPublicKey::from_parts(self.kem_x25519_pk, &self.kem_mlkem_ek).map_err(Into::into)
    }

    pub fn to_bytes(&self) -> Result<Vec<u8>, GuardianEnrollmentError> {
        self.validate(u64::MAX)?;
        let mut out = Vec::new();
        out.extend_from_slice(OFFER_MAGIC);
        out.push(self.format_version);
        out.push(self.suite_version);
        out.extend_from_slice(&self.ceremony_id);
        out.extend_from_slice(&self.identity.to_bytes()?);
        out.extend_from_slice(&self.kem_x25519_pk);
        out.extend_from_slice(&self.kem_mlkem_ek);
        Ok(out)
    }

    pub fn from_bytes(bytes: &[u8], now: u64) -> Result<Self, GuardianEnrollmentError> {
        if bytes.len() > MAX_PAYLOAD_BYTES {
            return Err(GuardianEnrollmentError::InvalidPayload);
        }
        let mut reader = Reader::new(bytes);
        reader.magic(OFFER_MAGIC)?;
        let format_version = reader.u8()?;
        let suite_version = reader.u8()?;
        let ceremony_id = reader.array::<16>()?;
        let identity = EnrollmentIdentity::from_bytes(&mut reader)?;
        let kem_x25519_pk = reader.array::<32>()?;
        let kem_mlkem_ek = reader.take(1_184)?.to_vec();
        reader.finish()?;
        let offer = Self {
            format_version,
            suite_version,
            ceremony_id,
            identity,
            kem_x25519_pk,
            kem_mlkem_ek,
        };
        offer.validate(now)?;
        Ok(offer)
    }

    pub(crate) fn validate(&self, now: u64) -> Result<ValidatedOffer, GuardianEnrollmentError> {
        if self.format_version != FORMAT_VERSION_V1 || self.suite_version != SUITE_PQ_V1 {
            return Err(GuardianEnrollmentError::InvalidPayload);
        }
        self.identity.validate(now)?;
        Ok(ValidatedOffer {
            kem_pk: self.kem_public_key()?,
        })
    }
}

#[cfg_attr(not(feature = "storage"), allow(dead_code))]
pub(crate) struct ValidatedOffer {
    pub kem_pk: HybridKemPublicKey,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuardianEnrollmentResponse {
    format_version: u8,
    suite_version: u8,
    ceremony_id: [u8; 16],
    identity: EnrollmentIdentity,
    sender_x25519_pk: [u8; 32],
    mlkem_ciphertext: Vec<u8>,
    guardian_share_envelope: Vec<u8>,
}

impl GuardianEnrollmentResponse {
    pub fn new(
        ceremony_id: [u8; 16],
        identity: EnrollmentIdentity,
        contact_encapsulation: &HybridKemEncapsulation,
        guardian_share_envelope: &GuardianShareEnvelope,
    ) -> Result<Self, GuardianEnrollmentError> {
        let response = Self {
            format_version: FORMAT_VERSION_V1,
            suite_version: SUITE_PQ_V1,
            ceremony_id,
            identity,
            sender_x25519_pk: contact_encapsulation.sender_x25519_pk,
            mlkem_ciphertext: contact_encapsulation.mlkem_ciphertext.to_vec(),
            guardian_share_envelope: guardian_share_envelope.to_bytes()?,
        };
        response.validate(u64::MAX)?;
        Ok(response)
    }

    pub fn ceremony_id(&self) -> &[u8; 16] {
        &self.ceremony_id
    }

    pub fn identity(&self) -> &EnrollmentIdentity {
        &self.identity
    }

    pub fn guardian_share_envelope(
        &self,
    ) -> Result<GuardianShareEnvelope, GuardianEnrollmentError> {
        GuardianShareEnvelope::from_bytes(&self.guardian_share_envelope)
            .map_err(|_| GuardianEnrollmentError::InvalidPayload)
    }

    pub fn to_bytes(&self) -> Result<Vec<u8>, GuardianEnrollmentError> {
        self.validate(u64::MAX)?;
        let mut out = Vec::new();
        out.extend_from_slice(RESPONSE_MAGIC);
        out.push(self.format_version);
        out.push(self.suite_version);
        out.extend_from_slice(&self.ceremony_id);
        out.extend_from_slice(&self.identity.to_bytes()?);
        out.extend_from_slice(&self.sender_x25519_pk);
        out.extend_from_slice(&self.mlkem_ciphertext);
        put_u16(&mut out, self.guardian_share_envelope.len())?;
        out.extend_from_slice(&self.guardian_share_envelope);
        Ok(out)
    }

    pub fn from_bytes(bytes: &[u8], now: u64) -> Result<Self, GuardianEnrollmentError> {
        if bytes.len() > MAX_PAYLOAD_BYTES {
            return Err(GuardianEnrollmentError::InvalidPayload);
        }
        let mut reader = Reader::new(bytes);
        reader.magic(RESPONSE_MAGIC)?;
        let format_version = reader.u8()?;
        let suite_version = reader.u8()?;
        let ceremony_id = reader.array::<16>()?;
        let identity = EnrollmentIdentity::from_bytes(&mut reader)?;
        let sender_x25519_pk = reader.array::<32>()?;
        let mlkem_ciphertext = reader.take(1_088)?.to_vec();
        let share_len = reader.u16()? as usize;
        let guardian_share_envelope = reader.take(share_len)?.to_vec();
        reader.finish()?;
        let response = Self {
            format_version,
            suite_version,
            ceremony_id,
            identity,
            sender_x25519_pk,
            mlkem_ciphertext,
            guardian_share_envelope,
        };
        response.validate(now)?;
        Ok(response)
    }

    pub(crate) fn validate(&self, now: u64) -> Result<ValidatedResponse, GuardianEnrollmentError> {
        if self.format_version != FORMAT_VERSION_V1
            || self.suite_version != SUITE_PQ_V1
            || self.mlkem_ciphertext.len() != ML_KEM_768_CT_LEN
            || self.guardian_share_envelope.len() > MAX_PAYLOAD_BYTES
        {
            return Err(GuardianEnrollmentError::InvalidPayload);
        }
        let guardian_share_envelope = self.guardian_share_envelope()?;
        if guardian_share_envelope.ceremony_id != self.ceremony_id {
            return Err(GuardianEnrollmentError::CeremonyMismatch);
        }
        let mlkem_ciphertext: [u8; ML_KEM_768_CT_LEN] = self
            .mlkem_ciphertext
            .as_slice()
            .try_into()
            .map_err(|_| GuardianEnrollmentError::InvalidPayload)?;
        Ok(ValidatedResponse {
            identity: self.identity.validate(now)?,
            contact_encapsulation: HybridKemEncapsulation {
                sender_x25519_pk: self.sender_x25519_pk,
                mlkem_ciphertext,
            },
            guardian_share_envelope,
        })
    }
}

#[cfg_attr(not(feature = "storage"), allow(dead_code))]
pub(crate) struct ValidatedResponse {
    pub identity: ValidatedEnrollmentIdentity,
    pub contact_encapsulation: HybridKemEncapsulation,
    pub guardian_share_envelope: GuardianShareEnvelope,
}

fn put_u16(out: &mut Vec<u8>, value: usize) -> Result<(), GuardianEnrollmentError> {
    let value = u16::try_from(value).map_err(|_| GuardianEnrollmentError::InvalidPayload)?;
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

    fn take(&mut self, len: usize) -> Result<&'a [u8], GuardianEnrollmentError> {
        let end = self
            .offset
            .checked_add(len)
            .ok_or(GuardianEnrollmentError::InvalidPayload)?;
        let value = self
            .bytes
            .get(self.offset..end)
            .ok_or(GuardianEnrollmentError::InvalidPayload)?;
        self.offset = end;
        Ok(value)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], GuardianEnrollmentError> {
        self.take(N)?
            .try_into()
            .map_err(|_| GuardianEnrollmentError::InvalidPayload)
    }

    fn u8(&mut self) -> Result<u8, GuardianEnrollmentError> {
        Ok(self.array::<1>()?[0])
    }

    fn u16(&mut self) -> Result<u16, GuardianEnrollmentError> {
        Ok(u16::from_be_bytes(self.array::<2>()?))
    }

    fn magic(&mut self, expected: &[u8; 4]) -> Result<(), GuardianEnrollmentError> {
        if self.take(4)? != expected {
            return Err(GuardianEnrollmentError::InvalidPayload);
        }
        Ok(())
    }

    fn finish(&self) -> Result<(), GuardianEnrollmentError> {
        if self.offset != self.bytes.len() {
            return Err(GuardianEnrollmentError::InvalidPayload);
        }
        Ok(())
    }
}

pub fn guardian_enrollment_sas(offer_bytes: &[u8], response_bytes: &[u8]) -> String {
    let mut hash = Sha256::new();
    hash.update(SAS_DOMAIN);
    hash.update(offer_bytes);
    hash.update(response_bytes);
    let bytes = hash.finalize();
    let prefix: [u8; 4] = bytes
        .get(..4)
        .and_then(|prefix| prefix.try_into().ok())
        .unwrap_or([0; 4]);
    let number = u32::from_be_bytes(prefix) % 1_000_000;
    format!("{number:06}")
}

pub fn contact_key_context() -> &'static [u8] {
    CONTACT_KEY_CONTEXT
}
