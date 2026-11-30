// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! An emergency wipe concerns this device only and sends nothing
//! (vauchi/private#910, ADR-033 amendment 2026-10-29). The identity's other
//! devices keep working, so its contacts must not be told it is gone and
//! the relay must not purge it; a message at the moment of a coerced wipe
//! would also tell whoever watches the network that it happened.

use vauchi_core_testkit::scenarios::emergency_wipe::emergency_wipe_traffic;

// @scenario: privacy_compliance :: Panic shred destroys this device's data and tells no one
// @scenario: emergency_shred :: Panic shred destroys this device's data and sends nothing
#[test]
fn an_emergency_wipe_with_contacts_sends_nothing_to_either_hop() {
    let traffic = emergency_wipe_traffic(&["Bob"]);

    traffic.assert_nothing_sent();
}
