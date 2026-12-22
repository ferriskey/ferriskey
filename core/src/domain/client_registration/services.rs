use std::net::IpAddr;
use std::sync::Arc;

use ferriskey_domain::client::certificate_rules::{
    CertificateRuleViolation, CertificateRules, CertificateUse,
};
use tracing::error;
use uuid::Uuid;

use crate::domain::aegis::ports::{ClientScopeMappingRepository, ClientScopeRepository};
use crate::domain::authentication::entities::AuthProtocol;
use crate::domain::client::entities::{ClientRegistrationSource, ClientType};
use crate::domain::client::ports::{ClientRepository, RedirectUriRepository};
use crate::domain::client::value_objects::CreateClientRequest;
use crate::domain::client_registration::entities::{
    CertificateHandling, ClientRegistrationRequest, ClientRegistrationResponse,
    MAX_DYNAMIC_CLIENTS_PER_REALM, RegistrationError, TlsClientAuthSubject,
};
use crate::domain::client_registration::ports::ClientRegistrationService;
use crate::domain::client_registration::provision::{assign_scopes, registrable_scopes};
use crate::domain::client_registration::validation::{effective_scope, validate_registration};
use crate::domain::common::entities::app_errors::CoreError;
use crate::domain::common::generate_random_token;
use crate::domain::common::rate_limit::{IpRateLimiter, RealmBudget};
use crate::domain::realm::entities::RealmScope;
use crate::domain::realm::ports::RealmRepository;

#[derive(Debug)]
pub struct ClientRegistrationServiceImpl<R, C, RU, CS, CSM>
where
    R: RealmRepository,
    C: ClientRepository,
    RU: RedirectUriRepository,
    CS: ClientScopeRepository,
    CSM: ClientScopeMappingRepository,
{
    realm_repository: Arc<R>,
    client_repository: Arc<C>,
    redirect_uri_repository: Arc<RU>,
    scope_repository: Arc<CS>,
    scope_mapping_repository: Arc<CSM>,
    rate_limiter: IpRateLimiter,
    realm_budget: RealmBudget,
}

