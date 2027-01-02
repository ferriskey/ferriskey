use chrono::{DateTime, Utc};

use crate::domain::authentication::client_assertion::ports::{
    ClientAssertionVerifier, ClientCertificateVerifier,
};
use crate::domain::authentication::entities::GrantType;
use crate::domain::authentication::services::client_secret_matches;
use crate::domain::certificate::{ClientCertificate, Confirmation};
use crate::domain::client::entities::Client;
use crate::domain::client::entities::auth_method::TokenEndpointAuthMethod;
use crate::domain::client::ports::ClientRepository;
use crate::domain::common::entities::app_errors::CoreError;
use crate::domain::jwt::ports::RefreshBinding;
use crate::domain::seawatch::{
    ActorType, EventStatus, SecurityEvent, SecurityEventRepository, SecurityEventType,
};

pub use ferriskey_domain::authentication::client_credential::{
    ClientAssertion, ClientCredential, ClientPresentation, ClientProof, JWT_BEARER_ASSERTION_TYPE,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClientGrant {
    AuthorizationCode,
    RefreshToken,
    Password,
    ClientCredentials,
    DeviceCode,
    Revocation,
    Introspection,
    PushedAuthorization,
}

impl ClientGrant {
    pub fn for_token_grant(grant_type: &GrantType) -> Result<Self, CoreError> {
        match grant_type {
            GrantType::Code => Ok(Self::AuthorizationCode),
            GrantType::Password => Ok(Self::Password),
            GrantType::Credentials => Ok(Self::ClientCredentials),
            GrantType::RefreshToken => Ok(Self::RefreshToken),
            GrantType::DeviceCode => Ok(Self::DeviceCode),
            GrantType::TokenExchange => Err(CoreError::InvalidRequest),
        }
    }
}

/// Checks what the client presented and returns how it proved itself.
///
/// A public client proves nothing, whatever it sent. A confidential client
/// must present the credential of its registered method: a secret for
/// `client_secret_basic` and `client_secret_post`, an assertion for the two
/// JWT methods.
pub async fn prove_client<V: ClientAssertionVerifier + ClientCertificateVerifier>(
    verifier: &V,
    client: &Client,
    presented: ClientPresentation<'_>,
) -> Result<ClientProof, CoreError> {
    if client.public_client {
        return Ok(ClientProof::None);
    }

    if client.token_endpoint_auth_method.requires_certificate() {
        return match (presented.credential, presented.certificate) {
            (ClientCredential::None, Some(certificate)) => {
                verifier.verify_certificate(client, certificate).await
            }
            _ => Err(CoreError::ClientAuthenticationFailed),
        };
    }

    match presented.credential {
        ClientCredential::None => Err(CoreError::ClientAuthenticationFailed),
        ClientCredential::Secret(presented) => prove_secret(client, presented.expose(), Utc::now()),
        ClientCredential::Assertion(assertion) => verifier.verify(client, assertion).await,
    }
}

fn prove_secret(
    client: &Client,
    presented: &str,
    now: DateTime<Utc>,
) -> Result<ClientProof, CoreError> {
    let accepts_secret = matches!(
        client.token_endpoint_auth_method,
        TokenEndpointAuthMethod::ClientSecretBasic | TokenEndpointAuthMethod::ClientSecretPost
    );
    if accepts_secret && secret_is_accepted(client, Some(presented), now) {
        Ok(ClientProof::Secret)
    } else {
        Err(CoreError::ClientAuthenticationFailed)
    }
}

/// Whether `presented` is the client's secret, or the one it had before its
/// last rotation while that one's grace period lasts. Both comparisons always
/// run, so the time taken does not tell which of them a guess came close to.
///
/// Once the current secret has expired (`secret_expires_at <= now`), neither
/// secret is accepted: an older secret never outlives an expired current one.
fn secret_is_accepted(client: &Client, presented: Option<&str>, now: DateTime<Utc>) -> bool {
    let current_valid = client.is_current_secret_valid_at(now);
    let current = matches!(
        (client.secret_str(), presented),
        (Some(stored), Some(presented)) if client_secret_matches(Some(stored), Some(presented))
    ) & current_valid;
    let previous = match (&client.previous_secret, presented) {
        (Some(previous), Some(presented)) => {
            client_secret_matches(Some(previous.secret.expose()), Some(presented))
                & previous.is_valid_at(now)
                & current_valid
        }
        _ => false,
    };

    current | previous
}

/// Records a `client_secret_expired` security event once when authentication
/// fails against a confidential client whose current secret has already
/// expired. Idempotent across concurrent or repeated requests and background
/// sweeps via `mark_current_secret_expired`.
pub async fn record_expired_current_secret_if_due<C, SER>(
    client_repository: &C,
    security_event_repository: &SER,
    client: &Client,
    now: DateTime<Utc>,
) where
    C: ClientRepository,
    SER: SecurityEventRepository,
{
    if client.public_client
        || !client.token_endpoint_auth_method.needs_secret()
        || !client.is_secret_expired_at(now)
    {
        return;
    }

    match client_repository
        .mark_current_secret_expired(client.realm_id, client.id, now)
        .await
    {
        Ok(Some(expired)) => {
            let mut event = SecurityEvent::without_actor(
                expired.realm_id,
                SecurityEventType::ClientSecretExpired,
                EventStatus::Success,
            )
            .with_target("client".to_string(), expired.client_id, None)
            .with_details(serde_json::json!({
                "expired_at": expired.expired_at,
                "secret": expired.kind.as_str(),
            }));
            event.actor_type = Some(ActorType::System);

            if let Err(error) = security_event_repository.store_event(event).await {
                tracing::error!(
                    client = %expired.client_id,
                    ?error,
                    "failed to record the expiry of a client secret"
                );
                if let Err(unmark_error) = client_repository
                    .unmark_current_secret_expired(expired.realm_id, expired.client_id, now)
                    .await
                {
                    tracing::error!(
                        client = %expired.client_id,
                        ?unmark_error,
                        "failed to roll back client secret expiry marker after event store failure"
                    );
                }
            }
        }
        Ok(None) => {}
        Err(error) => {
            tracing::error!(
                client = %client.id,
                ?error,
                "failed to mark an expired client secret as reported"
            );
        }
    }
}

/// Whether a client that proved itself with `proof` may use `grant`.
pub fn authorize_client(
    client: &Client,
    proof: ClientProof,
    grant: ClientGrant,
) -> Result<(), CoreError> {
    if !client.enabled {
        return Err(CoreError::ClientAuthenticationFailed);
    }

    if client.public_client {
        match grant {
            ClientGrant::Introspection => return Err(CoreError::ClientAuthenticationFailed),
            ClientGrant::ClientCredentials => {
                return Err(CoreError::UnauthorizedClient(
                    "A public client cannot use the client_credentials grant.".to_string(),
                ));
            }
            _ => {}
        }
    } else if !proof_fits(client.token_endpoint_auth_method, proof) {
        return Err(CoreError::ClientAuthenticationFailed);
    }

    let refusal = match grant {
        ClientGrant::Password if !client.direct_access_grants_enabled => {
            Some("Direct access grants are disabled for this client.")
        }
        ClientGrant::ClientCredentials if !client.service_account_enabled => {
            Some("Service accounts are disabled for this client.")
        }
        ClientGrant::DeviceCode if !client.oauth_device_code_grant_enabled => {
            Some("The device authorization grant is disabled for this client.")
        }
        _ => None,
    };

    match refusal {
        Some(reason) => Err(CoreError::UnauthorizedClient(reason.to_string())),
        None => Ok(()),
    }
}

pub async fn authenticate_client<V: ClientAssertionVerifier + ClientCertificateVerifier>(
    verifier: &V,
    client: &Client,
    presented: ClientPresentation<'_>,
    grant: ClientGrant,
) -> Result<ClientProof, CoreError> {
    if !client.enabled {
        return Err(CoreError::ClientAuthenticationFailed);
    }

    let proof = prove_client(verifier, client, presented).await?;
    authorize_client(client, proof, grant)?;
    Ok(proof)
}

pub fn token_binding(
    client: &Client,
    certificate: Option<&ClientCertificate>,
) -> Result<Option<Confirmation>, CoreError> {
    if !client.tls_client_certificate_bound_access_tokens {
        return Ok(None);
    }

    certificate
        .map(|certificate| Some(Confirmation::of_certificate(certificate)))
        .ok_or(CoreError::InvalidRequest)
}

pub fn bound_thumbprint(confirmation: Option<&Confirmation>) -> Option<String> {
    confirmation
        .and_then(|confirmation| confirmation.certificate_thumbprint.as_ref())
        .map(|thumbprint| thumbprint.as_str().to_string())
}

pub fn refresh_binding(client: &Client, presented: Option<&Confirmation>) -> RefreshBinding {
    match (
        client.public_client,
        client.tls_client_certificate_bound_access_tokens,
    ) {
        (false, _) => RefreshBinding::Unchecked,
        (true, false) => RefreshBinding::Presented(bound_thumbprint(presented)),
        (true, true) => RefreshBinding::Required(bound_thumbprint(presented)),
    }
}

pub fn ensure_refresh_binding(
    bound: Option<&str>,
    binding: &RefreshBinding,
) -> Result<(), CoreError> {
    if binding.names_another_certificate(bound) {
        return Err(CoreError::InvalidGrant(
            "This refresh token is bound to another certificate.".to_string(),
        ));
    }
    Ok(())
}

pub fn ensure_refresh_token_bound(
    bound: Option<&str>,
    binding: &RefreshBinding,
) -> Result<(), CoreError> {
    if binding.misses_a_certificate(bound) {
        return Err(CoreError::InvalidGrant(
            "This refresh token was issued before its client bound its tokens to a certificate."
                .to_string(),
        ));
    }
    Ok(())
}

fn proof_fits(method: TokenEndpointAuthMethod, proof: ClientProof) -> bool {
    matches!(
        (method, proof),
        (
            TokenEndpointAuthMethod::ClientSecretBasic | TokenEndpointAuthMethod::ClientSecretPost,
            ClientProof::Secret
        ) | (
            TokenEndpointAuthMethod::ClientSecretJwt,
            ClientProof::SecretJwt
        ) | (
            TokenEndpointAuthMethod::PrivateKeyJwt,
            ClientProof::PrivateKeyJwt
        ) | (
            TokenEndpointAuthMethod::SelfSignedTlsClientAuth,
            ClientProof::SelfSignedCertificate
        ) | (
            TokenEndpointAuthMethod::TlsClientAuth,
            ClientProof::CaIssuedCertificate
        )
    )
}

#[cfg(test)]
pub(crate) mod tests {
    use chrono::{DateTime, Duration, Utc};
    use uuid::Uuid;

    use super::{
        ClientAssertion, ClientCredential, ClientGrant, ClientPresentation, ClientProof,
        Confirmation, authenticate_client, authorize_client, ensure_refresh_binding,
        ensure_refresh_token_bound, prove_secret, refresh_binding, token_binding,
    };
    use crate::domain::authentication::client_assertion::ports::{
        ClientAssertionVerifier, ClientCertificateVerifier,
    };
    use crate::domain::authentication::entities::AuthProtocol;
    use crate::domain::certificate::{
        CertificateIdentity, CertificatePublicKey, CertificateThumbprint, ClientCertificate,
        DistinguishedName, SubjectAlternativeNames,
    };
    use crate::domain::client::entities::auth_method::TokenEndpointAuthMethod;
    use crate::domain::client::entities::{
        Client, ClientRegistrationSource, ClientType, MaintenanceSessionStrategy,
        PreviousClientSecret,
    };
    use crate::domain::common::entities::app_errors::CoreError;
    use crate::domain::realm::entities::RealmId;

    const SECRET: &str = "s3cr3t";

    const ALL_GRANTS: [ClientGrant; 8] = [
        ClientGrant::AuthorizationCode,
        ClientGrant::RefreshToken,
        ClientGrant::Password,
        ClientGrant::ClientCredentials,
        ClientGrant::DeviceCode,
        ClientGrant::Revocation,
        ClientGrant::Introspection,
        ClientGrant::PushedAuthorization,
    ];

    pub(crate) fn client(public: bool) -> Client {
        Client {
            id: Uuid::new_v4(),
            enabled: true,
            client_id: "app".to_string(),
            secret: (!public).then(|| maskass::Masked::new(SECRET.to_string())),
            secret_expires_at: None,
            secret_lifetime_secs: None,
            previous_secret: None,
            realm_id: RealmId::from(Uuid::new_v4()),
            protocol: AuthProtocol::OpenIdConnect,
            public_client: public,
            service_account_enabled: true,
            direct_access_grants_enabled: true,
            oauth_device_code_grant_enabled: true,
            token_exchange_enabled: false,
            require_pkce: false,
            require_pushed_authorization_requests: false,
            client_type: if public {
                ClientType::Public
            } else {
                ClientType::Confidential
            },
            name: "app".to_string(),
            redirect_uris: None,
            access_token_lifetime: None,
            refresh_token_lifetime: None,
            id_token_lifetime: None,
            temporary_token_lifetime: None,
            maintenance_enabled: false,
            maintenance_reason: None,
            maintenance_session_strategy: MaintenanceSessionStrategy::default(),
            created_at: Utc::now(),
            updated_at: Utc::now(),
            backchannel_logout_uri: None,
            backchannel_logout_session_required: true,
            consent_required: false,
            registration_source: ClientRegistrationSource::Admin,
            token_endpoint_auth_method: TokenEndpointAuthMethod::default_for(public),
            jwks: None,
            jwks_uri: None,
            certificate_subject: None,
            tls_client_certificate_bound_access_tokens: false,
        }
    }

    struct FixedVerifier {
        assertion: Result<ClientProof, CoreError>,
        certificate: Result<ClientProof, CoreError>,
    }

    impl FixedVerifier {
        const fn of_assertions(assertion: Result<ClientProof, CoreError>) -> Self {
            Self {
                assertion,
                certificate: Err(CoreError::ClientAuthenticationFailed),
            }
        }

        const fn of_certificates(certificate: Result<ClientProof, CoreError>) -> Self {
            Self {
                assertion: Err(CoreError::ClientAuthenticationFailed),
                certificate,
            }
        }
    }

    impl ClientAssertionVerifier for FixedVerifier {
        async fn verify(
            &self,
            _client: &Client,
            _assertion: &ClientAssertion,
        ) -> Result<ClientProof, CoreError> {
            self.assertion.clone()
        }
    }

    impl ClientCertificateVerifier for FixedVerifier {
        async fn verify_certificate(
            &self,
            _client: &Client,
            _certificate: &ClientCertificate,
        ) -> Result<ClientProof, CoreError> {
            self.certificate.clone()
        }
    }

    const NO_ASSERTIONS: FixedVerifier =
        FixedVerifier::of_assertions(Err(CoreError::ClientAuthenticationFailed));
    const HELD_CERTIFICATE: FixedVerifier =
        FixedVerifier::of_certificates(Ok(ClientProof::SelfSignedCertificate));

    fn only(credential: &ClientCredential) -> ClientPresentation<'_> {
        ClientPresentation {
            credential,
            certificate: None,
        }
    }

    fn a_certificate() -> ClientCertificate {
        ClientCertificate::new(
            vec![0x30],
            CertificateThumbprint::try_from(
                "47DEQpj8HBSa-_TImW-5JCeuQeRkm5NMpJWZG3hSuFU".to_string(),
            )
            .expect("thumbprint"),
            CertificateIdentity {
                subject: DistinguishedName::default(),
                alternative_names: SubjectAlternativeNames::default(),
                public_key: CertificatePublicKey::Unsupported,
            },
        )
    }

    fn credential(secret: Option<&str>) -> ClientCredential {
        ClientCredential::from_secret(secret.map(str::to_string))
    }

    fn assertion() -> ClientCredential {
        ClientCredential::Assertion(ClientAssertion::new("a.b.c".to_string(), vec![]))
    }

    async fn authenticate(
        client: &Client,
        secret: Option<&str>,
        grant: ClientGrant,
    ) -> Result<(), CoreError> {
        authenticate_client(&NO_ASSERTIONS, client, only(&credential(secret)), grant)
            .await
            .map(|_| ())
    }

    fn is_invalid_client(result: Result<(), CoreError>) -> bool {
        matches!(result, Err(CoreError::ClientAuthenticationFailed))
    }

    fn is_unauthorized_client(result: Result<(), CoreError>) -> bool {
        matches!(result, Err(CoreError::UnauthorizedClient(_)))
    }

    fn with_method(method: TokenEndpointAuthMethod) -> Client {
        let mut client = client(false);
        client.token_endpoint_auth_method = method;
        client
    }

    #[tokio::test]
    async fn a_disabled_client_is_refused_on_every_grant() {
        for public in [false, true] {
            let mut disabled = client(public);
            disabled.enabled = false;
            for grant in ALL_GRANTS {
                assert!(
                    is_invalid_client(authenticate(&disabled, Some(SECRET), grant).await),
                    "public={public} {grant:?}"
                );
            }
        }
    }

    #[tokio::test]
    async fn a_confidential_client_with_its_secret_is_accepted_on_every_grant() {
        for method in [
            TokenEndpointAuthMethod::ClientSecretBasic,
            TokenEndpointAuthMethod::ClientSecretPost,
        ] {
            let confidential = with_method(method);
            for grant in ALL_GRANTS {
                assert!(
                    authenticate(&confidential, Some(SECRET), grant)
                        .await
                        .is_ok(),
                    "{method} {grant:?}"
                );
            }
        }
    }

    #[tokio::test]
    async fn a_confidential_client_without_its_secret_is_refused_on_every_grant() {
        let confidential = client(false);
        for presented in [None, Some(""), Some("wrong")] {
            for grant in ALL_GRANTS {
                assert!(
                    is_invalid_client(authenticate(&confidential, presented, grant).await),
                    "{presented:?} {grant:?}"
                );
            }
        }
    }

    #[tokio::test]
    async fn a_confidential_client_without_a_registered_secret_is_refused() {
        let mut misconfigured = client(false);
        misconfigured.secret = None;
        for presented in [None, Some(SECRET)] {
            assert!(is_invalid_client(
                authenticate(&misconfigured, presented, ClientGrant::RefreshToken).await
            ));
        }
    }

    #[tokio::test]
    async fn a_jwt_client_cannot_fall_back_to_its_secret() {
        for method in [
            TokenEndpointAuthMethod::ClientSecretJwt,
            TokenEndpointAuthMethod::PrivateKeyJwt,
        ] {
            assert!(
                is_invalid_client(
                    authenticate(
                        &with_method(method),
                        Some(SECRET),
                        ClientGrant::RefreshToken
                    )
                    .await
                ),
                "{method}"
            );
        }
    }

    #[tokio::test]
    async fn an_assertion_is_left_to_the_verifier() {
        let accepting = FixedVerifier::of_assertions(Ok(ClientProof::PrivateKeyJwt));
        let client = with_method(TokenEndpointAuthMethod::PrivateKeyJwt);

        assert!(matches!(
            authenticate_client(
                &accepting,
                &client,
                only(&assertion()),
                ClientGrant::ClientCredentials
            )
            .await,
            Ok(ClientProof::PrivateKeyJwt)
        ));
        assert!(matches!(
            authenticate_client(
                &NO_ASSERTIONS,
                &client,
                only(&assertion()),
                ClientGrant::ClientCredentials
            )
            .await,
            Err(CoreError::ClientAuthenticationFailed)
        ));
    }

    fn self_signed_client() -> Client {
        with_method(TokenEndpointAuthMethod::SelfSignedTlsClientAuth)
    }

    #[tokio::test]
    async fn spec_2128_6_a_held_certificate_is_accepted_on_every_grant() {
        let client = self_signed_client();
        let certificate = a_certificate();

        for grant in ALL_GRANTS {
            let presented = ClientPresentation {
                credential: &ClientCredential::None,
                certificate: Some(&certificate),
            };

            assert!(
                matches!(
                    authenticate_client(&HELD_CERTIFICATE, &client, presented, grant).await,
                    Ok(ClientProof::SelfSignedCertificate)
                ),
                "{grant:?}"
            );
        }
    }

    #[tokio::test]
    async fn spec_2128_2_a_certificate_client_without_a_held_certificate_is_refused() {
        let client = self_signed_client();
        let certificate = a_certificate();
        let unknown = ClientPresentation {
            credential: &ClientCredential::None,
            certificate: Some(&certificate),
        };

        assert!(matches!(
            authenticate_client(
                &HELD_CERTIFICATE,
                &client,
                only(&ClientCredential::None),
                ClientGrant::ClientCredentials
            )
            .await,
            Err(CoreError::ClientAuthenticationFailed)
        ));
        assert!(matches!(
            authenticate_client(
                &NO_ASSERTIONS,
                &client,
                unknown,
                ClientGrant::ClientCredentials
            )
            .await,
            Err(CoreError::ClientAuthenticationFailed)
        ));
    }

    #[tokio::test]
    async fn spec_2128_3_a_certificate_client_presenting_a_secret_or_an_assertion_is_refused() {
        let client = self_signed_client();
        let certificate = a_certificate();
        let accepting_everything = FixedVerifier {
            assertion: Ok(ClientProof::PrivateKeyJwt),
            certificate: Ok(ClientProof::SelfSignedCertificate),
        };

        for credential in [credential(Some(SECRET)), assertion()] {
            for certificate in [None, Some(&certificate)] {
                let presented = ClientPresentation {
                    credential: &credential,
                    certificate,
                };

                assert!(matches!(
                    authenticate_client(
                        &accepting_everything,
                        &client,
                        presented,
                        ClientGrant::ClientCredentials
                    )
                    .await,
                    Err(CoreError::ClientAuthenticationFailed)
                ));
            }
        }
    }

    #[tokio::test]
    async fn a_certificate_proves_nothing_for_a_client_of_another_method() {
        let certificate = a_certificate();

        for method in [
            TokenEndpointAuthMethod::ClientSecretBasic,
            TokenEndpointAuthMethod::ClientSecretPost,
            TokenEndpointAuthMethod::ClientSecretJwt,
            TokenEndpointAuthMethod::PrivateKeyJwt,
        ] {
            let presented = ClientPresentation {
                credential: &ClientCredential::None,
                certificate: Some(&certificate),
            };

            assert!(
                matches!(
                    authenticate_client(
                        &HELD_CERTIFICATE,
                        &with_method(method),
                        presented,
                        ClientGrant::ClientCredentials
                    )
                    .await,
                    Err(CoreError::ClientAuthenticationFailed)
                ),
                "{method}"
            );
        }
    }

    #[tokio::test]
    async fn a_secret_client_keeps_its_secret_when_it_also_presents_a_certificate() {
        let certificate = a_certificate();
        let secret = credential(Some(SECRET));
        let presented = ClientPresentation {
            credential: &secret,
            certificate: Some(&certificate),
        };

        assert!(matches!(
            authenticate_client(
                &HELD_CERTIFICATE,
                &client(false),
                presented,
                ClientGrant::ClientCredentials
            )
            .await,
            Ok(ClientProof::Secret)
        ));
    }

    #[test]
    fn spec_2132_1_a_bound_token_client_binds_its_tokens_to_the_certificate_it_presents() {
        let certificate = a_certificate();
        let mut bound = client(false);
        bound.tls_client_certificate_bound_access_tokens = true;

        assert_eq!(
            token_binding(&bound, Some(&certificate)).ok(),
            Some(Some(Confirmation::of_certificate(&certificate)))
        );
        for public in [false, true] {
            assert_eq!(
                token_binding(&client(public), Some(&certificate)).ok(),
                Some(None)
            );
            assert_eq!(token_binding(&client(public), None).ok(), Some(None));
        }
    }

    #[test]
    fn spec_2132_2_a_bound_token_client_without_a_certificate_is_refused() {
        for public in [false, true] {
            let mut bound = client(public);
            bound.tls_client_certificate_bound_access_tokens = true;

            assert!(matches!(
                token_binding(&bound, None),
                Err(CoreError::InvalidRequest)
            ));
        }
    }

    #[test]
    fn spec_2132_5_a_bound_refresh_token_needs_the_certificate_it_names() {
        let certificate = a_certificate();
        let presented = Confirmation::of_certificate(&certificate);
        let bound = certificate.thumbprint().as_str();

        let public = client(true);
        let with_it = refresh_binding(&public, Some(&presented));
        let without = refresh_binding(&public, None);

        assert!(ensure_refresh_binding(Some(bound), &with_it).is_ok());
        assert!(ensure_refresh_binding(None, &with_it).is_ok());
        assert!(ensure_refresh_binding(None, &without).is_ok());
        assert!(matches!(
            ensure_refresh_binding(Some(bound), &without),
            Err(CoreError::InvalidGrant(_))
        ));
        assert!(matches!(
            ensure_refresh_binding(
                Some("LCa0a2j_xo_5m0U8HTBBNBNCLXBkg7-g-YpeiGJm564"),
                &with_it
            ),
            Err(CoreError::InvalidGrant(_))
        ));
        assert!(
            ensure_refresh_binding(Some(bound), &refresh_binding(&client(false), None)).is_ok()
        );
    }

    #[test]
    fn issue_2196_a_public_client_that_binds_its_tokens_needs_a_bound_refresh_token() {
        let certificate = a_certificate();
        let presented = Confirmation::of_certificate(&certificate);
        let bound = certificate.thumbprint().as_str();
        let binding = |public: bool, binds: bool| {
            let mut client = client(public);
            client.tls_client_certificate_bound_access_tokens = binds;
            refresh_binding(&client, Some(&presented))
        };

        assert!(matches!(
            ensure_refresh_token_bound(None, &binding(true, true)),
            Err(CoreError::InvalidGrant(_))
        ));
        assert!(ensure_refresh_token_bound(Some(bound), &binding(true, true)).is_ok());
        assert!(ensure_refresh_token_bound(None, &binding(true, false)).is_ok());
        assert!(ensure_refresh_token_bound(None, &binding(false, true)).is_ok());
    }

    #[test]
    fn a_proof_must_match_the_registered_method() {
        let cases = [
            (
                TokenEndpointAuthMethod::ClientSecretBasic,
                ClientProof::Secret,
                true,
            ),
            (
                TokenEndpointAuthMethod::ClientSecretPost,
                ClientProof::Secret,
                true,
            ),
            (
                TokenEndpointAuthMethod::ClientSecretJwt,
                ClientProof::SecretJwt,
                true,
            ),
            (
                TokenEndpointAuthMethod::PrivateKeyJwt,
                ClientProof::PrivateKeyJwt,
                true,
            ),
            (
                TokenEndpointAuthMethod::ClientSecretBasic,
                ClientProof::PrivateKeyJwt,
                false,
            ),
            (
                TokenEndpointAuthMethod::PrivateKeyJwt,
                ClientProof::SecretJwt,
                false,
            ),
            (
                TokenEndpointAuthMethod::PrivateKeyJwt,
                ClientProof::Secret,
                false,
            ),
            (
                TokenEndpointAuthMethod::ClientSecretJwt,
                ClientProof::None,
                false,
            ),
            (
                TokenEndpointAuthMethod::SelfSignedTlsClientAuth,
                ClientProof::SelfSignedCertificate,
                true,
            ),
            (
                TokenEndpointAuthMethod::SelfSignedTlsClientAuth,
                ClientProof::Secret,
                false,
            ),
            (
                TokenEndpointAuthMethod::PrivateKeyJwt,
                ClientProof::SelfSignedCertificate,
                false,
            ),
            (
                TokenEndpointAuthMethod::TlsClientAuth,
                ClientProof::CaIssuedCertificate,
                true,
            ),
            (
                TokenEndpointAuthMethod::TlsClientAuth,
                ClientProof::SelfSignedCertificate,
                false,
            ),
            (
                TokenEndpointAuthMethod::SelfSignedTlsClientAuth,
                ClientProof::CaIssuedCertificate,
                false,
            ),
        ];
        for (method, proof, accepted) in cases {
            assert_eq!(
                authorize_client(&with_method(method), proof, ClientGrant::RefreshToken).is_ok(),
                accepted,
                "{method} {proof:?}"
            );
        }
    }

    const PREVIOUS: &str = "0ld-s3cr3t";

    fn rotated_client(expires_at: DateTime<Utc>) -> Client {
        let mut rotated = client(false);
        rotated.previous_secret = Some(PreviousClientSecret {
            secret: maskass::Masked::new(PREVIOUS.to_string()),
            expires_at,
        });
        rotated
    }

    fn authenticate_at(
        client: &Client,
        presented: Option<&str>,
        grant: ClientGrant,
        now: DateTime<Utc>,
    ) -> Result<(), CoreError> {
        let presented = presented.ok_or(CoreError::ClientAuthenticationFailed)?;
        let proof = prove_secret(client, presented, now)?;
        authorize_client(client, proof, grant)
    }

    #[test]
    fn the_previous_secret_is_accepted_until_its_grace_period_ends() {
        let now = Utc::now();
        let rotated = rotated_client(now + Duration::minutes(5));
        for grant in ALL_GRANTS {
            assert!(
                authenticate_at(&rotated, Some(PREVIOUS), grant, now).is_ok(),
                "{grant:?}"
            );
            assert!(
                authenticate_at(&rotated, Some(SECRET), grant, now).is_ok(),
                "{grant:?}"
            );
        }
    }

    #[test]
    fn the_previous_secret_is_refused_once_its_grace_period_ended() {
        let expiry = Utc::now();
        let rotated = rotated_client(expiry);
        for at in [
            expiry,
            expiry + Duration::seconds(1),
            expiry + Duration::days(1),
        ] {
            assert!(
                is_invalid_client(authenticate_at(
                    &rotated,
                    Some(PREVIOUS),
                    ClientGrant::ClientCredentials,
                    at
                )),
                "{at}"
            );
            assert!(
                authenticate_at(&rotated, Some(SECRET), ClientGrant::ClientCredentials, at).is_ok(),
                "the current secret never expires: {at}"
            );
        }
    }

    #[test]
    fn a_secret_that_is_neither_current_nor_previous_is_refused_during_the_grace_period() {
        let now = Utc::now();
        let rotated = rotated_client(now + Duration::minutes(5));
        for presented in [None, Some(""), Some("wrong"), Some("0ld-s3cr3T")] {
            assert!(
                is_invalid_client(authenticate_at(
                    &rotated,
                    presented,
                    ClientGrant::ClientCredentials,
                    now
                )),
                "{presented:?}"
            );
        }
    }

    #[test]
    fn a_jwt_client_cannot_fall_back_to_its_previous_secret() {
        let now = Utc::now();
        let mut rotated = rotated_client(now + Duration::minutes(5));
        rotated.token_endpoint_auth_method = TokenEndpointAuthMethod::PrivateKeyJwt;
        assert!(is_invalid_client(authenticate_at(
            &rotated,
            Some(PREVIOUS),
            ClientGrant::ClientCredentials,
            now
        )));
    }

    #[tokio::test]
    async fn a_client_that_was_never_rotated_refuses_what_would_have_been_its_previous_secret() {
        assert!(is_invalid_client(
            authenticate(
                &client(false),
                Some(PREVIOUS),
                ClientGrant::ClientCredentials
            )
            .await
        ));
    }

    #[tokio::test]
    async fn a_public_client_needs_no_secret_for_user_grants() {
        let public = client(true);
        for grant in [
            ClientGrant::AuthorizationCode,
            ClientGrant::RefreshToken,
            ClientGrant::Password,
            ClientGrant::DeviceCode,
            ClientGrant::Revocation,
            ClientGrant::PushedAuthorization,
        ] {
            assert!(
                authenticate(&public, None, grant).await.is_ok(),
                "{grant:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_public_client_cannot_use_client_credentials() {
        assert!(is_unauthorized_client(
            authenticate(&client(true), None, ClientGrant::ClientCredentials).await
        ));
    }

    #[tokio::test]
    async fn a_public_client_cannot_introspect() {
        assert!(is_invalid_client(
            authenticate(&client(true), None, ClientGrant::Introspection).await
        ));
    }

    #[tokio::test]
    async fn password_needs_direct_access_grants_for_every_client() {
        for public in [false, true] {
            let mut restricted = client(public);
            restricted.direct_access_grants_enabled = false;
            assert!(
                is_unauthorized_client(
                    authenticate(&restricted, Some(SECRET), ClientGrant::Password).await
                ),
                "public={public}"
            );
        }
    }

    #[tokio::test]
    async fn client_credentials_needs_a_service_account() {
        let mut restricted = client(false);
        restricted.service_account_enabled = false;
        assert!(is_unauthorized_client(
            authenticate(&restricted, Some(SECRET), ClientGrant::ClientCredentials).await
        ));
    }

    #[tokio::test]
    async fn the_device_grant_needs_to_be_enabled() {
        for public in [false, true] {
            let mut restricted = client(public);
            restricted.oauth_device_code_grant_enabled = false;
            assert!(
                is_unauthorized_client(
                    authenticate(&restricted, Some(SECRET), ClientGrant::DeviceCode).await
                ),
                "public={public}"
            );
        }
    }

    #[tokio::test]
    async fn a_wrong_secret_is_refused_before_the_grant_is_checked() {
        let mut restricted = client(false);
        restricted.direct_access_grants_enabled = false;
        assert!(is_invalid_client(
            authenticate(&restricted, Some("wrong"), ClientGrant::Password).await
        ));
    }

    #[test]
    fn current_secret_is_accepted_before_expiry_and_refused_at_or_after_expiry() {
        let now = Utc::now();
        let mut confidential = client(false);
        confidential.secret_expires_at = Some(now + Duration::seconds(1));
        assert!(prove_secret(&confidential, SECRET, now).is_ok());

        confidential.secret_expires_at = Some(now);
        assert!(is_invalid_client(
            prove_secret(&confidential, SECRET, now).map(|_| ())
        ));

        confidential.secret_expires_at = Some(now - Duration::seconds(1));
        assert!(is_invalid_client(
            prove_secret(&confidential, SECRET, now).map(|_| ())
        ));
    }

    #[test]
    fn previous_secret_cannot_bypass_an_expired_current_secret() {
        let now = Utc::now();
        let mut confidential = client(false);
        confidential.previous_secret = Some(PreviousClientSecret {
            secret: maskass::Masked::new(PREVIOUS.to_string()),
            expires_at: now + Duration::minutes(10),
        });
        confidential.secret_expires_at = Some(now + Duration::hours(1));
        assert!(prove_secret(&confidential, PREVIOUS, now).is_ok());

        confidential.secret_expires_at = Some(now - Duration::seconds(1));
        assert!(is_invalid_client(
            prove_secret(&confidential, PREVIOUS, now).map(|_| ())
        ));
    }

    #[tokio::test]
    async fn expired_current_secret_records_event_once_and_skips_valid_clients() {
        use crate::domain::client::entities::{ExpiredClientSecret, ExpiredSecretKind};
        use crate::domain::client::ports::MockClientRepository;
        use crate::domain::seawatch::ports::MockSecurityEventRepository;
        use crate::domain::seawatch::{ActorType, SecurityEvent, SecurityEventType};

        let now = Utc::now();

        // Valid secret: never hits repository or event store.
        let mut valid = client(false);
        valid.secret_expires_at = Some(now + Duration::hours(1));
        let mut clients = MockClientRepository::new();
        clients.expect_mark_current_secret_expired().never();
        let mut events = MockSecurityEventRepository::new();
        events.expect_store_event().never();
        super::record_expired_current_secret_if_due(&clients, &events, &valid, now).await;

        // Expired secret: marks atomically and emits ClientSecretExpired once.
        let mut expired_client = client(false);
        let expired_at = now - Duration::minutes(5);
        expired_client.secret_expires_at = Some(expired_at);
        let cid = expired_client.id;
        let rid = expired_client.realm_id;

        let mut clients = MockClientRepository::new();
        clients
            .expect_mark_current_secret_expired()
            .withf(move |r, c, _| *r == rid && *c == cid)
            .times(1)
            .returning(move |realm_id, client_id, _| {
                Box::pin(async move {
                    Ok(Some(ExpiredClientSecret {
                        client_id,
                        realm_id,
                        expired_at,
                        kind: ExpiredSecretKind::Current,
                    }))
                })
            });
        let mut events = MockSecurityEventRepository::new();
        events
            .expect_store_event()
            .withf(move |event: &SecurityEvent| {
                event.event_type == SecurityEventType::ClientSecretExpired
                    && event.realm_id == rid
                    && event.target_id == Some(cid)
                    && event.actor_type == Some(ActorType::System)
                    && event
                        .details
                        .as_ref()
                        .and_then(|d| d.get("secret"))
                        .and_then(|v| v.as_str())
                        == Some("current")
            })
            .times(1)
            .returning(|_| Box::pin(async { Ok(()) }));

        super::record_expired_current_secret_if_due(&clients, &events, &expired_client, now).await;
    }

    #[tokio::test]
    async fn expired_current_secret_rolls_back_marker_when_event_store_fails() {
        use crate::domain::client::entities::{ExpiredClientSecret, ExpiredSecretKind};
        use crate::domain::client::ports::MockClientRepository;
        use crate::domain::seawatch::ports::MockSecurityEventRepository;

        let now = Utc::now();
        let mut expired_client = client(false);
        let expired_at = now - Duration::minutes(5);
        expired_client.secret_expires_at = Some(expired_at);
        let cid = expired_client.id;
        let rid = expired_client.realm_id;

        let mut clients = MockClientRepository::new();
        clients
            .expect_mark_current_secret_expired()
            .withf(move |r, c, t| *r == rid && *c == cid && *t == now)
            .times(1)
            .returning(move |realm_id, client_id, _| {
                Box::pin(async move {
                    Ok(Some(ExpiredClientSecret {
                        client_id,
                        realm_id,
                        expired_at,
                        kind: ExpiredSecretKind::Current,
                    }))
                })
            });
        clients
            .expect_unmark_current_secret_expired()
            .withf(move |r, c, marked_at| *r == rid && *c == cid && *marked_at == now)
            .times(1)
            .returning(|_, _, _| Box::pin(async { Ok(()) }));

        let mut events = MockSecurityEventRepository::new();
        events
            .expect_store_event()
            .times(1)
            .returning(|_| Box::pin(async { Err(CoreError::InternalServerError) }));

        super::record_expired_current_secret_if_due(&clients, &events, &expired_client, now).await;
    }
}
