// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Vauchi Orchestrator
//!
//! Main entry point for the Vauchi API.

mod block;
mod builder;
#[cfg(feature = "notice-core")]
mod cohort_exchange;
#[cfg(all(feature = "notice-core", feature = "network-http"))]
pub(in crate::api) mod cohort_runtime;
#[cfg(all(feature = "testing", feature = "network-http"))]
pub use cohort_runtime::{InjectedStoreFailure, OwnItemFault};
mod contact_annotations;
mod contacts;
mod deletion_sync;
mod device_link_adopt;
mod device_removal;
mod devices;
mod duress_concealment;
mod duress_cover;
mod duress_policy;
#[cfg(feature = "network-http")]
mod duress_worker;
mod emergency;
#[cfg(feature = "network-http")]
mod escrow_exchange;
mod exchange;
#[cfg(feature = "network-http")]
mod exchange_relay;
mod export_check;
mod features;
mod full_backup;
mod heirloom;
mod identity;
mod import;
mod item_rejection;
#[cfg(feature = "network-http")]
mod link_exchange;
mod loss_safeguards;
pub use loss_safeguards::{LossSafeguards, RECENT_BACKUP_SECS};
mod mask_foreground;
mod merge;
mod ohttp_key_error;
mod onboarding;
mod personal_data;
pub(in crate::api) mod pictures;
mod places;
mod propagation;
#[cfg(feature = "network-http")]
mod receive_routing;
mod reciprocity_send;
#[cfg(feature = "network-http")]
mod recovery;
mod recovery_offline;
mod sync_apply;
mod sync_apply_events;
pub use recovery_offline::RecoveryClaimContact;
pub use recovery_rekey::{RekeyAnswerTaken, RekeyDelivery, RekeyWait};
#[cfg(feature = "network-http")]
pub use recovery_rekey_inbound::RekeyOfferTaken;
mod guardian_backup;
pub use guardian_backup::guardian_backups_are_delivered;
mod guardian_restore;
mod recovery_mode;
pub use recovery_mode::{BackupProgress, HandBackRestoreStatus, InPersonHandBack};
mod recovery_passphrase;
mod recovery_rekey;
#[cfg(feature = "network-http")]
mod recovery_rekey_inbound;
mod recovery_rekey_siblings;
mod registry_push;
mod registry_sibling_apply;
#[cfg(feature = "network-http")]
mod relay_purge;
mod resync;
mod sealed_events;
mod sealed_profile;
mod sealing;
mod unlock_wait;
pub use unlock_wait::{UNLOCK_ATTEMPTS_BEFORE_A_WAIT, UnlockWait};
mod search;
mod security;
mod setup;
mod storage_keys;
#[cfg(feature = "network-http")]
mod sync_delayed;
#[cfg(feature = "network-http")]
mod sync_http;
mod tags;
mod user_presence;
mod visibility;

pub use builder::VauchiBuilder;
pub use device_link_adopt::LinkAdoptOutcome;
pub use device_removal::DeviceRemoval;
pub use devices::{DeviceInfo, DeviceLinkResult};
pub use exchange::ExchangeQrData;
#[cfg(feature = "network-http")]
pub use exchange_relay::{RelayExchangeOffer, RelayExchangeResult};
pub use import::{ImportResult, ImportWarning};
#[cfg(feature = "network-http")]
pub use link_exchange::{LinkExchange, LinkExchangeProgress};
#[cfg(all(feature = "network-http", feature = "testing"))]
pub use receive_routing::process_received_blobs;
#[cfg(feature = "network-http")]
#[allow(unused_imports)]
// re-exported for integration tests; lint can't see external consumers
pub use receive_routing::{BlobOutcome, incoming_update_events};
pub use sealed_events::ArrivalsWhileSealed;
pub use search::SearchFacets;
pub use security::{BIOMETRIC_UNLOCK_MIN_DURATION, validate_duress_pin};
pub use setup::SetupProgress;
#[cfg(feature = "network-http")]
pub use sync_delayed::FetchPath;
#[cfg(feature = "network-http")]
pub use sync_http::{PERIODIC_SYNC_INTERVAL_SECONDS, PERIODIC_SYNC_MAX_RETRIES};
pub use tags::GroupDraft;

use std::sync::Arc;

use crate::clock::{Clock, SystemClock};
use crate::crypto::SymmetricKey;
use crate::identity::Identity;
use crate::monotonic::{MonotonicClock, SystemMonotonicClock};
use crate::rng::{OsSecureRng, SecureRng};
use crate::sleeper::{Sleeper, SystemSleeper};
use crate::storage::{SecureStorage, Storage};

use super::config::VauchiConfig;
use super::error::{VauchiError, VauchiResult};
use super::events::EventDispatcher;

/// Recovery readiness assessment.
///
/// Aggregates the count of recovery-trusted contacts against the configured
/// threshold, so clients can display readiness without computing it inline.
#[derive(Debug, Clone)]
pub struct RecoveryReadiness {
    /// Number of contacts marked as recovery-trusted.
    pub trusted_count: usize,
    /// The recovery threshold from configuration.
    pub threshold: u32,
    /// Whether the user has enough trusted contacts for recovery.
    pub is_ready: bool,
    /// How many more trusted contacts are needed (`threshold - trusted_count`, saturating).
    pub shortfall: usize,
}

