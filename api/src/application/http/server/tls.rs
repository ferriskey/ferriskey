use std::future::Future;
use std::io;
use std::net::{SocketAddr, TcpListener};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use axum::{Extension, Router};
use axum_server::Handle;
use axum_server::accept::Accept;
use axum_server::tls_rustls::{RustlsAcceptor, RustlsConfig};
use ferriskey_api_core::args::{ServerArgs, ServerTlsArgs, TlsClientAuth};
use ferriskey_api_core::client_certificate::{CertificateSource, TlsPeerCertificate};
use rustls::client::danger::HandshakeSignatureValid;
use rustls::crypto::{
    WebPkiSupportedAlgorithms, aws_lc_rs, verify_tls12_signature, verify_tls13_signature,
};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{DigitallySignedStruct, DistinguishedName, Error, ServerConfig, SignatureScheme};
use tokio::io::{AsyncRead, AsyncWrite};
use tower_http::add_extension::AddExtension;
use tracing::{error, info};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Listener {
    pub port: u16,
    pub client_auth: TlsClientAuth,
    pub certificate_source: CertificateSource,
}

impl Listener {
    fn reading_the_handshake(port: u16, client_auth: TlsClientAuth) -> Self {
        Self {
            port,
            client_auth,
            certificate_source: CertificateSource::Handshake,
        }
    }

    fn reading_the_forwarded_header(port: u16) -> Self {
        Self {
            port,
            client_auth: TlsClientAuth::None,
            certificate_source: CertificateSource::ForwardedHeader,
        }
    }

    pub fn route(&self, router: Router) -> Router {
        router.layer(Extension(self.certificate_source))
    }
}

pub fn listeners(server: &ServerArgs) -> Vec<Listener> {
    let main_client_auth = match server.mtls_port {
        Some(_) => TlsClientAuth::None,
        None => server.tls_client_auth,
    };
    let main = Listener::reading_the_handshake(server.port, main_client_auth);
    let mtls = server
        .mtls_port
        .map(|port| Listener::reading_the_handshake(port, server.tls_client_auth));
    let forwarded = server
        .client_certificate
        .as_ref()
        .map(|settings| Listener::reading_the_forwarded_header(settings.port));

    [Some(main), mtls, forwarded]
        .into_iter()
        .flatten()
        .collect()
}

#[derive(Debug)]
struct AnyClientCertificate {
    algorithms: WebPkiSupportedAlgorithms,
    mandatory: bool,
}

