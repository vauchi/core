// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! OHTTP bootstrap and fixed-cohort card delivery for `Vauchi`.
//!
//! `connect` validates gateway keys and checks the outer relay. Builds
//! without cohort support refuse sync instead of selecting a mailbox carrier.
//! Pre-gate rekey/control producers still await retirement under #1375.

use crate::api::relay_transport::gateway_still_holds;
use std::time::Duration;

/// Recommended interval (seconds) between scheduled sync ticks.
///
/// Frontends use this to configure their platform scheduler
/// (`BGTaskScheduler` on iOS, `WorkManager` on Android) so the
/// 15-minute cadence lives in core, not duplicated as a magic
/// constant on each platform. Audit
/// `2026-04-28-lifecycle-session-residue-umbrella` item P2-C.
pub const PERIODIC_SYNC_INTERVAL_SECONDS: u64 = 900;

/// Maximum number of retry attempts the platform scheduler should
/// configure for a failed periodic sync. Audit P2-C.
pub const PERIODIC_SYNC_MAX_RETRIES: u32 = 3;

use super::ohttp_key_error::should_refetch_key_and_retry;
use super::{ProfileEngine, VauchiSyncOutcome};
use crate::api::error::{VauchiError, VauchiResult};
use crate::network::ohttp_key_trust::{
    HeldOhttpKey, OhttpAnchor, OhttpKeyRejection, accept_anchor_rollover, accept_signed_key,
};
use crate::network::{HttpTransport, HttpTransportConfig, OhttpClient, PinnedCertificate};

impl ProfileEngine {
    /// Perform a bidirectional sync: receive pending messages, send outgoing updates.
    ///
    /// Must call `connect()` first to bootstrap the OHTTP key.
    ///
    /// # Flow
    ///
    /// 1. Gate checks (identity, OHTTP key, timing).
    /// 2. Attempt sync. On OHTTP key error, refresh key and retry once.
    /// 3. Update timing (C1/C2 jitter) on success.
    /// 4. Return combined outcome.
    #[tracing::instrument(level = "info", skip_all, name = "vauchi.sync")]
    pub fn sync(&mut self) -> VauchiResult<VauchiSyncOutcome> {
        if self.identity.is_none() {
            return Ok(VauchiSyncOutcome::NoIdentity);
        }
        if self.config.offline {
            return Ok(VauchiSyncOutcome::NotConnected);
        }
        if !cfg!(feature = "notice-core") {
            return Err(VauchiError::InvalidState(
                "cohort sync is unavailable in this build".into(),
            ));
        }
        // Queued first, so a due guardian backup refresh leaves with this
        // sync (vauchi/private#796, D11).
        if self.delivers_guardian_backups() {
            self.refresh_guardian_backup_if_stale()?;
            self.hand_back_owed()?;
        }
        let outcome = self.sync_gated();
        // A received WipeThisDevice wipes this device now, whatever else
        // the sync did (#916).
        self.apply_pending_wipe()?;
        outcome
    }

    fn sync_gated(&mut self) -> VauchiResult<VauchiSyncOutcome> {
        if self.identity.is_none() {
            return Ok(VauchiSyncOutcome::NoIdentity);
        }

        if !self.has_ohttp_key() {
            return Ok(VauchiSyncOutcome::NotConnected);
        }

        // C1 / C2 timing gate
        let next_sync_allowed = self.relay().next_sync_allowed;
        if let Some(deadline) = next_sync_allowed {
            let now = self.monotonic.now();
            if now < deadline {
                let remaining = deadline.saturating_duration_since(now);
                return Ok(VauchiSyncOutcome::TooSoon {
                    retry_after_secs: remaining.as_secs().max(1),
                });
            }
        }

        // 2. Attempt sync with one stale-OHTTP-key refetch+retry across both
        // receive and send legs (2026-05-25-relay-ohttp-forward-hop-502).
        let outcome = self.run_with_ohttp_key_retry(Self::sync_inner);
        match &outcome {
            Ok(outcome) => self.update_timing_after_outcome(outcome),
            // WHY: a failure retried at once asked the relay again on every
            // wakeup, 104 times in 10 s on an iPhone (vauchi/private#1625).
            Err(_) => self.wait_for_the_next_tick(),
        }
        outcome
    }

    /// Runs `attempt` with one stale-OHTTP-key refetch and retry (Kimi F5).
    pub(super) fn run_with_ohttp_key_retry(
        &mut self,
        mut attempt: impl FnMut(&mut Self) -> VauchiResult<VauchiSyncOutcome>,
    ) -> VauchiResult<VauchiSyncOutcome> {
        let first = attempt(self);
        if should_refetch_key_and_retry(&first) {
            let relay_url = self.http_relay_url();
            let anchor = self
                .config
                .relay
                .ohttp_trust_anchor()
                .ok_or_else(no_ohttp_anchor_error)?;
            let key_bytes = self
                .resolve_signed_ohttp_key(&relay_url, &anchor, true)?
                .key_config;
            self.relay().ohttp_key =
                Some(OhttpClient::new(key_bytes).map_err(VauchiError::Network)?);
            return attempt(self);
        }
        first
    }

