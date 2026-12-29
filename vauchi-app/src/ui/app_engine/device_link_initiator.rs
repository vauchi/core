// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Engine-owned device-link **initiator** (slice 32l T3.1b).
//!
//! The poll-driven [`DeviceLinkInitiatorMachine`] lives on `AppEngine`
//! so every frontend — mobile (`PlatformAppEngine` delegates here) and
//! desktop/C-ABI (`vauchi-cabi` wraps `AppEngine` directly) — shares one
//! source of truth. There is no cycle thread and no listener bridge.
//!
//! - [`AppEngine::sync_device_link_lifecycle`] ensures / cancels the
//!   machine on entry / exit of [`AppScreen::DeviceLinking`] (called from
//!   `navigate_to_internal`, mirroring the link-responder lifecycle).
//! - [`AppEngine::advance_device_link_session`] runs one non-blocking
//!   relay step; called from `poll_notifications`.
//! - [`AppEngine::dispatch_device_link_side_effects`] feeds the engine's
//!   typed `ActionResult::DeviceLink*` into the machine.
//! - [`AppEngine::apply_initiator_event`] maps an [`InitiatorEvent`] onto
//!   the `device_link_*` screen handlers (see `app_engine/device_link.rs`).

use super::{AppEngine, AppScreen};
use crate::orchestrator::device_link_machine::DeviceLinkPersistence;
use crate::orchestrator::device_link_machine::{DeviceLinkInitiatorMachine, InitiatorEvent};
use crate::orchestrator::device_link_relay::DeviceLinkBroker;
use crate::ui::ActionResult;
use std::sync::Arc;
use std::time::Duration;

use vauchi_core::network::HttpTransport;

use crate::orchestrator::local_listener::{ListenerRuntime, LocalRendezvousListener, mint_code};
use crate::orchestrator::local_rendezvous::{LocalDeviceLinkBroker, SingleCeremonyRendezvous};

/// QR-expiry / relay-listen budget (ADR-035 device-link window = 300 s).
pub(crate) const QR_WINDOW_SECS: u64 = 300;

/// How long a local peer may hold a connection without sending a frame.
/// Generous for a LAN round trip, short enough that a silent peer costs
/// one connection rather than the ceremony.
const LOCAL_READ_TIMEOUT: Duration = Duration::from_secs(5);

/// Holds the initiator machine plus the relay broker it offered on;
/// `advance` polls the same broker each tick. Boxed as a trait object so
/// tests can inject a fake broker (mirrors the responder holder).
pub(crate) struct DeviceLinkInitiatorHolder {
    machine: DeviceLinkInitiatorMachine,
    transport: Box<dyn DeviceLinkBroker + Send>,
    /// Held only so the socket lives exactly as long as the ceremony:
    /// dropping the holder stops the listener (ADR-070).
    _listener: Option<LocalRendezvousListener>,
}

/// Holds the post-Ack host picture burst plus the broker (and optional LAN
/// rendezvous listener) it continues serving on after the link screen finishes
/// (Slice 9e, T67).
pub(crate) struct HostPictureBurstHolder {
    burst: crate::orchestrator::device_link_burst::HostPictureBurst,
    transport: Box<dyn DeviceLinkBroker + Send>,
    _listener: Option<LocalRendezvousListener>,
}

impl AppEngine {
    /// Build / cancel the initiator machine on entry / exit of the
    /// `DeviceLinking` screen. Mirrors `sync_link_responder_lifecycle`.
    pub(super) fn sync_device_link_lifecycle(&mut self, old: &AppScreen, new: &AppScreen) {
        let was = matches!(old, AppScreen::DeviceLinking);
        let is = matches!(new, AppScreen::DeviceLinking);
        if self
            .vauchi
            .own_root_delegated_state()
            .ok()
            .flatten()
            .is_some()
        {
            match (was, is) {
                (true, false) => self.cancel_device_link_session(),
                (false, true) => self.start_root_device_authorization_engine(),
                _ => {}
            }
            return;
        }
        match (was, is) {
            (true, false) => self.cancel_device_link_session(),
            (false, true) => self.ensure_device_link_session(),
            _ => {}
        }
    }

