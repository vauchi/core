// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Two exchange sessions meeting over QR: each shows its code and scans
//! the other's (vauchi/private#971).

use vauchi_core::exchange::{ExchangeEvent, ExchangeSession};

/// Both sessions show their QR, scan the other's and learn they were
/// scanned. Key agreement is left to the caller: a test may report a
/// proximity result first.
pub fn scan_each_other(alice: &mut ExchangeSession, bob: &mut ExchangeSession) {
    alice.apply(ExchangeEvent::StartQR).unwrap();
    bob.apply(ExchangeEvent::StartQR).unwrap();
    let alice_qr = alice.qr().unwrap().clone();
    let bob_qr = bob.qr().unwrap().clone();
    alice.apply(ExchangeEvent::ProcessQR(bob_qr)).unwrap();
    bob.apply(ExchangeEvent::ProcessQR(alice_qr)).unwrap();
    alice.apply(ExchangeEvent::TheyScannedOurQR).unwrap();
    bob.apply(ExchangeEvent::TheyScannedOurQR).unwrap();
}