/// Authentication mode for the Vauchi instance.
///
/// Determines which data is shown to the user. The password system is
/// opt-in: without a password, the mode is `Unauthenticated` and behaves
/// identically to the legacy (pre-password) behavior.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum AuthMode {
    /// The normal (real) password was used — show real contacts.
    Normal,
    /// The duress PIN was used — show decoy contacts only.
    Duress,
    /// No password is set — backward-compatible, show real contacts.
    Unauthenticated,
}

pub use crate::emergency::{BiometricUnlockOutcome, DuressUnlock, WeakCredential};
pub use duress_concealment::AuthSession;

/// Outcome of a `Vauchi::sync()` call.
#[derive(Debug)]
pub enum VauchiSyncOutcome {
    /// Sync completed — received and sent counts.
    Ok {
        received: usize,
        /// Total blobs fetched from the mailbox. Delivery diagnostics:
        /// `fetched=0` = nothing arrived (relay store/forward or token);
        /// `fetched>0` with `received=0` = arrived but rejected (decrypt).
        /// 2026-06-28-sync-delivery-sent-not-received.
        fetched: usize,
        /// Token-resolved but undecryptable.
        rejected: usize,
        /// Token-unresolved (no contact-token match).
        unresolved: usize,
        /// PII-free per-category tally of WHY rejected blobs failed
        /// (e.g. `decrypt:2,signature:1`), so the device can name the
        /// failing receive step. 2026-06-28-sync-delivery-sent-not-received.
        reject_reasons: String,
        sent: usize,
        acknowledged: usize,
        errors: Vec<String>,
        /// Version policy from relay response headers (if any).
        version_policy: Option<crate::version::VersionPolicy>,
        /// Milestones this cycle triggered (first update received, first
        /// outbound delivered). Carried on the outcome, not only as an
        /// event, so a frontend can celebrate exactly the sync that
        /// caused the moment without owning a tracker (ADR-069).
        aha_moments: Vec<crate::aha_moments::AhaMoment>,
    },
    /// Called too soon (C1 post-exchange or C2 jitter). Carries the
    /// remaining wait so a frontend can say when the next sync may run.
    TooSoon { retry_after_secs: u64 },
    /// Not connected — call connect() first.
    NotConnected,
    /// Identity not created yet.
    NoIdentity,
}

/// Main Vauchi orchestrator.
///
/// This is the primary entry point for using Vauchi. It coordinates:
/// - Identity management
/// - Contact management
/// - Synchronization
/// - Event dispatching
///
/// # Example
///
/// ```ignore
/// use vauchi_core::api::{Vauchi, VauchiConfig};
///
/// // Create Vauchi with default config
/// let mut wb = Vauchi::new(VauchiConfig::default())?;
///
/// // Create identity
/// wb.create_identity("Alice")?;
///
/// // Add event handler
/// wb.add_event_handler(|event| {
///     println!("Event: {:?}", event);
/// });
///
/// // Update contact card
/// let mut card = wb.own_card()?.unwrap();
/// card.add_field(ContactField::new(FieldType::Email, "email", "alice@example.com"));
/// wb.update_own_card(&card)?;
///
/// // Connect and sync
/// wb.connect()?;
/// wb.sync()?;
/// ```
/// Key name used to store SMK in SecureStorage.
const SMK_KEY_NAME: &str = "smk";

/// Main API entry point for the Vauchi contact card system.
///
/// Holds the foreground profile's engine and forwards every call to it
/// (ADR-080 point 2): the UI and every public read, export and event API see
/// that one profile.
///
/// Transport is type-erased (ADR-030): callers no longer need to carry a
/// generic `<T: Transport>` through the call chain. `with_transport_factory()`
/// is retained for call-site compatibility but does not invoke the factory —
/// connection management will be handled separately.
pub struct Vauchi {
    foreground: ProfileEngine,
    /// The real engine while the mask is in the foreground (ADR-080): no
    /// method returns it, and nothing derefs to it.
    held: Option<ProfileEngine>,
    /// The real engine of a profile with an app password until its real
    /// unlock, while a closed stand-in is in the foreground
    /// (vauchi/private#1503): only the methods in `sealed_profile.rs` reach it.
    sealed: Option<ProfileEngine>,
    /// What the sealed engine raised, until Core writes it to that
    /// profile's activity log: no handler in front hears it.
    heard_while_sealed: sealed_events::Heard,
}

impl std::ops::Deref for Vauchi {
    type Target = ProfileEngine;

    fn deref(&self) -> &ProfileEngine {
        &self.foreground
    }
}

impl std::ops::DerefMut for Vauchi {
    fn deref_mut(&mut self) -> &mut ProfileEngine {
        &mut self.foreground
    }
}

impl Vauchi {
    /// Creates a new Vauchi instance with mock transport (for testing).
    pub fn new(config: VauchiConfig) -> VauchiResult<Self> {
        ProfileEngine::new(config).and_then(Self::over)
    }