    /// Inner sync body — assumes gate checks already passed.
    ///
    /// Extracted so that `sync()` can retry on stale OHTTP key errors.
    #[tracing::instrument(level = "debug", skip_all, name = "vauchi.sync_inner")]
    pub(super) fn sync_inner(&mut self) -> VauchiResult<VauchiSyncOutcome> {
        #[cfg(feature = "notice-core")]
        {
            let round = self.sync_cohort();
            if matches!(
                round,
                Err(VauchiError::Storage(
                    crate::storage::StorageError::NoticeStateUntrusted
                ))
            ) {
                self.notice_state_untrusted = true;
            }
            let (mut outcome, changed) = round?;
            if let VauchiSyncOutcome::Ok { aha_moments, .. } = &mut outcome {
                *aha_moments = self.trigger_sync_aha_moments(changed.received, changed.sent);
            }
            Ok(outcome)
        }
        #[cfg(not(feature = "notice-core"))]
        Err(VauchiError::InvalidState(
            "cohort sync is unavailable in this build".into(),
        ))
    }

    /// Set the post-exchange delay (C1).
    ///
    /// Call this after a successful in-person exchange. Computes a random delay
    /// in the range `[post_exchange_delay_min_ms, post_exchange_delay_max_ms]`
    /// and sets `next_sync_allowed` to `MAX(existing deadline, new deadline)`.
    ///
    /// Also records `last_exchange_time` for use by `update_timing_after_sync`.
    pub fn set_post_exchange_delay(&mut self) {
        let delay = self
            .config
            .sync
            .random_post_exchange_delay(self.rng.as_ref());
        let new_deadline = self.monotonic.now() + delay;
        let now = self.monotonic.now();
        let mut relay = self.relay();
        relay.next_sync_allowed = Some(match relay.next_sync_allowed {
            Some(existing) => existing.max(new_deadline),
            None => new_deadline,
        });
        relay.last_exchange_time = Some(now);
    }

    /// Run one periodic sync tick — invoked by the platform
    /// scheduler (`BGTaskScheduler` / `WorkManager`).
    ///
    /// This is the single entry point that frontends call from
    /// their background-task handler. Core owns the per-tick
    /// behaviour:
    ///
    /// 1. If the instance is missing identity or OHTTP key, returns
    ///    the corresponding `VauchiSyncOutcome` variant — no
    ///    connect attempt (the user hasn't onboarded / connected
    ///    yet). The platform scheduler can use the result to
    ///    decide whether to keep firing.
    /// 2. Otherwise delegates to `Vauchi::sync()`. Throttle / retry
    ///    timing already lives on `next_sync_allowed`, so a tick
    ///    fired during a back-off window returns
    ///    `VauchiSyncOutcome::TooSoon` without doing work.
    ///
    /// Audit `2026-04-28-lifecycle-session-residue-umbrella`
    /// item P2-C — moves the per-tick decision into core so iOS
    /// `BackgroundSyncService` and Android `SyncWorker` shrink to
    /// a one-call wrapper. The scheduler-level constants
    /// ([`PERIODIC_SYNC_INTERVAL_SECONDS`] /
    /// [`PERIODIC_SYNC_MAX_RETRIES`]) live above so the cadence
    /// and retry policy match across platforms.
    pub fn periodic_sync_tick(&mut self) -> VauchiResult<VauchiSyncOutcome> {
        if self.identity.is_none() {
            return Ok(VauchiSyncOutcome::NoIdentity);
        }
        if !self.has_ohttp_key() {
            return Ok(VauchiSyncOutcome::NotConnected);
        }
        self.sync()
    }

    /// A gap drawn from the background schedule, for a scheduler's next run.
    /// Within `budget`, the OS's allowance of background runs, when known.
    pub fn draw_background_sync_gap(
        &self,
        budget: Option<crate::api::BackgroundBudget>,
    ) -> std::time::Duration {
        self.config
            .sync
            .next_background_sync_interval_within(budget, self.rng.as_ref())
    }

    /// Bring the sync deadline forward to a gap drawn within `budget`, when
    /// that comes sooner: a deadline drawn under a tighter budget would
    /// otherwise outlast it, up to 24 h (#603 run A3 C2). One already sooner
    /// stands, so a due sync is never pushed back.
    pub fn pull_sync_deadline_within(&mut self, budget: Option<crate::api::BackgroundBudget>) {
        let due_by = self.monotonic.now() + self.draw_background_sync_gap(budget);
        let mut relay = self.relay();
        relay.next_sync_allowed = Some(
            relay
                .next_sync_allowed
                .map_or(due_by, |deadline| deadline.min(due_by)),
        );
    }

    /// [`Self::periodic_sync_tick`] for a scheduler running while the app is
    /// in the background: after a tick that tried to sync, the next deadline
    /// is drawn from the background schedule whatever the sync answered,
    /// a failure included (#603 option 2, vauchi/private#1625). A tick before the deadline keeps it: an OS scheduler
    /// also wakes the worker early, and a fresh draw on each early wake moves
    /// the deadline away for good (vauchi/private#1093). A foreground caller
    /// keeps the 60 s schedule.
    pub fn background_sync_tick(
        &mut self,
        budget: Option<crate::api::BackgroundBudget>,
    ) -> VauchiResult<VauchiSyncOutcome> {
        // A due tick can still meet TooSoon from the cohort writer when this
        // minute's tick already ran; it tried to sync, so it draws the
        // background gap like any other (private#1375).
        let tried_to_sync = self.sync_due();
        let outcome = self.periodic_sync_tick();
        let keeps_the_deadline = match &outcome {
            Ok(VauchiSyncOutcome::TooSoon { .. }) | Err(_) => !tried_to_sync,
            Ok(VauchiSyncOutcome::NoIdentity | VauchiSyncOutcome::NotConnected) => true,
            Ok(VauchiSyncOutcome::Ok { .. }) => false,
        };
        if !keeps_the_deadline {
            let gap = self.draw_background_sync_gap(budget);
            let deadline = self.monotonic.now() + gap;
            self.relay().next_sync_allowed = Some(deadline);
        }
        outcome
    }

