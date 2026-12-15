// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! TLS Certificate Pinning for ureq/rustls
//!
//! Custom `rustls::ServerCertVerifier` that performs standard WebPKI
//! validation followed by SPKI SHA-256 pin verification.
//!
//! Provides `build_pinned_agent()` to create a `ureq::Agent` with pinning.

use std::io::{Read, Write};
use std::sync::Arc;

use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConnection, DigitallySignedStruct, Error, SignatureScheme, StreamOwned};
use ureq::unversioned::transport::{
    Buffers, ConnectionDetails, Connector, Either, LazyBuffers, NextTimeout, Transport,
    TransportAdapter,
};

use super::pinning::{PinnedCertificate, verify_pin};

/// Wraps standard WebPKI validation and adds SPKI SHA-256 pin checking.
///
/// Fail-closed: if pins are configured and none match, the connection is
/// rejected even if CA validation succeeds.
#[derive(Debug)]
struct PinningVerifier {
    inner: Arc<WebPkiServerVerifier>,
    pins: Vec<PinnedCertificate>,
}

impl ServerCertVerifier for PinningVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        // 1. Standard CA validation (chain, expiry, hostname)
        self.inner.verify_server_cert(
            end_entity,
            intermediates,
            server_name,
            ocsp_response,
            now,
        )?;

        // 2. SPKI pin check on the leaf certificate
        if !verify_pin(end_entity.as_ref(), &self.pins) {
            return Err(Error::Other(rustls::OtherError(Arc::new(PinMismatch))));
        }

        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

/// The relay's certificate chains to a bundled root but its key matches no
/// pin. Carried as `rustls::Error::Other`, which rustls answers with the same
/// `handshake_failure` alert as the `General` error it replaced.
#[derive(Debug)]
struct PinMismatch;

impl std::fmt::Display for PinMismatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(
            "certificate pin verification failed: server SPKI does not match any pinned hash",
        )
    }
}

impl std::error::Error for PinMismatch {}

/// The verifier's refusal inside a failed request, when the relay's
/// certificate failed its chain check (any `InvalidCertificate`) or its pin.
/// rustls hands it to ureq inside the `io::Error` of the failed write.
pub(super) fn certificate_refusal(error: &ureq::Error) -> Option<&Error> {
    let ureq::Error::Io(io) = error else {
        return None;
    };
    let refusal = io.get_ref()?.downcast_ref::<Error>()?;
    match refusal {
        Error::InvalidCertificate(_) => Some(refusal),
        Error::Other(other) if other.0.downcast_ref::<PinMismatch>().is_some() => Some(refusal),
        _ => None,
    }
}

/// Build a `rustls::ClientConfig` with SPKI pin verification.
fn build_pinned_tls_config(pins: &[PinnedCertificate]) -> Result<rustls::ClientConfig, Error> {
    pinned_tls_config_over(
        rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned()),
        pins,
    )
}

fn pinned_tls_config_over(
    root_store: rustls::RootCertStore,
    pins: &[PinnedCertificate],
) -> Result<rustls::ClientConfig, Error> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());

    let webpki_verifier =
        WebPkiServerVerifier::builder_with_provider(Arc::new(root_store), provider.clone())
            .build()
            .map_err(|e| Error::General(format!("failed to build WebPKI verifier: {e}")))?;

    let pinning_verifier = PinningVerifier {
        inner: webpki_verifier,
        pins: pins.to_vec(),
    };

    Ok(rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| Error::General(format!("TLS protocol versions: {e}")))?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(pinning_verifier))
        .with_no_client_auth())
}

/// ureq `Connector` that performs TLS with a pinned `rustls::ClientConfig`.
///
/// Mirrors ureq's built-in `RustlsConnector` but uses our pre-built
/// `ClientConfig` with `PinningVerifier` instead of building one from
/// ureq's `TlsConfig`.
#[derive(Debug)]
struct PinningTlsConnector {
    tls_config: Arc<rustls::ClientConfig>,
}

impl<In: Transport> Connector<In> for PinningTlsConnector {
    type Out = Either<In, PinnedTlsTransport>;