    /// Lazily build the initiator machine and render the
    /// generating-link (QrPending) screen. Idempotent: a no-op when a
    /// machine is already held. Off-screen build errors are non-fatal —
    /// the screen falls back to the `DeviceLinkingEngine` default.
    pub(super) fn ensure_device_link_session(&mut self) {
        if self.device_link_initiator.is_some() {
            return;
        }
        // No link code before the PIN step is passed (#469); its hook calls
        // back here once the PIN is confirmed.
        if self.engine.current_screen().screen_id == "link_confirm_pin" {
            return;
        }
        let (initiator, transport, identity_id, persistence) =
            match self.build_device_link_initiator() {
                Ok(parts) => parts,
                Err(e) => {
                    tracing::warn!("device-link: cannot start initiator: {e}");
                    // Surface it rather than falling back to the engine
                    // default: that default is the QrPending spinner, and
                    // with no machine stored every later
                    // `advance_device_link_session()` returns at its `None`
                    // arm, so nothing ever clears it. `failure_detail` maps
                    // an unrecognised reason to honest generic copy, so the
                    // raw build error never reaches the screen
                    // (2026-08-13-device-link-generation-never-completes).
                    let _ = self.device_link_failed(e);
                    return;
                }
            };
        // Render the generating-link spinner until the offer lands.
        let _ = self.device_link_qr_pending();
        // No relay I/O here — the offer posts on the first
        // `advance_device_link_session()`, so navigation never blocks.
        let mut machine = DeviceLinkInitiatorMachine::new(
            initiator,
            identity_id,
            QR_WINDOW_SECS,
            Some(persistence),
            self.vauchi.auth_session(),
        );

        // Host the ceremony ourselves when the shell has told us where we
        // are on the network; fall back to the relay when it has not. The
        // two devices are in the same room by construction, so the local
        // path is the direct one — and ADR-070 keeps the relay as the
        // fallback rather than removing it.
        let (transport, listener): (Box<dyn DeviceLinkBroker + Send>, _) =
            match self.host_device_link_locally(&mut machine) {
                Some((local, listener)) => (local, Some(listener)),
                None => (Box::new(transport), None),
            };

        self.device_link_initiator = Some(DeviceLinkInitiatorHolder {
            machine,
            transport,
            _listener: listener,
        });
        self.reschedule_wakeup_for_new_session();
    }

    /// Bind a rendezvous this device serves itself, and point `machine` at
    /// it so the invitation advertises where a joiner should connect.
    ///
    /// Returns `None` — leaving the ceremony on the relay — when the shell
    /// has reported no address, or when the socket cannot be bound. A
    /// listener nobody can be told about is pure attack surface, so not
    /// knowing our address is a reason not to open one at all.
    fn host_device_link_locally(
        &self,
        machine: &mut DeviceLinkInitiatorMachine,
    ) -> Option<(Box<dyn DeviceLinkBroker + Send>, LocalRendezvousListener)> {
        let host_address = self.local_network_address.as_deref()?;

        let rendezvous = Arc::new(SingleCeremonyRendezvous::new());
        let listener = LocalRendezvousListener::bind(
            Arc::clone(&rendezvous),
            ListenerRuntime {
                rng: Arc::clone(self.vauchi.rng()),
                clock: Arc::clone(self.vauchi.monotonic()),
                sleeper: Arc::clone(self.vauchi.sleeper()),
            },
            Duration::from_secs(QR_WINDOW_SECS),
            LOCAL_READ_TIMEOUT,
        )
        .map_err(|e| tracing::warn!("device-link: cannot host locally: {e}"))
        .ok()?;

        machine.set_local_rendezvous(format!("{host_address}:{}", listener.port()));
        let broker = LocalDeviceLinkBroker::new(mint_code(self.vauchi.rng().as_ref()), rendezvous);
        Some((Box::new(broker), listener))
    }

