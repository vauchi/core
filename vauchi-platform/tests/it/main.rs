// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Consolidated integration test binary for vauchi-platform.

mod cached_content_startup_tests;
mod concurrency_regression_tests;
mod contact_crud_wrapper_contract_tests;
mod contact_lifecycle_tests;
mod deep_link_uri_tests;
mod earlier_build_storage_tests;
mod error_tests;
mod exchange_enum_roundtrip_tests;
mod ffi_boundary_tests;
mod keychain_unexpected_error_tests;
mod locale_code_binding_tests;
mod missed_background_run_tests;
mod mobile_contact_detail_tests;
mod mobile_contact_display_tests;
mod mobile_delivery_tests;
mod mobile_sync_tests;
mod mobile_visibility_propagation_tests;
mod mobile_visibility_resolve_tests;
mod platform_app_engine_device_link_listener_tests;
mod platform_app_engine_device_link_tests;
mod platform_app_engine_domain_command_tests;
mod platform_app_engine_emergency_broadcast_tests;
mod platform_app_engine_input_bound_tests;
mod platform_app_engine_keychain_open_tests;
mod platform_app_engine_link_responder_tests;
mod platform_app_engine_locked_start_tests;
mod platform_app_engine_mid_session_unlock_tests;
mod platform_app_engine_recovery_tests;
mod platform_app_engine_shred_reopen_tests;
mod platform_app_engine_shred_tests;
mod platform_app_engine_tests;
mod platform_app_engine_unlink_told_tests;
mod platform_app_engine_untrusted_tests;
mod policies_tests;
mod render_context_json_tests;
mod support;
mod system_locale_open_tests;
mod validation_tests;
