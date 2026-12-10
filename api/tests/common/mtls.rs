use axum::http::HeaderValue;
use axum_test::{TestRequest, TestResponse, TestServer};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::routing::get;
use chrono::{Datelike, Days, Utc};
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use rcgen::{
    BasicConstraints, CertificateParams, CertificateRevocationListParams, DnType,
    ExtendedKeyUsagePurpose, IsCa, Issuer, KeyIdMethod, KeyPair, KeyUsagePurpose,
    PKCS_ECDSA_P256_SHA256, RevokedCertParams, SerialNumber,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::{CLIENT_CERT_HEADER, TestApp};

pub struct TestCertificate {
    pub der: Vec<u8>,
    pub jwk: Value,
    signing_key: EncodingKey,
}

fn new_key() -> KeyPair {
    KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).expect("generate key")
}

pub fn named(common_name: &str) -> CertificateParams {
    let mut params = CertificateParams::new(Vec::new()).expect("certificate params");
    params.distinguished_name = rcgen::DistinguishedName::new();
    params.distinguished_name.push(DnType::CountryName, "FR");
    params
        .distinguished_name
        .push(DnType::CommonName, common_name);
    params
}

pub fn client_numbered(common_name: &str, serial: u64) -> CertificateParams {
    let mut params = client_named(common_name);
    params.serial_number = Some(SerialNumber::from(serial));
    params
}

pub struct CrlServer {
    pub url: String,
    published: Arc<Mutex<Vec<u8>>>,
}

