// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

use subtle::ConstantTimeEq;

use crate::card::ContactCard;
use crate::contact::Contact;
use crate::crypto::SymmetricKey;
use crate::crypto::hybrid_kem::HybridKemKeyPair;
use crate::recovery::root_delegated_enrollment::{
    EnrollmentIdentity, GuardianEnrollmentError, GuardianEnrollmentOffer,
    GuardianEnrollmentResponse, contact_key_context, guardian_enrollment_sas,
};
use crate::recovery::root_delegated_guardians::open_local_guardian_share;
use crate::recovery::root_delegated_wire::emergency_pk_fingerprint;
use crate::{ExchangeTransport, ProximityConfidence};

use super::super::super::error::{VauchiError, VauchiResult};
use super::super::ProfileEngine;

#[derive(Debug)]
pub struct GuardianEnrollmentBatch {
    pub responses: [Vec<u8>; 3],
    pub sas: [String; 3],
    pub contact_ids: [String; 3],
}

impl ProfileEngine {
    pub fn create_guardian_enrollment_offer(
        &self,
        recipient_kem: &HybridKemKeyPair,
        ceremony_id: [u8; 16],
    ) -> VauchiResult<Vec<u8>> {
        let identity = self.current_enrollment_identity()?;
        GuardianEnrollmentOffer::new(ceremony_id, identity, &recipient_kem.public_key())
            .and_then(|offer| offer.to_bytes())
            .map_err(enrollment_error)
    }

    pub fn enroll_three_guardians(
        &self,
        offer_bytes: [&[u8]; 3],
        emergency_seed: &[u8; 32],
        ceremony_id: [u8; 16],
    ) -> VauchiResult<GuardianEnrollmentBatch> {
        if self.in_duress_mode() {
            return Err(VauchiError::InvalidState(
                "duress profile holds no guardian recovery authority".into(),
            ));
        }
        let now = self.clock.unix_seconds();
        let offers = [
            GuardianEnrollmentOffer::from_bytes(offer_bytes[0], now),
            GuardianEnrollmentOffer::from_bytes(offer_bytes[1], now),
            GuardianEnrollmentOffer::from_bytes(offer_bytes[2], now),
        ];
        let [first, second, third] = offers;
        let offers = [
            first.map_err(enrollment_error)?,
            second.map_err(enrollment_error)?,
            third.map_err(enrollment_error)?,
        ];
        if offers
            .iter()
            .any(|offer| offer.ceremony_id() != &ceremony_id)
        {
            return Err(VauchiError::InvalidState(
                "guardian enrollment ceremony mismatch".into(),
            ));
        }
        let ids = offers
            .each_ref()
            .map(|offer| hex::encode(offer.identity().identity_id()));
        if ids[0] == ids[1] || ids[0] == ids[2] || ids[1] == ids[2] {
            return Err(VauchiError::InvalidState(
                "guardian enrollment requires three distinct identities".into(),
            ));
        }
        let own_identity_id = self
            .own_root_delegated_state()?
            .ok_or(VauchiError::IdentityNotInitialized)?;
        if ids.contains(&hex::encode(own_identity_id.identity_id())) {
            return Err(VauchiError::InvalidState(
                "an owner cannot enroll itself as a guardian".into(),
            ));
        }
        for id in &ids {
            if self.get_contact(id)?.is_some() {
                return Err(VauchiError::InvalidState(
                    "guardian enrollment contact already exists".into(),
                ));
            }
        }
        let validated = offers.each_ref().map(|offer| offer.validate(now));
        let [first, second, third] = validated;
        let validated = [
            first.map_err(enrollment_error)?,
            second.map_err(enrollment_error)?,
            third.map_err(enrollment_error)?,
        ];
        if validated[0].kem_pk == validated[1].kem_pk
            || validated[0].kem_pk == validated[2].kem_pk
            || validated[1].kem_pk == validated[2].kem_pk
        {
            return Err(VauchiError::InvalidState(
                "guardian enrollment requires distinct recipient keys".into(),
            ));
        }
        let packages = self.prepare_local_guardian_distribution(
            emergency_seed,
            ceremony_id,
            [
                (ids[0].as_str(), &validated[0].kem_pk),
                (ids[1].as_str(), &validated[1].kem_pk),
                (ids[2].as_str(), &validated[2].kem_pk),
            ],
        )?;
        let own_identity = self.current_enrollment_identity()?;
        let mut contacts = Vec::with_capacity(3);
        let mut responses = Vec::with_capacity(3);
        let mut sas = Vec::with_capacity(3);
        for index in 0..offers.len() {
            let (contact_encapsulation, shared_key) = validated[index]
                .kem_pk
                .encapsulate(contact_key_context())
                .map_err(|error| enrollment_error(error.into()))?;
            let shared_key = SymmetricKey::try_from_bytes(*shared_key)
                .map_err(|_| VauchiError::InvalidState("degenerate contact key".into()))?;
            let contact = Contact::from_exchange_full(
                *offers[index].identity().identity_id(),
                ContactCard::new(offers[index].identity().display_name()),
                shared_key,
                ProximityConfidence::High,
                ExchangeTransport::Qr,
                now,
            );
            contacts.push(contact);
            let response = GuardianEnrollmentResponse::new(
                ceremony_id,
                own_identity.clone(),
                &contact_encapsulation,
                &packages[index].envelope,
            )
            .and_then(|response| response.to_bytes())
            .map_err(enrollment_error)?;
            sas.push(guardian_enrollment_sas(offer_bytes[index], &response));
            responses.push(response);
        }
        self.storage.with_transaction(|| -> VauchiResult<()> {
            for (index, contact) in contacts.iter().enumerate() {
                self.add_contact(contact.clone())?;
                let identity = &offers[index].identity();
                let validated_identity = identity.validate(now).map_err(enrollment_error)?;
                self.pin_contact_root_delegated_identity(
                    &ids[index],
                    *identity.identity_id(),
                    validated_identity.root_pk,
                    validated_identity.emergency_pk,
                    &validated_identity.registry_cert,
                    &validated_identity.active_device_certs,
                )?;
            }
            self.designate_root_delegated_guardians(
                ceremony_id,
                [ids[0].as_str(), ids[1].as_str(), ids[2].as_str()],
            )?;
            Ok(())
        })?;
        let responses: [Vec<u8>; 3] = responses
            .try_into()
            .map_err(|_| VauchiError::InvalidState("guardian response count".into()))?;
        let sas: [String; 3] = sas
            .try_into()
            .map_err(|_| VauchiError::InvalidState("guardian SAS count".into()))?;
        Ok(GuardianEnrollmentBatch {
            responses,
            sas,
            contact_ids: ids,
        })
    }

