// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Feature: sync_updates.feature — one writer owns preparation and retries.

use crate::crypto::SymmetricKey;
use crate::storage::Storage;
use std::io::{BufRead, Write};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

fn key() -> SymmetricKey {
    SymmetricKey::from_bytes([0xA7; 32])
}

#[test]
fn a_writer_guard_excludes_the_same_handle_and_releases_on_drop() {
    let storage = Storage::in_memory(key()).unwrap();
    let writer = storage.try_notice_writer().unwrap().unwrap();
    assert_eq!(storage.try_notice_writer().unwrap().is_none(), true);
    drop(writer);
    let next = storage.try_notice_writer().unwrap();
    assert_eq!(next.is_some(), true);
}

#[test]
fn independently_opened_handles_and_path_aliases_share_one_writer() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("profile.db");
    let first = Storage::open(&path, key()).unwrap();
    std::fs::create_dir(directory.path().join("sub")).unwrap();
    let second = Storage::open(directory.path().join("sub/../profile.db"), key()).unwrap();
    let writer = first.try_notice_writer().unwrap().unwrap();
    assert_eq!(second.try_notice_writer().unwrap().is_none(), true);
    first
        .contacts()
        .save_own_card(&crate::card::ContactCard::new("Allowed"))
        .unwrap();
    assert_eq!(
        second
            .contacts()
            .load_own_card()
            .unwrap()
            .unwrap()
            .display_name(),
        "Allowed"
    );
    drop(writer);
    let next = second.try_notice_writer().unwrap();
    assert_eq!(next.is_some(), true);
}

#[test]
fn a_lent_mask_and_its_physical_owner_share_the_writer_lock() {
    let directory = tempfile::tempdir().unwrap();
    let mut root = Storage::open(directory.path().join("profile.db"), key()).unwrap();
    let mask = root.lend_mask_profile().unwrap();
    let writer = root.try_notice_writer().unwrap().unwrap();
    assert_eq!(mask.try_notice_writer().unwrap().is_none(), true);
    drop(writer);
    let next = mask.try_notice_writer().unwrap();
    assert_eq!(next.is_some(), true);
}

#[test]
fn locked_background_storage_and_foreground_storage_exclude_each_other() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("profile.db");
    let mut foreground = Storage::open(&path, key()).unwrap();
    let receive_key = SymmetricKey::generate();
    foreground.set_receive_key(receive_key.clone()).unwrap();
    let background = crate::storage::LockedReceiveStorage::open(&path, receive_key).unwrap();
    let writer = foreground.try_notice_writer().unwrap().unwrap();
    assert_eq!(background.try_notice_writer().unwrap().is_none(), true);
    drop(writer);
    let writer = background.try_notice_writer().unwrap().unwrap();
    assert_eq!(foreground.try_notice_writer().unwrap().is_none(), true);
    assert_eq!(background.try_notice_writer().unwrap().is_none(), true);
    drop(writer);
    assert_eq!(foreground.try_notice_writer().unwrap().is_some(), true);
}

#[test]
fn an_unavailable_lock_fails_closed_without_latching_local_ownership() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("profile.db");
    let storage = Storage::open(&path, key()).unwrap();
    let sidecar = directory.path().join("profile.db.notice-writer");
    std::fs::create_dir(&sidecar).unwrap();
    let error = storage.try_notice_writer().err().unwrap();
    assert_eq!(error.to_string(), "Invalid data: notice writer unavailable");
    std::fs::remove_dir(&sidecar).unwrap();
    let retry = storage.try_notice_writer().unwrap();
    assert_eq!(retry.is_some(), true);
}

#[cfg(target_os = "linux")]
fn non_utf8_path(directory: &std::path::Path) -> std::path::PathBuf {
    use std::os::unix::ffi::OsStringExt;
    directory.join(std::ffi::OsString::from_vec(b"profile-\xff.db".to_vec()))
}

#[cfg(target_os = "linux")]
#[test]
fn locked_background_keeps_non_utf8_physical_path_identity() {
    let directory = tempfile::tempdir().unwrap();
    let path = non_utf8_path(directory.path());
    let mut foreground = Storage::open(&path, key()).unwrap();
    let receive_key = SymmetricKey::generate();
    foreground.set_receive_key(receive_key.clone()).unwrap();
    let background = crate::storage::LockedReceiveStorage::open(&path, receive_key).unwrap();
    let writer = foreground.try_notice_writer().unwrap().unwrap();
    assert_eq!(background.try_notice_writer().unwrap().is_none(), true);
    drop(writer);
    let writer = background.try_notice_writer().unwrap().unwrap();
    assert_eq!(foreground.try_notice_writer().unwrap().is_none(), true);
    drop(writer);
}

