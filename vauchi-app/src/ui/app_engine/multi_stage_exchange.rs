// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Engine-owned multi-stage exchange (slice 32m T1.2b).
//!
//! The poll-driven [`MultiStageMachine`] lives on `AppEngine` so every
//! frontend — mobile (`PlatformAppEngine` delegates here) and
//! desktop/C-ABI (`vauchi-cabi` wraps `AppEngine` directly) — shares
//! one source of truth. There is no cycle thread and no listener
//! bridge.
//!
//! Mirrors the slice 32l device-link-initiator integration
//! ([`super::device_link_initiator`]) verbatim. The 32l Phase 1a / 1b
//! split applies here too:
//!
//! - **T1.2b (Phase 1a equivalent):** add the AppEngine integration
//!   so cabi/windows get the poll-driven path. PlatformAppEngine
//!   still owns its parallel cycle-thread bridge — would double-drive
//!   on mobile.
//! - **T1.2c (Phase 1b equivalent):** PlatformAppEngine dedup —
//!   stops calling `MobileMultiStageSession::start()` /
//!   `ensure_multi_stage_session` on screen entry. AppEngine becomes
//!   the sole driver.
//! - **T3.1 (Phase 4 equivalent):** delete the cycle-thread
//!   machinery in `vauchi-platform/src/multistage_exchange.rs`.
//!
//! - [`AppEngine::sync_multi_stage_lifecycle`] ensures / cancels the
//!   machine on entry / exit of [`AppScreen::MultiStageExchange`]
//!   (called from `navigate_to_internal`, mirroring the device-link
//!   lifecycle).
//! - [`AppEngine::advance_multi_stage_session`] runs one non-blocking
//!   protocol step; called from `poll_notifications`.
//! - [`AppEngine::apply_multi_stage_event`] maps a [`MultiStageEvent`]
//!   onto the existing `MultiStageExchangeEngine::set_*` setters (the
//!   same bridge entry points the cycle thread used pre-32m).

use super::{AppEngine, AppScreen};
use crate::orchestrator::multi_stage_machine::{
    MultiStageEvent, MultiStageMachine, MultiStagePhase,
};
use vauchi_core::Command;
use vauchi_core::exchange::AccelerometerProximityState;
use vauchi_core::exchange::AudioProximityState;
use vauchi_core::exchange::Holding;
use vauchi_core::exchange::LinkFeedback;
use vauchi_core::exchange::MultiStageSession;
use vauchi_core::exchange::mode::ExchangeMode;

/// What a finalized exchange gives this phone to save.
struct ExchangeMaterial {
    contact: vauchi_core::Contact,
    ratchet: Option<(vauchi_core::crypto::DoubleRatchetState, bool)>,
    saved: SavedExchange,
}

/// What the success screen needs from a contact just saved.
struct SavedExchange {
    contact_id: String,
    peer_name: String,
    received_fields: Vec<(String, String, String)>,
}

/// Wraps the machine. Its session is rebuilt on each screen entry (the
/// identity or card may have changed), so nothing is cached across them.
pub(crate) struct MultiStageHolder {
    machine: MultiStageMachine,
    /// How long the frame we last put on screen is meant to be shown. The
    /// heartbeat that drives this machine reads it to schedule the next
    /// advance, so the display runs at the protocol's own cadence instead of
    /// the idle app heartbeat.
    last_frame_ms: Option<u32>,
    /// A restored contact saved before the peer's DONE was read, still
    /// waiting for its rekey: it adopts the exchange's key once DONE is.
    rekey_awaiting_peer: Option<vauchi_core::Contact>,
    /// A finalized repeat exchange that waits for a person before either
    /// phone saves (vauchi/private#1285).
    repeat: Option<reconnect::RepeatWait>,
}

#[path = "multi_stage_reconnect.rs"]
mod reconnect;

impl AppEngine {
    /// Build / cancel the multi-stage machine on entry / exit of the
    /// `MultiStageExchange` screen. Mirrors `sync_device_link_lifecycle`.
    pub(super) fn sync_multi_stage_lifecycle(&mut self, old: &AppScreen, new: &AppScreen) {
        let was = matches!(old, AppScreen::MultiStageExchange { .. });
        let is = matches!(new, AppScreen::MultiStageExchange { .. });
        match (was, is) {
            (true, false) => self.cancel_multi_stage_session(),
            (false, true) => {
                if let AppScreen::MultiStageExchange { mode } = new {
                    self.ensure_multi_stage_session(*mode);
                }
            }
            _ => {}
        }
    }