    pub fn accept_guardian_enrollment_response(
        &self,
        offer_bytes: &[u8],
        recipient_kem: &HybridKemKeyPair,
        response_bytes: &[u8],
        expected_sas: &str,
    ) -> VauchiResult<String> {
        if self.in_duress_mode() {
            return Err(VauchiError::InvalidState(
                "duress profile holds no guardian recovery authority".into(),
            ));
        }
        let now = self.clock.unix_seconds();
        let offer =
            GuardianEnrollmentOffer::from_bytes(offer_bytes, now).map_err(enrollment_error)?;
        if recipient_kem.public_key() != offer.kem_public_key().map_err(enrollment_error)? {
            return Err(VauchiError::InvalidState(
                "guardian enrollment recipient key does not match the offer".into(),
            ));
        }
        let response = GuardianEnrollmentResponse::from_bytes(response_bytes, now)
            .map_err(enrollment_error)?;
        if offer.ceremony_id() != response.ceremony_id() {
            return Err(VauchiError::InvalidState(
                "guardian enrollment ceremony mismatch".into(),
            ));
        }
        let actual_sas = guardian_enrollment_sas(offer_bytes, response_bytes);
        if !bool::from(actual_sas.as_bytes().ct_eq(expected_sas.as_bytes())) {
            return Err(VauchiError::InvalidState(
                "guardian enrollment short authentication string mismatch".into(),
            ));
        }
        let validated = response.validate(now).map_err(enrollment_error)?;
        if validated.guardian_share_envelope.ceremony_id != *offer.ceremony_id() {
            return Err(VauchiError::InvalidState(
                "guardian share ceremony mismatch".into(),
            ));
        }
        let expected_fp =
            emergency_pk_fingerprint(validated.identity.pin.emergency_pk().as_bytes())
                .map_err(|e| VauchiError::InvalidState(e.to_string()))?;
        if validated.guardian_share_envelope.emergency_pk_fp != expected_fp {
            return Err(VauchiError::InvalidState(
                "guardian share emergency fingerprint mismatch".into(),
            ));
        }
        let _kept = open_local_guardian_share(recipient_kem, &validated.guardian_share_envelope)
            .map_err(|e| VauchiError::InvalidState(e.to_string()))?;
        let shared_key = recipient_kem
            .decapsulate(&validated.contact_encapsulation, contact_key_context())
            .map_err(|error| enrollment_error(error.into()))?;
        let shared_key = SymmetricKey::try_from_bytes(*shared_key)
            .map_err(|_| VauchiError::InvalidState("degenerate contact key".into()))?;
        let contact = Contact::from_exchange_full(
            *response.identity().identity_id(),
            ContactCard::new(response.identity().display_name()),
            shared_key,
            ProximityConfidence::High,
            ExchangeTransport::Qr,
            now,
        );
        let contact_id = contact.id().to_string();
        if self.get_contact(&contact_id)?.is_some() {
            return Err(VauchiError::InvalidState(
                "guardian enrollment contact already exists".into(),
            ));
        }
        self.storage.with_transaction(|| -> VauchiResult<()> {
            self.add_contact(contact)?;
            self.pin_contact_root_delegated_identity(
                &contact_id,
                *response.identity().identity_id(),
                validated.identity.root_pk,
                validated.identity.emergency_pk,
                &validated.identity.registry_cert,
                &validated.identity.active_device_certs,
            )?;
            self.store_kept_guardian_share(recipient_kem, &validated.guardian_share_envelope)
        })?;
        Ok(contact_id)
    }

    fn current_enrollment_identity(&self) -> VauchiResult<EnrollmentIdentity> {
        let own = self
            .own_root_delegated_state()?
            .ok_or(VauchiError::IdentityNotInitialized)?;
        let registry = own
            .current_registry()
            .ok_or_else(|| VauchiError::InvalidState("current registry is unavailable".into()))?;
        let own_card = self
            .own_card()?
            .ok_or(VauchiError::IdentityNotInitialized)?;
        EnrollmentIdentity::new(
            *own.identity_id(),
            own.root_pk(),
            own.emergency_pk(),
            registry,
            own.active_device_certs(),
            own_card.display_name().to_string(),
        )
        .map_err(enrollment_error)
    }
}

fn enrollment_error(error: GuardianEnrollmentError) -> VauchiError {
    VauchiError::InvalidState(error.to_string())
}