    /// How many relay requests of this device may have left it so far: all
    /// but those the relay's certificate check refused before any byte was
    /// written. Unchanged across a failed sync, no request of it left.
    pub fn relay_requests_that_may_have_left(&self) -> u64 {
        self.ohttp_pacer().requests_that_may_have_left()
    }

    /// Disconnect: clear the cached OHTTP key and sync timing state.
    ///
    /// After calling this, `sync()` returns `NotConnected` until `connect()` is
    /// called again.
    pub fn disconnect(&mut self) {
        let mut relay = self.relay();
        relay.ohttp_key = None;
        relay.next_sync_allowed = None;
    }

    /// Test helper: directly set the `next_sync_allowed` deadline.
    #[cfg(any(test, feature = "testing"))]
    pub fn set_next_sync_allowed(&mut self, deadline: std::time::Instant) {
        self.relay().next_sync_allowed = Some(deadline);
    }

    /// Test helper: inject a pre-built OHTTP key so tests can reach the
    /// timing gates without calling `connect()` against a real relay.
    ///
    /// Only available with the `testing` feature.
    #[cfg(feature = "testing")]
    pub fn set_ohttp_key_for_testing(&mut self, client: OhttpClient) {
        self.relay().ohttp_key = Some(client);
    }

    /// Connect to the relay, bootstrapping the OHTTP key.
    ///
    /// Must be called before `sync()`. Requires an identity to be created.
    ///
    /// # Flow
    ///
    /// 1. Check identity exists (fail with `IdentityNotInitialized` if not).
    /// 2. Resolve OHTTP key: cached → fetch (signed for an anchored relay).
    /// 3. Validate key via `OhttpClient::new()`.
    /// 4. Cache it in the device's relay transport.
    ///
    /// No direct health check is performed — the first OHTTP sync request
    /// serves as an implicit reachability check, avoiding a direct HTTPS
    /// connection that would leak the client's IP address.
    ///
    /// A failed fetch waits for the next tick as a failed sync does: the open
    /// app connects before each sync it finds due. A connect stopped at a
    /// gate made no request and leaves the next sync as it was
    /// (vauchi/private#1625).
    pub fn connect(&mut self) -> VauchiResult<()> {
        let relay_url = self.route_for_the_gateway_key()?;
        let connected = self.fetch_the_gateway_key(&relay_url);
        if connected.is_err() {
            self.wait_for_the_next_tick();
        }
        connected
    }

    fn route_for_the_gateway_key(&self) -> VauchiResult<String> {
        // 1. Identity gate
        if self.identity.is_none() {
            return Err(VauchiError::IdentityNotInitialized);
        }
        if self.config.offline {
            return Err(VauchiError::Network(
                crate::network::NetworkError::ConnectionFailed(
                    "offline mode blocks relay requests".into(),
                ),
            ));
        }
        self.distinct_ohttp_route().ok_or_else(ohttp_route_error)
    }

    fn fetch_the_gateway_key(&mut self, relay_url: &str) -> VauchiResult<()> {
        // 2. Obtain OHTTP key bytes (cached → fetch)
        let key_bytes = self.resolve_ohttp_key(relay_url)?;

        // 3-4. Validate and store
        let client = OhttpClient::new(key_bytes).map_err(VauchiError::Network)?;
        self.relay().ohttp_key = Some(client);

        Ok(())
    }

    /// Whether [`Self::sync`] would pass its identity and C1/C2 timing gates
    /// now. Cheap: no network, so a frequent wakeup can ask on every tick.
    pub fn sync_due(&self) -> bool {
        let next_sync_allowed = self.relay().next_sync_allowed;
        self.identity.is_some()
            && next_sync_allowed.is_none_or(|deadline| self.monotonic.now() >= deadline)
    }

    /// How long until [`Self::sync`]'s timing gate opens; zero when a sync is
    /// already due, `None` without an identity. Lets the heartbeat wake at
    /// the drawn gap instead of its own cadence (#603).
    pub fn time_until_sync_due(&self) -> Option<std::time::Duration> {
        self.identity.as_ref()?;
        let next_sync_allowed = self.relay().next_sync_allowed;
        Some(
            next_sync_allowed
                .map(|deadline| deadline.saturating_duration_since(self.monotonic.now()))
                .unwrap_or_default(),
        )
    }

    /// Whether an OHTTP gateway key is currently cached on this instance.
    ///
    /// Used by platform wrappers and tests to verify that
    /// `connect()` populated the key — a prerequisite for
    /// `build_relay_transport` to wire OHTTP into downstream calls
    /// (device link, shred, exchange).
    pub fn has_ohttp_key(&self) -> bool {
        self.relay().ohttp_key.is_some()
    }

