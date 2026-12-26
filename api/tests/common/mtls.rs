use axum::http::{HeaderValue, StatusCode};
use axum_test::{TestRequest, TestResponse, TestServer};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use std::sync::Arc;

use axum::Router;
use axum::body::Bytes;
use axum::routing::{get, post};
use chrono::{DateTime, Datelike, Days, TimeDelta, Utc};
use der::asn1::{BitString, GeneralizedTime, Null, ObjectIdentifier, OctetString};
use der::{Decode, Encode};
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use rcgen::{
    BasicConstraints, CertificateParams, CertificateRevocationListParams, DnType,
    ExtendedKeyUsagePurpose, IsCa, Issuer, KeyIdMethod, KeyPair, KeyUsagePurpose,
    PKCS_ECDSA_P256_SHA256, RevokedCertParams, SerialNumber, SigningKey,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::task::JoinHandle;
use uuid::Uuid;
use x509_cert::Certificate;
use x509_cert::spki::AlgorithmIdentifierOwned;
use x509_ocsp::{
    BasicOcspResponse, CertStatus, OcspGeneralizedTime, OcspRequest, OcspResponse,
    OcspResponseStatus, ResponderId, ResponseBytes, ResponseData, RevokedInfo, SingleResponse,
    Version,
};

use super::{CLIENT_CERT_HEADER, TestApp};

const ECDSA_WITH_SHA256: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.10045.4.3.2");
const BASIC_OCSP_RESPONSE: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.6.1.5.5.7.48.1.1");
const FIRST_OTHER_SERIAL: u64 = 0x4000_0000_0000_0000;

pub struct TestCertificate {
    pub der: Vec<u8>,
    pub jwk: Value,
    signing_key: EncodingKey,
    pub key_pem: String,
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

pub struct RevocationSource {
    pub url: String,
    serving: JoinHandle<()>,
}

impl Drop for RevocationSource {
    fn drop(&mut self) {
        self.serving.abort();
    }
}

impl RevocationSource {
    async fn serving(path: &str, router: Router) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind the revocation source");
        let url = format!(
            "http://{}{path}",
            listener.local_addr().expect("revocation source address")
        );
        let serving = tokio::spawn(async move {
            axum::serve(listener, router)
                .await
                .expect("serve the revocation source");
        });

        Self { url, serving }
    }

    pub async fn publishing(crl: Vec<u8>) -> Self {
        let published = Arc::new(crl);
        let router = Router::new().route(
            "/ca.crl",
            get(move || {
                let published = Arc::clone(&published);
                async move { published.to_vec() }
            }),
        );

        Self::serving("/ca.crl", router).await
    }

    pub async fn reporting_revoked(authority: &TestAuthority, revoked: &TestCertificate) -> Self {
        let signer = Arc::new(authority.signing_key());
        let revoked = Certificate::from_der(&revoked.der)
            .expect("revoked certificate")
            .tbs_certificate
            .serial_number
            .as_bytes()
            .to_vec();
        let router = Router::new().route(
            "/",
            post(move |request: Bytes| {
                let signer = Arc::clone(&signer);
                let revoked = revoked.clone();
                async move { ocsp_answer(&signer, &request, &revoked) }
            }),
        );

        Self::serving("/", router).await
    }

    pub async fn unavailable() -> Self {
        let router = Router::new().fallback(|| async { StatusCode::SERVICE_UNAVAILABLE });

        Self::serving("/ca.crl", router).await
    }
}

fn generalized(at: DateTime<Utc>) -> OcspGeneralizedTime {
    let seconds = u64::try_from(at.timestamp()).expect("after the epoch");
    OcspGeneralizedTime(
        GeneralizedTime::from_unix_duration(std::time::Duration::from_secs(seconds)).expect("time"),
    )
}

fn ocsp_answer(signer: &KeyPair, request: &[u8], revoked: &[u8]) -> Vec<u8> {
    let request = OcspRequest::from_der(request).expect("ocsp request");
    let cert_id = request.tbs_request.request_list[0].req_cert.clone();
    let now = Utc::now();
    let cert_status = match cert_id.serial_number.as_bytes() == revoked {
        true => CertStatus::Revoked(RevokedInfo {
            revocation_time: generalized(now - TimeDelta::days(1)),
            revocation_reason: None,
        }),
        false => CertStatus::Good(Null),
    };

    let data = ResponseData {
        version: Version::V1,
        responder_id: ResponderId::ByKey(OctetString::new(vec![7; 20]).expect("key hash")),
        produced_at: generalized(now),
        responses: vec![SingleResponse {
            cert_id,
            cert_status,
            this_update: generalized(now - TimeDelta::hours(1)),
            next_update: Some(generalized(now + TimeDelta::hours(6))),
            single_extensions: None,
        }],
        response_extensions: None,
    };
    let signature = signer
        .sign(&data.to_der().expect("encode response data"))
        .expect("sign response");
    let basic = BasicOcspResponse {
        tbs_response_data: data,
        signature_algorithm: AlgorithmIdentifierOwned {
            oid: ECDSA_WITH_SHA256,
            parameters: None,
        },
        signature: BitString::from_bytes(&signature).expect("signature"),
        certs: None,
    };

    OcspResponse {
        response_status: OcspResponseStatus::Successful,
        response_bytes: Some(ResponseBytes {
            response_type: BASIC_OCSP_RESPONSE,
            response: OctetString::new(basic.to_der().expect("encode basic response"))
                .expect("octets"),
        }),
    }
    .to_der()
    .expect("encode response")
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
    key: Vec<u8>,
}

impl TestAuthority {
    pub fn new(common_name: &str) -> Self {
        Self::signed_by_itself(named(common_name))
    }

    pub fn expired(common_name: &str) -> Self {
        let mut params = named(common_name);
        params.not_before = rcgen::date_time_ymd(2020, 1, 1);
        params.not_after = rcgen::date_time_ymd(2021, 1, 1);
        Self::signed_by_itself(params)
    }

    fn signed_by_itself(mut params: CertificateParams) -> Self {
        let key = new_key();
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        let certificate = params.self_signed(&key).expect("self sign");

        Self {
            der: certificate.der().to_vec(),
            pem: certificate.pem(),
            key: key.serialize_der(),
            issuer: Issuer::new(params, key),
        }
    }

    fn signing_key(&self) -> KeyPair {
        KeyPair::try_from(self.key.as_slice()).expect("signing key")
    }

    pub fn crl_revoking_others(&self, others: usize) -> Vec<u8> {
        let others: Vec<u64> = (FIRST_OTHER_SERIAL..).take(others).collect();
        self.crl(&others)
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

        let key_pem = key.serialize_pem();
        let signing_key = EncodingKey::from_ec_pem(key_pem.as_bytes()).expect("signing key");

        Self {
            der,
            jwk,
            signing_key,
            key_pem,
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
    trust_reading(server, app, authority, json!({ "crl_url": crl_url })).await
}

pub async fn trust_asking(
    server: &TestServer,
    app: &TestApp,
    authority: &TestAuthority,
    ocsp_url: &str,
) -> Uuid {
    trust_reading(server, app, authority, json!({ "ocsp_url": ocsp_url })).await
}

async fn trust_reading(
    server: &TestServer,
    app: &TestApp,
    authority: &TestAuthority,
    sources: Value,
) -> Uuid {
    let token = app.admin_token(server).await;
    let mut anchor = json!({
        "name": format!("anchor-{}", Uuid::new_v4().simple()),
        "certificate_pem": authority.pem,
    });
    anchor
        .as_object_mut()
        .expect("object")
        .extend(sources.as_object().expect("object").clone());
    let response = server
        .post(&app.path("/trust-anchors"))
        .add_header("Authorization", format!("Bearer {token}"))
        .json(&anchor)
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
