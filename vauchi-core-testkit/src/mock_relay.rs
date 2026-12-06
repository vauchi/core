// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Minimal in-process HTTP mock relay for `HttpTransport` tests.
//!
//! Speaks just enough HTTP/1.1 to drive the V2 JSON request/response
//! protocol used by `core/vauchi-core/src/network/http_transport.rs`.
//! No external HTTP server crate is pulled in — a single
//! `std::net::TcpListener` thread accepts connections; a thread per
//! connection parses its request, matches it against a programmed
//! response table, and returns a canned response.
//!
//! Lifecycle:
//! 1. `MockRelay::start()` — starts the listener thread, returns a
//!    handle whose `.url()` method gives the base URL to feed into
//!    `HttpTransportConfig::for_testing(...)`.
//! 2. Tests call `queue(action, response)` (and friends) to program
//!    the responses for upcoming POSTs to `/v2/<action>`.
//! 3. After running the unit under test, `mock.received(action)` lets
//!    you assert what the client actually sent (URL path + raw body).
//! 4. Drop closes the listener, joins the listener thread.

#![allow(dead_code)]

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

/// The wall time one request between a test's client and this relay may
/// take. Tests that drive a fake clock assert nothing about wall time, yet
/// the production default (10 s) failed them whenever a loaded runner
/// stalled every test at once, for 17 s and 33 s on the coverage runner
/// (vauchi/private#1527). Ten minutes is past nextest's slow-timeout
/// termination (3 x 60 s), so a request that truly hangs is ended by
/// nextest, which names the test.
pub const FAKE_CLOCK_REQUEST_LIMIT_MS: u64 = 600_000;

/// One programmed response for a single `/v2/<action>` POST.
#[derive(Clone, Debug)]
pub struct CannedResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    /// Response body. For 2xx responses with a JSON content-type this is
    /// typically a serialised `V2Response`; for 426/429 it is irrelevant.
    pub body: Vec<u8>,
}

impl CannedResponse {
    /// Convenience constructor for a 200 OK response with a JSON body.
    pub fn ok_json(body: impl Into<Vec<u8>>) -> Self {
        Self {
            status: 200,
            headers: vec![("Content-Type".into(), "application/json".into())],
            body: body.into(),
        }
    }

    /// 200 OK with a serde-serialised body.
    pub fn ok_v2_response(resp: &vauchi_protocol::v2::V2Response) -> Self {
        Self::ok_json(serde_json::to_vec(resp).expect("V2Response serializes"))
    }

    /// HTTP 429 Too Many Requests with optional `Retry-After` header.
    pub fn rate_limited(retry_after_secs: Option<u64>) -> Self {
        let mut headers = vec![("Content-Type".into(), "application/json".into())];
        if let Some(s) = retry_after_secs {
            headers.push(("Retry-After".into(), s.to_string()));
        }
        Self {
            status: 429,
            headers,
            body: br#"{"status":"error"}"#.to_vec(),
        }
    }

    /// HTTP 426 Upgrade Required with `X-Min-Version` header.
    pub fn upgrade_required(min_version: u16) -> Self {
        Self {
            status: 426,
            headers: vec![
                ("Content-Type".into(), "application/json".into()),
                ("X-Min-Version".into(), min_version.to_string()),
            ],
            body: br#"{"status":"error"}"#.to_vec(),
        }
    }

    /// Arbitrary status code with empty body.
    pub fn status(code: u16) -> Self {
        Self {
            status: code,
            headers: vec![],
            body: vec![],
        }
    }

    /// Add a custom header to this response.
    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }
}

