// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Social-recovery intercepts: create claim, verify claim, create voucher.
//! Split out of `intercept.rs` (cohesion). These wrap the crypto-bearing
//! `Vauchi` recovery API (ADR-002 — logic unchanged, moved verbatim).
//! `impl AppEngine` methods, dispatched from `dispatch.rs`.

use super::super::AppEngine;
use crate::ui::action::ActionResult;

/// A scanned hand-back: the share and the attempt token, base64 and joined by
/// a dot. Bounded before decoding because the camera's bytes are untrusted.
fn parse_scanned_hand_back(scanned: &str) -> Option<(Vec<u8>, [u8; 32])> {
    use base64::Engine as _;
    const MAX_SCANNED_BYTES: usize = 4096;
    if scanned.len() > MAX_SCANNED_BYTES {
        return None;
    }
    let codec = base64::engine::general_purpose::STANDARD;
    let (share, token) = scanned.trim().split_once('.')?;
    let share = codec.decode(share).ok()?;
    let token = codec.decode(token).ok()?.try_into().ok()?;
    Some((share, token))
}

impl AppEngine {
    /// Intercept the "create_claim" action on the Recovery screen
    /// (EnterOldKey step).
    ///
    /// Reads the engine's `old_key_input` (a hex-encoded public key),
    /// starts identity-free recovery or uses the existing identity's claim,
    /// then either
    /// advances the engine to ShowGeneratedClaim (success) or attaches
    /// a validation error to the input (failure). Returns `UpdateScreen`
    /// so the rendered screen reflects the new engine state.
    pub(in crate::ui::app_engine) fn intercept_create_claim_action(
        &mut self,
    ) -> Option<ActionResult> {
        let old_key = match self.engine.engine_output() {
            Some(crate::ui::EngineOutput::Recovery { old_key_input, .. }) => {
                old_key_input.trim().to_string()
            }
            _ => return None,
        };

        let result = if self.vauchi.has_identity() {
            self.vauchi.create_recovery_claim_hex_b64(&old_key)
        } else {
            self.vauchi.begin_recovery(&old_key)
        };

        let update = match result {
            Ok(claim_b64) => crate::ui::RecoveryUpdate::ClaimGenerated(claim_b64),
            Err(e) => crate::ui::RecoveryUpdate::ClaimCreateError(format!("{e}")),
        };
        self.engine
            .apply_update(crate::ui::EngineUpdate::Recovery(update))
            .then(|| ActionResult::UpdateScreen(self.engine.current_screen()))
    }

    /// A refusal looks the same for every cause (A11), so the alert says only
    /// that nothing can be handed back.
    pub(in crate::ui::app_engine) fn intercept_hand_back_action(&mut self) -> ActionResult {
        use base64::Engine as _;
        let claim_input = match self.engine.engine_output() {
            Some(crate::ui::EngineOutput::RecoveryHelp { claim_input }) => {
                claim_input.trim().to_string()
            }
            _ => String::new(),
        };
        match self.vauchi.hand_back_in_person(&claim_input) {
            Ok(hand_back) => {
                let codec = base64::engine::general_purpose::STANDARD;
                let Some(token) = self.begin_hand_back_link(hand_back.backup_pieces()) else {
                    return ActionResult::ShowAlert {
                        title: self.t("recovery.hand_back_title"),
                        message: self.t("recovery.hand_back_refused"),
                    };
                };
                let share = format!(
                    "{}.{}",
                    codec.encode(hand_back.share()),
                    codec.encode(token)
                );
                self.engine
                    .apply_update(crate::ui::EngineUpdate::RecoveryHelp(
                        crate::ui::RecoveryHelpUpdate::HandBackReady(share),
                    ));
                ActionResult::UpdateScreen(self.engine.current_screen())
            }
            Err(_) => ActionResult::ShowAlert {
                title: self.t("recovery.hand_back_title"),
                message: self.t("recovery.hand_back_refused"),
            },
        }
    }

