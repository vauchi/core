// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The mock relay answers each connection on its own, so a client that has
//! not finished its request delays no other (vauchi/private#1527).

use std::io::{ErrorKind, Read, Write};
use std::net::TcpStream;
use std::time::Duration;

use vauchi_core_testkit::mock_relay::{CannedResponse, MockRelay};

/// How long the test waits for the finished request's answer. A relay that
/// serves connections one at a time holds it until the unfinished one ends,
/// which takes the relay's ten-minute request limit: without this deadline
/// that regression would surface after ten minutes instead of seconds.
const ANSWER_DEADLINE: Duration = Duration::from_secs(10);

// @internal
#[test]
fn a_connection_that_has_not_finished_its_request_delays_no_other() {
    let relay = MockRelay::start();
    relay.set_default(CannedResponse::ok_json(b"{}".to_vec()));
    let address = relay.url().trim_start_matches("http://").to_owned();
    let mut unfinished = TcpStream::connect(&address).unwrap();
    unfinished
        .write_all(b"POST /v2/unfinished HTTP/1.1\r\nHost: relay\r\n")
        .unwrap();

    let mut finished = TcpStream::connect(&address).unwrap();
    finished.set_read_timeout(Some(ANSWER_DEADLINE)).unwrap();
    finished
        .write_all(b"POST /v2/finished HTTP/1.1\r\nHost: relay\r\nContent-Length: 0\r\n\r\n")
        .unwrap();
    let mut answer = String::new();
    let status_line = match finished.read_to_string(&mut answer) {
        Ok(_) => answer.lines().next().unwrap_or_default().to_owned(),
        Err(error) => format!("no answer within {ANSWER_DEADLINE:?}: {error}"),
    };

    unfinished.set_nonblocking(true).unwrap();
    let unfinished_state = match unfinished.read(&mut [0; 1]) {
        Ok(0) => "closed by the relay".to_owned(),
        Ok(_) => "answered".to_owned(),
        Err(error) if error.kind() == ErrorKind::WouldBlock => "still open".to_owned(),
        Err(error) => error.to_string(),
    };
    let paths: Vec<String> = relay
        .received()
        .into_iter()
        .map(|request| request.path)
        .collect();
    assert_eq!(
        (status_line.as_str(), unfinished_state.as_str(), paths),
        (
            "HTTP/1.1 200 OK",
            "still open",
            vec!["/v2/finished".to_owned()]
        )
    );
}