    /// Creates a new Vauchi instance using SMK from SecureStorage for encryption.
    ///
    /// Boot flow (DP-1): Load SMK from SecureStorage → derive SEK → open Storage.
    /// Falls back to `config.storage_key` if SMK is not found in SecureStorage.
    pub fn with_secure_storage(
        config: VauchiConfig,
        secure_storage: Arc<dyn SecureStorage>,
    ) -> VauchiResult<Self> {
        ProfileEngine::with_secure_storage(config, secure_storage).and_then(Self::over)
    }

    /// Creates a new Vauchi instance with an explicit [`Clock`] and
    /// optional [`SecureStorage`]; tests pass a `FakeClock`.
    pub fn new_with(
        config: VauchiConfig,
        clock: Arc<dyn Clock>,
        rng: Arc<dyn SecureRng>,
        secure_storage: Option<Arc<dyn SecureStorage>>,
    ) -> VauchiResult<Self> {
        ProfileEngine::new_with(config, clock, rng, secure_storage).and_then(Self::over)
    }

    /// Creates a new Vauchi instance with in-memory storage (for testing).
    pub fn in_memory() -> VauchiResult<Self> {
        ProfileEngine::in_memory().and_then(Self::over)
    }

    /// In-memory Vauchi with an injected [`Clock`] (production
    /// [`SecureRng`]).
    pub fn in_memory_with_clock(clock: Arc<dyn Clock>) -> VauchiResult<Self> {
        ProfileEngine::in_memory_with_clock(clock).and_then(Self::over)
    }

    /// In-memory Vauchi with both seams injected; pass `FakeClock` and
    /// `DeterministicRng` for a deterministic fixture.
    pub fn in_memory_with_clock_and_rng(
        clock: Arc<dyn Clock>,
        rng: Arc<dyn SecureRng>,
    ) -> VauchiResult<Self> {
        ProfileEngine::in_memory_with_clock_and_rng(clock, rng).and_then(Self::over)
    }

    /// Replaces the [`Sleeper`]. Test-only: a `FakeSleeper` in a production
    /// binary erases the `BIOMETRIC_UNLOCK_MIN_DURATION` floor that defends
    /// against the duress side-channel.
    #[must_use]
    pub fn with_sleeper(self, sleeper: Arc<dyn Sleeper>) -> Self {
        self.map_engines(|engine| engine.with_sleeper(sleeper.clone()))
    }

    /// Replaces the [`MonotonicClock`]. Test-only: tests inject a
    /// `FakeMonotonicClock` to advance timeouts without waiting.
    #[must_use]
    pub fn with_monotonic(self, monotonic: Arc<dyn MonotonicClock>) -> Self {
        self.map_engines(|engine| engine.with_monotonic(monotonic.clone()))
    }

    /// Replaces the pacing of requests to the outer relay; call after
    /// `with_sleeper` and `with_monotonic`, which rebuild it.
    #[cfg(feature = "network-http")]
    #[must_use]
    pub fn with_ohttp_pacer(self, pacer: Arc<crate::network::request_pacer::RequestPacer>) -> Self {
        self.map_engines(|engine| engine.with_ohttp_pacer(pacer.clone()))
    }

    fn map_engines(self, change: impl Fn(ProfileEngine) -> ProfileEngine) -> Self {
        Vauchi {
            foreground: change(self.foreground),
            held: self.held.map(&change),
            sealed: self.sealed.map(&change),
            heard_while_sealed: self.heard_while_sealed,
        }
    }
}

impl Vauchi {
    /// Whether a guardian backup needs the recovery passphrase to open.
    pub fn guardian_backup_needs_passphrase(backup_data: &str) -> bool {
        ProfileEngine::guardian_backup_needs_passphrase(backup_data)
    }
}

/// What a device's profiles share of the relay: one OHTTP key, one pacing of
/// requests to the outer relay and one sync timing (ADR-080 point 2), so a
/// background worker's traffic keeps the device's schedule.
#[cfg(feature = "network-http")]
pub(crate) struct RelayTransport {
    /// Shared by every transport this device builds, so the outer relay's
    /// per-address limit holds across one sync's requests (private#912).
    ohttp_pacer: Arc<crate::network::request_pacer::RequestPacer>,
    /// Cached OHTTP key (loaded from Storage on connect).
    ohttp_key: Option<crate::network::OhttpClient>,
    /// Fetches and acknowledgements posted through the outer relay's delayed
    /// path, collected on later syncs (#628).
    delayed_ohttp: Arc<std::sync::Mutex<crate::network::DelayedRequests>>,
    /// Deadline before which sync() returns TooSoon.
    next_sync_allowed: Option<std::time::Instant>,
    /// Timestamp of last successful exchange (for C1 post-exchange delay).
    last_exchange_time: Option<std::time::Instant>,
    /// The last cohort sync stopped at its step bound with periods left to
    /// read, so the next sync is due at once (vauchi/private#1489). In
    /// memory only: after a restart the next sync continues from the
    /// cursor at the normal cadence.
    cohort_reads_pending: bool,
}

#[cfg(feature = "network-http")]
impl RelayTransport {
    fn shared(
        ohttp_pacer: Arc<crate::network::request_pacer::RequestPacer>,
    ) -> Arc<std::sync::Mutex<Self>> {
        Arc::new(std::sync::Mutex::new(RelayTransport {
            ohttp_pacer,
            ohttp_key: None,
            delayed_ohttp: crate::network::DelayedRequests::shared(),
            next_sync_allowed: None,
            last_exchange_time: None,
            cohort_reads_pending: false,
        }))
    }
}

