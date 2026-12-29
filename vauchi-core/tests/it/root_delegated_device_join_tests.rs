// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

use vauchi_core::api::Vauchi;
use vauchi_core::recovery::root_delegated_device_join::DeviceJoinOffer;
use vauchi_core::recovery::root_delegated_setup::{
    NewOrdinaryDeviceKeys, RootDelegatedSetupResult,
};

fn make_host() -> (Vauchi, RootDelegatedSetupResult) {
    let mut vauchi = Vauchi::in_memory().unwrap();
    let setup = vauchi
        .create_root_delegated_identity("Alice", "Phone 1")
        .expect("host identity");
    (vauchi, setup)
}

// @scenario: root_delegated_recovery :: Routine device replacement with the root preserves retained devices and retires the lost phone
#[test]
fn test_device_add_and_lost_phone_replace_join_with_root_signed_response() {
    let (host, setup) = make_host();
    let new_keys = NewOrdinaryDeviceKeys::generate();
    let new_device_id = *new_keys.device_id();
    let offer = DeviceJoinOffer::new(
        *setup.identity_id(),
        setup.root_pk(),
        setup.emergency_pk(),
        &new_keys.public_bundle(),
        None,
        "Alice".into(),
    )
    .and_then(|offer| offer.to_bytes())
    .expect("join offer");
    let words = setup.paper_root().to_english_words().join(" ");
    let response = host
        .authorize_device_join_with_root(&offer, &words)
        .expect("root authorizes new device");
    let mut new_device = Vauchi::in_memory().unwrap();
    new_device
        .join_with_root_signed_response(new_keys, &offer, &response)
        .expect("new device joins");
    let own = new_device
        .own_root_delegated_state()
        .unwrap()
        .expect("new ordinary state");
    assert_eq!(own.this_device_id(), &new_device_id);
    assert_eq!(own.registry_seq(), 2);
    assert!(
        new_device
            .sign_daily_update_with_device_key(1, b"new")
            .is_ok()
    );
    assert!(host.sign_daily_update_with_device_key(1, b"host").is_ok());

    let replacement_keys = NewOrdinaryDeviceKeys::generate();
    let replacement_id = *replacement_keys.device_id();
    let replacement_offer = DeviceJoinOffer::new(
        *setup.identity_id(),
        setup.root_pk(),
        setup.emergency_pk(),
        &replacement_keys.public_bundle(),
        Some(new_device_id),
        "Alice".into(),
    )
    .and_then(|offer| offer.to_bytes())
    .expect("replacement offer");
    let replacement_response = host
        .authorize_device_join_with_root(&replacement_offer, &words)
        .expect("root authorizes replacement");
    let mut replacement = Vauchi::in_memory().unwrap();
    replacement
        .join_with_root_signed_response(replacement_keys, &replacement_offer, &replacement_response)
        .expect("replacement joins");
    let own = replacement
        .own_root_delegated_state()
        .unwrap()
        .expect("replacement state");
    assert_eq!(own.this_device_id(), &replacement_id);
    assert!(own.retired_device_ids().contains(&new_device_id));
    assert!(
        own.active_device_certs()
            .iter()
            .any(|cert| cert.device_id == replacement_id)
    );
}

// @scenario: root_delegated_recovery :: Stale sequences, conflicting authorizations, and unknown versions fail closed
#[test]
fn test_join_refusals_leave_clean_device_uninitialized() {
    let (host, setup) = make_host();
    let new_keys = NewOrdinaryDeviceKeys::generate();
    let offer = DeviceJoinOffer::new(
        *setup.identity_id(),
        setup.root_pk(),
        setup.emergency_pk(),
        &new_keys.public_bundle(),
        None,
        "Alice".into(),
    )
    .and_then(|offer| offer.to_bytes())
    .expect("join offer");
    assert!(
        host.authorize_device_join_with_root(&offer, "abandon")
            .is_err()
    );

    let (_other, other_setup) = make_host();
    let mismatched = DeviceJoinOffer::new(
        *other_setup.identity_id(),
        other_setup.root_pk(),
        other_setup.emergency_pk(),
        &new_keys.public_bundle(),
        None,
        "Alice".into(),
    )
    .and_then(|offer| offer.to_bytes())
    .expect("mismatched offer");
    assert!(
        host.authorize_device_join_with_root(&mismatched, "unused")
            .is_err()
    );

    let mut invalid_flag = offer.clone();
    let lost_flag_index = invalid_flag.len() - (1 + 2 + "Alice".len());
    invalid_flag[lost_flag_index] = 2;
    assert!(DeviceJoinOffer::from_bytes(&invalid_flag).is_err());

    let words = setup.paper_root().to_english_words().join(" ");
    let response = host
        .authorize_device_join_with_root(&offer, &words)
        .expect("authorization response");
    let mut trailing = response;
    trailing.push(0);
    let mut clean = Vauchi::in_memory().unwrap();
    assert!(
        clean
            .join_with_root_signed_response(new_keys, &offer, &trailing)
            .is_err()
    );
    assert!(clean.own_root_delegated_state().unwrap().is_none());
}

