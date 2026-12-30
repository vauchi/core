// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `PlatformAppEngineTestHelpers` — integration-test scaffolding for
//! `PlatformAppEngine`.
//!
//! Lives in its own module (extracted from `platform_app_engine.rs`
//! 2026-05-20) so the binding-facing PAE file stays the canonical home
//! for production surface, and so the file-size baseline for that file
//! doesn't grow with test-helper additions. Trait + impl are both
//! `#[doc(hidden)]` — invisible to the UniFFI binding generator (no
//! per-method `#[uniffi::export]` on trait impls) and invisible to the
//! humble-surface ratchet's source-text scanner (`impl … for
//! PlatformAppEngine {` blocks fall outside the
//! `^impl PlatformAppEngine {` regex).
//!
//! See:
//! - `_private/docs/problems/2026-05-20-pae-test-helper-containment/`
//! - `core/vauchi-app/tests/it/humble_surface_contract_tests.rs`
//!   (`SURPLUS_RATCHET_CEILING` rationale)

use crate::error::MobileError;
use crate::platform_app_engine::PlatformAppEngine;
use crate::types::{MobileTabInfo, MobileTabLayout};

/// Test-only helpers on `PlatformAppEngine`.
///
/// Exposed as a `#[doc(hidden)]` trait rather than `pub fn`s on
/// `PlatformAppEngine` itself so the humble-surface contract test
/// (`humble_surface_contract_tests::platform_app_engine_surface_respects_ratchet`)
/// does not classify them as binding surplus. The contract test scans
/// for `impl PlatformAppEngine {`; trait `impl … for PlatformAppEngine {`
/// blocks fall outside that match, which matches the architectural
/// intent: these are integration-test scaffolding, not the humble
/// surface frontends route through.
#[doc(hidden)]
pub trait PlatformAppEngineTestHelpers {
    /// Test-only: an engine over a database under a storage key the shell
    /// kept, with no platform keychain — an install from before
    /// vauchi/private#580, which the binding can no longer open.
    fn open_under_shell_key(
        data_dir: String,
        relay_url: String,
        storage_key_bytes: Vec<u8>,
    ) -> Result<std::sync::Arc<PlatformAppEngine>, MobileError>
    where
        Self: Sized;

    /// Test-only: arrange a complete legacy identity for non-onboarding
    /// protocol tests (replaces `DomainCommand::{CreateIdentity, AdvanceOnboarding}`).
    fn create_legacy_identity_for_test(&self, display_name: &str) -> Result<(), MobileError>;

    /// Test-only: wait until every pending engine event has reached the
    /// registered listener, which runs on its own thread (#677).
    fn flush_events_for_test(&self);

    /// Test-only: choose when content updates run, as the Settings
    /// dropdown does (vauchi/private#733 D6).
    fn set_content_updates_for_test(&self, choice: vauchi_core::settings::ContentUpdates);

    /// Test-only: run one cycle the way Core's content scheduler does
    /// (vauchi/private#733 D10), on the calling thread; `None` when the
    /// setting kept it from running.
    fn run_scheduled_content_cycle_for_test(
        &self,
    ) -> Option<crate::content::MobileContentCycleOutcome>;

    /// Query the retired form-factor-specific navigation list in tests.
    fn nav_items(
        &self,
        layout: MobileTabLayout,
        locale: String,
    ) -> Result<Vec<MobileTabInfo>, MobileError>;

    /// Pop the history stack in tests. Emits no presentation — read the
    /// resulting surface through the canonical command batch.
    fn navigate_back(&self) -> Result<(), MobileError>;

    /// Save a contact directly to storage.
    ///
    /// Used by integration tests that need exchanged or imported
    /// contacts without running a full exchange flow or VCF import.
    /// Mirrors `VauchiPlatform::save_test_contact` (slice 32g retires
    /// the `VauchiPlatform` copy).
    fn save_test_contact(&self, contact: &vauchi_core::Contact) -> Result<(), MobileError>;

    /// Save a visibility group directly to storage.
    ///
    /// Used by integration tests that need a group state the domain
    /// commands refuse to produce, such as a member id with no contact
    /// behind it (a group synced from a sibling device ahead of the
    /// contact itself).
    fn save_test_group(&self, group: &vauchi_core::contact::Group) -> Result<(), MobileError>;

