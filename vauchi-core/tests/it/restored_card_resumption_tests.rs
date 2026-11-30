// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Full restore must resume both directions through the new device's queues.

use vauchi_core_testkit::scenarios::restored_install::RestoredInstall;

fn run_restore(alice_initiates: bool) -> RestoredInstall {
    let mut install = RestoredInstall::exchanged(alice_initiates);
    install.share_old_values_and_keep_one_hidden();
    install.export_password_full_backup();
    install.remove_and_restore_alice();
    install.both_update_their_cards_without_a_new_exchange();
    install
}

// @scenario: backup_format_versioning :: Restored contacts continue exchanging updates
#[test]
fn restored_install_resumes_both_card_directions_through_its_own_queues() {
    let install = run_restore(true);

    install.assert_both_received_the_updated_shared_values();
    install.assert_hidden_fields_stayed_absent();
}

// @scenario: backup_format_versioning :: Restored contacts continue exchanging updates
#[test]
fn restored_responder_resumes_both_card_directions_through_its_own_queues() {
    let install = run_restore(false);

    install.assert_both_received_the_updated_shared_values();
    install.assert_hidden_fields_stayed_absent();
}
