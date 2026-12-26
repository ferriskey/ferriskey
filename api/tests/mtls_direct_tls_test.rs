mod common;

use std::fs;
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::Arc;

use axum_server::Handle;
use common::mtls::{TestCertificate, self_signed_client};
use common::{TestApp, direct_tls_app, rt};
use ferriskey_api::application::http::server::tls::{listeners, serve, server_config};
use ferriskey_api::args::{ServerArgs, ServerTlsArgs, TlsClientAuth};
use rcgen::{CertificateParams, KeyPair};
use reqwest::{Certificate, Client, Identity, Response};
use rustls::client::ResolvesClientCert;
use rustls::crypto::aws_lc_rs;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
use rustls::sign::CertifiedKey;
use rustls::{ClientConfig, ClientConnection, RootCertStore, SignatureScheme, Stream};
use uuid::Uuid;

#[derive(Debug)]
struct Presents(Arc<CertifiedKey>);

impl ResolvesClientCert for Presents {
    fn resolve(
        &self,
        _root_hint_subjects: &[&[u8]],
        _signature_schemes: &[SignatureScheme],
    ) -> Option<Arc<CertifiedKey>> {
        Some(Arc::clone(&self.0))
    }

    fn has_certs(&self) -> bool {
        true
    }
}

struct ServerIdentity {
    directory: PathBuf,
    files: ServerTlsArgs,
    certificate_pem: String,
}

impl ServerIdentity {
    fn new() -> Self {
        let key = KeyPair::generate().expect("server key");
        let certificate = CertificateParams::new(vec!["localhost".to_string()])
            .expect("certificate params")
            .self_signed(&key)
            .expect("self sign");
        let directory =
            std::env::temp_dir().join(format!("ferriskey-tls-{}", Uuid::new_v4().simple()));
        fs::create_dir_all(&directory).expect("directory");
        let files = ServerTlsArgs {
            cert: directory.join("server.pem"),
            key: directory.join("server.key"),
        };
        fs::write(&files.cert, certificate.pem()).expect("write certificate");
        fs::write(&files.key, key.serialize_pem()).expect("write key");

        Self {
            directory,
            files,
            certificate_pem: certificate.pem(),
        }
    }

    fn listen(&self, app: &TestApp, client_auth: TlsClientAuth) -> SocketAddr {
        let socket = TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = socket.local_addr().expect("local address");
        let config = server_config(&self.files, client_auth).expect("tls config");
        rt().spawn(serve(socket, config, app.router(), Handle::new()));

        address
    }

    fn client(&self, address: SocketAddr, certificate: Option<&TestCertificate>) -> Client {
        let server = Certificate::from_pem(self.certificate_pem.as_bytes()).expect("server");
        let builder = Client::builder()
            .tls_certs_only([server])
            .resolve("localhost", address);

        match certificate {
            Some(certificate) => {
                let identity = format!("{}{}", certificate.pem(), certificate.key_pem);
                builder.identity(Identity::from_pem(identity.as_bytes()).expect("identity"))
            }
            None => builder,
        }
        .build()
        .expect("client")
    }

    fn first_bytes_presenting(
        &self,
        address: SocketAddr,
        certificate: &TestCertificate,
        key_pem: &str,
    ) -> io::Result<usize> {
        let provider = Arc::new(aws_lc_rs::default_provider());
        let key = provider
            .key_provider
            .load_private_key(PrivateKeyDer::from_pem_slice(key_pem.as_bytes()).expect("key"))
            .expect("signing key");
        let presented = CertifiedKey::new(vec![CertificateDer::from(certificate.der.clone())], key);
        let mut roots = RootCertStore::empty();
        roots
            .add(CertificateDer::from_pem_slice(self.certificate_pem.as_bytes()).expect("server"))
            .expect("trusted server");
        let config = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("protocol versions")
            .with_root_certificates(roots)
            .with_client_cert_resolver(Arc::new(Presents(Arc::new(presented))));
        let mut connection = ClientConnection::new(
            Arc::new(config),
            ServerName::try_from("localhost").expect("server name"),
        )
        .expect("connection");
        let mut socket = TcpStream::connect(address)?;
        let mut stream = Stream::new(&mut connection, &mut socket);

        stream
            .write_all(b"GET /nothing HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")?;
        stream.read(&mut [0; 64])
    }
}

impl Drop for ServerIdentity {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.directory);
    }
}

fn url(address: SocketAddr, path: &str) -> String {
    format!("https://localhost:{}{path}", address.port())
}

