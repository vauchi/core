// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

use crate::recovery::root_delegated_certificates::verify_recovery_challenge;
use crate::recovery::root_delegated_device_join::{
    DeviceAuthorizationResponse, DeviceJoinChallengeAuthorization, DeviceJoinOffer,
    DeviceJoinSession,
};
use crate::recovery::root_delegated_recovery::verify_recovery_challenge_sas;
use crate::recovery::root_delegated_setup::OrdinaryDevicePublicBundle;
use crate::recovery::root_delegated_setup::{
    NewOrdinaryDeviceKeys, RootAuthorizationSession, english_words_to_indices,
};
use crate::recovery::root_delegated_wire::RootRecoveryChallenge;

use super::super::super::error::{VauchiError, VauchiResult};
use super::super::ProfileEngine;

impl ProfileEngine {
    pub fn start_device_join_challenge(&self, ttl_secs: u64) -> VauchiResult<DeviceJoinSession> {
        if self.in_duress_mode() {
            return Err(VauchiError::InvalidState(
                "duress profile cannot start device join".into(),
            ));
        }
        DeviceJoinSession::start(self.clock.unix_seconds(), ttl_secs)
            .map_err(|e| VauchiError::InvalidState(e.to_string()))
    }

    pub fn authorize_device_join_challenge_with_root(
        &self,
        challenge_bytes: &[u8],
        confirmed_sas: &str,
        root_words: &str,
        lost_device_id: Option<[u8; 32]>,
    ) -> VauchiResult<DeviceJoinChallengeAuthorization> {
        if self.in_duress_mode() {
            return Err(VauchiError::InvalidState(
                "duress profile holds no root authorization".into(),
            ));
        }
        let challenge = RootRecoveryChallenge::from_bytes(challenge_bytes)
            .map_err(|_| VauchiError::InvalidState("invalid device join challenge".into()))?;
        verify_recovery_challenge_sas(&challenge, confirmed_sas)
            .map_err(|_| VauchiError::InvalidState("device join SAS mismatch".into()))?;
        let verified = verify_recovery_challenge(&challenge, self.clock.unix_seconds())
            .map_err(|_| VauchiError::InvalidState("device join challenge expired".into()))?;
        let new_device = OrdinaryDevicePublicBundle {
            device_id: *verified.new_device_id(),
            device_signing_pk: verified.new_device_signing_pk().clone(),
            device_kem_pk: verified.new_device_kem_pk().clone(),
        };
        let own = self
            .own_root_delegated_state()?
            .ok_or(VauchiError::IdentityNotInitialized)?;
        let own_card = self
            .own_card()?
            .ok_or(VauchiError::IdentityNotInitialized)?;
        let offer = DeviceJoinOffer::new(
            *own.identity_id(),
            own.root_pk(),
            own.emergency_pk(),
            &new_device,
            lost_device_id,
            own_card.display_name().to_string(),
        )
        .and_then(|offer| offer.to_bytes())
        .map_err(|e| VauchiError::InvalidState(e.to_string()))?;
        let response = self.authorize_device_join_with_root(&offer, root_words)?;
        Ok(DeviceJoinChallengeAuthorization { offer, response })
    }

    pub fn join_with_device_join_session(
        &mut self,
        session: &mut DeviceJoinSession,
        offer_bytes: &[u8],
        response_bytes: &[u8],
    ) -> VauchiResult<()> {
        let offer = DeviceJoinOffer::from_bytes(offer_bytes)
            .map_err(|e| VauchiError::InvalidState(e.to_string()))?;
        let verified = verify_recovery_challenge(session.challenge(), self.clock.unix_seconds())
            .map_err(|_| VauchiError::InvalidState("device join challenge expired".into()))?;
        let expected = OrdinaryDevicePublicBundle {
            device_id: *verified.new_device_id(),
            device_signing_pk: verified.new_device_signing_pk().clone(),
            device_kem_pk: verified.new_device_kem_pk().clone(),
        };
        let offered = offer
            .new_device_bundle()
            .map_err(|e| VauchiError::InvalidState(e.to_string()))?;
        if offered != expected {
            return Err(VauchiError::InvalidState(
                "device join offer does not match this session".into(),
            ));
        }
        let device_keys = session
            .take_device_keys()
            .map_err(|_| VauchiError::InvalidState("device join session already used".into()))?;
        self.join_with_root_signed_response(device_keys, offer_bytes, response_bytes)
    }

