use std::sync::Arc;

use chrono::{DateTime, Utc};
use jsonwebtoken::jwk::{Jwk, JwkSet, PublicKeyUse};
use jsonwebtoken::{Algorithm, DecodingKey, Header, Validation};
use tracing::warn;

use crate::domain::authentication::client_assertion::certificate::key_set_holds;
use crate::domain::authentication::client_assertion::entities::{
    ASSERTION_LEEWAY_SECONDS, AssertionClaims, AssertionIssuer, CLIENT_SECRET_JWT_ALGORITHMS,
    ClientAssertionError, MAX_ASSERTION_LIFETIME_SECONDS, MAX_JTI_CHARS,
    PRIVATE_KEY_JWT_ALGORITHMS, remembered_until,
};
use crate::domain::authentication::client_assertion::ports::{
    ClientAssertionReplayStore, ClientAssertionVerifier, ClientCertificateVerifier,
    ClientJwksFetcher,
};
use crate::domain::authentication::client_authentication::{ClientAssertion, ClientProof};
use crate::domain::certificate::{
    CertificateTrustValidator, ClientCertificate, TrustAnchorRepository,
};
use crate::domain::client::entities::Client;
use crate::domain::client::entities::auth_method::{ClientKeySource, TokenEndpointAuthMethod};
use crate::domain::common::entities::app_errors::CoreError;

#[derive(Debug)]
pub struct ClientAssertionVerifierImpl<J, S, T, V>
where
    J: ClientJwksFetcher,
    S: ClientAssertionReplayStore,
    T: TrustAnchorRepository,
    V: CertificateTrustValidator,
{
    jwks_fetcher: Arc<J>,
    replay_store: Arc<S>,
    trust_anchors: Arc<T>,
    trust_validator: Arc<V>,
}

impl<J, S, T, V> Clone for ClientAssertionVerifierImpl<J, S, T, V>
where
    J: ClientJwksFetcher,
    S: ClientAssertionReplayStore,
    T: TrustAnchorRepository,
    V: CertificateTrustValidator,
{
    fn clone(&self) -> Self {
        Self {
            jwks_fetcher: Arc::clone(&self.jwks_fetcher),
            replay_store: Arc::clone(&self.replay_store),
            trust_anchors: Arc::clone(&self.trust_anchors),
            trust_validator: Arc::clone(&self.trust_validator),
        }
    }
}

impl<J, S, T, V> ClientAssertionVerifierImpl<J, S, T, V>
where
    J: ClientJwksFetcher,
    S: ClientAssertionReplayStore,
    T: TrustAnchorRepository,
    V: CertificateTrustValidator,
{
    pub fn new(
        jwks_fetcher: Arc<J>,
        replay_store: Arc<S>,
        trust_anchors: Arc<T>,
        trust_validator: Arc<V>,
    ) -> Self {
        Self {
            jwks_fetcher,
            replay_store,
            trust_anchors,
            trust_validator,
        }
    }

    async fn check(
        &self,
        client: &Client,
        assertion: &ClientAssertion,
    ) -> Result<ClientProof, ClientAssertionError> {
        let jwt = assertion.jwt.expose();
        let header =
            jsonwebtoken::decode_header(jwt).map_err(|_| ClientAssertionError::Malformed)?;

        let verify =
            |key: &DecodingKey| verified_claims(jwt, key, header.alg, &client.client_id, assertion);

        let (proof, claims) = match client.token_endpoint_auth_method {
            TokenEndpointAuthMethod::PrivateKeyJwt => {
                if !PRIVATE_KEY_JWT_ALGORITHMS.contains(&header.alg) {
                    return Err(ClientAssertionError::UnsupportedAlgorithm);
                }
                let key = self.client_key(client, &header).await?;
                (ClientProof::PrivateKeyJwt, verify(&key)?)
            }
            TokenEndpointAuthMethod::ClientSecretJwt => {
                if !CLIENT_SECRET_JWT_ALGORITHMS.contains(&header.alg) {
                    return Err(ClientAssertionError::UnsupportedAlgorithm);
                }
                let secret = client.secret_str().ok_or(ClientAssertionError::NoKeys)?;
                let previous = client
                    .previous_secret
                    .as_ref()
                    .filter(|previous| previous.is_valid_at(Utc::now()));
                let claims = match (
                    verify(&DecodingKey::from_secret(secret.as_bytes())),
                    previous,
                ) {
                    (Err(ClientAssertionError::Rejected(_)), Some(previous)) => verify(
                        &DecodingKey::from_secret(previous.secret.expose().as_bytes()),
                    )?,
                    (claims, _) => claims?,
                };
                (ClientProof::SecretJwt, claims)
            }
            _ => return Err(ClientAssertionError::MethodMismatch),
        };

        let expires_at = bounded_expiry(claims.exp, Utc::now())?;

        let jti = claims
            .jti
            .filter(|jti| !jti.is_empty() && jti.chars().count() <= MAX_JTI_CHARS)
            .ok_or(ClientAssertionError::MissingJti)?;

        let first_use = self
            .replay_store
            .record(&AssertionIssuer::LocalClient(client.id), &jti, expires_at)
            .await
            .map_err(|_| ClientAssertionError::Store)?;

        if !first_use {
            return Err(ClientAssertionError::Replayed);
        }

        Ok(proof)
    }

    async fn client_key(
        &self,
        client: &Client,
        header: &Header,
    ) -> Result<DecodingKey, ClientAssertionError> {
        match client.key_source().ok_or(ClientAssertionError::NoKeys)? {
            ClientKeySource::Inline(jwks) => {
                let set: JwkSet = serde_json::from_value(jwks.0.clone())
                    .map_err(|_| ClientAssertionError::NoKeys)?;
                select_key(&set, header)
            }
            ClientKeySource::Uri(uri) => {
                let set = self.jwks_fetcher.fetch(uri, false).await?;
                match select_key(&set, header) {
                    Err(ClientAssertionError::UnknownKey) => {
                        let set = self.jwks_fetcher.fetch(uri, true).await?;
                        select_key(&set, header)
                    }
                    selected => selected,
                }
            }
        }
    }
}