    /// Save a delivery record directly to storage.
    ///
    /// Used by integration tests that need delivery records of specific
    /// statuses without running the full sync/delivery pipeline.
    /// Mirrors the legacy `VauchiPlatform::save_test_delivery_record`
    /// (retired in the 2026-05-18 Phase 2a get-failed-delivery-relocate slice).
    fn save_test_delivery_record(
        &self,
        record: &vauchi_core::storage::DeliveryRecord,
    ) -> Result<(), MobileError>;

    /// Save an emergency broadcast configuration directly to storage.
    ///
    /// The `ConfigureEmergencyBroadcast` command is refused while alerts
    /// are not delivered (vauchi/private#1509); the commands that read and
    /// remove a configuration are still offered and need one to act on.
    fn save_test_emergency_config(
        &self,
        contact_ids: Vec<String>,
        message: String,
        include_location: bool,
    ) -> Result<(), MobileError>;

    /// Whether the owner may designate guardians, overriding the answer
    /// the engine took from Core (vauchi/private#1509), so the hidden
    /// recovery trust action and command keep their coverage.
    fn set_guardian_designation_offered_for_test(&self, offered: bool) -> Result<(), MobileError>;

    // ── Multi-stage exchange test helpers retired (slice 32m T1.3) ──
    //
    // The 4 `apply_multi_stage_*_for_test` methods were scaffolding
    // around the pre-32m cycle-thread race (each first called
    // `cancel_multi_stage_session()` to stop the cycle thread from
    // re-pushing `Idle` over a test's manual state push). Slice 32m
    // T1.2c retired the cycle thread; the race no longer exists. The
    // new MultiStageMachine proptest
    // (`vauchi-app/tests/it/multi_stage_machine_proptest.rs`) +
    // reachability tests
    // (`vauchi-app/tests/reachability/multi_stage_exchange.rs`) cover
    // the invariants these fixtures asserted on the engine's
    // rendering side.

    // ── Device-link test helpers ───────────────────────────────────
    //
    // Moved out of the bare `impl PlatformAppEngine` block in
    // `platform_app_engine_device_link.rs` (2026-05-20) for the same
    // ratchet-pollution reason as the multi-stage methods above.
    // These never shipped in the UniFFI binding (the source block
    // was not `#[uniffi::export]`-tagged) so this move is metric-
    // hygiene only on the binding side.

    /// Test-only: simulate `on_confirmation_required`.
    fn apply_device_link_request_received_for_test(
        &self,
        device_name: String,
        confirmation_code: String,
    ) -> Result<(), MobileError>;

    /// Test-only: simulate `on_failed("qr_expired")`.
    fn apply_device_link_qr_expired_for_test(&self) -> Result<(), MobileError>;

    /// Test-only: returns `true` when a device-link initiator session
    /// is currently held. Used to assert lifecycle correctness around
    /// navigation in/out of the device-linking screen.
    fn device_link_session_is_active_for_test(&self) -> bool;

    /// Test-only: cancel the active session without leaving the
    /// device-linking screen. Bridge-forwarding tests use this to
    /// stop the live cycle thread from racing the test driver
    /// before asserting state pushed via the
    /// `apply_device_link_*_for_test` helpers.
    fn cancel_device_link_session_for_test(&self);

    /// Test-only: navigate to `screen_json` (an `AppScreen` JSON).
    /// Replaces the retired public `navigate_to_json` binding (ADR-043 Am4):
    /// the production surface no longer lets frontends construct domain
    /// targets, but device-link listener tests still need a forward-nav seam
    /// to land on `DeviceLinking` and assert the session spawn/cancel
    /// lifecycle. Emits no presentation — read the resulting surface through
    /// the canonical command batch.
    fn navigate_to_json_for_test(&self, screen_json: String) -> Result<(), MobileError>;

    /// Test-only: establish an initiator ratchet for an already-saved
    /// exchanged contact, so own-card propagation has a real delivery target
    /// without running a full exchange.
    fn create_test_ratchet_as_initiator(
        &self,
        contact_id: String,
        shared_secret: &vauchi_core::crypto::SymmetricKey,
        their_dh_public: [u8; 32],
    ) -> Result<(), MobileError>;