    pub fn authorize_device_join_with_root(
        &self,
        offer_bytes: &[u8],
        root_words: &str,
    ) -> VauchiResult<Vec<u8>> {
        if self.in_duress_mode() {
            return Err(VauchiError::InvalidState(
                "duress profile holds no root authorization".into(),
            ));
        }
        let offer = DeviceJoinOffer::from_bytes(offer_bytes)
            .map_err(|e| VauchiError::InvalidState(e.to_string()))?;
        let own = self
            .own_root_delegated_state()?
            .ok_or(VauchiError::IdentityNotInitialized)?;
        if own.identity_id() != offer.identity_id()
            || own.root_pk()
                != &offer
                    .root_pk()
                    .map_err(|e| VauchiError::InvalidState(e.to_string()))?
            || own.emergency_pk()
                != &offer
                    .emergency_pk()
                    .map_err(|e| VauchiError::InvalidState(e.to_string()))?
        {
            return Err(VauchiError::InvalidState(
                "device join identity does not match this device".into(),
            ));
        }
        let indices = english_words_to_indices(root_words)
            .map_err(|e| VauchiError::InvalidState(e.to_string()))?;
        let session = RootAuthorizationSession::unlock_from_paper_indices(&indices, own.root_pk())
            .map_err(|e| VauchiError::InvalidState(e.to_string()))?;
        let new_device = offer
            .new_device_bundle()
            .map_err(|e| VauchiError::InvalidState(e.to_string()))?;
        let authorization = match offer.lost_device_id() {
            Some(lost_id) => {
                self.authorize_device_replace_with_root(session, *lost_id, new_device, None)?
            }
            None => self.authorize_device_add_with_root(session, new_device, None)?,
        };
        let new_cert = authorization.added_device_cert().ok_or_else(|| {
            VauchiError::InvalidState("authorized device certificate missing".into())
        })?;
        let own_after = self
            .own_root_delegated_state()?
            .ok_or(VauchiError::IdentityNotInitialized)?;
        let own_card = self
            .own_card()?
            .ok_or(VauchiError::IdentityNotInitialized)?;
        DeviceAuthorizationResponse::new(
            authorization.registry_cert(),
            own_after.active_device_certs(),
            new_cert,
            own_after.root_pk(),
            own_after.emergency_pk(),
            own_card.display_name().to_string(),
        )
        .and_then(|response| response.to_bytes())
        .map_err(|e| VauchiError::InvalidState(e.to_string()))
    }

    pub fn join_with_root_signed_response(
        &mut self,
        device_keys: NewOrdinaryDeviceKeys,
        offer_bytes: &[u8],
        response_bytes: &[u8],
    ) -> VauchiResult<()> {
        if self.in_duress_mode() {
            return Err(VauchiError::InvalidState(
                "duress profile cannot join a root-delegated identity".into(),
            ));
        }
        let offer = DeviceJoinOffer::from_bytes(offer_bytes)
            .map_err(|e| VauchiError::InvalidState(e.to_string()))?;
        let response = DeviceAuthorizationResponse::from_bytes(response_bytes)
            .map_err(|e| VauchiError::InvalidState(e.to_string()))?;
        let registry = response
            .registry_certificate()
            .map_err(|e| VauchiError::InvalidState(e.to_string()))?;
        if registry.identity_id != *offer.identity_id()
            || response
                .root_pk()
                .map_err(|e| VauchiError::InvalidState(e.to_string()))?
                != offer
                    .root_pk()
                    .map_err(|e| VauchiError::InvalidState(e.to_string()))?
            || response
                .emergency_pk()
                .map_err(|e| VauchiError::InvalidState(e.to_string()))?
                != offer
                    .emergency_pk()
                    .map_err(|e| VauchiError::InvalidState(e.to_string()))?
        {
            return Err(VauchiError::InvalidState(
                "device authorization response does not match the join offer".into(),
            ));
        }
        self.join_root_delegated_as_ordinary_device(
            device_keys,
            response
                .root_pk()
                .map_err(|e| VauchiError::InvalidState(e.to_string()))?,
            response
                .emergency_pk()
                .map_err(|e| VauchiError::InvalidState(e.to_string()))?,
            &registry,
            &response
                .active_certificates()
                .map_err(|e| VauchiError::InvalidState(e.to_string()))?,
            response.display_name(),
        )?;
        self.mark_onboarding_complete()?;
        Ok(())
    }
}