    /// Takes a guardian's share scanned on the identity-free phone. Bytes
    /// from the camera are untrusted: `take_hand_back` parses and opens them
    /// or refuses, and a refusal changes nothing.
    pub(in crate::ui::app_engine) fn intercept_take_hand_back(
        &mut self,
        scanned: &str,
    ) -> ActionResult {
        let Some((share, token)) = parse_scanned_hand_back(scanned) else {
            return self.share_refused();
        };
        let Ok(share_taken) = self.vauchi.take_hand_back(&share) else {
            return self.share_refused();
        };
        let backup_hash = vauchi_core::sync::guardian_piece::HandBackShare::decode(&share)
            .map(|decoded| decoded.backup_hash());
        let whole = backup_hash.as_ref().is_ok_and(|hash| {
            self.vauchi
                .storage()
                .recovery()
                .backup_piece_progress(hash)
                .ok()
                .flatten()
                .is_some_and(|(received, count)| received >= count)
        });
        if whole {
            self.offer_restore_when_ready();
        } else if let Ok(hash) = backup_hash {
            self.begin_share_link(&token, hash);
        }
        let taken = Some(share_taken);
        match taken {
            Some(1) => ActionResult::ShowToast {
                message: self.t("recovery.restore_handed_back_one"),
                undo_action_id: None,
                undo_label: None,
            },
            Some(count) => ActionResult::ShowToast {
                message: crate::i18n::get_string_with_args(
                    self.render_context.resolved_locale(),
                    "recovery.restore_handed_back",
                    &[("count", &count.to_string())],
                ),
                undo_action_id: None,
                undo_label: None,
            },
            None => self.share_refused(),
        }
    }

    fn share_refused(&self) -> ActionResult {
        ActionResult::ShowAlert {
            title: self.t("recovery.hand_back_title"),
            message: self.t("recovery.hand_back_share_refused"),
        }
    }

    /// Renewal is the one act that extends a claim's lifetime, so a refusal
    /// is shown rather than falling back to the expired claim.
    pub(in crate::ui::app_engine) fn intercept_renew_claim_action(&mut self) -> ActionResult {
        let update = match self.vauchi.renew_pending_recovery_claim() {
            Ok(claim_b64) => crate::ui::RecoveryUpdate::ClaimGenerated(claim_b64),
            Err(_) => crate::ui::RecoveryUpdate::ClaimRenewalFailed,
        };
        self.engine
            .apply_update(crate::ui::EngineUpdate::Recovery(update));
        ActionResult::UpdateScreen(self.engine.current_screen())
    }

    /// Intercept the "verify_claim" action on the RecoveryHelp screen.
    ///
    /// Reads the user-pasted claim payload from the engine, base64-decodes
    /// and parses it via `RecoveryClaim::from_bytes`, then either advances
    /// the engine to the ConfirmVoucher step (success) or attaches a
    /// validation error to the input (failure). Returns `UpdateScreen` so
    /// the rendered screen reflects the new engine state.
    pub(in crate::ui::app_engine) fn intercept_verify_claim_action(
        &mut self,
    ) -> Option<ActionResult> {
        let claim_input = match self.engine.engine_output() {
            Some(crate::ui::EngineOutput::RecoveryHelp { claim_input }) => {
                claim_input.trim().to_string()
            }
            _ => return None,
        };

        let parse_result = self.vauchi.parse_recovery_claim_b64(&claim_input);

        let update = match parse_result
            .and_then(|claim| Ok((self.vauchi.recovery_claim_contact(&claim)?, claim)))
        {
            Ok((contact, claim)) => crate::ui::RecoveryHelpUpdate::ParsedClaim(
                crate::ui::recovery_help::ParsedClaimSummary {
                    contact_name: contact.display_name().to_string(),
                    old_pk_hex: hex::encode::<&[u8]>(claim.old_pk().as_ref()),
                    new_pk_hex: hex::encode::<&[u8]>(claim.new_pk().as_ref()),
                    is_expired: claim.is_expired(self.vauchi.clock().unix_seconds()),
                    keeps_backup: self.vauchi.keeps_backup_of(&claim).unwrap_or(false),
                },
            ),
            Err(vauchi_core::VauchiError::ContactNotFound(_)) => {
                crate::ui::RecoveryHelpUpdate::ClaimParseError(
                    self.t("recovery.claim_not_a_contact"),
                )
            }
            Err(e) => crate::ui::RecoveryHelpUpdate::ClaimParseError(format!("Invalid claim: {e}")),
        };
        self.engine
            .apply_update(crate::ui::EngineUpdate::RecoveryHelp(update))
            .then(|| ActionResult::UpdateScreen(self.engine.current_screen()))
    }

