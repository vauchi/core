// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Per-domain persistence views.
//!
//! Each `*Store<'a>` borrows the shared connection, encryption key, and clock
//! from [`Storage`](super::Storage) and exposes only one domain's operations,
//! turning the domain↔persistence boundary into a type-level one. Stores are
//! constructed solely by accessors on `Storage` (e.g. `Storage::recovery`).
//!
//! Rollout is phased — see problem record
//! `2026-06-09-storage-per-domain-store-boundaries`.

mod activity_log;
mod block_wipe;
mod card_ordering;
mod consent;
mod contact;
mod contact_display;
mod contact_ops;
mod contact_row;
mod decoy;
mod delivery;
mod device;
mod device_delivery;
mod device_link_ceremony;
mod emergency;
mod field_notes;
mod genesis_limit;
mod guardian_backup;
pub(super) mod identity;
mod kept_blobs;
mod labels;
mod mask_public_values;
mod mask_seed;
pub(super) mod notice;
mod ohttp_cache;
mod owed_pictures;
mod own_card;
pub(in crate::storage) mod own_device_notice;
mod pending;
mod place;
pub(super) mod ratchet;
pub(super) mod receive_inbox;
mod receive_tokens;
mod recovery;
mod registry_activation;
mod replay;
mod retry;
mod root_delegated_guardian;
mod root_delegated_own;
mod root_delegated_pending_setup;
mod root_delegated_pin;
mod safety_alert;
mod self_removal;
pub(in crate::storage) mod stream;
mod sync;
mod sync_journal;
mod tag;
mod ux;

pub use activity_log::ActivityLogStore;
pub use block_wipe::{BlockWipe, BlockWipeStore, WipeState};
pub use consent::ConsentStore;
pub use contact::ContactStore;
pub use contact_ops::RevokedSender;
pub use decoy::DecoyStore;
pub use delivery::DeliveryStore;
pub use device::DeviceStore;
pub use device_delivery::DeviceDeliveryStore;
pub use device_link_ceremony::{
    DeviceLinkCeremonyStore, HostLinkCeremonyRecord, HostLinkCeremonyState,
    JoinerLinkCeremonyRecord,
};
pub use emergency::EmergencyStore;
pub use field_notes::FieldNoteStore;
pub use genesis_limit::{
    GENESIS_CONTACT_ATTEMPTS_PER_WINDOW, GENESIS_GLOBAL_ATTEMPTS_PER_WINDOW, GENESIS_WINDOW_SECS,
    GenesisLimitStore,
};
pub(crate) use guardian_backup::designator_tag;
pub use guardian_backup::{GuardianBackupStore, KeptPiece};
pub use identity::{FailedUnlocks, IdentityStore};
pub use kept_blobs::KeptBlobStore;
pub use labels::LabelStore;
pub use mask_public_values::{MaskPublicValues, MaskPublicValuesStore};
pub use mask_seed::{MaskSeed, MaskSeedStore};
#[cfg(feature = "notice-core")]
pub(crate) use notice::{NoticeRuntimeDraft, NoticeRuntimeSnapshot};
#[cfg(feature = "notice-core")]
pub use notice::{NoticeSnapshot, NoticeWrite};
pub use notice::{NoticeStateKind, NoticeStore};
pub use ohttp_cache::OhttpCacheStore;
pub use owed_pictures::OwedPictureStore;
pub use own_card::OwnCardStore;
pub use own_device_notice::{OwnDeviceNoticeKind, OwnDeviceNoticeStore};
#[cfg(feature = "notice-core")]
pub use own_device_notice::{OwnDeviceNoticeSnapshot, OwnDeviceNoticeWrite};
pub use pending::PendingStore;
pub use place::PlaceStore;
pub use ratchet::RatchetStore;
pub use receive_inbox::{InboxItem, InboxItems, RECEIVE_INBOX_CAPACITY, ReceiveInboxStore};
pub use receive_tokens::ReceiveTokenStore;
pub use recovery::RecoveryStore;
pub use replay::ReplayStore;
pub use retry::RetryStore;
pub use root_delegated_guardian::RootDelegatedGuardianStore;
pub use root_delegated_own::RootDelegatedOwnStore;
pub use root_delegated_pending_setup::{PendingRootSetupRecord, RootDelegatedPendingSetupStore};
pub use root_delegated_pin::RootDelegatedPinStore;
pub use safety_alert::{GenesisFactWrite, SafetyAlertFactStore, StoredSafetyAlertFact};
pub use self_removal::{SelfRemovalState, SelfRemovalStore};
#[cfg(feature = "notice-core")]
pub use stream::{OwnItemFailure, StreamOutboxSnapshot, StreamStore};
pub use sync::{ReceiveCheckpoint, ReceiveScope, SyncStore};
pub use sync_journal::{
    ContactCardRevisionRow, MAX_PARKED_ITEMS_PER_CONTACT, MAX_PARKED_ITEMS_PER_PROFILE,
    ParkedSyncItem,
};
pub use tag::TagStore;
pub use ux::UxStore;

fn run_in_savepoint<T>(
    conn: &rusqlite::Connection,
    name: &str,
    log_target: &str,
    work: impl FnOnce() -> Result<T, super::StorageError>,
) -> Result<T, super::StorageError> {
    conn.execute_batch(&format!("SAVEPOINT {name}"))?;
    let outcome = work().and_then(|value| {
        conn.execute_batch(&format!("RELEASE SAVEPOINT {name}"))?;
        Ok(value)
    });
    if outcome.is_err()
        && let Err(rollback) = conn.execute_batch(&format!(
            "ROLLBACK TO SAVEPOINT {name}; RELEASE SAVEPOINT {name};"
        ))
    {
        tracing::warn!(
            target: "vauchi.storage",
            store = log_target,
            savepoint = name,
            error = %rollback,
            "savepoint rollback failed"
        );
    }
    outcome
}