    /// Lazily build the machine. Idempotent: a no-op when a machine
    /// is already held. A missing identity is non-fatal — the screen
    /// falls back to the empty engine and the next navigation attempt
    /// re-tries; a refused session ends on the failure screen with its
    /// reason in words (vauchi/private#1585).
    ///
    /// `pub` so the platform layer can rebuild the machine for an
    /// in-place retry without an intermediate navigation
    /// (`PlatformAppEngine::handle_action`'s retry branch in T1.2c).
    pub fn ensure_multi_stage_session(&mut self, mode: ExchangeMode) {
        if self.multi_stage_session.is_some() {
            return;
        }
        let session = match self.build_multi_stage_session() {
            Ok(Some(s)) => s,
            Ok(None) => {
                tracing::warn!("multi-stage: cannot start session — no identity / card");
                return;
            }
            Err(reason) => {
                tracing::warn!("multi-stage: session refused before its first frame");
                self.apply_multi_stage_state(vauchi_core::exchange::ProtocolState::Failed(reason));
                return;
            }
        };
        // Milliseconds — the MultiStageMachine's per-frame gate compares
        // `now` against `display_duration_ms`. Seconds here froze the QR
        // for ~1000× its window and deadlocked the exchange
        // (2026-06-03-multistage-qr-exchange-stalls-init-on-device).
        let now = self.vauchi.clock().unix_millis();
        let machine = match mode {
            ExchangeMode::Hover => MultiStageMachine::new_hover(session, now),
            ExchangeMode::TapHoverShake => MultiStageMachine::new_tap_hover_shake(session, now),
            // Every remaining mode that lands on this screen (Glance)
            // maps to the Glance constructor — no proximity handshake.
            _ => MultiStageMachine::new_glance(session, now),
        };
        let machine = match self.last_good_qr_layout {
            Some(layout) => machine.with_start_layout(layout),
            None => machine,
        };
        self.multi_stage_session = Some(MultiStageHolder {
            machine,
            last_frame_ms: None,
            rekey_awaiting_peer: None,
            repeat: None,
        });
        // Build our QR now rather than on the next heartbeat. Until it exists
        // the machine is still `Idle`, and `handle_init` accepts a peer INIT
        // only while `Advertising` — so every peer frame the camera decodes in
        // the meantime is discarded in silence. Device-measured at 29.1 s from
        // "Exchange started" to the first QR, throwing away 40 peer INITs
        // (`2026-08-18-hover-transfer-stalls-on-the-last-chunk`).
        self.advance_multi_stage_session();
        self.reschedule_wakeup_for_new_session();
    }

    /// Cancel + drop the active machine. Idempotent. `pub` so
    /// binding crates can cancel without a nav-out (matches the
    /// 32l `cancel_device_link_session` signature).
    pub fn cancel_multi_stage_session(&mut self) {
        if let Some(mut holder) = self.multi_stage_session.take() {
            let _ = holder.machine.cancel();
        }
    }

    /// One non-blocking protocol step. Called from
    /// `poll_notifications`. Returns true if the engine's
    /// `ScreenModel` was updated.
    pub(crate) fn advance_multi_stage_session(&mut self) -> bool {
        // Milliseconds — the MultiStageMachine's per-frame gate compares
        // `now` against `display_duration_ms`. Seconds here froze the QR
        // for ~1000× its window and deadlocked the exchange
        // (2026-06-03-multistage-qr-exchange-stalls-init-on-device).
        let now = self.vauchi.clock().unix_millis();
        self.state_what_this_phone_holds_for_the_peer();
        let (event, stalled, link) = match self.multi_stage_session.as_mut() {
            Some(holder) => {
                let event = holder.machine.advance(now);
                if let Some(layout) = holder.machine.last_good_layout() {
                    self.last_good_qr_layout = Some(layout);
                }
                (
                    event,
                    holder.machine.is_frame_stalled(),
                    holder.machine.link_feedback(),
                )
            }
            None => return false,
        };
        let stalled_changed = self.apply_multi_stage_stalled(stalled);
        let link_changed =
            self.apply_multi_stage_link_feedback(link) | self.apply_multi_stage_peer_confirmed();
        let event_changed = self.apply_multi_stage_event(event);
        let repeat_changed = self.resolve_repeat_exchange();
        stalled_changed || link_changed || event_changed || repeat_changed
    }

    /// Translate a frontend-emitted [`vauchi_core::Event`] into a
    /// machine transition. Returns the matching `MultiStageEvent` for
    /// `apply_multi_stage_event` consumption; returns
    /// `MultiStageEvent::None` if no machine is active.
    ///
    /// `PlatformAppEngine` / cabi route the platform-emitted
    /// `Event::QrScanned` / `Event::AudioSamplesRecorded` here from
    /// the existing `handle_hardware_event` entry point. T1.2c removes
    /// the parallel cycle-thread route from `PlatformAppEngine`.
    ///
    /// T1.2c calls this from `PlatformAppEngine` for the QrScanned
    /// hardware event and the `peer_scan` TextChanged UserAction.
    pub fn forward_multi_stage_hardware_event(
        &mut self,
        event: &vauchi_core::Event,
    ) -> MultiStageEvent {
        // Milliseconds — the MultiStageMachine's per-frame gate compares
        // `now` against `display_duration_ms`. Seconds here froze the QR
        // for ~1000× its window and deadlocked the exchange
        // (2026-06-03-multistage-qr-exchange-stalls-init-on-device).
        let now = self.vauchi.clock().unix_millis();
        match self.multi_stage_session.as_mut() {
            Some(holder) => holder.machine.handle_hardware_event(event, now),
            None => MultiStageEvent::None,
        }
    }

