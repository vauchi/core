// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Every Core call that puts this profile's card on the wire is made from
//! `src/ui/exchange/outgoing.rs`, whose calls take only the card one
//! builder filtered for the exchange (vauchi/private#1602). A new mode that
//! calls one of them anywhere else fails here, before it can send the
//! unfiltered card. Source text is read because the rule is about where a
//! call is written; test modules are left out.

use std::path::{Path, PathBuf};

/// Core calls that send a card, or build the session or payload that does.
const SENDS: &[&str] = &[
    "BleCardPayload::new(",
    "MultiStageSession::for_identity",
    "MultiStageSession::new",
    "cohort_exchange_session(",
    "ExchangeSession::new",
    "ExchangeSession::resume_qr(",
    "DirectTransportEngine::new(",
    "NfcCardPayload::new(",
    "start_link_exchange",
    "accept_link_exchange",
];

const SOLE_SENDER: &str = "src/ui/exchange/outgoing.rs";

/// Calls allowed elsewhere, each with why it cannot carry a field the
/// exchange did not pick.
const EXEMPT: &[(&str, &str)] = &[
    // Inside `DirectTransportEngine::new`, itself a send only
    // `SOLE_SENDER` calls: the card is the one handed to it.
    ("src/ui/exchange/direct_engine.rs", "ExchangeSession::new"),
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
fn only_the_outgoing_module_puts_the_own_card_on_the_wire() {
    let crate_root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    sources(&crate_root.join("src"), &mut files);
    let mut stray = Vec::new();
    let mut sole_sender_sends = 0;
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
            for send in SENDS.iter().filter(|send| line.contains(**send)) {
                if relative == SOLE_SENDER {
                    sole_sender_sends += 1;
                } else if !EXEMPT.contains(&(relative.as_str(), *send)) {
                    stray.push(format!("{relative}: {}", line.trim()));
                }
            }
        }
    }

    assert_eq!(stray, Vec::<String>::new());
    assert!(
        sole_sender_sends > 0,
        "{SOLE_SENDER} makes the sends, so the scan must see them there"
    );
}