/// Captured request — what the client actually sent.
#[derive(Clone, Debug)]
pub struct ReceivedRequest {
    pub method: String,
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// Shared state between the listener thread and test thread.
#[derive(Default)]
struct State {
    /// Per-action response queues. Path key is `"/v2/<action>"`.
    queues: std::collections::HashMap<String, VecDeque<CannedResponse>>,
    /// Captured requests in arrival order.
    received: Vec<ReceivedRequest>,
    /// Default response when no queue entry matches.
    default: Option<CannedResponse>,
    /// When `Some`, `/v2/escrow` is served from a real gate store instead
    /// of the canned queues, so two clients converge over one relay
    /// (ADR-049 two-party Link). Maps `gate_hash → [(slot_hash, blob)]`,
    /// at most `MAX_SLOTS_PER_GATE` slots per gate.
    escrow: Option<std::collections::HashMap<String, Vec<(String, String)>>>,
    /// When `Some`, `/v2/ohttp-key-signed` and `/v2/ohttp` are served by a
    /// real OHTTP gateway, so a client's encapsulated round trip can succeed.
    gateway: Option<MockGateway>,
}

/// A real OHTTP gateway (RFC 9458) answering `fetch` with the blobs set
/// through [`MockRelay::set_gateway_blobs`] (none by default) and `ack`
/// with `acknowledged: true`.
struct MockGateway {
    mailboxes: Option<super::mailbox_store::MailboxStore>,
    server: ohttp::Server,
    /// The encoded key config the gateway decapsulates with.
    key_config: Vec<u8>,
    /// The encoded signed record of the gateway's key (#288).
    signed_record: Vec<u8>,
    /// Inner actions decapsulated so far, in arrival order.
    actions: Vec<String>,
    /// Inner request bodies decapsulated so far, unpadded, in arrival order.
    inner_requests: Vec<Vec<u8>>,
    /// Blobs every `fetch` answers with.
    blobs: Vec<serde_json::Value>,
    /// Encapsulated answers to ticketed requests, by ticket (#628). The
    /// mock forwards at once; `held_polls` collects answer `202` first.
    async_answers: std::collections::HashMap<String, CannedResponse>,
    held_polls: u32,
    /// `Vauchi-Ohttp-Delay-Window` on every synchronous answer, as an outer
    /// relay advertises its delayed path (#628 D-F6 amendment).
    delay_window_header: Option<String>,
    /// Answer `404` on `/v2/ohttp-async`, as a relay without the path does.
    async_refused: bool,
    /// Files the `content` action serves, by content path
    /// (vauchi/private#733 D11).
    content: std::collections::HashMap<String, Vec<u8>>,
    /// Gzip a file when the client asks, as an upgraded relay does
    /// (vauchi/private#733 D14); an older relay answers plain.
    compresses_content: bool,
    /// Answers handed back as they are, by content path: an encoding and
    /// the encoded bytes.
    encoded_content: std::collections::HashMap<String, (String, Vec<u8>)>,
    /// The OHTTP relay's response cap: a larger `content` answer is a `502`.
    content_answer_limit: Option<usize>,
    /// Fixed answers for inner actions the mock has no logic for, by action.
    answers: std::collections::BTreeMap<String, serde_json::Value>,
    request_answers: Vec<(serde_json::Value, serde_json::Value)>,
    queued_answers:
        std::collections::BTreeMap<String, std::collections::VecDeque<serde_json::Value>>,
    before_replies: std::collections::BTreeMap<String, Box<dyn FnOnce() + Send>>,
    /// How many more `fetch` requests the gateway serves before answering
    /// `429` (private#691); `None` never limits.
    fetch_quota: Option<usize>,
    /// The relay's clock as a client clock and how many seconds the relay
    /// runs behind it, when cohort periods publish only once they end.
    publication: Option<(Arc<dyn vauchi_core::clock::Clock>, i64)>,
    not_published: usize,
    /// The relay's cohort store, when the read path is served as relay
    /// `src/cohort.rs` serves it (vauchi/private#1489).
    cohort_store: Option<super::cohort_store::CohortStore>,
    /// How many more cohort batch and chunk requests the gateway serves
    /// before answering `429`; `None` never limits.
    cohort_read_quota: Option<usize>,
}

pub struct MockRelay {
    addr: std::net::SocketAddr,
    state: Arc<Mutex<State>>,
    shutdown: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl MockRelay {
    /// Bind to 127.0.0.1 on a free port and start the listener thread.
    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind 127.0.0.1:0");
        let addr = listener.local_addr().expect("local_addr");
        let state = Arc::new(Mutex::new(State::default()));
        let shutdown = Arc::new(AtomicBool::new(false));

        let state_for_thread = state.clone();
        let shutdown_for_thread = shutdown.clone();
        let handle = std::thread::Builder::new()
            .name("mock-relay".into())
            .spawn(move || run_listener(listener, state_for_thread, shutdown_for_thread))
            .expect("spawn listener");

        Self {
            addr,
            state,
            shutdown,
            handle: Some(handle),
        }
    }

    /// Base URL the client should POST to (e.g. `http://127.0.0.1:54321`).
    pub fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// Queue a response for the next POST to `/v2/<action>`.
    pub fn queue(&self, action: &str, response: CannedResponse) {
        let mut s = self.state.lock().unwrap();
        s.queues
            .entry(format!("/v2/{action}"))
            .or_default()
            .push_back(response);
    }

    /// Set the fallback response for any path with no specific queue.
    pub fn set_default(&self, response: CannedResponse) {
        self.state.lock().unwrap().default = Some(response);
    }