    /// Map a [`MultiStageEvent`] onto the engine's
    /// `MultiStageExchangeEngine::set_*` setters (the same bridge
    /// entry points the cycle thread used pre-32m). Returns true if
    /// the engine accepted the update.
    ///
    /// `pub` so the platform layer can consume a `MultiStageEvent`
    /// produced by `forward_multi_stage_hardware_event` in the
    /// QrScanned + peer-scan routes.
    pub fn apply_multi_stage_event(&mut self, event: MultiStageEvent) -> bool {
        let peer_seen = matches!(
            event,
            MultiStageEvent::PeerDiscovered | MultiStageEvent::TransferProgress { .. }
        );
        // The audio check starts when this phone's turn has come, which no
        // single event marks (vauchi/private#1300): the machine is asked on
        // every event and answers once. Later rounds and the second voice's
        // answer come out of the events that carry a recording.
        if let Some(holder) = self.multi_stage_session.as_mut() {
            let mut cmds = holder.machine.try_audio_handshake_start();
            let started = !cmds.is_empty();
            cmds.extend(holder.machine.take_audio_commands());
            if !cmds.is_empty() {
                self.extend_pending_commands(cmds);
            }
            if started {
                let _ = self.apply_multi_stage_audio_proximity(AudioProximityState::Listening);
            }
        }
        // TapHoverShake-only: on the same `PeerDiscovered` edge, start the
        // accelerometer shake capture. `try_accel_capture_start` is mode-gated
        // (Glance/Hover return `[]`) and idempotent, so this is a no-op for
        // every other mode and on repeat discovery events.
        if peer_seen && let Some(holder) = self.multi_stage_session.as_mut() {
            let accel_cmds = holder.machine.try_accel_capture_start();
            if !accel_cmds.is_empty() {
                self.extend_pending_commands(accel_cmds);
                let _ =
                    self.apply_multi_stage_accel_proximity(AccelerometerProximityState::Listening);
            }
        }
        match event {
            MultiStageEvent::None => false,
            MultiStageEvent::QrFrameReady(payload) => {
                if let Some(holder) = self.multi_stage_session.as_mut() {
                    holder.last_frame_ms = Some(payload.display_duration_ms);
                }
                self.apply_multi_stage_qr_payload(&payload)
            }
            MultiStageEvent::AudioProximityChanged(state) => {
                self.apply_multi_stage_audio_proximity(state)
            }
            MultiStageEvent::AccelProximityChanged(state) => {
                self.apply_multi_stage_accel_proximity(state)
            }
            MultiStageEvent::PeerDiscovered => {
                self.apply_multi_stage_state(vauchi_core::exchange::ProtocolState::Discovered)
            }
            MultiStageEvent::TransferProgress {
                chunks_sent,
                chunks_total,
                chunks_received,
                peer_chunks_total,
            } => self.apply_multi_stage_state(vauchi_core::exchange::ProtocolState::Transferring {
                chunks_sent,
                chunks_total,
                chunks_received,
                peer_chunks_total,
            }),
            MultiStageEvent::Verifying => {
                self.apply_multi_stage_state(vauchi_core::exchange::ProtocolState::Verifying)
            }
            MultiStageEvent::Confirming => {
                self.apply_multi_stage_state(vauchi_core::exchange::ProtocolState::Confirming)
            }
            MultiStageEvent::Finalized { peer_name } => {
                if let Some(wait) = self.repeat_exchange_wait() {
                    return self.begin_repeat_exchange(wait, peer_name);
                }
                // Save first: DONE tells the peer we saved it, so it may be
                // shown only after a save that succeeded (vauchi/private#1217).
                // A failed save shows FAIL to the peer for its linger; the
                // machine reports the failure when it ends.
                let Some(saved) = self.persist_exchanged_contact() else {
                    if let Some(holder) = self.multi_stage_session.as_mut() {
                        holder.machine.save_failed();
                    }
                    return false;
                };
                if let Some(holder) = self.multi_stage_session.as_mut() {
                    holder.machine.mark_saved();
                }
                // Seed the success-screen broadcast with the final frame
                // *before* any Finalized screen builds. The first build reads
                // `current_qr_data`; without this it shows whatever that last
                // held — a stale DATA chunk — until the next frame tick, and a
                // peer still waiting can lock onto DATA and time out with no
                // contact (device-proven half-exchange, 2026-07-25
                // Pixel↔Samsung Hover). DONE is the only frame the trailing
                // peer needs to finalize.
                if let Some(final_frame) = self
                    .multi_stage_session
                    .as_ref()
                    .map(|h| h.machine.finalization_qr())
                {
                    let _ = self.apply_multi_stage_qr_payload(&final_frame);
                }
                // Dev instrumentation (dev-logging only; counts, no QR data):
                // own reflection against peer reads (vauchi/private#450).
                if let Some((own, peer)) = self
                    .multi_stage_session
                    .as_ref()
                    .map(|h| h.machine.frame_counts())
                {
                    tracing::info!("[MSX] finalized: frames own={own} peer={peer}");
                }
                let state_applied =
                    self.apply_multi_stage_state(vauchi_core::exchange::ProtocolState::Finalized);
                self.finish_exchanged_contact(saved);
                if !peer_name.is_empty() {
                    let _ = self.apply_multi_stage_finalized(peer_name);
                }
                state_applied
            }
            MultiStageEvent::Completed => {
                // Dev instrumentation (dev-logging only; no PII): the end of
                // the DONE / BOTH ending, or of the 60 s grace (design D6).
                tracing::info!("[MSX] ending: session ended");
                self.apply_multi_stage_session_ended()
            }
            MultiStageEvent::Failed { reason } => {
                self.apply_multi_stage_state(vauchi_core::exchange::ProtocolState::Failed(reason))
            }
        }
    }

