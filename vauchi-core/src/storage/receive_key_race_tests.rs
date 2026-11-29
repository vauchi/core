// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::*;
use std::sync::mpsc;
use std::time::Duration;

// @internal
#[test]
fn competing_receive_key_enrollment_revalidates_under_the_write_lock() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("profile.db");
    let root = SymmetricKey::generate();
    let winner = SymmetricKey::generate();
    let loser = SymmetricKey::generate();
    let storage = Storage::open(&path, root.clone()).unwrap();
    let observed = storage.notices().runtime_snapshot(&[0xA7; 32]).unwrap();
    storage
        .notices()
        .save_runtime_many(&observed, b"prepared", &[])
        .unwrap();
    let (ready_send, ready) = mpsc::channel();
    let (start, start_receive) = mpsc::channel();
    let (blocked_send, blocked) = mpsc::channel();
    let (release, released) = mpsc::channel();
    let second_path = path.clone();
    let second_root = root.clone();
    let second_key = loser.clone();
    let thread = std::thread::spawn(move || {
        let mut second = Storage::open(second_path, second_root).unwrap();
        let mut first_contention = true;
        second
            .conn
            .busy_handler(Some(move |_| {
                if first_contention {
                    first_contention = false;
                    if blocked_send.send(()).is_err()
                        || released.recv_timeout(Duration::from_secs(30)).is_err()
                    {
                        return false;
                    }
                }
                true
            }))
            .unwrap();
        ready_send.send(()).unwrap();
        start_receive.recv_timeout(Duration::from_secs(30)).unwrap();
        let refused = matches!(
            second.set_receive_key(second_key),
            Err(StorageError::WrongKey)
        );
        (refused, second.has_receive_key())
    });
    ready.recv_timeout(Duration::from_secs(30)).unwrap();
    storage.begin_transaction().unwrap();
    start.send(()).unwrap();
    blocked.recv_timeout(Duration::from_secs(30)).unwrap();
    storage.seal_receive_state(&winner).unwrap();
    storage.commit().unwrap();
    release.send(()).unwrap();
    assert_eq!(thread.join().unwrap(), (true, false));

    let mut reopened = Storage::open(&path, root).unwrap();
    assert!(matches!(
        reopened.set_receive_key(loser),
        Err(StorageError::WrongKey)
    ));
    reopened.set_receive_key(winner).unwrap();
    assert_eq!(
        reopened
            .notices()
            .runtime_snapshot(&[0xA7; 32])
            .unwrap()
            .state(),
        Some(b"prepared".as_slice())
    );
}