    /// Serve `/v2/escrow` from a real gate store rather than canned
    /// responses, so an initiator's `Put` becomes a responder's `Get`
    /// over the same relay. Enables a genuine two-party Link handshake.
    pub fn enable_escrow_store(&self) {
        self.state.lock().unwrap().escrow = Some(std::collections::HashMap::new());
    }

    /// Serve `/v2/ohttp-key-signed` and `/v2/ohttp` from a real OHTTP
    /// gateway whose `window` key is signed under `signer`'s anchor. Queued
    /// responses for those paths still win, so a test can inject a gateway
    /// failure on one request.
    pub fn enable_ohttp_gateway(&self, signer: &super::signed_gateway::SignedGateway, window: u64) {
        use ohttp::{KeyConfig, SymmetricSuite, hpke};
        let config = KeyConfig::new(
            vauchi_protocol::ohttp_key::key_id_for_window(window),
            hpke::Kem::X25519Sha256,
            vec![SymmetricSuite::new(
                hpke::Kdf::HkdfSha256,
                hpke::Aead::ChaCha20Poly1305,
            )],
        )
        .expect("KeyConfig::new");
        let encoded_config = config.encode().expect("encode key config");
        let signed_record = signer.record_for(window, encoded_config.clone()).encode();
        let server = ohttp::Server::new(config).expect("ohttp::Server::new");
        self.state.lock().unwrap().gateway = Some(MockGateway {
            mailboxes: None,
            server,
            key_config: encoded_config,
            signed_record,
            actions: Vec::new(),
            inner_requests: Vec::new(),
            blobs: Vec::new(),
            async_answers: std::collections::HashMap::new(),
            held_polls: 0,
            delay_window_header: None,
            async_refused: false,
            content: std::collections::HashMap::new(),
            compresses_content: false,
            encoded_content: std::collections::HashMap::new(),
            content_answer_limit: None,
            answers: std::collections::BTreeMap::new(),
            request_answers: Vec::new(),
            queued_answers: std::collections::BTreeMap::new(),
            before_replies: std::collections::BTreeMap::new(),
            fetch_quota: None,
            publication: None,
            not_published: 0,
            cohort_store: None,
            cohort_read_quota: None,
        });
    }

    /// Serves cohort registrations, writes, batches and chunks from a store
    /// that behaves as relay `src/cohort.rs` and `src/cohort_api.rs`: writes
    /// filed under the relay's period, chunks of `CHUNK_BYTES` padded with
    /// zeros, `not_published` until a period ends and `expired` once it has
    /// left retention, both by the relay's clock (`clock` less
    /// `behind_secs`). Takes precedence over canned cohort answers.
    pub fn serve_cohort_reads_as_the_relay(
        &self,
        clock: Arc<dyn vauchi_core::clock::Clock>,
        behind_secs: i64,
    ) {
        self.with_gateway(|gateway| {
            gateway.cohort_store = Some(super::cohort_store::CohortStore::new(clock, behind_secs));
        });
    }

    /// What the other devices of the cohort wrote: records the store adds
    /// to every period it serves, by tier, class and period.
    pub fn fill_cohort_periods(&self, filler: super::cohort_store::Filler) {
        self.with_gateway(|gateway| {
            gateway
                .cohort_store
                .as_mut()
                .expect("serve_cohort_reads_as_the_relay first")
                .fill_with(filler);
        });
    }

    /// What the store has served on the read path so far.
    pub fn cohort_read_meter(&self) -> super::cohort_store::ReadMeter {
        self.with_gateway(|gateway| {
            gateway
                .cohort_store
                .as_ref()
                .map(|store| store.meter)
                .unwrap_or_default()
        })
    }

    /// Every chunk the store has served, in order: tier, class, period and
    /// index.
    pub fn cohort_chunks_served(&self) -> Vec<(String, String, u64, u64)> {
        self.with_gateway(|gateway| {
            gateway
                .cohort_store
                .as_ref()
                .map(|store| store.served.clone())
                .unwrap_or_default()
        })
    }

    /// Every batch asked of the store, in order: tier, class and period.
    pub fn cohort_batches_asked(&self) -> Vec<(String, String, u64)> {
        self.with_gateway(|gateway| {
            gateway
                .cohort_store
                .as_ref()
                .map(|store| store.asked.clone())
                .unwrap_or_default()
        })
    }

    /// Serves `allowed` more cohort batch and chunk requests, then answers
    /// `429` until [`Self::lift_cohort_read_limit`].
    pub fn limit_cohort_reads(&self, allowed: usize) {
        self.with_gateway(|gateway| gateway.cohort_read_quota = Some(allowed));
    }