    /// How long the frame currently on screen should be shown, if a machine
    /// is live. `None` when idle or before the first frame.
    pub(crate) fn multi_stage_frame_ms(&self) -> Option<u32> {
        self.multi_stage_session
            .as_ref()
            .and_then(|h| h.last_frame_ms)
    }

    /// Whether a multi-stage machine is currently held. Used by the
    /// platform-side dedup (T1.2c) to skip its cycle-thread spawn
    /// when the AppEngine already owns the session.
    pub fn multi_stage_session_active(&self) -> bool {
        self.multi_stage_session.is_some()
    }

    /// Read the held machine's current phase, if any. Test seam +
    /// cabi/windows screen-rendering helper.
    pub fn multi_stage_phase(&self) -> Option<MultiStagePhase> {
        self.multi_stage_session.as_ref().map(|h| h.machine.phase())
    }

    /// Feed one frame the shell decoded off the peer's screen into the
    /// machine. Returns true if the machine consumed it.
    ///
    /// The shell reports a decode as an opaque text value on the capture
    /// node's binding — it has no `Event::QrScanned` to send and no
    /// domain vocabulary to name the node with (ADR-021 / ADR-066). The
    /// reducer resolves that binding back to `peer_scan` and lands here,
    /// which is the only production path from a camera to this machine.
    /// Its absence was
    /// `2026-08-18-hover-decodes-the-peer-qr-but-never-advances`: a Pixel
    /// decoded 1146 `INI2` frames while the machine sat in `Advertising`,
    /// because the only callers of
    /// [`Self::forward_multi_stage_hardware_event`] were tests.
    pub(crate) fn apply_multi_stage_peer_scan(&mut self, qr: &str) -> bool {
        let event = self.forward_multi_stage_hardware_event(&vauchi_core::Event::QrScanned {
            data: qr.to_string(),
        });
        self.state_what_this_phone_holds_for_the_peer();
        let (stalled, link) = self
            .multi_stage_session
            .as_ref()
            .map(|h| (h.machine.is_frame_stalled(), h.machine.link_feedback()))
            .unwrap_or_default();
        let stalled_changed = self.apply_multi_stage_stalled(stalled);
        let link_changed =
            self.apply_multi_stage_link_feedback(link) | self.apply_multi_stage_peer_confirmed();
        let event_changed = self.apply_multi_stage_event(event);
        let repeat_changed = self.resolve_repeat_exchange();
        stalled_changed || link_changed || event_changed || repeat_changed
    }

    /// Drain any commands the machine emitted that aren't routed
    /// through the standard `extend_pending_commands` path. T1.2b /
    /// T1.2c emit all commands via `apply_multi_stage_event`
    /// directly into `AppEngine::pending_commands`; this method is
    /// kept for symmetry with the device-link API and may surface
    /// future fan-out (e.g. test-driven probes) without a new public
    /// drain.
    #[doc(hidden)]
    pub fn drain_multi_stage_commands(&mut self) -> Vec<Command> {
        Vec::new()
    }

    /// The session for our identity and own card, whose payload the
    /// identity signs (vauchi/private#1217).
    ///
    /// Returns `None` when no identity exists (the screen falls back
    /// to the engine's default chrome — the user must complete
    /// onboarding before reaching this screen anyway).
    /// Answers the session once the peer's signed payload verified: does
    /// this phone already hold that identity as an exchanged contact? The
    /// session shows no confirm before the answer (vauchi/private#1285). A
    /// failed lookup states nothing, and the step timeout ends the exchange.
    fn state_what_this_phone_holds_for_the_peer(&mut self) {
        let Some(peer_identity) = self
            .multi_stage_session
            .as_ref()
            .and_then(|holder| holder.machine.peer_awaiting_statement())
        else {
            return;
        };
        let Ok(held) = self
            .vauchi
            .holds_exchanged_contact(&hex::encode(peer_identity))
        else {
            tracing::error!("[MSX] Failed: contact lookup for the verified peer");
            return;
        };
        let holding = if held {
            Holding::Peer
        } else {
            Holding::Nothing
        };
        if let Some(holder) = self.multi_stage_session.as_mut() {
            holder.machine.state_holding(holding);
        }
    }

    /// The session, `None` without an identity, or the refusal in words.
    fn build_multi_stage_session(&self) -> Result<Option<MultiStageSession>, String> {
        if self.vauchi.identity().is_none() {
            return Ok(None);
        }
        let session = self.vauchi.multi_stage_exchange_session(
            &self.pending_exchange_groups,
            self.pending_exchange_display_name.as_deref(),
        );
        #[cfg(feature = "notice-core")]
        let session = session.map_err(|error| {
            crate::orchestrator::hover_refusal_text::hover_refusal_text(
                &error,
                self.render_context.resolved_locale(),
            )
        });
        #[cfg(not(feature = "notice-core"))]
        let session = session.map_err(|error| error.to_string());
        session.map(Some)
    }