/// One profile's identity, storage, events and sync state (ADR-080 point 1).
pub struct ProfileEngine {
    /// Another of the identity's devices told this one to wipe (#916);
    /// set while sync items are applied, acted on by `apply_pending_wipe`.
    wipe_requested: std::sync::atomic::AtomicBool,
    /// This device was wiped on another device's instruction (#916).
    wiped_by_another_device: bool,
    config: VauchiConfig,
    identity: Option<Identity>,
    /// What a mask engine shows for the identity: the real public ID,
    /// fingerprint and name (ADR-080 point 4). `None` for the real engine.
    shown: Option<crate::storage::MaskPublicValues>,
    /// A mask engine's password: the duress PIN that opened the session,
    /// so it confirms that PIN only. `None` for the real engine, which reads
    /// its own from storage.
    session_password: Option<crate::identity::password_config::AppPasswordConfig>,
    storage: Storage,
    /// Retain file cleanup authority after retirement so a failed wipe can retry.
    pending_wipe_database: Option<std::path::PathBuf>,
    events: Arc<EventDispatcher>,
    secure_storage: Option<Arc<dyn SecureStorage>>,
    auth_mode: AuthMode,
    auth_generation: u64,
    /// What duress mode shows of the duress and decoy setup (#462).
    concealed_duress: duress_concealment::ConcealedDuressCell,
    /// Explicit-time seam (Phase 1 / Task 1.1 of the pure-functional-core
    /// program). Every `SystemTime::now` callsite under `vauchi-core`
    /// migrates to `self.clock.now()` cluster by cluster — Step 3 follow-up
    /// MRs. Default is `SystemClock::shared()`; tests pass a `FakeClock`
    /// via `Vauchi::new_with`.
    clock: Arc<dyn Clock>,
    /// Explicit-randomness seam (Phase 1 / Task 1.2 of the pure-
    /// functional-core program). Non-crypto random draws inside
    /// `vauchi-core` will migrate to `self.rng.*` cluster by cluster
    /// — replacing the transitional `crate::rng::non_crypto_rng()`
    /// helper. Default is `OsSecureRng::shared()`; tests pass a
    /// `DeterministicRng` via `Vauchi::new_with` /
    /// `Vauchi::in_memory_with_clock_and_rng` so the engine becomes
    /// a deterministic function of `(state, input)`.
    rng: Arc<dyn SecureRng>,
    /// Explicit-suspension seam (Phase 1 / Task 1.3 of the pure-
    /// functional-core program). The last remaining suspension
    /// site under `vauchi-core/src/` — the constant-time floor in
    /// `biometric_unlock_check` — routes through `self.sleeper.sleep`.
    /// Default is `SystemSleeper::shared()` (real wall-clock floor —
    /// security-critical, see `BIOMETRIC_UNLOCK_MIN_DURATION`); tests
    /// inject a `FakeSleeper` via `Vauchi::with_sleeper` to skip
    /// the 300 ms pad while still asserting the floor was requested.
    sleeper: Arc<dyn Sleeper>,
    /// Explicit-monotonic-time seam (Phase 1 / Task 1.1b of the pure-
    /// functional-core program). Every `Instant::now()` read that
    /// drives a timeout, deadline, or retry window under `vauchi-core`
    /// migrates to `self.monotonic.now()` cluster by cluster. Default
    /// is `SystemMonotonicClock::shared()`; tests inject a
    /// `FakeMonotonicClock` via `Vauchi::with_monotonic` to advance
    /// monotonic time deterministically. Diagnostic perf-timers are
    /// exempt (see `crate::monotonic` module docs).
    monotonic: Arc<dyn MonotonicClock>,
    /// The device's relay transport, shared with the engine of every other
    /// profile on this device (ADR-080 point 2).
    #[cfg(feature = "network-http")]
    relay: Arc<std::sync::Mutex<RelayTransport>>,
    /// Wall-clock unix seconds of the last successful sync, captured via
    /// `clock().unix_seconds()` inside `update_timing_after_sync`. Resets
    /// on process restart — in-memory only. Surfaced via `last_sync_time()`
    /// so MyInfoEngine can render "Last synced X ago" without the frontend
    /// owning the timestamp (humble-UI follow-up to ios!472).
    last_sync_unix_seconds: Option<u64>,
    /// When a scheduler run last found storage locked, taken from the
    /// record it left beside the database (vauchi/private#1093). In-memory
    /// only, like `last_sync_unix_seconds`, which a later sync supersedes.
    missed_background_run_unix_seconds: Option<u64>,
    /// Wall-clock unix seconds of the last emergency broadcast. In-memory
    /// only; resets on process restart. Used to enforce
    /// `BROADCAST_COOLDOWN_SECS` without adding a new storage column for a
    /// pre-release guard.
    last_emergency_broadcast_unix_seconds: Option<u64>,
    /// The rollback guard refused this profile's notice state, at an unlock
    /// or in a sync round: only a reset goes on (vauchi/private#1492).
    notice_state_untrusted: bool,
    /// This engine is the closed stand-in in front of a sealed profile: it
    /// refuses every unlock, which only the sealed engine can take
    /// (vauchi/private#1503).
    stands_in_for_a_sealed_profile: bool,
    /// [`guardian_backups_are_delivered`], unless a test overrides it
    /// (vauchi/private#1509).
    guardian_backups_delivered: bool,
    /// In-memory cache for own-device split-window half-pairs and R15 moves.
    #[cfg(feature = "notice-core")]
    own_runtime_cache: std::sync::Mutex<cohort_runtime::OwnRuntimeCache>,
}