    pub fn lift_cohort_read_limit(&self) {
        self.with_gateway(|gateway| gateway.cohort_read_quota = None);
    }

    /// Answers a cohort batch or chunk `not_published` until its period has
    /// ended by the relay's clock, which is `clock` less `behind_secs`
    /// (negative: ahead), as relay `src/cohort.rs` `published()` does;
    /// expiry is not modelled. Without this call every period is served at
    /// once, an unserved one as an empty batch (vauchi/private#1478).
    pub fn publish_cohort_periods_by(
        &self,
        clock: Arc<dyn vauchi_core::clock::Clock>,
        behind_secs: i64,
    ) {
        self.with_gateway(|gateway| gateway.publication = Some((clock, behind_secs)));
    }

    /// How many cohort requests were answered `not_published`.
    pub fn not_published_answers(&self) -> usize {
        self.with_gateway(|gateway| gateway.not_published)
    }

    /// Serves `allowed` more mailbox fetches, then answers every fetch
    /// `429` until [`Self::lift_gateway_fetch_limit`].
    pub fn limit_gateway_fetches(&self, allowed: usize) {
        self.with_gateway(|gateway| gateway.fetch_quota = Some(allowed));
    }

    pub fn lift_gateway_fetch_limit(&self) {
        self.with_gateway(|gateway| gateway.fetch_quota = None);
    }

    /// Opt into token-filtered in-memory send/fetch/ack behavior for delivery
    /// tests. TTL, federation, quotas and authentication remain unmodeled.
    pub fn enable_gateway_mailboxes(
        &self,
        clock: Arc<dyn vauchi_core::clock::Clock>,
        page_size: usize,
    ) {
        self.with_gateway(|gateway| {
            gateway.mailboxes = Some(super::mailbox_store::MailboxStore::new(clock, page_size))
        });
    }

    /// Answer acknowledgements as accepted without removing the blob, as
    /// when an ack is lost on the way.
    pub fn drop_gateway_acks(&self, drop: bool) {
        self.with_gateway(|gateway| {
            if let Some(mailboxes) = gateway.mailboxes.as_mut() {
                mailboxes.drop_acks = drop;
            }
        });
    }

    /// The encoded key config of the gateway enabled by
    /// [`Self::enable_ohttp_gateway`].
    pub fn ohttp_key_config(&self) -> Vec<u8> {
        self.with_gateway(|gateway| gateway.key_config.clone())
    }

    /// Blobs the gateway answers every `fetch` with.
    pub fn set_gateway_blobs(&self, blobs: Vec<vauchi_protocol::v2::FetchedBlob>) {
        let blobs = blobs
            .into_iter()
            .map(|blob| serde_json::to_value(blob).expect("FetchedBlob serializes"))
            .collect();
        self.with_gateway(|gateway| gateway.blobs = blobs);
    }

    /// Files the gateway's `content` action serves, by content path.
    pub fn set_gateway_content(&self, files: Vec<(&str, Vec<u8>)>) {
        let files = files
            .into_iter()
            .map(|(path, body)| (path.to_string(), body))
            .collect();
        self.with_gateway(|gateway| gateway.content = files);
    }

    /// Gzip content when the client asks, as an upgraded relay does.
    pub fn answer_content_compressed(&self) {
        self.with_gateway(|gateway| gateway.compresses_content = true);
    }

    /// Answer `path` with `bytes` marked as `encoding`, whatever was asked.
    pub fn set_gateway_encoded_content(&self, path: &str, encoding: &str, bytes: Vec<u8>) {
        self.with_gateway(|gateway| {
            gateway
                .encoded_content
                .insert(path.to_string(), (encoding.to_string(), bytes));
        });
    }

    /// A `content` answer larger than `bytes` is a `502`, as the OHTTP
    /// relay's response cap makes it.
    pub fn limit_content_answers(&self, bytes: usize) {
        self.with_gateway(|gateway| gateway.content_answer_limit = Some(bytes));
    }

    /// The next `polls` collects of any ticket answer `202` (still delayed).
    pub fn hold_async_answers(&self, polls: u32) {
        self.with_gateway(|gateway| gateway.held_polls = polls);
    }

    /// Flips a byte in every held answer, as a tampering relay would.
    pub fn tamper_async_answers(&self) {
        self.with_gateway(|gateway| {
            for answer in gateway.async_answers.values_mut() {
                if let Some(last) = answer.body.last_mut() {
                    *last ^= 0x01;
                }
            }
        });
    }

