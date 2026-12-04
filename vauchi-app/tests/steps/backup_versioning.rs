// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

use cucumber::{given, then, when};
use vauchi_app::ui::{
    ActionResult, BackupLevel, BackupRecoveryEngine, Component, UserAction, WorkflowEngine,
};
use vauchi_core::Vauchi;
use vauchi_core::{Contact, ContactCard, ContactField, FieldType, ImportSource};
use vauchi_core_testkit::scenarios::full_backup::{
    AtomicImport, LegacyFullBackup, PASSWORD as FULL_BACKUP_PASSWORD, WeakPassword,
};
use vauchi_core_testkit::scenarios::identity_backup::IdentityBackupFile;

use crate::VauchiWorld;

const IDENTITY_BACKUP_PASSWORD: &str = "backup-test-pw";

pub fn backup_file(world: &VauchiWorld) -> IdentityBackupFile {
    IdentityBackupFile::from_hex(world.backup_data.as_ref().expect("a backup was made"))
}

fn password(world: &VauchiWorld) -> String {
    world
        .pending_password
        .clone()
        .unwrap_or_else(|| IDENTITY_BACKUP_PASSWORD.to_string())
}

fn seed(world: &VauchiWorld) -> [u8; 32] {
    *world.vauchi.identity().expect("identity").master_seed()
}

fn export_identity_backup(world: &mut VauchiWorld, password: &str) {
    let backup = world.vauchi.export_backup(password).unwrap();
    world.backup_data = Some(backup.into_bytes());
    world.pending_password = Some(password.to_string());
}

// ── Creating an identity backup ────────────────────────────────────────────

#[when(expr = "I create an identity backup with password {string}")]
fn create_identity_backup_with(world: &mut VauchiWorld, password: String) {
    export_identity_backup(world, &password);
}

#[when("I create an identity backup")]
fn create_identity_backup(world: &mut VauchiWorld) {
    export_identity_backup(world, IDENTITY_BACKUP_PASSWORD);
}

#[then("the backup should use format version 0x02")]
fn backup_uses_version_two(world: &mut VauchiWorld) {
    // The sentence names 0x02; since vauchi/private#1500 backups are
    // identity_backup::VERSION, so this step fails until the feature file
    // names it.
    backup_file(world).assert_version(0x02);
}

#[then("the key should be derived using Argon2id")]
fn key_derived_with_argon2id(world: &mut VauchiWorld) {
    backup_file(world).assert_key_derived_with_argon2id(&password(world));
}

#[then("the data should be encrypted with XChaCha20-Poly1305")]
fn data_encrypted_with_xchacha(world: &mut VauchiWorld) {
    backup_file(world).assert_encrypted_with_xchacha20poly1305(&password(world), &seed(world));
}

#[then("the backup should contain the encrypted master seed")]
fn backup_holds_the_encrypted_seed(world: &mut VauchiWorld) {
    let file = backup_file(world);
    file.assert_encrypted_with_xchacha20poly1305(&password(world), &seed(world));
    file.assert_master_seed_recovered(&password(world), world.vauchi.identity().unwrap());
}

#[then("all keypairs should be re-derivable from the seed")]
fn keypairs_rederive(world: &mut VauchiWorld) {
    backup_file(world)
        .assert_keypairs_rederive_from_the_seed(&password(world), world.vauchi.identity().unwrap());
}

#[then("no plaintext key material should appear in the backup file")]
fn no_plaintext_key_material(world: &mut VauchiWorld) {
    backup_file(world).assert_holds_no_plaintext_of(&seed(world));
}

// ── Corruption ─────────────────────────────────────────────────────────────

#[given("I have a valid v2 backup file")]
fn have_a_valid_v2_backup(world: &mut VauchiWorld) {
    export_identity_backup(world, IDENTITY_BACKUP_PASSWORD);
    backup_file(world).assert_restores_for(IDENTITY_BACKUP_PASSWORD);
}

#[when("the backup data is corrupted")]
fn corrupt_the_backup(world: &mut VauchiWorld) {
    let corrupted = backup_file(world).with_a_ciphertext_byte_flipped();
    world.backup_data = Some(corrupted.to_hex().into_bytes());
}

#[when("I try to restore it")]
fn try_to_restore_it(world: &mut VauchiWorld) {
    let mut target = Vauchi::in_memory().unwrap();
    let hex_backup = String::from_utf8(world.backup_data.clone().expect("a backup")).unwrap();
    world.last_result = target
        .import_backup(&hex_backup, &password(world))
        .map_err(|error| error.to_string());
    world.restore_target = Some(Box::new(target));
}

