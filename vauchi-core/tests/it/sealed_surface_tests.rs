// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Every public method reached through a `Vauchi`, one row each, before the
//! unlock of a sealed profile (vauchi/private#1503). The rows are checked
//! against the methods found in `vauchi-core/src`, so a method added
//! without a row fails here. Each method without arguments is called on
//! the sealed profile and must answer nothing of it; one with arguments is
//! answered by the stand-in, whose every handle reaches nothing of the
//! profile (`sealed_profile_tests`); the rest reach the sealed engine and
//! have their own tests there.

#![cfg(all(feature = "network-http", feature = "testing"))]

use std::collections::BTreeSet;
use std::path::Path;

use vauchi_core::api::{ProfileEngine, Vauchi};

use crate::sealed_profile_tests::{
    ALICE, APP_PASSWORD, BOB, DURESS_PIN, Reopened, reopened, reopened_after,
};

/// How a method reached through a sealed `Vauchi` answers.
enum Row {
    /// Called on the sealed profile; its answer, as text.
    Read(fn(&mut Vauchi) -> String),
    /// Takes arguments: runs on the stand-in, never on the profile.
    StandIn,
    /// Reaches the sealed engine: an unlock, a sync, the wipe, the seal, or
    /// a constructor option applied to both engines.
    Sealed,
    /// An associated function, with no engine to reach.
    NoProfile,
    /// A test build's oracle of the sealed engine (`testing` only).
    TestOracle,
    /// A device seam every engine shares (clock, RNG, sleeper, monotonic
    /// clock, event dispatcher), which holds nothing of a profile.
    Seam,
}

use Row::{NoProfile, Read, Sealed, Seam, StandIn, TestOracle};

/// What the raw storage handle reaches: a database file, the contacts, the
/// own card and a stored identity.
fn stored(vauchi: &mut Vauchi) -> String {
    let storage = ProfileEngine::storage(vauchi);
    format!(
        "{:?}",
        (
            storage.db_path(),
            storage
                .contacts()
                .list_contacts()
                .map(|contacts| contacts.len()),
            storage.contacts().load_own_card(),
            storage
                .identity()
                .load_identity()
                .map(|stored| stored.is_some()),
        )
    )
}

/// A row named `Engine::method`; `read` calls the method and shows its
/// answer.
macro_rules! row {
    ($engine:ident::$method:ident, read) => {
        row!(
            $engine::$method,
            Read(|v| format!("{:?}", $engine::$method(v)))
        )
    };
    ($engine:ident::$method:ident, $row:expr) => {
        (
            concat!(stringify!($engine), "::", stringify!($method)),
            $row,
        )
    };
}

