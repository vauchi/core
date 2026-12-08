// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Removing my identity from this phone says my other devices were told
//! only when the relay accepted the phone's revocation (bar line G5 of
//! vauchi/private#1486; the owner's rule of 2026-12-05: "told" is the
//! relay's acceptance). A record the relay accepted is told when a sibling
//! can read the revocation from it, so the tablet reading what the relay
//! took is the test of "told". Today the phone writes nothing once it
//! revoked itself, and says so; this holds the rule while slice 6 makes it
//! tell.

#![cfg(all(feature = "network-http", feature = "testing"))]

use vauchi_core::Vauchi;
use vauchi_core::api::DeviceRemoval;
use vauchi_core_testkit::scenarios::duress_mode::worker::link_tablet;

use crate::common::own_devices::{device_id, met_then_linked};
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

/// Whether `tablet` holds the device `removed` revoked in its own list.
fn holds_revoked(tablet: &Vauchi, removed: &[u8; 32]) -> bool {
    tablet
        .storage()
        .device()
        .load_device_registry_if_own(tablet.identity().expect("identity"))
        .expect("registry")
        .and_then(|registry| registry.find_device(removed).map(|d| d.revoked))
        == Some(true)
}

// T9: the phone's own sync before the removal is the control that its
// writes reach the relay and are counted.
// @scenario: device_management :: Unlink current device
#[test]
fn removing_this_device_says_told_only_when_the_relay_accepted_its_writes() {
    for relay_accepts in [true, false] {
        let mut alice = met_then_linked(link_tablet);
        let phone = device_id(&alice.phone);
        // Let the newly linked tablet complete its first signed own-device
        // sync so the phone activates it before removing itself (Slice 7
        // refuses removing the last active non-pending device).
        let warmup = alice.relays.mark();
        sync(&mut alice.tablet);
        alice.relays.deliver_since(warmup);
        let mark = alice.relays.mark();
        sync(&mut alice.phone);
        let control = records_written_since(&alice.relays, mark);
        // Served, and the clock a minute on, so the removal's sync is not
        // refused as too soon after this one.
        alice.relays.deliver_since(mark);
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
        let written = records_written_since(&alice.relays, mark);
        if relay_accepts && written > 0 {
            alice.relays.deliver_since(mark);
            sync(&mut alice.tablet);
        }
        let tablet_read_it = holds_revoked(&alice.tablet, &phone);

        assert_eq!(
            (control > 0, removal == DeviceRemoval::OtherDevicesTold),
            (true, tablet_read_it),
            "relay accepts writes: {relay_accepts}, records written: {written}, removal: {removal:?}"
        );
    }
}
