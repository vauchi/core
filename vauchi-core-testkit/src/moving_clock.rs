// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A test clock the device corrects during a call: the next read answers
//! the time as it was, and every later read the corrected one, as when a
//! network time update lands between two reads of one unlock.

use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use vauchi_core::clock::{Clock, FakeClock};

/// Which way a correction moves the clock.
#[derive(Clone, Copy, Debug)]
pub enum Correction {
    Back(Duration),
    Forward(Duration),
}

/// A [`FakeClock`] that can be told to move right after its next read.
pub struct MovingClock {
    time: FakeClock,
    after_next_read: Mutex<Option<Correction>>,
}

impl MovingClock {
    pub fn at_unix_seconds(seconds: u64) -> Arc<Self> {
        Arc::new(Self {
            time: FakeClock::new(SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)),
            after_next_read: Mutex::new(None),
        })
    }

    pub fn advance(&self, by: Duration) {
        self.time.advance(by);
    }

    /// The read after this call answers the time as it is; the clock then
    /// moves by `correction` for every read after it.
    pub fn correct_after_the_next_read(&self, correction: Correction) {
        *self.after_next_read.lock().expect("clock lock") = Some(correction);
    }
}

impl Clock for MovingClock {
    fn now(&self) -> SystemTime {
        let now = self.time.now();
        match self.after_next_read.lock().expect("clock lock").take() {
            Some(Correction::Forward(by)) => self.time.advance(by),
            Some(Correction::Back(by)) => self.time.set(now - by),
            None => {}
        }
        now
    }
}
