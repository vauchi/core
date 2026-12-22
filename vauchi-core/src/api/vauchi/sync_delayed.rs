// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A sync that waits for its own delayed answers (vauchi/private#628,
//! KU-F7). Pending answers live in memory only (design D-F4), so a process
//! that runs one sync and exits, like the CLI, would never collect what it
//! posted; it waits in the call instead.

use std::time::Duration;

use super::{ProfileEngine, VauchiSyncOutcome};
use crate::api::error::VauchiResult;
use crate::network::DelayWindowAdvert;

/// Shortest pause between collects, so a zero interval cannot spin.
const MIN_POLL: Duration = Duration::from_millis(100);

/// Which path a sync's fetches take through the outer relay (#628).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FetchPath {
    /// Through the delayed path, collected after up to `window`.
    Delayed { window: Duration },
    /// Synchronous: the outer relay has not offered delayed fetches.
    Synchronous,
    /// Synchronous since the outer relay stopped offering delayed fetches
    /// at `since_unix` (owner decision 2026-10-23: a fallback is visible).
    SynchronousSinceWithdrawn { since_unix: u64 },
}

impl ProfileEngine {
    /// Syncs, then, when fetches go through the delayed path, keeps syncing
    /// every `poll` until the outer relay's delay window has passed and a fetch answer has been collected, outstanding cohort requests have drained, or `max_wait` of pauses
    /// has passed. A lost answer is posted again and waited for. Counts are
    /// summed over the cycles. Without delayed mode this is [`Self::sync`].
    ///
    /// Stopping at the first answer would end the last connection within one
    /// poll of the forward the gateway sees, which links the client's IP to
    /// its token (#628 step 2); after the window, the stop says nothing more
    /// than the post did.
    pub fn sync_collecting_delayed(
        &mut self,
        poll: Duration,
        max_wait: Duration,
    ) -> VauchiResult<VauchiSyncOutcome> {
        let answered_before = self.answered_delayed_fetches();
        let mut outcome = self.sync()?;
        let Some(window) = self.delayed_window() else {
            return Ok(outcome);
        };
        if !matches!(
            outcome,
            VauchiSyncOutcome::Ok { .. } | VauchiSyncOutcome::TooSoon { .. }
        ) || (matches!(outcome, VauchiSyncOutcome::TooSoon { .. })
            && !self.has_pending_delayed_fetches())
        {
            return Ok(outcome);
        }
        let poll = poll.max(MIN_POLL);
        let mut waited = Duration::ZERO;
        while (waited < window
            || self.answered_delayed_fetches() == answered_before
            || (matches!(outcome, VauchiSyncOutcome::TooSoon { .. })
                && self.has_pending_delayed_fetches()))
            && waited < max_wait
        {
            self.sleeper.sleep(poll);
            waited += poll;
            let next = self.sync_inner()?;
            self.update_timing_after_sync();
            outcome = summed(outcome, next);
        }
        Ok(outcome)
    }

    /// The window of the delayed path when fetches take it: the one the
    /// outer relay advertised (D-F6 amendment 2026-10-16), else the
    /// configured one when `RelayConfig::ohttp_delayed` forces the path on.
    pub(super) fn delayed_window(&self) -> Option<Duration> {
        let advertised = self
            .storage
            .ohttp_cache()
            .load_delay_window(&self.config.relay.ohttp_endpoint())
            .ok()
            .flatten();
        advertised.or_else(|| {
            self.config
                .relay
                .ohttp_delayed
                .then_some(self.config.relay.ohttp_delay_window)
        })
    }

    /// The path the next sync's fetches take.
    pub fn fetch_path(&self) -> FetchPath {
        if let Some(window) = self.delayed_window() {
            return FetchPath::Delayed { window };
        }
        self.storage
            .ohttp_cache()
            .load_delay_withdrawal(&self.config.relay.ohttp_endpoint())
            .ok()
            .flatten()
            .map_or(FetchPath::Synchronous, |since_unix| {
                FetchPath::SynchronousSinceWithdrawn { since_unix }
            })
    }

