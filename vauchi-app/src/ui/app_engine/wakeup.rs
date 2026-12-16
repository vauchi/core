// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! When the app wakes and syncs: the heartbeat's next `ScheduleWakeup`, the
//! platform scheduler's sync tick, the live-session checks that set the
//! cadence, and the step that advances those sessions (ADR-044 Am2a, #603).
use super::{AppEngine, AppScreen};
use crate::notification_types::PendingNotification;
use crate::ui::WorkflowEngine;

impl AppEngine {
    /// Keep the OS's allowance of background runs the shell reported, for
    /// the scheduler's next draws, and answer with the next background run
    /// drawn within it. A job armed under a tighter allowance keeps its long
    /// gap otherwise: 24 h in `rare`, even after the app is opened (#603 run
    /// A2). Out of range is refused and changes nothing (it comes from the
    /// shell, CC-14); `runs` 0 clears it.
    pub(super) fn observe_background_budget(
        &mut self,
        window_secs: u32,
        runs: u32,
    ) -> Result<Vec<vauchi_core::Command>, super::presentation_protocol::AppPresentationError> {
        const MAX_WINDOW_SECS: u32 = 7 * 24 * 3600;
        const MAX_RUNS: u32 = 100_000;
        if !(1..=MAX_WINDOW_SECS).contains(&window_secs) || runs > MAX_RUNS {
            return Err(
                super::presentation_protocol::AppPresentationError::InvalidBackgroundBudget,
            );
        }
        let budget = (runs > 0).then(|| vauchi_core::api::BackgroundBudget {
            window: std::time::Duration::from_secs(u64::from(window_secs)),
            runs,
        });
        #[cfg(feature = "network-http")]
        let changed = budget != self.background_budget;
        self.background_budget = budget;
        #[cfg(feature = "network-http")]
        {
            // Only a changed budget redraws: the worker reports it before
            // every run, and a draw per report would shorten the gaps (#603
            // run A3 C3).
            if changed {
                self.vauchi.pull_sync_deadline_within(budget);
            }
            Ok(vec![background_wakeup(self.next_background_gap())])
        }
        #[cfg(not(feature = "network-http"))]
        Ok(Vec::new())
    }