    /// Intercept the "create_voucher" action on the RecoveryHelp screen.
    ///
    /// Re-decodes the claim from the engine input and signs a voucher with
    /// the local identity's signing keypair via
    /// `Vauchi::create_voucher_from_claim_b64` (mirrors the existing
    /// mobile platform `create_recovery_voucher` flow — no guardian
    /// token, no relay round-trip). Stores the base64 voucher payload on
    /// the engine so the ShowVoucher screen can render it for the user
    /// to share.
    pub(in crate::ui::app_engine) fn intercept_create_voucher_action(
        &mut self,
    ) -> Option<ActionResult> {
        let claim_input = match self.engine.engine_output() {
            Some(crate::ui::EngineOutput::RecoveryHelp { claim_input }) => {
                claim_input.trim().to_string()
            }
            _ => return None,
        };

        match self.vauchi.create_voucher_from_claim_b64(&claim_input) {
            Ok(voucher_b64) => self
                .engine
                .apply_update(crate::ui::EngineUpdate::RecoveryHelp(
                    crate::ui::RecoveryHelpUpdate::VoucherData(voucher_b64),
                ))
                .then(|| ActionResult::UpdateScreen(self.engine.current_screen())),
            Err(e) => Some(ActionResult::ShowAlert {
                title: self.t("recovery_help.voucher_error_title"),
                message: format!("{e}"),
            }),
        }
    }

    /// Intercept "add_voucher" on the Recovery screen (CollectVouchers
    /// step): takes the pasted voucher into the stored proof through
    /// `Vauchi::add_recovery_voucher_b64`, whose checks decide (other
    /// claim, self-vouching, signature, duplicate signer), and shows the
    /// proof's signers or why the voucher was refused (private#877).
    pub(in crate::ui::app_engine) fn intercept_add_voucher_action(
        &mut self,
    ) -> Option<ActionResult> {
        let voucher = match self.engine.engine_output() {
            Some(crate::ui::EngineOutput::Recovery {
                voucher_input: Some(voucher),
                ..
            }) => voucher,
            _ => return None,
        };

        let update = match self.vauchi.add_recovery_voucher_b64(&voucher) {
            Ok(progress) => vouchers_collected(&progress),
            Err(_) => {
                crate::ui::RecoveryUpdate::VoucherRefused(self.t("recovery.voucher_not_accepted"))
            }
        };
        self.engine
            .apply_update(crate::ui::EngineUpdate::Recovery(update))
            .then(|| ActionResult::UpdateScreen(self.engine.current_screen()))
    }

    /// Intercept "submit_proof" on the Recovery screen (CollectVouchers
    /// step): uploads the proof to the relay, and shows Complete only once
    /// the relay took it. Until private#877 the engine showed Complete
    /// and nothing was sent.
    pub(in crate::ui::app_engine) fn intercept_submit_proof_action(
        &mut self,
    ) -> Option<ActionResult> {
        if !matches!(
            self.engine.engine_output(),
            Some(crate::ui::EngineOutput::Recovery {
                voucher_input: Some(_),
                ..
            })
        ) {
            return None;
        }

        #[cfg(feature = "network-http")]
        let uploaded = self.vauchi.upload_recovery_proof();
        // Without a relay transport there is nowhere to send the proof.
        #[cfg(not(feature = "network-http"))]
        let uploaded: Result<(), ()> = Err(());
        match uploaded {
            Ok(()) => self
                .engine
                .apply_update(crate::ui::EngineUpdate::Recovery(
                    crate::ui::RecoveryUpdate::ProofSubmitted,
                ))
                .then(|| ActionResult::UpdateScreen(self.engine.current_screen())),
            Err(_) => Some(ActionResult::ShowAlert {
                title: self.t("error.title"),
                message: self.t("recovery.proof_upload_failed"),
            }),
        }
    }
}

