// allow(large_file)
// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! HTTP Transport for Relay v2 Protocol
//!
//! Sync HTTP client using `ureq` for the v2 relay API.
//! Replaces WebSocket for relay communication — request/response model
//! suited for contact card sync (not real-time chat).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use serde::Serialize;
use vauchi_protocol::escrow::{EscrowMessage, EscrowResponse};
use vauchi_protocol::v2::{
    FetchedBlob, V2AckRequest, V2ExchangeClaimRequest, V2ExchangeCompleteRequest,
    V2ExchangeOfferRequest, V2FetchRequest, V2GuardianDeleteRequest, V2GuardianEntry,
    V2GuardianQueryRequest, V2GuardianStoreRequest, V2PurgeRequest, V2RecoveryStoreRequest,
    V2Response, V2SendRequest,
};

use super::error::NetworkError;
use super::ohttp_key_trust::{HeldOhttpKey, accept_signed_key};
use crate::clock::Clock;
#[cfg(any(test, feature = "testing"))]
use crate::crash_point;
use crate::version::{APP_COMPAT_VERSION, VersionPolicy};
use vauchi_protocol::ohttp_key::{
    AnchorRollover, MAX_RECORD_BYTES, MAX_ROLLOVER_CHAIN, ROLLOVER_BYTES, SignedKeyConfig,
    decode_rollover_chain,
};

/// Default retry delay when the server doesn't specify Retry-After.
const DEFAULT_RATE_LIMIT_RETRY_SECS: u64 = 10;

/// Convert a relay error response to the appropriate NetworkError.
/// Detects rate limit errors by checking the error string.
fn response_error(action: &str, error_msg: &str) -> NetworkError {
    if error_msg.contains("rate limit") || error_msg.contains("quota exceeded") {
        NetworkError::RateLimited {
            retry_after_secs: DEFAULT_RATE_LIMIT_RETRY_SECS,
        }
    } else {
        NetworkError::InvalidMessage(format!("{action} failed: {error_msg}"))
    }
}
use super::ohttp_client::OhttpClient;
use super::pinning::PinnedCertificate;
use super::transport::ProxyConfig;

mod cohort;
mod content;
mod delayed;
pub(crate) use delayed::PendingFetch;
pub use delayed::{
    Collected, DelayWindowAdvert, DelayedRequests, MAX_PENDING_POLLS, PendingOhttp,
    parse_delay_window,
};

/// Configuration for the HTTP transport.
#[derive(Debug, Clone)]
pub struct HttpTransportConfig {
    /// Base URL of the relay (or OHTTP relay).
    /// Example: `https://ohttp-relay.example.com`
    pub relay_url: String,
    /// Request timeout in milliseconds.
    pub timeout_ms: u64,
    /// Optional SOCKS5 or HTTP CONNECT proxy.
    pub proxy: ProxyConfig,
    /// Allow direct (non-OHTTP) data requests.
    ///
    /// When `false` (default), `post_action` returns an error if OHTTP is not
    /// configured. This prevents accidental IP leaks. Set to `true` only for
    /// testing or when the user explicitly opts in.
    pub allow_direct: bool,
    /// SPKI SHA-256 pins for the TLS leaf certificate.
    ///
    /// When non-empty, every TLS connection verifies the server's SPKI
    /// against these pins after standard CA validation. Fail-closed on
    /// mismatch. Empty means no pinning (CA-only validation).
    pub pinned_certs: Vec<PinnedCertificate>,
}

impl Default for HttpTransportConfig {
    fn default() -> Self {
        Self {
            relay_url: String::new(),
            timeout_ms: 30_000,
            proxy: ProxyConfig::None,
            allow_direct: false,
            pinned_certs: Vec::new(),
        }
    }
}

impl HttpTransportConfig {
    /// Test-only constructor that sets `allow_direct: true` with no pins
    /// or proxy, so tests can hit a local relay over plain HTTP.
    ///
    /// Production callers must never use this — `allow_direct: true` leaks
    /// the client's source IP to the relay, defeating ADR-037. The CI
    /// `check-no-allow-direct` lint treats every non-test `allow_direct: true`
    /// as a hard failure; this helper exists so tests do not trip it, and
    /// the lint's allow-list explicitly names `for_testing`.
    ///
    /// Not feature-gated because downstream test binaries (vauchi-platform,
    /// e2e) consume vauchi-core as a regular dependency where `cfg(test)`
    /// is not active; the lint guard is the real enforcement mechanism.
    pub fn for_testing(relay_url: impl Into<String>, timeout_ms: u64) -> Self {
        Self {
            relay_url: relay_url.into(),
            timeout_ms,
            proxy: ProxyConfig::None,
            allow_direct: true,
            pinned_certs: Vec::new(),
        }
    }
}

/// HTTP transport for relay v2 protocol.
///
/// Uses `ureq` (sync HTTP) — no async runtime required. Each method
/// is a single HTTP request/response round-trip.
///
/// When an [`OhttpClient`] is set, all data requests (send, fetch, ack,
/// register, purge) are encrypted via OHTTP and sent to `/v2/ohttp`.
/// Health checks always use the direct endpoint.
pub struct HttpTransport {
    config: HttpTransportConfig,
    agent: Result<ureq::Agent, NetworkError>,
    /// Behind a lock so a stale-key rejection can swap in a freshly
    /// fetched key from `&self` request paths (`post_action`), which is
    /// where the relay's 24 h key rotation surfaces. A read guard is held
    /// across the round-trip, so concurrent requests still proceed.
    ohttp: RwLock<Option<OhttpClient>>,
    last_version_policy: Mutex<Option<VersionPolicy>>,
    /// The outer relay's delayed-path advertisement (#628 D-F6 amendment).
    delay_window_advert: Mutex<Option<delayed::DelayWindowAdvert>>,
    /// Count of `post_action` calls that took the direct-HTTP branch
    /// because OHTTP was not configured. Every tick represents one
    /// request where the relay saw the client's source IP — a privacy
    /// degradation. Frontends and diagnostics should surface this
    /// counter; the 2026-04-17 audit remediation (problem record
    /// `2026-04-17-ohttp-allow-direct-fallback`) defines the expected
    /// steady-state value as zero.
    direct_fallback_count: AtomicU64,
    /// Set when the relay has an OHTTP anchor (#288): a refetched key is
    /// then taken only from a signed record that chains to it.
    signed: Mutex<Option<SignedOhttp>>,
    /// Spaces every request to the outer relay, which limits each address
    /// (private#912).
    pacer: Arc<crate::network::request_pacer::RequestPacer>,
    request_window: Option<(Arc<dyn Clock>, u64, u64)>,
}

/// What an anchored transport needs to accept the next signed key.
struct SignedOhttp {
    anchor: [u8; 32],
    held: HeldOhttpKey,
    clock: Arc<dyn Clock>,
}

impl HttpTransport {
    /// Creates a new HTTP transport with the given configuration.
    ///
    /// The ureq agent (with proxy and timeout) is built once and reused
    /// for all requests, enabling TCP/TLS connection pooling.
    pub fn new(config: HttpTransportConfig) -> Self {
        let agent = Self::build_agent_from_config(&config);
        Self {
            config,
            agent,
            ohttp: RwLock::new(None),
            last_version_policy: Mutex::new(None),
            delay_window_advert: Mutex::new(None),
            direct_fallback_count: AtomicU64::new(0),
            signed: Mutex::new(None),
            pacer: Arc::new(crate::network::request_pacer::RequestPacer::ohttp()),
            request_window: None,
        }
    }