fn surface() -> Vec<(&'static str, Row)> {
    vec![
        row!(ProfileEngine::accept_encrypted_relay_exchange, StandIn),
        row!(ProfileEngine::accept_link_exchange_payload, StandIn),
        row!(ProfileEngine::accept_link_exchange_payload_for, StandIn),
        row!(ProfileEngine::accept_link_exchange_with_code, StandIn),
        row!(ProfileEngine::accept_relay_exchange, StandIn),
        row!(ProfileEngine::activity_log_poll, StandIn),
        row!(ProfileEngine::add_contact, StandIn),
        row!(ProfileEngine::add_contact_shared_avatar, StandIn),
        row!(ProfileEngine::add_contact_shared_name, StandIn),
        row!(ProfileEngine::add_contact_to_group, StandIn),
        row!(ProfileEngine::add_contact_to_group_and_repropagate, StandIn),
        row!(ProfileEngine::add_decoy_contact, StandIn),
        row!(ProfileEngine::add_event_handler, StandIn),
        row!(ProfileEngine::add_imported_contact_field, StandIn),
        row!(ProfileEngine::add_own_field, StandIn),
        row!(ProfileEngine::add_personal_note, StandIn),
        row!(ProfileEngine::add_recovery_voucher, StandIn),
        row!(ProfileEngine::add_recovery_voucher_b64, StandIn),
        row!(ProfileEngine::add_tag_to_contact, StandIn),
        row!(ProfileEngine::advance_demo_contact, read),
        row!(ProfileEngine::advance_link_exchange, StandIn),
        row!(ProfileEngine::advance_onboarding, read),
        row!(ProfileEngine::aha_moments_seen_count, read),
        row!(ProfileEngine::apply_pending_wipe, read),
        row!(ProfileEngine::apply_picture_delivery, StandIn),
        row!(ProfileEngine::apply_sync_items, StandIn),
        row!(ProfileEngine::archive_contact, StandIn),
        row!(ProfileEngine::auth_mode, read),
        row!(
            ProfileEngine::auth_session,
            Read(|v| format!("{:?}", ProfileEngine::auth_session(v).mode()))
        ),
        row!(ProfileEngine::authenticate, StandIn),
        row!(ProfileEngine::auto_remove_demo_contact, read),
        row!(ProfileEngine::background_sync_tick, StandIn),
        row!(ProfileEngine::begin_recovery, StandIn),
        row!(ProfileEngine::begin_tag_promotion, StandIn),
        row!(ProfileEngine::biometric_unlock_check, read),
        row!(ProfileEngine::ble_card_payload, StandIn),
        row!(ProfileEngine::block_contact, StandIn),
        row!(ProfileEngine::block_contact_and_report, StandIn),
        row!(ProfileEngine::broadcast_identity_revocations, StandIn),
        row!(ProfileEngine::build_action_relay_transport, StandIn),
        row!(ProfileEngine::build_relay_transport, StandIn),
        row!(ProfileEngine::cancel_identity_deletion, read),
        row!(ProfileEngine::change_app_password, StandIn),
        row!(ProfileEngine::check_consent, StandIn),
        row!(ProfileEngine::claim_relay_exchange, StandIn),
        row!(ProfileEngine::cleanup_stale_soft_deletes, read),
        row!(ProfileEngine::clear_contact_custom_avatar, StandIn),
        row!(ProfileEngine::clear_contact_nickname, StandIn),
        row!(ProfileEngine::clear_decoy_contacts, read),
        row!(ProfileEngine::clear_event_handlers, read),
        row!(ProfileEngine::clear_exchange_location, StandIn),
        row!(ProfileEngine::clear_recovery_passphrase, read),
        row!(ProfileEngine::clock, Seam),
        #[cfg(feature = "notice-core")]
        row!(
            ProfileEngine::cohort_exchange_bootstrap,
            Read(|v| format!(
                "{:?}",
                ProfileEngine::cohort_exchange_bootstrap(v)
                    .map(|(registry, device)| (registry, device.public_key()))
            ))
        ),
        row!(ProfileEngine::cohort_exchange_session, StandIn),
        row!(ProfileEngine::complete_link_exchange, StandIn),
        row!(ProfileEngine::complete_relay_exchange, StandIn),
        row!(ProfileEngine::config, read),
        row!(ProfileEngine::config_mut, read),
        row!(ProfileEngine::configure_emergency_broadcast, StandIn),
        row!(ProfileEngine::confirm_contact_reciprocity, StandIn),
        row!(ProfileEngine::confirm_session_password, StandIn),
        row!(ProfileEngine::confirm_tag_promotion, StandIn),
        row!(ProfileEngine::confirm_user_presence_secret, StandIn),
        row!(ProfileEngine::confirms_exports_with_biometrics, read),
        row!(ProfileEngine::connect, read),
        row!(ProfileEngine::contact_count, read),
        row!(ProfileEngine::continue_without_own_picture, StandIn),
        row!(ProfileEngine::create_encrypted_exchange_response, StandIn),
        row!(ProfileEngine::create_group, StandIn),
        row!(ProfileEngine::create_identity, StandIn),
        row!(ProfileEngine::create_identity_with_onboarding, StandIn),
        row!(ProfileEngine::create_named_place, StandIn),
        row!(ProfileEngine::create_ratchet_as_initiator, StandIn),
        row!(ProfileEngine::create_ratchet_as_responder, StandIn),
        row!(ProfileEngine::create_recovery_claim, StandIn),
        row!(ProfileEngine::create_recovery_claim_hex_b64, StandIn),
        row!(ProfileEngine::create_suggested_groups, StandIn),
        row!(ProfileEngine::create_tag, StandIn),
        row!(ProfileEngine::create_voucher_from_claim_b64, StandIn),
        row!(ProfileEngine::current_onboarding_step, read),
        row!(ProfileEngine::debug_contact_sync_state, StandIn),
        row!(ProfileEngine::decommission_current_device, read),
        row!(ProfileEngine::delete_contact_field_note, StandIn),
        row!(ProfileEngine::delete_emergency_config, read),
        row!(ProfileEngine::delete_group, StandIn),
        row!(ProfileEngine::delete_group_and_repropagate, StandIn),
        row!(ProfileEngine::delete_personal_notes, StandIn),
        row!(ProfileEngine::delete_place, StandIn),
        row!(ProfileEngine::delete_tag, StandIn),
        row!(ProfileEngine::demo_contact_card, read),
        row!(ProfileEngine::demo_contact_state, read),
        row!(
            ProfileEngine::device_link_initiator,
            Read(|v| format!("{:?}", ProfileEngine::device_link_initiator(v).map(|_| ())))
        ),
        row!(ProfileEngine::disable_duress, read),
        row!(ProfileEngine::disconnect, read),
        row!(ProfileEngine::dismiss_demo_contact, read),
        row!(ProfileEngine::dismiss_duplicate, StandIn),
        row!(ProfileEngine::dispatch_event, StandIn),
        row!(ProfileEngine::draw_background_sync_gap, StandIn),
        row!(ProfileEngine::duress_unlock, read),
        row!(
            ProfileEngine::emergency_broadcast_cooldown_remaining_secs,
            Read(|v| {
                format!(
                    "{:?}",
                    ProfileEngine::emergency_broadcast_cooldown_remaining_secs(v)
                )
            })
        ),
        row!(ProfileEngine::enroll_user_presence_secret, StandIn),
        row!(ProfileEngine::escrow_exchange, StandIn),
        row!(ProfileEngine::events, Seam),
        row!(ProfileEngine::exchange_location, StandIn),
        row!(ProfileEngine::expire_pending_reciprocity, read),
        row!(ProfileEngine::export_backup, StandIn),
        row!(ProfileEngine::export_consent_log, read),
        row!(ProfileEngine::export_full_backup, StandIn),
        row!(ProfileEngine::export_full_backup_with_decoy, StandIn),
        row!(ProfileEngine::export_guardian_backup_for_groups, StandIn),
        row!(ProfileEngine::export_guardian_backup_with_shards, StandIn),
        row!(ProfileEngine::export_personal_data, read),
        row!(ProfileEngine::export_personal_data_encrypted, StandIn),
        row!(ProfileEngine::fail_own_sync_items_for_testing, StandIn),
        row!(ProfileEngine::feed_link_exchange_event, StandIn),
        row!(ProfileEngine::fetch_path, read),
        row!(ProfileEngine::find_contact_fuzzy, StandIn),
        row!(ProfileEngine::find_device_by_prefix, StandIn),
        row!(ProfileEngine::find_duplicates, read),
        row!(ProfileEngine::find_group_fuzzy, StandIn),
        row!(ProfileEngine::find_place_by_name, StandIn),
        row!(ProfileEngine::find_tag_by_name, StandIn),
        row!(ProfileEngine::forget_user_presence_secret, read),
        row!(ProfileEngine::generate_device_link, read),
        row!(ProfileEngine::generate_exchange_qr, read),
        row!(ProfileEngine::get_consent_status, StandIn),
        row!(ProfileEngine::get_contact, StandIn),
        row!(ProfileEngine::get_contact_custom_avatar, StandIn),
        row!(ProfileEngine::get_contact_display_options, StandIn),
        row!(ProfileEngine::get_contact_limit, read),
        row!(ProfileEngine::get_contact_nickname, StandIn),
        row!(ProfileEngine::get_contact_visibility_overrides, StandIn),
        row!(ProfileEngine::get_delivery_status_for_contact, StandIn),
        row!(ProfileEngine::get_duplicate_score, StandIn),
        row!(ProfileEngine::get_effective_field_visibility, StandIn),
        row!(ProfileEngine::get_emergency_wipe_status, read),
        row!(ProfileEngine::get_failed_deliveries, read),
        row!(ProfileEngine::get_group, StandIn),
        row!(ProfileEngine::get_group_members, StandIn),
        row!(ProfileEngine::get_groups_for_contact, StandIn),
        row!(ProfileEngine::get_onboarding_progress, read),
        row!(ProfileEngine::get_ratchet_state, StandIn),
        row!(ProfileEngine::get_recovery_progress, read),
        row!(ProfileEngine::get_recovery_readiness, read),
        row!(ProfileEngine::get_setup_progress, read),
        row!(ProfileEngine::grant_consent, StandIn),
        row!(ProfileEngine::guardian_backup_needs_passphrase, NoProfile),
        row!(ProfileEngine::guardian_groups, read),
        row!(ProfileEngine::guardians_handed_back, read),
        row!(ProfileEngine::hand_back_in_person, StandIn),
        row!(ProfileEngine::hand_back_owed, read),
        row!(ProfileEngine::hand_back_restore_status, read),
        row!(ProfileEngine::hard_delete_imported_contact, StandIn),
        row!(ProfileEngine::has_identity, read),
        row!(ProfileEngine::has_someone_to_sync_with, read),
        row!(ProfileEngine::has_ohttp_key, read),
        row!(ProfileEngine::has_pending_self_removal, read),
        row!(ProfileEngine::has_recovery_passphrase, read),
        row!(ProfileEngine::has_seen_aha_moment, StandIn),
        row!(ProfileEngine::has_user_presence_secret, read),
        row!(ProfileEngine::heirloom_book, read),
        row!(ProfileEngine::hide_contact, StandIn),
        row!(ProfileEngine::holds_exchanged_contact, StandIn),
        row!(ProfileEngine::honor_resync_request, StandIn),
        row!(
            ProfileEngine::identity,
            Read(|v| {
                format!(
                    "{:?}",
                    ProfileEngine::identity(v).map(|identity| identity.display_name().to_owned())
                )
            })
        ),
        row!(ProfileEngine::ignore_contact, StandIn),
        row!(ProfileEngine::import_backup, StandIn),
        row!(ProfileEngine::import_contacts_from_vcf, StandIn),
        row!(ProfileEngine::import_full_backup, StandIn),
        row!(ProfileEngine::import_password_backup, StandIn),
        row!(ProfileEngine::initialize_demo_contact, read),
        row!(ProfileEngine::initialize_sent_baseline, StandIn),
        row!(ProfileEngine::is_contact_revoked, StandIn),
        row!(ProfileEngine::is_demo_contact_active, read),
        row!(ProfileEngine::is_duress_enabled, read),
        row!(ProfileEngine::is_field_visible_by_label, StandIn),
        row!(ProfileEngine::is_first_launch, read),
        row!(ProfileEngine::is_onboarding_complete, read),
        row!(ProfileEngine::is_own_picture_owed, read),
        row!(ProfileEngine::is_password_enabled, read),
        row!(ProfileEngine::is_picture_owed, StandIn),
        row!(ProfileEngine::keeps_backup_of, StandIn),
        row!(ProfileEngine::last_sync_time, read),
        row!(ProfileEngine::list_archived_contacts, read),
        row!(ProfileEngine::list_blocked_contacts, read),
        row!(ProfileEngine::list_contact_shared_avatars, StandIn),
        row!(ProfileEngine::list_contact_shared_names, StandIn),
        row!(ProfileEngine::list_contacts, read),
        row!(ProfileEngine::list_contacts_paginated, StandIn),
        row!(ProfileEngine::list_decoy_contacts, read),
        row!(ProfileEngine::list_devices, read),
        row!(ProfileEngine::list_groups, read),
        row!(ProfileEngine::list_owed_pictures, read),
        row!(ProfileEngine::list_hidden_contacts, read),
        row!(ProfileEngine::list_places, read),
        row!(ProfileEngine::list_tags, read),
        row!(ProfileEngine::load_backup_reminder_state, read),
        row!(ProfileEngine::load_contact_field_notes, StandIn),
        row!(ProfileEngine::load_emergency_config, read),
        row!(ProfileEngine::load_personal_notes, StandIn),
        row!(ProfileEngine::load_settings_flags, read),
        row!(ProfileEngine::loss_safeguards, read),
        row!(ProfileEngine::mark_aha_moments_seen, StandIn),
        row!(ProfileEngine::mark_onboarding_complete, read),
        row!(ProfileEngine::mark_own_card_repropagate, read),
        row!(ProfileEngine::merge_contacts, StandIn),
        row!(ProfileEngine::replay_unclaimed_merge_events, StandIn),
        row!(ProfileEngine::migrate_to_smk, read),
        row!(ProfileEngine::missed_background_run, read),
        row!(ProfileEngine::monotonic, Seam),
        row!(ProfileEngine::multi_stage_exchange_session, StandIn),
        row!(ProfileEngine::name_exchange_place, StandIn),
        row!(ProfileEngine::note_missed_background_run, StandIn),
        row!(ProfileEngine::notice_peer_devices, StandIn),
        row!(ProfileEngine::notice_state_untrusted, read),
        row!(ProfileEngine::onboarding_completion_percentage, read),
        row!(ProfileEngine::own_card, read),
        row!(ProfileEngine::own_picture_owed_without_siblings, read),
        #[cfg(feature = "notice-core")]
        row!(ProfileEngine::own_device_moves_back, read),
        row!(ProfileEngine::own_fingerprint, read),
        row!(ProfileEngine::own_registry_broadcast, StandIn),
        row!(ProfileEngine::parse_recovery_claim_b64, StandIn),
        row!(ProfileEngine::pending_recovery_claim, read),
        row!(ProfileEngine::pending_update_count, read),
        row!(ProfileEngine::perform_emergency_wipe, StandIn),
        row!(ProfileEngine::periodic_sync_tick, read),
        row!(ProfileEngine::place_contact_counts, read),
        row!(ProfileEngine::prepare_card_update_for_contact, StandIn),
        row!(ProfileEngine::prepare_card_updates_for_contact, StandIn),
        row!(ProfileEngine::propagate_card_update, StandIn),
        row!(ProfileEngine::public_id, read),
        #[cfg(feature = "notice-core")]
        row!(
            ProfileEngine::publish_identity_revocations_to_cohorts,
            StandIn
        ),
        row!(ProfileEngine::pull_sync_deadline_within, StandIn),
        row!(ProfileEngine::purge_relay_data, StandIn),
        row!(ProfileEngine::qr_exchange_session, StandIn),
        row!(ProfileEngine::queue_initial_card_for_contact, StandIn),
        row!(ProfileEngine::queue_reciprocity_answer, StandIn),
        row!(ProfileEngine::queue_reciprocity_confirmations, read),
        row!(ProfileEngine::queue_registry_ack, StandIn),
        row!(ProfileEngine::queue_registry_pushes, read),
        row!(ProfileEngine::read_personal_note, StandIn),
        row!(ProfileEngine::reconnect_exchanged_cohort_contact, StandIn),
        row!(ProfileEngine::reconnect_exchanged_contact, StandIn),
        row!(ProfileEngine::record_backup_completed, read),
        row!(ProfileEngine::record_rekey_answer_sent, StandIn),
        row!(ProfileEngine::record_rekey_offer_sent, StandIn),
        row!(ProfileEngine::recover_guardian_backup, StandIn),
        row!(
            ProfileEngine::recover_guardian_backup_with_passphrase,
            StandIn
        ),
        row!(ProfileEngine::recovery_claim_contact, StandIn),
        row!(ProfileEngine::refresh_exchanged_card, StandIn),
        row!(ProfileEngine::refresh_guardian_backup_if_stale, read),
        row!(ProfileEngine::refresh_identity_from_storage, read),
        row!(ProfileEngine::rekey_answer_deliveries, read),
        row!(ProfileEngine::rekey_offer_deliveries, read),
        row!(ProfileEngine::rekey_pending_contacts, read),
        row!(ProfileEngine::rekey_waiting, read),
        row!(ProfileEngine::relay_requests_that_may_have_left, read),
        row!(ProfileEngine::relay_server_url, read),
        row!(ProfileEngine::remove_contact, StandIn),
        row!(ProfileEngine::remove_contact_from_group, StandIn),
        row!(
            ProfileEngine::remove_contact_from_group_and_repropagate,
            StandIn
        ),
        row!(ProfileEngine::remove_contact_shared_avatar, StandIn),
        row!(ProfileEngine::remove_contact_shared_name, StandIn),
        row!(ProfileEngine::remove_contact_visibility_override, StandIn),
        row!(
            ProfileEngine::remove_contact_visibility_override_and_repropagate,
            StandIn
        ),
        row!(ProfileEngine::remove_decoy_contact, StandIn),
        row!(ProfileEngine::remove_event_handler, StandIn),
        row!(ProfileEngine::remove_identity_from_this_device, StandIn),
        row!(ProfileEngine::remove_imported_contact_field, StandIn),
        row!(ProfileEngine::remove_own_field, StandIn),
        row!(ProfileEngine::remove_own_field_by_id, StandIn),
        row!(ProfileEngine::remove_tag_from_contact, StandIn),
        row!(ProfileEngine::rename_group, StandIn),
        row!(ProfileEngine::renew_pending_recovery_claim, read),
        row!(ProfileEngine::request_card_resync, read),
        row!(ProfileEngine::reset_aha_moments, read),
        row!(ProfileEngine::reset_onboarding, read),
        row!(ProfileEngine::resolve_own_field_id, StandIn),
        row!(ProfileEngine::respond_to_recovery, StandIn),
        row!(ProfileEngine::restore_demo_contact, read),
        row!(ProfileEngine::restore_from_returned_backups, StandIn),
        row!(ProfileEngine::restore_identity_from_hand_backs, StandIn),
        row!(ProfileEngine::resume_pending_self_removal, StandIn),
        row!(ProfileEngine::return_guardian_backup, StandIn),
        row!(ProfileEngine::returned_backup_needs_passphrase, read),
        row!(ProfileEngine::revoke_consent, StandIn),
        row!(ProfileEngine::revoke_device, StandIn),
        row!(ProfileEngine::revoke_device_matching_prefix, StandIn),
        row!(ProfileEngine::revoke_this_device, read),
        row!(ProfileEngine::rng, Seam),
        row!(ProfileEngine::run_escrow_command, StandIn),
        row!(ProfileEngine::run_owed_repropagation, read),
        row!(ProfileEngine::save_backup_reminder_state, StandIn),
        row!(ProfileEngine::save_contact_field_note, StandIn),
        row!(ProfileEngine::save_exchange_ratchet, StandIn),
        row!(ProfileEngine::save_exchanged_card, StandIn),
        row!(ProfileEngine::save_exchanged_cohort_contact, StandIn),
        row!(ProfileEngine::save_exchanged_contact, StandIn),
        row!(
            ProfileEngine::save_exchanged_contact_before_peer_saved,
            StandIn
        ),
        row!(ProfileEngine::save_personal_notes, StandIn),
        row!(ProfileEngine::save_ratchet_state, StandIn),
        row!(ProfileEngine::save_recovery_response_action, StandIn),
        row!(ProfileEngine::save_settings_flags, StandIn),
        row!(ProfileEngine::schedule_identity_deletion, StandIn),
        row!(ProfileEngine::search_contacts, StandIn),
        row!(ProfileEngine::search_contacts_faceted, StandIn),
        row!(
            ProfileEngine::secure_storage,
            Read(|v| format!("{:?}", ProfileEngine::secure_storage(v).is_some()))
        ),
        row!(ProfileEngine::send_emergency_broadcast, read),
        row!(ProfileEngine::send_guardian_backup, read),
        row!(ProfileEngine::set_avatar_preference, StandIn),
        row!(ProfileEngine::set_confirm_exports_with_biometrics, StandIn),
        row!(ProfileEngine::set_contact_custom_avatar, StandIn),
        row!(ProfileEngine::set_contact_display_name, StandIn),
        row!(ProfileEngine::set_contact_nickname, StandIn),
        row!(ProfileEngine::set_contact_visibility_override, StandIn),
        row!(
            ProfileEngine::set_contact_visibility_override_and_repropagate,
            StandIn
        ),
        row!(ProfileEngine::set_display_name_preference, StandIn),
        row!(ProfileEngine::set_exchange_location, StandIn),
        row!(ProfileEngine::set_field_private_and_repropagate, StandIn),
        row!(ProfileEngine::set_field_public_and_repropagate, StandIn),
        row!(ProfileEngine::set_field_restricted_and_repropagate, StandIn),
        row!(ProfileEngine::set_field_shown, StandIn),
        row!(ProfileEngine::set_group_avatar_override, StandIn),
        row!(ProfileEngine::set_group_bio_override, StandIn),
        row!(ProfileEngine::set_group_display_name_override, StandIn),
        row!(ProfileEngine::set_group_field_visibility, StandIn),
        row!(
            ProfileEngine::set_group_field_visibility_and_repropagate,
            StandIn
        ),
        row!(
            ProfileEngine::set_guardian_backups_delivered_for_testing,
            StandIn
        ),
        row!(ProfileEngine::set_identity, StandIn),
        row!(ProfileEngine::set_next_sync_allowed, StandIn),
        row!(ProfileEngine::set_ohttp_key_for_testing, StandIn),
        row!(ProfileEngine::set_own_field_private, StandIn),
        row!(ProfileEngine::set_own_avatar, StandIn),
        row!(ProfileEngine::set_own_field_public, StandIn),
        row!(ProfileEngine::set_post_exchange_delay, read),
        row!(ProfileEngine::set_recovery_passphrase, StandIn),
        row!(ProfileEngine::set_relay, StandIn),
        row!(ProfileEngine::set_relay_url, StandIn),
        row!(ProfileEngine::set_secure_storage, StandIn),
        row!(ProfileEngine::setup_app_password, StandIn),
        row!(ProfileEngine::setup_duress_password, StandIn),
        row!(
            ProfileEngine::setup_duress_password_with_app_password,
            StandIn
        ),
        row!(
            ProfileEngine::setup_duress_pin_with_biometric_unlock,
            StandIn
        ),
        row!(ProfileEngine::skip_onboarding_step, read),
        row!(ProfileEngine::sleeper, Seam),
        row!(ProfileEngine::soft_delete_imported_contact, StandIn),
        row!(
            ProfileEngine::start_link_exchange,
            Read(|v| {
                format!(
                    "{:?}",
                    ProfileEngine::start_link_exchange(v).map(|(link, _)| link)
                )
            })
        ),
        row!(ProfileEngine::start_link_exchange_for, StandIn),
        row!(ProfileEngine::start_relay_exchange, StandIn),
        row!(ProfileEngine::storage, Read(stored)),
        row!(ProfileEngine::suggest_place_near, StandIn),
        row!(ProfileEngine::surface_pending_safety_alerts, read),
        row!(ProfileEngine::sync, read),
        row!(ProfileEngine::sync_collecting_delayed, StandIn),
        row!(ProfileEngine::sync_due, read),
        row!(ProfileEngine::tag_name_suggestions, StandIn),
        row!(ProfileEngine::tags_for_contact, StandIn),
        row!(ProfileEngine::take_hand_back, StandIn),
        row!(ProfileEngine::take_hand_back_frame, StandIn),
        row!(ProfileEngine::take_hand_back_piece, StandIn),
        row!(ProfileEngine::take_rekey_answer, StandIn),
        row!(ProfileEngine::take_rekey_offer, StandIn),
        row!(ProfileEngine::take_rekey_offer_authorized, StandIn),
        row!(ProfileEngine::tell_other_devices_to_wipe, read),
        row!(ProfileEngine::time_until_sync_due, read),
        row!(ProfileEngine::toggle_field_visibility, StandIn),
        row!(ProfileEngine::toggle_recovery_trust, StandIn),
        row!(ProfileEngine::trust_for_recovery_in_group, StandIn),
        row!(ProfileEngine::try_trigger_aha_moment, StandIn),
        row!(ProfileEngine::try_trigger_aha_moment_with_context, StandIn),
        row!(ProfileEngine::unarchive_contact, StandIn),
        row!(ProfileEngine::unblock_contact, StandIn),
        row!(ProfileEngine::undo_delete_imported_contact, StandIn),
        row!(ProfileEngine::unhide_contact, StandIn),
        row!(ProfileEngine::unignore_contact, StandIn),
        row!(ProfileEngine::unlock_wait, read),
        row!(ProfileEngine::unnamed_exchange_spots, read),
        row!(ProfileEngine::unverify_contact_fingerprint, StandIn),
        row!(ProfileEngine::update_contact, StandIn),
        row!(ProfileEngine::update_display_name, StandIn),
        row!(ProfileEngine::update_imported_contact_field, StandIn),
        row!(ProfileEngine::update_own_card, StandIn),
        row!(ProfileEngine::upload_guardian_entries, read),
        row!(ProfileEngine::upload_recovery_proof, read),
        row!(ProfileEngine::usb_exchange_session, StandIn),
        row!(ProfileEngine::verify_contact_fingerprint, StandIn),
        row!(ProfileEngine::verify_recovery_proof, StandIn),
        row!(ProfileEngine::vouch_for_claim, StandIn),
        row!(ProfileEngine::was_wiped_by_another_device, read),
        // ADR-089 root-delegated device & guardian recovery surface
        row!(ProfileEngine::accept_contact_emergency_rotation, StandIn),
        row!(ProfileEngine::accept_contact_registry_certificate, StandIn),
        row!(ProfileEngine::adopt_own_emergency_rotation, StandIn),
        row!(ProfileEngine::adopt_own_registry_certificate, StandIn),
        row!(ProfileEngine::approve_and_release_guardian_share, StandIn),
        row!(ProfileEngine::authorize_device_add_with_root, StandIn),
        row!(ProfileEngine::authorize_device_replace_with_root, StandIn),
        row!(ProfileEngine::authorize_device_revoke_with_root, StandIn),
        row!(
            ProfileEngine::authorize_device_join_challenge_with_root,
            StandIn
        ),
        row!(ProfileEngine::authorize_device_join_with_root, StandIn),
        row!(
            ProfileEngine::abandon_incomplete_root_delegated_onboarding,
            read
        ),
        row!(ProfileEngine::begin_pending_recovery_tracking, StandIn),
        row!(
            ProfileEngine::begin_root_delegated_guided_onboarding,
            StandIn
        ),
        row!(ProfileEngine::complete_guardian_emergency_rotation, StandIn),
        row!(ProfileEngine::complete_pending_root_recovery_setup, read),
        row!(ProfileEngine::accept_guardian_enrollment_response, StandIn),
        row!(ProfileEngine::create_guardian_enrollment_offer, StandIn),
        row!(ProfileEngine::create_root_delegated_identity, StandIn),
        row!(ProfileEngine::defer_contact_recovery, StandIn),
        row!(ProfileEngine::designate_root_delegated_guardians, StandIn),
        row!(ProfileEngine::get_contact_root_delegated_pin, StandIn),
        row!(ProfileEngine::guardian_health_summary, read),
        row!(ProfileEngine::guardian_maintenance_capability, read),
        row!(ProfileEngine::enroll_three_guardians, StandIn),
        row!(ProfileEngine::guided_onboarding_in_progress, read),
        row!(ProfileEngine::has_pending_root_recovery_setup, read),
        row!(ProfileEngine::join_with_device_join_session, StandIn),
        row!(ProfileEngine::join_with_root_signed_response, StandIn),
        row!(
            ProfileEngine::join_root_delegated_as_ordinary_device,
            StandIn
        ),
        row!(ProfileEngine::load_kept_guardian_share, StandIn),
        row!(ProfileEngine::load_pending_root_recovery_setup, read),
        row!(ProfileEngine::mark_contact_recovery_accepted, StandIn),
        row!(ProfileEngine::mark_guardian_unavailable, StandIn),
        row!(ProfileEngine::open_hybrid_for_this_device, StandIn),
        row!(ProfileEngine::own_root_delegated_state, read),
        row!(ProfileEngine::pending_recovery_summary, read),
        row!(ProfileEngine::pin_contact_root_delegated_identity, StandIn),
        row!(ProfileEngine::prepare_local_guardian_distribution, StandIn),
        row!(
            ProfileEngine::prepare_local_guardian_distribution_with_transports,
            StandIn
        ),
        row!(ProfileEngine::proactive_verify_guardian_in_person, StandIn),
        row!(
            ProfileEngine::reconcile_contact_root_delegated_pin_from_sibling,
            StandIn
        ),
        row!(
            ProfileEngine::reconcile_contact_root_delegated_pin_in_person,
            StandIn
        ),
        row!(ProfileEngine::record_guardian_local_delivery, StandIn),
        row!(ProfileEngine::record_guardian_local_verification, StandIn),
        row!(
            ProfileEngine::replace_guardian_device_reshare_same_emergency,
            StandIn
        ),
        row!(
            ProfileEngine::reset_legacy_profile_to_root_delegated,
            StandIn
        ),
        row!(
            ProfileEngine::revoke_untrusted_guardian_via_emergency_rotation,
            StandIn
        ),
        row!(ProfileEngine::self_remove_ordinary_device, read),
        row!(ProfileEngine::sign_daily_update_with_device_key, StandIn),
        row!(ProfileEngine::start_device_join_challenge, StandIn),
        row!(ProfileEngine::start_guardian_recovery_challenge, StandIn),
        row!(ProfileEngine::store_kept_guardian_share, StandIn),
        row!(ProfileEngine::verify_contact_daily_update, StandIn),
        row!(ProfileEngine::verify_contact_device_kem_key, StandIn),
        row!(
            ProfileEngine::verify_contact_registry_state_response,
            StandIn
        ),
        row!(Vauchi::adopt_device_link_response, StandIn),
        row!(Vauchi::adopt_device_link_response_with_digest, StandIn),
        row!(Vauchi::apply_pending_wipe, Sealed),
        row!(Vauchi::authenticate, Sealed),
        row!(Vauchi::authenticate_at_lock, Sealed),
        row!(Vauchi::background_sync_tick, Sealed),
        row!(Vauchi::biometric_unlock_check, Sealed),
        row!(Vauchi::connect, Sealed),
        row!(Vauchi::guardian_backup_needs_passphrase, NoProfile),
        row!(Vauchi::has_identity, read),
        row!(Vauchi::has_someone_to_sync_with, read),
        row!(Vauchi::in_memory, NoProfile),
        row!(Vauchi::in_memory_with_clock, NoProfile),
        row!(Vauchi::in_memory_with_clock_and_rng, NoProfile),
        row!(Vauchi::is_password_enabled, read),
        row!(Vauchi::is_sealed, read),
        row!(Vauchi::new, NoProfile),
        row!(Vauchi::new_with, NoProfile),
        row!(Vauchi::note_missed_background_run, Sealed),
        row!(Vauchi::perform_emergency_wipe, Sealed),
        row!(Vauchi::periodic_sync_tick, Sealed),
        row!(Vauchi::remove_identity_from_this_device, StandIn),
        row!(Vauchi::seal, Sealed),
        row!(Vauchi::sealed_engine_for_testing, TestOracle),
        row!(Vauchi::sync, Sealed),
        row!(Vauchi::sync_due, read),
        row!(Vauchi::take_arrivals_while_sealed, read),
        row!(
            Vauchi::time_until_sync_due,
            Read(|v| format!("{:?}", v.time_until_sync_due().is_some()))
        ),
        row!(Vauchi::unlock_wait, Sealed),
        row!(Vauchi::with_monotonic, Sealed),
        row!(Vauchi::with_ohttp_pacer, Sealed),
        row!(Vauchi::with_secure_storage, NoProfile),
        row!(Vauchi::with_sleeper, Sealed),
    ]
}