    /// Persist the just-finalized peer as an exchanged contact + ratchet.
    ///
    /// Restores the terminal-side job the retired cycle thread's
    /// `on_finalized` listener used to do. The poll path dropped it, so
    /// the exchange finalized internally but no contact was ever saved
    /// (2026-06-03-multistage-qr-exchange-stalls-init-on-device, Part B).
    ///
    /// `None` when nothing was saved: the caller fails the exchange, so
    /// the peer never reads a DONE for a contact this phone does not hold
    /// (vauchi/private#1217). The identity saved is the one the peer's
    /// payload signature verified for, never a self-asserted one.
    fn persist_exchanged_contact(&mut self) -> Option<SavedExchange> {
        let ExchangeMaterial {
            contact,
            ratchet,
            saved,
        } = self.finalized_exchange_material()?;
        self.save_exchange_material(&contact, ratchet)?;
        Some(saved)
    }

    /// The contact, ratchet and success-screen content a finalized
    /// exchange gives this phone, before anything is saved.
    fn finalized_exchange_material(&self) -> Option<ExchangeMaterial> {
        // Copy the peer off under a short borrow so the `self.vauchi`
        // persistence calls below don't fight the borrow.
        let Some((peer, transport_key)) = self.multi_stage_session.as_ref().and_then(|h| {
            Some((
                h.machine.received_peer()?.clone(),
                h.machine.transport_key()?,
            ))
        }) else {
            // Dev instrumentation (no PII). Reaching "Exchange Complete" without
            // the verified peer / transport key means we finalized without the
            // decrypted peer card — the 2026-07-25 Samsung half-exchange symptom.
            tracing::info!("[MSX] persist SKIP: no received peer/transport_key at Finalized");
            return None;
        };
        let peer_pk = peer.identity_pk;
        let card = peer.card;
        // Pull the success-screen content off the peer card before it is
        // moved into the contact (2026-06-04-exchange-terminal-screens).
        let peer_name = card.display_name().to_string();
        let received_fields: Vec<(String, String, String)> = card
            .fields()
            .iter()
            .map(|f| {
                (
                    format!("{:?}", f.field_type()),
                    f.label().to_string(),
                    f.value().to_string(),
                )
            })
            .collect();
        let our_identity = *self.vauchi.identity()?.signing_public_key();
        let now = self.vauchi.clock().unix_seconds();
        let mut contact = vauchi_core::Contact::from_exchange(
            peer_pk,
            card,
            vauchi_core::crypto::SymmetricKey::from_bytes(transport_key),
            now,
        );
        // Confirmable but unconfirmed: multi-stage has no in-person ack (its QR
        // channel is not reliably live post-Finalized, unlike BLE's radio), but
        // P3 relay-sync resolves it after the parties part — the tokens derive
        // from the stored shared key. So record Pending; the banner surfaces it,
        // and the 7-day timer decays to Unreciprocated only if sync never
        // confirms (2026-06-04-exchange-terminal-screens; P3 relay-sync).
        contact.set_reciprocity(vauchi_core::exchange::reciprocity::Reciprocity::Pending);
        let contact_id = contact.id().to_string();
        // Build the role-correct Double Ratchet (owned data, so the session
        // borrow ends before the save below). A None splits two ways: no
        // session at all (benign — the repeat-exchange card-only upsert), or a
        // live session whose ratchet bootstrap failed. The latter is a broken
        // channel: the contact is saved WITHOUT a ratchet, so every later card
        // update fails to decrypt (sync.receive_phase rejected=N) — surface it
        // instead of swallowing (2026-06-28-sync-delivery-sent-not-received).
        let ratchet = match self.multi_stage_session.as_ref() {
            None => None,
            Some(h) => {
                let built = h.machine.build_exchange_ratchet(&our_identity, &peer_pk);
                if built.is_none() {
                    tracing::warn!(
                        "multi-stage: build_exchange_ratchet returned None despite an \
                         active session — contact saved WITHOUT a ratchet; incoming \
                         card updates will not decrypt"
                    );
                }
                built
            }
        };
        Some(ExchangeMaterial {
            contact,
            ratchet,
            saved: SavedExchange {
                contact_id,
                peer_name,
                received_fields,
            },
        })
    }