#[then("the AEAD authentication should fail")]
fn aead_authentication_fails(world: &mut VauchiWorld) {
    let corrupted = backup_file(world);
    corrupted.assert_authentication_fails_for(&password(world));
    let message = world.last_result.clone().expect_err("the restore failed");
    assert!(message.contains("RestoreFailed"), "{message}");
    corrupted
        .with_a_ciphertext_byte_flipped()
        .assert_restores_for(&password(world));
}

#[then("no partial data should be returned")]
fn no_partial_data_returned(world: &mut VauchiWorld) {
    let target = world.restore_target.as_ref().expect("a restore was tried");
    assert!(target.identity().is_none());
    assert!(target.own_card().unwrap().is_none());
    assert!(target.list_contacts().unwrap().is_empty());
}

// ── Legacy low-level full backup ───────────────────────────────────────────

fn contacts_and_labels(world: &mut VauchiWorld) {
    let bob = world.add_test_contact("Bob");
    let imported = Contact::from_import(
        "contact-dave".to_string(),
        ContactCard::new("Dave"),
        ImportSource::VcardFile,
        Some("uid-dave".into()),
        0,
    );
    world.vauchi.add_contact(imported).unwrap();
    world
        .vauchi
        .add_own_field(ContactField::new(
            FieldType::Email,
            "work",
            "alice@company.com",
            0,
        ))
        .unwrap();
    let family = world.vauchi.create_group("Family").unwrap();
    world
        .vauchi
        .add_contact_to_group(family.id(), &bob)
        .unwrap();
}

#[given("I have an existing identity with contacts and labels")]
fn identity_with_contacts_and_labels(world: &mut VauchiWorld) {
    contacts_and_labels(world);
}

#[given("I have an existing identity with contacts")]
fn identity_with_contacts(world: &mut VauchiWorld) {
    contacts_and_labels(world);
}

#[when("I create a legacy full backup with the low-level v3 API and a password")]
fn create_legacy_full_backup(world: &mut VauchiWorld) {
    world.legacy_backup = Some(Box::new(LegacyFullBackup::export_from(&world.vauchi)));
}

fn legacy(world: &VauchiWorld) -> &LegacyFullBackup {
    world
        .legacy_backup
        .as_ref()
        .expect("a legacy backup was made")
}

#[then("the backup should use format version 0x03")]
fn legacy_uses_version_three(world: &mut VauchiWorld) {
    legacy(world).assert_version(0x03);
}

#[then("it should include my identity and display name")]
fn legacy_holds_identity(world: &mut VauchiWorld) {
    legacy(world).assert_holds_identity_and_display_name();
}

#[then("it should include my contacts (imported and exchanged)")]
fn legacy_holds_contacts(world: &mut VauchiWorld) {
    legacy(world).assert_holds_imported_and_exchanged_contacts();
}

#[then("it should include my own contact card and labels")]
fn legacy_holds_card_and_labels(world: &mut VauchiWorld) {
    legacy(world).assert_holds_own_card_and_labels();
}

#[then("nothing should be readable without the password")]
fn legacy_unreadable_without_password(world: &mut VauchiWorld) {
    legacy(world).assert_unreadable_without_the_password();
}

// ── Weak password ──────────────────────────────────────────────────────────

#[when(expr = "I create a full backup with the password {string}")]
fn create_full_backup_with_weak_password(world: &mut VauchiWorld, weak: String) {
    world.weak_password = Some(WeakPassword::try_exports(
        &world.vauchi,
        &weak,
        FULL_BACKUP_PASSWORD,
    ));
}

#[then("the backup should be refused for the same weak password as an identity backup")]
fn refused_as_identity_backup_is(world: &mut VauchiWorld) {
    world
        .weak_password
        .as_ref()
        .expect("exports were tried")
        .assert_refused_as_the_identity_backup_refuses_it();
}

#[then("a full backup with a strong password should still be created")]
fn strong_password_still_exports(world: &mut VauchiWorld) {
    world
        .weak_password
        .as_ref()
        .expect("exports were tried")
        .assert_a_strong_password_still_exports();
}

// ── Atomic import ──────────────────────────────────────────────────────────

#[given("I have a fresh installation")]
fn have_a_fresh_installation(world: &mut VauchiWorld) {
    world.atomic_import = Some(Box::new(AtomicImport::on_a_fresh_install()));
}

