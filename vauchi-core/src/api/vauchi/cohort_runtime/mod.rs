// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The cohort sync writer: owned preparation, fixed traffic and durable receipts.

mod context;
mod prepare;
mod receipt;
mod state;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use vauchi_protocol::cohort::CohortRegisterRequest;

use super::{ProfileEngine, VauchiSyncOutcome};
use crate::api::VauchiResult;
use prepare::Preparation;
use receipt::{Prepared, registration_accepted};
use state::unavailable;

impl ProfileEngine {
    pub(super) fn sync_cohort(&self) -> VauchiResult<VauchiSyncOutcome> {
        let identity = self.identity.as_ref().ok_or_else(unavailable)?;
        let now = self.clock.unix_seconds();
        let Some(writer) = self.storage.try_notice_writer()? else {
            return Ok(VauchiSyncOutcome::TooSoon {
                retry_after_secs: 1,
            });
        };
        let prepared = self
            .storage
            .notices()
            .prepare_runtime(identity.device_id(), |observed| {
                prepare::draft(self, observed, now)
            })?;
        let value = match prepared {
            Preparation::Deferred(retry_after_secs) => {
                return Ok(VauchiSyncOutcome::TooSoon { retry_after_secs });
            }
            Preparation::Ready(value) => value,
        };
        let mut prepared = Prepared::capture(&self.storage, writer, value)?;
        let transport = self.build_relay_transport(
            &self.config.relay.server_url,
            self.config.relay.connect_timeout_ms,
        );
        let sent = (|| -> VauchiResult<()> {
            let registration = transport.cohort_register(&CohortRegisterRequest {
                cohort: prepared.cohort,
                device: STANDARD.encode(prepared.device),
            })?;
            registration_accepted(&registration)?;
            prepared.send(&transport)
        })();
        let count = prepared.finish(now)?;
        sent?;
        Ok(VauchiSyncOutcome::Ok {
            received: 0,
            fetched: 0,
            rejected: 0,
            unresolved: 0,
            reject_reasons: String::new(),
            sent: count,
            acknowledged: 0,
            errors: Vec::new(),
            version_policy: transport.last_version_policy(),
            aha_moments: Vec::new(),
        })
    }
}