    /// Saves a finalized exchange's contact by the rule for a phone that
    /// was not asked anything: a new contact is stored with its key, an
    /// existing one keeps its key. `None` when nothing was saved.
    fn save_exchange_material(
        &mut self,
        contact: &vauchi_core::Contact,
        ratchet: Option<(vauchi_core::crypto::DoubleRatchetState, bool)>,
    ) -> Option<()> {
        // Upsert + rekey via the unified core routine so a REPEAT multi-stage
        // exchange updates the peer's card and rekeys, instead of silently
        // dropping it: the old `add_contact` rejected the duplicate id and
        // returned before the ratchet was saved. Repeat-exchange decision
        // 2026-06-27.
        self.exchange_was_reconnection = self.contact_already_held(contact.id());
        let peer_saved = self
            .multi_stage_session
            .as_ref()
            .is_some_and(|h| h.machine.peer_saved());
        #[cfg(feature = "notice-core")]
        let persisted = {
            let registry = self
                .multi_stage_session
                .as_ref()?
                .machine
                .received_peer()?
                .registry
                .as_ref()?;
            let (ratchet, is_initiator) = ratchet?;
            self.vauchi
                .save_exchanged_cohort_contact(
                    contact,
                    &ratchet,
                    is_initiator,
                    registry,
                    peer_saved,
                )
                .map(|awaiting| {
                    if awaiting && let Some(holder) = self.multi_stage_session.as_mut() {
                        holder.rekey_awaiting_peer = Some(contact.clone());
                    }
                })
        };
        #[cfg(not(feature = "notice-core"))]
        let persisted = match ratchet {
            Some((ratchet, is_initiator)) if peer_saved => {
                self.vauchi
                    .save_exchanged_contact(contact, &ratchet, is_initiator)
            }
            Some((ratchet, is_initiator)) => self
                .vauchi
                .save_exchanged_contact_before_peer_saved(contact, &ratchet, is_initiator)
                .map(|awaiting| {
                    if awaiting && let Some(holder) = self.multi_stage_session.as_mut() {
                        holder.rekey_awaiting_peer = Some(contact.clone());
                    }
                }),
            // No session ratchet at completion — upsert the card alone; the
            // channel can't be (re)keyed without the session.
            None => self.vauchi.save_exchanged_card(contact),
        };
        if persisted.is_err() {
            tracing::warn!("multi-stage: failed to persist exchanged contact");
            return None;
        }
        // Dev instrumentation (no PII): the persist landed. Pairs with the
        // SKIP logs above so a device run shows definitively whether each side
        // saved the exchanged contact (2026-07-25 Samsung half-exchange).
        tracing::info!("[MSX] persist OK: exchanged contact saved");
        Some(())
    }

    /// A restored contact saved before the peer's DONE adopts the
    /// exchange's key once that DONE is read (vauchi/private#1217).
    fn adopt_rekey_once_peer_saved(&mut self) {
        let Some(our_identity) = self.vauchi.identity().map(|i| *i.signing_public_key()) else {
            return;
        };
        let Some(holder) = self.multi_stage_session.as_mut() else {
            return;
        };
        if !holder.machine.peer_saved() {
            return;
        }
        let Some(contact) = holder.rekey_awaiting_peer.take() else {
            return;
        };
        let ratchet = self.multi_stage_session.as_ref().and_then(|h| {
            h.machine
                .build_exchange_ratchet(&our_identity, contact.public_key()?)
        });
        let adopted = match ratchet {
            Some((ratchet, is_initiator)) => self
                .save_exchange_material(&contact, Some((ratchet, is_initiator)))
                .is_some(),
            None => {
                tracing::warn!("multi-stage: no ratchet for the restored contact's rekey");
                false
            }
        };
        // Kept for the next scan: a failure here must not lose the rekey
        // the peer's DONE allowed.
        if !adopted && let Some(holder) = self.multi_stage_session.as_mut() {
            holder.rekey_awaiting_peer = Some(contact);
        }
    }

    /// The saved exchange's location request, ceremony and success screen.
    fn finish_exchanged_contact(&mut self, saved: SavedExchange) {
        let SavedExchange {
            contact_id,
            peer_name,
            received_fields,
        } = saved;
        // Capture-at-exchange (ADR-051): ask the frontend for the current
        // location so we can record where this contact was met. The reply
        // (Event::LocationResult) is consumed in handle_hardware_event.
        self.request_exchange_location(contact_id.clone());

        // Ceremony (M2 S4): validated + persisted success — once per
        // Finalized (persist bails above on any earlier failure).
        self.extend_pending_commands(vec![crate::ui::exchange::ceremony::exchange_celebrate()]);

        // Assemble the rich success screen: what they shared (above),
        // which of our own fields this new contact can now see, and the
        // group(s) they joined (none on the multi-stage path yet).
        let my_visible_fields: Vec<String> = self
            .vauchi
            .own_card()
            .ok()
            .flatten()
            .map(|own| {
                own.fields()
                    .iter()
                    .filter(|f| {
                        self.vauchi
                            .get_effective_field_visibility(&contact_id, f.id())
                            .unwrap_or(false)
                    })
                    .map(|f| f.label().to_string())
                    .collect()
            })
            .unwrap_or_default();
        // Assign the contact to the groups chosen in the preamble and
        // resolve their names for the success screen (best-effort: a
        // group failure doesn't block the exchange).
        let pending_groups = std::mem::take(&mut self.pending_exchange_groups);
        let _ = self.pending_exchange_display_name.take();
        let mut group_names = Vec::new();
        for group_id in &pending_groups {
            if self
                .vauchi
                .add_contact_to_group(group_id, &contact_id)
                .is_ok()
                && let Ok(group) = self.vauchi.get_group(group_id)
            {
                group_names.push(group.name().to_string());
            }
        }
        let summary = crate::ui::exchange::success::ExchangeSuccessSummary {
            peer_name,
            received_fields,
            my_visible_fields,
            group_names,
            is_reconnection: false,
            already_held_unchanged: false,
            already_held_use_hover: false,
        };
        self.apply_multi_stage_success_summary(summary);
    }