// @scenario: root_delegated_recovery :: Routine device replacement with the root preserves retained devices and retires the lost phone
#[test]
fn test_challenge_bootstrap_authorizes_clean_device_with_sas_and_root() {
    let (host, setup) = make_host();
    let mut clean = Vauchi::in_memory().unwrap();
    let mut session = clean
        .start_device_join_challenge(300)
        .expect("join session");
    let challenge = session.challenge().to_bytes().expect("challenge bytes");
    let wrong_sas = if session.sas() == "000000" {
        "000001"
    } else {
        "000000"
    };
    let words = setup.paper_root().to_english_words().join(" ");

    assert!(
        host.authorize_device_join_challenge_with_root(&challenge, wrong_sas, &words, None,)
            .is_err()
    );
    assert!(clean.own_root_delegated_state().unwrap().is_none());

    let mut expired = session.challenge().clone();
    expired.created_at = 1;
    expired.expires_at = 2;
    assert!(
        host.authorize_device_join_challenge_with_root(
            &expired.to_bytes().unwrap(),
            session.sas(),
            &words,
            None,
        )
        .is_err()
    );

    let authorization = host
        .authorize_device_join_challenge_with_root(&challenge, session.sas(), &words, None)
        .expect("SAS and root authorize challenge");
    clean
        .join_with_device_join_session(&mut session, &authorization.offer, &authorization.response)
        .expect("clean device joins from challenge");

    assert!(clean.own_root_delegated_state().unwrap().is_some());
    assert!(
        clean
            .sign_daily_update_with_device_key(1, b"bootstrap")
            .is_ok()
    );

    let original_device_id = *clean
        .own_root_delegated_state()
        .unwrap()
        .unwrap()
        .this_device_id();
    let mut replacement = Vauchi::in_memory().unwrap();
    let mut replacement_session = replacement
        .start_device_join_challenge(300)
        .expect("replacement session");
    let authorization = host
        .authorize_device_join_challenge_with_root(
            &replacement_session.challenge().to_bytes().unwrap(),
            replacement_session.sas(),
            &words,
            Some(original_device_id),
        )
        .expect("replacement authorization");
    replacement
        .join_with_device_join_session(
            &mut replacement_session,
            &authorization.offer,
            &authorization.response,
        )
        .expect("replacement joins");
    assert!(
        replacement
            .own_root_delegated_state()
            .unwrap()
            .unwrap()
            .retired_device_ids()
            .contains(&original_device_id)
    );
    assert!(
        replacement
            .join_with_device_join_session(
                &mut replacement_session,
                &authorization.offer,
                &authorization.response,
            )
            .is_err(),
        "a consumed session cannot authorize another join"
    );
}

// @scenario: root_delegated_recovery :: Stale sequences, conflicting authorizations, and unknown versions fail closed
#[test]
fn test_challenge_bootstrap_refuses_expired_or_mismatched_join_offer() {
    let (host, setup) = make_host();
    let mut clean = Vauchi::in_memory().unwrap();
    let mut session = clean
        .start_device_join_challenge(300)
        .expect("join session");
    let words = setup.paper_root().to_english_words().join(" ");
    let authorization = host
        .authorize_device_join_challenge_with_root(
            &session.challenge().to_bytes().unwrap(),
            session.sas(),
            &words,
            None,
        )
        .expect("authorize challenge");

    let other_keys = NewOrdinaryDeviceKeys::generate();
    let mismatched_offer = DeviceJoinOffer::new(
        *setup.identity_id(),
        setup.root_pk(),
        setup.emergency_pk(),
        &other_keys.public_bundle(),
        None,
        "Alice".into(),
    )
    .and_then(|offer| offer.to_bytes())
    .unwrap();
    assert!(
        clean
            .join_with_device_join_session(
                &mut session,
                &mismatched_offer,
                &authorization.response,
            )
            .is_err()
    );
    assert!(clean.own_root_delegated_state().unwrap().is_none());
}

// @scenario: root_delegated_recovery :: Duress profile holds no recovery authority and refuses recovery operations
#[test]
fn test_device_join_challenge_refuses_duress_profile() {
    let mut vauchi = Vauchi::in_memory().unwrap();
    vauchi.create_identity("Alice").unwrap();
    vauchi.setup_app_password("Real-Pass-1234!").unwrap();
    vauchi
        .setup_duress_pin_with_biometric_unlock("482913")
        .unwrap();
    vauchi.authenticate("482913").unwrap();
    assert!(vauchi.start_device_join_challenge(300).is_err());
    assert!(
        vauchi
            .authorize_device_join_challenge_with_root(b"", "", "", None)
            .is_err()
    );
}