    /// Keeps or forgets the outer relay's window as its last answer said.
    pub(super) fn keep_delay_window_advert(&self, advert: Option<DelayWindowAdvert>) {
        let relay = self.config.relay.ohttp_endpoint();
        let cache = self.storage.ohttp_cache();
        // Best-effort: a failed write only defers the switch to a later sync.
        #[allow(clippy::let_underscore_must_use)]
        let _ = match advert {
            Some(DelayWindowAdvert::Advertised(window)) => cache
                .save_delay_window(&relay, window)
                .and_then(|()| cache.clear_delay_withdrawal(&relay)),
            Some(DelayWindowAdvert::Withdrawn) => {
                // Only a window this client used makes a withdrawal: a relay
                // that never offered one is the plain synchronous case.
                let had_window = matches!(cache.load_delay_window(&relay), Ok(Some(_)));
                cache.clear_delay_window(&relay).and_then(|()| {
                    if had_window {
                        cache.record_delay_withdrawal(&relay)
                    } else {
                        Ok(())
                    }
                })
            }
            None => Ok(()),
        };
    }

    pub(super) fn answered_delayed_fetches(&self) -> u64 {
        self.delayed_ohttp()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .answered_fetches()
    }

    fn has_pending_delayed_fetches(&self) -> bool {
        self.delayed_ohttp()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .has_pending()
    }
}

fn summed(first: VauchiSyncOutcome, next: VauchiSyncOutcome) -> VauchiSyncOutcome {
    match (first, next) {
        (
            VauchiSyncOutcome::Ok {
                received,
                fetched,
                rejected,
                unresolved,
                reject_reasons,
                sent,
                acknowledged,
                mut errors,
                version_policy,
                mut aha_moments,
            },
            VauchiSyncOutcome::Ok {
                received: next_received,
                fetched: next_fetched,
                rejected: next_rejected,
                unresolved: next_unresolved,
                reject_reasons: next_reasons,
                sent: next_sent,
                acknowledged: next_acknowledged,
                errors: next_errors,
                version_policy: next_policy,
                aha_moments: next_aha,
            },
        ) => {
            errors.extend(next_errors);
            aha_moments.extend(next_aha);
            VauchiSyncOutcome::Ok {
                received: received + next_received,
                fetched: fetched + next_fetched,
                rejected: rejected + next_rejected,
                unresolved: unresolved + next_unresolved,
                reject_reasons: [reject_reasons, next_reasons]
                    .into_iter()
                    .filter(|reasons| !reasons.is_empty())
                    .collect::<Vec<_>>()
                    .join(","),
                sent: sent + next_sent,
                acknowledged: acknowledged + next_acknowledged,
                errors,
                version_policy: next_policy.or(version_policy),
                aha_moments,
            }
        }
        (first @ VauchiSyncOutcome::Ok { .. }, VauchiSyncOutcome::TooSoon { .. }) => first,
        (_, next) => next,
    }
}

// INLINE_TEST_REQUIRED: the delayed-sync outcome merge is private to this module.
#[cfg(test)]
mod tests {
    use super::{VauchiSyncOutcome, summed};

    fn completed_sync() -> VauchiSyncOutcome {
        VauchiSyncOutcome::Ok {
            received: 3,
            fetched: 4,
            rejected: 0,
            unresolved: 0,
            reject_reasons: String::new(),
            sent: 2,
            acknowledged: 1,
            errors: vec!["prior".to_string()],
            version_policy: None,
            aha_moments: Vec::new(),
        }
    }

    // @internal
    #[test]
    fn a_later_no_op_collect_preserves_the_successful_sync() {
        let outcome = summed(
            completed_sync(),
            VauchiSyncOutcome::TooSoon {
                retry_after_secs: 2,
            },
        );
        let VauchiSyncOutcome::Ok {
            received,
            sent,
            acknowledged,
            errors,
            ..
        } = outcome
        else {
            panic!("a no-op collect replaced the successful sync: {outcome:?}");
        };
        assert_eq!(
            (received, sent, acknowledged, errors),
            (3, 2, 1, vec!["prior".to_string()])
        );
    }
}
