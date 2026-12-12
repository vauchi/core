// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A test finds its files in the checkout it runs in. CI builds the test
//! binaries in one runner directory and runs them in another, so a path
//! fixed at compile time is the build job's directory, which by then may
//! hold another pipeline's checkout (vauchi/private#1622).

use std::path::{Path, PathBuf};

fn rust_files(directory: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(directory).expect("a test directory is readable") {
        let path = entry.expect("a directory entry is readable").path();
        if path.is_dir() {
            files.extend(rust_files(&path));
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            files.push(path);
        }
    }
    files
}

/// The lines of `source` that take the crate directory at compile time
/// for anything but an `include!`, which is itself resolved at compile
/// time and so reads the sources the binary was built from.
fn compile_time_path_lines(source: &str) -> Vec<usize> {
    let compile_time_directory = concat!("env!(\"CARGO_", "MANIFEST_DIR\")");
    let mut previous = "";
    let mut found = Vec::new();
    for (index, line) in source.lines().enumerate() {
        let included = line.contains("include!(concat!(")
            || previous.trim_end().ends_with("include!(concat!(");
        if line.contains(compile_time_directory) && !included {
            found.push(index + 1);
        }
        if !line.trim().is_empty() {
            previous = line;
        }
    }
    found
}

// @internal
#[test]
fn no_test_reads_files_by_a_path_fixed_at_compile_time() {
    let workspace = PathBuf::from(
        std::env::var("CARGO_MANIFEST_DIR")
            .expect("CARGO_MANIFEST_DIR is set by cargo test and cargo nextest"),
    )
    .join("..");
    let mut scanned = 0;
    let mut found = Vec::new();
    for member in ["vauchi-core", "vauchi-app", "vauchi-platform"] {
        for file in rust_files(&workspace.join(member).join("tests")) {
            scanned += 1;
            let source = std::fs::read_to_string(&file).expect("a test file is readable");
            for line in compile_time_path_lines(&source) {
                let shown = file.strip_prefix(&workspace).unwrap_or(&file);
                found.push(format!("{}:{line}", shown.display()));
            }
        }
    }
    found.sort();

    assert!(scanned > 1_000, "only {scanned} test files were scanned");
    assert_eq!(found, Vec::<String>::new());
}

// @internal
#[test]
fn a_compile_time_path_is_found_unless_it_names_an_include() {
    let read_at_run_time = concat!(
        "let dir = PathBuf::from(env!(\"CARGO_",
        "MANIFEST_DIR\")).join(\"src\");\n"
    );
    let included = concat!(
        "include!(concat!(\n    env!(\"CARGO_",
        "MANIFEST_DIR\"),\n    \"/tests/shared/x.rs\"\n));\n"
    );
    let source = format!("fn f() {{}}\n{read_at_run_time}{included}");

    assert_eq!(compile_time_path_lines(&source), vec![2]);
}