    fn connect(
        &self,
        details: &ConnectionDetails,
        chained: Option<In>,
    ) -> Result<Option<Self::Out>, ureq::Error> {
        let Some(transport) = chained else {
            return Err(ureq::Error::Tls(
                "PinningTlsConnector requires a chained transport",
            ));
        };

        if !details.needs_tls() || transport.is_tls() {
            return Ok(Some(Either::A(transport)));
        }

        let name: ServerName<'_> = details
            .uri
            .authority()
            .expect("uri authority for tls")
            .host()
            .try_into()
            .map_err(|_| ureq::Error::Tls("invalid server name for TLS pinning"))?;

        let conn = ClientConnection::new(self.tls_config.clone(), name.to_owned())
            .map_err(|_| ureq::Error::Tls("TLS handshake init failed (pin verifier)"))?;

        let stream = StreamOwned {
            conn,
            sock: TransportAdapter::new(transport.boxed()),
        };

        let buffers = LazyBuffers::new(
            details.config.input_buffer_size(),
            details.config.output_buffer_size(),
        );

        Ok(Some(Either::B(PinnedTlsTransport { buffers, stream })))
    }
}

/// TLS transport using our pinned rustls config.
///
/// Identical in structure to ureq's internal `RustlsTransport`.
struct PinnedTlsTransport {
    buffers: LazyBuffers,
    stream: StreamOwned<ClientConnection, TransportAdapter>,
}

impl std::fmt::Debug for PinnedTlsTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PinnedTlsTransport").finish_non_exhaustive()
    }
}

impl Transport for PinnedTlsTransport {
    fn buffers(&mut self) -> &mut dyn Buffers {
        &mut self.buffers
    }

    fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), ureq::Error> {
        self.stream.get_mut().set_timeout(timeout);
        let output = &self.buffers.output()[..amount];
        self.stream.write_all(output)?;
        Ok(())
    }

    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, ureq::Error> {
        self.stream.get_mut().set_timeout(timeout);
        let input = self.buffers.input_append_buf();
        let amount = self.stream.read(input)?;
        self.buffers.input_appended(amount);
        Ok(amount > 0)
    }

    fn is_open(&mut self) -> bool {
        self.stream.get_mut().get_mut().is_open()
    }

    fn is_tls(&self) -> bool {
        true
    }
}

/// Build a `ureq::Agent` with SPKI certificate pinning.
///
/// When `pins` is non-empty, every TLS connection verifies the server's
/// SPKI against the pinned hashes after standard CA validation.
/// Fail-closed on mismatch.
///
/// When `pins` is empty, returns a standard agent (no pinning).
pub fn build_pinned_agent(
    pins: &[PinnedCertificate],
    timeout: std::time::Duration,
    proxy: Option<ureq::Proxy>,
) -> Result<ureq::Agent, super::error::NetworkError> {
    use super::error::NetworkError;

    let tls_config = build_pinned_tls_config(pins)
        .map_err(|e| NetworkError::ConnectionFailed(format!("TLS pin config: {e}")))?;
    Ok(agent_over(tls_config, timeout, proxy))
}

/// The agent [`build_pinned_agent`] builds, over a given TLS configuration.
fn agent_over(
    tls_config: rustls::ClientConfig,
    timeout: std::time::Duration,
    proxy: Option<ureq::Proxy>,
) -> ureq::Agent {
    use ureq::unversioned::resolver::DefaultResolver;
    use ureq::unversioned::transport::{Connector, TcpConnector};

    // No relay redirects. A followed one would send the request elsewhere
    // after it left, and a refusal there must not read as nothing sent.
    let mut config_builder = ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .http_status_as_error(false)
        .max_redirects(0);

    if let Some(proxy) = proxy {
        config_builder = config_builder.proxy(Some(proxy));
    }

    let config = config_builder.build();

    // Chain: TCP → PinningTLS (proxy handled by ureq config, not connector)
    let connector = TcpConnector::default().chain(PinningTlsConnector {
        tls_config: Arc::new(tls_config),
    });

    ureq::Agent::with_parts(config, connector, DefaultResolver::default())
}

#[cfg(any(test, feature = "testing"))]
const TEST_SERVER_CERTIFICATE: &[u8] =
    include_bytes!("../../tests/fixtures/tls-pinning/server.der");

/// For tests: accepts one connection on `listener`, answers its TLS
/// handshake with a certificate for `localhost` issued by a test CA that no
/// bundled root trusts, and returns the application bytes it read up to the
/// end of the first request's headers. Not a trust root: no client in Core
/// can be made to accept this certificate.
#[cfg(any(test, feature = "testing"))]
pub fn serve_one_connection_with_the_test_certificate(listener: &std::net::TcpListener) -> Vec<u8> {
    let (tcp, _) = listener.accept().unwrap();
    serve_the_test_certificate_on(tcp)
}