    /// Test-only: number of queued pending card-update payloads for a contact.
    /// Lets a test assert that an own-card edit was propagated.
    fn test_pending_update_count(&self, contact_id: String) -> Result<usize, MobileError>;

    /// Test-only: the effective (override → group → default-closed → public)
    /// visibility verdict a contact actually receives for a field — the same
    /// resolver the repropagation path uses. Lets a test assert that a
    /// visibility edit took effect on the layer that is sent to the peer, not
    /// merely on a raw layer the resolver may override.
    fn test_effective_field_visibility(
        &self,
        contact_id: String,
        field_id: String,
    ) -> Result<bool, MobileError>;
}

impl PlatformAppEngineTestHelpers for PlatformAppEngine {
    fn open_under_shell_key(
        data_dir: String,
        relay_url: String,
        storage_key_bytes: Vec<u8>,
    ) -> Result<std::sync::Arc<PlatformAppEngine>, MobileError> {
        PlatformAppEngine::open_under_shell_key(data_dir, relay_url, storage_key_bytes)
    }

    fn create_legacy_identity_for_test(&self, display_name: &str) -> Result<(), MobileError> {
        let mut engine_slot = self.lock_engine()?;
        let engine = crate::platform_app_engine_internals::open_engine(&mut engine_slot)?;
        engine
            .vauchi_mut()
            .create_identity(display_name)
            .map_err(|e| MobileError::Other {
                detail: e.to_string(),
            })?;
        engine.invalidate_all();
        let storage = engine.vauchi().storage();
        let mut progress = storage
            .ux()
            .load_or_create_onboarding_progress()
            .map_err(|e| MobileError::StorageError {
                detail: e.to_string(),
            })?;
        let now = engine.vauchi().clock().unix_seconds();
        for _ in 0..5 {
            progress.advance(now);
        }
        storage
            .ux()
            .save_onboarding_progress(&progress)
            .map_err(|e| MobileError::StorageError {
                detail: e.to_string(),
            })?;
        Ok(())
    }

    fn flush_events_for_test(&self) {
        let notifier = self
            .event_notifier
            .lock()
            .ok()
            .and_then(|guard| guard.clone());
        if let Some(notifier) = notifier {
            notifier.flush();
        }
    }

    fn nav_items(
        &self,
        layout: MobileTabLayout,
        locale: String,
    ) -> Result<Vec<MobileTabInfo>, MobileError> {
        self.nav_items_for_test(layout, locale)
    }

    fn navigate_back(&self) -> Result<(), MobileError> {
        self.navigate_back_for_test()
    }

    fn save_test_contact(&self, contact: &vauchi_core::Contact) -> Result<(), MobileError> {
        let mut engine_slot = self.lock_engine()?;
        let engine = crate::platform_app_engine_internals::open_engine(&mut engine_slot)?;
        engine
            .vauchi()
            .storage()
            .contacts()
            .save_contact(contact)
            .map_err(|e| MobileError::StorageError {
                detail: e.to_string(),
            })
    }

    fn save_test_group(&self, group: &vauchi_core::contact::Group) -> Result<(), MobileError> {
        let mut engine_slot = self.lock_engine()?;
        let engine = crate::platform_app_engine_internals::open_engine(&mut engine_slot)?;
        engine
            .vauchi()
            .storage()
            .labels()
            .save_group(group)
            .map_err(|e| MobileError::StorageError {
                detail: e.to_string(),
            })
    }

    fn save_test_delivery_record(
        &self,
        record: &vauchi_core::storage::DeliveryRecord,
    ) -> Result<(), MobileError> {
        let mut engine_slot = self.lock_engine()?;
        let engine = crate::platform_app_engine_internals::open_engine(&mut engine_slot)?;
        engine
            .vauchi()
            .storage()
            .deliveries()
            .create_delivery_record(record)
            .map_err(|e| MobileError::StorageError {
                detail: e.to_string(),
            })
    }