impl<J, S, T, V> ClientAssertionVerifierImpl<J, S, T, V>
where
    J: ClientJwksFetcher,
    S: ClientAssertionReplayStore,
    T: TrustAnchorRepository,
    V: CertificateTrustValidator,
{
    async fn check_certificate(
        &self,
        client: &Client,
        certificate: &ClientCertificate,
    ) -> Result<ClientProof, ClientAssertionError> {
        match client.token_endpoint_auth_method {
            TokenEndpointAuthMethod::SelfSignedTlsClientAuth => {
                self.check_self_signed(client, certificate).await
            }
            TokenEndpointAuthMethod::TlsClientAuth => self.check_issued(client, certificate).await,
            _ => Err(ClientAssertionError::MethodMismatch),
        }
    }

    async fn check_self_signed(
        &self,
        client: &Client,
        certificate: &ClientCertificate,
    ) -> Result<ClientProof, ClientAssertionError> {
        let held = match client.key_source().ok_or(ClientAssertionError::NoKeys)? {
            ClientKeySource::Inline(jwks) => {
                let set: JwkSet = serde_json::from_value(jwks.0.clone())
                    .map_err(|_| ClientAssertionError::NoKeys)?;
                key_set_holds(&set, certificate)
            }
            ClientKeySource::Uri(uri) => {
                key_set_holds(&self.jwks_fetcher.fetch(uri, false).await?, certificate)
                    || key_set_holds(&self.jwks_fetcher.fetch(uri, true).await?, certificate)
            }
        };

        if held {
            Ok(ClientProof::SelfSignedCertificate)
        } else {
            Err(ClientAssertionError::UnknownCertificate)
        }
    }

    async fn check_issued(
        &self,
        client: &Client,
        certificate: &ClientCertificate,
    ) -> Result<ClientProof, ClientAssertionError> {
        let subject = client
            .certificate_subject
            .as_ref()
            .ok_or(ClientAssertionError::NoCertificateSubject)?;

        let anchors = self
            .trust_anchors
            .list(client.realm_id)
            .await
            .map_err(|_| ClientAssertionError::Store)?;
        self.trust_validator
            .validate(certificate, &anchors, Utc::now())
            .await
            .map_err(ClientAssertionError::Untrusted)?;

        if subject.matches(certificate) {
            Ok(ClientProof::CaIssuedCertificate)
        } else {
            Err(ClientAssertionError::SubjectMismatch)
        }
    }
}

impl<J, S, T, V> ClientCertificateVerifier for ClientAssertionVerifierImpl<J, S, T, V>
where
    J: ClientJwksFetcher,
    S: ClientAssertionReplayStore,
    T: TrustAnchorRepository,
    V: CertificateTrustValidator,
{
    async fn verify_certificate(
        &self,
        client: &Client,
        certificate: &ClientCertificate,
    ) -> Result<ClientProof, CoreError> {
        self.check_certificate(client, certificate)
            .await
            .map_err(|reason| {
                warn!(client_id = %client.client_id, %reason, "client certificate refused");
                CoreError::from(reason)
            })
    }
}

impl<J, S, T, V> ClientAssertionVerifier for ClientAssertionVerifierImpl<J, S, T, V>
where
    J: ClientJwksFetcher,
    S: ClientAssertionReplayStore,
    T: TrustAnchorRepository,
    V: CertificateTrustValidator,
{
    async fn verify(
        &self,
        client: &Client,
        assertion: &ClientAssertion,
    ) -> Result<ClientProof, CoreError> {
        self.check(client, assertion).await.map_err(|reason| {
            warn!(client_id = %client.client_id, %reason, "client assertion refused");
            CoreError::from(reason)
        })
    }
}

/// The key of `set` that signed the assertion: the one named by `kid`, or,
/// without a `kid`, the only signing key of the algorithm's family.
fn select_key(set: &JwkSet, header: &Header) -> Result<DecodingKey, ClientAssertionError> {
    let signs = |jwk: &&Jwk| {
        !matches!(
            jwk.common.public_key_use,
            Some(PublicKeyUse::Encryption | PublicKeyUse::Other(_))
        )
    };

    let jwk = match header.kid.as_deref() {
        Some(kid) => set.find(kid).filter(signs),
        None => {
            let mut candidates = set.keys.iter().filter(signs).filter(|jwk| {
                DecodingKey::from_jwk(jwk).is_ok_and(|key| key.family() == header.alg.family())
            });
            match (candidates.next(), candidates.next()) {
                (Some(only), None) => Some(only),
                _ => None,
            }
        }
    }
    .ok_or(ClientAssertionError::UnknownKey)?;

    if let Some(pinned) = jwk.common.key_algorithm
        && pinned.to_string() != format!("{:?}", header.alg)
    {
        return Err(ClientAssertionError::UnsupportedAlgorithm);
    }

    let key = DecodingKey::from_jwk(jwk).map_err(|_| ClientAssertionError::NoKeys)?;
    if key.family() != header.alg.family() {
        return Err(ClientAssertionError::UnsupportedAlgorithm);
    }

    Ok(key)
}