impl AppEngine {
    /// Intercept saving or removing the owner's recovery passphrase on
    /// the Recovery screen (D16): the two entries must match, and Core
    /// judges the strength and sends the guardians a new backup.
    pub(in crate::ui::app_engine) fn intercept_passphrase_action(
        &mut self,
        remove: bool,
    ) -> Option<ActionResult> {
        let Some(crate::ui::EngineOutput::Recovery {
            new_passphrase: Some((new, confirm)),
            ..
        }) = self.engine.engine_output()
        else {
            return None;
        };
        let update = if remove {
            match self.vauchi.clear_recovery_passphrase() {
                Ok(()) => crate::ui::RecoveryUpdate::PassphraseSet(false),
                Err(_) => crate::ui::RecoveryUpdate::PassphraseRefused(
                    self.t("recovery.passphrase_not_saved"),
                ),
            }
        } else if new != confirm {
            crate::ui::RecoveryUpdate::PassphraseRefused(self.t("recovery.passphrase_mismatch"))
        } else {
            match self.vauchi.set_recovery_passphrase(&new) {
                Ok(()) => crate::ui::RecoveryUpdate::PassphraseSet(true),
                Err(_) => {
                    crate::ui::RecoveryUpdate::PassphraseRefused(self.t("recovery.passphrase_weak"))
                }
            }
        };
        self.engine
            .apply_update(crate::ui::EngineUpdate::Recovery(update))
            .then(|| ActionResult::UpdateScreen(self.engine.current_screen()))
    }

    /// Intercept "restore_now" on the Recovery screen's restore step:
    /// restores what the guardians handed back (vauchi/private#796, step
    /// 3b), with the typed passphrase when the backup needs one.
    pub(in crate::ui::app_engine) fn intercept_restore_action(&mut self) -> Option<ActionResult> {
        let Some(crate::ui::EngineOutput::Recovery {
            restore_passphrase: Some(passphrase),
            restore_same_identity,
            ..
        }) = self.engine.engine_output()
        else {
            return None;
        };
        let passphrase = (!passphrase.is_empty()).then_some(passphrase);
        let restored = if restore_same_identity {
            self.vauchi
                .restore_identity_from_hand_backs(passphrase.as_deref())
        } else {
            self.vauchi
                .restore_from_returned_backups(passphrase.as_deref())
        };
        let update = match restored {
            Ok(count) => crate::ui::RecoveryUpdate::Restored(count),
            Err(_) => crate::ui::RecoveryUpdate::RestoreRefused(self.t("recovery.restore_refused")),
        };
        self.engine
            .apply_update(crate::ui::EngineUpdate::Recovery(update))
            .then(|| ActionResult::UpdateScreen(self.engine.current_screen()))
    }

    /// Intercept confirming 3 selected guardians on `AppScreen::GuardianHealth`
    /// and persist the ADR-089 2-of-3 local guardian slots to storage.
    pub(in crate::ui::app_engine) fn intercept_guardian_designate_action(
        &mut self,
    ) -> Option<ActionResult> {
        let selected_ids = match self.engine.engine_output() {
            Some(crate::ui::EngineOutput::GuardianHealth { selected_ids, .. }) => selected_ids,
            _ => return None,
        };
        if selected_ids.len() != 3 {
            return Some(ActionResult::ShowAlert {
                title: crate::i18n::get_string(
                    self.render_context.resolved_locale(),
                    "guardian_recovery.alert.recovery_title",
                ),
                message: crate::i18n::get_string(
                    self.render_context.resolved_locale(),
                    "guardian_recovery.alert.choose_three_contacts",
                ),
            });
        }
        let ceremony_id: [u8; 16] = vauchi_core::crypto::random_bytes();
        let refs = [
            selected_ids[0].as_str(),
            selected_ids[1].as_str(),
            selected_ids[2].as_str(),
        ];
        match self
            .vauchi
            .designate_root_delegated_guardians(ceremony_id, refs)
        {
            Ok(summary) => {
                self.engine
                    .apply_update(crate::ui::EngineUpdate::GuardianHealth(
                        crate::ui::GuardianHealthUpdate::Summary(summary),
                    ));
                Some(ActionResult::UpdateScreen(self.engine.current_screen()))
            }
            Err(_) => Some(ActionResult::ShowAlert {
                title: crate::i18n::get_string(
                    self.render_context.resolved_locale(),
                    "guardian_recovery.alert.recovery_title",
                ),
                message: crate::i18n::get_string(
                    self.render_context.resolved_locale(),
                    "guardian_recovery.alert.designate_failed",
                ),
            }),
        }
    }

