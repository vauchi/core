// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The app builds no session or payload that carries a card: it asks Core
//! for one with the groups picked, and Core cuts the card by its one rule
//! (vauchi/private#1602). Core's card-taking constructors are public only
//! to tests (`testing`), so a shipped build cannot call them. Two ways
//! remain that the compiler does not close, and this scan keeps the app
//! off them: the cohort session, which takes a card on a path this change
//! may not touch, and a Bluetooth payload written as a struct literal,
//! whose fields are public. Source text is read because the rule is about
//! where a call is written; comments, strings and test modules are left
//! out.

use std::path::{Path, PathBuf};

/// Card-taking ways in, as they read with all whitespace removed.
const CARD_TAKING: &[&str] = &[
    "cohort_exchange_session(",
    "BleCardPayload{",
    // An alias would hide the literal from the line above.
    "BleCardPayloadas",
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

/// The text with comments and string literals blanked, so a name in
/// either is not a call. Char literals are kept: none holds a quote that
/// matters here, and a lifetime reads like one.
fn code_only(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        match (chars[i], chars.get(i + 1)) {
            ('/', Some('/')) => {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
            }
            ('/', Some('*')) => {
                let mut depth = 0;
                while i < chars.len() {
                    if chars[i] == '/' && chars.get(i + 1) == Some(&'*') {
                        depth += 1;
                        i += 2;
                    } else if chars[i] == '*' && chars.get(i + 1) == Some(&'/') {
                        depth -= 1;
                        i += 2;
                        if depth == 0 {
                            break;
                        }
                    } else {
                        i += 1;
                    }
                }
                out.push(' ');
            }
            ('"', _) => {
                i += 1;
                while i < chars.len() && chars[i] != '"' {
                    i += if chars[i] == '\\' { 2 } else { 1 };
                }
                i += 1;
                out.push_str("\"\"");
            }
            (c, _) => {
                out.push(c);
                i += 1;
            }
        }
    }
    out
}

/// The code with every inline `#[cfg(test)] mod … { … }` removed, wherever
/// it stands in the file, and all whitespace dropped.
fn shipped_code(text: &str) -> String {
    let code: String = code_only(text)
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    let mut shipped = String::with_capacity(code.len());
    let mut rest = code.as_str();
    while let Some(at) = rest.find("#[cfg(test)]mod") {
        shipped.push_str(&rest[..at]);
        let module = &rest[at..];
        let Some(open) = module.find(['{', ';']) else {
            rest = "";
            break;
        };
        if module.as_bytes()[open] == b';' {
            rest = &module[open + 1..];
            continue;
        }
        let mut depth = 0;
        let mut end = module.len();
        for (offset, c) in module[open..].char_indices() {
            match c {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        end = open + offset + 1;
                        break;
                    }
                }
                _ => {}
            }
        }
        rest = &module[end..];
    }
    shipped.push_str(rest);
    shipped
}

/// The card-taking ways in that `text` writes outside tests and comments.
fn card_taking_in(text: &str) -> Vec<&'static str> {
    let code = shipped_code(text);
    CARD_TAKING
        .iter()
        .copied()
        .filter(|call| code.contains(call))
        .collect()
}

// @internal
#[test]
fn the_scan_finds_a_call_however_it_is_written() {
    let cases = [
        "fn a(v: &Vauchi) { v.cohort_exchange_session (&card); }",
        "fn a() { let p = BleCardPayload\n  { fields }; }",
        "use vauchi_core::exchange::BleCardPayload as Payload;",
        "#[cfg(test)]\nmod checks { fn t() {} }\nfn a(v: &Vauchi) { v.cohort_exchange_session(&c); }",
        "/* BleCardPayload { */ fn a(v: &Vauchi) { v.cohort_exchange_session(&c); }",
    ];
    let found: Vec<usize> = cases
        .iter()
        .map(|case| card_taking_in(case).len())
        .collect();
    assert_eq!(found, vec![1, 1, 1, 1, 1]);
}

// @internal
#[test]
fn the_scan_skips_comments_strings_and_test_modules() {
    let cases = [
        "/* a block naming BleCardPayload { fields } */ fn a() {}",
        "/// calls cohort_exchange_session(card)\nfn a() {}",
        "fn a() { log(\"BleCardPayload { }\"); }",
        "#[cfg(test)]\nmod tests {\n fn t() { BleCardPayload { x }; }\n}\nfn a() {}",
    ];
    let found: Vec<Vec<&str>> = cases.iter().map(|case| card_taking_in(case)).collect();
    assert_eq!(found, vec![Vec::<&str>::new(); 4]);
}

// @internal
#[test]
fn the_app_never_builds_a_card_carrying_session_itself() {
    let crate_directory = std::env::var("CARGO_MANIFEST_DIR")
        .expect("CARGO_MANIFEST_DIR is set by cargo test and cargo nextest");
    let crate_root = Path::new(&crate_directory);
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
        for call in card_taking_in(&text) {
            if EXEMPT.contains(&(relative.as_str(), call)) {
                exempt_seen += 1;
            } else {
                stray.push(format!("{relative}: {call}"));
            }
        }
    }

    assert_eq!(stray, Vec::<String>::new());
    assert!(
        exempt_seen > 0,
        "the scan must see the exempt TapTap payload, or it read nothing"
    );
}