    /// Fires the sync-driven milestones for a completed cycle.
    ///
    /// Counts of cards that changed what the other side holds decide, not
    /// every card moved: the first sync after a meeting repeats the cards
    /// the exchange gave and is no update (vauchi/private#848). Non-fatal
    /// for the same reason as the first-contact moment — the sync already
    /// succeeded.
    fn trigger_sync_aha_moments(
        &self,
        received: usize,
        sent: usize,
    ) -> Vec<crate::aha_moments::AhaMoment> {
        let mut triggered = Vec::new();
        let candidates = [
            (
                received > 0,
                crate::onboarding::AhaMomentType::FirstUpdateReceived,
            ),
            (
                sent > 0,
                crate::onboarding::AhaMomentType::FirstOutboundDelivered,
            ),
        ];
        for (happened, moment_type) in candidates {
            if !happened {
                continue;
            }
            let Ok(mut tracker) = self.storage.ux().load_or_create_aha_tracker() else {
                return triggered;
            };
            let Some(moment) = tracker.try_trigger(moment_type) else {
                continue;
            };
            if self.storage.ux().save_aha_tracker(&tracker).is_ok() {
                self.events
                    .dispatch(crate::api::events::VauchiEvent::AhaMomentTriggered {
                        moment: moment.clone(),
                    });
                triggered.push(moment);
            }
        }
        triggered
    }

    // =====================================================================
    // Helpers
    // =====================================================================

    /// Update sync timing after a successful sync (C1 + C2).
    ///
    /// Computes the C2 deadline using a jittered sync interval. If the last
    /// exchange was recent (within `post_exchange_delay_max_ms`), a C1 deadline
    /// is also computed and the MAX of C1 and C2 is used. Also captures the
    /// wall-clock unix timestamp for `last_sync_time()` so MyInfoEngine can
    /// render a "Last synced X ago" caption (humble-UI follow-up to ios!472).
    pub(super) fn update_timing_after_outcome(&mut self, outcome: &VauchiSyncOutcome) {
        #[cfg(feature = "notice-core")]
        {
            let now = self.clock.unix_seconds();
            let wait = match outcome {
                // A catch-up step that stopped at its bound continues at
                // once, not at the next minute (vauchi/private#1489).
                VauchiSyncOutcome::Ok { .. } if self.relay().cohort_reads_pending => {
                    self.last_sync_unix_seconds = Some(now);
                    1
                }
                VauchiSyncOutcome::Ok { .. } => {
                    self.last_sync_unix_seconds = Some(now);
                    seconds_to_the_next_tick(now)
                }
                VauchiSyncOutcome::TooSoon { retry_after_secs } => (*retry_after_secs).max(1),
                _ => return,
            };
            self.relay().next_sync_allowed = Some(self.monotonic.now() + Duration::from_secs(wait));
        }
        #[cfg(not(feature = "notice-core"))]
        {
            let _ = outcome;
            self.update_timing_after_sync();
        }
    }

    /// A failed sync waits for the next tick, as a successful one does, and
    /// records no sync time. A deadline already later stands: a failure
    /// never brings the next sync forward.
    fn wait_for_the_next_tick(&mut self) {
        #[cfg(feature = "notice-core")]
        {
            let wait = seconds_to_the_next_tick(self.clock.unix_seconds());
            let next_tick = self.monotonic.now() + Duration::from_secs(wait);
            let mut relay = self.relay();
            relay.next_sync_allowed = Some(
                relay
                    .next_sync_allowed
                    .map_or(next_tick, |deadline| deadline.max(next_tick)),
            );
        }
    }

    pub(super) fn update_timing_after_sync(&mut self) {
        let c2_deadline =
            self.monotonic.now() + self.config.sync.next_sync_interval(self.rng.as_ref());

        let last_exchange_time = self.relay().last_exchange_time;
        let deadline = if let Some(exchange_time) = last_exchange_time {
            let max_delay = Duration::from_millis(self.config.sync.post_exchange_delay_max_ms);
            if self.monotonic.now().duration_since(exchange_time) < max_delay {
                // Exchange was recent — enforce C1 as well
                let c1_deadline = exchange_time
                    + self
                        .config
                        .sync
                        .random_post_exchange_delay(self.rng.as_ref());
                c1_deadline.max(c2_deadline)
            } else {
                c2_deadline
            }
        } else {
            c2_deadline
        };

        self.relay().next_sync_allowed = Some(deadline);
        self.last_sync_unix_seconds = Some(self.clock.unix_seconds());
    }

    /// Resolve the OHTTP key: only ever the relay's signed key, so a relay
    /// without an anchor gets none (#288 plan 7.5 retired the unsigned
    /// `/v2/ohttp-key`). No key is compiled in (plan 6.7).
    fn resolve_ohttp_key(&self, relay_url: &str) -> VauchiResult<Vec<u8>> {
        let anchor = self
            .config
            .relay
            .ohttp_trust_anchor()
            .ok_or_else(no_ohttp_anchor_error)?;
        Ok(self
            .resolve_signed_ohttp_key(relay_url, &anchor, false)?
            .key_config)
    }