    /// The platform scheduler's sync tick, and the `ScheduleWakeup` for its
    /// next run. In the background it draws the next deadline from the
    /// background schedule and wakes at it; an open app keeps its 60 s
    /// schedule, so a tick cannot stall its syncs, and the scheduler's next
    /// run still comes at a background gap rather than at the heartbeat's
    /// 30 s beat (#603 option 2).
    #[cfg(feature = "network-http")]
    pub fn scheduler_sync_tick(
        &mut self,
    ) -> vauchi_core::VauchiResult<(vauchi_core::VauchiSyncOutcome, vauchi_core::Command)> {
        let budget = self.background_budget;
        let left_before = self.vauchi.relay_requests_that_may_have_left();
        let tick = if self.in_foreground {
            self.vauchi.periodic_sync_tick()
        } else {
            self.vauchi.background_sync_tick(budget)
        };
        // A failed tick does what a failed tap does (vauchi/private#896).
        let outcome = tick.inspect_err(|error| self.after_sync_error(error, left_before))?;
        let gap = if self.in_foreground {
            self.vauchi.draw_background_sync_gap(budget)
        } else {
            self.next_background_gap()
        };
        // Only a sync that ran stamps the chip: a throttle or a missing key
        // here says nothing about the last sync the person asked for.
        if matches!(outcome, vauchi_core::VauchiSyncOutcome::Ok { .. }) {
            let now_unix = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|since_epoch| since_epoch.as_secs())
                .unwrap_or(0);
            self.sync_chrome_status =
                super::SyncChromeStatus::after_outcome(&outcome, self.sync_chrome_status, now_unix);
        }
        Ok((outcome, background_wakeup(gap)))
    }

    /// When the scheduler's next run comes: at the sync deadline, or at a
    /// fresh draw once that is due.
    #[cfg(feature = "network-http")]
    fn next_background_gap(&self) -> std::time::Duration {
        self.vauchi
            .time_until_sync_due()
            .filter(|until| !until.is_zero())
            .unwrap_or_else(|| self.vauchi.draw_background_sync_gap(self.background_budget))
    }

    /// The shell's platform wakeup fired — a desktop in-process interval, an
    /// iOS `BGAppRefreshTask`, or an Android `WorkManager` task, scheduled
    /// from a prior [`vauchi_core::Command::ScheduleWakeup`]. Run all work now
    /// due (the same relay/exchange advance + activity-log poll as
    /// [`Self::poll_notifications`]) and emit the *next* `ScheduleWakeup` so
    /// the shell re-arms. Core owns *when* the heartbeat is due (ADR-044 Am2a
    /// Option C); the shell owns only the native wakeup mechanism.
    ///
    /// Returns the OS notifications to post; the next schedule rides
    /// `pending_commands` — the caller drains it via
    /// [`Self::drain_pending_commands`] after this returns. Elapsed-based and
    /// idempotent: a delayed, coalesced, or skipped wake is safe (the
    /// underlying advances/poll are no-ops when nothing is due). Public so
    /// `PlatformAppEngine` can expose it via UniFFI. The frontend bootstraps
    /// the loop by calling this once at launch.
    ///
    /// Compatibility API for shells still consuming typed notifications.
    /// New command executors report [`vauchi_core::Event::WakeupFired`]
    /// through [`Self::dispatch`] to receive notifications and scheduling
    /// together in the canonical command batch.
    pub fn on_wakeup(&mut self) -> Vec<PendingNotification> {
        let before = self.current_screen();
        if self.on_the_lock_screen() && self.refresh_unlock_wait() {
            // The minutes of the unlock wait moved on, or it ended: the
            // field says so in place of the answer to the last try.
            self.validation_error = None;
        }
        self.end_sessions_from_another_auth_mode();
        self.run_pending_restore();
        self.sync_if_due();
        self.sync_opted_in_address_book();
        let notifications = self.poll_notifications();
        super::overlays::advance_due_demo_tip(&self.vauchi);
        if self.current_screen() != before {
            self.re_present_after_heartbeat();
        }
        self.pending_commands.push_back(self.compute_next_wakeup());
        notifications
    }

    /// Tell the shell the heartbeat cadence changed now, not at the end of
    /// its current sleep. `on_wakeup` is the only other place a
    /// `ScheduleWakeup` is emitted, and a shell sleeps until the previous one
    /// comes due: 30 s when idle. A session that goes live in between waited
    /// that sleep out before its first tick, with its QR frozen on the first
    /// frame (`2026-10-02-exchange-first-tick-waits-for-idle-heartbeat`).
    pub(super) fn reschedule_wakeup_for_new_session(&mut self) {
        self.pending_commands.push_back(self.compute_next_wakeup());
    }

    /// Compute the next app-heartbeat wakeup window (ADR-044 Am2a Option C).
    /// Core is the single authority on *when*; the shell only executes the
    /// resulting `ScheduleWakeup`. First cut: a fixed ~30 s foreground cadence
    /// (matching the historical notification poll). The elapsed-based due-math
    /// (wall `Clock` for calendar-relative token rotation, `MonotonicClock`
    /// for runtime-elapsed) refines the *values* without changing the command
    /// shape or the shell contract.
    pub(super) fn compute_next_wakeup(&self) -> vauchi_core::Command {
        let next = self.next_wakeup_but_the_lock_screen();
        // The lock screen says the unlock wait in whole minutes: wake when
        // the number it shows changes, or the wait ends, unless something
        // else is due sooner (a sync, vauchi/private#1593).
        match (self.unlock_wait_changes_in(), &next) {
            (Some(secs), vauchi_core::Command::ScheduleWakeup { delay_millis, .. })
                if u64::from(secs) * 1000 < u64::from(*delay_millis) =>
            {
                vauchi_core::Command::schedule_wakeup(secs, secs, 1, None)
            }
            _ => next,
        }
    }

    fn next_wakeup_but_the_lock_screen(&self) -> vauchi_core::Command {
        // A live multi-stage exchange is driven entirely by this heartbeat:
        // `advance_multi_stage_session` runs inside `poll_notifications`, which
        // runs only on wakeup. At the idle cadence the QR advanced once every
        // 30 s while the protocol is built for a ~300 ms frame — device-observed
        // as one displayed frame against 110 camera decodes, 40 peer INITs
        // dropped before our own QR existed, and 43 s from "Exchange started" to
        // any state change
        // (`2026-08-18-hover-transfer-stalls-on-the-last-chunk`).
        //
        // One second is this command's floor, not the right cadence: the frame
        // dwell core already computes cannot be expressed in whole seconds.
        // The restore is the next thing to run, so the wakeup comes at
        // once: its only purpose is to let "Restoring…" reach the screen
        // first (vauchi/private#273).
        if self.restore_pending() {
            return vauchi_core::Command::schedule_wakeup(0, 1, 1, Some(0));
        }
        if self.multi_stage_session_active() {
            // The frame currently on screen names its own dwell, so the
            // display runs at the protocol's cadence rather than the
            // coarsest interval a whole-second field can express.
            let frame_dwell_ms = self.multi_stage_frame_ms().unwrap_or(300);
            return vauchi_core::Command::schedule_wakeup(1, 1, 1, Some(frame_dwell_ms));
        }
        // A Link rendezvous is several dependent relay round trips (presence
        // deposit, peer epk, card deposit, peer card), each waiting on one
        // side's heartbeat. At the idle cadence two terminals converged in
        // ~90 s; the escrow phase is meant to poll about once a second.
        if self.link_session_active() || self.device_link_session_active() {
            return vauchi_core::Command::schedule_wakeup(1, 1, 1, None);
        }
        // In the background the scheduler wakes once, at the drawn gap, so
        // the wakeup names all of it (#603 option 2).
        #[cfg(feature = "network-http")]
        if !self.in_foreground
            && let Some(until) = self.vauchi.time_until_sync_due()
            && !until.is_zero()
            && self.has_someone_to_sync_with()
        {
            let millis = u32::try_from(until.as_millis()).unwrap_or(u32::MAX).max(1);
            let secs = millis.div_ceil(1000);
            return vauchi_core::Command::schedule_wakeup(secs, secs, 1, Some(millis));
        }
        // Wake when the drawn sync gap ends, not on the next 30 s beat: on
        // the beat, every gap the relay saw was a multiple of 30 s (KU-9,
        // #603), which undoes the exponential schedule.
        #[cfg(feature = "network-http")]
        if let Some(until) = self.vauchi.time_until_sync_due()
            && until < std::time::Duration::from_secs(30)
            && self.has_someone_to_sync_with()
        {
            let millis = u32::try_from(until.as_millis()).unwrap_or(u32::MAX).max(1);
            return vauchi_core::Command::schedule_wakeup(
                millis.div_ceil(1000),
                90,
                1,
                Some(millis),
            );
        }
        vauchi_core::Command::schedule_wakeup(30, 90, 30, None)
    }

    /// A device-link initiator or responder session is live and exchanging
    /// messages or snapshot parts over the broker (private#1528, Slice 9a).
    fn device_link_session_active(&self) -> bool {
        #[cfg(all(feature = "network-http", feature = "storage"))]
        {
            self.device_link_initiator_active()
                || self.device_link_responder_active()
                || self.host_picture_burst.is_some()
                || self.joiner_picture_burst.is_some()
        }
        #[cfg(not(all(feature = "network-http", feature = "storage")))]
        false
    }

    /// A Link-mode rendezvous (initiator on the share screen or responder on
    /// the deep-link screen) is still waiting on the relay. Terminal machines
    /// are dropped by their advance, so "held" means "live".
    pub fn link_session_active(&self) -> bool {
        #[cfg(all(feature = "network-http", feature = "storage"))]
        {
            [&self.link_initiator, &self.link_responder]
                .iter()
                .any(|exchange| exchange.as_ref().is_some_and(|e| e.is_live()))
        }
        #[cfg(not(all(feature = "network-http", feature = "storage")))]
        false
    }

    /// Advance every live relay session (device-link initiator/responder,
    /// link-mode initiator/responder, multi-stage exchange) one protocol step
    /// and tick the active engine's wall-clock. No-op for each idle session.
    /// Shared by `poll_notifications` (the OS-notification cadence) and
    /// `on_wakeup` (the core-scheduled wakeup, ADR-044 Am2a Option C) —
    /// retiring the frontend's `requires_poll` loop that called
    /// `poll_notifications` directly. Events logged by the advances surface as
    /// notifications on the next `poll_notifications` / `on_wakeup`.
    pub(super) fn advance_relay_sessions(&mut self) {
        self.end_sessions_from_another_auth_mode();
        self.drain_events_to_log();

        // Slice 32l T3.1b: advance the device-link initiator one relay step (no-op when idle).
        #[cfg(all(feature = "network-http", feature = "storage"))]
        self.advance_device_link_session();
        // M5 B3 Slice 3: advance the device-link join (responder) one relay step.
        #[cfg(all(feature = "network-http", feature = "storage"))]
        self.advance_device_link_responder_session();
        // Slice 9e: advance any post-Ack background picture bursts (no-op when idle).
        #[cfg(all(feature = "network-http", feature = "storage"))]
        {
            self.advance_host_picture_burst();
            self.advance_joiner_picture_burst();
        }
        // ADR-049: advance the link-mode responder one relay step
        // (no-op off the DeepLinkResponder screen / with no live machine).
        #[cfg(all(feature = "network-http", feature = "storage"))]
        self.advance_link_responder_session();
        // ADR-049: advance the link-mode initiator one relay step
        // (no-op off the LinkExchange screen / with no live machine).
        #[cfg(all(feature = "network-http", feature = "storage"))]
        self.advance_link_initiator_session();
        // Slice 32m T1.2b: advance the multi-stage machine one
        // protocol step (no-op when idle / no active session).
        self.advance_multi_stage_session();

        let now = self.vauchi.clock().unix_seconds();
        // Active-engine wall-clock tick — bounded-wait stall failure (cable
        // DirectTransport `Waiting`; ADR-021, T1.3) plus the BLE engine's
        // asymmetric-discovery fallback `BleConnect` (F0 backoff). Any commands
        // it emits ride `pending_commands` to the shell.
        let tick_cmds = self.engine.tick(now);
        if !tick_cmds.is_empty() {
            self.extend_pending_commands(tick_cmds);
        }
        self.release_ble_session_behind_a_terminal_chrome();
    }

    fn on_the_lock_screen(&self) -> bool {
        self.is_locked() && self.screen == AppScreen::Lock
    }

    /// Seconds until the whole minutes the lock screen shows of the unlock
    /// wait change, or the wait ends; `None` without a wait.
    fn unlock_wait_changes_in(&self) -> Option<u32> {
        if !self.on_the_lock_screen() {
            return None;
        }
        let remaining = self.vauchi.unlock_wait().ok()?.remaining?.as_secs();
        let changes_in = remaining.checked_sub(1)? % 60 + 1;
        u32::try_from(changes_in).ok()
    }

    /// Emit `UpsertAddressBookContact` / `RemoveAddressBookContact` commands
    /// for opted-in contacts when their mirrored state changed (`private#1659`).
    fn sync_opted_in_address_book(&mut self) {
        if self.is_locked() || self.vauchi.auth_mode() == vauchi_core::api::AuthMode::Duress {
            return;
        }
        let Ok(contacts) = self.vauchi.list_contacts() else {
            return;
        };
        let mut cmds = Vec::new();
        for contact in &contacts {
            if !contact.is_save_to_address_book() {
                continue;
            }
            let cmd = super::intercept::address_book_command_for_contact(contact);
            match &cmd {
                vauchi_core::Command::UpsertAddressBookContact { .. } => {
                    if self.address_book_synced.get(contact.id()) != Some(&cmd) {
                        self.address_book_synced
                            .insert(contact.id().to_owned(), cmd.clone());
                        cmds.push(cmd);
                    }
                }
                vauchi_core::Command::RemoveAddressBookContact { .. } => {
                    if self.address_book_synced.remove(contact.id()).is_some() {
                        cmds.push(cmd);
                    }
                }
                _ => {}
            }
        }
        if !cmds.is_empty() {
            self.extend_pending_commands(cmds);
        }
    }
}

#[cfg(feature = "network-http")]
fn background_wakeup(gap: std::time::Duration) -> vauchi_core::Command {
    // Rounded up: a run woken a fraction of a millisecond before the deadline
    // finds the sync not due and skips it.
    let millis = u32::try_from(gap.as_micros().div_ceil(1000))
        .unwrap_or(u32::MAX)
        .max(1);
    let secs = millis.div_ceil(1000);
    vauchi_core::Command::schedule_wakeup(secs, secs, 1, Some(millis))
}