    /// The address the active device-link ceremony is advertising, if it
    /// is hosting one. `None` means no ceremony, or one on the relay.
    pub fn device_link_local_rendezvous(&self) -> Option<String> {
        self.device_link_initiator
            .as_ref()
            .and_then(|holder| holder.machine.local_rendezvous())
            .map(str::to_string)
    }

    /// Cancel + drop the active initiator machine. Idempotent. `pub`
    /// so binding crates (cabi, platform) can cancel without a nav-out.
    pub fn cancel_device_link_session(&mut self) {
        if let Some(mut holder) = self.device_link_initiator.take() {
            let _ = holder.machine.cancel(holder.transport.as_ref());
        }
    }

    /// One non-blocking relay step. Called from `poll_notifications`.
    /// Returns true if the device-linking screen changed.
    pub(crate) fn advance_device_link_session(&mut self) -> bool {
        let now = self.vauchi.clock().unix_seconds();
        let session = self.vauchi.auth_session();
        let event = match self.device_link_initiator.as_mut() {
            Some(holder) => holder
                .machine
                .advance(holder.transport.as_ref(), now, session),
            None => return false,
        };
        // Only transitions, never the idle tick: this runs every ~30s on any
        // screen. Without it a relay rejection is invisible — the offer
        // failing with HTTP 502 was diagnosable only by instrumenting this
        // line (2026-08-13-device-link-generation-never-completes).
        if !matches!(event, InitiatorEvent::None) {
            tracing::info!("device-link: advance -> {event:?}");
        }
        self.apply_initiator_event(event)
    }

    /// Translate the engine's typed device-link `ActionResult`s into
    /// machine inputs (confirm / deny / retry).
    pub(super) fn dispatch_device_link_side_effects(&mut self, result: &ActionResult) {
        let now = self.vauchi.clock().unix_seconds();
        let session = self.vauchi.auth_session();
        let event = match (result, self.device_link_initiator.as_mut()) {
            (ActionResult::DeviceLinkConfirmManual { code }, Some(holder)) => {
                Some(holder.machine.confirm_manual(
                    holder.transport.as_ref(),
                    code.clone(),
                    now,
                    session,
                ))
            }
            (ActionResult::DeviceLinkDeny, Some(holder)) => {
                Some(holder.machine.deny(holder.transport.as_ref()))
            }
            _ => None,
        };
        if let Some(event) = event {
            self.apply_initiator_event(event);
        }
        if matches!(result, ActionResult::DeviceLinkRetry) {
            // Engine already moved to QrPending. Drop the stale machine
            // and start a fresh one — its offer fires QrReady.
            self.cancel_device_link_session();
            self.ensure_device_link_session();
        }
    }

    /// Map an [`InitiatorEvent`] onto the engine's `device_link_*`
    /// screen handlers. Returns true if a handler applied.
    fn apply_initiator_event(&mut self, event: InitiatorEvent) -> bool {
        match event {
            InitiatorEvent::None => false,
            InitiatorEvent::QrReady {
                qr_data,
                expires_at_unix,
            } => {
                // Prefer the full join invitation URL for the QR payload.
                // The bare qr_data is retained as a fallback only if the
                // machine has not yet produced an invitation.
                let invitation_url = self
                    .device_link_initiator
                    .as_ref()
                    .and_then(|holder| holder.machine.join_invitation())
                    .map(|invitation| invitation.to_url())
                    .unwrap_or(qr_data);
                self.device_link_qr_ready(invitation_url, expires_at_unix)
                    .is_some()
            }
            InitiatorEvent::ConfirmationRequired {
                device_name,
                confirmation_code,
                ..
            } => self
                .device_link_request_received(device_name, confirmation_code)
                .is_some(),
            InitiatorEvent::Completed { .. } => {
                // Hand off any post-Ack picture burst + broker + LAN listener
                // before the link screen closes so pictures flow in the
                // background without blocking "Linked" (Slice 9e, T67).
                if let Some(mut holder) = self.device_link_initiator.take()
                    && let Some(burst) = holder.machine.take_picture_burst()
                {
                    if let Some(mut previous) = self.host_picture_burst.take() {
                        // Drain any active prior normal-mode burst's remaining
                        // host owed pictures before replacing the slot so
                        // back-to-back links never strand device A (Redteam Kimi F4).
                        previous.burst.abort_and_drain(
                            self.vauchi.clock().unix_seconds(),
                            self.vauchi.auth_session(),
                        );
                    }
                    self.host_picture_burst = Some(HostPictureBurstHolder {
                        burst,
                        transport: holder.transport,
                        _listener: holder._listener,
                    });
                    self.reschedule_wakeup_for_new_session();
                }
                self.device_link_completed().is_some()
            }
            InitiatorEvent::Failed { reason } => match reason.as_str() {
                "qr_expired" => self.device_link_qr_expired().is_some(),
                _ => self.device_link_failed(reason).is_some(),
            },
        }
    }

