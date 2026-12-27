// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! VRS01 — compile-time zeroize contract (ADR-002/ADR-019).
//!
//! Every type carrying secret key material must implement
//! `ZeroizeOnDrop`; this file is the enumerated, reviewable list. A
//! listed type without the trait fails to compile. The runtime contract also
//! requires drop glue, preventing a marker-only `ZeroizeOnDrop`
//! implementation from passing. New secret types must be added here in the
//! same MR that introduces them.
//! Page: `_private/docs/lint-errors/vrs01-zeroize-contract.md`
//!
//! Deliberately NOT listed (each with its reason):
//! - `ConfirmationEscrowKeys` — carries only public hex gate/slot
//!   hashes, no key material.
//! - `DoubleRatchetState` — secret material at rest (ADR-015) but a
//!   compound state whose derive needs per-field work; tracked in
//!   `problems/2026-07-05-prose-rules-to-deterministic-lints/`.

use zeroize::ZeroizeOnDrop;

fn has_zeroizing_drop<T: ZeroizeOnDrop>() -> bool {
    std::mem::needs_drop::<T>()
}

// @internal
#[test]
fn secret_type_contract() {
    assert!(has_zeroizing_drop::<vauchi_core::crypto::SymmetricKey>());
    assert!(has_zeroizing_drop::<
        vauchi_core::crypto::signing::SigningKeyPair,
    >());
    assert!(has_zeroizing_drop::<
        vauchi_core::crypto::shredding::ShreddingMasterKey,
    >());
    assert!(has_zeroizing_drop::<vauchi_core::crypto::ChainKey>());
    assert!(has_zeroizing_drop::<vauchi_core::crypto::MessageKey>());
    assert!(has_zeroizing_drop::<
        vauchi_core::crypto::cek::ContentEncryptionKey,
    >());
    assert!(has_zeroizing_drop::<
        vauchi_core::exchange::transport::protocol::SharedKey,
    >());
    assert!(has_zeroizing_drop::<vauchi_core::identifiers::MailboxToken>());
    assert!(has_zeroizing_drop::<
        vauchi_core::sync::device_sync::ContactSyncData,
    >());
    assert!(has_zeroizing_drop::<
        vauchi_core::exchange::escrow::EscrowKeys,
    >());
    assert!(has_zeroizing_drop::<vauchi_core::crypto::shamir::Share>());
    assert!(has_zeroizing_drop::<vauchi_core::BackupKeyShard>());
    // vauchi/private#1392: an ordinary device's group secret.
    assert!(has_zeroizing_drop::<vauchi_core::identity::OrdinaryIdentity>());
    // Added by vauchi/private#817: these derive ZeroizeOnDrop but were not
    // listed, so removing their derive went unnoticed.
    assert!(has_zeroizing_drop::<vauchi_core::BackupKey>());
    assert!(has_zeroizing_drop::<
        vauchi_core::crypto::ratchet::SerializedRatchetState,
    >());
    assert!(has_zeroizing_drop::<vauchi_core::platform::SealedSecret>());
    assert!(has_zeroizing_drop::<vauchi_core::api::RelayExchangeOffer>());
    assert!(has_zeroizing_drop::<vauchi_core::crypto::X25519KeyPair>());
    // ADR-089 Slice 1/2 (vauchi/private#1664): seed payload, post-quantum signing,
    // hybrid KEM, and guardian recovery seed/share containers.
    assert!(has_zeroizing_drop::<
        vauchi_core::recovery::root_delegated_wire::SeedPayload,
    >());
    assert!(has_zeroizing_drop::<
        vauchi_core::crypto::pq_signing::MlDsa44KeyPair,
    >());
    assert!(has_zeroizing_drop::<
        vauchi_core::crypto::hybrid_kem::HybridKemKeyPair,
    >());
    assert!(has_zeroizing_drop::<
        vauchi_core::recovery::root_delegated_primitives::RootSeedBundle,
    >());
    assert!(has_zeroizing_drop::<
        vauchi_core::recovery::root_delegated_primitives::OpenedGuardianShare,
    >());
    assert!(has_zeroizing_drop::<
        vauchi_core::recovery::root_delegated_primitives::ReconstructedEmergencySeed,
    >());
    // ADR-089 Slice 4 (vauchi/private#1664): ephemeral root/emergency custody.
    assert!(has_zeroizing_drop::<
        vauchi_core::recovery::root_delegated_custody::EphemeralRootCustody,
    >());
    assert!(has_zeroizing_drop::<
        vauchi_core::recovery::root_delegated_custody::EphemeralEmergencyCustody,
    >());
    // ADR-089 Slice 5 (vauchi/private#1664): paper root backup, ordinary device
    // keys, short-lived root authorization session, and own persisted record.
    assert!(has_zeroizing_drop::<
        vauchi_core::recovery::root_delegated_setup::PaperRootBackup,
    >());
    assert!(has_zeroizing_drop::<
        vauchi_core::recovery::root_delegated_setup::NewOrdinaryDeviceKeys,
    >());
    assert!(has_zeroizing_drop::<
        vauchi_core::recovery::root_delegated_setup::RootAuthorizationSession,
    >());
    assert!(has_zeroizing_drop::<
        vauchi_core::recovery::root_delegated_setup::OwnRootDelegatedRecord,
    >());
    assert!(has_zeroizing_drop::<
        vauchi_core::recovery::root_delegated_setup::RootDelegatedSetupResult,
    >());
    // ADR-089 Slice 6 (vauchi/private#1664): guardian-held decrypted share.
    assert!(has_zeroizing_drop::<
        vauchi_core::recovery::root_delegated_guardians::KeptGuardianShare,
    >());
    // ADR-089 Slice 7 (vauchi/private#1664): ephemeral guardian recovery session
    // and atomic emergency rotation result.
    assert!(has_zeroizing_drop::<
        vauchi_core::recovery::root_delegated_recovery::GuardianRecoverySession,
    >());
    assert!(has_zeroizing_drop::<
        vauchi_core::recovery::root_delegated_recovery::GuardianRecoveryRotationResult,
    >());
    // ADR-089 Slice 8 (vauchi/private#1664): trusted guardian revocation result.
    assert!(has_zeroizing_drop::<
        vauchi_core::recovery::root_delegated_maintenance::TrustedGuardianRevocationResult,
    >());
}

fn wiped_when_dropped<T: ZeroizeOnDrop>(_: &T) -> bool {
    std::mem::needs_drop::<T>()
}

/// A buffer a function returns holding the master seed is secret material
/// too: its callers drop it as a temporary (vauchi/private#1216).
// @internal
#[test]
fn identity_storage_bytes_are_wiped_when_dropped() {
    let identity = vauchi_core::Identity::create("Alice", 0);
    let bytes = identity.to_storage_bytes();
    assert!(wiped_when_dropped(&bytes));
    let restored = vauchi_core::Identity::from_storage_bytes(&bytes, 0).unwrap();
    assert_eq!(
        restored.signing_public_key(),
        identity.signing_public_key(),
        "the wiped buffer still round-trips the identity"
    );
}