    /// Paces requests to the outer relay on the caller's clock and sleeper,
    /// so a client with injected time never sleeps for real.
    pub fn with_pacer(mut self, pacer: Arc<crate::network::request_pacer::RequestPacer>) -> Self {
        self.pacer = pacer;
        self
    }

    #[cfg(feature = "notice-core")]
    pub(crate) fn with_request_window(
        mut self,
        clock: Arc<dyn Clock>,
        since: u64,
        seconds: u64,
    ) -> Self {
        self.request_window = Some((clock, since, seconds));
        self
    }

    fn check_request_window(&self) -> Result<(), NetworkError> {
        if let Some((clock, since, seconds)) = &self.request_window {
            let now = clock.unix_seconds();
            if now < *since || now - since >= *seconds {
                return Err(NetworkError::Timeout);
            }
        }
        Ok(())
    }

    /// Number of requests that have fallen back to direct HTTP because
    /// OHTTP was not configured. See the `direct_fallback_count` field
    /// docstring for the privacy interpretation.
    pub fn direct_fallback_count(&self) -> u64 {
        self.direct_fallback_count.load(Ordering::Relaxed)
    }

    /// Set the OHTTP client for encrypted requests.
    ///
    /// When set, all data requests are encrypted via OHTTP. Call with a fresh
    /// client when the gateway key rotates (HTTP 400 on stale key).
    ///
    /// The key is installed unverified, and a transport given only this key
    /// does not refetch after a rejection. A relay's real key goes through
    /// [`Self::set_signed_ohttp`], which keeps every refetch signed (#288).
    pub fn set_ohttp(&mut self, client: OhttpClient) {
        *self.ohttp_slot() = Some(client);
    }

    /// Install `held`, a key already accepted under `anchor` (#288), and
    /// from now on refetch keys only as signed records chaining to
    /// `anchor`, checked against `clock` — never `/v2/ohttp-key`.
    pub fn set_signed_ohttp(
        &mut self,
        anchor: [u8; 32],
        held: HeldOhttpKey,
        clock: Arc<dyn Clock>,
    ) -> Result<(), NetworkError> {
        let client = OhttpClient::new(held.key_config.clone())?;
        *self.ohttp_slot() = Some(client);
        *self.signed_slot() = Some(SignedOhttp {
            anchor,
            held,
            clock,
        });
        Ok(())
    }

    /// The signed key this transport holds, if it is anchored.
    pub fn held_ohttp_key(&self) -> Option<HeldOhttpKey> {
        self.signed_slot()
            .as_ref()
            .map(|signed| signed.held.clone())
    }

    /// Remove the OHTTP client, reverting to direct HTTP requests.
    ///
    /// Use when key bootstrap fails during rotation and the transport needs
    /// to fall back to re-fetching the key before re-enabling OHTTP.
    pub fn clear_ohttp(&mut self) {
        *self.ohttp_slot() = None;
        *self.signed_slot() = None;
    }

    fn signed_slot(&self) -> std::sync::MutexGuard<'_, Option<SignedOhttp>> {
        self.signed
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Returns whether OHTTP encryption is active.
    pub fn has_ohttp(&self) -> bool {
        self.ohttp_reader().is_some()
    }

    /// Read guard over the OHTTP client. Poisoning would mean a panic
    /// while the lock was held, which nothing here can do — it only moves
    /// and reads the client — so recovering beats propagating.
    fn ohttp_reader(&self) -> std::sync::RwLockReadGuard<'_, Option<OhttpClient>> {
        self.ohttp
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Write guard over the OHTTP client. See [`Self::ohttp_reader`].
    fn ohttp_slot(&self) -> std::sync::RwLockWriteGuard<'_, Option<OhttpClient>> {
        self.ohttp
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Returns the relay URL.
    pub fn relay_url(&self) -> &str {
        &self.config.relay_url
    }

    /// Returns the proxy configuration.
    pub fn proxy(&self) -> &ProxyConfig {
        &self.config.proxy
    }

    /// Returns the last version policy received from the relay.
    ///
    /// Updated after every successful HTTP response that includes version headers.
    pub fn last_version_policy(&self) -> Option<VersionPolicy> {
        self.last_version_policy.lock().ok()?.clone()
    }

    /// Fetch the version policy from the CDN manifest.
    ///
    /// Returns `None` on any failure (network, parse, etc.) — callers
    /// should fall back to the relay's inline headers.
    pub fn fetch_cdn_version_policy(&self) -> Option<VersionPolicy> {
        const CDN_URL: &str = "https://version.vauchi.app/v1/policy.json";
        let agent = self.agent.as_ref().ok()?;
        let resp = self.sent(agent.get(CDN_URL).call()).ok()?;
        let body: String = resp.into_body().read_to_string().ok()?;
        VersionPolicy::from_cdn_json(&body).ok()
    }

    /// Fetch the gateway's signed key record (#288). Like the key, it is a
    /// bootstrap fetch outside OHTTP; the record is decoded here and
    /// verified by the caller against the relay's anchor.
    pub fn fetch_signed_ohttp_key(&self) -> Result<SignedKeyConfig, NetworkError> {
        let body = self.fetch_key_body(
            "/v2/ohttp-key-signed",
            "application/vnd.vauchi.ohttp-key-signed",
            MAX_RECORD_BYTES,
        )?;
        SignedKeyConfig::decode(&body)
            .map_err(|e| NetworkError::InvalidMessage(format!("signed OHTTP key record: {e}")))
    }

    /// GET the relay's anchor rollover chain (#288 decision 0.13); 404
    /// ("no rollover") surfaces as an error like any other failure.
    pub fn fetch_anchor_rollover(&self) -> Result<Vec<AnchorRollover>, NetworkError> {
        let body = self.fetch_key_body(
            "/v2/ohttp-anchor-rollover",
            "application/vnd.vauchi.ohttp-anchor-rollover",
            1 + MAX_ROLLOVER_CHAIN * ROLLOVER_BYTES,
        )?;
        decode_rollover_chain(&body)
            .map_err(|e| NetworkError::InvalidMessage(format!("OHTTP anchor rollover: {e}")))
    }

    /// GET `path` and return its body, refusing any other content type, an
    /// empty body, and anything over `max_bytes` (DC-04).
    fn fetch_key_body(
        &self,
        path: &str,
        content_type_expected: &str,
        max_bytes: usize,
    ) -> Result<Vec<u8>, NetworkError> {
        let agent = self.agent.as_ref().map_err(|e| e.clone())?;
        let url = format!("{}{path}", self.config.relay_url);
        let resp = self.sent(
            agent
                .get(&url)
                .header("X-App-Compat-Version", &APP_COMPAT_VERSION.to_string())
                .call(),
        )?;
        let policy = self.check_response_status(&resp)?;
        if let (Some(p), Ok(mut stored)) = (policy, self.last_version_policy.lock()) {
            *stored = Some(p);
        }
        let content_type = resp
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next())
            .map(str::trim);
        if !content_type.is_some_and(|value| value.eq_ignore_ascii_case(content_type_expected)) {
            return Err(NetworkError::InvalidMessage(format!(
                "OHTTP key response must use {content_type_expected}"
            )));
        }

