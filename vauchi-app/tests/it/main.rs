// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Consolidated integration test binary for vauchi-app.

mod accessibility_tests;
mod accessibility_tokens_tests;
mod activity_log_engine_tests;
mod address_book_opt_in_tests;
mod affected_screens_tests;
mod aha_toast_wiring_tests;
mod app_engine_activity_log_tests;
mod app_engine_add_field_group_grant_tests;
mod app_engine_add_field_validation_tests;
mod app_engine_auto_lock_tests;
mod app_engine_contacts_manage_tests;
mod app_engine_delivery_status_tests;
mod app_engine_form_dialog_tests;
mod app_engine_hardware_event_copy_tests;
mod app_engine_info_requested_tests;
mod app_engine_invalidation_tests;
mod app_engine_navigation_tests;
mod app_engine_offline_overlay_tests;
mod app_engine_onboarding_completion_tests;
mod app_engine_onboarding_tests;
mod app_engine_persistent_navigation_tests;
mod app_engine_preview_as_tests;
mod app_engine_serde_exchange_tests;
mod app_engine_settings_lock_tests;
mod app_engine_sync_wiring_tests;
mod app_lifecycle_tests;
mod app_lock_fails_closed_tests;
#[path = "../app_reducer_protocol_tests.rs"]
mod app_reducer_protocol_tests;
#[path = "../app_undo_protocol_tests.rs"]
mod app_undo_protocol_tests;
mod appearance_pick_persistence_tests;
mod archived_contacts_engine_tests;
mod auth_mode_change_link_tests;
// Uses the testing-feature hooks (vauchi/private#271, #1536).
#[cfg(feature = "testing")]
mod auth_mode_change_leave_screen_tests;
mod auth_mode_change_pending_state_tests;
#[cfg(feature = "testing")]
mod auth_mode_change_radio_tests;
mod auth_session_edge_tests;
mod backup_recovery_engine_tests;
#[cfg(feature = "testing")]
mod ble_card_too_large_tests;
mod ble_handshake_app_engine_tests;
mod ble_link_release_tests;
#[cfg(all(feature = "notice-core", feature = "testing"))]
mod ble_registry_refusal_tests;
#[cfg(all(feature = "notice-core", feature = "testing"))]
mod ble_size_with_registry_tests;
mod common;
mod contact_detail_delivery_tests;
mod contact_list_engine_tests;
mod contact_visibility_engine_tests;
mod content;
mod content_publisher_key_tests;
mod content_scheduler_tests;
mod content_update_cycle_tests;
mod contract_tests;
mod device_linking_engine_tests;
mod duplicate_detection_engine_tests;
mod duress_pin_engine_tests;
mod emergency_shred_engine_tests;
mod engine_content_updates_tests;
mod event_notifier_tests;
mod event_path_support;
mod exchange_engine_tests;
mod exchange_mode_e2e_tests;
mod field_catalog_tests;
mod form_dialog_engine_tests;
mod form_validation_event_path_tests;
mod gdpr_engine_tests;
mod glance_displayed_code_tests;
mod glance_failed_screen_tests;
mod glance_manual_code_entry_tests;
#[cfg(not(feature = "notice-core"))]
mod glance_without_notice_core_tests;
mod group_detail_engine_tests;
mod groups_list_engine_tests;
mod guardian_designation_hidden_tests;
mod guardian_enrollment_ui_tests;
mod guardian_group_picker_tests;
mod guardian_health_ui_tests;
mod guardian_restore_screen_tests;
mod help_encryption_answer_tests;
mod help_engine_tests;
mod i18n_cache_tests;
mod i18n_integration_tests;
mod in_screen_scanner_tests;
mod info_key_proptest;
mod kept_pick_tests;
mod later_build_lock_tests;
mod link_initiator_poll_tests;
mod link_responder_poll_tests;
mod link_two_party_escrow_convergence_tests;
mod location_capture_opt_in_tests;
mod lock_screen_engine_tests;
mod locked_notification_tests;
#[cfg(feature = "testing")]
mod missed_background_run_tests;
mod my_card_undo_tests;
mod my_info_engine_tests;
mod network_cost_tests;
mod offline_update_queue_tests;
mod onboarding_api_tests;
mod onboarding_engine_proptest;
mod onboarding_engine_tests;
mod parent_tab_tests;
mod personal_note_app_sync_tests;
mod phase3_engine_proptest;
mod presentation_invalidated_revision_tests;
mod qr_landing_url_tests;
mod reciprocity_tests;
mod recovery_ceremony_acceptance_tests;
mod recovery_claim_review_tests;
mod recovery_engine_tests;
mod recovery_hand_back_screens_tests;
mod recovery_passphrase_screen_tests;
mod refused_card_edit_tests;
mod relay_like_broker_tests;
mod relay_not_verified_tests;
mod schedule_wakeup_tests;
// The multi-stage half needs FakeClock (gated inside the file); the
// BLE half runs featureless.
mod ceremony_wiring_tests;
// The stateful proptest needs FakeClock + DeterministicRng, both
// behind `vauchi-core/testing`. Gated so plain `cargo clippy
// --all-targets` (no features) compiles the binary cleanly.
#[cfg(feature = "testing")]
mod app_engine_stateful_proptest;
mod app_password_typing_tests;
mod avatar_editor_tests;
mod avatar_editor_wiring_tests;
mod avatar_i18n_tests;
mod avatar_titled_pick_tests;
mod backup_biometric_opt_in_tests;
mod backup_decoy_password_step_tests;
mod backup_export_session_pin_tests;
mod backup_reminder_toast_tests;
mod backup_restore_needs_empty_app_tests;
mod backup_screen_tests;
mod batch2_i18n_tests;
mod batch3_i18n_tests;
mod core_copy_locale_tests;
// Uses the testing-feature hooks (vauchi/private#271).
#[cfg(feature = "testing")]
mod ble_exchange_app_engine_tests;
mod ble_handshake_machine_tests;
mod ble_pair_fault_gate_tests;
mod block_wipe_delivery_tests;
mod canonical_screen_id_tests;
mod cdn_language_options_tests;
mod cdn_language_pick_tests;
mod cdn_theme_options_tests;
mod component_serialization_tests;
mod contact_actions_tests;
mod contact_block_screen_tests;
mod contact_detail_engine_tests;
mod contact_detail_i18n_tests;
mod contact_detail_intercepts_tests;
mod contact_detail_place_tests;
mod contact_detail_repeated_labels_tests;
mod contact_detail_shared_fields_tests;
mod contact_edit_form_tests;
mod contact_field_note_tests;
mod contact_field_open_tests;
mod contact_ignore_notification_tests;
mod contact_ignore_ui_tests;
mod contact_limit_removed_tests;
mod contact_list_faceted_tests;
mod contact_list_i18n_tests;
mod contact_list_intercepts_tests;
mod contact_list_screen_tests;
mod contact_list_search_tests;
mod contact_merge_engine_tests;
mod contact_trust_tests;
mod contact_visibility_screen_tests;
#[path = "../contextual_surface_tests.rs"]
mod contextual_surface_tests;
#[path = "../contextual_undo_tests.rs"]
mod contextual_undo_tests;
mod credential_change_pin_tests;
mod data_export_biometric_tests;
mod data_export_duress_tests;
mod data_export_format_tests;
mod data_export_presence_tests;
mod data_export_verification_tests;
mod deep_link_consent_engine_tests;
mod deletion_grace_period_tests;
mod delivery_screen_tests;
mod demo_contact_retirement_tests;
mod demo_presentation_tests;
mod demo_tip_rotation_tests;
mod device_link_agreement_tests;
mod device_link_bridge_tests;
mod device_link_burst_tests;
mod device_link_channel_edge_tests;
mod device_link_channel_tests;
mod device_link_duress_tests;
mod device_link_join_guard_tests;
mod device_link_live_device_tests;
mod device_link_local_hosting_tests;
mod device_link_paste_tests;
mod device_link_pin_tests;
mod device_link_size_tests;
mod device_link_two_machine_tests;
mod device_linking_i18n_tests;
mod device_linking_receiver_i18n_tests;
mod device_management_i18n_tests;
mod device_replacement_i18n_tests;
mod direct_transport_app_engine_tests;
mod display_hint_tests;
mod drain_notifications_tests;
mod duress_backup_i18n_tests;
mod duress_backup_screen_flow_tests;
mod duress_biometric_check_lost_tests;
mod duress_mode_device_screen_tests;
mod duress_pin_typing_tests;
mod duress_pin_wiring_tests;
mod duress_screen_tests;
mod duress_setup_branch_tests;
mod duress_setup_without_alerts_tests;
mod emergency_broadcast_screen_tests;
mod emergency_shred_crypto_tests;
mod emergency_shred_screen_tests;
mod emergency_shred_wipe_tests;
mod emergency_wipe_sends_nothing_tests;
mod engine_output_tests;
mod engine_update_tests;
mod entry_detail_delete_tests;
mod entry_detail_viewers_tests;
mod exchange_ble_chrome_i18n_tests;
mod exchange_ble_invariants_proptest;
mod exchange_ble_rich_success_tests;
mod exchange_cancel_navigation_tests;
// Link runs a real exchange only with storage (`build_link_initiator`).
#[cfg(all(
    feature = "notice-core",
    feature = "testing",
    feature = "network-http",
    feature = "storage"
))]
mod exchange_card_filter_tests;
mod exchange_card_source_tests;
mod exchange_flow_i18n_tests;
mod exchange_group_filter_preview_tests;
mod exchange_group_selection_actions_tests;
mod exchange_last_used_defaults_tests;
mod exchange_location_capture_tests;
// Uses the testing-feature hooks (vauchi/private#1117).
#[cfg(feature = "testing")]
mod exchange_session_auth_change_tests;
mod exchange_tab_tests;
mod no_read_receipt_tests;
// Uses the testing-feature hooks (vauchi/private#271).
#[cfg(feature = "testing")]
mod deletion_device_sync_tests;
mod deletion_recovery_choice_tests;
#[cfg(feature = "testing")]
mod exchange_mode_pictogram_tests;
mod exchange_no_numeric_progress_tests;
mod exchange_picker_hero_tests;
mod exchange_picker_i18n_tests;
mod exchange_step_back_tests;
mod f2_new_4_settings_nav_tests;
mod faq_catalog_tests;
mod field_visibility_label_tests;
mod file_picker_import_result_tests;
mod file_picker_wiring_tests;
mod fingerprint_verify_engine_tests;
#[cfg(all(feature = "notice-core", feature = "testing"))]
mod first_sync_refusal_tests;
mod follow_system_colors_tests;
mod form_dialog_i18n_tests;
mod form_refusal_tests;
mod gdpr_i18n_tests;
mod group_delete_tests;
mod group_detail_screen_tests;
mod group_management_tests;
mod group_members_preview_tests;
mod groups_screen_tests;
mod heirloom_privacy_tests;
mod help_canvas_tests;
mod help_engine_wiring_tests;
mod humble_surface_contract_tests;
mod i18n_support;
mod native_application_menu_tests;
mod native_status_item_tests;
// A direct-HTTP relay stub needs the testing build (OHTTP otherwise).
#[cfg(feature = "testing")]
mod hover_audio_check_tests;
mod hover_audio_room;
mod hover_audio_schedule_tests;
mod hover_audio_turns_tests;
#[cfg(feature = "testing")]
mod hover_engines;
#[cfg(all(feature = "notice-core", feature = "testing"))]
mod hover_refusal_tests;
#[cfg(feature = "testing")]
mod identity_deletion_purge_tests;
mod inline_confirm_action_id_tests;
mod last_pins_i18n_tests;
#[cfg(feature = "testing")]
mod leave_vauchi_wipes_this_device_tests;
mod legacy_projection_matrix_tests;
mod link_code_input_tests;
mod link_exchange_i18n_tests;
mod link_exchange_tests;
// The link shown by a build that runs no Link exchange (vauchi/private#1606).
mod link_failure_text_tests;
mod link_paste_app_engine_tests;
#[cfg(all(
    feature = "testing",
    not(all(feature = "network-http", feature = "storage"))
))]
mod link_share_url_name_tests;
mod local_client_tests;
mod local_listener_tests;
mod local_rendezvous_tests;
mod local_wire_tests;
mod locale_provenance_tests;
mod lock_screen_back_tests;
mod lock_screen_biometric_first_tests;
mod lock_screen_biometric_unlock_tests;
mod lock_screen_event_path_tests;
mod lock_screen_feedback_tests;
mod lock_session_tests;
mod loss_safeguard_prompt_tests;
mod multi_stage_back_tests;
mod multi_stage_deadline_tests;
mod multi_stage_exchange_i18n_tests;
mod multi_stage_machine_proptest;
mod my_card_preview_picker_tests;
mod my_data_screen_tests;
mod nfc_exchange_app_engine_tests;
mod places_screen_tests;
mod places_tests;
#[path = "../prepared_surface_tests.rs"]
mod prepared_surface_tests;
mod settings_content_updates_tests;
mod settings_engine_tests;
#[cfg(all(feature = "notice-core", feature = "testing"))]
mod sibling_not_set_up;
mod signed_session;
mod support_engine_tests;
mod sync_reaches_relay_tests;
mod tag_promotion_tests;
mod tags_engine_tests;
mod tags_intercepts_tests;
mod tags_list_i18n_tests;
mod tags_screen_tests;
mod theme_catalog_options_tests;
mod theme_integration_tests;
mod theming_tests;
#[cfg(feature = "testing")]
mod trace_capture;
mod transport_readiness_wiring_tests;
// Needs `FakeClock`, behind `vauchi-core/testing`. Gated so plain
// `cargo clippy --all-targets` (no testing feature) still compiles.
mod compact_exchange_layout_tests;
mod contact_list_reach_tests;
mod context_bar_info_tests;
mod context_bar_overlay_toggle_tests;
mod embedded_locales_tests;
mod form_draft_invalidation_tests;
mod inactive_surface_event_tests;
mod locale_meta_tests;
mod locale_tag_tests;
mod lock_screen_navigation_tests;
mod lock_screen_wait_fault_tests;
mod lock_screen_wait_tests;
#[cfg(feature = "testing")]
mod multi_stage_layout_memory_tests;
#[cfg(feature = "testing")]
mod multi_stage_persist_reciprocity_tests;
#[cfg(feature = "testing")]
mod multi_stage_poll_cadence_tests;
mod multi_stage_presentation_scan_tests;
mod multi_stage_qr_placement_tests;
#[cfg(feature = "testing")]
mod multi_stage_reconnect_tests;
mod multi_stage_two_party_tests;
mod nav_chrome_overlay_tests;
mod nav_destination_self_reference_tests;
mod nav_primary_destinations_tests;
mod nav_tab_id_tests;
mod navigate_back_action_tests;
mod navigate_to_tab_tests;
mod notification_contract_tests;
mod notification_emitter_tests;
mod notification_proptest;
mod offline_social_field_tests;
mod onboarding_custom_group_tests;
mod onboarding_flow_tests;
mod onboarding_i18n_tests;
mod onboarding_name_submit_tests;
mod onboarding_step_choices_tests;
mod onboarding_survives_rebuild_tests;
mod onboarding_welcome_entry_points_tests;
mod overlay_across_heartbeat_tests;
mod own_field_cancel_tests;
mod own_field_note_tests;
mod owner_text_refusal_tests;
mod readable_text_tests;
mod reciprocity_confirmer_tests;
#[cfg(feature = "testing")]
mod recording_relay;
mod recovery_claim_review_i18n_tests;
mod recovery_claim_storage_tests;
mod recovery_collect_vouchers_tests;
mod recovery_help_i18n_tests;
mod recovery_screen_tests;
mod recovery_status_i18n_tests;
mod recovery_vouch_contact_tests;
mod refresh_requested_tests;
mod relay_editor_anchor_tests;
mod render_context_tests;
#[path = "../responsive_presentation_tests.rs"]
mod responsive_presentation_tests;
mod restorable_state_tests;
mod restore_over_identity_tests;
mod restore_runs_behind_progress_tests;
mod result_routing_wiring_tests;
mod root_device_join_ui_tests;
mod row_info_tests;
mod sent_not_delivered_copy_tests;
mod settings_canvas_tests;
mod settings_link_routing_tests;
mod settings_parity_tests;
mod settings_profile_i18n_tests;
mod settings_render_context_tests;
mod settings_row_control_label_tests;
mod settings_security_i18n_tests;
mod shred_i18n_tests;
mod social_active_registry_tests;
mod social_network_display_tests;
mod social_rule_from_network_list_tests;
mod stale_action_event_tests;
mod stale_binding_event_tests;
mod status_indicator_label_tests;
mod storage_lock_hardware_routing_tests;
mod storage_lock_presentation_tests;
mod surface_colors_tests;
mod sync_chrome_overlay_tests;
mod sync_milestone_toast_tests;
mod system_locale_tests;
mod ui_types_tests;
mod untrusted_unlock_tests;
mod update_overlay_tests;
mod update_required_from_relay_tests;
mod validation_error_resolution_tests;
mod visibility_label_screen_assertions_tests;
mod wakeup_sync_tests;
mod wiped_by_another_device_tests;
mod wire_humble_keys_tests;