impl<R, C, RU, CS, CSM> ClientRegistrationServiceImpl<R, C, RU, CS, CSM>
where
    R: RealmRepository,
    C: ClientRepository,
    RU: RedirectUriRepository,
    CS: ClientScopeRepository,
    CSM: ClientScopeMappingRepository,
{
    pub fn new(
        realm_repository: Arc<R>,
        client_repository: Arc<C>,
        redirect_uri_repository: Arc<RU>,
        scope_repository: Arc<CS>,
        scope_mapping_repository: Arc<CSM>,
        rate_limiter: IpRateLimiter,
        realm_budget: RealmBudget,
    ) -> Self {
        Self {
            realm_repository,
            client_repository,
            redirect_uri_repository,
            scope_repository,
            scope_mapping_repository,
            rate_limiter,
            realm_budget,
        }
    }

    async fn store(
        &self,
        scope: &RealmScope,
        request: ClientRegistrationRequest,
    ) -> Result<ClientRegistrationResponse, RegistrationError> {
        let registrable = registrable_scopes(self.scope_repository.as_ref(), scope.id())
            .await
            .map_err(internal)?;

        let validated = validate_registration(request, &registrable)?;
        CertificateRules::try_from(scope)
            .map_err(internal)?
            .check(CertificateUse {
                public_client: validated.public_client,
                protocol: AuthProtocol::OpenIdConnect,
                method: validated.auth.method,
                bound_access_tokens: validated.certificate_bound_access_tokens,
            })
            .map_err(|violation| {
                RegistrationError::InvalidClientMetadata(match violation {
                    CertificateRuleViolation::AuthenticationMethod => {
                        "this realm requires a certificate authentication method"
                    }
                    CertificateRuleViolation::UnboundAccessTokens => {
                        "this realm requires certificate-bound access tokens"
                    }
                })
            })?;

        let existing = self
            .client_repository
            .count_by_source(scope.id(), ClientRegistrationSource::Dynamic)
            .await
            .map_err(internal)?;
        if existing >= MAX_DYNAMIC_CLIENTS_PER_REALM {
            return Err(RegistrationError::InvalidClientMetadata(
                "this realm has reached its limit of dynamic clients",
            ));
        }

        let client_id = Uuid::new_v4().to_string();
        let secret = validated
            .auth
            .method
            .needs_secret()
            .then(generate_random_token);
        let secret_expires_at = secret.as_ref().and_then(|_| {
            scope
                .settings()
                .and_then(|settings| settings.client_secret_lifetime_secs)
                .filter(|&secs| secs > 0)
                .map(|secs| chrono::Utc::now() + chrono::Duration::seconds(secs))
        });

        let client = self
            .client_repository
            .create_client(CreateClientRequest {
                id: None,
                realm_id: scope.id(),
                name: validated.client_name.clone(),
                client_id: client_id.clone(),
                secret: secret.clone(),
                secret_expires_at,
                secret_lifetime_secs: None,
                enabled: true,
                protocol: AuthProtocol::OpenIdConnect,
                public_client: validated.public_client,
                service_account_enabled: false,
                direct_access_grants_enabled: false,
                oauth_device_code_grant_enabled: false,
                token_exchange_enabled: false,
                client_type: if validated.public_client {
                    ClientType::Public
                } else {
                    ClientType::Confidential
                },
                require_pkce: validated.public_client,
                consent_required: true,
                registration_source: ClientRegistrationSource::Dynamic,
                auth: validated.auth.clone(),
                tls_client_certificate_bound_access_tokens: validated
                    .certificate_bound_access_tokens,
            })
            .await
            .map_err(internal)?;

        for uri in &validated.redirect_uris {
            self.redirect_uri_repository
                .create_redirect_uri(client.id, uri.clone(), true)
                .await
                .map_err(internal)?;
        }

        assign_scopes(
            self.scope_repository.as_ref(),
            self.scope_mapping_repository.as_ref(),
            scope.id(),
            client.id,
            validated.scopes.as_deref(),
        )
        .await
        .map_err(internal)?;

        Ok(ClientRegistrationResponse {
            client_id,
            client_id_issued_at: client.created_at.timestamp(),
            client_secret_expires_at: secret
                .as_ref()
                .map(|_| client.secret_expires_at.map(|t| t.timestamp()).unwrap_or(0)),
            client_secret: secret,
            client_name: validated.client_name,
            redirect_uris: validated.redirect_uris,
            token_endpoint_auth_method: validated.auth.method.to_string(),
            grant_types: validated.grant_types,
            response_types: validated.response_types,
            scope: effective_scope(validated.scopes.as_deref().unwrap_or_default()),
            tls_client_auth: TlsClientAuthSubject::of(validated.auth.certificate_subject.as_ref()),
            tls_client_certificate_bound_access_tokens: validated.certificate_bound_access_tokens,
            jwks: validated.auth.jwks,
            jwks_uri: validated.auth.jwks_uri,
        })
    }
}

impl<R, C, RU, CS, CSM> ClientRegistrationService
    for ClientRegistrationServiceImpl<R, C, RU, CS, CSM>
where
    R: RealmRepository,
    C: ClientRepository,
    RU: RedirectUriRepository,
    CS: ClientScopeRepository,
    CSM: ClientScopeMappingRepository,
{
    async fn register(
        &self,
        realm_name: &str,
        source_ip: Option<IpAddr>,
        request: ClientRegistrationRequest,
        certificates: CertificateHandling,
    ) -> Result<ClientRegistrationResponse, RegistrationError> {
        let ip = source_ip.unwrap_or(IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED));
        if !self.rate_limiter.allow(ip) {
            return Err(RegistrationError::RateLimited);
        }

        let scope = RealmScope::resolve(self.realm_repository.as_ref(), realm_name)
            .await
            .map_err(|_| RegistrationError::Disabled)?;

        let enabled = scope
            .realm()
            .settings
            .as_ref()
            .is_some_and(|settings| settings.dcr_enabled);
        if !enabled {
            return Err(RegistrationError::Disabled);
        }

        if !self.realm_budget.allow(Uuid::from(scope.id())) {
            return Err(RegistrationError::RateLimited);
        }

        if !certificates.admits(&request) {
            return Err(RegistrationError::InvalidClientMetadata(
                "client certificates are not enabled on this server",
            ));
        }

        self.store(&scope, request).await
    }
}