    /// Intercept per-guardian local delivery, local in-person verification, or
    /// availability toggles on `AppScreen::GuardianHealth`.
    pub(in crate::ui::app_engine) fn intercept_guardian_slot_action(
        &mut self,
        item_id: &str,
    ) -> Option<ActionResult> {
        let (verb, contact_id) = item_id.split_once(':')?;
        let summary = self.vauchi.guardian_health_summary().ok()?;
        let ceremony_id = summary
            .slots
            .iter()
            .find(|s| s.contact_id == contact_id)
            .map(|s| s.ceremony_id)?;

        let result = match verb {
            "deliver" => self
                .vauchi
                .record_guardian_local_delivery(contact_id, ceremony_id),
            "verify" => self
                .vauchi
                .record_guardian_local_verification(contact_id, ceremony_id),
            "mark_unavailable" => self.vauchi.mark_guardian_unavailable(contact_id, true),
            "mark_available" => self.vauchi.mark_guardian_unavailable(contact_id, false),
            _ => return None,
        };

        match result {
            Ok(updated) => {
                self.engine
                    .apply_update(crate::ui::EngineUpdate::GuardianHealth(
                        crate::ui::GuardianHealthUpdate::Summary(updated),
                    ));
                Some(ActionResult::UpdateScreen(self.engine.current_screen()))
            }
            Err(_) => Some(ActionResult::ShowAlert {
                title: crate::i18n::get_string(
                    self.render_context.resolved_locale(),
                    "guardian_recovery.alert.recovery_title",
                ),
                message: crate::i18n::get_string(
                    self.render_context.resolved_locale(),
                    "guardian_recovery.alert.update_status_failed",
                ),
            }),
        }
    }

    /// Intercept per-contact pending-recovery acceptance or deferral on
    /// `AppScreen::GuardianHealth` (ADR-089 Slice 8).
    pub(in crate::ui::app_engine) fn intercept_guardian_pending_recovery_action(
        &mut self,
        item_id: &str,
    ) -> Option<ActionResult> {
        let (verb, contact_id) = item_id.split_once(':')?;
        let result = match verb {
            "accept_recovery" => self.vauchi.mark_contact_recovery_accepted(contact_id),
            "defer_recovery" => self.vauchi.defer_contact_recovery(contact_id),
            _ => return None,
        };
        match result {
            Ok(pending) => {
                self.engine
                    .apply_update(crate::ui::EngineUpdate::GuardianHealth(
                        crate::ui::GuardianHealthUpdate::PendingRecovery(pending),
                    ));
                Some(ActionResult::UpdateScreen(self.engine.current_screen()))
            }
            Err(_) => Some(ActionResult::ShowAlert {
                title: crate::i18n::get_string(
                    self.render_context.resolved_locale(),
                    "guardian_recovery.alert.recovery_title",
                ),
                message: crate::i18n::get_string(
                    self.render_context.resolved_locale(),
                    "guardian_recovery.alert.update_pending_failed",
                ),
            }),
        }
    }

