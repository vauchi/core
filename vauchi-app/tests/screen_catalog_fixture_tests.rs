// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

mod fixture_json;
mod screen_catalog;

use std::collections::{BTreeMap, BTreeSet};

use screen_catalog::{
    build_catalog, entry_surface_id, init_fixture_i18n, replaced_surface, replaced_surface_ids,
};
use vauchi_app::ui::{ScreenCatalogEntry, ScreenCatalogFixture};
use vauchi_core::{
    Command, PresentationNode, PresentationQrErrorCorrection, PresentationQrPurpose,
    PresentationRow,
};

const REQUIRED_CODE_IDS: [&str; 53] = [
    "onboarding",
    "my_info-empty",
    "my_info",
    "contacts-empty",
    "contacts",
    "contact_detail",
    "contact_edit",
    "contact_visibility",
    "verify_fingerprint",
    "exchange",
    "exchange-no_groups",
    "settings",
    "settings_advanced",
    "settings_appearance",
    "settings_accessibility",
    "help",
    "backup",
    "lock",
    "device_linking",
    "device_management",
    "duress_pin",
    "change_password",
    "decoy_contacts",
    "emergency_broadcast",
    "emergency_shred",
    "delivery_status",
    "recovery",
    "recovery_help",
    "groups",
    "group_detail",
    "tags",
    "places",
    "privacy",
    "support",
    "entry_detail",
    "contact_duplicates",
    "contact_merge",
    "activity_log",
    "archived_contacts",
    "device_replacement",
    "avatar_editor",
    "recovery_claim_review",
    "link_exchange",
    "nfc_exchange",
    "direct_transport",
    "multi_stage_exchange-glance",
    "ble_exchange-magic",
    "form_dialog-add_field",
    "form_dialog-edit_field",
    "form_dialog-edit_name",
    "form_dialog-edit_relay_url",
    "form_dialog-create_group",
    "form_dialog-rename_group",
];

fn checked_in_catalog() -> ScreenCatalogFixture {
    serde_json::from_str(vauchi_app::ui::screen_catalog_fixture_json())
        .expect("Core-owned screen catalog fixture must decode")
}

fn structure(catalog: &ScreenCatalogFixture) -> serde_json::Value {
    screen_catalog::equivalence::comparable(catalog)
}

fn assert_single_replacement_then_navigation(entry: &ScreenCatalogEntry) {
    let surface_id = entry_surface_id(entry);
    let replaced = replaced_surface_ids(&entry.commands);
    assert_eq!(
        replaced.iter().filter(|id| **id == surface_id).count(),
        1,
        "{}/{}: exactly one ReplaceSurface for {surface_id}, got {replaced:?}",
        entry.code_id,
        entry.locale
    );
    let surface = replaced_surface(&entry.commands, surface_id);
    let replacement_index = entry
        .commands
        .iter()
        .position(
            |command| matches!(command, Command::ReplaceSurface { surface: s } if s == surface),
        )
        .expect("replacement located");
    let navigation = entry
        .commands
        .iter()
        .skip(replacement_index)
        .position(|command| {
            matches!(
                command,
                Command::SetNavigation { surface_id, revision, .. }
                    if *surface_id == surface.surface_id && *revision == surface.revision
            )
        });
    assert!(
        navigation.is_some_and(|offset| offset > 0),
        "{}/{}: SetNavigation for surface {} revision {} must follow its ReplaceSurface",
        entry.code_id,
        entry.locale,
        surface.surface_id.as_str(),
        surface.revision
    );
    assert_eq!(
        entry.title, surface.title,
        "{}: entry title mirrors surface",
        entry.code_id
    );
}

// @internal
#[test]
fn screen_catalog_checked_in_catalog_decodes_with_schema_version_one() {
    let catalog = checked_in_catalog();
    assert_eq!(catalog.schema_version, 1);
    assert!(!catalog.screens.is_empty(), "catalog must list screens");
}