#[when("a password full backup contains invalid state or cannot be committed")]
fn backup_that_cannot_land(world: &mut VauchiWorld) {
    world
        .atomic_import
        .as_mut()
        .expect("a fresh installation")
        .try_imports_that_cannot_land();
}

#[then("no restored identity, card, contacts or groups should remain")]
fn nothing_restored_remains(world: &mut VauchiWorld) {
    world
        .atomic_import
        .as_ref()
        .expect("a fresh installation")
        .assert_nothing_restored();
}

#[then("a later valid restore should succeed")]
fn later_valid_restore_succeeds(world: &mut VauchiWorld) {
    let import = world.atomic_import.as_mut().expect("a fresh installation");
    import.restore_the_valid_backup_later();
    import.assert_restored_whole();
}

// ── Restored install keeps exchanging ──────────────────────────────────────

#[given("two CLI installations have exchanged contacts")]
fn two_installations_exchanged(world: &mut VauchiWorld) {
    use vauchi_core_testkit::scenarios::restored_install::RestoredInstall;
    world.restored_install = Some(Box::new(RestoredInstall::exchanged(true)));
}

#[given("one has a password full backup with sharing choices")]
fn one_has_a_backup_with_sharing_choices(world: &mut VauchiWorld) {
    let install = world.restored_install.as_mut().expect("installs exchanged");
    install.share_old_values_and_keep_one_hidden();
    install.export_password_full_backup();
}

#[when("that installation is removed and restored from the backup")]
fn installation_removed_and_restored(world: &mut VauchiWorld) {
    world
        .restored_install
        .as_mut()
        .expect("installs exchanged")
        .remove_and_restore_alice();
}

#[when("both people update their contact cards without a new exchange")]
fn both_update_cards(world: &mut VauchiWorld) {
    world
        .restored_install
        .as_ref()
        .expect("installs exchanged")
        .both_update_their_cards_without_a_new_exchange();
}

#[then("both should receive the exact updated shared values")]
fn both_receive_updated_values(world: &mut VauchiWorld) {
    world
        .restored_install
        .as_ref()
        .expect("installs exchanged")
        .assert_both_received_the_updated_shared_values();
}

#[then("explicitly hidden fields should remain absent")]
fn hidden_fields_remain_absent(world: &mut VauchiWorld) {
    world
        .restored_install
        .as_ref()
        .expect("installs exchanged")
        .assert_hidden_fields_stayed_absent();
}

// ── Backup wizard level ────────────────────────────────────────────────────

fn level_offered(engine: &BackupRecoveryEngine) -> bool {
    engine
        .current_screen()
        .components
        .iter()
        .find_map(|component| match component {
            Component::ToggleList { id, items, .. } if id == "backup_level" => {
                Some(items[0].selected)
            }
            _ => None,
        })
        .expect("the wizard asks for the backup level")
}

fn toggle_level(engine: &mut BackupRecoveryEngine) {
    let result = engine.handle_action(UserAction::ItemToggled {
        component_id: "backup_level".into(),
        item_id: "level_toggle".into(),
    });
    assert!(
        matches!(result, ActionResult::UpdateScreen(_)),
        "{result:?}"
    );
}

#[given("I open the backup wizard without changing the level")]
fn open_backup_wizard(world: &mut VauchiWorld) {
    let mut engine = BackupRecoveryEngine::new(None, false, vauchi_app::i18n::Locale::ENGLISH);
    let result = engine.handle_action(UserAction::ListItemSelected {
        component_id: "backup_rows".into(),
        item_id: "create".into(),
    });
    assert!(matches!(result, ActionResult::NavigateTo(_)), "{result:?}");
    world.backup_engine = Some(Box::new(engine));
}

#[then("the full backup is the level offered")]
fn full_backup_is_offered(world: &mut VauchiWorld) {
    let engine = world.backup_engine.as_ref().expect("the wizard is open");
    assert_eq!(*engine.level(), BackupLevel::Full);
    assert!(level_offered(engine));
}

#[then("the identity-only backup is the opt-in alternative")]
fn identity_only_is_opt_in(world: &mut VauchiWorld) {
    let engine = world.backup_engine.as_mut().expect("the wizard is open");
    toggle_level(engine);
    assert_eq!(*engine.level(), BackupLevel::IdentityOnly);
    assert!(!level_offered(engine));
    toggle_level(engine);
    assert_eq!(*engine.level(), BackupLevel::Full);
}
