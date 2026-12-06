// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A full backup exported and restored while Offline mode is on: nothing
//! reaches either relay.

use vauchi_core::{Vauchi, VauchiSyncOutcome};

use crate::mock_relay::MockRelay;
use crate::request_limit::TEST_REQUEST_LIMIT_MS;

pub const BACKUP_PASSWORD: &str = "correct-horse-battery-staple";

pub struct OfflineBackup {
    application: MockRelay,
    outer: MockRelay,
    restored: Option<Box<Vauchi>>,
}

fn point_at(vauchi: &mut Vauchi, application: &MockRelay, outer: &MockRelay) {
    vauchi.config_mut().relay.server_url = application.url();
    vauchi.config_mut().relay.ohttp_relay_url = Some(outer.url());
    vauchi.config_mut().relay.connect_timeout_ms = TEST_REQUEST_LIMIT_MS;
}

impl OfflineBackup {
    /// `source` pointed at relays that record whatever reaches them. Offline
    /// mode is the caller's to switch on.
    pub fn watching_relays(source: &mut Vauchi) -> Self {
        let application = MockRelay::start();
        let outer = MockRelay::start();
        point_at(source, &application, &outer);
        Self {
            application,
            outer,
            restored: None,
        }
    }

    /// `host:port` of the application relay, for tests that must reach it.
    pub fn application_relay_address(&self) -> String {
        self.application
            .url()
            .trim_start_matches("http://")
            .to_string()
    }

    /// The restored install has the source's Offline mode and the same relays.
    pub fn export_and_restore(&mut self, source: &Vauchi) {
        assert!(source.config().offline, "Offline mode is off");
        let backup_hex = source.export_full_backup(BACKUP_PASSWORD).unwrap();
        let mut restored = Vauchi::in_memory().unwrap();
        point_at(&mut restored, &self.application, &self.outer);
        restored.config_mut().offline = source.config().offline;
        restored
            .import_full_backup(&backup_hex, BACKUP_PASSWORD)
            .unwrap();
        self.restored = Some(Box::new(restored));
    }

    pub fn assert_round_trip_without_relay_traffic(
        &mut self,
        source: &Vauchi,
        fields: usize,
        contacts: usize,
    ) {
        let restored = self.restored.as_mut().expect("the backup was restored");
        assert_eq!(
            restored.public_id().unwrap(),
            source.public_id().unwrap(),
            "the restored identity differs"
        );
        let card = |vauchi: &Vauchi| {
            let card = vauchi.own_card().unwrap().unwrap();
            let fields: Vec<(String, String)> = card
                .fields()
                .iter()
                .map(|field| (field.label().to_string(), field.value().to_string()))
                .collect();
            (card.display_name().to_string(), fields)
        };
        let source_card = card(source);
        assert_eq!(
            source_card.1.len(),
            fields,
            "the source card does not hold the expected fields"
        );
        assert_eq!(card(restored), source_card, "the restored card differs");
        let contact_ids = |vauchi: &Vauchi| {
            let mut ids: Vec<String> = vauchi
                .list_contacts()
                .unwrap()
                .iter()
                .map(|contact| contact.id().to_string())
                .collect();
            ids.sort();
            ids
        };
        let source_contacts = contact_ids(source);
        assert_eq!(
            source_contacts.len(),
            contacts,
            "the source does not hold the expected contacts"
        );
        assert_eq!(
            contact_ids(restored),
            source_contacts,
            "the restored contacts differ"
        );
        assert!(
            matches!(restored.sync().unwrap(), VauchiSyncOutcome::NotConnected),
            "the offline install tried to sync"
        );
        assert!(
            self.application.received().is_empty(),
            "a request reached the application relay"
        );
        assert!(
            self.outer.received().is_empty(),
            "a request reached the OHTTP relay"
        );
    }
}