    /// The key of a relay with an OHTTP anchor (#288): only ever from a
    /// signed record that chains to `anchor`, never cached unsigned bytes.
    /// The held key is reused within its window; a new
    /// window (or `refetch`, after a rejection) fetches the next record, and
    /// a failed fetch falls back to a held key the gateway still accepts.
    fn resolve_signed_ohttp_key(
        &self,
        relay_url: &str,
        anchor: &[u8; 32],
        refetch: bool,
    ) -> VauchiResult<HeldOhttpKey> {
        let now = self.clock.unix_seconds();
        let current = vauchi_protocol::ohttp_key::window_of(now);
        let held = self.storage.ohttp_cache().load_held_ohttp_key(relay_url)?;
        if !refetch && let Some(held) = held.as_ref().filter(|held| held.window == current) {
            return Ok(held.clone());
        }
        match self.fetch_signed_ohttp_key(relay_url, anchor, now, held.as_ref()) {
            Ok(accepted) => Ok(accepted),
            Err(e) => held
                .filter(|held| gateway_still_holds(held.window, current))
                .ok_or(e),
        }
    }

    /// Fetch the relay's signed record and accept it under `anchor`; keep
    /// the accepted key as the relay's held key.
    fn fetch_signed_ohttp_key(
        &self,
        relay_url: &str,
        anchor: &[u8; 32],
        now: u64,
        held: Option<&HeldOhttpKey>,
    ) -> VauchiResult<HeldOhttpKey> {
        // The same rule as the unsigned fetch: never straight to the data
        // relay, which would see the client's IP.
        if !(self.config.ohttp.allow_direct || self.distinct_ohttp_route().is_some()) {
            return Err(ohttp_route_error());
        }
        let transport = self.create_bootstrap_transport_direct();
        let record = transport
            .fetch_signed_ohttp_key()
            .map_err(VauchiError::Network)?;
        let trusted = self.trusted_ohttp_anchor(relay_url, anchor)?;
        let accepted = match accept_signed_key(&record, &trusted.anchor, now, held) {
            Err(OhttpKeyRejection::IntermediateSignature) => self
                .follow_anchor_rollover(relay_url, anchor, &trusted, &transport)
                .ok_or(OhttpKeyRejection::IntermediateSignature)
                .and_then(|reached| accept_signed_key(&record, &reached, now, held)),
            outcome => outcome,
        }
        .map_err(|rejection| {
            VauchiError::Network(crate::network::NetworkError::InvalidMessage(
                rejection.to_string(),
            ))
        })?;
        OhttpClient::new(accepted.key_config.clone()).map_err(VauchiError::Network)?;
        self.storage
            .ohttp_cache()
            .save_held_ohttp_key(relay_url, &accepted)?;
        Ok(accepted)
    }

    /// The anchor `relay_url`'s records must chain to: the one followed
    /// from `configured` through a rollover, else `configured` with the
    /// backup commitment configured beside it (an all-zero commitment, which
    /// no key hashes to, when there is none).
    fn trusted_ohttp_anchor(
        &self,
        relay_url: &str,
        configured: &[u8; 32],
    ) -> VauchiResult<OhttpAnchor> {
        if let Some(followed) = self
            .storage
            .ohttp_cache()
            .load_followed_anchor(relay_url, configured)?
        {
            return Ok(followed);
        }
        Ok(OhttpAnchor {
            anchor: *configured,
            backup_commitment: self
                .config
                .relay
                .ohttp_backup_commitment()
                .unwrap_or_default(),
        })
    }

    /// Follow `relay_url`'s rollover chain from `trusted` (decision 0.13)
    /// and keep the anchor reached. `None` when there is no backup to
    /// follow to, no chain, or the chain does not lead anywhere new.
    fn follow_anchor_rollover(
        &self,
        relay_url: &str,
        configured: &[u8; 32],
        trusted: &OhttpAnchor,
        transport: &crate::network::HttpTransport,
    ) -> Option<[u8; 32]> {
        if trusted.backup_commitment == [0; 32] {
            return None;
        }
        let chain = transport.fetch_anchor_rollover().ok()?;
        let reached = accept_anchor_rollover(trusted, &chain).ok()?;
        if reached.anchor == trusted.anchor {
            return None;
        }
        self.storage
            .ohttp_cache()
            .save_followed_anchor(relay_url, configured, &reached)
            .ok()?;
        Some(reached.anchor)
    }

    /// The held signed key for the OHTTP endpoint, while the gateway still
    /// accepts it.
    fn usable_held_ohttp_key(&self) -> Option<HeldOhttpKey> {
        let current = vauchi_protocol::ohttp_key::window_of(self.clock.unix_seconds());
        self.storage
            .ohttp_cache()
            .load_held_ohttp_key(&self.http_relay_url())
            .ok()
            .flatten()
            .filter(|held| gateway_still_holds(held.window, current))
    }

    /// Create an `HttpTransport` in direct (non-OHTTP) mode for the one
    /// request that cannot go through OHTTP: fetching the gateway key a
    /// client needs before it can encapsulate anything.
    ///
    /// This is the exception RG-8 allows ("Bootstrap exceptions" in the
    /// docs' threat model). The caller's IP is visible to whatever this
    /// transport targets: in production the outer relay
    /// (`ohttp.vauchi.app`), never the data relay. Pins are the bundled ones.
    fn create_bootstrap_transport_direct(&self) -> HttpTransport {
        let relay_url = self.http_relay_url();
        let pinned_certs =
            self.ohttp_endpoint_pins(&relay_url, self.config.relay.pinned_certs.clone());
        HttpTransport::new(HttpTransportConfig {
            relay_url,
            timeout_ms: self.config.relay.connect_timeout_ms,
            proxy: self.config.relay.proxy.clone(),
            allow_direct: true,
            pinned_certs,
        })
        .with_pacer(self.ohttp_pacer())
    }