#[cfg(feature = "network-http")]
impl ProfileEngine {
    fn relay(&self) -> std::sync::MutexGuard<'_, RelayTransport> {
        self.relay
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn ohttp_pacer(&self) -> Arc<crate::network::request_pacer::RequestPacer> {
        self.relay().ohttp_pacer.clone()
    }

    fn delayed_ohttp(&self) -> Arc<std::sync::Mutex<crate::network::DelayedRequests>> {
        self.relay().delayed_ohttp.clone()
    }
}

impl ProfileEngine {
    /// Creates a new Vauchi instance with mock transport (for testing).
    pub(crate) fn new(config: VauchiConfig) -> VauchiResult<Self> {
        Self::init(config, None, None, None)
    }

    /// Creates a new Vauchi instance using SMK from SecureStorage for encryption.
    ///
    /// Boot flow (DP-1): Load SMK from SecureStorage → derive SEK → open Storage.
    /// Falls back to `config.storage_key` if SMK is not found in SecureStorage.
    pub(crate) fn with_secure_storage(
        config: VauchiConfig,
        secure_storage: Arc<dyn SecureStorage>,
    ) -> VauchiResult<Self> {
        Self::init(config, Some(secure_storage), None, None)
    }

    /// Creates a new Vauchi instance with an explicit [`Clock`] and
    /// optional [`SecureStorage`].
    ///
    /// Phase 1 / Task 1.1 of the pure-functional-core program plan —
    /// the test seam for the wall-clock. Production code keeps using
    /// [`Vauchi::new`] / [`Vauchi::with_secure_storage`], which wrap
    /// [`SystemClock::shared`] internally. Tests pass a `FakeClock` so
    /// the state machine becomes a deterministic function of
    /// `(state, input)` — the headline goal of the program.
    pub(crate) fn new_with(
        config: VauchiConfig,
        clock: Arc<dyn Clock>,
        rng: Arc<dyn SecureRng>,
        secure_storage: Option<Arc<dyn SecureStorage>>,
    ) -> VauchiResult<Self> {
        Self::init(config, secure_storage, Some(clock), Some(rng))
    }

