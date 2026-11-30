// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The audit log a `Vauchi` keeps locally, and the sanitised copy of it that
//! leaves with a personal-data export.

use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use vauchi_core::api::Vauchi;
use vauchi_core::clock::{Clock, FakeClock};
use vauchi_core::crypto::SymmetricKey;
use vauchi_core::{Contact, ContactCard};

pub const START: u64 = 1_700_000_000;
pub const NAME: &str = "Alice Example";
pub const CONTACT: &str = "Bob Builder";
const DATA_EXPORT: &str = "gdpr_data_export";

pub struct SecurityLog {
    vauchi: Vauchi,
    clock: Arc<FakeClock>,
    export: Option<Vec<serde_json::Value>>,
}

fn contains(haystack: &str, needle: &str) -> bool {
    haystack.contains(needle)
}

impl SecurityLog {
    pub fn on_a_device_with_a_contact() -> Self {
        let clock = Arc::new(FakeClock::new(UNIX_EPOCH + Duration::from_secs(START)));
        let mut vauchi = Vauchi::in_memory_with_clock(clock.clone()).unwrap();
        vauchi.create_identity(NAME).unwrap();
        let friend = vauchi_core::Identity::create(CONTACT, 0);
        vauchi
            .add_contact(Contact::from_exchange(
                *friend.signing_public_key(),
                ContactCard::new(CONTACT),
                SymmetricKey::generate(),
                0,
            ))
            .unwrap();
        Self {
            vauchi,
            clock,
            export: None,
        }
    }

    /// Breaks one property for the tests that show an assertion refusing
    /// it: time passes after the event, so the entry's time is not now.
    pub fn time_passes_after_the_event(&self) {
        self.clock.advance(Duration::from_secs(3600));
    }

    pub fn master_seed_hex(&self) -> String {
        hex::encode(self.vauchi.identity().unwrap().master_seed())
    }

    pub fn signing_key_hex(&self) -> String {
        hex::encode(self.vauchi.identity().unwrap().signing_public_key())
    }

    fn logged(&self) -> Vec<(String, Option<String>, u64)> {
        self.vauchi.storage().consent().list_audit_log().unwrap()
    }

    /// The device writes down what it did that touches personal data: it
    /// exports it, and that is the one security-relevant act Core logs by
    /// itself.
    pub fn a_security_relevant_event_occurs(&mut self) {
        self.clock.advance(Duration::from_secs(60));
        self.vauchi.export_personal_data().unwrap();
    }

    /// Something went wrong that the log recorded, with details a careless
    /// log would keep.
    pub fn a_security_issue_was_recorded(&self) {
        let details = serde_json::json!({
            "peer": "a1b2c3",
            "private_key": hex::encode([0x5a; 32]),
            "seed": hex::encode([0x6b; 32]),
        })
        .to_string();
        self.plant("signature_verification_failed", Some(&details));
    }

    /// Writes an entry the way Core's own code would.
    pub fn plant(&self, event: &str, details: Option<&str>) {
        self.vauchi
            .storage()
            .consent()
            .log_audit_event(event, details)
            .unwrap();
    }

    /// The log leaves with a personal-data export, which is the one place
    /// Core writes it out.
    pub fn export_the_security_log(&mut self) {
        self.export = Some(self.vauchi.export_personal_data().unwrap().audit_log);
    }

    fn exported(&self) -> &[serde_json::Value] {
        self.export
            .as_deref()
            .expect("the security log was not exported")
    }

    pub fn assert_event_logged_locally(&self) {
        assert!(
            self.logged()
                .iter()
                .any(|(event, _, _)| event == DATA_EXPORT),
            "the event is not in the local log"
        );
    }

    pub fn assert_log_names_the_time_and_the_kind_of_event(&self) {
        let entries = self.logged();
        let entry = entries
            .iter()
            .find(|(event, _, _)| event == DATA_EXPORT)
            .expect("the event is not in the local log");
        assert_eq!(
            entry.2,
            self.clock.unix_seconds(),
            "the entry's time is not when the event happened"
        );
    }

    pub fn assert_log_holds_no_sensitive_data(&self) {
        let identity = self.vauchi.identity().unwrap();
        let secrets = [
            hex::encode(identity.master_seed()),
            hex::encode(identity.signing_public_key()),
            NAME.to_string(),
            CONTACT.to_string(),
        ];
        for (event, details, _) in self.logged() {
            let line = format!("{event} {}", details.unwrap_or_default());
            for secret in &secrets {
                assert!(
                    !contains(&line, secret),
                    "the log entry {event} holds {secret}"
                );
            }
        }
    }

    pub fn assert_log_available_for_security_review(&self) {
        let exported = self.vauchi.export_personal_data().unwrap().audit_log;
        let events: Vec<&str> = exported
            .iter()
            .filter_map(|entry| entry["event_type"].as_str())
            .collect();
        assert!(
            events.contains(&DATA_EXPORT),
            "the exported log lacks the event: {events:?}"
        );
    }

    // ── Exporting the log ────────────────────────────────────────────────

    pub fn assert_sanitised_log_generated(&self) {
        let exported = self.exported();
        assert!(
            exported
                .iter()
                .any(|entry| entry["event_type"] == "signature_verification_failed"),
            "the exported log lacks the recorded security issue"
        );
    }

    pub fn assert_no_private_keys_in_the_export(&self) {
        let exported = serde_json::to_string(self.exported()).unwrap();
        for (what, key) in [("private key", [0x5a; 32]), ("seed", [0x6b; 32])] {
            assert!(
                !contains(&exported, &hex::encode(key)),
                "the exported log holds a {what}"
            );
        }
        let identity = self.vauchi.identity().unwrap();
        assert!(
            !contains(&exported, &hex::encode(identity.master_seed())),
            "the exported log holds the identity's master seed"
        );
    }

    pub fn assert_no_contact_details_in_the_export(&self) {
        let exported = serde_json::to_string(self.exported()).unwrap();
        assert!(
            !contains(&exported, CONTACT),
            "the exported log names a contact"
        );
    }
}