        let mut response_body = resp.into_body();
        let body = response_body
            .with_config()
            .limit((max_bytes + 1) as u64)
            .read_to_vec()
            .map_err(|error| match error {
                ureq::Error::BodyExceedsLimit(_) => NetworkError::InvalidMessage(format!(
                    "OHTTP key response exceeds {max_bytes} bytes"
                )),
                other => NetworkError::ConnectionFailed(other.to_string()),
            })?;
        if body.len() > max_bytes {
            return Err(NetworkError::InvalidMessage(format!(
                "OHTTP key response exceeds {max_bytes} bytes"
            )));
        }
        if body.is_empty() {
            return Err(NetworkError::InvalidMessage(
                "empty OHTTP key response".into(),
            ));
        }
        Ok(body)
    }

    /// Checks if the relay is reachable.
    pub fn health_check(&self) -> Result<(), NetworkError> {
        let url = format!("{}/v2/health", self.config.relay_url);
        let resp: V2Response = self.get_json(&url)?;
        if resp.status == "ok" {
            Ok(())
        } else {
            Err(NetworkError::InvalidMessage(format!(
                "health check failed: {}",
                resp.error.unwrap_or_default()
            )))
        }
    }

    /// Sends an encrypted update to a recipient's mailbox.
    #[tracing::instrument(level = "debug", skip_all, fields(ct_b64_len = ciphertext_b64.len()), name = "http.send_update")]
    pub fn send_update(
        &self,
        recipient_id: &str,
        ciphertext_b64: &str,
        origin_hint: Option<String>,
    ) -> Result<String, NetworkError> {
        // Dev instrumentation (F4 send-size diagnosis): a single send whose
        // ciphertext approaches the OHTTP relay request cap points at an
        // unbounded-by-bytes payload upstream (e.g. an owner-sync batch bounded
        // only by item count). Logged at WARN so it surfaces in e2e subprocess
        // traces; recipient prefix distinguishes device-scoped from contact
        // mailboxes without leaking the full rotating token.
        if ciphertext_b64.len() >= 32 * 1024 {
            let recipient_prefix: String = recipient_id.chars().take(8).collect();
            tracing::warn!(
                target: "vauchi::send",
                ciphertext_b64_bytes = ciphertext_b64.len(),
                recipient_prefix = %recipient_prefix,
                "large send payload approaching OHTTP request cap"
            );
        }
        let req = V2SendRequest {
            recipient_id: recipient_id.to_string(),
            ciphertext: ciphertext_b64.to_string(),
            origin_hint,
        };
        let resp = self.post_action("send", &req)?;
        if resp.status == "ok" {
            resp.blob_id
                .ok_or_else(|| NetworkError::InvalidMessage("missing blob_id in response".into()))
        } else {
            Err(response_error("send", &resp.error.unwrap_or_default()))
        }
    }

    /// Fetches pending blobs for the given mailbox tokens.
    #[tracing::instrument(level = "debug", skip_all, fields(token_count = mailbox_tokens.len()), name = "http.fetch")]
    /// Fetches a page of pending blobs for the given mailbox tokens. For
    /// paginated draining under the OHTTP forward cap, use [`Self::fetch_page`],
    /// which also reports whether the relay truncated the response.
    pub fn fetch(&self, mailbox_tokens: &[String]) -> Result<Vec<FetchedBlob>, NetworkError> {
        self.fetch_page(mailbox_tokens)
            .map(|(blobs, _truncated)| blobs)
    }

    /// Fetches one page of pending blobs. The `bool` is `truncated`: `true`
    /// when the relay capped this page under the OHTTP forward limit and more
    /// blobs remain (the caller re-fetches after ACK-removing this page).
    pub fn fetch_page(
        &self,
        mailbox_tokens: &[String],
    ) -> Result<(Vec<FetchedBlob>, bool), NetworkError> {
        let req = V2FetchRequest {
            mailbox_tokens: mailbox_tokens.to_vec(),
        };
        let resp = self.post_action("fetch", &req)?;
        if resp.status == "ok" {
            Ok((resp.blobs.unwrap_or_default(), resp.truncated))
        } else {
            Err(response_error("fetch", &resp.error.unwrap_or_default()))
        }
    }

    /// Acknowledges receipt of a blob (removes it from the relay).
    pub fn acknowledge(&self, recipient_id: &str, blob_id: &str) -> Result<bool, NetworkError> {
        let req = V2AckRequest {
            recipient_id: recipient_id.to_string(),
            blob_id: blob_id.to_string(),
        };
        let resp = self.post_action("ack", &req)?;
        if resp.status == "ok" {
            Ok(resp.acknowledged.unwrap_or(false))
        } else {
            Err(response_error("ack", &resp.error.unwrap_or_default()))
        }
    }

    /// Purges the mailbox addressed by `public_key`.
    ///
    /// Requires Ed25519 signature authentication (same as relay-side verification).
    /// Returns the number of blobs deleted by the relay, if reported.
    pub fn purge(
        &self,
        public_key: &str,
        purge_token: &str,
        signature: &str,
        timestamp: u64,
    ) -> Result<Option<usize>, NetworkError> {
        self.purge_scoped(public_key, purge_token, signature, timestamp, false)
    }

    /// Purges like [`Self::purge`], and with `erase_guardian_set` also the
    /// signer's guardian set; the signature must cover that choice (#711).
    pub fn purge_scoped(
        &self,
        public_key: &str,
        purge_token: &str,
        signature: &str,
        timestamp: u64,
        erase_guardian_set: bool,
    ) -> Result<Option<usize>, NetworkError> {
        let req = V2PurgeRequest {
            public_key: public_key.to_string(),
            purge_token: purge_token.to_string(),
            signature: signature.to_string(),
            timestamp,
            erase_guardian_set,
        };
        let resp = self.post_action("purge", &req)?;
        if resp.status == "ok" {
            Ok(resp.blobs_deleted)
        } else {
            Err(response_error("purge", &resp.error.unwrap_or_default()))
        }
    }

    /// Posts an exchange offer payload to the relay.
    ///
    /// Returns the exchange code on success, which the initiator displays
    /// as a short numeric code for the other party to enter.
    pub fn exchange_offer(
        &self,
        payload_b64: &str,
        expires_secs: Option<u64>,
    ) -> Result<String, NetworkError> {
        let req = V2ExchangeOfferRequest {
            payload: payload_b64.to_string(),
            expires_secs,
        };
        let resp = self.post_action("exchange_offer", &req)?;
        if resp.status == "ok" {
            resp.code
                .ok_or_else(|| NetworkError::InvalidMessage("missing code in response".into()))
        } else {
            Err(response_error(
                "exchange_offer",
                &resp.error.unwrap_or_default(),
            ))
        }
    }

    /// Claims an exchange offer by code, submitting the responder's payload.
    ///
    /// Returns the initiator's payload (from the offer) on success.
    pub fn exchange_claim(&self, code: &str, response_b64: &str) -> Result<String, NetworkError> {
        let req = V2ExchangeClaimRequest {
            code: code.to_string(),
            response: response_b64.to_string(),
        };
        let resp = self.post_action("exchange_claim", &req)?;
        if resp.status == "ok" {
            resp.payload
                .ok_or_else(|| NetworkError::InvalidMessage("missing payload in response".into()))
        } else {
            Err(response_error(
                "exchange_claim",
                &resp.error.unwrap_or_default(),
            ))
        }
    }

    /// Polls for the responder's payload after the initiator's offer has been claimed.
    ///
    /// Returns `Ok(Some(payload))` when the responder has claimed the offer,
    /// `Ok(None)` when the offer has not yet been claimed ("not yet claimed"),
    /// or an error for other failure cases.
    pub fn exchange_complete(&self, code: &str) -> Result<Option<String>, NetworkError> {
        let req = V2ExchangeCompleteRequest {
            code: code.to_string(),
        };
        let resp = self.post_action("exchange_complete", &req);
        match resp {
            Ok(r) if r.status == "ok" => Ok(r.response),
            Ok(r) => {
                let err_msg = r.error.unwrap_or_default();
                if err_msg.contains("not yet claimed") {
                    Ok(None)
                } else {
                    Err(response_error("exchange_complete", &err_msg))
                }
            }
            Err(e) => Err(e),
        }
    }

    /// Stores a recovery proof on the relay.
    ///
    /// The proof is opaque to the relay (encrypted). Keyed by a hash of
    /// the old identity's public key. Without an owner the relay keeps it
    /// until it expires; see [`Self::recovery_store_owned`].
    pub fn recovery_store(&self, key_hash: &str, proof_data_b64: &str) -> Result<(), NetworkError> {
        self.post_recovery_store(V2RecoveryStoreRequest {
            key_hash: key_hash.to_string(),
            proof_data: proof_data_b64.to_string(),
            owner_pk: None,
            timestamp: None,
            signature: None,
        })
    }

    /// Stores a recovery proof signed by `owner_pk`, so the relay erases it
    /// on that identity's purge (#711).
    pub fn recovery_store_owned(
        &self,
        key_hash: &str,
        proof_data_b64: &str,
        owner_pk: &str,
        timestamp: u64,
        signature: &str,
    ) -> Result<(), NetworkError> {
        self.post_recovery_store(V2RecoveryStoreRequest {
            key_hash: key_hash.to_string(),
            proof_data: proof_data_b64.to_string(),
            owner_pk: Some(owner_pk.to_string()),
            timestamp: Some(timestamp),
            signature: Some(signature.to_string()),
        })
    }

    fn post_recovery_store(&self, req: V2RecoveryStoreRequest) -> Result<(), NetworkError> {
        let resp = self.post_action("recovery_store", &req)?;
        if resp.status == "ok" {
            Ok(())
        } else {
            Err(response_error(
                "recovery_store",
                &resp.error.unwrap_or_default(),
            ))
        }
    }

    /// Perform a single relay escrow round-trip (ADR-049).
    ///
    /// Builds the `escrow`-routed request from an [`EscrowMessage`] — the
    /// message's serde tag is `action`, renamed here to `escrow_action`
    /// so the relay's outer routing `action = "escrow"` is not shadowed —
    /// and parses the [`EscrowResponse`]. Escrow is OHTTP-only in
    /// production; the direct-HTTP branch exists for the in-process test
    /// relay (and exposes the source IP, like every direct call).
    pub fn escrow(&self, message: &EscrowMessage) -> Result<EscrowResponse, NetworkError> {
        let mut body = serde_json::to_value(message)
            .map_err(|e| NetworkError::Serialization(e.to_string()))?;
        if let Some(obj) = body.as_object_mut()
            && let Some(action) = obj.remove("action")
        {
            obj.insert("escrow_action".to_string(), action);
        }

        // Deliberately not binding the read guard: the refresh path needs the
        // write lock, and `RwLock` is not reentrant.
        let value: serde_json::Value = if self.ohttp_reader().is_some() {
            self.post_via_ohttp_refreshing_stale_key("escrow", &body)?
        } else if self.config.allow_direct {
            self.direct_fallback_count.fetch_add(1, Ordering::Relaxed);
            let url = format!("{}/v2/escrow", self.config.relay_url);
            self.post_json(&url, &body)?
        } else {
            return Err(NetworkError::ConnectionFailed(
                "OHTTP not configured and direct connections are disabled".into(),
            ));
        };

        // The relay returns a bare EscrowResponse on success, or
        // {"status":"error","error":...} on rejection (rate limit, bad
        // payload). Surface the latter explicitly rather than letting it
        // fail EscrowResponse deserialization opaquely.
        if value.get("status").and_then(|s| s.as_str()) == Some("error") {
            let detail = value
                .get("error")
                .and_then(|e| e.as_str())
                .unwrap_or("escrow request rejected")
                .to_string();
            return Err(NetworkError::InvalidMessage(detail));
        }
        serde_json::from_value(value).map_err(|e| NetworkError::Serialization(e.to_string()))
    }

    /// Stores (replaces) all guardian entries for a hash.
    ///
    /// Guardian queries go through OHTTP to prevent the relay from correlating
    /// the uploading device with the guardian hash.
    pub fn guardian_store(
        &self,
        guardian_hash: &str,
        entries: Vec<V2GuardianEntry>,
        designator_pk: &str,
        timestamp: u64,
        signature: &str,
    ) -> Result<(), NetworkError> {
        let req = V2GuardianStoreRequest {
            guardian_hash: guardian_hash.to_string(),
            entries,
            designator_pk: designator_pk.to_string(),
            timestamp,
            signature: signature.to_string(),
        };
        let resp = self.post_action("guardian_store", &req)?;
        if resp.status == "ok" {
            Ok(())
        } else {
            Err(response_error(
                "guardian_store",
                &resp.error.unwrap_or_default(),
            ))
        }
    }

    /// Queries guardian entries by hash.
    ///
    /// Returns the encrypted entries (opaque blobs). The caller decrypts
    /// using their X25519 secret key.
    pub fn guardian_query(
        &self,
        guardian_hash: &str,
    ) -> Result<Vec<V2GuardianEntry>, NetworkError> {
        let req = V2GuardianQueryRequest {
            guardian_hash: guardian_hash.to_string(),
        };
        let resp = self.post_action("guardian_query", &req)?;
        if resp.status == "ok" {
            Ok(resp.guardians.unwrap_or_default())
        } else {
            Err(response_error(
                "guardian_query",
                &resp.error.unwrap_or_default(),
            ))
        }
    }

    /// Deletes all guardian entries for a hash (identity purge).
    pub fn guardian_delete(
        &self,
        guardian_hash: &str,
        designator_pk: &str,
        timestamp: u64,
        signature: &str,
    ) -> Result<(), NetworkError> {
        let req = V2GuardianDeleteRequest {
            guardian_hash: guardian_hash.to_string(),
            designator_pk: designator_pk.to_string(),
            timestamp,
            signature: signature.to_string(),
        };
        let resp = self.post_action("guardian_delete", &req)?;
        if resp.status == "ok" {
            Ok(())
        } else {
            Err(response_error(
                "guardian_delete",
                &resp.error.unwrap_or_default(),
            ))
        }
    }

    /// Post a request, routing through OHTTP if configured.
    ///
    /// When OHTTP is active: serializes as `{"action": action, ...fields}`,
    /// encrypts, POSTs to `/v2/ohttp`, decrypts response.
    /// When OHTTP is not active and `allow_direct` is true: POSTs JSON directly.
    /// When OHTTP is not active and `allow_direct` is false: returns error
    /// (fail-closed — prevents accidental IP leaks).
    fn post_action<Req: Serialize>(
        &self,
        action: &str,
        body: &Req,
    ) -> Result<V2Response, NetworkError> {
        if self.ohttp_reader().is_some() {
            return self.post_via_ohttp_refreshing_stale_key(action, body);
        }
        if self.config.allow_direct {
            // Direct-HTTP fallback exposes the caller's source IP to the
            // relay. Count every occurrence so diagnostics can detect
            // the privacy regression (see `direct_fallback_count`).
            self.direct_fallback_count.fetch_add(1, Ordering::Relaxed);
            let url = format!("{}/v2/{action}", self.config.relay_url);
            return self.post_json(&url, body);
        }
        Err(NetworkError::ConnectionFailed(
            "OHTTP not configured and direct connections are disabled".into(),
        ))
    }

    /// Post via OHTTP, refetching the gateway key and retrying once when the
    /// relay refuses our key id.
    ///
    /// The relay rotates its OHTTP key (`RELAY_OHTTP_KEY_ROTATION_HOURS`), so
    /// a client holding the previous id is told "the key ID was invalid".
    /// Without recovery here, every OHTTP caller *except* sync stays broken
    /// until reinstall: `api::vauchi::sync_http` carries its own
    /// evict-refetch-retry, so sync self-heals after each rotation while
    /// device linking did not (2026-05-25-relay-ohttp-forward-hop-502).
    ///
    /// `escrow` calls this directly rather than through `post_action`
    /// because it posts a bare `EscrowResponse` instead of a `V2Response` —
    /// which is why it stayed broken after the device-link fix and left
    /// link-mode exchange depositing nothing.
    fn post_via_ohttp_refreshing_stale_key<Req: Serialize, Resp: serde::de::DeserializeOwned>(
        &self,
        action: &str,
        body: &Req,
    ) -> Result<Resp, NetworkError> {
        let first = {
            let guard = self.ohttp_reader();
            match guard.as_ref() {
                Some(ohttp) => self.post_via_ohttp(ohttp, action, body),
                None => return Err(NetworkError::NotConnected),
            }
        };

        match first {
            // Only an anchored transport refetches: the unsigned key an
            // outer relay could substitute is retired (#288 plan 7.5).
            Err(e) if Self::is_rejected_ohttp_key(&e) && self.signed_slot().is_some() => {
                // The read guard above is dropped before this point on
                // purpose: `RwLock` is not reentrant, so refreshing while
                // holding it would deadlock.
                self.refresh_ohttp_key()?;
                let guard = self.ohttp_reader();
                let ohttp = guard.as_ref().ok_or(NetworkError::NotConnected)?;
                self.post_via_ohttp(ohttp, action, body)
            }
            other => other,
        }
    }

    /// Fetch the next signed record and install its key once the anchor
    /// accepts it; on refusal the transport keeps the key it holds (#288).
    fn refresh_ohttp_key(&self) -> Result<(), NetworkError> {
        self.check_request_window()?;
        let (anchor, held, clock) = self
            .signed_slot()
            .as_ref()
            .map(|signed| (signed.anchor, signed.held.clone(), signed.clock.clone()))
            .ok_or(NetworkError::NotConnected)?;
        let record = self.fetch_signed_ohttp_key()?;
        let accepted = accept_signed_key(&record, &anchor, clock.unix_seconds(), Some(&held))
            .map_err(|rejection| NetworkError::InvalidMessage(rejection.to_string()))?;
        let client = OhttpClient::new(accepted.key_config.clone())?;
        *self.ohttp_slot() = Some(client);
        if let Some(signed) = self.signed_slot().as_mut() {
            signed.held = accepted;
        }
        Ok(())
    }

    /// Does this error look like the relay refusing our OHTTP key id?
    ///
    /// Unhandled statuses become `ConnectionFailed("HTTP {status}")`. The
    /// relay answers a rotated key with 400, and the OHTTP relay never
    /// forwards an upstream status, so the same condition reaches us as 502.
    /// A false positive costs one key fetch; a false negative leaves the
    /// caller broken until reinstall.
    fn is_rejected_ohttp_key(err: &NetworkError) -> bool {
        let msg = err.to_string();
        msg.contains("HTTP 400") || msg.contains("HTTP 502")
    }

    /// Build the OHTTP inner envelope JSON: merges the serialized body with
    /// `action` and `version` fields.
    fn build_ohttp_envelope<Req: Serialize>(
        action: &str,
        body: &Req,
    ) -> Result<Vec<u8>, NetworkError> {
        let mut inner =
            serde_json::to_value(body).map_err(|e| NetworkError::Serialization(e.to_string()))?;
        let Some(obj) = inner.as_object_mut() else {
            return Err(NetworkError::Serialization(
                "OHTTP inner request must serialize to a JSON object".into(),
            ));
        };
        obj.insert(
            "action".to_string(),
            serde_json::Value::String(action.to_string()),
        );
        obj.insert("version".to_string(), serde_json::Value::Number(2.into()));
        // The outer hop forwards no client header, so the gateway reads the
        // compatibility version here (relay chapter, vauchi/private#107).
        obj.insert(
            "compat_version".to_string(),
            serde_json::Value::Number(APP_COMPAT_VERSION.into()),
        );
        serde_json::to_vec(&inner).map_err(|e| NetworkError::Serialization(e.to_string()))
    }

    /// Build and pad an OHTTP request payload.
    ///
    /// Serializes the action envelope, then pads to a fixed bucket size so the
    /// OHTTP relay cannot distinguish action types by encrypted blob size.
    /// Matches relay-side `padding::unpad()` (relay/src/http_api.rs).
    fn build_padded_ohttp_payload<Req: Serialize>(
        action: &str,
        body: &Req,
    ) -> Result<Vec<u8>, NetworkError> {
        let envelope = Self::build_ohttp_envelope(action, body)?;
        Ok(crate::crypto::padding::pad(&envelope))
    }

    /// Unpad and parse an OHTTP response from the relay.
    ///
    /// The relay pads all OHTTP responses to bucket sizes before encryption
    /// (relay/src/http_api.rs). This reverses that padding before JSON parsing.
    fn parse_padded_ohttp_response<Resp: serde::de::DeserializeOwned>(
        padded: &[u8],
    ) -> Result<Resp, NetworkError> {
        if !crate::crypto::padding::is_valid_bucket_size(padded.len()) {
            return Err(NetworkError::InvalidMessage(format!(
                "OHTTP response has non-bucket size {} — possible relay bug or tampering",
                padded.len()
            )));
        }
        let unpadded = crate::crypto::padding::unpad(padded).ok_or_else(|| {
            NetworkError::InvalidMessage("invalid padding in OHTTP response".into())
        })?;
        if let Some(min_version) = Self::upgrade_required_in(&unpadded) {
            return Err(NetworkError::UpgradeRequired { min_version });
        }
        serde_json::from_slice(&unpadded).map_err(|e| NetworkError::Serialization(e.to_string()))
    }

    /// The minimum version a gateway names when it refuses this build
    /// inside the sealed answer (vauchi/private#107); `None` for any other
    /// answer.
    fn upgrade_required_in(inner_answer: &[u8]) -> Option<u16> {
        #[derive(serde::Deserialize)]
        struct Refusal {
            status: String,
            error: String,
            min_version: u16,
        }
        let refusal: Refusal = serde_json::from_slice(inner_answer).ok()?;
        (refusal.status == "error" && refusal.error == "upgrade_required")
            .then_some(refusal.min_version)
    }

    /// Encrypt a request via OHTTP and decrypt the response.
    fn post_via_ohttp<Req: Serialize, Resp: serde::de::DeserializeOwned>(
        &self,
        ohttp: &OhttpClient,
        action: &str,
        body: &Req,
    ) -> Result<Resp, NetworkError> {
        self.check_request_window()?;
        let padded_payload = Self::build_padded_ohttp_payload(action, body)?;

        // Encrypt padded payload
        let (encrypted, response_decryptor) = ohttp.encapsulate(&padded_payload)?;

        // POST encrypted blob
        let agent = self.get_agent()?;
        let ohttp_url = format!("{}/v2/ohttp", self.config.relay_url);
        self.pacer.pace();
        self.check_request_window()?;
        #[cfg(any(test, feature = "testing"))]
        crash_point::point("before a relay request");
        let resp = self.sent(
            agent
                .post(&ohttp_url)
                .header("X-App-Compat-Version", &APP_COMPAT_VERSION.to_string())
                .content_type("message/ohttp-req")
                .send(encrypted),
        )?;
        #[cfg(any(test, feature = "testing"))]
        crash_point::point("after a relay request");
        self.note_delay_window(&resp);
        let policy = self.check_response_status(&resp)?;
        if let (Some(p), Ok(mut stored)) = (policy, self.last_version_policy.lock()) {
            *stored = Some(p);
        }

        // Read raw response bytes (headers already arrived, so a body read
        // failure is post-send ReceiveFailed, never ConnectionFailed; Review F2).
        let enc_response = resp
            .into_body()
            .read_to_vec()
            .map_err(|e| NetworkError::ReceiveFailed(e.to_string()))?;

        // Decrypt
        let plain_response = response_decryptor.decapsulate(&enc_response)?;

        // Unpad and parse
        Self::parse_padded_ohttp_response(&plain_response)
    }

    /// Returns a reference to the cached agent, or the construction error.
    fn get_agent(&self) -> Result<&ureq::Agent, NetworkError> {
        self.agent
            .as_ref()
            .map_err(|e| NetworkError::ConnectionFailed(e.to_string()))
    }

    /// Map a ureq transport error to [`NetworkError`].
    /// A request's outcome, mapped, and counted on the pacer as one that
    /// may have left unless the relay's certificate refused it.
    fn sent<T>(&self, outcome: Result<T, ureq::Error>) -> Result<T, NetworkError> {
        let outcome = outcome.map_err(Self::map_ureq_error);
        if !matches!(outcome, Err(NetworkError::RelayNotVerified)) {
            self.pacer.note_a_request_that_may_have_left();
        }
        outcome
    }

    pub(super) fn map_ureq_error(e: ureq::Error) -> NetworkError {
        if let Some(cause) = super::tls_pinning::certificate_refusal(&e) {
            tracing::warn!(%cause, "relay certificate not verified");
            return NetworkError::RelayNotVerified;
        }
        match e {
            ureq::Error::Timeout(_) => NetworkError::Timeout,
            other => NetworkError::ConnectionFailed(other.to_string()),
        }
    }

    /// Check the HTTP status code and extract version policy from headers.
    ///
    /// Must be called before consuming the response body.
    /// Extracts version headers on every response, then maps non-2xx to errors.
    fn check_response_status(
        &self,
        resp: &ureq::http::Response<ureq::Body>,
    ) -> Result<Option<VersionPolicy>, NetworkError> {
        let policy = Self::extract_version_policy(resp);

        let status = resp.status().as_u16();
        match status {
            200..=299 => Ok(policy),
            426 => {
                let min_version = resp
                    .headers()
                    .get("X-Min-Version")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.parse::<u16>().ok())
                    .unwrap_or(0);
                Err(NetworkError::UpgradeRequired { min_version })
            }
            429 => {
                let retry_after_secs = resp
                    .headers()
                    .get("Retry-After")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(DEFAULT_RATE_LIMIT_RETRY_SECS);
                Err(NetworkError::RateLimited { retry_after_secs })
            }
            _ => Err(NetworkError::ConnectionFailed(format!("HTTP {status}"))),
        }
    }

    /// Extract version policy from response headers. Returns `None` if no
    /// version headers are present.
    fn extract_version_policy(resp: &ureq::http::Response<ureq::Body>) -> Option<VersionPolicy> {
        let min = resp
            .headers()
            .get("X-Min-Version")
            .and_then(|v| v.to_str().ok());
        let warn = resp
            .headers()
            .get("X-Warn-Version")
            .and_then(|v| v.to_str().ok());
        let deadline = resp
            .headers()
            .get("X-Upgrade-Deadline")
            .and_then(|v| v.to_str().ok());

        let policy = VersionPolicy::from_headers(min, warn, deadline);
        if policy.is_none_policy() {
            None
        } else {
            Some(policy)
        }
    }

    fn post_json<Req: Serialize, Resp: serde::de::DeserializeOwned>(
        &self,
        url: &str,
        body: &Req,
    ) -> Result<Resp, NetworkError> {
        let agent = self.get_agent()?;
        let resp = self.sent(
            agent
                .post(url)
                .header("X-App-Compat-Version", &APP_COMPAT_VERSION.to_string())
                .send_json(body),
        )?;
        let policy = self.check_response_status(&resp)?;
        if let (Some(p), Ok(mut stored)) = (policy, self.last_version_policy.lock()) {
            *stored = Some(p);
        }

        resp.into_body()
            .read_json::<Resp>()
            .map_err(|e| NetworkError::Serialization(e.to_string()))
    }

    fn get_json<Resp: serde::de::DeserializeOwned>(&self, url: &str) -> Result<Resp, NetworkError> {
        let agent = self.get_agent()?;
        let resp = self.sent(
            agent
                .get(url)
                .header("X-App-Compat-Version", &APP_COMPAT_VERSION.to_string())
                .call(),
        )?;
        let policy = self.check_response_status(&resp)?;
        if let (Some(p), Ok(mut stored)) = (policy, self.last_version_policy.lock()) {
            *stored = Some(p);
        }

        resp.into_body()
            .read_json::<Resp>()
            .map_err(|e| NetworkError::Serialization(e.to_string()))
    }

    /// Build an agent from config. Called once at construction.
    ///
    /// When `pinned_certs` is non-empty, uses a custom rustls `ServerCertVerifier`
    /// that does WebPKI + SPKI pin verification (fail-closed on mismatch).
    fn build_agent_from_config(config: &HttpTransportConfig) -> Result<ureq::Agent, NetworkError> {
        let timeout = Duration::from_millis(config.timeout_ms);

        if !config.pinned_certs.is_empty() {
            // Use pinned agent with custom TLS verifier
            let proxy = Self::build_proxy_from_config(config)?;
            return super::tls_pinning::build_pinned_agent(&config.pinned_certs, timeout, proxy);
        }

        // Standard agent (no pinning); like the pinned one, it follows no
        // redirect.
        let mut builder = ureq::Agent::config_builder()
            .timeout_global(Some(timeout))
            .http_status_as_error(false)
            .max_redirects(0);

        if let Some(proxy) = Self::build_proxy_from_config(config)? {
            builder = builder.proxy(Some(proxy));
        }

        Ok(builder.build().new_agent())
    }

    fn build_proxy_from_config(
        config: &HttpTransportConfig,
    ) -> Result<Option<ureq::Proxy>, NetworkError> {
        match &config.proxy {
            ProxyConfig::None => Ok(None),
            ProxyConfig::Socks5 {
                host,
                port,
                username,
                password,
            } => {
                let pb = ureq::Proxy::builder(ureq::ProxyProtocol::Socks5)
                    .host(host)
                    .port(*port);
                let pb = if let (Some(u), Some(p)) = (username, password) {
                    pb.username(u).password(p)
                } else {
                    pb
                };
                let proxy = pb.build().map_err(|e| {
                    NetworkError::ConnectionFailed(format!("SOCKS5 proxy config error: {e}"))
                })?;
                Ok(Some(proxy))
            }
            ProxyConfig::HttpConnect { host, port } => {
                let proxy = ureq::Proxy::builder(ureq::ProxyProtocol::Http)
                    .host(host)
                    .port(*port)
                    .build()
                    .map_err(|e| {
                        NetworkError::ConnectionFailed(format!("HTTP proxy config error: {e}"))
                    })?;
                Ok(Some(proxy))
            }
        }
    }
}