    /// Advertises `value` as the delay window on every synchronous answer;
    /// `None` stops advertising.
    pub fn advertise_delay_window(&self, value: Option<&str>) {
        self.with_gateway(|gateway| gateway.delay_window_header = value.map(str::to_string));
    }

    /// Refuses `/v2/ohttp-async` with `404`, as a relay without the path.
    pub fn refuse_async_path(&self) {
        self.with_gateway(|gateway| gateway.async_refused = true);
    }

    /// Serves `/v2/ohttp-async` again after [`Self::refuse_async_path`].
    pub fn accept_async_path(&self) {
        self.with_gateway(|gateway| gateway.async_refused = false);
    }

    /// Drops every held answer, as an outer-relay restart does.
    pub fn forget_async_answers(&self) {
        self.with_gateway(|gateway| gateway.async_answers.clear());
    }

    fn with_gateway<T>(&self, f: impl FnOnce(&mut MockGateway) -> T) -> T {
        f(self
            .state
            .lock()
            .unwrap()
            .gateway
            .as_mut()
            .expect("enable_ohttp_gateway first"))
    }

    /// The gateway answers inner `action` with `reply` from now on.
    pub fn answer_ohttp_action(&self, action: &str, reply: serde_json::Value) {
        if let Some(gateway) = self.state.lock().unwrap().gateway.as_mut() {
            gateway.answers.insert(action.to_string(), reply);
        }
    }

    /// Queues one authenticated inner reply before the action's fixed fallback.
    pub fn queue_ohttp_action(&self, action: &str, reply: serde_json::Value) {
        self.with_gateway(|gateway| {
            gateway
                .queued_answers
                .entry(action.to_owned())
                .or_default()
                .push_back(reply);
        });
    }

    /// Runs once at the next matching authenticated response boundary.
    pub fn before_next_ohttp_reply(&self, action: &str, hook: impl FnOnce() + Send + 'static) {
        self.with_gateway(|gateway| {
            gateway
                .before_replies
                .insert(action.to_owned(), Box::new(hook));
        });
    }

    /// Answers one exact inner request, independently of request ordering.
    pub fn answer_ohttp_request(&self, request: serde_json::Value, reply: serde_json::Value) {
        self.with_gateway(|gateway| gateway.request_answers.push((request, reply)));
    }

    /// Inner request bodies the gateway has decapsulated, in arrival order.
    pub fn ohttp_inner_requests(&self) -> Vec<Vec<u8>> {
        self.state
            .lock()
            .unwrap()
            .gateway
            .as_ref()
            .map(|gateway| gateway.inner_requests.clone())
            .unwrap_or_default()
    }

    /// Inner actions the gateway has decapsulated, in arrival order.
    pub fn ohttp_actions(&self) -> Vec<String> {
        self.state
            .lock()
            .unwrap()
            .gateway
            .as_ref()
            .map(|gateway| gateway.actions.clone())
            .unwrap_or_default()
    }

    /// Snapshot of every received request in arrival order.
    pub fn received(&self) -> Vec<ReceivedRequest> {
        self.state.lock().unwrap().received.clone()
    }

