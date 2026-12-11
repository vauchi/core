// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The app builds no session or payload that carries a card: it asks Core
//! for one with the groups picked, and Core cuts the card by its one rule
//! (vauchi/private#1602). Core's protocol constructors that take a card
//! stay public, so this scan keeps the app off them: a new mode that calls
//! one fails here. Source text is read because the rule is about where a
//! call is written; test modules and comments are left out.

use std::path::{Path, PathBuf};

/// Core constructors that take the card to send.
const CARD_TAKING: &[&str] = &[
    "BleCardPayload::new(",
    "MultiStageSession::for_identity",
    "MultiStageSession::new",
    "cohort_exchange_session(",
    "ExchangeSession::new",
    "ExchangeSession::resume_qr(",
    "NfcCardPayload::new(",
];

/// Calls allowed anyway, each with why it cannot carry a field the
/// exchange did not pick.
const EXEMPT: &[(&str, &str)] = &[
    // TapTap's payload carries a display name and keys, no field.
    ("src/ui/exchange/nfc.rs", "NfcCardPayload::new("),
];

fn sources(dir: &Path, found: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            sources(&path, found);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            found.push(path);
        }
    }
}

/// The file's lines up to its inline test module, comments dropped.
fn shipped_lines(text: &str) -> impl Iterator<Item = &str> {
    text.lines()
        .take_while(|line| line.trim() != "mod tests {")
        .filter(|line| !line.trim_start().starts_with("//"))
}

// @internal
#[test]
fn the_app_never_builds_a_card_carrying_session_itself() {
    let crate_root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    sources(&crate_root.join("src"), &mut files);
    let mut stray = Vec::new();
    let mut exempt_seen = 0;
    for path in files {
        let relative = path
            .strip_prefix(crate_root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        if relative.ends_with("_tests.rs") || relative.ends_with("/tests.rs") {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap();
        for line in shipped_lines(&text) {
            for call in CARD_TAKING.iter().filter(|call| line.contains(**call)) {
                if EXEMPT.contains(&(relative.as_str(), *call)) {
                    exempt_seen += 1;
                } else {
                    stray.push(format!("{relative}: {}", line.trim()));
                }
            }
        }
    }

    assert_eq!(stray, Vec::<String>::new());
    assert!(
        exempt_seen > 0,
        "the scan must see the exempt TapTap payload, or it read nothing"
    );
}
