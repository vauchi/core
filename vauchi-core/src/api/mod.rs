// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Vauchi API Layer
//!
//! High-level API for the Vauchi privacy-focused contact card exchange library.
//!
//! # Overview
//!
//! The API layer provides a clean, easy-to-use interface that coordinates:
//! - Identity management
//! - Contact card operations
//! - Contact management
//! - Synchronization and networking
//! - Event handling
//!
//! # Example
//!
//! ```ignore
//! use vauchi_core::api::{Vauchi, VauchiConfig};
//! use vauchi_core::contact_card::{ContactField, FieldType};
//!
//! // Create Vauchi with default configuration
//! let mut wb = Vauchi::new(VauchiConfig::default())?;
//!
//! // Create identity
//! wb.create_identity("Alice")?;
//!
//! // Update contact card
//! let mut card = wb.own_card()?.unwrap();
//! card.add_field(ContactField::new(FieldType::Email, "email", "alice@example.com"));
//! wb.update_own_card(&card)?;
//!
//! // List contacts
//! let contacts = wb.list_contacts()?;
//! println!("You have {} contacts", contacts.len());
//! ```
//!
//! # Module Structure
//!
//! - `error` - Error types for the API layer
//! - `config` - Configuration types
//! - `events` - Event system for callbacks
//! - `contact_manager` - High-level contact operations
//! - `send_phase` - Per-cycle relay send worker for `Vauchi::sync()`
//! - `vauchi` - Main Vauchi orchestrator

pub mod app_password;
pub mod emergency;
pub mod locked_receive;
#[cfg(feature = "network-http")]
pub(crate) mod relay_transport;
pub mod storage_reset;

#[cfg(feature = "testing")]
pub mod deletion;
#[cfg(not(feature = "testing"))]
mod deletion;

#[cfg(feature = "testing")]
pub mod config;
#[cfg(not(feature = "testing"))]
mod config;

#[cfg(feature = "testing")]
pub mod consent;
#[cfg(not(feature = "testing"))]
mod consent;

#[cfg(feature = "testing")]
pub mod contact_manager;
#[cfg(not(feature = "testing"))]
mod contact_manager;

#[cfg(feature = "testing")]
pub mod error;
#[cfg(not(feature = "testing"))]
mod error;

#[cfg(feature = "testing")]
pub mod events;
#[cfg(not(feature = "testing"))]
mod events;

#[cfg(feature = "testing")]
pub mod gdpr;
#[cfg(not(feature = "testing"))]
mod gdpr;

#[cfg(feature = "testing")]
pub mod heirloom;
#[cfg(not(feature = "testing"))]
mod heirloom;

#[cfg(feature = "testing")]
pub mod pre_signed;
#[cfg(not(feature = "testing"))]
mod pre_signed;

#[cfg(feature = "testing")]
pub mod shred;
#[cfg(not(feature = "testing"))]
mod shred;

#[cfg(feature = "testing")]
pub mod send_phase;
#[cfg(not(feature = "testing"))]
mod send_phase;

#[cfg(feature = "testing")]
pub mod vauchi;
#[cfg(not(feature = "testing"))]
mod vauchi;

#[cfg(feature = "testing")]
pub mod sync;
#[cfg(not(feature = "testing"))]
mod sync;

// Identity Deletion
pub use deletion::{
    DeletionChoice, DeletionError, DeletionManager, DeletionResult, delete_identity_data,
};

// Consent
pub use consent::{ConsentManager, ConsentRecord, ConsentStatus, ConsentType};

// GDPR
pub use gdpr::{
    GDPR_EXPORT_VERSION, GDPR_SALT_LEN, GdprExport, encrypt_export, export_all_data,
    export_encrypted, import_encrypted,
};

// Paper heirloom (private#363)
pub use heirloom::{
    HeirloomBook, HeirloomContact, HeirloomField, HeirloomText, render_heirloom_html,
};

// Pre-signed shred messages
pub use pre_signed::{PreSignedPurgeRequest, legacy_pre_signed_file};

// Shred Manager
pub use shred::{
    PurgeSender, RevocationSender, ShredError, ShredManager, ShredReport, ShredToken,
    ShredVerification, WidgetConfirmationMode, widget_panic_shred,
};

// Error types
pub use error::{UpdateAudience, VauchiError, VauchiResult};

// Configuration
pub use config::{
    BackgroundBudget, OhttpConfig, RecoveryConfig, RelayConfig, SyncConfig, VauchiConfig,
};

// Events
mod activity_log_writer;
pub use activity_log_writer::ActivityLogWriter;
pub use events::{EventCallback, EventDispatcher, EventOrigin, HandlerId, VauchiEvent};

// Contact Manager
pub use contact_manager::ContactManager;

// Send phase
pub use send_phase::{SendPhase, SyncResult};

// Sync Application Services
pub use sync::{
    CardUpdateError, CardUpdateResult, CeremonyRevokeOutcome, DeviceLinkFinalizeError,
    DeviceSyncOrchestrator, FinalizedDeviceLink, FinalizedDeviceLinkChannel, ReceiveOutcome,
    ReceivedAlert, RegistryReplyNeeded, SyncError, SyncManager, process_card_updates,
    process_single_card_update, process_single_card_update_for_device,
};

// App Password / Duress PIN
pub use app_password::{AppPasswordConfig, AuthResult};

// Emergency Broadcast System
pub use crate::emergency::MAX_TRUSTED_CONTACTS;
pub use emergency::BroadcastResult;

// Vauchi
pub use vauchi::unlock_wait::{UNLOCK_ATTEMPTS_BEFORE_A_WAIT, UnlockWait};
pub use vauchi::{
    ArrivalsWhileSealed, AuthMode, AuthSession, BIOMETRIC_UNLOCK_MIN_DURATION, BackupProgress,
    BiometricUnlockOutcome, DeviceInfo, DeviceLinkResult, DeviceRemoval, DuressUnlock,
    ExchangeQrData, GroupDraft, HandBackRestoreStatus, ImportResult, ImportWarning,
    InPersonHandBack, LinkAdoptOutcome, ProfileEngine, RecoveryClaimContact, RecoveryReadiness,
    RekeyAnswerTaken, RekeyDelivery, RekeyWait, SearchFacets, SetupProgress, Vauchi, VauchiBuilder,
    VauchiSyncOutcome, WeakCredential, guardian_backups_are_delivered, validate_duress_pin,
};
#[cfg(feature = "network-http")]
pub use vauchi::{
    FetchPath, LinkExchange, LinkExchangeProgress, PERIODIC_SYNC_INTERVAL_SECONDS,
    PERIODIC_SYNC_MAX_RETRIES, RekeyOfferTaken, RelayExchangeOffer, RelayExchangeResult,
};
#[cfg(all(feature = "testing", feature = "network-http"))]
pub use vauchi::{InjectedStoreFailure, OwnItemFault};