    /// Convenience: the last received request, panicking if there's none.
    pub fn last_received(&self) -> ReceivedRequest {
        self.received()
            .pop()
            .expect("at least one request must have been received")
    }
}

impl Drop for MockRelay {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        // Poke the listener with a connection to unblock accept().
        let _ = TcpStream::connect(self.addr);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn run_listener(listener: TcpListener, state: Arc<Mutex<State>>, shutdown: Arc<AtomicBool>) {
    // Blocking accept(): wakes immediately on a real connection regardless of
    // scheduler pressure. The previous non-blocking + 5 ms-poll spin could
    // starve this thread past the client's 2 s timeout under heavy parallel
    // load (full nextest run), producing a spurious request timeout — see
    // `_private/docs/problems/2026-05-25-mock-relay-flake-under-parallelism`.
    // Teardown stays clean: `Drop` sets `shutdown` then self-connects to
    // unblock the pending accept, which we detect via the flag and break.
    for stream in listener.incoming() {
        if shutdown.load(Ordering::SeqCst) {
            break;
        }
        match stream {
            Ok(stream) => {
                // WHY: one thread per connection, so a client that has not
                // finished its request holds no other in the accept backlog
                // (vauchi/private#1527). Each thread ends with its
                // connection: the relay answers `Connection: close`.
                let state = state.clone();
                std::thread::Builder::new()
                    .name("mock-relay-connection".into())
                    .spawn(move || {
                        let _ = handle_connection(stream, state);
                    })
                    .expect("spawn connection handler");
            }
            Err(_) => break,
        }
    }
}

/// Serve one `/v2/escrow` request from the stateful gate store. The client
/// sends `EscrowMessage` with the serde tag renamed `action → escrow_action`
/// (see `http_transport::escrow`); the reply is a bare `EscrowResponse`.
fn serve_escrow(
    store: &mut std::collections::HashMap<String, Vec<(String, String)>>,
    body: &[u8],
) -> CannedResponse {
    use vauchi_protocol::escrow::{EscrowResponse, MAX_SLOTS_PER_GATE};

    let value: serde_json::Value = match serde_json::from_slice(body) {
        Ok(value) => value,
        Err(_) => return CannedResponse::ok_json(br#"{"status":"NotFound"}"#.to_vec()),
    };
    let action = value
        .get("escrow_action")
        .and_then(|a| a.as_str())
        .unwrap_or("");
    let gate = value
        .get("gate_hash")
        .and_then(|g| g.as_str())
        .unwrap_or("")
        .to_string();
    let slot = value
        .get("slot_hash")
        .and_then(|s| s.as_str())
        .unwrap_or("")
        .to_string();

    let response = match action {
        "Put" => {
            let blob = value
                .get("blob")
                .and_then(|b| b.as_str())
                .unwrap_or("")
                .to_string();
            let slots = store.entry(gate).or_default();
            if slots.iter().any(|(s, _)| s == &slot) {
                EscrowResponse::AlreadyExists
            } else if slots.len() >= usize::from(MAX_SLOTS_PER_GATE) {
                EscrowResponse::GateFull
            } else {
                slots.push((slot, blob));
                EscrowResponse::Stored
            }
        }
        // Mirror `relay/src/escrow.rs::get`: a gate only releases once both
        // slots are filled, the requester is authenticated by naming its own
        // slot, and the blob returned is the *other* slot's — never the
        // caller's own deposit. Returning the named slot (the earlier bug
        // here) let each party read back only its own deposit, so the
        // initiator/responder never exchanged epk or card and never converged.
        "Get" => match store.get(&gate) {
            None => EscrowResponse::NotFound,
            Some(slots) if slots.len() < usize::from(MAX_SLOTS_PER_GATE) => {
                EscrowResponse::NotReady {
                    count: slots.len() as u8,
                }
            }
            Some(slots) if !slots.iter().any(|(s, _)| s == &slot) => EscrowResponse::NotFound,
            Some(slots) => match slots.iter().find(|(s, _)| s != &slot) {
                Some((_, blob)) => EscrowResponse::Blob { blob: blob.clone() },
                None => EscrowResponse::NotFound,
            },
        },
        "Count" => EscrowResponse::Count {
            count: store.get(&gate).map_or(0, |slots| slots.len() as u8),
        },
        _ => EscrowResponse::NotFound,
    };
    CannedResponse::ok_json(serde_json::to_vec(&response).expect("EscrowResponse serializes"))
}

/// Decapsulate one OHTTP request, answer its padded JSON action the way the
/// relay does (`relay/src/http_api.rs`), and encapsulate the padded reply.
fn gzip(bytes: &[u8]) -> Vec<u8> {
    use std::io::Write as _;
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
    encoder.write_all(bytes).expect("gzip in memory");
    encoder.finish().expect("gzip in memory")
}

/// The relay's refusal of a cohort period it has not published yet, under
/// [`MockRelay::publish_cohort_periods_by`].
fn unpublished(
    gateway: &MockGateway,
    action: &str,
    request: &serde_json::Value,
) -> Option<serde_json::Value> {
    let (clock, behind) = gateway.publication.as_ref()?;
    let length = match request["tier"].as_str()? {
        "fast" => 60,
        "background" => 4 * 3_600,
        _ => return None,
    };
    let period = match action {
        "cohort_batch" => request["at"].as_u64()? / length,
        "cohort_chunk" => request["period"].as_u64()?,
        _ => return None,
    };
    let relay_now = clock.unix_seconds().checked_add_signed(-behind)?;
    (relay_now < period.saturating_add(1).saturating_mul(length))
        .then(|| serde_json::json!({"status": "error", "error": "not_published"}))
}

fn serve_ohttp(gateway: &mut MockGateway, body: &[u8]) -> CannedResponse {
    let Ok((padded_request, server_response)) = gateway.server.decapsulate(body) else {
        return CannedResponse::status(400);
    };
    let unpadded = vauchi_core::crypto::padding::unpad(&padded_request);
    if let Some(inner) = &unpadded {
        gateway.inner_requests.push(inner.clone());
    }
    let request = unpadded
        .and_then(|request| serde_json::from_slice::<serde_json::Value>(&request).ok())
        .unwrap_or_default();
    let action = request
        .get("action")
        .and_then(|value| value.as_str())
        .unwrap_or_default()
        .to_string();
    if action == "fetch"
        && let Some(quota) = gateway.fetch_quota.as_mut()
    {
        if *quota == 0 {
            gateway.actions.push(action);
            return CannedResponse::rate_limited(Some(1));
        }
        *quota -= 1;
    }
    if let Some(hook) = gateway.before_replies.remove(&action) {
        hook();
    }
    let read = matches!(action.as_str(), "cohort_batch" | "cohort_chunk");
    if read && let Some(quota) = gateway.cohort_read_quota.as_mut() {
        if *quota == 0 {
            gateway.actions.push(action);
            return CannedResponse::rate_limited(Some(1));
        }
        *quota -= 1;
    }
    let stored = gateway
        .cohort_store
        .as_mut()
        .and_then(|store| store.reply(&action, &request));
    let reply = if let Some(reply) = stored {
        if reply["error"] == super::cohort_store::NOT_PUBLISHED {
            gateway.not_published += 1;
        }
        reply
    } else if let Some(refusal) = unpublished(gateway, &action, &request) {
        gateway.not_published += 1;
        refusal
    } else if action == "content" {
        use base64::Engine as _;
        let path = request
            .get("path")
            .and_then(|p| p.as_str())
            .unwrap_or_default();
        let base64 = |bytes: &[u8]| base64::engine::general_purpose::STANDARD.encode(bytes);
        let asked_gzip = request.get("encoding").and_then(|e| e.as_str()) == Some("gzip");
        if let Some((encoding, bytes)) = gateway.encoded_content.get(path) {
            serde_json::json!({ "status": "ok", "encoding": encoding, "content_b64": base64(bytes) })
        } else {
            match gateway.content.get(path) {
                Some(body) if asked_gzip && gateway.compresses_content => serde_json::json!({
                    "status": "ok",
                    "encoding": "gzip",
                    "content_b64": base64(&gzip(body)),
                }),
                Some(body) => serde_json::json!({ "status": "ok", "content_b64": base64(body) }),
                None => serde_json::json!({ "status": "error", "error": "content unavailable" }),
            }
        }
    } else if let Some(answer) = gateway
        .queued_answers
        .get_mut(&action)
        .and_then(std::collections::VecDeque::pop_front)
    {
        answer
    } else if let Some((_, answer)) = gateway
        .request_answers
        .iter()
        .rev()
        .find(|(expected, _)| expected == &request)
    {
        answer.clone()
    } else if let Some(answer) = gateway.answers.get(&action) {
        answer.clone()
    } else if let Some(mailboxes) = &mut gateway.mailboxes
        && action != "cohort_batch"
    {
        // A cohort batch is not a mailbox action: an unserved minute gets
        // the empty batch below even where mailboxes are enabled.
        mailboxes.reply(&action, request)
    } else {
        match action.as_str() {
            "cohort_batch" => {
                let seconds = match request["tier"].as_str() {
                    Some("fast") => 60,
                    Some("background") => 4 * 3_600,
                    _ => return CannedResponse::status(400),
                };
                match request["at"].as_u64() {
                    Some(at) => {
                        serde_json::json!({"status":"ok", "period":at / seconds, "records":0, "chunks":0})
                    }
                    None => return CannedResponse::status(400),
                }
            }
            "fetch" => serde_json::json!({ "status": "ok", "blobs": gateway.blobs }),
            "ack" => serde_json::json!({ "status": "ok", "acknowledged": true }),
            _ => {
                serde_json::json!({ "status": "error", "error": "unsupported by the mock gateway" })
            }
        }
    };
    if action == "content"
        && let Some(limit) = gateway.content_answer_limit
        && serde_json::to_vec(&reply).map_or(0, |r| r.len()) > limit
    {
        gateway.actions.push(action);
        return CannedResponse::status(502);
    }
    gateway.actions.push(action);
    let padded_reply =
        vauchi_core::crypto::padding::pad(&serde_json::to_vec(&reply).expect("reply serializes"));
    let mut headers = vec![("Content-Type".into(), "message/ohttp-res".into())];
    if let Some(window) = &gateway.delay_window_header {
        headers.push(("Vauchi-Ohttp-Delay-Window".into(), window.clone()));
    }
    let body = server_response
        .encapsulate(&padded_reply)
        .expect("encapsulate reply");
    if read && let Some(store) = gateway.cohort_store.as_mut() {
        store.meter.body_bytes += body.len();
    }
    CannedResponse {
        status: 200,
        headers,
        body,
    }
}

/// `POST /v2/ohttp-async`: answer the ticketed request now and hold the
/// encapsulated answer; `GET /v2/ohttp-async/{ticket}` hands it over once.
fn serve_ohttp_async(
    gateway: &mut MockGateway,
    method: &str,
    path: &str,
    headers: &[(String, String)],
    body: &[u8],
) -> CannedResponse {
    if method == "POST" {
        let Some(ticket) = headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("vauchi-ticket"))
            .map(|(_, value)| value.clone())
        else {
            return CannedResponse::status(400);
        };
        let answer = serve_ohttp(gateway, body);
        gateway.async_answers.insert(ticket, answer);
        return CannedResponse::status(202);
    }
    let ticket = path.trim_start_matches("/v2/ohttp-async/");
    if !gateway.async_answers.contains_key(ticket) {
        return CannedResponse::status(404);
    }
    if gateway.held_polls > 0 {
        gateway.held_polls -= 1;
        return CannedResponse::status(202).with_header("Retry-After", "60");
    }
    gateway
        .async_answers
        .remove(ticket)
        .unwrap_or_else(|| CannedResponse::status(404))
}

fn handle_connection(mut stream: TcpStream, state: Arc<Mutex<State>>) -> std::io::Result<()> {
    let limit = Duration::from_millis(FAKE_CLOCK_REQUEST_LIMIT_MS);
    stream.set_read_timeout(Some(limit))?;
    stream.set_write_timeout(Some(limit))?;

    let mut reader = BufReader::new(stream.try_clone()?);

    let mut request_line = String::new();
    reader.read_line(&mut request_line)?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("").to_string();

    let mut headers = Vec::new();
    let mut content_length: usize = 0;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        if line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            let name = name.trim().to_string();
            let value = value.trim().to_string();
            if name.eq_ignore_ascii_case("content-length") {
                content_length = value.parse().unwrap_or(0);
            }
            headers.push((name, value));
        }
    }