/// [`serve_one_connection_with_the_test_certificate`] on a connection
/// already accepted.
#[cfg(any(test, feature = "testing"))]
fn serve_the_test_certificate_on(tcp: std::net::TcpStream) -> Vec<u8> {
    use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
    const SERVER_KEY: &[u8] = include_bytes!("../../tests/fixtures/tls-pinning/server.key.der");

    let config = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(
        vec![CertificateDer::from(TEST_SERVER_CERTIFICATE.to_vec())],
        PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(SERVER_KEY.to_vec())),
    )
    .unwrap();
    tcp.set_read_timeout(Some(std::time::Duration::from_secs(5)))
        .unwrap();
    let connection = rustls::ServerConnection::new(Arc::new(config)).unwrap();
    let mut tls = StreamOwned::new(connection, tcp);
    let mut received = Vec::new();
    let mut chunk = [0u8; 512];
    while let Ok(n @ 1..) = tls.read(&mut chunk) {
        received.extend_from_slice(&chunk[..n]);
        if received.ends_with(b"\r\n\r\n") {
            break;
        }
    }
    received
}

// INLINE_TEST_REQUIRED: drives the private `pinned_tls_config_over` seam with
// a test root; no public API accepts a root store.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::network::{HttpTransport, HttpTransportConfig, NetworkError};
    use std::net::{TcpListener, TcpStream};
    use std::time::Duration;

    const CA: &[u8] = include_bytes!("../../tests/fixtures/tls-pinning/ca.der");
    const SERVER: &[u8] = TEST_SERVER_CERTIFICATE;
    const REQUEST: &[u8] = b"POST /v2/fetch HTTP/1.1\r\nHost: localhost\r\n\r\n";

    /// Serves one TLS connection on its own thread.
    fn serve_once(listener: TcpListener) -> std::thread::JoinHandle<Vec<u8>> {
        std::thread::spawn(move || serve_one_connection_with_the_test_certificate(&listener))
    }

    /// Sends one request to a server holding the test certificate, trusting
    /// the test CA and pinning `pins`; returns the client outcome and what the
    /// server read.
    fn send_with_pins(pins: &[PinnedCertificate]) -> (std::io::Result<()>, Vec<u8>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = serve_once(listener);
        let mut roots = rustls::RootCertStore::empty();
        roots.add(CertificateDer::from(CA.to_vec())).unwrap();
        let config = pinned_tls_config_over(roots, pins).unwrap();
        let connection =
            ClientConnection::new(Arc::new(config), ServerName::try_from("localhost").unwrap())
                .unwrap();
        let mut tls = StreamOwned::new(connection, TcpStream::connect(address).unwrap());
        let sent = tls.write_all(REQUEST).and_then(|()| tls.flush());
        drop(tls);
        (sent, server.join().unwrap())
    }

    // @scenario: certificate_pinning :: Pin verification happens before sending data
    #[test]
    fn a_valid_chain_with_the_wrong_pin_is_refused_before_any_request_byte() {
        let (sent, received) = send_with_pins(&[PinnedCertificate::new([0xAB; 32])]);

        let refusal = sent.expect_err("the handshake is refused");
        assert!(
            refusal.to_string().contains("pin verification failed"),
            "{refusal}"
        );
        assert!(received.is_empty(), "the server read {received:?}");
    }

    // @internal
    #[test]
    fn the_right_pin_lets_the_request_through() {
        let pin = PinnedCertificate::from_cert_der(SERVER).unwrap();

        let (sent, received) = send_with_pins(&[pin]);

        sent.unwrap();
        assert_eq!(received, REQUEST);
    }

    /// Posts once through the agent Core builds, over a TLS configuration
    /// trusting the test CA and pinning `pins`; returns the error the
    /// transport maps the outcome to and what the server read.
    fn post_through_the_agent(pins: &[PinnedCertificate]) -> (NetworkError, Vec<u8>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = serve_once(listener);
        let mut roots = rustls::RootCertStore::empty();
        roots.add(CertificateDer::from(CA.to_vec())).unwrap();
        let agent = agent_over(
            pinned_tls_config_over(roots, pins).unwrap(),
            Duration::from_secs(5),
            None,
        );
        let refusal = agent
            .post(&format!("https://localhost:{port}/v2/fetch"))
            .send("request body")
            .expect_err("the server answers no HTTP");
        let received = server.join().unwrap();
        (HttpTransport::map_ureq_error(refusal), received)
    }

    // @scenario: certificate_pinning :: Connection rejected with mismatched certificate
    #[test]
    fn a_wrong_pin_through_the_agent_is_relay_not_verified_and_no_byte_is_read() {
        let (error, received) = post_through_the_agent(&[PinnedCertificate::new([0xAB; 32])]);

        assert!(matches!(error, NetworkError::RelayNotVerified), "{error:?}");
        assert!(received.is_empty(), "the server read {received:?}");
    }

    // @internal
    #[test]
    fn the_right_pin_through_the_agent_reaches_the_server_and_is_not_a_refusal() {
        let pin = PinnedCertificate::from_cert_der(SERVER).unwrap();

        let (error, received) = post_through_the_agent(&[pin]);

        assert!(
            received.starts_with(b"POST /v2/fetch HTTP/1.1"),
            "the server read {received:?}"
        );
        assert!(
            !matches!(error, NetworkError::RelayNotVerified),
            "{error:?}"
        );
    }

    // @scenario: certificate_pinning :: Connection rejected with mismatched certificate
    #[test]
    fn a_chain_the_bundled_roots_do_not_trust_is_relay_not_verified_through_the_transport() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = serve_once(listener);
        let transport = HttpTransport::new(HttpTransportConfig {
            relay_url: format!("https://localhost:{port}"),
            timeout_ms: 5_000,
            allow_direct: true,
            pinned_certs: vec![PinnedCertificate::from_cert_der(SERVER).unwrap()],
            ..HttpTransportConfig::default()
        });

        let error = transport
            .fetch_signed_ohttp_key()
            .expect_err("the test CA is not a bundled root");

        assert!(matches!(error, NetworkError::RelayNotVerified), "{error:?}");
        assert_eq!(server.join().unwrap(), Vec::<u8>::new());
    }

    /// The count the app reads to say "Nothing was sent." (private#896): a
    /// request the certificate check refused is not among those that may
    /// have left; any other outcome is, a failure included.
    // @internal
    #[test]
    fn only_a_request_refused_by_the_certificate_is_not_counted_as_one_that_may_have_left() {
        let pacer = Arc::new(crate::network::request_pacer::RequestPacer::ohttp());
        let transport_to = |relay_url: String| {
            HttpTransport::new(HttpTransportConfig {
                relay_url,
                timeout_ms: 5_000,
                allow_direct: true,
                pinned_certs: vec![PinnedCertificate::from_cert_der(SERVER).unwrap()],
                ..HttpTransportConfig::default()
            })
            .with_pacer(pacer.clone())
        };
        let refusing = TcpListener::bind("127.0.0.1:0").unwrap();
        let refusing_url = format!(
            "https://localhost:{}",
            refusing.local_addr().unwrap().port()
        );
        let server = serve_once(refusing);
        let closing = TcpListener::bind("127.0.0.1:0").unwrap();
        let closing_url = format!("https://localhost:{}", closing.local_addr().unwrap().port());
        let closer = std::thread::spawn(move || drop(closing.accept().unwrap()));

        let refused = transport_to(refusing_url).fetch_signed_ohttp_key();
        let after_the_refusal = pacer.requests_that_may_have_left();
        let closed = transport_to(closing_url).fetch_signed_ohttp_key();

        assert!(
            matches!(refused, Err(NetworkError::RelayNotVerified)),
            "{refused:?}"
        );
        assert_eq!(server.join().unwrap(), Vec::<u8>::new());
        assert_eq!(after_the_refusal, 0);
        closer.join().unwrap();
        assert!(
            matches!(closed, Err(ref error) if !matches!(error, NetworkError::RelayNotVerified)),
            "{closed:?}"
        );
        assert_eq!(pacer.requests_that_may_have_left(), 1);
    }

    /// DC-05: the cause stays in the log; the text a shell may show names
    /// none of it.
    // @internal
    #[test]
    fn a_refused_certificate_shows_no_cause_in_its_text() {
        let (error, _) = post_through_the_agent(&[PinnedCertificate::new([0xAB; 32])]);

        assert_eq!(error.to_string(), "Relay not verified");
    }

    /// Answers the first request on `listener` with `status` and a
    /// `Location`; returns what it read of that request.
    fn redirect_once(
        listener: TcpListener,
        status: u16,
        location: String,
    ) -> std::thread::JoinHandle<Vec<u8>> {
        use std::io::{Read, Write};
        std::thread::spawn(move || {
            let (mut tcp, _) = listener.accept().unwrap();
            tcp.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut received = Vec::new();
            let mut chunk = [0u8; 512];
            while let Ok(n @ 1..) = tcp.read(&mut chunk) {
                received.extend_from_slice(&chunk[..n]);
                if received.ends_with(b"\r\n\r\n") {
                    break;
                }
            }
            let answer = format!(
                "HTTP/1.1 {status} Redirect\r\nLocation: {location}\r\n\
                 Content-Length: 0\r\nConnection: close\r\n\r\n"
            );
            tcp.write_all(answer.as_bytes()).unwrap();
            received
        })
    }

    /// Serves the test certificate on `listener` if a client connects
    /// before `done` is set; `None` when none did.
    fn serve_if_reached(
        listener: TcpListener,
        done: Arc<std::sync::atomic::AtomicBool>,
    ) -> std::thread::JoinHandle<Option<Vec<u8>>> {
        std::thread::spawn(move || {
            listener.set_nonblocking(true).unwrap();
            loop {
                match listener.accept() {
                    Ok((tcp, _)) => {
                        tcp.set_nonblocking(false).unwrap();
                        return Some(serve_the_test_certificate_on(tcp));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        if done.load(std::sync::atomic::Ordering::SeqCst) {
                            return None;
                        }
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(e) => panic!("accept: {e}"),
                }
            }
        })
    }

    /// Red-team F1 (private#896): a relay answers with a redirect to a host
    /// whose certificate is refused. Its request left the device, so the
    /// call must not end as an uncounted refusal, which would let the app say
    /// "Nothing was sent.". Neither relay agent follows a redirect: the 3xx
    /// is an ordinary failed request, and the other host is never reached.
    /// The first hop is plain HTTP here, as no test can present a
    /// certificate the client accepts.
    // @internal
    #[test]
    fn a_redirect_is_not_followed_and_counts_as_a_request_that_may_have_left() {
        crate::network::ensure_rustls_provider_installed();
        let pinned = || vec![PinnedCertificate::from_cert_der(SERVER).unwrap()];
        let mut outcomes = Vec::new();
        let mut expected = Vec::new();
        for (agent, pins) in [("pinned", pinned()), ("unpinned", Vec::new())] {
            for status in [301u16, 302, 303, 307, 308] {
                let pacer = Arc::new(crate::network::request_pacer::RequestPacer::ohttp());
                let refusing = TcpListener::bind("127.0.0.1:0").unwrap();
                let refusing_url = format!(
                    "https://localhost:{}/",
                    refusing.local_addr().unwrap().port()
                );
                let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
                let refusing = serve_if_reached(refusing, done.clone());
                let relay = TcpListener::bind("127.0.0.1:0").unwrap();
                let relay_url = format!("http://127.0.0.1:{}", relay.local_addr().unwrap().port());
                let relay = redirect_once(relay, status, refusing_url);
                let transport = HttpTransport::new(HttpTransportConfig {
                    relay_url,
                    timeout_ms: 5_000,
                    allow_direct: true,
                    pinned_certs: pins.clone(),
                    ..HttpTransportConfig::default()
                })
                .with_pacer(pacer.clone());

                let fetched = transport.fetch_signed_ohttp_key();
                done.store(true, std::sync::atomic::Ordering::SeqCst);

                assert!(
                    relay.join().unwrap().starts_with(b"GET "),
                    "{agent} agent, {status}: the relay read no request"
                );
                outcomes.push((
                    agent,
                    status,
                    refusing.join().unwrap().is_some(),
                    format!("{fetched:?}"),
                    pacer.requests_that_may_have_left(),
                ));
                expected.push((
                    agent,
                    status,
                    false,
                    format!(
                        "{:?}",
                        Err::<(), _>(NetworkError::ConnectionFailed(format!("HTTP {status}")))
                    ),
                    1,
                ));
            }
        }

        assert_eq!(
            outcomes, expected,
            "(agent, status, redirect followed, outcome, counted)"
        );
    }
}