    /// Bridge from the multi-stage cycle thread — push a state
    /// transition into the active `MultiStageExchangeEngine`.
    ///
    /// No-op when the active engine is not the multi-stage one
    /// (frontend left the screen between callback dispatch and lock
    /// acquisition). Returns `true` when the bridge applied the
    /// state, `false` otherwise — useful for the platform layer to
    /// decide whether to fire screen-invalidation notifications.
    ///
    /// Pair 4 of `_private/docs/problems/2026-04-28-pure-humble-ui-retire-native-screens`.
    pub fn apply_multi_stage_state(&mut self, state: vauchi_core::exchange::ProtocolState) -> bool {
        self.engine
            .apply_update(crate::ui::EngineUpdate::MultiStage(
                crate::ui::MultiStageUpdate::State(state),
            ))
    }

    /// Bridge from the multi-stage cycle thread — push the latest QR
    /// payload (own card) into the active `MultiStageExchangeEngine`.
    pub fn apply_multi_stage_qr_payload(
        &mut self,
        payload: &vauchi_core::exchange::QrPayload,
    ) -> bool {
        self.engine
            .apply_update(crate::ui::EngineUpdate::MultiStage(
                crate::ui::MultiStageUpdate::QrPayload(payload.clone()),
            ))
    }

    /// Bridge from the multi-stage cycle thread — record the peer
    /// display name on the `Finalized` transition.
    pub fn apply_multi_stage_finalized(&mut self, contact_name: String) -> bool {
        self.engine
            .apply_update(crate::ui::EngineUpdate::MultiStage(
                crate::ui::MultiStageUpdate::Finalized(contact_name),
            ))
    }

    /// Build the shared exchange-success summary from a just-persisted
    /// contact: who you exchanged with, what they shared, which of *your*
    /// fields they can now see, and the groups they joined. Mode-agnostic
    /// so every exchange engine can render the same terminal screen
    /// (2026-06-04-exchange-terminal-screens). Returns the default
    /// (status-only) summary if the contact can't be read back.
    /// Whether storage already holds `contact_id`. Only meaningful *before*
    /// the exchange upsert: the id is derived from the peer's key, so after
    /// it an update and an insert are indistinguishable.
    pub(crate) fn contact_already_held(&self, contact_id: &str) -> bool {
        self.vauchi.get_contact(contact_id).ok().flatten().is_some()
    }

    pub(crate) fn build_exchange_summary(
        &self,
        contact_id: &str,
        group_names: Vec<String>,
    ) -> crate::ui::exchange::success::ExchangeSuccessSummary {
        let Some(contact) = self.vauchi.get_contact(contact_id).ok().flatten() else {
            return Default::default();
        };
        let card = contact.card();
        let received_fields: Vec<(String, String, String)> = card
            .fields()
            .iter()
            .map(|f| {
                (
                    format!("{:?}", f.field_type()),
                    f.label().to_string(),
                    f.value().to_string(),
                )
            })
            .collect();
        let my_visible_fields: Vec<String> = self
            .vauchi
            .own_card()
            .ok()
            .flatten()
            .map(|own| {
                own.fields()
                    .iter()
                    .filter(|f| {
                        self.vauchi
                            .get_effective_field_visibility(contact_id, f.id())
                            .unwrap_or(false)
                    })
                    .map(|f| f.label().to_string())
                    .collect()
            })
            .unwrap_or_default();
        crate::ui::exchange::success::ExchangeSuccessSummary {
            peer_name: card.display_name().to_string(),
            received_fields,
            my_visible_fields,
            group_names,
            is_reconnection: self.exchange_was_reconnection,
            already_held_unchanged: false,
            already_held_use_hover: false,
        }
    }

    /// The success summary of a Link exchange. Core put a new contact in
    /// the groups picked, so those are the groups it is in now. A contact
    /// already held was left as it is, so the summary says "unchanged",
    /// joined no group, and never "updated": the in-person paths'
    /// reconnection flag is not Link's to read (vauchi/private#1285).
    pub(crate) fn build_link_summary(
        &self,
        contact_id: &str,
        already_held: bool,
    ) -> crate::ui::exchange::success::ExchangeSuccessSummary {
        let joined = if already_held {
            Vec::new()
        } else {
            self.vauchi
                .get_groups_for_contact(contact_id)
                .unwrap_or_default()
                .iter()
                .map(|group| group.name().to_string())
                .collect()
        };
        crate::ui::exchange::success::ExchangeSuccessSummary {
            is_reconnection: false,
            already_held_unchanged: already_held,
            ..self.build_exchange_summary(contact_id, joined)
        }
    }