fn internal(failure: CoreError) -> RegistrationError {
    error!(error = ?failure, "dynamic client registration failed");
    RegistrationError::Internal
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::aegis::mocks::{
        MockClientScopeMappingRepository, MockClientScopeRepository,
    };
    use crate::domain::client::entities::Client;
    use crate::domain::client::ports::{MockClientRepository, MockRedirectUriRepository};
    use crate::domain::common::services::tests::create_test_realm_with_name;
    use crate::domain::realm::entities::RealmSetting;
    use crate::domain::realm::ports::MockRealmRepository;

    type Service = ClientRegistrationServiceImpl<
        MockRealmRepository,
        MockClientRepository,
        MockRedirectUriRepository,
        MockClientScopeRepository,
        MockClientScopeMappingRepository,
    >;

    fn realms() -> MockRealmRepository {
        realms_registering(true)
    }

    fn realms_registering(dcr_enabled: bool) -> MockRealmRepository {
        let mut realms = MockRealmRepository::new();
        let realm_id = create_test_realm_with_name("acme").id;
        realms.expect_get_by_name().returning(move |name| {
            let name = name.to_string();
            Box::pin(async move {
                let mut realm = create_test_realm_with_name(&name);
                realm.id = realm_id;
                let mut settings = RealmSetting::new(realm.id, None);
                settings.dcr_enabled = dcr_enabled;
                realm.settings = Some(settings);
                Ok(Some(realm))
            })
        });
        realms
    }

    fn scopes() -> MockClientScopeRepository {
        let mut scopes = MockClientScopeRepository::new();
        scopes
            .expect_find_by_realm_id()
            .returning(|_| Box::pin(async { Ok(Vec::new()) }));
        scopes
    }

    fn service(
        clients: MockClientRepository,
        redirects: MockRedirectUriRepository,
        limiter: IpRateLimiter,
        budget: RealmBudget,
    ) -> Service {
        service_of(realms(), clients, redirects, limiter, budget)
    }

    fn service_of(
        realms: MockRealmRepository,
        clients: MockClientRepository,
        redirects: MockRedirectUriRepository,
        limiter: IpRateLimiter,
        budget: RealmBudget,
    ) -> Service {
        ClientRegistrationServiceImpl::new(
            Arc::new(realms),
            Arc::new(clients),
            Arc::new(redirects),
            Arc::new(scopes()),
            Arc::new(MockClientScopeMappingRepository::new()),
            limiter,
            budget,
        )
    }

    fn request(method: &str) -> ClientRegistrationRequest {
        ClientRegistrationRequest {
            redirect_uris: vec!["https://app.example/cb".to_string()],
            token_endpoint_auth_method: Some(method.to_string()),
            ..Default::default()
        }
    }

    fn ip(last: u8) -> Option<IpAddr> {
        Some(IpAddr::V4(std::net::Ipv4Addr::new(198, 51, 100, last)))
    }

    fn creating_clients(existing: u64) -> MockClientRepository {
        let mut clients = MockClientRepository::new();
        clients
            .expect_count_by_source()
            .returning(move |_, _| Box::pin(async move { Ok(existing) }));
        clients.expect_create_client().returning(|request| {
            Box::pin(async move {
                Ok(Client::from_realm_and_client_id(
                    request.realm_id,
                    request.client_id,
                ))
            })
        });
        clients
    }

    fn accepting_redirects() -> MockRedirectUriRepository {
        let mut redirects = MockRedirectUriRepository::new();
        redirects
            .expect_create_redirect_uri()
            .returning(|client_id, value, enabled| {
                Box::pin(async move {
                    Ok(crate::domain::client::entities::redirect_uri::RedirectUri {
                        id: Uuid::new_v4(),
                        client_id,
                        value,
                        enabled,
                        created_at: chrono::Utc::now(),
                        updated_at: chrono::Utc::now(),
                    })
                })
            });
        redirects
    }

    const CERTIFICATE_METHOD: &str = "self_signed_tls_client_auth";

    #[tokio::test]
    async fn a_certificate_method_is_refused_while_certificate_handling_is_off() {
        let service = service(
            MockClientRepository::new(),
            MockRedirectUriRepository::new(),
            IpRateLimiter::per_minute(10),
            RealmBudget::per_hour(10),
        );

        assert!(matches!(
            service
                .register(
                    "acme",
                    ip(1),
                    request(CERTIFICATE_METHOD),
                    CertificateHandling::Off
                )
                .await,
            Err(RegistrationError::InvalidClientMetadata(_))
        ));
    }

    #[tokio::test]
    async fn bound_tokens_are_refused_while_certificate_handling_is_off() {
        let service = service(
            MockClientRepository::new(),
            MockRedirectUriRepository::new(),
            IpRateLimiter::per_minute(10),
            RealmBudget::per_hour(10),
        );
        let asking_for_bound_tokens = ClientRegistrationRequest {
            tls_client_certificate_bound_access_tokens: Some(true),
            ..request("none")
        };

        assert!(matches!(
            service
                .register(
                    "acme",
                    ip(1),
                    asking_for_bound_tokens,
                    CertificateHandling::Off
                )
                .await,
            Err(RegistrationError::InvalidClientMetadata(_))
        ));
    }

    #[tokio::test]
    async fn a_realm_without_registration_answers_so_whatever_the_metadata_asks_for() {
        let service = service_of(
            realms_registering(false),
            MockClientRepository::new(),
            MockRedirectUriRepository::new(),
            IpRateLimiter::per_minute(10),
            RealmBudget::per_hour(10),
        );

        assert_eq!(
            service
                .register(
                    "acme",
                    ip(1),
                    request(CERTIFICATE_METHOD),
                    CertificateHandling::Off
                )
                .await,
            Err(RegistrationError::Disabled)
        );
    }

    #[tokio::test]
    async fn a_refused_certificate_method_still_counts_against_the_address() {
        let service = service(
            MockClientRepository::new(),
            MockRedirectUriRepository::new(),
            IpRateLimiter::per_minute(1),
            RealmBudget::per_hour(10),
        );
        let refused = || {
            service.register(
                "acme",
                ip(1),
                request(CERTIFICATE_METHOD),
                CertificateHandling::Off,
            )
        };

        assert!(matches!(
            refused().await,
            Err(RegistrationError::InvalidClientMetadata(_))
        ));
        assert_eq!(refused().await, Err(RegistrationError::RateLimited));
    }

    #[tokio::test]
    async fn a_confidential_client_gets_a_43_character_secret() {
        let service = service(
            creating_clients(0),
            accepting_redirects(),
            IpRateLimiter::per_minute(10),
            RealmBudget::per_hour(10),
        );

        let response = service
            .register(
                "acme",
                ip(1),
                request("client_secret_basic"),
                CertificateHandling::On,
            )
            .await
            .expect("the registration must succeed");

        assert_eq!(response.client_secret.map(|secret| secret.len()), Some(43));
    }

    #[tokio::test]
    async fn the_realm_budget_caps_registrations_from_many_addresses() {
        let service = service(
            creating_clients(0),
            accepting_redirects(),
            IpRateLimiter::per_minute(10),
            RealmBudget::per_hour(2),
        );

        for last in 1..=2 {
            assert!(
                service
                    .register("acme", ip(last), request("none"), CertificateHandling::On)
                    .await
                    .is_ok()
            );
        }

        assert_eq!(
            service
                .register("acme", ip(3), request("none"), CertificateHandling::On)
                .await,
            Err(RegistrationError::RateLimited)
        );
    }

    #[tokio::test]
    async fn the_per_ip_bucket_still_applies() {
        let service = service(
            creating_clients(0),
            accepting_redirects(),
            IpRateLimiter::per_minute(1),
            RealmBudget::per_hour(10),
        );

        assert!(
            service
                .register("acme", ip(1), request("none"), CertificateHandling::On)
                .await
                .is_ok()
        );
        assert_eq!(
            service
                .register("acme", ip(1), request("none"), CertificateHandling::On)
                .await,
            Err(RegistrationError::RateLimited)
        );
    }

    #[tokio::test]
    async fn a_realm_at_its_dynamic_client_cap_refuses_new_registrations() {
        let mut clients = MockClientRepository::new();
        clients.expect_count_by_source().returning(|_, source| {
            assert_eq!(source, ClientRegistrationSource::Dynamic);
            Box::pin(async { Ok(MAX_DYNAMIC_CLIENTS_PER_REALM) })
        });
        let service = service(
            clients,
            MockRedirectUriRepository::new(),
            IpRateLimiter::per_minute(10),
            RealmBudget::per_hour(10),
        );

        assert!(matches!(
            service
                .register("acme", ip(1), request("none"), CertificateHandling::On)
                .await,
            Err(RegistrationError::InvalidClientMetadata(_))
        ));
    }

    #[tokio::test]
    async fn a_realm_just_under_the_cap_still_registers() {
        let service = service(
            creating_clients(MAX_DYNAMIC_CLIENTS_PER_REALM - 1),
            accepting_redirects(),
            IpRateLimiter::per_minute(10),
            RealmBudget::per_hour(10),
        );

        assert!(
            service
                .register("acme", ip(1), request("none"), CertificateHandling::On)
                .await
                .is_ok()
        );
    }
}