    fn save_test_emergency_config(
        &self,
        contact_ids: Vec<String>,
        message: String,
        include_location: bool,
    ) -> Result<(), MobileError> {
        let mut engine_slot = self.lock_engine()?;
        let engine = crate::platform_app_engine_internals::open_engine(&mut engine_slot)?;
        engine
            .vauchi_mut()
            .configure_emergency_broadcast(contact_ids, message, include_location)
            .map_err(|e| MobileError::StorageError {
                detail: e.to_string(),
            })
    }

    fn set_guardian_designation_offered_for_test(&self, offered: bool) -> Result<(), MobileError> {
        let mut engine_slot = self.lock_engine()?;
        let engine = crate::platform_app_engine_internals::open_engine(&mut engine_slot)?;
        engine.set_guardian_designation_offered_for_testing(offered);
        Ok(())
    }

    fn apply_device_link_request_received_for_test(
        &self,
        device_name: String,
        confirmation_code: String,
    ) -> Result<(), MobileError> {
        let mut engine_slot = self.lock_engine()?;
        let engine = crate::platform_app_engine_internals::open_engine(&mut engine_slot)?;
        let _ = engine.device_link_request_received(device_name, confirmation_code);
        Ok(())
    }

    fn apply_device_link_qr_expired_for_test(&self) -> Result<(), MobileError> {
        let mut engine_slot = self.lock_engine()?;
        let engine = crate::platform_app_engine_internals::open_engine(&mut engine_slot)?;
        let _ = engine.device_link_qr_expired();
        Ok(())
    }

    fn device_link_session_is_active_for_test(&self) -> bool {
        self.engine
            .lock()
            .ok()
            .and_then(|slot| slot.as_ref().map(|e| e.device_link_initiator_active()))
            .unwrap_or(false)
    }

    fn cancel_device_link_session_for_test(&self) {
        if let Ok(mut slot) = self.engine.lock()
            && let Some(e) = slot.as_mut()
        {
            e.cancel_device_link_session();
        }
    }

    fn set_content_updates_for_test(&self, choice: vauchi_core::settings::ContentUpdates) {
        if let Ok(mut engine_slot) = self.lock_engine()
            && let Ok(engine) = crate::platform_app_engine_internals::open_engine(&mut engine_slot)
        {
            engine.vauchi_mut().config_mut().content_updates = choice;
        }
    }

    fn run_scheduled_content_cycle_for_test(
        &self,
    ) -> Option<crate::content::MobileContentCycleOutcome> {
        self.run_scheduled_content_cycle()
    }

    fn navigate_to_json_for_test(&self, screen_json: String) -> Result<(), MobileError> {
        let screen = crate::json_helpers::app_screen_from_json(&screen_json)?;
        let mut engine_slot = self.lock_engine()?;
        let engine = crate::platform_app_engine_internals::open_engine(&mut engine_slot)?;
        engine.navigate_to(screen);
        Ok(())
    }

    fn create_test_ratchet_as_initiator(
        &self,
        contact_id: String,
        shared_secret: &vauchi_core::crypto::SymmetricKey,
        their_dh_public: [u8; 32],
    ) -> Result<(), MobileError> {
        let mut engine_slot = self.lock_engine()?;
        let engine = crate::platform_app_engine_internals::open_engine(&mut engine_slot)?;
        engine
            .vauchi()
            .create_ratchet_as_initiator(&contact_id, shared_secret, their_dh_public)
            .map_err(|e| MobileError::StorageError {
                detail: e.to_string(),
            })
    }

    fn test_pending_update_count(&self, contact_id: String) -> Result<usize, MobileError> {
        let mut engine_slot = self.lock_engine()?;
        let engine = crate::platform_app_engine_internals::open_engine(&mut engine_slot)?;
        let pending = engine
            .vauchi()
            .storage()
            .pending()
            .get_pending_updates(&contact_id)
            .map_err(|e| MobileError::StorageError {
                detail: e.to_string(),
            })?;
        Ok(pending.len())
    }

    fn test_effective_field_visibility(
        &self,
        contact_id: String,
        field_id: String,
    ) -> Result<bool, MobileError> {
        let mut engine_slot = self.lock_engine()?;
        let engine = crate::platform_app_engine_internals::open_engine(&mut engine_slot)?;
        engine
            .vauchi()
            .get_effective_field_visibility(&contact_id, &field_id)
            .map_err(|e| MobileError::StorageError {
                detail: e.to_string(),
            })
    }
}