    /// Bridge: attach the rich exchange-success summary (received card +
    /// group + visibility) to the active multi-stage engine so its
    /// success screen renders it (2026-06-04-exchange-terminal-screens).
    pub fn apply_multi_stage_success_summary(
        &mut self,
        summary: crate::ui::exchange::success::ExchangeSuccessSummary,
    ) -> bool {
        self.engine
            .apply_update(crate::ui::EngineUpdate::MultiStage(
                crate::ui::MultiStageUpdate::SuccessSummary(summary),
            ))
    }

    /// Bridge from the multi-stage cycle thread — flag the cycle as
    /// ended so the engine flips to the success / failure terminal
    /// chrome.
    pub fn apply_multi_stage_session_ended(&mut self) -> bool {
        self.engine
            .apply_update(crate::ui::EngineUpdate::MultiStage(
                crate::ui::MultiStageUpdate::SessionEnded,
            ))
    }

    /// Bridge from the multi-stage cycle thread — push an
    /// audio-proximity state transition from the platform-side
    /// orchestrator into the active `MultiStageExchangeEngine`'s
    /// view-state. Phase 1.C.3d of
    /// `_private/docs/planning/todo/2026-05-11-hover-graduation-plan.md`
    /// — sibling of `apply_multi_stage_state` mirroring the existing
    /// bridge pattern.
    ///
    /// Returns `true` if the active engine is the multi-stage one
    /// and the state was applied; `false` otherwise (caller is the
    /// audio-listener bridge in vauchi-platform; a `false` return
    /// indicates the user navigated away mid-handshake, which the
    /// bridge handles by dropping the callback).
    pub fn apply_multi_stage_audio_proximity(
        &mut self,
        state: vauchi_core::exchange::AudioProximityState,
    ) -> bool {
        self.engine
            .apply_update(crate::ui::EngineUpdate::MultiStage(
                crate::ui::MultiStageUpdate::AudioProximity(state),
            ))
    }

    /// TapHoverShake mirror of [`Self::apply_multi_stage_audio_proximity`]:
    /// routes a `MultiStageEvent::AccelProximityChanged` onto the active
    /// engine's `set_accel_proximity`. Returns `false` if the active engine
    /// is not the multi-stage one (navigated away).
    pub fn apply_multi_stage_accel_proximity(
        &mut self,
        state: vauchi_core::exchange::AccelerometerProximityState,
    ) -> bool {
        self.engine
            .apply_update(crate::ui::EngineUpdate::MultiStage(
                crate::ui::MultiStageUpdate::AccelProximity(state),
            ))
    }

    /// Bridge: push `MultiStageMachine::is_frame_stalled()` onto the
    /// active `MultiStageExchangeEngine`'s `Stalled` presentation. Called
    /// alongside every `apply_multi_stage_event` dispatch (`advance_multi_
    /// stage_session` / `apply_multi_stage_peer_scan`) so the flag always
    /// reflects the same tick's phase (`_private/docs/backlog/
    /// 2026-09-10-exchange-stall-and-ble-fallback-states/README.md`).
    pub fn apply_multi_stage_stalled(&mut self, stalled: bool) -> bool {
        self.engine
            .apply_update(crate::ui::EngineUpdate::MultiStage(
                crate::ui::MultiStageUpdate::Stalled(stalled),
            ))
    }

    /// Bridge: push `MultiStageMachine::link_feedback()` onto the active
    /// engine's status line, on the same ticks as the stall flag
    /// (vauchi/private#450).
    pub fn apply_multi_stage_link_feedback(&mut self, feedback: LinkFeedback) -> bool {
        self.engine
            .apply_update(crate::ui::EngineUpdate::MultiStage(
                crate::ui::MultiStageUpdate::LinkFeedback(feedback),
            ))
    }

    /// Bridge: push `MultiStageMachine::peer_confirmed()` with the link
    /// feedback, before the tick's event, so the final screen built on
    /// `Completed` already knows how the exchange ended (plan 5.3).
    fn apply_multi_stage_peer_confirmed(&mut self) -> bool {
        self.adopt_rekey_once_peer_saved();
        let confirmed = self
            .multi_stage_session
            .as_ref()
            .is_some_and(|h| h.machine.peer_confirmed());
        self.engine
            .apply_update(crate::ui::EngineUpdate::MultiStage(
                crate::ui::MultiStageUpdate::PeerConfirmed(confirmed),
            ))
    }

    /// `true` when the active engine is a `MultiStageExchangeEngine`
    /// constructed via [`MultiStageExchangeEngine::new_hover`].
    /// Phase 1.C polish — the platform-binding wire-up
    /// (`PlatformAppEngine::ensure_multi_stage_session`) reads this
    /// to decide whether to register the cycle-thread audio listener
    /// (see `try_autonomous_audio_trigger` mode gate). Returns
    /// `false` for Glance engines and for every non-multi-stage
    /// active engine. Until the Phase 1.E mode-dispatcher in
    /// `screens.rs` flips to per-mode constructors, this always
    /// returns `false`.
    pub fn is_active_engine_multi_stage_hover(&self) -> bool {
        matches!(
            self.engine.engine_output(),
            Some(crate::ui::EngineOutput::MultiStageExchange {
                hover_mode: true,
                ..
            })
        )
    }
}