    let mut body = vec![0u8; content_length];
    if content_length > 0 {
        reader.read_exact(&mut body)?;
    }

    // Find a matching response (and capture the request) under one lock.
    let response = {
        let mut s = state.lock().unwrap();
        s.received.push(ReceivedRequest {
            method: method.clone(),
            path: path.clone(),
            headers: headers.clone(),
            body: body.clone(),
        });

        if path == "/v2/escrow" && s.escrow.is_some() {
            serve_escrow(s.escrow.as_mut().unwrap(), &body)
        } else if let Some(queued) = s.queues.get_mut(&path).and_then(|q| q.pop_front()) {
            queued
        } else if let (Some(gateway), "/v2/ohttp-key-signed") = (s.gateway.as_ref(), path.as_str())
        {
            super::signed_gateway::signed_response(gateway.signed_record.clone())
        } else if let (Some(gateway), "/v2/ohttp") = (s.gateway.as_mut(), path.as_str()) {
            serve_ohttp(gateway, &body)
        } else if let (Some(gateway), true) =
            (s.gateway.as_mut(), path.starts_with("/v2/ohttp-async"))
        {
            if gateway.async_refused {
                CannedResponse::status(404)
            } else {
                serve_ohttp_async(gateway, &method, &path, &headers, &body)
            }
        } else {
            s.default
                .clone()
                .unwrap_or_else(|| CannedResponse::status(500))
        }
    };

    write_response(&mut stream, &response)?;
    let _ = stream.shutdown(Shutdown::Both);
    Ok(())
}

fn write_response(stream: &mut TcpStream, response: &CannedResponse) -> std::io::Result<()> {
    let status_text = match response.status {
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        204 => "No Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        409 => "Conflict",
        413 => "Payload Too Large",
        426 => "Upgrade Required",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        _ => "OK",
    };

    let mut head = format!(
        "HTTP/1.1 {} {}\r\nContent-Length: {}\r\nConnection: close\r\n",
        response.status,
        status_text,
        response.body.len(),
    );
    let mut has_content_type = false;
    for (name, value) in &response.headers {
        if name.eq_ignore_ascii_case("content-type") {
            has_content_type = true;
        }
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    if !has_content_type && !response.body.is_empty() {
        head.push_str("Content-Type: application/octet-stream\r\n");
    }
    head.push_str("\r\n");

    stream.write_all(head.as_bytes())?;
    stream.write_all(&response.body)?;
    stream.flush()?;
    Ok(())
}