const ENGINES: [&str; 2] = ["ProfileEngine", "Vauchi"];

/// The public methods of `ProfileEngine` and `Vauchi` in `vauchi-core/src`,
/// as `Type::method`, every trait either implements, and the methods only a
/// test build has.
struct Scanned {
    methods: BTreeSet<String>,
    traits: BTreeSet<String>,
    testing_only: BTreeSet<String>,
}

const TESTING_ONLY: [&str; 2] = [
    "#[cfg(any(test, feature = \"testing\"))]",
    "#[cfg(feature = \"testing\")]",
];

fn scanned_surface() -> Scanned {
    let mut scanned = Scanned {
        methods: BTreeSet::new(),
        traits: BTreeSet::new(),
        testing_only: BTreeSet::new(),
    };
    let crate_directory = std::env::var("CARGO_MANIFEST_DIR")
        .expect("CARGO_MANIFEST_DIR is set by cargo test and cargo nextest");
    for file in rust_files(&Path::new(&crate_directory).join("src")) {
        let mut inside = None;
        let mut gated = false;
        for line in std::fs::read_to_string(&file).unwrap().lines() {
            if let Some(engine) = inherent_impl_of(line) {
                inside = Some(engine);
            } else if let Some(implemented) = trait_impl_on(line) {
                scanned.traits.insert(implemented);
            } else if line.starts_with('}') {
                inside = None;
            } else if let (Some(engine), Some(rest)) = (inside, line.strip_prefix("    pub fn ")) {
                let name: String = rest
                    .chars()
                    .take_while(|c| c.is_alphanumeric() || *c == '_')
                    .collect();
                let method = format!("{engine}::{name}");
                if gated {
                    scanned.testing_only.insert(method.clone());
                }
                scanned.methods.insert(method);
            }
            let attribute = line.trim();
            gated = if attribute.starts_with("#[") || attribute.starts_with("///") {
                gated || TESTING_ONLY.contains(&attribute)
            } else {
                false
            };
        }
    }
    scanned
}