// @internal
#[test]
fn screen_catalog_checked_in_catalog_covers_every_reachable_screen() {
    let catalog = checked_in_catalog();
    let code_ids: BTreeSet<&str> = catalog
        .screens
        .iter()
        .map(|entry| entry.code_id.as_str())
        .collect();
    let missing: Vec<&str> = REQUIRED_CODE_IDS
        .iter()
        .copied()
        .filter(|required| !code_ids.contains(required))
        .collect();
    assert!(
        missing.is_empty(),
        "catalog is missing screens: {missing:?}"
    );
    assert!(
        code_ids.len() >= 35,
        "catalog lists {} distinct code_ids, expected at least 35",
        code_ids.len()
    );
    for locale_screen in ["onboarding", "contacts", "settings"] {
        let german_code_id = format!("{locale_screen}-de");
        assert!(
            catalog
                .screens
                .iter()
                .any(|entry| entry.code_id == german_code_id && entry.locale == "de"),
            "{locale_screen} needs a German entry under code_id {german_code_id}"
        );
    }
}

// @scenario: generic_presentation_protocol.feature :: Every shell renders the same prepared presentation
#[test]
fn screen_catalog_every_catalog_entry_replaces_one_surface_then_installs_its_navigation() {
    let catalog = checked_in_catalog();
    // Shells write `<code_id>.png`, so a code_id repeated across locales
    // would make the second render overwrite the first.
    let mut seen = BTreeSet::new();
    for entry in &catalog.screens {
        assert!(
            seen.insert(entry.code_id.clone()),
            "code_id {} listed twice (locale {})",
            entry.code_id,
            entry.locale
        );
        assert_single_replacement_then_navigation(entry);
    }
}

/// The catalog carries no layout profile, so each shell renders it at its
/// own window size; a shell without a profile shows the last surface a
/// batch replaced. A sub-screen batch also replaces its parent, so the
/// entry's own surface must come last, or iOS, macOS and Android drew the
/// parent: `settings_advanced` as Settings (vauchi/private#420).
// @scenario: generic_presentation_protocol.feature :: Every shell renders the same prepared presentation
#[test]
fn screen_catalog_every_entry_replaces_its_own_surface_last() {
    let catalog = checked_in_catalog();
    let wrong: Vec<String> = catalog
        .screens
        .iter()
        .filter_map(|entry| {
            let last = replaced_surface_ids(&entry.commands).last().copied();
            (last != Some(entry_surface_id(entry)))
                .then(|| format!("{}/{}: last replaced {last:?}", entry.code_id, entry.locale))
        })
        .collect();
    assert_eq!(wrong, Vec::<String>::new());
}

