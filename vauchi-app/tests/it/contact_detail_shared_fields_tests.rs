// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A contact's detail shows the entries the contact shares with Alice, and
//! nothing of one it keeps from her.

use crate::common::presentation_flow::contact_detail_texts;
use vauchi_app::ui::AppEngine;
use vauchi_core::Vauchi;
use vauchi_core_testkit::scenarios::contacts_management::{SHARED_ENTRIES, SharingContact};

// @scenario: contacts_management :: Contact shows only fields I can see
#[test]
fn bobs_detail_shows_what_he_shares_and_nothing_of_his_personal_phone() {
    let mut vauchi = Vauchi::in_memory().unwrap();
    vauchi.create_identity("Alice").unwrap();
    let bob = SharingContact::exchange(&vauchi, "Bob", &SHARED_ENTRIES, &["Personal Phone"]);
    let mut engine = AppEngine::new(vauchi);

    let texts = contact_detail_texts(&mut engine, "Bob");

    bob.assert_not_shown(&texts, "Personal Phone");
    bob.assert_shown_exactly_what_it_sends(&texts);
}