    fn ohttp_endpoint_pins(
        &self,
        relay_url: &str,
        relay_pins: Vec<PinnedCertificate>,
    ) -> Vec<PinnedCertificate> {
        crate::api::relay_transport::ohttp_endpoint_pins(&self.config.relay, relay_url, relay_pins)
    }

    /// [`Self::build_relay_transport`] for a one-off relay action (an
    /// exchange, escrow, a guardian or device-link request), which can be
    /// the first thing a client does: on an anchored relay with no usable
    /// held key, the signed key is fetched first (#288). Without it the
    /// transport has no OHTTP route and the action fails before sending.
    pub fn build_action_relay_transport(
        &self,
        application_relay_url: &str,
        timeout_ms: u64,
    ) -> HttpTransport {
        if !self.config.offline
            && let Some(anchor) = self.config.relay.ohttp_trust_anchor()
            && self.usable_held_ohttp_key().is_none()
        {
            // A failed fetch leaves the transport without a key, and the
            // action reports the same fail-closed error as before.
            #[allow(clippy::let_underscore_must_use)]
            let _ = self.resolve_signed_ohttp_key(&self.http_relay_url(), &anchor, false);
        }
        self.build_relay_transport(application_relay_url, timeout_ms)
    }

    /// Build a fail-closed `HttpTransport` for application relay actions.
    ///
    /// The outer endpoint is derived internally so callers cannot accidentally
    /// send OHTTP straight to the application relay. The application-relay URL
    /// parameter is retained for patch-compatible Rust consumers and checked
    /// against the configured application origin. Construction performs
    /// no network I/O: it uses the relay's held signed key when it has an
    /// anchor, otherwise only an in-memory key set for testing. Without one,
    /// action methods return their existing fail-closed error before sending
    /// a request.
    pub fn build_relay_transport(
        &self,
        application_relay_url: &str,
        timeout_ms: u64,
    ) -> HttpTransport {
        use crate::api::relay_transport::{TransportOhttpKey, relay_transport};

        if self.config.offline {
            return relay_transport(
                &self.config.relay,
                application_relay_url,
                timeout_ms,
                self.ohttp_pacer(),
                TransportOhttpKey::None,
                self.clock.clone(),
            );
        }

        #[cfg(feature = "testing")]
        if self.config.ohttp.allow_direct {
            return HttpTransport::new(HttpTransportConfig::for_testing(
                self.config.relay.server_url.clone(),
                timeout_ms,
            ))
            .with_pacer(self.ohttp_pacer());
        }

        let key = match self.config.relay.ohttp_trust_anchor() {
            Some(_) => self
                .usable_held_ohttp_key()
                .map_or(TransportOhttpKey::None, TransportOhttpKey::Signed),
            None => self
                .offline_ohttp_client()
                .map_or(TransportOhttpKey::None, TransportOhttpKey::Unanchored),
        };
        relay_transport(
            &self.config.relay,
            application_relay_url,
            timeout_ms,
            self.ohttp_pacer(),
            key,
            self.clock.clone(),
        )
    }

    /// The in-memory OHTTP client, copied without network I/O.
    fn offline_ohttp_client(&self) -> Option<OhttpClient> {
        let config = self.relay().ohttp_key.as_ref()?.encoded_config().to_vec();
        OhttpClient::new(config).ok()
    }

    /// OHTTP-relay base URL for `/v2/ohttp` + the `/v2/ohttp-key-signed` bootstrap,
    /// derived by [`crate::api::config::ohttp_endpoint`] (problem
    /// 2026-05-25-relay-ohttp-forward-hop-502).
    pub(crate) fn http_relay_url(&self) -> String {
        crate::api::relay_transport::http_relay_url(&self.config.relay)
    }

    fn distinct_ohttp_route(&self) -> Option<String> {
        crate::api::relay_transport::distinct_ohttp_route(&self.config.relay)
    }
}

fn ohttp_route_error() -> VauchiError {
    VauchiError::Network(crate::network::NetworkError::ConnectionFailed(
        "OHTTP outer relay must use a distinct valid origin".into(),
    ))
}

fn no_ohttp_anchor_error() -> VauchiError {
    VauchiError::Network(crate::network::NetworkError::ConnectionFailed(
        "relay has no OHTTP anchor; unsigned gateway keys are not accepted".into(),
    ))
}

#[cfg(feature = "notice-core")]
fn seconds_to_the_next_tick(unix_seconds: u64) -> u64 {
    60 - unix_seconds % 60
}