fn sync_chip_title(catalog: &ScreenCatalogFixture, code_id: &str) -> String {
    let entry = catalog
        .screens
        .iter()
        .find(|entry| entry.code_id == code_id)
        .unwrap_or_else(|| panic!("{code_id} recorded"));
    let surface = replaced_surface(&entry.commands, entry_surface_id(entry));
    surface
        .nodes
        .iter()
        .find_map(|node| match node {
            PresentationNode::Status { title, .. } => Some(title.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("{code_id} shows the sync chip"))
}

/// The sync chip's text was hardcoded English, so German screens read
/// "Sync" (vauchi/private#423). Differing from the English render is the
/// check; what the German says is the locales repo's business.
// @internal
#[test]
fn screen_catalog_the_sync_chip_renders_in_the_screen_language() {
    init_fixture_i18n();
    let catalog = build_catalog();

    assert_ne!(
        sync_chip_title(&catalog, "settings-de"),
        sync_chip_title(&catalog, "settings")
    );
}

// @internal
#[test]
fn screen_catalog_checked_in_catalog_matches_a_fresh_build_semantically() {
    init_fixture_i18n();
    let recorded = structure(&checked_in_catalog());
    let fresh = structure(&build_catalog());

    let changed: Vec<_> = recorded["screens"]
        .as_array()
        .expect("recorded screens")
        .iter()
        .zip(fresh["screens"].as_array().expect("fresh screens"))
        .filter(|(before, after)| before != after)
        .map(|(before, _)| before["code_id"].as_str().expect("screen code"))
        .collect();

    assert!(
        recorded == fresh,
        "catalog values drifted in {changed:?}; review and run the ignored screen_catalog_regenerate_shared_fixture test (--features testing)"
    );
}

// @internal
#[test]
fn screen_catalog_freshness_rejects_product_value_changes() {
    let original = checked_in_catalog();
    let baseline = structure(&original);
    let raw = serde_json::to_value(&original).expect("catalog serializes");
    for pointer in [
        "/screens/0/commands/0/ReplaceSurface/surface/subtitle",
        "/screens/0/commands/0/ReplaceSurface/surface/accessibility_label",
        "/screens/0/commands/0/ReplaceSurface/surface/tokens/colors/accent",
        "/screens/0/commands/0/ReplaceSurface/surface/tokens/fonts/body",
        "/screens/0/commands/0/ReplaceSurface/surface/nodes/1/Group/children/0/Status/detail",
        "/screens/0/commands/0/ReplaceSurface/surface/nodes/2/Group/children/0/List/rows/0/title",
        "/screens/0/commands/0/ReplaceSurface/surface/nodes/2/Group/children/0/List/rows/0/activation/interaction_id",
    ] {
        let mut changed = raw.clone();
        *changed.pointer_mut(pointer).expect("product value exists") =
            serde_json::Value::String("changed".to_owned());
        let changed = serde_json::from_value(changed).expect("mutation remains typed");
        assert_ne!(baseline, structure(&changed), "freshness missed {pointer}");
    }
    let mut reordered = original.clone();
    reordered.screens.swap(0, 1);
    assert_ne!(baseline, structure(&reordered), "screen order matters");
    let mut missing = original.clone();
    missing.screens.remove(0);
    assert_ne!(baseline, structure(&missing), "missing screen matters");
    let mut commands = original.clone();
    commands.screens[0].commands.reverse();
    assert_ne!(baseline, structure(&commands), "command order matters");
}

// @internal — ephemeral token copies vary, while native radio choices remain comparable.
#[test]
fn screen_catalog_freshness_normalizes_prepared_tokens_and_rejects_radio_changes() {
    init_fixture_i18n();
    let original = build_catalog();
    let baseline = structure(&original);
    for change_radio in [false, true] {
        let mut changed = original.clone();
        let screen = changed
            .screens
            .iter_mut()
            .find(|screen| screen.code_id == "ble_exchange-magic")
            .unwrap();
        let command = screen
            .commands
            .iter_mut()
            .find(|command| matches!(command, Command::BleStartAdvertising { .. }))
            .unwrap();
        let Command::BleStartAdvertising {
            payload, prepared, ..
        } = command
        else {
            panic!("catalog BLE command advertises")
        };
        for byte in payload.iter_mut() {
            *byte ^= 1;
        }
        *prepared = vauchi_core::exchange::prepare_ble_peripheral(payload);
        if change_radio {
            prepared
                .as_mut()
                .unwrap()
                .advertisement
                .parameters
                .connectable = false;
            assert_ne!(
                baseline,
                structure(&changed),
                "radio policy must remain comparable"
            );
        } else {
            assert_eq!(
                baseline,
                structure(&changed),
                "attempt entropy is not product drift"
            );
        }
    }
}

// @internal
#[test]
#[ignore = "regenerates Core's product screen catalog"]
fn screen_catalog_regenerate_shared_fixture() {
    init_fixture_i18n();
    let catalog = build_catalog();
    let json = serde_json::to_string_pretty(&catalog).expect("serialize catalog");
    let directory = fixture_json::journey_fixtures_dir();
    std::fs::write(
        directory.join("screen_catalog_v1.json"),
        format!("{}\n", fixture_json::collapse_number_arrays(&json)),
    )
    .expect("write screen catalog fixture");
    let inventory = serde_json::json!({
        "schema_version": 1,
        "screen_ids": catalog.screens.iter().map(|entry| &entry.code_id).collect::<Vec<_>>(),
    });
    std::fs::write(
        directory.join("screen_catalog_inventory_v1.json"),
        format!(
            "{}\n",
            serde_json::to_string_pretty(&inventory).expect("serialize inventory")
        ),
    )
    .expect("write screen catalog inventory");
}

// @internal — product restore stages travel with Core as renderer-independent journey data.
#[test]
fn screen_catalog_records_identity_free_hand_back_restore_states() {
    init_fixture_i18n();
    let catalog = build_catalog();
    for (code, title) in [
        ("recovery-hand_back_pending", "recovery.claim_created_title"),
        ("recovery-hand_back_restore", "recovery.restore_title"),
        ("recovery-hand_back_passphrase", "recovery.restore_title"),
    ] {
        let entry = catalog
            .screens
            .iter()
            .find(|entry| entry.code_id == code)
            .unwrap_or_else(|| panic!("missing Core journey {code}"));
        let surface = replaced_surface(&entry.commands, "recovery");
        assert_eq!(
            serde_json::to_value(surface).unwrap()["title"],
            serde_json::Value::String(vauchi_app::i18n::get_string(
                vauchi_app::i18n::Locale::ENGLISH,
                title
            ))
        );
    }
}

// @internal — seeded key equivalence must retain claim lifetime semantics.
#[test]
fn screen_catalog_hand_back_claim_equivalence_keeps_its_timestamp() {
    use base64::Engine as _;
    let catalog = checked_in_catalog();
    let baseline = structure(&catalog);
    let mut raw = serde_json::to_value(catalog).unwrap();
    let entry = raw["screens"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|entry| entry["code_id"] == "recovery-hand_back_pending")
        .unwrap();
    let encoded = entry
        .pointer_mut("/commands/0/ReplaceSurface/surface/nodes/2/Text/content")
        .unwrap();
    let codec = base64::engine::general_purpose::STANDARD;
    let bytes = codec.decode(encoded.as_str().unwrap()).unwrap();
    let claim = vauchi_core::recovery::RecoveryClaim::from_bytes(&bytes).unwrap();
    let shifted = vauchi_core::recovery::RecoveryClaim::new_with_timestamp(
        *claim.old_pk().as_bytes(),
        *claim.new_pk().as_bytes(),
        claim.timestamp() + 1,
    );
    let shifted_encoded = codec.encode(shifted.to_bytes());
    *encoded = serde_json::Value::String(shifted_encoded.clone());
    *entry
        .pointer_mut("/commands/0/ReplaceSurface/surface/nodes/2/Text/accessibility/label")
        .unwrap() = serde_json::Value::String(shifted_encoded);
    let changed = serde_json::from_value(raw).unwrap();
    assert_ne!(
        baseline,
        structure(&changed),
        "claim timestamp changes are observable"
    );
}

fn picker_rows(entry: &ScreenCatalogEntry) -> Vec<&PresentationRow> {
    replaced_surface(&entry.commands, "exchange")
        .nodes
        .iter()
        .filter_map(|node| match node {
            PresentationNode::List { rows, .. } => Some(rows),
            _ => None,
        })
        .flatten()
        .collect()
}

// Record phone capabilities so the offered modes have their runnable copy.
// @scenario: exchange :: picker offers only the alpha-reliable modes
#[test]
fn screen_catalog_exchange_picker_offers_only_glance_hover_and_link_on_a_phone() {
    let catalog = checked_in_catalog();
    let entry = catalog
        .screens
        .iter()
        .find(|entry| entry.code_id == "exchange-no_groups")
        .expect("exchange-no_groups recorded");
    let rows = picker_rows(entry);

    let hero = rows.first().expect("picker leads with a hero row");
    assert_eq!(
        hero.icon_token.as_deref(),
        Some("pictogram.exchange.glance"),
        "QR leads"
    );
    assert!(
        hero.subtitle
            .as_deref()
            .is_some_and(|subtitle| subtitle.starts_with("Recommended")),
        "QR hero is marked recommended, got {:?}",
        hero.subtitle
    );

    let icons: BTreeSet<&str> = rows
        .iter()
        .filter_map(|row| row.icon_token.as_deref())
        .collect();
    assert_eq!(rows.len(), 3);
    assert_eq!(
        icons,
        BTreeSet::from([
            "pictogram.exchange.glance",
            "pictogram.exchange.hover",
            "pictogram.exchange.link",
        ])
    );
    for row in rows {
        assert!(
            !row.subtitle
                .as_deref()
                .unwrap_or_default()
                .starts_with("Requires"),
            "{} is gated on hardware a phone has: {:?}",
            row.title,
            row.subtitle
        );
    }
}

fn my_info_visibility_by_label(entry: &ScreenCatalogEntry) -> BTreeMap<String, String> {
    replaced_surface(&entry.commands, "my_info")
        .nodes
        .iter()
        .filter_map(|node| match node {
            PresentationNode::List { id, rows, .. } if id.as_str() == "own_entries" => Some(rows),
            _ => None,
        })
        .flatten()
        .map(|row| {
            let chip = match row.controls.as_slice() {
                [PresentationNode::Status { title, .. }] => title.clone(),
                other => panic!(
                    "{} carries its visibility as one Status control, got {other:?}",
                    row.title
                ),
            };
            (row.title.clone(), chip)
        })
        .collect()
}

// The catalog is what the design canvas is compared against, so the seeded
// owner must have granted visibility the way a real user does: most entries
// to everyone, the address to one group, the birthday to two — not the
// privacy-first "Hidden" every fresh entry starts with.
// @scenario: my_info :: entry rows show who can see each entry
#[test]
fn screen_catalog_my_info_rows_carry_a_realistic_visibility_mix() {
    let catalog = checked_in_catalog();
    let entry = catalog
        .screens
        .iter()
        .find(|entry| entry.code_id == "my_info")
        .expect("my_info recorded");
    let visibility = my_info_visibility_by_label(entry);

    let expected: BTreeMap<String, String> = [
        ("mobile", "All contacts by default"),
        ("work", "All contacts by default"),
        ("homepage", "All contacts by default"),
        ("home", "Family"),
        ("birthday", "Cycling club, Family"),
    ]
    .into_iter()
    .map(|(label, chip)| (label.to_owned(), chip.to_owned()))
    .collect();
    assert_eq!(visibility, expected);
}

fn display_qr(nodes: &[PresentationNode]) -> Option<&PresentationNode> {
    nodes.iter().find_map(|node| match node {
        PresentationNode::Qr {
            purpose: PresentationQrPurpose::Display,
            ..
        } => Some(node),
        PresentationNode::Group { children, .. } => display_qr(children),
        _ => None,
    })
}

// A captured exchange screen otherwise shows no frame read yet: the code
// fills its square at the default level, so no shell's catalog test would
// see the placement and level a trained link sends (#450).
// @scenario: generic_presentation_protocol.feature :: Every shell renders the same prepared presentation
#[test]
fn screen_catalog_a_trained_exchange_draws_its_code_placed_at_level_low() {
    let catalog = checked_in_catalog();
    let entry = catalog
        .screens
        .iter()
        .find(|entry| entry.code_id == "multi_stage_exchange-hover-placed")
        .expect("multi_stage_exchange-hover-placed recorded");
    let surface = replaced_surface(&entry.commands, entry_surface_id(entry));

    let Some(PresentationNode::Qr {
        placement,
        error_correction,
        ..
    }) = display_qr(&surface.nodes)
    else {
        panic!("the trained exchange shows its own code");
    };
    assert_eq!(
        placement.map(|p| (p.size(), p.x(), p.y())),
        Some((650, 175, 175))
    );
    assert_eq!(*error_correction, Some(PresentationQrErrorCorrection::Low));
}
