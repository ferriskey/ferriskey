use axum::http::HeaderValue;
use axum_test::{TestRequest, TestResponse, TestServer};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use rcgen::{CertificateParams, KeyPair, PKCS_ECDSA_P256_SHA256};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::{CLIENT_CERT_HEADER, TestApp};

pub struct TestCertificate {
    pub der: Vec<u8>,
    pub jwk: Value,
    signing_key: EncodingKey,
}

impl TestCertificate {
    pub fn self_signed() -> Self {
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).expect("generate key");
        let params = CertificateParams::new(Vec::new()).expect("certificate params");
        let der = params.self_signed(&key).expect("self sign").der().to_vec();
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

    pub fn header(&self) -> HeaderValue {
        HeaderValue::from_str(&format!(":{}:", STANDARD.encode(&self.der))).expect("header value")
    }

    pub fn thumbprint(&self) -> String {
        URL_SAFE_NO_PAD.encode(Sha256::digest(&self.der))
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