    /// Internal initializer shared by all constructors.
    fn init(
        mut config: VauchiConfig,
        secure_storage: Option<Arc<dyn SecureStorage>>,
        clock: Option<Arc<dyn Clock>>,
        rng: Option<Arc<dyn SecureRng>>,
    ) -> VauchiResult<Self> {
        // Install the rustls crypto provider before any network code runs.
        // vauchi-app compiles reqwest with `rustls-tls-webpki-roots-no-provider`
        // so this global install is required to avoid the "No CryptoProvider"
        // panic on the first HTTPS request.
        crate::network::ensure_rustls_provider_installed();

        // No plaintext relay connection (ADR-037 addendum): the C ABI, the
        // mobile engine and tui pass the URL here, not through `set_relay`
        // (private#1066).
        validate_relay_urls(&config.relay)?;

        let clock = clock.unwrap_or_else(SystemClock::shared);
        let rng = rng.unwrap_or_else(OsSecureRng::shared);
        let sleeper = SystemSleeper::shared();
        let monotonic = SystemMonotonicClock::shared();

        if !config.storage_path.exists()
            && let Some(parent) = config.storage_path.parent()
        {
            std::fs::create_dir_all(parent)
                .map_err(|e| VauchiError::Configuration(e.to_string()))?;
        }
        let storage = match secure_storage.as_deref() {
            Some(secure) => {
                let (storage, key) = storage_keys::open_storage(
                    &config.storage_path,
                    config.storage_key.clone(),
                    secure,
                )?;
                // Device linking persists through `config.storage_key`, so it
                // must name the key the data is under (private#647).
                config.storage_key = Some(key);
                storage
            }
            None => Storage::open(
                &config.storage_path,
                config
                    .storage_key
                    .clone()
                    .unwrap_or_else(SymmetricKey::generate),
            )?,
        }
        .with_clock(clock.clone());

        // Self-seed config from persisted settings flags so every Vauchi
        // instance (mobile PAE engine, open_vauchi() transients, desktop)
        // reads a consistent value that survives restart
        // (settings-toggle-not-persisting P1). Absent/unreadable flags
        // leave the caller-provided config untouched.
        if let Ok(Some(flags)) = storage.ux().load_settings_flags() {
            config.suppress_presence = flags.suppress_presence;
            config.offline = flags.offline;
            config.contact_added_notifications = flags.contact_added_notifications;
            config.remember_where_met = flags.remember_where_met;
            config.card_update_notifications = flags.card_update_notifications;
            config.reduce_motion = flags.reduce_motion;
            config.large_touch = flags.large_touch;
            config.show_help_icons = flags.show_help_icons;
            config.new_field_default_visible = flags.new_field_default_visible;
            config.content_updates = flags.content_updates;
            config.content_updates_in_background = flags.content_updates_in_background;
        }
        // Seed the persisted relay URL, but only when the caller left the
        // built-in default — an explicit `with_relay_url` (desktop
        // `--relay-url` / resolved file) must win over the stored value
        // (mobile-relay-url-editor-noop), and so must a relay set together
        // with its OHTTP anchor (#288).
        if config.relay.server_url == crate::api::config::DEFAULT_RELAY_URL
            && config.relay.ohttp_anchor.is_none()
            && let Ok(Some(url)) = storage.ux().load_relay_url()
            && crate::relay_url::validate_configured_relay_url(&url).is_ok()
        {
            config.relay.server_url = url;
            config.relay.ohttp_anchor = storage.ux().load_relay_anchor().ok().flatten();
        }

        let events = Arc::new(EventDispatcher::new());

        // Try to load a persisted identity from storage
        let identity = match storage.identity().load_identity() {
            Ok(Some(bytes)) => Identity::from_storage_bytes(&bytes, clock.unix_seconds()).ok(),
            _ => None,
        };
        // A profile saved before the mask held public values gets them here.
        if let Some(identity) = &identity {
            storage.keep_mask_public_values(identity)?;
        }

        let mut wb = ProfileEngine {
            config,
            identity,
            shown: None,
            session_password: None,
            storage,
            pending_wipe_database: None,
            events,
            secure_storage,
            auth_mode: AuthMode::Unauthenticated,
            auth_generation: duress_concealment::next_auth_generation(),
            concealed_duress: Default::default(),
            clock,
            rng,
            #[cfg(feature = "network-http")]
            relay: RelayTransport::shared(Arc::new(
                crate::network::request_pacer::RequestPacer::ohttp_with(
                    monotonic.clone(),
                    sleeper.clone(),
                ),
            )),
            sleeper,
            monotonic,
            wipe_requested: std::sync::atomic::AtomicBool::new(false),
            wiped_by_another_device: false,
            last_sync_unix_seconds: None,
            missed_background_run_unix_seconds: None,
            last_emergency_broadcast_unix_seconds: None,
            notice_state_untrusted: false,
            stands_in_for_a_sealed_profile: false,
            guardian_backups_delivered: guardian_backups_are_delivered(),
            #[cfg(feature = "notice-core")]
            own_runtime_cache: std::sync::Mutex::new(cohort_runtime::OwnRuntimeCache::default()),
        };
        if wb.identity.is_some() && wb.secure_storage.is_some() {
            wb.migrate_to_smk()?;
        }
        // A profile with an app password is checked once the real password
        // or biometric opens it, so a duress unlock never meets the reset.
        #[cfg(feature = "notice-core")]
        if !wb.is_password_enabled().unwrap_or(true) {
            wb.check_notice_state_at_unlock()?;
        }
        wb.complete_accepted_self_removal_on_launch()?;
        Ok(wb)
    }

    /// Borrow the explicit-time seam. Tests pass a `FakeClock`;
    /// production wraps [`SystemClock::shared`]. See `Vauchi::new_with`.
    pub fn clock(&self) -> &Arc<dyn Clock> {
        &self.clock
    }

    /// The configured relay server URL. The link-mode builders embed it in
    /// the v2 bootstrap (ADR-050) so the peer knows where to reach our
    /// update channel, without exposing the whole `VauchiConfig`.
    pub fn relay_server_url(&self) -> &str {
        &self.config.relay.server_url
    }

    /// Whether the rollback guard refused this profile, at an unlock or in a
    /// sync round: the reset is the one way on (vauchi/private#1492).
    pub fn notice_state_untrusted(&self) -> bool {
        self.notice_state_untrusted
    }

    /// Wall-clock unix seconds of the last successful sync. `None` until
    /// the first sync completes after process start (in-memory only — no
    /// storage migration). Returns `None` in builds without `network-http`.
    pub fn last_sync_time(&self) -> Option<u64> {
        self.last_sync_unix_seconds
    }

    /// Remembers that a scheduler run at `at_unix_seconds` could not open
    /// storage.
    pub fn note_missed_background_run(&mut self, at_unix_seconds: u64) {
        self.missed_background_run_unix_seconds = Some(at_unix_seconds);
    }

    /// The missed scheduler run, while no sync has succeeded since.
    pub fn missed_background_run(&self) -> Option<u64> {
        let missed = self.missed_background_run_unix_seconds?;
        match self.last_sync_unix_seconds {
            Some(synced) if synced >= missed => None,
            _ => Some(missed),
        }
    }

    /// Borrow the explicit-randomness seam. Tests pass a
    /// `DeterministicRng`; production wraps [`OsSecureRng::shared`].
    /// See `Vauchi::new_with` / `Vauchi::in_memory_with_clock_and_rng`.
    pub fn rng(&self) -> &Arc<dyn SecureRng> {
        &self.rng
    }