impl CrlServer {
    pub async fn publishing(crl: Vec<u8>) -> Self {
        let published = Arc::new(Mutex::new(crl));
        let served = Arc::clone(&published);
        let router = Router::new().route(
            "/ca.crl",
            get(move || {
                let served = Arc::clone(&served);
                async move { served.lock().expect("crl lock").clone() }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind the crl server");
        let url = format!(
            "http://{}/ca.crl",
            listener.local_addr().expect("crl server address")
        );
        tokio::spawn(async move {
            axum::serve(listener, router).await.expect("serve crls");
        });

        Self { url, published }
    }

    pub fn publish(&self, crl: Vec<u8>) {
        *self.published.lock().expect("crl lock") = crl;
    }
}

pub async fn unreachable_url() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("reserve a port");
    format!(
        "http://{}/ca.crl",
        listener.local_addr().expect("reserved address")
    )
}

pub fn client_named(common_name: &str) -> CertificateParams {
    let mut params = named(common_name);
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
    params
}

pub struct TestAuthority {
    pub der: Vec<u8>,
    pub pem: String,
    issuer: Issuer<'static, KeyPair>,
}

impl TestAuthority {
    pub fn new(common_name: &str) -> Self {
        let key = new_key();
        let mut params = named(common_name);
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        let certificate = params.self_signed(&key).expect("self sign");

        Self {
            der: certificate.der().to_vec(),
            pem: certificate.pem(),
            issuer: Issuer::new(params, key),
        }
    }

    pub fn crl(&self, revoked: &[u64]) -> Vec<u8> {
        let day = |date: chrono::DateTime<Utc>| {
            rcgen::date_time_ymd(date.year(), date.month() as u8, date.day() as u8)
        };
        let yesterday = Utc::now() - Days::new(1);

        CertificateRevocationListParams {
            this_update: day(yesterday),
            next_update: day(yesterday + Days::new(30)),
            crl_number: SerialNumber::from(1u64),
            issuing_distribution_point: None,
            revoked_certs: revoked
                .iter()
                .map(|serial| RevokedCertParams {
                    serial_number: SerialNumber::from(*serial),
                    revocation_time: day(yesterday),
                    reason_code: None,
                    invalidity_date: None,
                })
                .collect(),
            key_identifier_method: KeyIdMethod::Sha256,
        }
        .signed_by(&self.issuer)
        .expect("sign crl")
        .der()
        .to_vec()
    }

    pub fn issue(&self, params: CertificateParams) -> TestCertificate {
        let key = new_key();
        let der = params
            .signed_by(&key, &self.issuer)
            .expect("issue certificate")
            .der()
            .to_vec();

        TestCertificate::of(&key, der)
    }
}

impl TestCertificate {
    fn of(key: &KeyPair, der: Vec<u8>) -> Self {
        let point = key.public_key_raw();
        let jwk = json!({
            "kty": "EC",
            "crv": "P-256",
            "x": URL_SAFE_NO_PAD.encode(&point[1..33]),
            "y": URL_SAFE_NO_PAD.encode(&point[33..]),
            "x5c": [STANDARD.encode(&der)],
        });

        let signing_key =
            EncodingKey::from_ec_pem(key.serialize_pem().as_bytes()).expect("signing key");

        Self {
            der,
            jwk,
            signing_key,
        }
    }

    pub fn assertion(&self, client_id: &str, audience: &str) -> String {
        let now = chrono::Utc::now().timestamp();
        let claims = json!({
            "iss": client_id,
            "sub": client_id,
            "aud": audience,
            "iat": now,
            "exp": now + 60,
            "jti": Uuid::new_v4().to_string(),
        });

        jsonwebtoken::encode(&Header::new(Algorithm::ES256), &claims, &self.signing_key)
            .expect("sign the assertion")
    }

    pub fn self_signed() -> Self {
        let key = new_key();
        let params = CertificateParams::new(Vec::new()).expect("certificate params");
        let der = params.self_signed(&key).expect("self sign").der().to_vec();

        Self::of(&key, der)
    }

    pub fn pem(&self) -> String {
        format!(
            "-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n",
            STANDARD.encode(&self.der)
        )
    }

    pub fn header(&self) -> HeaderValue {
        HeaderValue::from_str(&format!(":{}:", STANDARD.encode(&self.der))).expect("header value")
    }

    pub fn thumbprint(&self) -> String {
        Self::thumbprint_of(&self.der)
    }

    pub fn thumbprint_of(der: &[u8]) -> String {
        URL_SAFE_NO_PAD.encode(Sha256::digest(der))
    }

    pub fn key_set(&self) -> Value {
        json!({ "keys": [self.jwk] })
    }
}

pub fn presenting(request: TestRequest, certificate: &TestCertificate) -> TestRequest {
    request.add_header(CLIENT_CERT_HEADER, certificate.header())
}

pub struct CreatedClient {
    pub id: Uuid,
    pub client_id: String,
    pub secret: Option<String>,
}

pub async fn create_client_response(
    server: &TestServer,
    app: &TestApp,
    settings: Value,
) -> (String, TestResponse) {
    let token = app.admin_token(server).await;
    let client_id = format!("mtls-{}", Uuid::new_v4().simple());
    let mut body = json!({
        "client_id": client_id,
        "name": "mTLS client",
        "client_type": "confidential",
        "protocol": "openid-connect",
        "public_client": false,
        "service_account_enabled": true,
        "oauth_device_code_grant_enabled": true,
        "enabled": true,
    });
    body.as_object_mut()
        .expect("object")
        .extend(settings.as_object().expect("object").clone());

    let response = server
        .post(&app.path("/clients"))
        .add_header("Authorization", format!("Bearer {token}"))
        .json(&body)
        .await;

    (client_id, response)
}

pub async fn create_client(server: &TestServer, app: &TestApp, settings: Value) -> CreatedClient {
    let (client_id, response) = create_client_response(server, app, settings).await;
    assert_eq!(response.status_code(), 201, "{}", response.text());
    let created: Value = response.json();

    CreatedClient {
        id: created["id"]
            .as_str()
            .and_then(|id| Uuid::parse_str(id).ok())
            .expect("client id"),
        client_id,
        secret: created["client_secret"].as_str().map(str::to_string),
    }
}

pub async fn self_signed_client(
    server: &TestServer,
    app: &TestApp,
    certificate: &TestCertificate,
) -> CreatedClient {
    create_client(
        server,
        app,
        json!({
            "token_endpoint_auth_method": "self_signed_tls_client_auth",
            "jwks": certificate.key_set(),
        }),
    )
    .await
}

pub fn client_credentials(server: &TestServer, app: &TestApp, client_id: &str) -> TestRequest {
    server.post(&app.oidc("token")).form(&[
        ("grant_type", "client_credentials"),
        ("client_id", client_id),
    ])
}

pub async fn trust(server: &TestServer, app: &TestApp, authority: &TestAuthority) -> Uuid {
    trust_checking(server, app, authority, None).await
}

pub async fn trust_checking(
    server: &TestServer,
    app: &TestApp,
    authority: &TestAuthority,
    crl_url: Option<&str>,
) -> Uuid {
    let token = app.admin_token(server).await;
    let response = server
        .post(&app.path("/trust-anchors"))
        .add_header("Authorization", format!("Bearer {token}"))
        .json(&json!({
            "name": format!("anchor-{}", Uuid::new_v4().simple()),
            "certificate_pem": authority.pem,
            "crl_url": crl_url,
        }))
        .await;
    assert_eq!(response.status_code(), 201, "{}", response.text());

    response.json::<Value>()["id"]
        .as_str()
        .and_then(|id| Uuid::parse_str(id).ok())
        .expect("trust anchor id")
}

pub async fn issued_client(
    server: &TestServer,
    app: &TestApp,
    kind: &str,
    value: &str,
) -> CreatedClient {
    create_client(
        server,
        app,
        json!({
            "token_endpoint_auth_method": "tls_client_auth",
            "certificate_subject": { "kind": kind, "value": value },
        }),
    )
    .await
}
