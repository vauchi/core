// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! An update must take up what the build before it wrote
//! (vauchi/private#1020, SC-72).
//!
//! `tests/fixtures/earlier-build-2026-10-22/vauchi.db` was written by Core
//! as it stood on 2026-10-22 (`examples/legacy_install_fixture.rs`, the
//! `before` install; the same file android checks in as
//! `legacy-install/before`): identity "Before", one contact, Carol, under
//! the shell-held key below. It is a file an earlier build produced, not
//! today's migrations replayed, so it also holds that build's encrypted
//! rows and serialized identity.

use tempfile::TempDir;

use vauchi_platform::{
    DomainCommand, DomainCommandResult, PlatformAppEngine, PlatformAppEngineTestHelpers,
};

const EARLIER_BUILD_KEY: [u8; 32] = [0x58; 32];
const EARLIER_BUILD_DATABASE: &[u8] =
    include_bytes!("../fixtures/earlier-build-2026-10-22/vauchi.db");

// @internal
#[test]
fn a_later_build_opens_the_storage_an_earlier_build_wrote() {
    let install = TempDir::new().unwrap();
    std::fs::write(install.path().join("vauchi.db"), EARLIER_BUILD_DATABASE).unwrap();

    let engine = PlatformAppEngine::open_under_shell_key(
        install.path().to_string_lossy().into_owned(),
        "https://relay.test".into(),
        EARLIER_BUILD_KEY.to_vec(),
    )
    .expect("the later build opens the earlier build's install");
    let identity = match engine
        .dispatch_domain_command(DomainCommand::GetDisplayName)
        .expect("read the identity")
    {
        DomainCommandResult::Text { value } => value,
        other => panic!("expected Text, got {other:?}"),
    };
    let contacts = match engine
        .dispatch_domain_command(DomainCommand::ListContacts)
        .expect("list contacts")
    {
        DomainCommandResult::Contacts { contacts } => contacts
            .into_iter()
            .map(|contact| contact.display_name)
            .collect::<Vec<_>>(),
        other => panic!("expected Contacts, got {other:?}"),
    };

    assert_eq!(
        (identity, contacts),
        ("Before".to_string(), vec!["Carol".to_string()])
    );
}
