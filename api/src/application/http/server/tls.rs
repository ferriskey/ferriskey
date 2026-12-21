use std::future::Future;
use std::io;
use std::net::{SocketAddr, TcpListener};
use std::pin::Pin;
use std::sync::Arc;

use axum::{Extension, Router};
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

pub async fn serve(listener: TcpListener, config: RustlsConfig, router: Router) -> io::Result<()> {
    listener.set_nonblocking(true)?;

    axum_server::from_tcp(listener)?
        .acceptor(PeerCertificateAcceptor::new(config))
        .serve(router.into_make_service_with_connect_info::<SocketAddr>())
        .await
}

pub async fn serve_plain(listener: TcpListener, router: Router) -> io::Result<()> {
    listener.set_nonblocking(true)?;

    axum_server::from_tcp(listener)?
        .serve(router.into_make_service_with_connect_info::<SocketAddr>())
        .await
}

#[cfg(test)]
mod tests {
    use axum::routing::get;
    use axum_test::TestServer;
    use ferriskey_api_core::args::ClientCertificateArgs;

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
}
