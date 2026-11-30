// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Decoy contacts: where they live and what they are.

use vauchi_core::Vauchi;

fn decoy_names(vauchi: &Vauchi) -> Vec<String> {
    vauchi
        .list_decoy_contacts()
        .expect("decoys")
        .into_iter()
        .map(|(_, name, _)| name)
        .collect()
}

pub fn assert_decoy_listed(vauchi: &Vauchi, name: &str) {
    let names = decoy_names(vauchi);
    assert!(
        names.iter().any(|listed| listed == name),
        "the decoy {name:?} is not among the decoy contacts: {names:?}"
    );
}

/// A decoy sits in the decoy store and never in the real contact list.
pub fn assert_decoys_are_kept_apart_from_real_contacts(vauchi: &Vauchi, decoy_name: &str) {
    let stored: Vec<String> = vauchi
        .storage()
        .decoy()
        .load_decoy_contacts()
        .expect("decoy store")
        .into_iter()
        .map(|(_, name, _)| name)
        .collect();
    assert!(
        stored.iter().any(|name| name == decoy_name),
        "the decoy {decoy_name:?} is not in the decoy store: {stored:?}"
    );
    let real: Vec<String> = vauchi
        .storage()
        .contacts()
        .list_contacts()
        .expect("real contacts")
        .iter()
        .map(|contact| contact.display_name().to_string())
        .collect();
    assert!(
        !real.iter().any(|name| name == decoy_name),
        "the decoy {decoy_name:?} is among the real contacts: {real:?}"
    );
}