// INLINE_TEST_REQUIRED: is_ohttp_key_error and http_relay_url() are private
// free functions / methods — they cannot be reached from tests/ without making
// them pub(crate). Inline tests are the least-invasive way to cover them.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::Vauchi;
    use crate::api::config::http_origin;

    // @internal
    #[test]
    fn a_cycle_fires_the_milestones_for_what_it_moved() {
        let moments = |received, sent| -> Vec<crate::onboarding::AhaMomentType> {
            let mut vauchi = Vauchi::in_memory().unwrap();
            vauchi.create_identity("Alice").unwrap();
            vauchi
                .trigger_sync_aha_moments(received, sent)
                .into_iter()
                .map(|m| m.moment_type)
                .collect()
        };

        assert!(moments(0, 0).is_empty());
        assert_eq!(
            moments(0, 2),
            [crate::onboarding::AhaMomentType::FirstOutboundDelivered]
        );
        assert_eq!(
            moments(3, 0),
            [crate::onboarding::AhaMomentType::FirstUpdateReceived]
        );
    }

    // The CLI's default relay is `wss://relay.vauchi.app`; the OHTTP outer
    // hop is derived as `https://ohttp.vauchi.app`. The distinct-origin
    // check must compare the two as HTTP origins instead of rejecting the
    // WebSocket scheme, otherwise every default CLI sync fails closed.
    // @scenario: sync_privacy :: production relay reachable over its WebSocket URL
    #[test]
    fn websocket_relay_url_shares_the_origin_of_its_http_form() {
        assert_eq!(
            http_origin("wss://relay.vauchi.app"),
            http_origin("https://relay.vauchi.app"),
        );
        assert_eq!(
            http_origin("ws://relay.local:8080"),
            http_origin("http://relay.local:8080"),
        );
        assert!(http_origin("ftp://relay.vauchi.app").is_none());
    }

    // @scenario: sync_privacy :: production relay reachable over its WebSocket URL
    #[test]
    fn production_websocket_relay_routes_through_the_derived_ohttp_hop() {
        use crate::api::VauchiConfig;
        let dir = tempfile::tempdir().expect("tempdir must succeed");
        let config = VauchiConfig::with_storage_path(dir.path().join("vauchi.db"))
            .with_relay_url("wss://relay.vauchi.app");
        let vauchi = Vauchi::new(config).expect("Vauchi::new must succeed");
        assert_eq!(
            vauchi.distinct_ohttp_route().as_deref(),
            Some("https://ohttp.vauchi.app"),
        );
    }

    // @scenario: sync_privacy :: sync adapter never inherits direct fallback
    //
    // Action transports fail closed when OHTTP is unavailable (#1375).
    #[test]
    fn action_transport_never_inherits_direct_fallback() {
        use crate::api::VauchiConfig;
        use crate::network::{
            HttpTransportAdapter, MessageEnvelope, MessagePayload, NetworkError, PROTOCOL_VERSION,
            RegisterMailbox, Transport,
        };

        let dir = tempfile::tempdir().expect("tempdir must succeed");
        let config = VauchiConfig::with_storage_path(dir.path().join("vauchi.db"))
            .with_relay_url("http://127.0.0.1:1")
            .with_ohttp_relay_url("http://127.0.0.1:2");
        assert!(
            !config.ohttp.allow_direct,
            "test premise: production default disables direct connections"
        );
        let vauchi = Vauchi::new(config).expect("Vauchi::new must succeed");

        let server_url = vauchi.config.relay.server_url.clone();
        let timeout = vauchi.config.relay.connect_timeout_ms;
        let mut adapter =
            HttpTransportAdapter::new(vauchi.build_relay_transport(&server_url, timeout));
        adapter.clear_ohttp();
        adapter
            .send(&MessageEnvelope {
                version: PROTOCOL_VERSION,
                message_id: "register".to_string().into(),
                timestamp: 0,
                payload: MessagePayload::RegisterMailbox(RegisterMailbox {
                    tokens: vec!["t".repeat(64)],
                }),
            })
            .expect("mailbox registration is local-only");

        let error = adapter
            .receive()
            .expect_err("missing OHTTP must fail before direct networking");
        assert!(
            matches!(
                error,
                NetworkError::ConnectionFailed(ref message)
                    if message == "OHTTP not configured and direct connections are disabled"
            ),
            "unexpected fail-closed error: {error:?}"
        );
    }

    // =========================================================================
    // W-4: http_relay_url() scheme conversion
    // =========================================================================

    fn vauchi_with_server_url(url: &str) -> (Vauchi, tempfile::TempDir) {
        use crate::api::VauchiConfig;
        let dir = tempfile::tempdir().expect("tempdir must succeed");
        let cfg = VauchiConfig::with_storage_path(dir.path().join("vauchi.db")).with_relay_url(url);
        let v = Vauchi::new(cfg).expect("Vauchi::new must succeed");
        (v, dir)
    }

    // @scenario: ohttp_sync :: URL scheme conversion wss to https
    #[test]
    fn test_http_relay_url_wss_converts_to_https() {
        let (v, _dir) = vauchi_with_server_url("https://relay.example.com/ws");
        assert_eq!(
            v.http_relay_url(),
            "https://relay.example.com/ws",
            "https:// must be converted to https://"
        );
    }

    // @scenario: ohttp_sync :: URL scheme conversion ws to http
    #[test]
    fn test_http_relay_url_ws_converts_to_http() {
        let (v, _dir) = vauchi_with_server_url("http://127.0.0.1:8080/ws");
        assert_eq!(
            v.http_relay_url(),
            "http://127.0.0.1:8080/ws",
            "http:// must be converted to http://"
        );
    }

    // @scenario: ohttp_sync :: URL scheme passthrough for https
    #[test]
    fn test_http_relay_url_https_unchanged() {
        let (v, _dir) = vauchi_with_server_url("https://relay.example.com");
        assert_eq!(
            v.http_relay_url(),
            "https://relay.example.com",
            "https:// must pass through unchanged"
        );
    }

    // @scenario: ohttp_sync :: URL scheme passthrough for http
    #[test]
    fn test_http_relay_url_http_unchanged() {
        let (v, _dir) = vauchi_with_server_url("http://127.0.0.1:8080");
        assert_eq!(
            v.http_relay_url(),
            "http://127.0.0.1:8080",
            "http:// must pass through unchanged"
        );
    }

    // @scenario: pinning :: OHTTP transport pins the OHTTP host, not the relay
    #[test]
    fn ohttp_endpoint_pins_uses_ohttp_host_pin_for_distinct_host() {
        // Production: server_url = relay.vauchi.app, so the OHTTP endpoint
        // derives to the DISTINCT ohttp.vauchi.app. The OHTTP transport must
        // pin the OHTTP host's key, not the relay pins passed in
        // (2026-05-25-relay-ohttp-forward-hop-502).
        let (v, _dir) = vauchi_with_server_url("https://relay.vauchi.app");
        let ohttp = v.http_relay_url();
        assert_ne!(
            ohttp, v.config.relay.server_url,
            "precondition: production OHTTP endpoint is a distinct host"
        );
        let relay_sentinel = vec![PinnedCertificate::new([0x11; 32])];
        let pins = v.ohttp_endpoint_pins(&ohttp, relay_sentinel.clone());
        assert_eq!(
            pins, v.config.relay.ohttp_pinned_certs,
            "distinct OHTTP host must use the OHTTP-host pin set"
        );
        assert_ne!(
            pins, relay_sentinel,
            "must NOT pin the data-relay certs against the OHTTP host"
        );
        assert!(
            !pins.is_empty(),
            "production OHTTP-host pins must not be empty"
        );
    }

    // @scenario: pinning :: OHTTP shares the relay host -> relay pins apply
    #[test]
    fn ohttp_endpoint_pins_uses_relay_pins_when_same_host() {
        // Self-host / local: no distinct OHTTP relay, so the OHTTP endpoint
        // equals server_url and the data-relay pins (passed in) apply.
        let (v, _dir) = vauchi_with_server_url("http://127.0.0.1:8081");
        let target = v.http_relay_url();
        assert_eq!(
            target, v.config.relay.server_url,
            "precondition: non-production OHTTP endpoint equals server_url"
        );
        let relay_sentinel = vec![PinnedCertificate::new([0x22; 32])];
        let pins = v.ohttp_endpoint_pins(&target, relay_sentinel.clone());
        assert_eq!(
            pins, relay_sentinel,
            "same-host OHTTP endpoint must use the data-relay pins"
        );
    }

    // =========================================================================
    // last_sync_unix_seconds (humble-UI follow-up to ios!472)
    // =========================================================================

    // @internal
    #[test]
    fn a_sync_soon_after_an_exchange_waits_out_the_post_exchange_delay() {
        use crate::monotonic::{FakeMonotonicClock, MonotonicClock};
        use std::sync::Arc;

        let fake = Arc::new(FakeMonotonicClock::new());
        let mut v = Vauchi::in_memory().unwrap().with_monotonic(fake.clone());
        v.config.sync.sync_interval_ms = 1_000;
        v.config.sync.sync_interval_min_ms = 1_000;
        v.config.sync.sync_interval_max_ms = 1_000;
        v.config.sync.post_exchange_delay_min_ms = 300_000;
        v.config.sync.post_exchange_delay_max_ms = 300_000;
        let exchanged_at = fake.now();
        v.set_post_exchange_delay();
        fake.advance(Duration::from_secs(10));

        v.update_timing_after_sync();

        assert_eq!(
            v.relay().next_sync_allowed,
            Some(exchanged_at + Duration::from_secs(300))
        );
    }

    // @scenario: ohttp_sync :: last_sync_time records wall-clock on success
    #[test]
    fn last_sync_time_records_wall_clock_via_update_timing() {
        use crate::clock::FakeClock;
        use std::time::{Duration, SystemTime};

        let pinned = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let clock = FakeClock::new(pinned).shared();
        let mut v = Vauchi::in_memory_with_clock(clock).unwrap();

        assert_eq!(
            v.last_sync_time(),
            None,
            "Vauchi starts with no recorded sync — last_sync_time must be None"
        );

        v.update_timing_after_sync();

        assert_eq!(
            v.last_sync_time(),
            Some(1_700_000_000),
            "update_timing_after_sync must capture clock().unix_seconds() so MyInfoEngine can render the relative caption"
        );
    }

    // @scenario: sync_updates :: A later successful sync clears the missed-check note
    #[test]
    fn a_missed_background_run_shows_until_a_sync_succeeds() {
        use crate::clock::FakeClock;
        use std::time::{Duration, SystemTime};

        let clock = std::sync::Arc::new(FakeClock::new(
            SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000),
        ));
        let mut v = Vauchi::in_memory_with_clock(clock.clone()).unwrap();
        v.note_missed_background_run(1_699_999_000);
        assert_eq!(v.missed_background_run(), Some(1_699_999_000));

        clock.advance(Duration::from_secs(60));
        v.update_timing_after_sync();

        assert_eq!(v.missed_background_run(), None);
    }

    // @internal
    #[test]
    fn a_sync_before_the_missed_run_does_not_hide_it() {
        use crate::clock::FakeClock;
        use std::time::{Duration, SystemTime};

        let clock = FakeClock::new(SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000));
        let mut v = Vauchi::in_memory_with_clock(clock.shared()).unwrap();
        v.update_timing_after_sync();

        v.note_missed_background_run(1_700_000_600);

        assert_eq!(v.missed_background_run(), Some(1_700_000_600));
    }
}