async fn token(
    client: &Client,
    app: &TestApp,
    address: SocketAddr,
    client_id: &str,
) -> reqwest::Result<Response> {
    client
        .post(url(address, &app.oidc("token")))
        .form(&[
            ("grant_type", "client_credentials"),
            ("client_id", client_id),
        ])
        .send()
        .await
}

async fn status(response: reqwest::Result<Response>) -> u16 {
    response.expect("response").status().as_u16()
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test mtls_direct_tls_test -- --ignored"]
fn spec_2134_1_a_certificate_presented_over_tls_authenticates_the_client() {
    rt().block_on(async {
        let app = direct_tls_app();
        let certificate = TestCertificate::self_signed();
        let registered = self_signed_client(&app.server(), app, &certificate).await;
        let server = ServerIdentity::new();
        let address = server.listen(app, TlsClientAuth::Request);
        let anonymous = server.client(address, None);

        let with_its_certificate = token(
            &server.client(address, Some(&certificate)),
            app,
            address,
            &registered.client_id,
        )
        .await;
        let with_another = token(
            &server.client(address, Some(&TestCertificate::self_signed())),
            app,
            address,
            &registered.client_id,
        )
        .await;
        let without = token(&anonymous, app, address, &registered.client_id).await;
        let metadata = anonymous
            .get(url(address, &app.path("/.well-known/openid-configuration")))
            .send()
            .await;

        assert_eq!(status(with_its_certificate).await, 200);
        assert_eq!(status(with_another).await, 401);
        assert_eq!(status(without).await, 401);
        assert_eq!(status(metadata).await, 200);
    });
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test mtls_direct_tls_test -- --ignored"]
fn spec_2134_2_a_required_certificate_fails_the_handshake_when_it_is_missing() {
    rt().block_on(async {
        let app = direct_tls_app();
        let certificate = TestCertificate::self_signed();
        let registered = self_signed_client(&app.server(), app, &certificate).await;
        let server = ServerIdentity::new();
        let address = server.listen(app, TlsClientAuth::Required);

        let without = server
            .client(address, None)
            .get(url(address, &app.path("/.well-known/openid-configuration")))
            .send()
            .await;
        let with_its_certificate = token(
            &server.client(address, Some(&certificate)),
            app,
            address,
            &registered.client_id,
        )
        .await;

        assert!(without.is_err(), "{without:?}");
        assert_eq!(status(with_its_certificate).await, 200);
    });
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test mtls_direct_tls_test -- --ignored"]
fn spec_2134_3_only_the_mtls_port_asks_for_a_certificate() {
    rt().block_on(async {
        let app = direct_tls_app();
        let certificate = TestCertificate::self_signed();
        let registered = self_signed_client(&app.server(), app, &certificate).await;
        let server = ServerIdentity::new();
        let planned = listeners(&ServerArgs {
            port: 3333,
            mtls_port: Some(8443),
            tls_client_auth: TlsClientAuth::Request,
            ..ServerArgs::default()
        });
        let [public, mtls] = planned.as_slice() else {
            panic!("two listeners expected, got {planned:?}");
        };
        let public_address = server.listen(app, public.client_auth);
        let mtls_address = server.listen(app, mtls.client_auth);

        let on_the_public_port = token(
            &server.client(public_address, Some(&certificate)),
            app,
            public_address,
            &registered.client_id,
        )
        .await;
        let on_the_mtls_port = token(
            &server.client(mtls_address, Some(&certificate)),
            app,
            mtls_address,
            &registered.client_id,
        )
        .await;

        assert_eq!((public.port, mtls.port), (3333, 8443));
        assert_eq!(status(on_the_public_port).await, 401);
        assert_eq!(status(on_the_mtls_port).await, 200);
    });
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test mtls_direct_tls_test -- --ignored"]
fn a_certificate_presented_without_its_key_fails_the_handshake() {
    let app = direct_tls_app();
    let server = ServerIdentity::new();
    let address = server.listen(app, TlsClientAuth::Request);
    let certificate = TestCertificate::self_signed();
    let thief = TestCertificate::self_signed();

    let with_its_key = server.first_bytes_presenting(address, &certificate, &certificate.key_pem);
    let with_another_key = server.first_bytes_presenting(address, &certificate, &thief.key_pem);

    assert!(
        with_its_key.as_ref().is_ok_and(|read| *read > 0),
        "{with_its_key:?}"
    );
    assert!(with_another_key.is_err(), "{with_another_key:?}");
}