    /// Borrow the explicit-suspension seam. Tests pass a
    /// `FakeSleeper`; production wraps [`SystemSleeper::shared`].
    /// See [`Vauchi::with_sleeper`].
    pub fn sleeper(&self) -> &Arc<dyn Sleeper> {
        &self.sleeper
    }

    /// Replace the `Sleeper` used by this `Vauchi`. The default
    /// (set in every constructor) is [`SystemSleeper::shared`] —
    /// real wall-clock suspension, required for the
    /// `BIOMETRIC_UNLOCK_MIN_DURATION` floor to actually defend
    /// against the duress side-channel.
    ///
    /// Calling this in a production binary erases that defense
    /// (a `FakeSleeper` returns instantly). The method is therefore
    /// a **test-only** seam — gate construction of the substitute
    /// behind `#[cfg(any(test, feature = "testing"))]` (the
    /// `FakeSleeper` type itself is already gated that way).
    #[must_use]
    pub(crate) fn with_sleeper(mut self, sleeper: Arc<dyn Sleeper>) -> Self {
        self.sleeper = sleeper;
        self.rebuild_ohttp_pacer();
        self
    }

    /// Borrow the explicit-monotonic-time seam. Tests inject a
    /// `FakeMonotonicClock`; production wraps
    /// [`SystemMonotonicClock::shared`]. See [`Vauchi::with_monotonic`].
    pub fn monotonic(&self) -> &Arc<dyn MonotonicClock> {
        &self.monotonic
    }

    /// Replace the [`MonotonicClock`] used by this `Vauchi`. The
    /// default (set in every constructor) is
    /// [`SystemMonotonicClock::shared`] — the real OS monotonic clock.
    ///
    /// Test-only seam: inject a `FakeMonotonicClock` (itself gated
    /// behind `feature = "testing"`) to advance session-timeout,
    /// deadline, and retry-window time deterministically without real
    /// wall-clock waits.
    #[must_use]
    pub(crate) fn with_monotonic(mut self, monotonic: Arc<dyn MonotonicClock>) -> Self {
        self.monotonic = monotonic;
        self.rebuild_ohttp_pacer();
        self
    }

    /// Replaces the pacing of requests to the outer relay; call after
    /// `with_sleeper` and `with_monotonic`, which rebuild it.
    #[cfg(feature = "network-http")]
    pub(crate) fn with_ohttp_pacer(
        self,
        pacer: Arc<crate::network::request_pacer::RequestPacer>,
    ) -> Self {
        self.relay().ohttp_pacer = pacer;
        self
    }

    fn rebuild_ohttp_pacer(&mut self) {
        #[cfg(feature = "network-http")]
        {
            let pacer = Arc::new(crate::network::request_pacer::RequestPacer::ohttp_with(
                self.monotonic.clone(),
                self.sleeper.clone(),
            ));
            self.relay().ohttp_pacer = pacer;
        }
    }

    /// Returns the current Unix timestamp in seconds.
    ///
    /// First callsite migrated from `SystemTime::now` to
    /// `self.clock.unix_seconds()` — Phase 1 / Task 1.1 / Step 3
    /// of the pure-functional-core program plan. The remaining
    /// callsites under `vauchi-core/src/` migrate in follow-up MRs
    /// cluster by cluster.
    fn now_timestamp(&self) -> u64 {
        self.clock.unix_seconds()
    }

    /// Journals `item` for the owner's other devices; under duress the
    /// caller goes through [`ProfileEngine::stage_sync_item`], which journals
    /// cover instead.
    ///
    /// Succeeds as a no-op if no identity is loaded, no own registry exists,
    /// or only one device is registered. Propagates storage and orchestrator
    /// errors so callers roll back their mutation rather than silently
    /// dropping the sync item (vauchi/private#1486, slice 5a).
    pub(super) fn journal_sync_item(&self, item: crate::sync::SyncItem) -> VauchiResult<()> {
        self.journal_sync_item_under_key(item, None)
    }

    pub(super) fn journal_sync_item_under_key(
        &self,
        item: crate::sync::SyncItem,
        pending_key: Option<String>,
    ) -> VauchiResult<()> {
        let Some(identity) = &self.identity else {
            return Ok(());
        };

        let Some(registry) = self
            .storage
            .device()
            .load_device_registry_if_own(identity)?
        else {
            return Ok(());
        };
        if registry.device_count() <= 1 {
            return Ok(());
        }

        let mut orchestrator = crate::api::sync::DeviceSyncOrchestrator::load(
            &self.storage,
            identity.create_device_info(self.clock.unix_seconds()),
            registry,
        )
        .map_err(|error| VauchiError::from_device_sync("device sync load", error))?;

        let queues = orchestrator.device_count_for_sync();
        let record = match pending_key {
            Some(key) => orchestrator.record_local_change_under_key(item, key),
            None => orchestrator.record_local_change(item),
        };
        record.map_err(|error| VauchiError::from_device_sync("device sync journal", error))?;
        tracing::info!(queues, "[DeviceSync] journaled a change");
        Ok(())
    }

    /// Creates a new Vauchi instance with in-memory storage (for testing).
    pub(crate) fn in_memory() -> VauchiResult<Self> {
        Self::in_memory_with_clock_and_rng(SystemClock::shared(), OsSecureRng::shared())
    }