// INLINE_TEST_REQUIRED: tests use private HttpTransport internals (config, post_action, build_ohttp_envelope)
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_http_transport_config_defaults() {
        let config = HttpTransportConfig::default();
        assert!(config.relay_url.is_empty());
        assert_eq!(config.timeout_ms, 30_000);
        assert_eq!(config.proxy, ProxyConfig::None);
        assert!(
            !config.allow_direct,
            "allow_direct must default to false (fail-closed)"
        );
    }

    #[test]
    fn test_http_transport_creation() {
        let transport = HttpTransport::new(HttpTransportConfig::for_testing(
            "http://localhost:8080",
            5000,
        ));
        assert_eq!(transport.relay_url(), "http://localhost:8080");
        assert_eq!(transport.proxy(), &ProxyConfig::None);
    }

    // @internal
    #[test]
    fn test_last_version_policy_initially_none() {
        let transport = HttpTransport::new(HttpTransportConfig::default());
        assert!(
            transport.last_version_policy().is_none(),
            "version policy must be None before any request"
        );
    }

    // @internal
    #[test]
    fn test_upgrade_required_error_format() {
        let err = NetworkError::UpgradeRequired { min_version: 5 };
        assert_eq!(err.to_string(), "Upgrade required: minimum version 5");
    }

    #[test]
    fn test_http_transport_with_socks5_config() {
        let transport = HttpTransport::new(HttpTransportConfig {
            relay_url: "http://relay.example.com".into(),
            timeout_ms: 5000,
            proxy: ProxyConfig::socks5("127.0.0.1", 1080),
            allow_direct: false,
            pinned_certs: vec![],
        });
        assert!(matches!(transport.proxy(), ProxyConfig::Socks5 { .. }));
    }

    #[test]
    fn test_health_check_connection_refused() {
        // Health check always uses direct endpoint (not OHTTP)
        let transport = HttpTransport::new(HttpTransportConfig {
            relay_url: "http://127.0.0.1:1".into(),
            timeout_ms: 1000,
            proxy: ProxyConfig::None,
            allow_direct: false,
            pinned_certs: vec![],
        });
        let result = transport.health_check();
        assert!(
            matches!(result, Err(NetworkError::ConnectionFailed(_))),
            "expected ConnectionFailed, got {result:?}"
        );
    }

    #[test]
    fn test_send_blocked_without_ohttp_or_allow_direct() {
        let transport = HttpTransport::new(HttpTransportConfig {
            relay_url: "http://127.0.0.1:1".into(),
            timeout_ms: 1000,
            proxy: ProxyConfig::None,
            allow_direct: false,
            pinned_certs: vec![],
        });
        let result = transport.send_update(&"a".repeat(64), "dGVzdA==", None);
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("OHTTP not configured"),
            "should fail-closed without OHTTP, got: {err}"
        );
    }

    #[test]
    fn test_send_update_direct_connection_refused() {
        let transport =
            HttpTransport::new(HttpTransportConfig::for_testing("http://127.0.0.1:1", 1000));
        let result = transport.send_update(&"a".repeat(64), "dGVzdA==", None);
        assert!(
            matches!(result, Err(NetworkError::ConnectionFailed(_))),
            "expected ConnectionFailed, got {result:?}"
        );
    }

    // @internal
    #[test]
    fn test_direct_fallback_count_starts_zero() {
        let transport =
            HttpTransport::new(HttpTransportConfig::for_testing("http://127.0.0.1:1", 1000));
        assert_eq!(transport.direct_fallback_count(), 0);
    }

    // @internal
    #[test]
    fn test_direct_fallback_count_increments_on_each_direct_post() {
        let transport =
            HttpTransport::new(HttpTransportConfig::for_testing("http://127.0.0.1:1", 1000));
        // Fails at network layer (connection refused), but the counter
        // must have ticked because post_action took the direct branch.
        #[allow(clippy::let_underscore_must_use)]
        let _ = transport.send_update(&"a".repeat(64), "dGVzdA==", None);
        assert_eq!(transport.direct_fallback_count(), 1);
        #[allow(clippy::let_underscore_must_use)]
        let _ = transport.send_update(&"b".repeat(64), "dGVzdA==", None);
        assert_eq!(transport.direct_fallback_count(), 2);
    }

    // @internal
    #[test]
    fn test_direct_fallback_count_stays_zero_when_blocked() {
        // allow_direct = false → post_action returns the fail-closed error
        // before reaching the direct branch. The counter must stay at zero.
        let transport = HttpTransport::new(HttpTransportConfig::default());
        #[allow(clippy::let_underscore_must_use)]
        let _ = transport.send_update(&"a".repeat(64), "dGVzdA==", None);
        assert_eq!(transport.direct_fallback_count(), 0);
    }

    #[test]
    fn test_ohttp_not_configured_by_default() {
        let transport = HttpTransport::new(HttpTransportConfig::default());
        assert!(!transport.has_ohttp());
    }

    #[test]
    fn test_set_ohttp_activates_encryption() {
        use ohttp::{KeyConfig, SymmetricSuite, hpke};

        let config = KeyConfig::new(
            0,
            hpke::Kem::X25519Sha256,
            vec![SymmetricSuite::new(
                hpke::Kdf::HkdfSha256,
                hpke::Aead::ChaCha20Poly1305,
            )],
        )
        .unwrap();
        let encoded = config.encode().unwrap();
        let ohttp_client = OhttpClient::new(encoded).unwrap();

        let mut transport = HttpTransport::new(HttpTransportConfig {
            relay_url: "http://127.0.0.1:1".into(),
            timeout_ms: 1000,
            proxy: ProxyConfig::None,
            allow_direct: false,
            pinned_certs: vec![],
        });
        assert!(!transport.has_ohttp());
        transport.set_ohttp(ohttp_client);
        assert!(transport.has_ohttp());
    }

    #[test]
    fn test_send_via_ohttp_connection_refused() {
        use ohttp::{KeyConfig, SymmetricSuite, hpke};

        let config = KeyConfig::new(
            0,
            hpke::Kem::X25519Sha256,
            vec![SymmetricSuite::new(
                hpke::Kdf::HkdfSha256,
                hpke::Aead::ChaCha20Poly1305,
            )],
        )
        .unwrap();
        let encoded = config.encode().unwrap();
        let ohttp_client = OhttpClient::new(encoded).unwrap();

        let mut transport = HttpTransport::new(HttpTransportConfig {
            relay_url: "http://127.0.0.1:1".into(),
            timeout_ms: 1000,
            proxy: ProxyConfig::None,
            allow_direct: false,
            pinned_certs: vec![],
        });
        transport.set_ohttp(ohttp_client);

        // Should try to POST to /v2/ohttp and fail (connection refused)
        let result = transport.send_update(&"a".repeat(64), "dGVzdA==", None);
        assert!(
            matches!(result, Err(NetworkError::ConnectionFailed(_))),
            "expected ConnectionFailed, got {result:?}"
        );
    }

    #[test]
    fn test_ohttp_envelope_includes_version_2() {
        #[derive(Serialize)]
        struct TestBody {
            mailbox_id: String,
        }

        let body = TestBody {
            mailbox_id: "abc123".to_string(),
        };
        let envelope_bytes =
            HttpTransport::build_ohttp_envelope("send", &body).expect("envelope must build");
        let envelope: serde_json::Value =
            serde_json::from_slice(&envelope_bytes).expect("envelope must be valid JSON");

        assert_eq!(
            envelope.get("version"),
            Some(&serde_json::Value::Number(2.into())),
            "OHTTP inner envelope must include version=2"
        );
        assert_eq!(
            envelope.get("action"),
            Some(&serde_json::Value::String("send".into())),
            "OHTTP inner envelope must include the action field"
        );
        assert_eq!(
            envelope.get("mailbox_id"),
            Some(&serde_json::Value::String("abc123".into())),
            "OHTTP inner envelope must include body fields"
        );
    }

    // ── C3: Payload padding tests ──────────────────────────────────

    // @scenario: sync:OHTTP payload padding
    #[test]
    fn test_ohttp_request_padded_to_valid_bucket() {
        use crate::crypto::padding;

        #[derive(Serialize)]
        struct TestBody {
            mailbox_id: String,
        }

        let body = TestBody {
            mailbox_id: "abc123".to_string(),
        };
        let padded = HttpTransport::build_padded_ohttp_payload("send", &body)
            .expect("padded payload must build");
        assert!(
            padding::is_valid_bucket_size(padded.len()),
            "padded request size {} must be a valid bucket",
            padded.len()
        );
    }

    // @scenario: sync:OHTTP payload padding
    #[test]
    fn test_ohttp_request_padding_roundtrips_with_relay_unpad() {
        use crate::crypto::padding;

        #[derive(Serialize)]
        struct TestBody {
            recipient_id: String,
            ciphertext: String,
        }

        let body = TestBody {
            recipient_id: "a".repeat(64),
            ciphertext: "dGVzdA==".to_string(),
        };
        let padded = HttpTransport::build_padded_ohttp_payload("send", &body)
            .expect("padded payload must build");

        // Simulate relay-side unpad (relay/src/http_api.rs:353)
        let unpadded = padding::unpad(&padded).expect("relay must be able to unpad client request");
        let parsed: serde_json::Value =
            serde_json::from_slice(&unpadded).expect("unpadded payload must be valid JSON");

        assert_eq!(parsed["action"], "send");
        assert_eq!(parsed["version"], 2);
        assert_eq!(parsed["recipient_id"], "a".repeat(64));
    }

    // @scenario: sync:OHTTP payload padding
    #[test]
    fn test_ohttp_response_unpadding() {
        use crate::crypto::padding;

        // Simulate relay-side response padding (relay/src/http_api.rs:397)
        let response = serde_json::json!({
            "status": "ok",
            "blob_id": "abc123"
        });
        let resp_bytes = serde_json::to_vec(&response).unwrap();
        let padded_response = padding::pad(&resp_bytes);

        // Client-side unpad
        let parsed = HttpTransport::parse_padded_ohttp_response::<V2Response>(&padded_response)
            .expect("client must parse padded relay response");

        assert_eq!(parsed.status, "ok");
        assert_eq!(parsed.blob_id.as_deref(), Some("abc123"));
    }

    // @scenario: sync:OHTTP payload padding
    #[test]
    fn test_ohttp_response_unpadding_rejects_invalid() {
        // Garbage bytes should fail cleanly, not panic
        let garbage = vec![0xFF; 100];
        let result = HttpTransport::parse_padded_ohttp_response::<V2Response>(&garbage);
        assert!(result.is_err(), "garbage bytes must produce an error");
    }

    // @scenario: sync:OHTTP payload padding
    #[test]
    fn test_ohttp_full_crypto_roundtrip_with_padding() {
        use crate::crypto::padding;
        use ohttp::{KeyConfig, SymmetricSuite, hpke};

        // Server key pair
        let key_config = KeyConfig::new(
            0,
            hpke::Kem::X25519Sha256,
            vec![SymmetricSuite::new(
                hpke::Kdf::HkdfSha256,
                hpke::Aead::ChaCha20Poly1305,
            )],
        )
        .unwrap();
        let encoded = key_config.encode().unwrap();

        // === Client: build + pad + OHTTP encrypt ===
        #[derive(Serialize)]
        struct TestBody {
            mailbox_id: String,
        }
        let body = TestBody {
            mailbox_id: "test".to_string(),
        };
        let padded_request = HttpTransport::build_padded_ohttp_payload("fetch", &body).unwrap();
        assert!(padding::is_valid_bucket_size(padded_request.len()));

        let client = OhttpClient::new(encoded).unwrap();
        let (encrypted_request, response_nonce) = client.encapsulate(&padded_request).unwrap();

        // === Server: OHTTP decrypt + unpad + parse ===
        let server = ohttp::Server::new(key_config).unwrap();
        let (decrypted, srv_resp) = server.decapsulate(&encrypted_request).unwrap();
        let unpadded = padding::unpad(&decrypted).expect("server must unpad");
        let parsed: serde_json::Value = serde_json::from_slice(&unpadded).unwrap();
        assert_eq!(parsed["action"], "fetch");

        // === Server: respond + pad + OHTTP encrypt ===
        let response = serde_json::json!({"status": "ok", "blobs": []});
        let resp_bytes = serde_json::to_vec(&response).unwrap();
        let padded_resp = padding::pad(&resp_bytes);
        let encrypted_resp = srv_resp.encapsulate(&padded_resp).unwrap();

        // === Client: OHTTP decrypt + unpad + parse ===
        let decrypted_resp = response_nonce.decapsulate(&encrypted_resp).unwrap();
        let parsed_resp =
            HttpTransport::parse_padded_ohttp_response::<V2Response>(&decrypted_resp).unwrap();
        assert_eq!(parsed_resp.status, "ok");
    }
    /// The outer hop forwards no client header, so the gateway learns the
    /// compatibility version from the inner request (vauchi/private#107).
    // @internal
    #[test]
    fn the_ohttp_envelope_states_the_compatibility_version() {
        let envelope: serde_json::Value = serde_json::from_slice(
            &HttpTransport::build_ohttp_envelope("ack", &serde_json::json!({ "ids": [] }))
                .expect("envelope must build"),
        )
        .expect("envelope must be valid JSON");

        assert_eq!(
            envelope.get("compat_version"),
            Some(&serde_json::json!(APP_COMPAT_VERSION))
        );
    }

    // @internal
    #[test]
    fn an_upgrade_required_answer_inside_ohttp_is_the_upgrade_required_error() {
        let refusal = crate::crypto::padding::pad(
            &serde_json::to_vec(&serde_json::json!({
                "status": "error",
                "error": "upgrade_required",
                "min_version": 3,
            }))
            .unwrap(),
        );
        let another_error = crate::crypto::padding::pad(
            &serde_json::to_vec(&serde_json::json!({
                "status": "error",
                "error": "rate limit exceeded",
            }))
            .unwrap(),
        );

        let outcomes = [
            HttpTransport::parse_padded_ohttp_response::<serde_json::Value>(&refusal)
                .map(|_| ())
                .map_err(|error| error.to_string()),
            HttpTransport::parse_padded_ohttp_response::<serde_json::Value>(&another_error)
                .map(|_| ())
                .map_err(|error| error.to_string()),
        ];

        assert_eq!(
            outcomes,
            [
                Err("Upgrade required: minimum version 3".to_string()),
                Ok(())
            ]
        );
    }
}