/// Signature, `iss` = `sub` = the client id, `aud` naming this server, `exp`
/// and `nbf` (RFC 7523 §3).
fn verified_claims(
    jwt: &str,
    key: &DecodingKey,
    alg: Algorithm,
    client_id: &str,
    assertion: &ClientAssertion,
) -> Result<AssertionClaims, ClientAssertionError> {
    let mut validation = Validation::new(alg);
    validation.set_required_spec_claims(&["exp", "iss", "sub", "aud"]);
    validation.set_issuer(&[client_id]);
    validation.sub = Some(client_id.to_string());
    validation.set_audience(&assertion.audiences);
    validation.validate_nbf = true;
    validation.leeway = ASSERTION_LEEWAY_SECONDS;

    jsonwebtoken::decode::<AssertionClaims>(jwt, key, &validation)
        .map(|data| data.claims)
        .map_err(|error| ClientAssertionError::Rejected(error.to_string()))
}

fn bounded_expiry(exp: i64, now: DateTime<Utc>) -> Result<DateTime<Utc>, ClientAssertionError> {
    if exp > now.timestamp() + MAX_ASSERTION_LIFETIME_SECONDS + ASSERTION_LEEWAY_SECONDS as i64 {
        return Err(ClientAssertionError::TooLongLived);
    }

    remembered_until(exp).ok_or(ClientAssertionError::Rejected(
        "exp is out of range".to_string(),
    ))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Mutex;

    use chrono::Utc;
    use ferriskey_security::jwt::algorithm::SigningAlgorithm;
    use ferriskey_security::jwt::entities::JwtKeyPair;
    use jsonwebtoken::jwk::JwkSet;
    use jsonwebtoken::{Algorithm, EncodingKey, Header};
    use serde_json::{Value, json};
    use uuid::Uuid;

    use super::*;
    use crate::domain::authentication::client_assertion::certificate::tests::{
        elliptic_curve_holder, with_certificate,
    };
    use crate::domain::authentication::client_assertion::ports::{
        MockClientAssertionReplayStore, MockClientJwksFetcher,
    };
    use crate::domain::authentication::client_authentication::tests::client;
    use crate::domain::certificate::trust_anchor::{
        MockCertificateTrustValidator, MockTrustAnchorRepository,
    };
    use crate::domain::certificate::{
        CertificateIdentity, CertificatePublicKey, CertificateSubject, CertificateThumbprint,
        CertificateTrustError, DistinguishedName, RevocationSettings, SubjectAlternativeNames,
        TrustAnchor,
    };
    use crate::domain::client::entities::PreviousClientSecret;
    use crate::domain::client::entities::auth_method::ClientJwks;
    use crate::domain::realm::entities::RealmId;

    type Mutation = fn(&mut Value, i64);

    const AUDIENCE: &str = "https://iam.example/realms/acme";
    const JWKS_URI: &str = "https://app.example/jwks.json";

    struct Signer {
        kid: String,
        encoding: EncodingKey,
        jwk: Value,
    }

    fn signer() -> Signer {
        let (private, public) =
            JwtKeyPair::generate(SigningAlgorithm::Rs256).expect("generate a key");
        let certificate =
            JwtKeyPair::self_signed_certificate(&private, "test").expect("certificate");
        let pair = JwtKeyPair::from_pem(
            SigningAlgorithm::Rs256,
            &private,
            &public,
            Some(&certificate),
            Uuid::new_v4(),
            Uuid::new_v4(),
        )
        .expect("key pair");
        let jwk = serde_json::to_value(pair.to_jwk_key().expect("jwk")).expect("json");
        Signer {
            kid: jwk["kid"].as_str().expect("kid").to_string(),
            encoding: EncodingKey::from_rsa_pem(private.as_bytes()).expect("encoding key"),
            jwk,
        }
    }

    fn key_set(signers: &[&Signer]) -> Value {
        json!({ "keys": signers.iter().map(|s| s.jwk.clone()).collect::<Vec<_>>() })
    }

    fn claims(client_id: &str) -> Value {
        let now = Utc::now().timestamp();
        json!({
            "iss": client_id,
            "sub": client_id,
            "aud": AUDIENCE,
            "exp": now + 60,
            "iat": now,
            "jti": Uuid::new_v4().to_string(),
        })
    }

    fn sign(signer: &Signer, claims: &Value) -> ClientAssertion {
        let mut header = Header::new(Algorithm::RS256);
        header.kid = Some(signer.kid.clone());
        let jwt = jsonwebtoken::encode(&header, claims, &signer.encoding).expect("sign");
        ClientAssertion::new(jwt, vec![AUDIENCE.to_string()])
    }

    fn private_key_client(jwks: Option<Value>, jwks_uri: Option<&str>) -> Client {
        let mut client = client(false);
        client.token_endpoint_auth_method = TokenEndpointAuthMethod::PrivateKeyJwt;
        client.jwks = jwks.map(ClientJwks);
        client.jwks_uri = jwks_uri.map(str::to_string);
        client
    }

    fn accepting_store() -> MockClientAssertionReplayStore {
        let mut store = MockClientAssertionReplayStore::new();
        store
            .expect_record()
            .returning(|_, _, _| Box::pin(async { Ok(true) }));
        store
    }

    fn remembering_store() -> MockClientAssertionReplayStore {
        let seen = Mutex::new(HashMap::<(AssertionIssuer, String), DateTime<Utc>>::new());
        let mut store = MockClientAssertionReplayStore::new();
        store
            .expect_record()
            .returning(move |issuer, jti, expires_at| {
                let mut seen = seen.lock().expect("lock");
                let key = (issuer.clone(), jti.to_string());
                let fresh = seen.get(&key).is_none_or(|until| *until < Utc::now());
                if fresh {
                    seen.insert(key, expires_at);
                }
                Box::pin(async move { Ok(fresh) })
            });
        store
    }

    fn no_fetch() -> MockClientJwksFetcher {
        let mut fetcher = MockClientJwksFetcher::new();
        fetcher.expect_fetch().never();
        fetcher
    }

    type TestVerifier = ClientAssertionVerifierImpl<
        MockClientJwksFetcher,
        MockClientAssertionReplayStore,
        MockTrustAnchorRepository,
        MockCertificateTrustValidator,
    >;

    fn verifier(
        fetcher: MockClientJwksFetcher,
        store: MockClientAssertionReplayStore,
    ) -> TestVerifier {
        ClientAssertionVerifierImpl::new(
            Arc::new(fetcher),
            Arc::new(store),
            Arc::new(MockTrustAnchorRepository::new()),
            Arc::new(MockCertificateTrustValidator::new()),
        )
    }

    fn trusting(
        anchors: MockTrustAnchorRepository,
        validator: MockCertificateTrustValidator,
    ) -> TestVerifier {
        ClientAssertionVerifierImpl::new(
            Arc::new(no_fetch()),
            Arc::new(MockClientAssertionReplayStore::new()),
            Arc::new(anchors),
            Arc::new(validator),
        )
    }

    const BILLING: &str = "CN=billing,C=FR";

    fn issued_client(subject: Option<&str>) -> Client {
        let mut client = client(false);
        client.token_endpoint_auth_method = TokenEndpointAuthMethod::TlsClientAuth;
        client.certificate_subject = subject.and_then(|subject| {
            CertificateSubject::from_kind_and_value("subject_dn", subject).ok()
        });
        client
    }

    fn certificate_of(subject: &str) -> ClientCertificate {
        ClientCertificate::new(
            vec![0x30],
            CertificateThumbprint::try_from(
                "47DEQpj8HBSa-_TImW-5JCeuQeRkm5NMpJWZG3hSuFU".to_string(),
            )
            .expect("thumbprint"),
            CertificateIdentity {
                subject: DistinguishedName::parse_rfc4514(subject).expect("subject"),
                alternative_names: SubjectAlternativeNames::default(),
                public_key: CertificatePublicKey::Unsupported,
            },
        )
    }

    fn anchor_of(realm_id: RealmId) -> TrustAnchor {
        let now = Utc::now();
        TrustAnchor {
            id: Uuid::new_v4(),
            realm_id,
            name: "Example CA".to_string(),
            certificate_der: vec![0x30],
            thumbprint: CertificateThumbprint::try_from(
                "47DEQpj8HBSa-_TImW-5JCeuQeRkm5NMpJWZG3hSuFU".to_string(),
            )
            .expect("thumbprint"),
            subject: "CN=Example CA".to_string(),
            not_before: now,
            not_after: now,
            created_at: now,
            updated_at: now,
            revocation: RevocationSettings::default(),
        }
    }

    fn anchors_of(realm_id: RealmId) -> MockTrustAnchorRepository {
        let mut anchors = MockTrustAnchorRepository::new();
        anchors
            .expect_list()
            .withf(move |asked| *asked == realm_id)
            .times(1)
            .returning(move |realm_id| Box::pin(async move { Ok(vec![anchor_of(realm_id)]) }));
        anchors
    }

    fn untouched_anchors() -> MockTrustAnchorRepository {
        let mut anchors = MockTrustAnchorRepository::new();
        anchors.expect_list().never();
        anchors
    }

    fn validating(outcome: Result<(), CertificateTrustError>) -> MockCertificateTrustValidator {
        let mut validator = MockCertificateTrustValidator::new();
        validator
            .expect_validate()
            .withf(|_, anchors, _| anchors.len() == 1)
            .times(1)
            .returning(move |_, _, _| {
                let outcome = outcome.clone();
                Box::pin(async move { outcome })
            });
        validator
    }

    fn never_validating() -> MockCertificateTrustValidator {
        let mut validator = MockCertificateTrustValidator::new();
        validator.expect_validate().never();
        validator
    }

    #[tokio::test]
    async fn spec_2129_1_a_trusted_certificate_with_the_registered_subject_is_accepted() {
        let client = issued_client(Some(BILLING));
        let verifier = trusting(anchors_of(client.realm_id), validating(Ok(())));

        assert_eq!(
            verifier
                .check_certificate(&client, &certificate_of(BILLING))
                .await,
            Ok(ClientProof::CaIssuedCertificate)
        );
    }

    #[tokio::test]
    async fn spec_2129_2_only_the_anchors_of_the_client_realm_are_asked() {
        let client = issued_client(Some(BILLING));
        let mut anchors = MockTrustAnchorRepository::new();
        let realm_id = client.realm_id;
        anchors.expect_list().times(1).returning(move |asked| {
            assert_eq!(asked, realm_id);
            Box::pin(async { Ok(Vec::new()) })
        });
        let mut validator = MockCertificateTrustValidator::new();
        validator
            .expect_validate()
            .withf(|_, anchors, _| anchors.is_empty())
            .returning(|_, _, _| Box::pin(async { Err(CertificateTrustError::UnknownIssuer) }));
        let verifier = trusting(anchors, validator);

        assert_eq!(
            verifier
                .check_certificate(&client, &certificate_of(BILLING))
                .await,
            Err(ClientAssertionError::Untrusted(
                CertificateTrustError::UnknownIssuer
            ))
        );
    }

    #[tokio::test]
    async fn spec_2129_3_a_certificate_the_realm_does_not_trust_is_refused() {
        for refusal in [
            CertificateTrustError::UnknownIssuer,
            CertificateTrustError::NotValidAtThisTime,
            CertificateTrustError::NotForClientAuthentication,
        ] {
            let client = issued_client(Some(BILLING));
            let verifier = trusting(
                anchors_of(client.realm_id),
                validating(Err(refusal.clone())),
            );

            assert_eq!(
                verifier
                    .check_certificate(&client, &certificate_of(BILLING))
                    .await,
                Err(ClientAssertionError::Untrusted(refusal))
            );
        }
    }

    #[tokio::test]
    async fn spec_2129_3_a_trusted_certificate_with_another_subject_is_refused() {
        let client = issued_client(Some(BILLING));
        let verifier = trusting(anchors_of(client.realm_id), validating(Ok(())));

        assert_eq!(
            verifier
                .check_certificate(&client, &certificate_of("CN=payroll,C=FR"))
                .await,
            Err(ClientAssertionError::SubjectMismatch)
        );
    }

    #[tokio::test]
    async fn the_subject_of_a_certificate_the_realm_does_not_trust_is_not_compared() {
        let client = issued_client(Some(BILLING));
        let verifier = trusting(
            anchors_of(client.realm_id),
            validating(Err(CertificateTrustError::UnknownIssuer)),
        );

        assert_eq!(
            verifier
                .check_certificate(&client, &certificate_of("CN=payroll,C=FR"))
                .await,
            Err(ClientAssertionError::Untrusted(
                CertificateTrustError::UnknownIssuer
            ))
        );
    }

    #[tokio::test]
    async fn a_client_without_a_registered_subject_is_refused() {
        let verifier = trusting(untouched_anchors(), never_validating());

        assert_eq!(
            verifier
                .check_certificate(&issued_client(None), &certificate_of(BILLING))
                .await,
            Err(ClientAssertionError::NoCertificateSubject)
        );
    }

    #[tokio::test]
    async fn anchors_that_cannot_be_read_refuse_the_certificate() {
        let client = issued_client(Some(BILLING));
        let mut anchors = MockTrustAnchorRepository::new();
        anchors
            .expect_list()
            .returning(|_| Box::pin(async { Err(CoreError::InternalServerError) }));
        let verifier = trusting(anchors, never_validating());

        assert_eq!(
            verifier
                .check_certificate(&client, &certificate_of(BILLING))
                .await,
            Err(ClientAssertionError::Store)
        );
    }

    async fn check(
        verifier: &TestVerifier,
        client: &Client,
        assertion: &ClientAssertion,
    ) -> Result<ClientProof, ClientAssertionError> {
        verifier.check(client, assertion).await
    }

    fn self_signed_client(jwks: Option<Value>, jwks_uri: Option<&str>) -> Client {
        let mut client = private_key_client(jwks, jwks_uri);
        client.token_endpoint_auth_method = TokenEndpointAuthMethod::SelfSignedTlsClientAuth;
        client
    }

    fn published(keys: Vec<Value>) -> JwkSet {
        serde_json::from_value(json!({ "keys": keys })).expect("jwk set")
    }

    #[tokio::test]
    async fn spec_2128_1_a_certificate_held_by_the_inline_keys_is_accepted() {
        let holder = elliptic_curve_holder();
        let registered = with_certificate(holder.jwk.clone(), &holder.certificate);
        let client = self_signed_client(Some(json!({ "keys": [registered] })), None);
        let verifier = verifier(no_fetch(), MockClientAssertionReplayStore::new());

        assert_eq!(
            verifier
                .check_certificate(&client, &holder.certificate)
                .await,
            Ok(ClientProof::SelfSignedCertificate)
        );
    }

    #[tokio::test]
    async fn spec_2128_2_a_certificate_no_key_holds_is_refused() {
        let registered = elliptic_curve_holder();
        let presented = elliptic_curve_holder();
        let client = self_signed_client(Some(json!({ "keys": [registered.jwk] })), None);
        let verifier = verifier(no_fetch(), MockClientAssertionReplayStore::new());

        assert_eq!(
            verifier
                .check_certificate(&client, &presented.certificate)
                .await,
            Err(ClientAssertionError::UnknownCertificate)
        );
    }

    #[tokio::test]
    async fn a_certificate_published_after_the_last_fetch_is_found_by_a_refresh() {
        let previous = elliptic_curve_holder();
        let current = elliptic_curve_holder();
        let stale = published(vec![previous.jwk.clone()]);
        let fresh = published(vec![current.jwk.clone()]);
        let mut fetcher = MockClientJwksFetcher::new();
        fetcher
            .expect_fetch()
            .withf(|uri, refresh| uri == JWKS_URI && !refresh)
            .times(1)
            .returning(move |_, _| {
                let stale = stale.clone();
                Box::pin(async move { Ok(stale) })
            });
        fetcher
            .expect_fetch()
            .withf(|uri, refresh| uri == JWKS_URI && *refresh)
            .times(1)
            .returning(move |_, _| {
                let fresh = fresh.clone();
                Box::pin(async move { Ok(fresh) })
            });
        let client = self_signed_client(None, Some(JWKS_URI));
        let verifier = verifier(fetcher, MockClientAssertionReplayStore::new());

        assert_eq!(
            verifier
                .check_certificate(&client, &current.certificate)
                .await,
            Ok(ClientProof::SelfSignedCertificate)
        );
    }

    #[tokio::test]
    async fn a_certificate_the_published_keys_never_hold_is_refused() {
        let registered = elliptic_curve_holder();
        let presented = elliptic_curve_holder();
        let set = published(vec![registered.jwk.clone()]);
        let mut fetcher = MockClientJwksFetcher::new();
        fetcher.expect_fetch().times(2).returning(move |_, _| {
            let set = set.clone();
            Box::pin(async move { Ok(set) })
        });
        let client = self_signed_client(None, Some(JWKS_URI));
        let verifier = verifier(fetcher, MockClientAssertionReplayStore::new());

        assert_eq!(
            verifier
                .check_certificate(&client, &presented.certificate)
                .await,
            Err(ClientAssertionError::UnknownCertificate)
        );
    }

    #[tokio::test]
    async fn a_client_of_another_method_proves_nothing_with_a_certificate() {
        let holder = elliptic_curve_holder();
        let keys = json!({ "keys": [holder.jwk] });
        let verifier = verifier(no_fetch(), MockClientAssertionReplayStore::new());

        for method in [
            TokenEndpointAuthMethod::PrivateKeyJwt,
            TokenEndpointAuthMethod::ClientSecretBasic,
            TokenEndpointAuthMethod::ClientSecretJwt,
        ] {
            let mut client = private_key_client(Some(keys.clone()), None);
            client.token_endpoint_auth_method = method;

            assert_eq!(
                verifier
                    .check_certificate(&client, &holder.certificate)
                    .await,
                Err(ClientAssertionError::MethodMismatch),
                "{method}"
            );
        }
    }

    #[tokio::test]
    async fn a_self_signed_client_without_keys_is_refused() {
        let holder = elliptic_curve_holder();
        let verifier = verifier(no_fetch(), MockClientAssertionReplayStore::new());

        assert_eq!(
            verifier
                .check_certificate(&self_signed_client(None, None), &holder.certificate)
                .await,
            Err(ClientAssertionError::NoKeys)
        );
    }

    #[tokio::test]
    async fn a_well_formed_private_key_jwt_assertion_is_accepted() {
        let signer = signer();
        let client = private_key_client(Some(key_set(&[&signer])), None);
        let verifier = verifier(no_fetch(), accepting_store());

        let proof = check(&verifier, &client, &sign(&signer, &claims("app"))).await;

        assert_eq!(proof, Ok(ClientProof::PrivateKeyJwt));
    }

    #[tokio::test]
    async fn a_replayed_jti_is_refused() {
        let signer = signer();
        let client = private_key_client(Some(key_set(&[&signer])), None);
        let verifier = verifier(no_fetch(), remembering_store());
        let assertion = sign(&signer, &claims("app"));

        assert!(check(&verifier, &client, &assertion).await.is_ok());
        assert_eq!(
            check(&verifier, &client, &assertion).await,
            Err(ClientAssertionError::Replayed)
        );
    }

    #[tokio::test]
    async fn clients_sharing_a_client_id_across_realms_do_not_share_their_jtis() {
        let signer = signer();
        let first = private_key_client(Some(key_set(&[&signer])), None);
        let mut second = first.clone();
        second.id = Uuid::new_v4();
        second.realm_id = RealmId::new(Uuid::new_v4());
        let verifier = verifier(no_fetch(), remembering_store());
        let assertion = sign(&signer, &claims("app"));

        assert!(check(&verifier, &first, &assertion).await.is_ok());
        assert!(check(&verifier, &second, &assertion).await.is_ok());
        assert_eq!(
            check(&verifier, &first, &assertion).await,
            Err(ClientAssertionError::Replayed)
        );
    }

    #[tokio::test]
    async fn an_assertion_past_its_exp_but_within_the_leeway_cannot_be_replayed() {
        let signer = signer();
        let client = private_key_client(Some(key_set(&[&signer])), None);
        let verifier = verifier(no_fetch(), remembering_store());
        let mut claims = claims("app");
        claims["exp"] = json!(Utc::now().timestamp() - ASSERTION_LEEWAY_SECONDS as i64 / 2);
        let assertion = sign(&signer, &claims);

        assert!(check(&verifier, &client, &assertion).await.is_ok());
        assert_eq!(
            check(&verifier, &client, &assertion).await,
            Err(ClientAssertionError::Replayed)
        );
    }

    #[test]
    fn a_jti_is_remembered_through_the_last_second_its_assertion_is_accepted() {
        let exp = 1_800_000_000;
        let last_accepted = DateTime::from_timestamp(exp + ASSERTION_LEEWAY_SECONDS as i64, 0)
            .expect("in range")
            + chrono::Duration::milliseconds(999);

        let until = remembered_until(exp).expect("in range");

        assert!(until > last_accepted);
        assert_eq!(until.timestamp(), last_accepted.timestamp() + 1);
    }

    #[test]
    fn an_exp_out_of_range_is_not_remembered() {
        assert_eq!(remembered_until(i64::MAX), None);
        assert_eq!(remembered_until(i64::MAX / 2), None);
    }

    #[test]
    fn the_lifetime_of_a_client_assertion_is_capped_at_an_hour_plus_the_leeway() {
        let now = Utc::now();
        let longest =
            now.timestamp() + MAX_ASSERTION_LIFETIME_SECONDS + ASSERTION_LEEWAY_SECONDS as i64;

        assert_eq!(bounded_expiry(longest, now).ok(), remembered_until(longest));
        assert_eq!(
            bounded_expiry(longest + 1, now),
            Err(ClientAssertionError::TooLongLived)
        );
    }

    #[tokio::test]
    async fn an_assertion_signed_by_another_key_is_refused() {
        let registered = signer();
        let attacker = signer();
        let client = private_key_client(Some(key_set(&[&registered])), None);
        let verifier = verifier(no_fetch(), accepting_store());

        let mut header = Header::new(Algorithm::RS256);
        header.kid = Some(registered.kid.clone());
        let jwt = jsonwebtoken::encode(&header, &claims("app"), &attacker.encoding).expect("sign");
        let assertion = ClientAssertion::new(jwt, vec![AUDIENCE.to_string()]);

        assert!(matches!(
            check(&verifier, &client, &assertion).await,
            Err(ClientAssertionError::Rejected(_))
        ));
    }

    #[tokio::test]
    async fn claims_that_do_not_name_the_client_and_this_server_are_refused() {
        let signer = signer();
        let client = private_key_client(Some(key_set(&[&signer])), None);
        let now = Utc::now().timestamp();
        let cases: [(&str, Mutation); 7] = [
            ("iss differs", |c, _| c["iss"] = json!("other")),
            ("sub differs", |c, _| c["sub"] = json!("other")),
            ("aud elsewhere", |c, _| {
                c["aud"] = json!("https://evil.example")
            }),
            ("expired", |c, now| c["exp"] = json!(now - 120)),
            ("not yet valid", |c, now| c["nbf"] = json!(now + 600)),
            ("no aud", |c, _| {
                c.as_object_mut().expect("object").remove("aud");
            }),
            ("no exp", |c, _| {
                c.as_object_mut().expect("object").remove("exp");
            }),
        ];

        for (case, mutate) in cases {
            let verifier = verifier(no_fetch(), accepting_store());
            let mut claims = claims("app");
            mutate(&mut claims, now);
            let outcome = check(&verifier, &client, &sign(&signer, &claims)).await;
            assert!(
                matches!(outcome, Err(ClientAssertionError::Rejected(_))),
                "{case}: {outcome:?}"
            );
        }
    }

    #[tokio::test]
    async fn an_audience_list_naming_this_server_is_accepted() {
        let signer = signer();
        let client = private_key_client(Some(key_set(&[&signer])), None);
        let verifier = verifier(no_fetch(), accepting_store());
        let mut claims = claims("app");
        claims["aud"] = json!(["https://other.example", AUDIENCE]);

        assert!(
            check(&verifier, &client, &sign(&signer, &claims))
                .await
                .is_ok()
        );
    }

    #[tokio::test]
    async fn a_missing_jti_is_refused() {
        let signer = signer();
        let client = private_key_client(Some(key_set(&[&signer])), None);
        let verifier = verifier(no_fetch(), accepting_store());
        let mut claims = claims("app");
        claims.as_object_mut().expect("object").remove("jti");

        assert_eq!(
            check(&verifier, &client, &sign(&signer, &claims)).await,
            Err(ClientAssertionError::MissingJti)
        );
    }

    #[tokio::test]
    async fn an_assertion_living_longer_than_an_hour_is_refused() {
        let signer = signer();
        let client = private_key_client(Some(key_set(&[&signer])), None);
        let verifier = verifier(no_fetch(), accepting_store());
        let mut claims = claims("app");
        claims["exp"] = json!(Utc::now().timestamp() + 2 * 60 * 60);

        assert_eq!(
            check(&verifier, &client, &sign(&signer, &claims)).await,
            Err(ClientAssertionError::TooLongLived)
        );
    }

    #[tokio::test]
    async fn an_unsigned_or_symmetric_assertion_is_refused_for_private_key_jwt() {
        let signer = signer();
        let client = private_key_client(Some(key_set(&[&signer])), None);
        let verifier = verifier(no_fetch(), accepting_store());

        let hs = jsonwebtoken::encode(
            &Header::new(Algorithm::HS256),
            &claims("app"),
            &EncodingKey::from_secret(b"anything"),
        )
        .expect("sign");
        let none = {
            let mut parts = hs.split('.');
            let _ = parts.next();
            let payload = parts.next().expect("payload");
            format!("eyJhbGciOiJub25lIn0.{payload}.")
        };

        for jwt in [hs, none] {
            let outcome = check(
                &verifier,
                &client,
                &ClientAssertion::new(jwt, vec![AUDIENCE.to_string()]),
            )
            .await;
            assert!(
                matches!(
                    outcome,
                    Err(ClientAssertionError::UnsupportedAlgorithm
                        | ClientAssertionError::Malformed)
                ),
                "{outcome:?}"
            );
        }
    }

    #[tokio::test]
    async fn an_assertion_from_a_secret_client_is_refused() {
        let signer = signer();
        let mut client = private_key_client(Some(key_set(&[&signer])), None);
        client.token_endpoint_auth_method = TokenEndpointAuthMethod::ClientSecretBasic;
        let verifier = verifier(no_fetch(), accepting_store());

        assert_eq!(
            check(&verifier, &client, &sign(&signer, &claims("app"))).await,
            Err(ClientAssertionError::MethodMismatch)
        );
    }

    #[tokio::test]
    async fn client_secret_jwt_signed_with_the_previous_secret_works_through_its_grace_period() {
        let sign_with = |key: &[u8]| {
            let jwt = jsonwebtoken::encode(
                &Header::new(Algorithm::HS256),
                &claims("app"),
                &EncodingKey::from_secret(key),
            )
            .expect("sign");
            ClientAssertion::new(jwt, vec![AUDIENCE.to_string()])
        };
        let rotated = |expires_at| {
            let mut client = client(false);
            client.token_endpoint_auth_method = TokenEndpointAuthMethod::ClientSecretJwt;
            client.previous_secret = Some(PreviousClientSecret {
                secret: maskass::Masked::new("0ld-s3cr3t".to_string()),
                expires_at,
            });
            client
        };
        let verifier = verifier(no_fetch(), accepting_store());

        assert_eq!(
            check(
                &verifier,
                &rotated(Utc::now() + chrono::Duration::minutes(5)),
                &sign_with(b"0ld-s3cr3t")
            )
            .await,
            Ok(ClientProof::SecretJwt)
        );
        assert!(matches!(
            check(
                &verifier,
                &rotated(Utc::now() - chrono::Duration::seconds(1)),
                &sign_with(b"0ld-s3cr3t")
            )
            .await,
            Err(ClientAssertionError::Rejected(_))
        ));
    }

    #[tokio::test]
    async fn client_secret_jwt_is_signed_with_the_client_secret() {
        let mut client = client(false);
        client.token_endpoint_auth_method = TokenEndpointAuthMethod::ClientSecretJwt;
        let secret = client.secret_str().expect("secret").to_string();
        let verifier = verifier(no_fetch(), accepting_store());

        let sign_with = |key: &[u8]| {
            let jwt = jsonwebtoken::encode(
                &Header::new(Algorithm::HS256),
                &claims("app"),
                &EncodingKey::from_secret(key),
            )
            .expect("sign");
            ClientAssertion::new(jwt, vec![AUDIENCE.to_string()])
        };

        assert_eq!(
            check(&verifier, &client, &sign_with(secret.as_bytes())).await,
            Ok(ClientProof::SecretJwt)
        );
        assert!(matches!(
            check(&verifier, &client, &sign_with(b"not-the-secret")).await,
            Err(ClientAssertionError::Rejected(_))
        ));
    }

    #[tokio::test]
    async fn a_jwks_uri_is_refetched_once_for_an_unknown_kid() {
        let old = signer();
        let rotated = signer();
        let client = private_key_client(None, Some(JWKS_URI));

        let mut fetcher = MockClientJwksFetcher::new();
        let stale: JwkSet = serde_json::from_value(key_set(&[&old])).expect("set");
        let fresh: JwkSet = serde_json::from_value(key_set(&[&old, &rotated])).expect("set");
        fetcher
            .expect_fetch()
            .withf(|uri, refresh| uri == JWKS_URI && !refresh)
            .times(1)
            .returning(move |_, _| {
                let stale = stale.clone();
                Box::pin(async move { Ok(stale) })
            });
        fetcher
            .expect_fetch()
            .withf(|uri, refresh| uri == JWKS_URI && *refresh)
            .times(1)
            .returning(move |_, _| {
                let fresh = fresh.clone();
                Box::pin(async move { Ok(fresh) })
            });
        let verifier = verifier(fetcher, accepting_store());

        assert_eq!(
            check(&verifier, &client, &sign(&rotated, &claims("app"))).await,
            Ok(ClientProof::PrivateKeyJwt)
        );
    }

    #[tokio::test]
    async fn a_known_kid_is_served_from_the_first_fetch() {
        let signer = signer();
        let client = private_key_client(None, Some(JWKS_URI));
        let set: JwkSet = serde_json::from_value(key_set(&[&signer])).expect("set");
        let mut fetcher = MockClientJwksFetcher::new();
        fetcher
            .expect_fetch()
            .withf(|_, refresh| !refresh)
            .times(1)
            .returning(move |_, _| {
                let set = set.clone();
                Box::pin(async move { Ok(set) })
            });
        let verifier = verifier(fetcher, accepting_store());

        assert!(
            check(&verifier, &client, &sign(&signer, &claims("app")))
                .await
                .is_ok()
        );
    }

    #[tokio::test]
    async fn without_a_kid_the_only_key_of_the_family_is_used() {
        let signer = signer();
        let client = private_key_client(Some(key_set(&[&signer])), None);
        let verifier = verifier(no_fetch(), accepting_store());
        let jwt = jsonwebtoken::encode(
            &Header::new(Algorithm::RS256),
            &claims("app"),
            &signer.encoding,
        )
        .expect("sign");

        assert!(
            check(
                &verifier,
                &client,
                &ClientAssertion::new(jwt, vec![AUDIENCE.to_string()])
            )
            .await
            .is_ok()
        );
    }

    #[tokio::test]
    async fn verification_failures_are_invalid_client() {
        let signer = signer();
        let client = private_key_client(Some(key_set(&[&signer])), None);
        let verifier = verifier(no_fetch(), accepting_store());
        let mut claims = claims("app");
        claims["iss"] = json!("other");

        assert!(matches!(
            verifier.verify(&client, &sign(&signer, &claims)).await,
            Err(CoreError::ClientAuthenticationFailed)
        ));
    }
}
