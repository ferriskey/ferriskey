use std::future::Future;
use std::io;
use std::net::{SocketAddr, TcpListener};
use std::pin::Pin;
use std::sync::Arc;

use axum::Router;
use axum_server::accept::Accept;
use axum_server::tls_rustls::{RustlsAcceptor, RustlsConfig};
use ferriskey_api_core::args::{ServerArgs, ServerTlsArgs, TlsClientAuth};
use ferriskey_api_core::client_certificate::TlsPeerCertificate;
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
}

pub fn listeners(server: &ServerArgs) -> Vec<Listener> {
    match server.mtls_port {
        Some(mtls_port) => vec![
            Listener {
                port: server.port,
                client_auth: TlsClientAuth::None,
            },
            Listener {
                port: mtls_port,
                client_auth: server.tls_client_auth,
            },
        ],
        None => vec![Listener {
            port: server.port,
            client_auth: server.tls_client_auth,
        }],
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn server(client_auth: TlsClientAuth, mtls_port: Option<u16>) -> ServerArgs {
        ServerArgs {
            port: 3333,
            tls_client_auth: client_auth,
            mtls_port,
            ..ServerArgs::default()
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
                vec![Listener {
                    port: 3333,
                    client_auth
                }]
            );
        }
    }

    #[test]
    fn spec_2134_3_with_an_mtls_port_only_that_port_asks_for_a_certificate() {
        for client_auth in [TlsClientAuth::Request, TlsClientAuth::Required] {
            assert_eq!(
                listeners(&server(client_auth, Some(8443))),
                vec![
                    Listener {
                        port: 3333,
                        client_auth: TlsClientAuth::None
                    },
                    Listener {
                        port: 8443,
                        client_auth
                    },
                ]
            );
        }
    }
}