    /// Reconciles a restored-backup uncertain root-delegated contact pin
    /// after in-person verification.
    pub(in crate::ui::app_engine) fn intercept_guardian_uncertain_pin_action(
        &mut self,
        item_id: &str,
    ) -> Option<ActionResult> {
        let contact_id = item_id.strip_prefix("reconcile_in_person:")?;
        match self
            .vauchi
            .reconcile_contact_root_delegated_pin_in_person(contact_id)
        {
            Ok(()) => {
                let remaining =
                    super::super::screens_security::load_uncertain_root_delegated_contacts(
                        &self.vauchi,
                    );
                self.engine
                    .apply_update(crate::ui::EngineUpdate::GuardianHealth(
                        crate::ui::GuardianHealthUpdate::UncertainContacts(remaining),
                    ));
                Some(ActionResult::UpdateScreen(self.engine.current_screen()))
            }
            Err(_) => Some(ActionResult::ShowAlert {
                title: crate::i18n::get_string(
                    self.render_context.resolved_locale(),
                    "guardian_recovery.alert.recovery_title",
                ),
                message: crate::i18n::get_string(
                    self.render_context.resolved_locale(),
                    "guardian_recovery.alert.reconcile_failed",
                ),
            }),
        }
    }

    /// Clean-device step 1: starts an unverified ADR-089 recovery challenge
    /// with bound 6-digit SAS and stores the ephemeral session in memory.
    pub(in crate::ui::app_engine) fn intercept_guardian_start_recovery_action(
        &mut self,
    ) -> ActionResult {
        use base64::Engine as _;
        const CHALLENGE_TTL_SECS: u64 = 900;
        let Ok(session) = self
            .vauchi
            .start_guardian_recovery_challenge(CHALLENGE_TTL_SECS)
        else {
            return ActionResult::ShowAlert {
                title: crate::i18n::get_string(
                    self.render_context.resolved_locale(),
                    "guardian_recovery.alert.recovery_title",
                ),
                message: crate::i18n::get_string(
                    self.render_context.resolved_locale(),
                    "guardian_recovery.alert.start_failed",
                ),
            };
        };
        let Ok(bytes) = session.challenge().to_bytes() else {
            return ActionResult::ShowAlert {
                title: crate::i18n::get_string(
                    self.render_context.resolved_locale(),
                    "guardian_recovery.alert.recovery_title",
                ),
                message: crate::i18n::get_string(
                    self.render_context.resolved_locale(),
                    "guardian_recovery.alert.encode_challenge_failed",
                ),
            };
        };
        let challenge_b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
        let sas = session.sas().to_string();
        self.guardian_recovery_session = Some(session);
        self.guardian_recovery_releases.clear();
        self.engine
            .apply_update(crate::ui::EngineUpdate::GuardianHealth(
                crate::ui::GuardianHealthUpdate::ChallengeStarted { challenge_b64, sas },
            ));
        ActionResult::UpdateScreen(self.engine.current_screen())
    }

    /// Clean-device step 2: parses and deduplicates a local base64
    /// `GuardianShareRelease` bound to the active recovery challenge.
    pub(in crate::ui::app_engine) fn intercept_guardian_add_release_action(
        &mut self,
    ) -> Option<ActionResult> {
        use base64::Engine as _;
        const MAX_RELEASE_B64_LEN: usize = 4096;
        let release_input = match self.engine.engine_output() {
            Some(crate::ui::EngineOutput::GuardianHealth {
                release_input: Some(s),
                ..
            }) => s,
            _ => return None,
        };
        let trimmed = release_input.trim();
        let reject = |this: &mut Self, msg: &str| {
            this.engine
                .apply_update(crate::ui::EngineUpdate::GuardianHealth(
                    crate::ui::GuardianHealthUpdate::ReleaseRejected(msg.to_string()),
                ));
            Some(ActionResult::UpdateScreen(this.engine.current_screen()))
        };
        if trimmed.is_empty() || trimmed.len() > MAX_RELEASE_B64_LEN {
            return reject(self, "Invalid guardian share release payload.");
        }
        let Some(session) = &self.guardian_recovery_session else {
            return reject(self, "No active recovery challenge.");
        };
        let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(trimmed) else {
            return reject(self, "Could not decode guardian share release.");
        };
        let Ok(release) =
            vauchi_core::recovery::root_delegated_wire::GuardianShareRelease::from_bytes(&bytes)
        else {
            return reject(self, "Malformed guardian share release.");
        };
        if release.challenge_id != session.challenge().challenge_id {
            return reject(
                self,
                "Share release does not match this recovery challenge.",
            );
        }
        if self
            .guardian_recovery_releases
            .iter()
            .any(|r| r.ceremony_id == release.ceremony_id && r.share_index == release.share_index)
        {
            return reject(self, "This guardian share release was already added.");
        }
        if self.guardian_recovery_releases.len() >= 3 {
            return reject(self, "At most 3 guardian share releases can be collected.");
        }
        self.guardian_recovery_releases.push(release);
        let count = self.guardian_recovery_releases.len();
        self.engine
            .apply_update(crate::ui::EngineUpdate::GuardianHealth(
                crate::ui::GuardianHealthUpdate::ReleaseCollected { count },
            ));
        Some(ActionResult::UpdateScreen(self.engine.current_screen()))
    }

