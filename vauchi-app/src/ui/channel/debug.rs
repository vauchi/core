// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::{BackupFormSnapshot, EngineOutput};

impl std::fmt::Debug for BackupFormSnapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BackupFormSnapshot")
            .field("restore_mode", &self.restore_mode)
            .field("restore_data_len", &self.restore_data.len())
            .field("password", &"<redacted>")
            .field("full_level", &self.full_level)
            .field("decoy_password", &"<redacted>")
            .field("biometric_opt_in", &self.biometric_opt_in)
            .finish()
    }
}

impl std::fmt::Debug for EngineOutput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::FingerprintVerify(a) => f.debug_tuple("FingerprintVerify").field(a).finish(),
            Self::Onboarding(d) => f.debug_tuple("Onboarding").field(d).finish(),
            Self::ContactEdit {
                display_name,
                personal_note,
            } => f
                .debug_struct("ContactEdit")
                .field("display_name_changed", &display_name.is_some())
                .field("personal_note_changed", &personal_note.is_some())
                .finish(),
            Self::Backup(s) => f.debug_tuple("Backup").field(s).finish(),
            Self::Lock { .. } => f.debug_struct("Lock").field("pin", &"<redacted>").finish(),
            Self::DeviceLinkPin { .. } => f
                .debug_struct("DeviceLinkPin")
                .field("pin", &"<redacted>")
                .finish(),
            Self::ExportPin { .. } => f
                .debug_struct("ExportPin")
                .field("pin", &"<redacted>")
                .finish(),
            Self::SessionPin { .. } => f
                .debug_struct("SessionPin")
                .field("pin", &"<redacted>")
                .finish(),
            Self::AwaitingUserPresence => f.write_str("AwaitingUserPresence"),
            Self::GdprExportEncrypted { .. } => f
                .debug_struct("GdprExportEncrypted")
                .field("password", &"<redacted>")
                .finish(),
            Self::GlancePeerCode { data } => f
                .debug_struct("GlancePeerCode")
                .field("len", &data.len())
                .finish(),
            Self::ContactVisibility { toggles } => f
                .debug_struct("ContactVisibility")
                .field("toggles", toggles)
                .finish(),
            Self::Gdpr(c) => f.debug_tuple("Gdpr").field(c).finish(),
            Self::Form(i) => f.debug_tuple("Form").field(i).finish(),
            Self::ChangePassword { .. } => f
                .debug_struct("ChangePassword")
                .field("current", &"<redacted>")
                .field("new", &"<redacted>")
                .finish(),
            Self::DuressPin(s) => f.debug_tuple("DuressPin").field(s).finish(),
            Self::DeviceManagement {
                confirmed_revoke_index,
                confirmed_revoke_prefix,
                remove_this_device,
            } => f
                .debug_struct("DeviceManagement")
                .field("confirmed_revoke_index", confirmed_revoke_index)
                .field("confirmed_revoke_prefix", confirmed_revoke_prefix)
                .field("remove_this_device", remove_this_device)
                .finish(),
            Self::AvatarEditor { removed, avatar } => f
                .debug_struct("AvatarEditor")
                .field("removed", removed)
                .field("avatar_len", &avatar.as_ref().map(|a| a.len()))
                .finish(),
            Self::DeviceReplacement(o) => f.debug_tuple("DeviceReplacement").field(o).finish(),
            Self::DeepLinkConsent { granted } => f
                .debug_struct("DeepLinkConsent")
                .field("granted", granted)
                .finish(),
            Self::MultiStageExchange {
                hover_mode,
                reconnect_answer,
            } => f
                .debug_struct("MultiStageExchange")
                .field("hover_mode", hover_mode)
                .field("reconnect_answer", reconnect_answer)
                .finish(),
            Self::Recovery {
                old_key_input,
                voucher_input,
                restore_passphrase,
                new_passphrase,
                restore_same_identity,
            } => f
                .debug_struct("Recovery")
                .field("restore_same_identity", restore_same_identity)
                .field("old_key_input_len", &old_key_input.len())
                .field(
                    "voucher_input_len",
                    &voucher_input.as_ref().map(String::len),
                )
                .field(
                    "restore_passphrase_len",
                    &restore_passphrase.as_ref().map(String::len),
                )
                .field(
                    "new_passphrase_len",
                    &new_passphrase.as_ref().map(|(new, _)| new.len()),
                )
                .finish(),
            Self::RecoveryHelp { claim_input } => f
                .debug_struct("RecoveryHelp")
                .field("claim_input_len", &claim_input.len())
                .finish(),
            Self::GuardianHealth {
                selected_ids,
                challenge_input,
                sas_input,
                release_input,
                identity_id_input,
                display_name_input,
            } => f
                .debug_struct("GuardianHealth")
                .field("selected_count", &selected_ids.len())
                .field("challenge_len", &challenge_input.as_ref().map(String::len))
                .field("sas_len", &sas_input.as_ref().map(String::len))
                .field("release_len", &release_input.as_ref().map(String::len))
                .field(
                    "identity_id_len",
                    &identity_id_input.as_ref().map(String::len),
                )
                .field(
                    "display_name_len",
                    &display_name_input.as_ref().map(String::len),
                )
                .finish(),
            Self::GuidedOnboardingOffers(inputs) => f
                .debug_tuple("GuidedOnboardingOffers")
                .field(&inputs.each_ref().map(|input| input.len()))
                .finish(),
            Self::RootDeviceJoin(output) => f
                .debug_struct("RootDeviceJoin")
                .field("challenge_len", &output.challenge_input.len())
                .field("sas_len", &output.sas_input.len())
                .field("words_len", &output.root_words.len())
                .field("offer_len", &output.offer_input.len())
                .field("response_len", &output.response_input.len())
                .finish(),
            Self::GuardianEnrollment(output) => f
                .debug_struct("GuardianEnrollment")
                .field("ceremony_len", &output.ceremony_input.len())
                .field("response_len", &output.response_input.len())
                .field("sas_len", &output.sas_input.len())
                .finish(),
            Self::DecoyContacts {
                new_name,
                pending_delete_id,
            } => f
                .debug_struct("DecoyContacts")
                .field("new_name", new_name)
                .field("pending_delete_id", pending_delete_id)
                .finish(),
            Self::EmergencyBroadcast {
                trusted_contact_ids,
                message,
                include_location,
            } => f
                .debug_struct("EmergencyBroadcast")
                .field("trusted_contacts", &trusted_contact_ids.len())
                .field("message_chars", &message.chars().count())
                .field("include_location", include_location)
                .finish(),
            Self::Tags { pending_delete_id } => f
                .debug_struct("Tags")
                .field("pending_delete_id", pending_delete_id)
                .finish(),
            Self::Places { pending_delete_id } => f
                .debug_struct("Places")
                .field("pending_delete_id", pending_delete_id)
                .finish(),
            Self::TagPromotion { selected_field_ids } => f
                .debug_struct("TagPromotion")
                .field("selected_field_ids", selected_field_ids)
                .finish(),
            Self::DuplicateDetection {
                selected_pair_index,
            } => f
                .debug_struct("DuplicateDetection")
                .field("selected_pair_index", selected_pair_index)
                .finish(),
            Self::MyInfoEntryDetail { label, groups, .. } => f
                .debug_struct("MyInfoEntryDetail")
                .field("label", label)
                .field("groups", &groups.len())
                .finish(),
            Self::ContactDetail {
                is_hidden,
                wipe_their_copy,
            } => f
                .debug_struct("ContactDetail")
                .field("is_hidden", is_hidden)
                .field("wipe_their_copy", wipe_their_copy)
                .finish(),
            Self::ContactList {
                query,
                any_facet,
                facets,
            } => f
                .debug_struct("ContactList")
                .field("query", query)
                .field("any_facet", any_facet)
                .field("facets", facets)
                .finish(),
        }
    }
}