fn rust_files(directory: &Path) -> Vec<std::path::PathBuf> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files.extend(rust_files(&path));
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            files.push(path);
        }
    }
    files
}

fn inherent_impl_of(line: &str) -> Option<&'static str> {
    let path = line.strip_prefix("impl ")?.strip_suffix(" {")?;
    let named = path.rsplit("::").next()?;
    ENGINES
        .into_iter()
        .find(|engine| *engine == named && !path.contains(" for "))
}

fn trait_impl_on(line: &str) -> Option<String> {
    let rest = line.strip_prefix("impl")?.strip_suffix(" {")?;
    let (implemented, on) = rest.split_once(" for ")?;
    let on = on.rsplit("::").next()?;
    ENGINES
        .contains(&on)
        .then(|| format!("{} for {on}", implemented.trim()))
}

/// What every `Read` row answers on `vauchi`, in table order.
fn read_answers(vauchi: &mut Vauchi) -> Vec<(&'static str, String)> {
    surface()
        .into_iter()
        .filter_map(|(name, row)| match row {
            Read(read) => Some((name, read(vauchi))),
            _ => None,
        })
        .collect()
}

/// `answers` with the install's directory and relay addresses named, so
/// the answers of two installs compare.
fn on_any_install(
    reopened: &Reopened,
    answers: Vec<(&'static str, String)>,
) -> Vec<(&'static str, String)> {
    let directory = reopened.install.dir.path();
    let replaced = [
        (
            directory.canonicalize().unwrap().display().to_string(),
            "<dir>",
        ),
        (directory.display().to_string(), "<dir>"),
        (reopened.relays.application.url(), "<relay>"),
        (reopened.relays.outer.url(), "<outer relay>"),
    ];
    answers
        .into_iter()
        .map(|(name, answer)| {
            let answer = replaced.iter().fold(answer, |answer, (from, to)| {
                answer.replace(from.as_str(), to)
            });
            (name, answer)
        })
        .collect()
}

/// The rows among `answers` that name the profile, its public id or its
/// contact.
fn naming_the_profile(
    reopened: &Reopened,
    answers: &[(&'static str, String)],
) -> Vec<&'static str> {
    let names = [
        ALICE,
        BOB,
        reopened.public_id.as_str(),
        reopened.bob_at_alice.as_str(),
    ];
    answers
        .iter()
        .filter(|(_, answer)| names.iter().any(|name| answer.contains(name)))
        .map(|(row, _)| *row)
        .collect()
}

fn with_a_duress_pin(alice: &mut Vauchi) {
    alice.setup_app_password(APP_PASSWORD).unwrap();
    alice
        .setup_duress_pin_with_biometric_unlock(DURESS_PIN)
        .unwrap();
}

// @internal
#[test]
fn every_public_method_reached_through_a_vauchi_has_a_row() {
    let Scanned {
        methods, traits, ..
    } = scanned_surface();
    let rows: BTreeSet<String> = surface()
        .into_iter()
        .map(|(name, _)| name.to_owned())
        .collect();

    assert_eq!(
        (
            methods.difference(&rows).cloned().collect::<Vec<_>>(),
            rows.difference(&methods).cloned().collect::<Vec<_>>(),
            traits.into_iter().collect::<Vec<_>>()
        ),
        (
            Vec::<String>::new(),
            Vec::<String>::new(),
            vec![
                "std::ops::Deref for Vauchi".to_owned(),
                "std::ops::DerefMut for Vauchi".to_owned()
            ]
        ),
        "(methods without a row, rows without a method, traits implemented)"
    );
}

/// The rows that read the own card, the contacts and the public id name the
/// profile once it is open, so a row that named it while sealed would be
/// caught; sealed, no row names it, and nothing the rows wrote reached it.
// @internal
#[test]
fn no_answer_of_a_sealed_profile_names_it_its_public_id_or_a_contact() {
    let mut reopened = reopened_after(with_a_duress_pin);
    let sealed = read_answers(&mut reopened.alice);
    let sealed_naming = naming_the_profile(&reopened, &sealed);

    reopened.alice.authenticate(APP_PASSWORD).unwrap();
    let open: Vec<_> = surface()
        .into_iter()
        .filter_map(|(name, row)| match row {
            Read(read)
                if ["own_card", "list_contacts", "public_id"]
                    .iter()
                    .any(|method| name == format!("ProfileEngine::{method}")) =>
            {
                Some((name, read(&mut reopened.alice)))
            }
            _ => None,
        })
        .collect();
    let alice = &reopened.alice;

    assert_eq!(
        (
            sealed.len(),
            sealed_naming,
            naming_the_profile(&reopened, &open),
            alice.own_card().unwrap().unwrap().display_name().to_owned(),
            alice.is_duress_enabled().unwrap(),
        ),
        (
            145 + 2 * usize::from(cfg!(feature = "notice-core")),
            Vec::<&str>::new(),
            vec![
                "ProfileEngine::list_contacts",
                "ProfileEngine::own_card",
                "ProfileEngine::public_id"
            ],
            ALICE.to_owned(),
            true
        )
    );
}

// @internal
#[test]
fn a_sealed_profile_answers_the_same_with_and_without_a_duress_pin() {
    let mut plain = reopened();
    let mut with_duress = reopened_after(with_a_duress_pin);

    let without_pin = read_answers(&mut plain.alice);
    let with_pin = read_answers(&mut with_duress.alice);

    assert_eq!(
        on_any_install(&with_duress, with_pin),
        on_any_install(&plain, without_pin)
    );
}

// @internal
#[test]
fn locking_again_after_a_duress_session_answers_every_row_as_before_any_unlock() {
    let mut reopened = reopened_after(with_a_duress_pin);
    let before = read_answers(&mut reopened.alice);

    reopened.alice.authenticate(DURESS_PIN).unwrap();
    reopened.alice.seal().unwrap();

    assert_eq!(read_answers(&mut reopened.alice), before);
}

/// The test oracle of the sealed engine exists only where `testing` or
/// `cfg(test)` is on: no build Core ships has a handle to the sealed
/// engine. `testing` is in no crate's default features; vauchi-platform
/// names it only to forward it for its mutation build.
// @internal
#[test]
fn a_build_without_testing_has_no_handle_to_the_sealed_engine() {
    let oracles: BTreeSet<String> = surface()
        .into_iter()
        .filter(|(_, row)| matches!(row, TestOracle))
        .map(|(name, _)| name.to_owned())
        .collect();
    let testing_only_on_vauchi: BTreeSet<String> = scanned_surface()
        .testing_only
        .into_iter()
        .filter(|method| method.starts_with("Vauchi::"))
        .collect();

    assert_eq!(
        (oracles, testing_only_on_vauchi),
        (
            BTreeSet::from(["Vauchi::sealed_engine_for_testing".to_owned()]),
            BTreeSet::from(["Vauchi::sealed_engine_for_testing".to_owned()])
        )
    );
}