    /// Build the parts the initiator machine needs from the engine's
    /// `Vauchi`: initiator state, relay transport, identity id, and the
    /// persistence handle (storage path + key from the config).
    fn build_device_link_initiator(
        &self,
    ) -> Result<
        (
            vauchi_core::exchange::DeviceLinkInitiator,
            HttpTransport,
            String,
            DeviceLinkPersistence,
        ),
        String,
    > {
        // Core's gate, not the identity directly: it refuses in duress mode,
        // where a link would hand the identity to the coercer (#469).
        let initiator = self
            .vauchi
            .device_link_initiator()
            .map_err(|e| e.to_string())?;
        let identity = self
            .vauchi
            .identity()
            .ok_or_else(|| "identity not initialized".to_string())?;
        let identity_id = hex::encode(identity.signing_public_key());

        let connect_timeout_ms = self.vauchi.config().relay.connect_timeout_ms;
        let transport = self.vauchi.build_action_relay_transport(
            &self.vauchi.config().relay.server_url,
            connect_timeout_ms.max(10_000),
        );

        let storage_key = self
            .vauchi
            .config()
            .storage_key
            .clone()
            .ok_or_else(|| "no storage key configured".to_string())?;
        let persistence = DeviceLinkPersistence {
            storage_path: self.vauchi.config().storage_path.clone(),
            storage_key,
        };
        Ok((initiator, transport, identity_id, persistence))
    }

    /// Whether an initiator machine is currently held.
    pub fn device_link_initiator_active(&self) -> bool {
        self.device_link_initiator.is_some()
    }

    /// Advances the post-Ack host picture burst one non-blocking broker step.
    pub(crate) fn advance_host_picture_burst(&mut self) {
        let now = self.vauchi.clock().unix_seconds();
        let session = self.vauchi.auth_session();
        let done = match self.host_picture_burst.as_mut() {
            Some(holder) => !matches!(
                holder
                    .burst
                    .advance(holder.transport.as_ref(), now, session),
                crate::orchestrator::device_link_burst::BurstStep::Pending
            ),
            None => return,
        };
        if done {
            self.host_picture_burst = None;
        }
    }
}

