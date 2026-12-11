// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `shared_field_ids`: which of the owner's fields an audience of groups
//! may see. Moved with the rule from vauchi-app's `group_filter`
//! (vauchi/private#1602).

use std::collections::HashSet;

use proptest::prelude::*;
use vauchi_core::contact::labels::{Group, shared_field_ids};
use vauchi_core::visibility::VisibilityRules;

/// Builds a group with a known id and the given visible field ids.
fn group(id: &str, visible: &[&str]) -> Group {
    Group::from_storage(
        id.to_string(),
        format!("group-{id}"),
        HashSet::new(),
        visible.iter().map(|s| s.to_string()).collect(),
        None,
        None,
        None,
        0,
        0,
    )
}

// @internal
#[test]
fn no_group_shares_the_visible_toggled_base_only() {
    let groups = vec![group("g1", &["work_email"])];
    let mut rules = VisibilityRules::new();
    rules.set_everyone("personal_phone");
    rules.set_everyone("work_email");
    rules.set_nobody("ssn");

    let shared = shared_field_ids(&[], &groups, &rules);

    assert_eq!(shared, HashSet::from(["personal_phone".to_string()]));
}

// @internal
#[test]
fn no_group_with_nothing_curated_shares_nothing() {
    let shared = shared_field_ids(&[], &[], &VisibilityRules::new());

    assert_eq!(shared, HashSet::new());
}

// @internal
#[test]
fn one_group_shares_exactly_its_visible_fields() {
    let groups = vec![group("g1", &["email"])];

    let shared = shared_field_ids(&["g1".into()], &groups, &VisibilityRules::new());

    assert_eq!(shared, HashSet::from(["email".to_string()]));
}

// @internal
#[test]
fn several_groups_share_the_union_of_their_fields() {
    let groups = vec![group("g1", &["email"]), group("g2", &["phone"])];

    let shared = shared_field_ids(
        &["g1".into(), "g2".into()],
        &groups,
        &VisibilityRules::new(),
    );

    assert_eq!(
        shared,
        HashSet::from(["email".to_string(), "phone".to_string()])
    );
}

// @internal
#[test]
fn a_field_toggled_nobody_stays_out_even_when_a_group_lists_it() {
    let groups = vec![group("g1", &["email", "ssn"])];
    let mut rules = VisibilityRules::new();
    rules.set_nobody("ssn");

    let shared = shared_field_ids(&["g1".into()], &groups, &rules);

    assert_eq!(shared, HashSet::from(["email".to_string()]));
}

// @internal
#[test]
fn a_field_toggled_everyone_in_a_group_is_shared() {
    let groups = vec![group("g1", &["email"])];
    let mut rules = VisibilityRules::new();
    rules.set_everyone("email");

    let shared = shared_field_ids(&["g1".into()], &groups, &rules);

    assert_eq!(shared, HashSet::from(["email".to_string()]));
}

// @internal
#[test]
fn groups_that_expose_nothing_share_nothing_not_the_base() {
    let groups = vec![group("g1", &[])];
    let mut rules = VisibilityRules::new();
    rules.set_everyone("personal_phone");

    let shared = shared_field_ids(&["g1".into()], &groups, &rules);

    assert_eq!(shared, HashSet::new());
}

// @internal
#[test]
fn an_unknown_group_id_shares_nothing() {
    let groups = vec![group("g1", &["email"])];

    let shared = shared_field_ids(&["ghost".into()], &groups, &VisibilityRules::new());

    assert_eq!(shared, HashSet::new());
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// Sound (⊆ the union of the groups' fields), floored (no field toggled
    /// Nobody) and complete (every union field not toggled Nobody); with no
    /// group, the Everyone fields no group governs.
    // @internal
    #[test]
    fn the_shared_fields_are_sound_floored_and_complete(
        nobody_idx in prop::collection::hash_set(0usize..5, 0..5),
        group_sets in prop::collection::vec(
            prop::collection::hash_set(0usize..5, 0..5),
            0..4,
        ),
        selected_idx in prop::collection::hash_set(0usize..4, 0..4),
    ) {
        let fid = |i: usize| format!("f{i}");
        let mut rules = VisibilityRules::new();
        for i in 0..5usize {
            if nobody_idx.contains(&i) {
                rules.set_nobody(&fid(i));
            } else {
                rules.set_everyone(&fid(i));
            }
        }
        let groups: Vec<Group> = group_sets
            .iter()
            .enumerate()
            .map(|(gi, set)| {
                let vis: Vec<String> = set.iter().map(|&i| fid(i)).collect();
                let refs: Vec<&str> = vis.iter().map(|s| s.as_str()).collect();
                group(&format!("grp{gi}"), &refs)
            })
            .collect();
        let selected: Vec<String> =
            selected_idx.iter().map(|&gi| format!("grp{gi}")).collect();

        let shared = shared_field_ids(&selected, &groups, &rules);

        let assigned: HashSet<String> = groups
            .iter()
            .flat_map(|g| g.visible_fields().iter().cloned())
            .collect();
        let nobody: HashSet<String> = nobody_idx.iter().map(|&i| fid(i)).collect();
        if selected.is_empty() {
            let expected: HashSet<String> = (0..5usize)
                .map(fid)
                .filter(|f| !nobody.contains(f) && !assigned.contains(f))
                .collect();
            prop_assert_eq!(shared, expected);
        } else {
            let union: HashSet<String> = groups
                .iter()
                .filter(|g| selected.iter().any(|id| id == g.id()))
                .flat_map(|g| g.visible_fields().iter().cloned())
                .collect();
            let expected: HashSet<String> =
                union.difference(&nobody).cloned().collect();
            prop_assert_eq!(shared, expected);
        }
    }
}
