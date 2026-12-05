// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Removing my identity from this phone says my other devices were told
//! only when the relay accepted what the phone wrote (bar line G5 of
//! vauchi/private#1486; the owner's rule of 2026-12-05: "told" is the
//! relay's acceptance). Today the phone writes nothing once it revoked
//! itself, and says so; this holds the rule while slice 6 makes it tell.

#![cfg(all(feature = "network-http", feature = "testing"))]

use vauchi_core::api::DeviceRemoval;
use vauchi_core_testkit::scenarios::duress_mode::worker::link_tablet;

use crate::common::own_devices::met_then_linked;
use crate::common::relay_installs::{Relays, sync};

/// How many cohort records the phone wrote after the first `mark` inner
/// requests the gateway took.
fn records_written_since(relays: &Relays, mark: usize) -> usize {
    relays.outer.ohttp_inner_requests()[mark..]
        .iter()
        .filter(|bytes| {
            serde_json::from_slice::<serde_json::Value>(bytes)
                .is_ok_and(|request| request["action"] == "cohort_write")
        })
        .count()
}

// T9: the phone's own sync before the removal is the control that its
// writes reach the relay and are counted.
// @scenario: device_management :: Unlink current device
#[test]
fn removing_this_device_says_told_only_when_the_relay_accepted_its_writes() {
    for relay_accepts in [true, false] {
        let mut alice = met_then_linked(link_tablet);
        let mark = alice.relays.mark();
        sync(&mut alice.phone);
        let control = records_written_since(&alice.relays, mark);
        if !relay_accepts {
            alice.relays.outer.answer_ohttp_action(
                "cohort_write",
                serde_json::json!({"status": "error", "error": "refused"}),
            );
        }

        let mark = alice.relays.mark();
        let removal = alice
            .phone
            .remove_identity_from_this_device(false)
            .expect("removal");
        let accepted = relay_accepts && records_written_since(&alice.relays, mark) > 0;

        assert_eq!(
            (control > 0, removal == DeviceRemoval::OtherDevicesTold),
            (true, accepted),
            "relay accepts writes: {relay_accepts}, removal: {removal:?}"
        );
    }
}