#[cfg(target_os = "linux")]
#[test]
fn lent_and_reopened_masks_keep_non_utf8_physical_path_identity() {
    let directory = tempfile::tempdir().unwrap();
    let path = non_utf8_path(directory.path());
    let mut root = Storage::open(&path, key()).unwrap();
    let mask_key = root.mask_key().clone();
    let mask = root.lend_mask_profile().unwrap();
    let reopened = Storage::open_mask_profile(&path, mask_key).unwrap();
    let writer = root.try_notice_writer().unwrap().unwrap();
    assert_eq!(mask.try_notice_writer().unwrap().is_none(), true);
    assert_eq!(reopened.try_notice_writer().unwrap().is_none(), true);
    drop(writer);
    let writer = reopened.try_notice_writer().unwrap().unwrap();
    assert_eq!(mask.try_notice_writer().unwrap().is_none(), true);
    drop(writer);
}

#[test]
fn a_file_backed_mask_without_a_retained_path_refuses_writer_ownership() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("profile.db");
    drop(Storage::open(&path, key()).unwrap());
    let target = rusqlite::Connection::open(&path).unwrap();
    let mask = Storage::empty_mask_profile(key(), Some(target)).unwrap();
    let error = mask.try_notice_writer().err().unwrap();
    assert_eq!(error.to_string(), "Invalid data: notice writer unavailable");
}

#[test]
fn writer_child_process() {
    let Some(path) = std::env::var_os("VAUCHI_NOTICE_WRITER_CHILD_DB") else {
        assert_eq!(std::env::var_os("VAUCHI_NOTICE_WRITER_CHILD_DB"), None);
        return;
    };
    let storage = Storage::open(path, key()).unwrap();
    if let Some(directory) = std::env::var_os("VAUCHI_NOTICE_WRITER_CHILD_NEXT_DIR") {
        std::env::set_current_dir(directory).unwrap();
    }
    let _writer = storage.try_notice_writer().unwrap().unwrap();
    std::io::stdout()
        .write_all(b"NOTICE_WRITER_READY\n")
        .unwrap();
    std::io::stdout().flush().unwrap();
    let mut line = String::new();
    std::io::stdin().read_line(&mut line).unwrap();
    assert_eq!(line, "exit\n");
    // WHY: exit without destructors proves OS cleanup, rather than the guard's Drop, releases ownership.
    std::process::exit(0);
}

#[test]
fn a_separate_process_excludes_a_writer_and_exit_releases_it() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("profile.db");
    let storage = Storage::open(&path, key()).unwrap();
    let next_directory = tempfile::tempdir().unwrap();
    let other = Storage::open(next_directory.path().join("profile.db"), key()).unwrap();
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "storage::notice_writer::tests::writer_child_process",
            "--nocapture",
        ])
        .env("VAUCHI_NOTICE_WRITER_CHILD_DB", "profile.db")
        .env("VAUCHI_NOTICE_WRITER_CHILD_NEXT_DIR", next_directory.path())
        .current_dir(directory.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let output = child.stdout.take().unwrap();
    let (ready, received) = mpsc::channel();
    let reader = std::thread::spawn(move || {
        for line in std::io::BufReader::new(output).lines() {
            if line.unwrap() == "NOTICE_WRITER_READY" {
                ready.send(()).unwrap();
                return;
            }
        }
    });
    let readiness = received.recv_timeout(Duration::from_secs(30));
    if readiness.is_err() {
        child.kill().unwrap();
        child.wait().unwrap();
    }
    assert_eq!(readiness, Ok(()));
    let original_blocked = storage.try_notice_writer().unwrap().is_none();
    let other_free = other.try_notice_writer().unwrap().is_some();
    child.stdin.take().unwrap().write_all(b"exit\n").unwrap();
    assert_eq!(child.wait().unwrap().code(), Some(0));
    reader.join().unwrap();
    assert_eq!(original_blocked, true);
    assert_eq!(other_free, true);
    let next = storage.try_notice_writer().unwrap();
    assert_eq!(next.is_some(), true);
}