    /// Guardian-side step: verifies the in-person 6-digit SAS against the
    /// owner's challenge and seals the guardian's kept share for local QR return.
    pub(in crate::ui::app_engine) fn intercept_guardian_approve_release_action(
        &mut self,
    ) -> Option<ActionResult> {
        use base64::Engine as _;
        const MAX_CHALLENGE_B64_LEN: usize = 8192;
        let (challenge_input, sas_input) = match self.engine.engine_output() {
            Some(crate::ui::EngineOutput::GuardianHealth {
                challenge_input: Some(c),
                sas_input: Some(s),
                ..
            }) => (c, s),
            _ => return None,
        };
        let reject = |this: &mut Self, msg: &str| {
            this.engine
                .apply_update(crate::ui::EngineUpdate::GuardianHealth(
                    crate::ui::GuardianHealthUpdate::ApprovalRejected(msg.to_string()),
                ));
            Some(ActionResult::UpdateScreen(this.engine.current_screen()))
        };
        let trimmed_challenge = challenge_input.trim();
        let trimmed_sas = sas_input.trim();
        if trimmed_challenge.is_empty() || trimmed_challenge.len() > MAX_CHALLENGE_B64_LEN {
            return reject(self, "Invalid recovery challenge.");
        }
        let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(trimmed_challenge) else {
            return reject(self, "Could not decode recovery challenge.");
        };
        let Ok(challenge) =
            vauchi_core::recovery::root_delegated_wire::RootRecoveryChallenge::from_bytes(&bytes)
        else {
            return reject(self, "Malformed recovery challenge.");
        };
        let Ok(ceremony_ids) = self
            .vauchi
            .storage()
            .root_delegated_guardians()
            .list_kept_ceremony_ids()
        else {
            return reject(self, "Could not read kept guardian shares.");
        };
        let Some(ceremony_id) = ceremony_ids.first() else {
            return reject(self, "No guardian share is stored on this device.");
        };
        match self
            .vauchi
            .approve_and_release_guardian_share(ceremony_id, &challenge, trimmed_sas)
        {
            Ok(release) => match release.to_bytes() {
                Ok(out) => {
                    let b64 = base64::engine::general_purpose::STANDARD.encode(out);
                    self.engine
                        .apply_update(crate::ui::EngineUpdate::GuardianHealth(
                            crate::ui::GuardianHealthUpdate::ReleaseApproved(b64),
                        ));
                    Some(ActionResult::UpdateScreen(self.engine.current_screen()))
                }
                Err(_) => reject(self, "Could not encode guardian share release."),
            },
            Err(_) => reject(
                self,
                "Verification failed: check the 6-digit code and challenge expiry.",
            ),
        }
    }