    /// In-memory Vauchi with an injected [`Clock`] (production
    /// [`SecureRng`]). Use for tests that need `FakeClock` but
    /// keep ambient OS entropy.
    pub(crate) fn in_memory_with_clock(clock: Arc<dyn Clock>) -> VauchiResult<Self> {
        Self::in_memory_with_clock_and_rng(clock, OsSecureRng::shared())
    }

    /// In-memory Vauchi with both seams injected — the deterministic
    /// triple referenced by Task 1.4 of the pure-functional-core
    /// program. Pass `FakeClock` + `DeterministicRng` for a fully
    /// deterministic `(state, input) -> (state, output)` test
    /// fixture.
    pub(crate) fn in_memory_with_clock_and_rng(
        clock: Arc<dyn Clock>,
        rng: Arc<dyn SecureRng>,
    ) -> VauchiResult<Self> {
        let storage_key = SymmetricKey::generate();
        let storage = Storage::in_memory(storage_key.clone())?.with_clock(clock.clone());
        let events = Arc::new(EventDispatcher::new());

        Ok(ProfileEngine {
            // Config must name the key `Storage` is actually using. Leaving it
            // unset made `config().storage_key` disagree with reality, so
            // anything reading it — device-link persistence — failed to build
            // in every in-memory test, silently
            // (2026-08-13-device-link-generation-never-completes).
            config: VauchiConfig::default().with_storage_key(storage_key),
            identity: None,
            shown: None,
            session_password: None,
            storage,
            pending_wipe_database: None,
            events,
            secure_storage: None,
            auth_mode: AuthMode::Unauthenticated,
            auth_generation: duress_concealment::next_auth_generation(),
            concealed_duress: Default::default(),
            clock,
            rng,
            sleeper: SystemSleeper::shared(),
            monotonic: SystemMonotonicClock::shared(),
            #[cfg(feature = "network-http")]
            relay: RelayTransport::shared(Arc::new(
                crate::network::request_pacer::RequestPacer::ohttp(),
            )),
            wipe_requested: std::sync::atomic::AtomicBool::new(false),
            wiped_by_another_device: false,
            last_sync_unix_seconds: None,
            missed_background_run_unix_seconds: None,
            last_emergency_broadcast_unix_seconds: None,
            notice_state_untrusted: false,
            stands_in_for_a_sealed_profile: false,
            guardian_backups_delivered: guardian_backups_are_delivered(),
            #[cfg(feature = "notice-core")]
            own_runtime_cache: std::sync::Mutex::new(cohort_runtime::OwnRuntimeCache::default()),
        })
    }

    /// An engine for another profile on this device, over `storage`: it
    /// shares the device's clock, RNG, sleeper, monotonic clock, relay
    /// transport and last sync time (ADR-080 point 2), and has its own event
    /// dispatcher, no secure storage and no session.
    pub(super) fn beside(
        &self,
        config: VauchiConfig,
        storage: Storage,
        identity: Option<Identity>,
    ) -> ProfileEngine {
        ProfileEngine {
            config,
            identity,
            shown: None,
            session_password: None,
            storage,
            pending_wipe_database: None,
            events: Arc::new(EventDispatcher::new()),
            secure_storage: None,
            auth_mode: AuthMode::Unauthenticated,
            auth_generation: duress_concealment::next_auth_generation(),
            concealed_duress: Default::default(),
            clock: self.clock.clone(),
            rng: self.rng.clone(),
            sleeper: self.sleeper.clone(),
            monotonic: self.monotonic.clone(),
            #[cfg(feature = "network-http")]
            relay: self.relay.clone(),
            wipe_requested: std::sync::atomic::AtomicBool::new(false),
            wiped_by_another_device: false,
            last_sync_unix_seconds: self.last_sync_unix_seconds,
            missed_background_run_unix_seconds: None,
            last_emergency_broadcast_unix_seconds: None,
            notice_state_untrusted: false,
            stands_in_for_a_sealed_profile: false,
            guardian_backups_delivered: self.guardian_backups_delivered,
            #[cfg(feature = "notice-core")]
            own_runtime_cache: std::sync::Mutex::new(cohort_runtime::OwnRuntimeCache::default()),
        }
    }
}

fn validate_relay_urls(relay: &crate::api::RelayConfig) -> VauchiResult<()> {
    let urls = std::iter::once(relay.server_url.as_str()).chain(relay.ohttp_relay_url.as_deref());
    for url in urls {
        crate::relay_url::validate_configured_relay_url(&as_http_scheme(url))
            .map_err(|error| VauchiError::Configuration(format!("relay URL: {error}")))?;
    }
    Ok(())
}

/// The cli, tui and Windows defaults spell the relay `wss://`, which Core
/// reaches over https (`config::http_origin`), so `wss` is TLS and `ws` is
/// plaintext.
fn as_http_scheme(url: &str) -> std::borrow::Cow<'_, str> {
    if let Some(rest) = url.strip_prefix("wss://") {
        format!("https://{rest}").into()
    } else if let Some(rest) = url.strip_prefix("ws://") {
        format!("http://{rest}").into()
    } else {
        url.into()
    }
}