// INLINE_TEST_REQUIRED: injects a fake broker into the pub(crate)
// DeviceLinkInitiatorHolder and reads the private device_link_initiator
// field — the injection seam is not reachable from tests/.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::component::Component;
    use vauchi_core::Vauchi;
    use vauchi_core::network::NetworkError;

    /// Broker whose offer always succeeds with a fixed rendezvous code, so the
    /// initiator reaches `AwaitingClaim` (where `join_invitation()` is `Some`).
    struct FakeBroker {
        code: String,
    }
    impl DeviceLinkBroker for FakeBroker {
        fn exchange_offer(&self, _p: &str, _e: Option<u64>) -> Result<String, NetworkError> {
            Ok(self.code.clone())
        }
        fn exchange_claim(&self, _c: &str, _r: &str) -> Result<String, NetworkError> {
            Ok(String::new())
        }
        fn exchange_complete(&self, _c: &str) -> Result<Option<String>, NetworkError> {
            Ok(None)
        }
    }

    // @internal
    // Regression for the device-link-join QR: after a *successful* offer the
    // rendered QR must carry the full `vauchi://device-link?qr=…&code=…` deep
    // link (which iOS/Android can route), NOT the codeless bare `qr_data`
    // fallback. See backlog 2026-07-27-device-link-exchange-rendezvous-hang.
    #[test]
    fn qr_ready_renders_full_vauchi_deep_link_not_bare_qr() {
        let mut app = AppEngine::new(Vauchi::in_memory().expect("in-memory vauchi"));
        app.vauchi.create_identity("Alice").expect("identity");

        // Enter DeviceLinking so the active engine is the DeviceLinkingEngine
        // (its `apply_update` receives the QrReady render).
        app.navigate_to(AppScreen::DeviceLinking);

        // Build the initiator holder manually with a fake broker. (The real
        // `ensure_device_link_session` needs a configured `storage_key` for
        // persistence, which the in-memory test Vauchi lacks — orthogonal to
        // the QR payload under test, so we pass `persistence: None`.)
        let (initiator, identity_id) = {
            let identity = app.vauchi.identity().expect("identity");
            let registry = identity.initial_device_registry();
            let now = app.vauchi.clock().unix_seconds();
            let initiator = identity.create_device_link_initiator(registry, now);
            (initiator, hex::encode(identity.signing_public_key()))
        };
        let machine = DeviceLinkInitiatorMachine::new(
            initiator,
            identity_id,
            QR_WINDOW_SECS,
            None,
            app.vauchi.auth_session(),
        );
        app.device_link_initiator = Some(DeviceLinkInitiatorHolder {
            machine,
            // Fake broker whose offer succeeds → machine reaches AwaitingClaim.
            transport: Box::new(FakeBroker {
                code: "BROKER42".to_string(),
            }),
            _listener: None,
        });

        // First advance posts the offer → QrReady → renders the waiting screen.
        assert!(
            app.advance_device_link_session(),
            "advance renders the QR-ready screen"
        );

        let screen = app.engine.current_screen();
        let qr_data = screen
            .components
            .iter()
            .find_map(|c| match c {
                Component::QrCode { data, .. } => Some(data.clone()),
                _ => None,
            })
            .expect("a QrCode component on the waiting-for-request screen");

        assert!(
            qr_data.starts_with("vauchi://device-link"),
            "QR must carry the full vauchi:// deep link (iOS/Android routable), \
             not the codeless bare qr_data fallback; got prefix: {}",
            &qr_data[..qr_data.len().min(30)]
        );
    }

    // Regression pinned on the physical rig (2026-07-28): with the relay
    // OHTTP data-plane returning 502, the DeviceLinking screen presented a
    // *bare, relay-less* QR (`DeviceLinkQR::to_data_string`) that looks
    // scannable but has no `vauchi://` scheme and no rendezvous `code` — so
    // no peer can ever join it. The screen must instead render the honest
    // "generating link" spinner until the relay produces a real invitation
    // (`QrReady` → WaitingForRequest); a failed offer surfaces link_failed.
    // No QR may appear before a successful relay offer.
    // @internal
    #[test]
    fn device_linking_shows_generating_spinner_not_a_bare_qr_before_relay_offer() {
        let mut app = AppEngine::new(Vauchi::in_memory().expect("in-memory vauchi"));
        app.vauchi.create_identity("Alice").expect("identity");

        // Enter DeviceLinking. No relay offer has landed yet (and the
        // in-memory Vauchi cannot even post one), so nothing scannable exists.
        app.navigate_to(AppScreen::DeviceLinking);

        let screen = app.engine.current_screen();
        let has_qr = screen
            .components
            .iter()
            .any(|c| matches!(c, Component::QrCode { .. }));
        assert!(
            !has_qr,
            "DeviceLinking must show the generating-link spinner (no QR) until the \
             relay produces a real vauchi:// invitation — never a bare, non-routable \
             QR; got screen_id={}",
            screen.screen_id
        );
    }
}