    /// Clean-device step 3: reconstructs `E` from the 2 or 3 collected
    /// [`GuardianShareRelease`]s via `C(k, 2)` pair search, rotates `(R, E)`
    /// atomically into `(R', E')`, persists clean ordinary keys, and emits the
    /// signed [`EmergencyRotationCertificate`] QR.
    pub(in crate::ui::app_engine) fn intercept_guardian_complete_rotation_action(
        &mut self,
    ) -> Option<ActionResult> {
        use base64::Engine as _;
        let (identity_id_input, display_name_input) = match self.engine.engine_output() {
            Some(crate::ui::EngineOutput::GuardianHealth {
                identity_id_input: Some(id),
                display_name_input: Some(name),
                ..
            }) => (id, name),
            _ => return None,
        };
        let reject = |this: &mut Self, msg: &str| {
            this.engine
                .apply_update(crate::ui::EngineUpdate::GuardianHealth(
                    crate::ui::GuardianHealthUpdate::ReleaseRejected(msg.to_string()),
                ));
            Some(ActionResult::UpdateScreen(this.engine.current_screen()))
        };
        let trimmed_id = identity_id_input.trim();
        let trimmed_name = display_name_input.trim();
        if trimmed_id.len() != 64 || trimmed_name.is_empty() {
            return reject(
                self,
                "Enter a 64-character hex identity ID and a display name.",
            );
        }
        let Ok(id_bytes) = hex::decode(trimmed_id) else {
            return reject(self, "Identity ID must be valid hex.");
        };
        let Ok(identity_id): Result<[u8; 32], _> = id_bytes.try_into() else {
            return reject(self, "Identity ID must be 32 bytes.");
        };
        if self.guardian_recovery_releases.len() < 2 {
            return reject(self, "At least 2 guardian share releases are required.");
        }
        let Some(session) = self.guardian_recovery_session.take() else {
            return reject(self, "No active recovery challenge.");
        };
        let releases = std::mem::take(&mut self.guardian_recovery_releases);
        let highest_known_gen = self
            .vauchi
            .own_root_delegated_state()
            .ok()
            .flatten()
            .map_or(0, |s| s.root_generation());
        match self.vauchi.complete_guardian_emergency_rotation(
            session,
            identity_id,
            None,
            highest_known_gen,
            &[],
            Vec::new(),
            &releases,
            trimmed_name,
        ) {
            Ok(result) => {
                let Ok(cert_bytes) = result.rotation_cert().to_bytes() else {
                    return reject(self, "Could not encode emergency rotation certificate.");
                };
                let rotation_cert_b64 =
                    base64::engine::general_purpose::STANDARD.encode(cert_bytes);
                let next_root_generation = result.next_root_generation();
                let identity_fingerprint = result.paper_root().identity_fingerprint().to_string();
                self.guardian_rotation_result = Some(result);
                let summary = self.vauchi.guardian_health_summary().unwrap_or_else(|_| {
                    vauchi_core::recovery::root_delegated_guardians::GuardianHealthSummary {
                        overall_readiness:
                            vauchi_core::recovery::root_delegated_guardians::GuardianRecoveryReadiness::NotConfigured,
                        slots: Vec::new(),
                    }
                });
                self.engine
                    .apply_update(crate::ui::EngineUpdate::GuardianHealth(
                        crate::ui::GuardianHealthUpdate::RotationCompleted {
                            next_root_generation,
                            identity_fingerprint,
                            rotation_cert_b64,
                            summary,
                        },
                    ));
                Some(ActionResult::UpdateScreen(self.engine.current_screen()))
            }
            Err(_) => reject(
                self,
                "Emergency rotation failed: verify the guardian share releases.",
            ),
        }
    }
}

/// The first four groups of a key's fingerprint, in the format of
/// `Vauchi::own_fingerprint`: enough to tell helpers apart on screen.
/// The proof's signers and threshold, as the recovery screen lists them.
pub(in crate::ui::app_engine) fn vouchers_collected(
    progress: &vauchi_core::RecoveryProgress,
) -> crate::ui::RecoveryUpdate {
    crate::ui::RecoveryUpdate::VouchersCollected {
        signers: progress
            .vouchers
            .iter()
            .map(|voucher| short_fingerprint(voucher.voucher_pk().as_bytes()))
            .collect(),
        threshold: progress.threshold as usize,
    }
}

fn short_fingerprint(public_key: &[u8; 32]) -> String {
    hex::encode_upper(&public_key[..8])
        .as_bytes()
        .chunks(4)
        .map(|group| String::from_utf8_lossy(group).into_owned())
        .collect::<Vec<_>>()
        .join(" ")
}
