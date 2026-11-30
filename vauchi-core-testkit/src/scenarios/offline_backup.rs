// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A full backup exported and restored while Offline mode is on: nothing
//! reaches either relay.

use vauchi_core::{Vauchi, VauchiSyncOutcome};

use crate::mock_relay::MockRelay;

pub const BACKUP_PASSWORD: &str = "correct-horse-battery-staple";

pub struct OfflineBackup {
    application: MockRelay,
    outer: MockRelay,
    restored: Option<Box<Vauchi>>,
}

fn go_offline_towards(vauchi: &mut Vauchi, application: &MockRelay, outer: &MockRelay) {
    vauchi.config_mut().relay.server_url = application.url();
    vauchi.config_mut().relay.ohttp_relay_url = Some(outer.url());
    vauchi.config_mut().offline = true;
}

impl OfflineBackup {
    /// Offline mode on `source`, with relays that record whatever reaches them.
    pub fn enable(source: &mut Vauchi) -> Self {
        let application = MockRelay::start();
        let outer = MockRelay::start();
        go_offline_towards(source, &application, &outer);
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

    pub fn export_and_restore(&mut self, source: &Vauchi) {
        let backup_hex = source.export_full_backup(BACKUP_PASSWORD).unwrap();
        let mut restored = Vauchi::in_memory().unwrap();
        go_offline_towards(&mut restored, &self.application, &self.outer);
        restored
            .import_full_backup(&backup_hex, BACKUP_PASSWORD)
            .unwrap();
        self.restored = Some(Box::new(restored));
    }

    pub fn assert_round_trip_without_relay_traffic(&mut self, source: &Vauchi) {
        let restored = self.restored.as_mut().expect("the backup was restored");
        assert_eq!(restored.public_id().unwrap(), source.public_id().unwrap());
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
        assert!(
            !source_card.1.is_empty(),
            "a card with no fields proves nothing"
        );
        assert_eq!(card(restored), source_card);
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
        assert!(!source_contacts.is_empty(), "no contacts proves nothing");
        assert_eq!(contact_ids(restored), source_contacts);
        assert!(matches!(
            restored.sync().unwrap(),
            VauchiSyncOutcome::NotConnected
        ));
        assert!(self.application.received().is_empty());
        assert!(self.outer.received().is_empty());
    }
}