impl ClientCertVerifier for AnyClientCertificate {
    fn client_auth_mandatory(&self) -> bool {
        self.mandatory
    }

    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> Result<ClientCertVerified, Error> {
        Ok(ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        verify_tls12_signature(message, certificate, signature, &self.algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        verify_tls13_signature(message, certificate, signature, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}

fn unusable(error: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, error)
}

pub fn server_config(tls: &ServerTlsArgs, client_auth: TlsClientAuth) -> io::Result<RustlsConfig> {
    let provider = aws_lc_rs::default_provider();
    let algorithms = provider.signature_verification_algorithms;
    let chain = CertificateDer::pem_file_iter(&tls.cert)
        .map_err(unusable)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(unusable)?;
    let key = PrivateKeyDer::from_pem_file(&tls.key).map_err(unusable)?;

    let builder = ServerConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()
        .map_err(unusable)?;
    let builder = if client_auth.asks_for_a_certificate() {
        builder.with_client_cert_verifier(Arc::new(AnyClientCertificate {
            algorithms,
            mandatory: client_auth == TlsClientAuth::Required,
        }))
    } else {
        builder.with_no_client_auth()
    };
    let mut config = builder.with_single_cert(chain, key).map_err(unusable)?;
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];

    Ok(RustlsConfig::from_config(Arc::new(config)))
}

#[derive(Debug, Clone)]
pub struct PeerCertificateAcceptor {
    inner: RustlsAcceptor,
}

impl PeerCertificateAcceptor {
    pub fn new(config: RustlsConfig) -> Self {
        Self {
            inner: RustlsAcceptor::new(config),
        }
    }
}

impl<I, S> Accept<I, S> for PeerCertificateAcceptor
where
    I: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    S: Send + 'static,
{
    type Stream = <RustlsAcceptor as Accept<I, S>>::Stream;
    type Service = AddExtension<S, TlsPeerCertificate>;
    type Future =
        Pin<Box<dyn Future<Output = io::Result<(Self::Stream, Self::Service)>> + Send + 'static>>;

    fn accept(&self, stream: I, service: S) -> Self::Future {
        let acceptor = self.inner.clone();

        Box::pin(async move {
            let (stream, service) = acceptor.accept(stream, service).await?;
            let presented = stream
                .get_ref()
                .1
                .peer_certificates()
                .and_then(<[CertificateDer<'static>]>::first)
                .map(|certificate| certificate.as_ref().to_vec());

            Ok((
                stream,
                AddExtension::new(service, TlsPeerCertificate(presented)),
            ))
        })
    }
}

/// How long the listeners keep accepting after a termination signal. On Kubernetes the
/// pod stays in the Service endpoints for a few seconds after SIGTERM; closing the
/// listener at once would refuse those connections.
pub const SHUTDOWN_DELAY: Duration = Duration::from_secs(3);

/// Time in-flight requests get to finish once the listeners stop accepting.
/// Docker sends SIGKILL 10 s after `docker stop`, so [`SHUTDOWN_DELAY`] plus this
/// stays under that, and well under Kubernetes' default 30 s grace period.
pub const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);

/// Keeps accepting for `delay`, then stops the listeners that share `handle`: they let
/// in-flight requests finish for `grace` and close what is left.
async fn drain(handle: Handle<SocketAddr>, delay: Duration, grace: Duration) {
    tokio::time::sleep(delay).await;
    handle.graceful_shutdown(Some(grace));
}

/// Drains the listeners once `signalled` yields a signal. It yields `None` when the signal
/// source closes without one, which is not a shutdown request.
async fn drain_on_signal(
    handle: Handle<SocketAddr>,
    signalled: impl Future<Output = Option<()>>,
    delay: Duration,
    grace: Duration,
) {
    if signalled.await.is_none() {
        error!("the shutdown signal listener closed without a signal, not shutting down");
        return;
    }
    info!("shutting down, accepting for {delay:?} more, then {grace:?} for in-flight requests");
    drain(handle, delay, grace).await;
}

/// Drains the listeners that share `handle` on SIGTERM or SIGINT (Ctrl-C on Windows): they
/// keep accepting for [`SHUTDOWN_DELAY`], then stop and let in-flight requests finish for
/// [`SHUTDOWN_GRACE`]. The signal handlers are installed before this returns, so a failure
/// to install them is returned and not taken for a signal.
pub fn shutdown_on_signal(handle: Handle<SocketAddr>) -> io::Result<()> {
    #[cfg(unix)]
    let signalled = {
        use tokio::signal::unix::{SignalKind, signal};

        let mut interrupt = signal(SignalKind::interrupt())?;
        let mut terminate = signal(SignalKind::terminate())?;
        async move {
            tokio::select! {
                signal = interrupt.recv() => signal,
                signal = terminate.recv() => signal,
            }
        }
    };
    #[cfg(windows)]
    let signalled = {
        let mut ctrl_c = tokio::signal::windows::ctrl_c()?;
        async move { ctrl_c.recv().await }
    };

    tokio::spawn(drain_on_signal(
        handle,
        signalled,
        SHUTDOWN_DELAY,
        SHUTDOWN_GRACE,
    ));
    Ok(())
}

pub async fn serve(
    listener: TcpListener,
    config: RustlsConfig,
    router: Router,
    handle: Handle<SocketAddr>,
) -> io::Result<()> {
    listener.set_nonblocking(true)?;

    axum_server::from_tcp(listener)?
        .acceptor(PeerCertificateAcceptor::new(config))
        .handle(handle)
        .serve(router.into_make_service_with_connect_info::<SocketAddr>())
        .await
}

pub async fn serve_plain(
    listener: TcpListener,
    router: Router,
    handle: Handle<SocketAddr>,
) -> io::Result<()> {
    listener.set_nonblocking(true)?;

    axum_server::from_tcp(listener)?
        .handle(handle)
        .serve(router.into_make_service_with_connect_info::<SocketAddr>())
        .await
}

#[cfg(test)]
mod tests {
    use axum::routing::get;
    use axum_test::TestServer;
    use ferriskey_api_core::args::ClientCertificateArgs;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;
    use tokio::sync::Notify;
    use tokio::task::JoinHandle;
    use tokio::time::{Instant, timeout};

    use super::*;

    const CLIENT_CERT_PORT: u16 = 3334;

    fn server(client_auth: TlsClientAuth, mtls_port: Option<u16>) -> ServerArgs {
        ServerArgs {
            port: 3333,
            tls_client_auth: client_auth,
            mtls_port,
            ..ServerArgs::default()
        }
    }

    fn reading_the_header(server: ServerArgs) -> ServerArgs {
        ServerArgs {
            client_certificate: Some(ClientCertificateArgs {
                header: "client-cert".parse().expect("header name"),
                trusted_proxies: vec!["10.0.0.7".parse().expect("trusted network")],
                port: CLIENT_CERT_PORT,
            }),
            ..server
        }
    }

    fn handshake(port: u16, client_auth: TlsClientAuth) -> Listener {
        Listener {
            port,
            client_auth,
            certificate_source: CertificateSource::Handshake,
        }
    }

    fn forwarded_header(port: u16) -> Listener {
        Listener {
            port,
            client_auth: TlsClientAuth::None,
            certificate_source: CertificateSource::ForwardedHeader,
        }
    }

    #[test]
    fn one_port_follows_the_setting() {
        for client_auth in [
            TlsClientAuth::None,
            TlsClientAuth::Request,
            TlsClientAuth::Required,
        ] {
            assert_eq!(
                listeners(&server(client_auth, None)),
                vec![handshake(3333, client_auth)]
            );
        }
    }

    #[test]
    fn spec_2134_3_with_an_mtls_port_only_that_port_asks_for_a_certificate() {
        for client_auth in [TlsClientAuth::Request, TlsClientAuth::Required] {
            assert_eq!(
                listeners(&server(client_auth, Some(8443))),
                vec![
                    handshake(3333, TlsClientAuth::None),
                    handshake(8443, client_auth),
                ]
            );
        }
    }

    #[test]
    fn spec_2190_4_the_header_is_read_on_a_port_of_its_own_that_asks_for_no_certificate() {
        assert_eq!(
            listeners(&reading_the_header(server(TlsClientAuth::None, None))),
            vec![
                handshake(3333, TlsClientAuth::None),
                forwarded_header(CLIENT_CERT_PORT),
            ]
        );
        assert_eq!(
            listeners(&reading_the_header(server(TlsClientAuth::Request, None))),
            vec![
                handshake(3333, TlsClientAuth::Request),
                forwarded_header(CLIENT_CERT_PORT),
            ]
        );
        assert_eq!(
            listeners(&reading_the_header(server(
                TlsClientAuth::Required,
                Some(8443)
            ))),
            vec![
                handshake(3333, TlsClientAuth::None),
                handshake(8443, TlsClientAuth::Required),
                forwarded_header(CLIENT_CERT_PORT),
            ]
        );
    }

    #[tokio::test]
    async fn spec_2190_4_a_listener_stamps_its_requests_with_its_certificate_source() {
        let router =
            Router::new().route(
                "/",
                get(
                    |Extension(source): Extension<CertificateSource>| async move {
                        format!("{source:?}")
                    },
                ),
            );

        for listener in [
            handshake(3333, TlsClientAuth::None),
            forwarded_header(CLIENT_CERT_PORT),
        ] {
            let response = TestServer::new(listener.route(router.clone()))
                .expect("test server")
                .get("/")
                .await;

            assert_eq!(
                response.text(),
                format!("{:?}", listener.certificate_source)
            );
        }
    }

    struct Running {
        addr: SocketAddr,
        handle: Handle<SocketAddr>,
        server: JoinHandle<io::Result<()>>,
        started: Arc<Notify>,
        release: Arc<Notify>,
    }

    /// `/slow` runs until `release` is notified, `/stuck` never ends.
    async fn running() -> Running {
        let started = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let router = Router::new()
            .route(
                "/slow",
                get({
                    let (started, release) = (started.clone(), release.clone());
                    move || async move {
                        started.notify_one();
                        release.notified().await;
                        "finished"
                    }
                }),
            )
            .route("/ok", get(|| async { "ok" }))
            .route(
                "/stuck",
                get({
                    let started = started.clone();
                    move || async move {
                        started.notify_one();
                        std::future::pending::<()>().await
                    }
                }),
            );
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("local address");
        let handle = Handle::new();
        let server = tokio::spawn(serve_plain(listener, router, handle.clone()));
        Running {
            addr,
            handle,
            server,
            started,
            release,
        }
    }

    async fn get_over_tcp(addr: SocketAddr, path: &str) -> io::Result<String> {
        let mut stream = TcpStream::connect(addr).await?;
        let request = format!("GET {path} HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n");
        stream.write_all(request.as_bytes()).await?;
        let mut response = String::new();
        stream.read_to_string(&mut response).await?;
        Ok(response)
    }

    #[tokio::test]
    async fn shutdown_lets_an_in_flight_request_finish_and_refuses_new_connections() {
        let Running {
            addr,
            handle,
            mut server,
            started,
            release,
        } = running().await;
        let in_flight = tokio::spawn(get_over_tcp(addr, "/slow"));
        started.notified().await;

        handle.graceful_shutdown(Some(Duration::from_secs(30)));

        timeout(Duration::from_secs(5), async {
            while TcpStream::connect(addr).await.is_ok() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the listener keeps accepting connections after shutdown");
        assert!(
            timeout(Duration::from_millis(100), &mut server)
                .await
                .is_err(),
            "the server stopped with a request in flight"
        );

        release.notify_one();
        let response = in_flight.await.expect("client").expect("response");
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        assert!(response.ends_with("finished"), "{response}");
        timeout(Duration::from_secs(5), server)
            .await
            .expect("the server did not stop once the request finished")
            .expect("server task")
            .expect("clean stop");
    }

    #[tokio::test]
    async fn shutdown_cuts_off_a_request_that_outlasts_the_grace_period() {
        let Running {
            addr,
            handle,
            mut server,
            started,
            ..
        } = running().await;
        let stuck = tokio::spawn(get_over_tcp(addr, "/stuck"));
        started.notified().await;

        handle.graceful_shutdown(Some(Duration::from_millis(300)));

        assert!(
            timeout(Duration::from_millis(100), &mut server)
                .await
                .is_err(),
            "the grace period was not respected"
        );
        timeout(Duration::from_secs(5), server)
            .await
            .expect("a stuck request kept the server up past the grace period")
            .expect("server task")
            .expect("clean stop");
        let response = stuck.await.expect("client").unwrap_or_default();
        assert!(!response.starts_with("HTTP/1.1 200"), "{response}");
    }

    #[tokio::test]
    async fn drain_keeps_serving_during_the_delay_then_refuses_connections() {
        let Running { addr, handle, .. } = running().await;

        let delay = Duration::from_millis(500);
        let started = Instant::now();
        tokio::spawn(drain(handle, delay, Duration::from_secs(5)));

        let response = get_over_tcp(addr, "/ok")
            .await
            .expect("served during the delay");
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        timeout(Duration::from_secs(5), async {
            while TcpStream::connect(addr).await.is_ok() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the listener keeps accepting after the delay is over");
        assert!(
            started.elapsed() >= delay,
            "connections were refused after {:?}, before the {delay:?} delay",
            started.elapsed()
        );
    }

    #[tokio::test]
    async fn a_signal_listener_that_closes_without_a_signal_does_not_drain() {
        let Running { addr, handle, .. } = running().await;

        drain_on_signal(
            handle,
            std::future::ready(None),
            Duration::ZERO,
            Duration::from_secs(5),
        )
        .await;

        tokio::time::sleep(Duration::from_millis(300)).await;
        let response = get_over_tcp(addr, "/ok")
            .await
            .expect("still serving without a signal");
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    }

    #[tokio::test]
    async fn a_signal_drains_after_the_delay() {
        let Running { addr, handle, .. } = running().await;

        drain_on_signal(
            handle,
            std::future::ready(Some(())),
            Duration::ZERO,
            Duration::from_secs(5),
        )
        .await;

        timeout(Duration::from_secs(5), async {
            while TcpStream::connect(addr).await.is_ok() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the listener keeps accepting after a signal");
    }
}
