use std::sync::Arc;
use std::time::Duration;

use ferriskey_authz::tenant::evaluation_service::EvaluationServiceImpl;
use ferriskey_authz::tenant::services::AuthzManagementServiceImpl;
use ferriskey_authz_cedar::CedarPolicyCompiler;
use ferriskey_compass::recorder::FlowRecorder;
use ferriskey_compass::writer::{WriterConfig, compass_writer_task};
use ferriskey_webhook::endpoint::PrivateEndpoints;

use crate::domain::authentication::service_account_cache::ServiceAccountCache;
use crate::domain::common::maintenance::MaintenanceLane;
use crate::infrastructure::aegis::cache::{
    AegisConfigCache, CachedClientScopeRepository, CachedProtocolMapperRepository,
    CachedScopeMappingRepository,
};
use crate::infrastructure::client::cache::CachedClientRepository;
use crate::infrastructure::realm::cache::CachedRealmRepository;
use crate::infrastructure::retention::{ExpiringRows, expired_rows_retention_task};

use crate::domain::authentication::client_assertion::services::ClientAssertionVerifierImpl;
use crate::domain::authentication::pushed_authorization::services::PushedAuthorizationServiceImpl;
use crate::domain::client_metadata::services::ClientMetadataResolverImpl;
use crate::domain::client_registration::services::ClientRegistrationServiceImpl;
use crate::domain::common::rate_limit::{
    CIMD_FETCHES_PER_MINUTE, DEFAULT_REQUESTS_PER_MINUTE, IpRateLimiter,
    REALM_REGISTRATIONS_PER_HOUR, RealmBudget,
};
use crate::infrastructure::authz::principal_slice::PostgresPrincipalSliceRepository;
use crate::infrastructure::authz::repository::PostgresAuthzRepository;
use crate::infrastructure::client_assertion::{
    CachedClientJwksFetcher, PostgresClientAssertionReplayStore, ReqwestClientJwksFetcher,
    client_assertion_jti_retention_task,
};
use crate::infrastructure::client_metadata::{
    CachedClientMetadataFetcher, ReqwestClientMetadataFetcher,
};
use crate::infrastructure::pushed_authorization::{
    PostgresPushedAuthorizationRequestRepository, pushed_authorization_request_retention_task,
};

use crate::domain::authentication::backchannel_logout::{
    BackchannelLogoutConfig, BackchannelLogoutServiceImpl,
};
use crate::infrastructure::backchannel_logout::{
    BackchannelLogoutDispatcher, HttpLogoutTokenSender, KeystoreLogoutTokenSigner,
    NotifyingUserSessionRepository, PostgresSessionParticipantRepository,
};
use crate::infrastructure::token_state::{
    CachedAccessTokenRepository, CachedGroupTokenRepository, CachedOrganizationAttributeRepository,
    CachedOrganizationMemberRepository, CachedOrganizationRepository,
    CachedUserAttributeRepository, CachedUserRepository, CachedUserRoleRepository,
    CachedUserSessionRepository, InvalidatingClientRepository, InvalidatingGroupMemberRepository,
    InvalidatingGroupRepository, InvalidatingGroupRoleRepository,
    InvalidatingIdentityProviderMapperRepository, InvalidatingOrganizationMemberRoleRepository,
    InvalidatingRealmRepository, InvalidatingRoleRepository,
    InvalidatingUserRequiredActionRepository, TokenState, spawn_token_state_sync,
};
use crate::{
    domain::{
        abyss::{
            BrokerServiceImpl, IdentityProviderMapperServiceImpl, IdentityProviderServiceImpl,
            federation::services::FederationServiceImpl,
        },
        aegis::services::{
            ClientScopeServiceImpl, ProtocolMapperServiceImpl, ScopeMappingServiceImpl,
        },
        authentication::{
            device_flow::services::{
                DeviceFlowConfig, DeviceFlowServiceImpl, purge_expired_device_sessions_task,
            },
            mapper_engine::MapperEngine,
            services::AuthServiceImpl,
            token_exchange::TokenExchangeServiceImpl,
        },
        certificate::trust_anchor_services::TrustAnchorServiceImpl,
        client::{
            services::{ClientServiceImpl, expire_previous_client_secrets_task},
            token_exchange_policy_services::TokenExchangePolicyServiceImpl,
        },
        common::{
            FerriskeyConfig, entities::app_errors::CoreError, policies::FerriskeyPolicy,
            services::CoreServiceImpl,
        },
        compass::services::CompassServiceImpl,
        credential::services::CredentialServiceImpl,
        email_template::services::EmailTemplateServiceImpl,
        email_verification::services::EmailVerificationServiceImpl,
        health::services::HealthServiceImpl,
        maintenance::services::MaintenanceServiceImpl,
        organization::group_services::GroupServiceImpl,
        organization::member_role_services::OrganizationMemberRoleServiceImpl,
        organization::services::OrganizationServiceImpl,
        password_policy::service::PasswordPolicyService,
        portal_layouts::services::PortalLayoutsServiceImpl,
        portal_theme::services::PortalThemeServiceImpl,
        realm::{
            resource_owner_services::ResourceOwnerServiceImpl,
            services::{MailServiceImpl, RealmServiceImpl},
            signing_key_services::SigningKeyServiceImpl,
        },
        role::services::RoleServiceImpl,
        saml::services::SamlServiceImpl,
        seawatch::services::SecurityEventServiceImpl,
        session::services::UserSessionManagementServiceImpl,
        trident::{
            execute_actions::ExecuteActionsServiceImpl, login_mail::LoginMailer,
            login_mail_delivery::LoginMailDelivery, services::TridentServiceImpl,
        },
        user::services::UserServiceImpl,
        webhook::services::WebhookServiceImpl,
    },
    infrastructure::{
        abyss::federation::repository::FederationRepositoryImpl,
        aegis::repositories::{
            client_scope_postgres_repository::PostgresClientScopeRepository,
            protocol_mapper_postgres_repository::PostgresProtocolMapperRepository,
            scope_mapping_postgres_repository::PostgresScopeMappingRepository,
        },
        certificate::{
            PostgresTrustAnchorRepository, revocation::transport::ReqwestRevocationTransport,
            webpki_validator::WebpkiTrustValidator,
        },
        client::repositories::{
            client_postgres_repository::PostgresClientRepository,
            post_logout_redirect_uri_postgres_repository::PostgresPostLogoutRedirectUriRepository,
            redirect_uri_postgres_repository::PostgresRedirectUriRepository,
            saml_postgres_repository::PostgresClientSamlRepository,
            token_exchange_policy_postgres_repository::PostgresTokenExchangePolicyRepository,
            web_origin_postgres_repository::PostgresWebOriginRepository,
        },
        compass::{
            repositories::{PostgresCompassFlowRepository, PostgresCompassFlowStepRepository},
            retention::compass_retention_task,
        },
        db::postgres::{Postgres, PostgresConfig},
        email::SmtpEmailPort,
        email_template::{
            renderer::mjml_renderer::MjmlTemplateRenderer,
            repositories::email_template_repository::PostgresEmailTemplateRepository,
        },
        health::repositories::PostgresHealthCheckRepository,
        identity_provider::{
            PostgresBrokerAuthSessionRepository, PostgresIdentityProviderLinkRepository,
            PostgresIdentityProviderMapperRepository, PostgresIdentityProviderRepository,
            ReqwestOAuthClient,
        },
        login_mail::{PostgresLoginMailOutbox, login_mail_worker_task},
        maintenance::repositories::{
            maintenance_whitelist_repository::PostgresMaintenanceWhitelistRepository,
            realm_maintenance_whitelist_repository::PostgresRealmMaintenanceWhitelistRepository,
        },
        organization::{
            group_attribute_repository::PostgresGroupAttributeRepository,
            group_member_repository::PostgresGroupMemberRepository,
            group_repository::PostgresGroupRepository,
            group_role_repository::PostgresGroupRoleRepository,
            group_token_repository::PostgresGroupTokenRepository,
            organization_attribute_repository::PostgresOrganizationAttributeRepository,
            organization_member_repository::PostgresOrganizationMemberRepository,
            organization_member_role_repository::PostgresOrganizationMemberRoleRepository,
            organization_repository::PostgresOrganizationRepository,
        },
        realm::repositories::{
            realm_postgres_repository::PostgresRealmRepository,
            resource_owner_postgres_repository::PostgresResourceOwnerRepository,
            smtp_config_postgres_repository::PostgresSmtpConfigRepository,
        },
        repositories::{
            access_token_repository::PostgresAccessTokenRepository,
            action_token_repository::PostgresActionTokenRepository,
            auth_session_repository::PostgresAuthSessionRepository,
            credential_repository::PostgresCredentialRepository,
            device_auth_repository::PostgresDeviceAuthRepository,
            email_verification_token_repository::PostgresEmailVerificationTokenRepository,
            keystore_repository::PostgresKeyStoreRepository,
            login_action_token_repository::PostgresLoginActionTokenRepository,
            magic_link_repository::PostgresMagicLinkRepository,
            password_hasher::PasswordHasherRepository,
            password_policy_repository::PostgresPasswordPolicyRepository,
            password_reset_token_repository::PostgresPasswordResetTokenRepository,
            portal_layouts_repository::PostgresPortalLayoutsRepository,
            portal_theme_repository::PostgresPortalThemeRepository,
            random_bytes_recovery_code::RandBytesRecoveryCodeRepository,
            refresh_token_repository::PostgresRefreshTokenRepository,
            user_session_repository::PostgresUserSessionRepository,
        },
        role::repositories::role_postgres_repository::PostgresRoleRepository,
        seawatch::repositories::security_event_postgres_repository::PostgresSecurityEventRepository,
        trident::repositories::otp_enrollment_repository::PostgresOtpEnrollmentRepository,
        user::{
            repositories::{
                user_attribute_repository::PostgresUserAttributeRepository,
                user_required_action_repository::PostgresUserRequiredActionRepository,
                user_role_repository::PostgresUserRoleRepository,
            },
            repository::PostgresUserRepository,
        },
        webhook::repositories::webhook_delivery_repository::PostgresWebhookDeliveryRepository,
        webhook::repositories::webhook_repository::PostgresWebhookRepository,
        webhook::worker::{webhook_delivery_retention_task, webhook_delivery_worker_task},
    },
};

pub mod services;

pub mod abyss;
pub mod account_chooser;
pub mod account_security;
pub mod account_selection;
pub mod aegis;
pub mod auth;
pub mod authz;
pub mod broker;
pub mod client;
pub mod client_registration;
pub mod compass;
pub mod consent;
pub mod credential;
pub mod email_template;
pub mod health;
pub mod identity_provider;
pub mod identity_provider_mapper;
pub mod mail;
pub mod maintenance;
pub mod migrate;
pub mod organization;
pub mod other_sessions_revocation;
pub mod portal_layouts;
pub mod portal_theme;
pub mod realm;
pub mod role;
pub mod saml;
pub mod seawatch;
pub mod sso_session;
pub mod token_revocation;
pub mod trident;
pub mod trust_anchor;
pub mod user;
pub mod webhook;

pub use services::ApplicationService;

use crate::domain::realm_transfer::services::{
    RealmTransferRepositories, RealmTransferServiceImpl,
};
use crate::infrastructure::realm_transfer::caches::ConfigCaches;
use crate::infrastructure::realm_transfer::postgres_archive::PostgresRealmArchiveRepository;
use crate::infrastructure::secrets_backfill::seal_existing_secrets;
use ferriskey_security::crypto::secret_cipher::SecretCipher;

const DEVICE_SESSION_PURGE_PERIOD: std::time::Duration = std::time::Duration::from_secs(900);
const CLIENT_SECRET_EXPIRY_PERIOD: std::time::Duration = std::time::Duration::from_secs(60);

pub async fn create_service(config: FerriskeyConfig) -> Result<ApplicationService, CoreError> {
    create_service_with_secrets(config, "").await
}

pub async fn create_service_with_secrets(
    config: FerriskeyConfig,
    secrets_encryption_keys: &str,
) -> Result<ApplicationService, CoreError> {
    let secret_cipher = SecretCipher::from_config(secrets_encryption_keys)
        .map_err(|error| CoreError::Configuration(error.to_string()))?;
    if !secret_cipher.is_enabled() {
        tracing::warn!(
            "SECRETS_ENCRYPTION_KEYS is not set: realm signing keys, TOTP seeds, SMTP passwords, client secrets, identity provider secrets, LDAP bind passwords and webhook secrets are stored in clear in the database"
        );
    }

    let database_url = format!(
        "postgres://{}:{}@{}:{}/{}?options=-c search_path={}",
        config.database.username,
        config.database.password,
        config.database.host,
        config.database.port,
        config.database.name,
        urlencoding::encode(&config.database.schema)
    );

    if config.database.max_connections == 0
        || config.database.min_connections > config.database.max_connections
    {
        return Err(CoreError::Configuration(format!(
            "the database pool needs 1 <= min ({}) <= max ({}) connections",
            config.database.min_connections, config.database.max_connections
        )));
    }

    let postgres = Postgres::new(PostgresConfig {
        database_url,
        max_connections: config.database.max_connections,
        min_connections: config.database.min_connections,
        async_refresh_tokens: config.refresh_token_commit
            == crate::domain::common::RefreshTokenCommit::Async,
        statement_timeout: config.database.statement_timeout,
    })
    .await
    .map_err(|e| CoreError::ServiceUnavailable(e.to_string()))?;

    if let Err(error) = seal_existing_secrets(&postgres.get_db(), &secret_cipher).await {
        tracing::error!(%error, "the stored secrets could not be sealed, they are sealed on the next start");
    }

    let config_cache_ttl = Duration::from_secs(config.config_cache_ttl_seconds);
    let (token_state, token_state_feed) = TokenState::new(config_cache_ttl);
    if !config_cache_ttl.is_zero() {
        spawn_token_state_sync(
            postgres.get_db().get_postgres_connection_pool(),
            &config.database.schema,
            token_state.clone(),
            token_state_feed,
        );
    }
    let cached_realm = CachedRealmRepository::new(
        PostgresRealmRepository::new(postgres.get_db()),
        config_cache_ttl,
    );
    let realm_caches = cached_realm.caches();
    let realm = Arc::new(InvalidatingRealmRepository::new(
        cached_realm,
        token_state.clone(),
    ));
    let authz = Arc::new(PostgresAuthzRepository::new(postgres.get_db()));
    let cached_client = CachedClientRepository::new(
        PostgresClientRepository::with_cipher(postgres.get_db(), secret_cipher.clone()),
        config_cache_ttl,
    );
    let client_caches = cached_client.caches();
    let client = Arc::new(InvalidatingClientRepository::new(
        cached_client,
        token_state.clone(),
    ));
    let user_store = Arc::new(PostgresUserRepository::new(postgres.get_db()));
    let user = Arc::new(CachedUserRepository::new(
        Arc::clone(&user_store),
        token_state.clone(),
    ));
    let credential = Arc::new(PostgresCredentialRepository::with_cipher(
        postgres.get_db(),
        secret_cipher.clone(),
    ));
    config
        .password_hashing
        .validate()
        .map_err(CoreError::Configuration)?;
    let hasher = Arc::new(PasswordHasherRepository::new(config.password_hashing));
    let auth_session = Arc::new(PostgresAuthSessionRepository::new(postgres.get_db()));
    let device_auth = Arc::new(PostgresDeviceAuthRepository::new(postgres.get_db()));
    let login_action_token = Arc::new(PostgresLoginActionTokenRepository::new(postgres.get_db()));
    let redirect_uri = Arc::new(PostgresRedirectUriRepository::new(postgres.get_db()));
    let post_logout_redirect_uri = Arc::new(PostgresPostLogoutRedirectUriRepository::new(
        postgres.get_db(),
    ));
    let web_origin = Arc::new(PostgresWebOriginRepository::new(postgres.get_db()));
    let token_exchange_policy = Arc::new(PostgresTokenExchangePolicyRepository::new(
        postgres.get_db(),
    ));
    let client_saml = Arc::new(PostgresClientSamlRepository::new(postgres.get_db()));
    let role = Arc::new(InvalidatingRoleRepository::new(
        Arc::new(PostgresRoleRepository::new(postgres.get_db())),
        token_state.clone(),
    ));
    let keystore = Arc::new(
        PostgresKeyStoreRepository::with_cipher(postgres.get_db(), secret_cipher.clone())
            .announcing_changes(token_state.clone()),
    );
    let user_role = Arc::new(CachedUserRoleRepository::new(
        Arc::new(PostgresUserRoleRepository::new(postgres.get_db())),
        token_state.clone(),
    ));
    let user_required_action = Arc::new(InvalidatingUserRequiredActionRepository::new(
        Arc::new(PostgresUserRequiredActionRepository::new(postgres.get_db())),
        token_state.clone(),
    ));
    let user_attribute = Arc::new(CachedUserAttributeRepository::new(
        Arc::new(PostgresUserAttributeRepository::new(postgres.get_db())),
        token_state.clone(),
    ));
    let health_check = Arc::new(PostgresHealthCheckRepository::new(postgres.get_db()));
    let private_endpoints = PrivateEndpoints::from_allowed(config.webhook_allow_private_endpoints);
    if config.webhook_allow_private_endpoints {
        tracing::warn!(
            "WEBHOOK_ALLOW_PRIVATE_ENDPOINTS is on: webhooks may reach loopback and private addresses. Never enable this in production."
        );
    }
    let webhook = Arc::new(PostgresWebhookRepository::with_cipher(
        postgres.get_db(),
        private_endpoints,
        secret_cipher.clone(),
    ));
    let webhook_delivery = Arc::new(PostgresWebhookDeliveryRepository::new(postgres.get_db()));
    let mut stored_refresh_tokens = PostgresRefreshTokenRepository::new(postgres.get_db());
    if config.refresh_token_commit == crate::domain::common::RefreshTokenCommit::Async {
        stored_refresh_tokens = stored_refresh_tokens
            .with_issued_tokens_written_through(postgres.get_async_commit_db());
    }
    let refresh_token = Arc::new(stored_refresh_tokens);
    let mut stored_access_tokens = PostgresAccessTokenRepository::new(postgres.get_db());
    if config.refresh_token_commit == crate::domain::common::RefreshTokenCommit::Async {
        stored_access_tokens =
            stored_access_tokens.with_participants_written_through(postgres.get_async_commit_db());
    }
    let access_token = Arc::new(CachedAccessTokenRepository::new(
        stored_access_tokens.clone(),
        token_state.clone(),
    ));
    // Every session deleted through this store sends a logout token to the
    // clients that took part in it (OIDC Back-Channel Logout).
    let backchannel_logout =
        BackchannelLogoutDispatcher::spawn(Arc::new(BackchannelLogoutServiceImpl::new(
            realm.clone(),
            client.clone(),
            Arc::new(KeystoreLogoutTokenSigner::new(keystore.clone())),
            Arc::new(HttpLogoutTokenSender::new(private_endpoints)),
            BackchannelLogoutConfig::default(),
        )));
    let user_session = Arc::new(CachedUserSessionRepository::new(
        Arc::new(NotifyingUserSessionRepository::new(
            Arc::new(PostgresUserSessionRepository::new(postgres.get_db())),
            Arc::new(PostgresSessionParticipantRepository::new(postgres.get_db())),
            backchannel_logout,
        )),
        token_state.clone(),
    ));
    let token_revocation = Arc::new(
        crate::application::token_revocation::TokenRevocationAdapter::new(
            access_token.clone(),
            refresh_token.clone(),
            user_session.clone(),
        ),
    );
    let other_sessions_revocation = Arc::new(
        crate::application::other_sessions_revocation::OtherSessionsRevocationAdapter::new(
            access_token.clone(),
            refresh_token.clone(),
            user_session.clone(),
        ),
    );
    let elevation = Arc::new(
        crate::infrastructure::account_security::repositories::elevation_repository::PostgresElevationRepository::new(
            postgres.get_db(),
        ),
    );
    let passkey_registration = Arc::new(
        crate::infrastructure::account_security::repositories::passkey_registration_repository::PostgresPasskeyRegistrationRepository::new(
            postgres.get_db(),
        ),
    );
    let recovery_code = Arc::new(RandBytesRecoveryCodeRepository::new(hasher.clone()));
    let security_event = Arc::new(PostgresSecurityEventRepository::new(postgres.get_db()));
    let consent_decision = Arc::new(
        crate::infrastructure::consent::repositories::consent_decision_postgres_repository::PostgresConsentDecisionRepository::new(
            postgres.get_db(),
        ),
    );
    let consent_service = Arc::new(ferriskey_consent::ConsentServiceImpl::new(
        consent_decision.clone(),
    ));
    let sso_session = Arc::new(crate::application::sso_session::SsoSessionAdapter::new(
        user_session.clone(),
        security_event.clone(),
        realm.clone(),
        client.clone(),
    ));
    let identity_provider = Arc::new(PostgresIdentityProviderRepository::with_cipher(
        postgres.get_db(),
        secret_cipher.clone(),
    ));
    let federation = Arc::new(FederationRepositoryImpl::with_cipher(
        postgres.get_db(),
        secret_cipher.clone(),
    ));
    let broker_auth_session = Arc::new(PostgresBrokerAuthSessionRepository::new(postgres.get_db()));
    let identity_provider_link = Arc::new(PostgresIdentityProviderLinkRepository::new(
        postgres.get_db(),
    ));
    let identity_provider_mapper = Arc::new(InvalidatingIdentityProviderMapperRepository::new(
        Arc::new(PostgresIdentityProviderMapperRepository::new(
            postgres.get_db(),
        )),
        token_state.clone(),
    ));
    let trust_anchor = Arc::new(PostgresTrustAnchorRepository::new(postgres.get_db()));
    let oauth_client = Arc::new(ReqwestOAuthClient::new(private_endpoints));
    let magic_link = Arc::new(PostgresMagicLinkRepository::new(postgres.get_db()));
    let aegis_cache = Arc::new(AegisConfigCache::new(config_cache_ttl));
    let client_scope = Arc::new(CachedClientScopeRepository::new(
        PostgresClientScopeRepository::new(postgres.get_db()),
        Arc::clone(&aegis_cache),
    ));
    let protocol_mapper = Arc::new(CachedProtocolMapperRepository::new(
        PostgresProtocolMapperRepository::new(postgres.get_db()),
        Arc::clone(&aegis_cache),
    ));
    let scope_mapping = Arc::new(CachedScopeMappingRepository::new(
        PostgresScopeMappingRepository::new(postgres.get_db()),
        Arc::clone(&aegis_cache),
    ));
    let compass_flow = Arc::new(PostgresCompassFlowRepository::new(postgres.get_db()));
    let compass_flow_step = Arc::new(PostgresCompassFlowStepRepository::new(postgres.get_db()));
    let smtp_config = Arc::new(PostgresSmtpConfigRepository::with_cipher(
        postgres.get_db(),
        secret_cipher.clone(),
    ));
    let resource_owner = Arc::new(PostgresResourceOwnerRepository::new(postgres.get_db()));
    let email_port = Arc::new(SmtpEmailPort::new());
    let password_reset_token =
        Arc::new(PostgresPasswordResetTokenRepository::new(postgres.get_db()));

    let email_template = Arc::new(PostgresEmailTemplateRepository::new(postgres.get_db()));
    let mjml_renderer = Arc::new(MjmlTemplateRenderer::new());
    let portal_theme = Arc::new(PostgresPortalThemeRepository::new(postgres.get_db()));
    let portal_layouts = Arc::new(PostgresPortalLayoutsRepository::new(postgres.get_db()));
    let organization = Arc::new(CachedOrganizationRepository::new(
        Arc::new(PostgresOrganizationRepository::new(postgres.get_db())),
        token_state.clone(),
    ));
    let organization_attribute = Arc::new(CachedOrganizationAttributeRepository::new(
        Arc::new(PostgresOrganizationAttributeRepository::new(
            postgres.get_db(),
        )),
        token_state.clone(),
    ));
    let organization_member = Arc::new(CachedOrganizationMemberRepository::new(
        Arc::new(PostgresOrganizationMemberRepository::new(postgres.get_db())),
        token_state.clone(),
    ));
    let organization_member_role = Arc::new(InvalidatingOrganizationMemberRoleRepository::new(
        Arc::new(PostgresOrganizationMemberRoleRepository::new(
            postgres.get_db(),
        )),
        token_state.clone(),
    ));
    let group = Arc::new(InvalidatingGroupRepository::new(
        Arc::new(PostgresGroupRepository::new(postgres.get_db())),
        token_state.clone(),
    ));
    let group_member = Arc::new(InvalidatingGroupMemberRepository::new(
        Arc::new(PostgresGroupMemberRepository::new(postgres.get_db())),
        token_state.clone(),
    ));
    let group_role = Arc::new(InvalidatingGroupRoleRepository::new(
        Arc::new(PostgresGroupRoleRepository::new(postgres.get_db())),
        token_state.clone(),
    ));
    let group_attribute = Arc::new(PostgresGroupAttributeRepository::new(postgres.get_db()));
    let group_token = Arc::new(CachedGroupTokenRepository::new(
        Arc::new(PostgresGroupTokenRepository::new(postgres.get_db())),
        token_state.clone(),
    ));
    let email_verification_token_repo = Arc::new(PostgresEmailVerificationTokenRepository::new(
        postgres.get_db(),
    ));

    let maintenance_whitelist = Arc::new(PostgresMaintenanceWhitelistRepository::new(
        postgres.get_db(),
    ));
    let realm_maintenance_whitelist = Arc::new(PostgresRealmMaintenanceWhitelistRepository::new(
        postgres.get_db(),
    ));
    let password_policy = Arc::new(PostgresPasswordPolicyRepository::new(postgres.get_db()));
    let otp_enrollment = Arc::new(PostgresOtpEnrollmentRepository::with_cipher(
        postgres.get_db(),
        secret_cipher.clone(),
    ));

    let (compass_tx, compass_rx) = tokio::sync::mpsc::channel(1024);
    tokio::spawn(compass_writer_task(
        compass_rx,
        PostgresCompassFlowRepository::new(postgres.get_db()),
        WriterConfig::default(),
    ));
    let maintenance = MaintenanceLane::new();
    tokio::spawn(compass_retention_task(
        PostgresCompassFlowRepository::new(postgres.get_db()),
        maintenance.clone(),
    ));
    tokio::spawn(webhook_delivery_worker_task(
        webhook_delivery.as_ref().clone(),
        webhook.as_ref().clone(),
        security_event.as_ref().clone(),
        private_endpoints,
    ));
    tokio::spawn(webhook_delivery_retention_task(
        webhook_delivery.as_ref().clone(),
        maintenance.clone(),
    ));
    let flow_recorder = FlowRecorder::new(compass_tx);

    let policy = Arc::new(FerriskeyPolicy::new(
        user.clone(),
        client.clone(),
        user_role.clone(),
    ));

    let email_verification_service = EmailVerificationServiceImpl::new(
        email_verification_token_repo,
        user.clone(),
        realm.clone(),
        user_required_action.clone(),
        email_port.clone(),
        smtp_config.clone(),
        email_template.clone(),
        mjml_renderer.clone(),
        webhook.clone(),
        security_event.clone(),
    );

    let client_metadata_cleartext = config.client_metadata_allow_private_endpoints;
    if client_metadata_cleartext {
        tracing::warn!(
            "CLIENT_METADATA_ALLOW_PRIVATE_ENDPOINTS is on: client metadata documents may be fetched over http from loopback and private addresses. Never enable this in production."
        );
    }
    let client_metadata_resolver = Arc::new(ClientMetadataResolverImpl::new(
        Arc::new(CachedClientMetadataFetcher::new(
            ReqwestClientMetadataFetcher::new(PrivateEndpoints::from_allowed(
                client_metadata_cleartext,
            )),
        )),
        client.clone(),
        redirect_uri.clone(),
        client_scope.clone(),
        scope_mapping.clone(),
        Arc::new(IpRateLimiter::per_minute(CIMD_FETCHES_PER_MINUTE)),
        client_metadata_cleartext,
    ));

    let client_assertion_replay_store = PostgresClientAssertionReplayStore::new(postgres.get_db());
    tokio::spawn(client_assertion_jti_retention_task(
        client_assertion_replay_store.clone(),
        maintenance.clone(),
    ));
    let client_assertion_verifier = Arc::new(ClientAssertionVerifierImpl::new(
        Arc::new(CachedClientJwksFetcher::new(ReqwestClientJwksFetcher::new(
            PrivateEndpoints::from_allowed(client_metadata_cleartext),
        ))),
        Arc::new(client_assertion_replay_store),
        trust_anchor.clone(),
        Arc::new(WebpkiTrustValidator::new(ReqwestRevocationTransport::new(
            PrivateEndpoints::from_allowed(config.revocation_allow_private_endpoints),
        ))),
    ));

    let auth_service = AuthServiceImpl::new(
        realm.clone(),
        client.clone(),
        redirect_uri.clone(),
        post_logout_redirect_uri.clone(),
        user.clone(),
        user_role.clone(),
        credential.clone(),
        hasher.clone(),
        auth_session.clone(),
        keystore.clone(),
        refresh_token.clone(),
        access_token.clone(),
        federation.clone(),
        scope_mapping.clone(),
        protocol_mapper.clone(),
        organization_member.clone(),
        organization.clone(),
        organization_attribute.clone(),
        group_token.clone(),
        user_required_action.clone(),
        maintenance_whitelist.clone(),
        realm_maintenance_whitelist.clone(),
        user_attribute.clone(),
        email_verification_service.clone(),
        webhook.clone(),
        security_event.clone(),
        user_session.clone(),
        login_action_token.clone(),
        Arc::new(MapperEngine::new()),
        flow_recorder.clone(),
        consent_service.clone(),
        client_metadata_resolver,
        Arc::new(ServiceAccountCache::new(config_cache_ttl)),
        client_assertion_verifier.clone(),
    )
    .with_refresh_token_format(config.refresh_token_format);
    let login_admission = Arc::new(auth_service.clone());
    let session_resumption = Arc::new(
        crate::application::account_chooser::SessionResumptionAdapter::new(Arc::new(
            auth_service.clone(),
        )),
    );
    let device_session = Arc::new(
        crate::infrastructure::repositories::device_session_repository::PostgresDeviceSessionRepository::new(
            postgres.get_db(),
        ),
    );

    // The auth service doubles as the device flow's token issuer.
    let device_flow_service = DeviceFlowServiceImpl::new(
        device_auth.clone(),
        webhook.clone(),
        Arc::new(auth_service.clone()),
        DeviceFlowConfig::default(),
    );

    let token_exchange_service = TokenExchangeServiceImpl::new(
        client.clone(),
        user.clone(),
        token_exchange_policy.clone(),
        security_event.clone(),
        Arc::new(auth_service.clone()),
        realm.clone(),
        resource_owner.clone(),
        flow_recorder.clone(),
        client_assertion_verifier.clone(),
    );

    let pushed_authorization_requests =
        PostgresPushedAuthorizationRequestRepository::new(postgres.get_db());
    tokio::spawn(pushed_authorization_request_retention_task(
        pushed_authorization_requests.clone(),
        maintenance.clone(),
    ));

    tokio::spawn(purge_expired_device_sessions_task(
        device_flow_service.clone(),
        DEVICE_SESSION_PURGE_PERIOD,
        maintenance.clone(),
    ));
    tokio::spawn(expired_rows_retention_task(
        ExpiringRows {
            access_tokens: stored_access_tokens,
            refresh_tokens: refresh_token.as_ref().clone(),
            user_sessions: PostgresUserSessionRepository::new(postgres.get_db()),
            auth_sessions: PostgresAuthSessionRepository::new(postgres.get_db()),
            email_verification_tokens: PostgresEmailVerificationTokenRepository::new(
                postgres.get_db(),
            ),
            broker_auth_sessions: PostgresBrokerAuthSessionRepository::new(postgres.get_db()),
            device_sessions: crate::infrastructure::repositories::device_session_repository::PostgresDeviceSessionRepository::new(
                postgres.get_db(),
            ),
            magic_links: PostgresMagicLinkRepository::new(postgres.get_db()),
            password_reset_tokens: PostgresPasswordResetTokenRepository::new(postgres.get_db()),
            action_tokens: PostgresActionTokenRepository::new(postgres.get_db()),
        },
        maintenance,
    ));

    let login_mail_wake = Arc::new(tokio::sync::Notify::new());
    let login_mail_outbox = Arc::new(PostgresLoginMailOutbox::new(
        postgres.get_db(),
        Arc::clone(&login_mail_wake),
    ));
    tokio::spawn(login_mail_worker_task(
        LoginMailDelivery::new(
            Arc::clone(&login_mail_outbox),
            realm.clone(),
            Arc::clone(&user_store),
            hasher.clone(),
            LoginMailer::new(
                email_port.clone(),
                smtp_config.clone(),
                security_event.clone(),
                email_template.clone(),
                mjml_renderer.clone(),
            ),
        ),
        login_mail_wake,
    ));

    let app = ApplicationService {
        maintenance_service: MaintenanceServiceImpl::new(
            realm.clone(),
            client.clone(),
            webhook.clone(),
            security_event.clone(),
            maintenance_whitelist.clone(),
            realm_maintenance_whitelist.clone(),
            policy.clone(),
        ),
        auth_service,
        device_flow_service,
        token_exchange_service,
        client_assertion_verifier,
        pushed_authorization_service: PushedAuthorizationServiceImpl::new(Arc::new(
            pushed_authorization_requests,
        )),
        saml_service: SamlServiceImpl::new(
            realm.clone(),
            client.clone(),
            client_saml.clone(),
            user.clone(),
            user_attribute.clone(),
            auth_session.clone(),
            keystore.clone(),
            flow_recorder.clone(),
        ),
        client_service: ClientServiceImpl::new(
            realm.clone(),
            user.clone(),
            client.clone(),
            webhook.clone(),
            redirect_uri.clone(),
            post_logout_redirect_uri.clone(),
            web_origin.clone(),
            client_saml.clone(),
            role.clone(),
            security_event.clone(),
            client_scope.clone(),
            scope_mapping.clone(),
            policy.clone(),
        ),
        authz_evaluation_service: Arc::new(EvaluationServiceImpl::new(
            realm.clone(),
            policy.clone(),
            authz.clone(),
            Arc::new(PostgresPrincipalSliceRepository::new(postgres.get_db())),
            Arc::new(CedarPolicyCompiler::new()),
        )),
        authz_management_service: AuthzManagementServiceImpl::new(
            realm.clone(),
            policy.clone(),
            authz.clone(),
            authz.clone(),
            authz.clone(),
            authz,
            Arc::new(CedarPolicyCompiler::new()),
        ),
        token_exchange_policy_service: TokenExchangePolicyServiceImpl::new(
            realm.clone(),
            client.clone(),
            token_exchange_policy.clone(),
            policy.clone(),
        ),
        credential_service: CredentialServiceImpl::new(
            realm.clone(),
            credential.clone(),
            user.clone(),
            policy.clone(),
        ),
        health_service: HealthServiceImpl::new(health_check.clone()),
        realm_service: RealmServiceImpl::new(
            realm.clone(),
            user.clone(),
            user_role.clone(),
            role.clone(),
            client.clone(),
            webhook.clone(),
            identity_provider.clone(),
            client_scope.clone(),
            protocol_mapper.clone(),
            scope_mapping.clone(),
            redirect_uri.clone(),
            security_event.clone(),
            policy.clone(),
            config.webapp_url.clone(),
        ),
        resource_owner_service: ResourceOwnerServiceImpl::new(
            realm.clone(),
            client.clone(),
            resource_owner.clone(),
            policy.clone(),
        ),
        signing_key_service: SigningKeyServiceImpl::new(
            realm.clone(),
            client.clone(),
            keystore.clone(),
            security_event.clone(),
            policy.clone(),
        ),
        realm_transfer_service: RealmTransferServiceImpl::new(
            RealmTransferRepositories {
                realm: realm.clone(),
                client: client.clone(),
                role: role.clone(),
                user: user.clone(),
                user_role: user_role.clone(),
                security_event: security_event.clone(),
                archive: Arc::new(
                    PostgresRealmArchiveRepository::new(
                        postgres.get_db().get_postgres_connection_pool().clone(),
                        secret_cipher.clone(),
                    )
                    .announcing_changes(token_state.clone())
                    .clearing(ConfigCaches {
                        realm: realm_caches,
                        client: client_caches,
                        aegis: aegis_cache,
                    }),
                ),
                keystore: keystore.clone(),
            },
            policy.clone(),
        ),
        mail_service: MailServiceImpl::new(realm.clone(), smtp_config.clone(), policy.clone()),
        role_service: RoleServiceImpl::new(
            realm.clone(),
            role.clone(),
            security_event.clone(),
            webhook.clone(),
            policy.clone(),
        ),
        security_event_service: SecurityEventServiceImpl::new(
            realm.clone(),
            security_event.clone(),
            policy.clone(),
        ),
        consent_service: consent_service.clone(),
        client_registration_service: Arc::new(ClientRegistrationServiceImpl::new(
            realm.clone(),
            client.clone(),
            redirect_uri.clone(),
            client_scope.clone(),
            scope_mapping.clone(),
            IpRateLimiter::per_minute(DEFAULT_REQUESTS_PER_MINUTE),
            RealmBudget::per_hour(REALM_REGISTRATIONS_PER_HOUR),
        )),
        trident_service: TridentServiceImpl::new(
            credential.clone(),
            recovery_code.clone(),
            auth_session.clone(),
            hasher.clone(),
            user_required_action.clone(),
            magic_link.clone(),
            Arc::clone(&user_store),
            realm.clone(),
            login_mail_outbox.clone(),
            password_reset_token.clone(),
            security_event.clone(),
            webhook.clone(),
            password_policy.clone(),
            otp_enrollment.clone(),
            user_role.clone(),
            token_revocation.clone(),
            sso_session.clone(),
            elevation.clone(),
            login_admission.clone(),
            flow_recorder.clone(),
        ),
        execute_actions_service: ExecuteActionsServiceImpl::new(
            realm.clone(),
            user.clone(),
            client.clone(),
            redirect_uri.clone(),
            Arc::new(PostgresActionTokenRepository::new(postgres.get_db())),
            login_mail_outbox,
            credential.clone(),
            hasher.clone(),
            user_required_action.clone(),
            password_policy.clone(),
            password_reset_token.clone(),
            otp_enrollment.clone(),
            token_revocation.clone(),
            sso_session.clone(),
            security_event.clone(),
            policy.clone(),
        ),
        account_security_service:
            crate::domain::account_security::services::AccountSecurityServiceImpl::new(
                credential.clone(),
                hasher.clone(),
                Arc::clone(&user_store),
                realm.clone(),
                password_policy.clone(),
                otp_enrollment.clone(),
                user_role.clone(),
                elevation.clone(),
                other_sessions_revocation.clone(),
                user_required_action.clone(),
                passkey_registration.clone(),
                security_event.clone(),
            ),
        user_service: UserServiceImpl::new(
            realm.clone(),
            user.clone(),
            credential.clone(),
            hasher.clone(),
            user_role.clone(),
            role.clone(),
            user_required_action.clone(),
            user_attribute.clone(),
            webhook.clone(),
            security_event.clone(),
            password_policy.clone(),
            token_revocation.clone(),
            policy.clone(),
        ),
        webhook_service: WebhookServiceImpl::new(
            realm.clone(),
            webhook.clone(),
            webhook_delivery.clone(),
            policy.clone(),
            private_endpoints,
        ),
        email_template_service: EmailTemplateServiceImpl::new(
            realm.clone(),
            email_template.clone(),
            mjml_renderer.clone(),
            policy.clone(),
        ),
        portal_theme_service: PortalThemeServiceImpl::new(
            realm.clone(),
            portal_theme.clone(),
            policy.clone(),
        ),
        portal_layouts_service: PortalLayoutsServiceImpl::new(
            realm.clone(),
            portal_layouts.clone(),
            policy.clone(),
        ),
        core_service: CoreServiceImpl::new(
            realm.clone(),
            keystore.clone(),
            client.clone(),
            user.clone(),
            role.clone(),
            user_role.clone(),
            hasher.clone(),
            credential.clone(),
            redirect_uri.clone(),
        ),
        identity_provider_service: IdentityProviderServiceImpl::new(
            identity_provider.clone(),
            policy.clone(),
            realm.clone(),
            user.clone(),
            identity_provider_link.clone(),
            security_event.clone(),
        ),
        trust_anchor_service: TrustAnchorServiceImpl::new(
            trust_anchor.clone(),
            policy.clone(),
            realm.clone(),
            security_event.clone(),
        ),
        identity_provider_mapper_service: IdentityProviderMapperServiceImpl::new(
            identity_provider_mapper.clone(),
            identity_provider.clone(),
            policy.clone(),
            realm.clone(),
            role.clone(),
            organization.clone(),
            group.clone(),
            group_role.clone(),
            security_event.clone(),
        ),
        federation_service: FederationServiceImpl::new(
            realm.clone(),
            federation.clone(),
            user.clone(),
            credential.clone(),
            policy.clone(),
        ),
        broker_service: BrokerServiceImpl::new(
            realm.clone(),
            identity_provider.clone(),
            broker_auth_session.clone(),
            identity_provider_link.clone(),
            client.clone(),
            redirect_uri.clone(),
            user.clone(),
            auth_session.clone(),
            oauth_client.clone(),
            login_admission.clone(),
            sso_session.clone(),
            identity_provider_mapper.clone(),
            security_event.clone(),
            flow_recorder.clone(),
        ),
        client_scope_service: ClientScopeServiceImpl::new(
            realm.clone(),
            client_scope.clone(),
            protocol_mapper.clone(),
            policy.clone(),
        ),
        protocol_mapper_service: ProtocolMapperServiceImpl::new(
            realm.clone(),
            client_scope.clone(),
            protocol_mapper.clone(),
            policy.clone(),
        ),
        scope_mapping_service: ScopeMappingServiceImpl::new(
            realm.clone(),
            client.clone(),
            client_scope.clone(),
            scope_mapping.clone(),
            policy.clone(),
        ),
        compass_service: CompassServiceImpl::new(
            realm.clone(),
            compass_flow.clone(),
            compass_flow_step.clone(),
            policy.clone(),
        ),
        password_policy_service: PasswordPolicyService::new(
            password_policy.clone(),
            policy.clone(),
        ),
        organization_service: OrganizationServiceImpl::new(
            realm.clone(),
            user.clone(),
            organization.clone(),
            organization_attribute.clone(),
            organization_member.clone(),
            policy.clone(),
        ),
        group_service: GroupServiceImpl::new(
            realm.clone(),
            user.clone(),
            user_role.clone(),
            role.clone(),
            organization.clone(),
            group.clone(),
            group_member.clone(),
            group_role.clone(),
            group_attribute.clone(),
            policy.clone(),
        ),
        organization_member_role_service: OrganizationMemberRoleServiceImpl::new(
            realm.clone(),
            user_role.clone(),
            role.clone(),
            organization.clone(),
            organization_member.clone(),
            organization_member_role.clone(),
            policy.clone(),
        ),
        flow_recorder,
        db: postgres.get_db(),
        email_verification_service,
        user_session_management_service: UserSessionManagementServiceImpl::new(
            realm.clone(),
            user.clone(),
            user_session.clone(),
            policy.clone(),
            token_revocation.clone(),
        ),
        account_chooser_service:
            crate::domain::device_session::services::AccountChooserServiceImpl::new(
                device_session.clone(),
                user_session.clone(),
                user.clone(),
                realm.clone(),
                session_resumption,
            ),
        security_event_repository: security_event.clone(),
    };

    tokio::spawn(expire_previous_client_secrets_task(
        app.client_service.clone(),
        CLIENT_SECRET_EXPIRY_PERIOD,
    ));

    Ok(app)
}

#[cfg(test)]
mod tests {
    use crate::domain::authentication::entities::AuthProtocol;
    use crate::domain::common::PasswordHashingCost;
    use std::env;

    use sqlx::Executor;
    use uuid::Uuid;

    use crate::{
        application::create_service,
        domain::{
            authentication::value_objects::Identity,
            client::{
                entities::{ClientType, CreateClientInput},
                ports::ClientService,
            },
            common::FerriskeyConfig,
            common::entities::StartupConfig,
            common::ports::CoreService,
            realm::entities::Realm,
            realm::ports::{RealmRepository, RealmService},
            role::{
                entities::permission::Permissions, ports::RoleRepository,
                value_objects::CreateRoleRequest,
            },
            user::{
                entities::User,
                ports::{UserRepository, UserRoleRepository},
                value_objects::CreateUserRequest,
            },
        },
    };

    fn env_or(key: &str, default: &str) -> String {
        env::var(key).unwrap_or_else(|_| default.to_string())
    }

    fn env_u16_or(key: &str, default: u16) -> u16 {
        env::var(key)
            .ok()
            .and_then(|v| v.parse::<u16>().ok())
            .unwrap_or(default)
    }

    #[tokio::test]
    #[ignore]
    async fn creates_client_with_realm_default_scopes_assigned() {
        let db_host = env_or("DATABASE_HOST", "localhost");
        let db_port = env_u16_or("DATABASE_PORT", 5432);
        let db_name = env_or("DATABASE_NAME", "ferriskey");
        let db_user = env_or("DATABASE_USER", "ferriskey");
        let db_password = env_or("DATABASE_PASSWORD", "ferriskey");

        let schema = format!("test_schema_{}", Uuid::new_v4().simple());

        let admin_url = format!(
            "postgres://{}:{}@{}:{}/{}",
            db_user, db_password, db_host, db_port, db_name
        );

        let admin_pool = sqlx::PgPool::connect(&admin_url)
            .await
            .expect("connect admin pool");

        admin_pool
            .execute(sqlx::query(sqlx::AssertSqlSafe(format!(
                "CREATE SCHEMA IF NOT EXISTS \"{}\"",
                schema
            ))))
            .await
            .expect("create schema");

        let schema_url = format!(
            "postgres://{}:{}@{}:{}/{}?options=-c search_path={}",
            db_user,
            db_password,
            db_host,
            db_port,
            db_name,
            urlencoding::encode(&schema)
        );

        let pool = sqlx::PgPool::connect(&schema_url)
            .await
            .expect("connect schema pool");

        sqlx::migrate!("./migrations")
            .run(&pool)
            .await
            .expect("run migrations");

        let app = create_service(FerriskeyConfig {
            webhook_allow_private_endpoints: false,
            client_metadata_allow_private_endpoints: false,
            revocation_allow_private_endpoints: false,
            config_cache_ttl_seconds: 0,
            password_hashing: PasswordHashingCost::default(),
            refresh_token_format: Default::default(),
            refresh_token_commit: Default::default(),
            database: crate::domain::common::DatabaseConfig {
                host: db_host,
                port: db_port,
                username: db_user,
                password: db_password,
                name: db_name,
                schema: schema.clone(),
                max_connections: 100,
                min_connections: 5,
                statement_timeout: None,
            },
            webapp_url: "http://localhost:5555".to_string(),
        })
        .await
        .expect("create service");

        let realm_name = format!("realm-{}", Uuid::new_v4().simple());
        let realm = app
            .realm_service
            .realm_repository
            .create_realm(realm_name.clone(), None)
            .await
            .expect("create realm");

        use ferriskey_domain::client::ports::ClientRepository;
        app.client_service
            .client_repository
            .create_client(
                ferriskey_domain::client::value_objects::CreateClientRequest {
                    id: None,
                    client_id: "ferriskey-account".to_string(),
                    client_type: ferriskey_domain::client::entities::ClientType::Public,
                    direct_access_grants_enabled: false,
                    oauth_device_code_grant_enabled: false,
                    token_exchange_enabled: false,
                    enabled: true,
                    name: "ferriskey-account".to_string(),
                    protocol:
                        ferriskey_domain::authentication::entities::AuthProtocol::OpenIdConnect,
                    public_client: true,
                    realm_id: realm.id,
                    secret: None,
                    service_account_enabled: false,
                    require_pkce: false,
                    consent_required: false,
                    registration_source:
                        ferriskey_domain::client::entities::ClientRegistrationSource::Admin,
                    auth: ferriskey_domain::client::entities::auth_method::ClientAuthSettings::default_for(true),
                    tls_client_certificate_bound_access_tokens: false,
                },
            )
            .await
            .expect("create account client");

        app.seed_default_scopes(realm.id)
            .await
            .expect("seed default scopes");

        let role = app
            .realm_service
            .role_repository
            .create(CreateRoleRequest {
                client_id: None,
                description: None,
                name: "test-manage-clients".to_string(),
                permissions: vec![Permissions::ManageClients.name()],
                realm_id: realm.id,
            })
            .await
            .expect("create role");

        let user = app
            .realm_service
            .user_repository
            .create_user(CreateUserRequest {
                id: None,
                realm_id: realm.id,
                client_id: None,
                username: "test-user".to_string(),
                firstname: Some("Test".to_string()),
                lastname: Some("User".to_string()),
                email: Some("test-user@example.com".to_string()),
                email_verified: true,
                enabled: true,
            })
            .await
            .expect("create user");

        app.realm_service
            .user_role_repository
            .assign_role(user.id, role.id)
            .await
            .expect("assign role");

        let identity = Identity::User(User {
            realm: Some(Realm {
                id: realm.id,
                name: realm.name.clone(),
                display_name: realm.display_name.clone(),
                settings: None,
                created_at: realm.created_at,
                updated_at: realm.updated_at,
            }),
            ..user.clone()
        });

        let client = app
            .create_client(
                identity,
                CreateClientInput {
                    id: None,
                    client_id: format!("client-{}", Uuid::new_v4().simple()),
                    client_type: ClientType::Public,
                    public_client: true,
                    secret: None,
                    realm_name: realm_name.clone(),
                    enabled: true,
                    name: "Test Client".to_string(),
                    protocol: AuthProtocol::OpenIdConnect,
                    service_account_enabled: false,
                    service_account_user_id: None,
                    direct_access_grants_enabled: false,
                    oauth_device_code_grant_enabled: false,
                    token_exchange_enabled: false,
                    consent_required: false,
                    require_pkce: false,
                    token_endpoint_auth_method: None,
                    jwks: None,
                    jwks_uri: None,
                    certificate_subject: None,
                    tls_client_certificate_bound_access_tokens: false,
                },
            )
            .await
            .expect("create client");

        let default_scopes: Vec<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM client_scopes WHERE realm_id = $1 AND default_scope_type = 'DEFAULT'",
        )
        .bind::<Uuid>(realm.id.into())
        .fetch_all(&pool)
        .await
        .expect("fetch default scopes");

        assert!(!default_scopes.is_empty());

        for (scope_id,) in default_scopes {
            let row: (i64,) = sqlx::query_as(
                "SELECT COUNT(*) FROM client_scope_mappings WHERE client_id = $1 AND client_scope_id = $2 AND default_scope_type = 'DEFAULT'",
            )
            .bind(client.id)
            .bind(scope_id)
            .fetch_one(&pool)
            .await
            .expect("count mapping");

            assert_eq!(row.0, 1);
        }

        let optional_count: (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM client_scope_mappings m JOIN client_scopes s ON s.id = m.client_scope_id WHERE m.client_id = $1 AND s.realm_id = $2 AND s.default_scope_type != 'DEFAULT'",
        )
        .bind(client.id)
        .bind::<Uuid>(realm.id.into())
        .fetch_one(&pool)
        .await
        .expect("count optional mappings");

        assert_eq!(optional_count.0, 0);

        admin_pool
            .execute(sqlx::query(sqlx::AssertSqlSafe(format!(
                "DROP SCHEMA IF EXISTS \"{}\" CASCADE",
                schema
            ))))
            .await
            .expect("drop schema");
    }

    #[tokio::test]
    #[ignore]
    async fn seeding_twice_keeps_one_admin_password_and_does_not_rotate_it() {
        let db_host = env_or("DATABASE_HOST", "localhost");
        let db_port = env_u16_or("DATABASE_PORT", 5432);
        let db_name = env_or("DATABASE_NAME", "ferriskey");
        let db_user = env_or("DATABASE_USER", "ferriskey");
        let db_password = env_or("DATABASE_PASSWORD", "ferriskey");

        let schema = format!("seed_idempotence_{}", Uuid::new_v4().simple());

        let admin_url = format!(
            "postgres://{}:{}@{}:{}/{}",
            db_user, db_password, db_host, db_port, db_name
        );
        let admin_pool = sqlx::PgPool::connect(&admin_url)
            .await
            .expect("connect admin pool");
        admin_pool
            .execute(sqlx::query(sqlx::AssertSqlSafe(format!(
                "CREATE SCHEMA IF NOT EXISTS \"{}\"",
                schema
            ))))
            .await
            .expect("create schema");

        let schema_url = format!(
            "postgres://{}:{}@{}:{}/{}?options=-c search_path={}",
            db_user,
            db_password,
            db_host,
            db_port,
            db_name,
            urlencoding::encode(&schema)
        );
        let pool = sqlx::PgPool::connect(&schema_url)
            .await
            .expect("connect schema pool");
        sqlx::migrate!("./migrations")
            .run(&pool)
            .await
            .expect("run migrations");

        let app = create_service(FerriskeyConfig {
            webhook_allow_private_endpoints: false,
            client_metadata_allow_private_endpoints: false,
            revocation_allow_private_endpoints: false,
            config_cache_ttl_seconds: 0,
            password_hashing: PasswordHashingCost::default(),
            refresh_token_format: Default::default(),
            refresh_token_commit: Default::default(),
            database: crate::domain::common::DatabaseConfig {
                host: db_host,
                port: db_port,
                username: db_user,
                password: db_password,
                name: db_name,
                schema: schema.clone(),
                max_connections: 100,
                min_connections: 5,
                statement_timeout: None,
            },
            webapp_url: "http://localhost:5555".to_string(),
        })
        .await
        .expect("create service");

        let realm_name = format!("realm-{}", Uuid::new_v4().simple());
        let startup = || StartupConfig {
            webapp_url: "http://localhost:5555".to_string(),
            master_realm_name: realm_name.clone(),
            admin_username: "admin".to_string(),
            admin_password: "admin".to_string(),
            admin_email: "admin@test.local".to_string(),
            default_client_id: "ferriskey-admin".to_string(),
        };

        app.initialize_application(startup())
            .await
            .expect("first seeding");

        let after_first: (uuid::Uuid, String) = sqlx::query_as(
            "SELECT c.id, c.secret_data FROM credentials c \
             JOIN users u ON u.id = c.user_id \
             WHERE u.username = 'admin' AND c.credential_type = 'password'",
        )
        .fetch_one(&pool)
        .await
        .expect("exactly one password credential after the first seeding");

        app.initialize_application(startup())
            .await
            .expect("second seeding");

        let after_second: Vec<(uuid::Uuid, String)> = sqlx::query_as(
            "SELECT c.id, c.secret_data FROM credentials c \
             JOIN users u ON u.id = c.user_id \
             WHERE u.username = 'admin' AND c.credential_type = 'password'",
        )
        .fetch_all(&pool)
        .await
        .expect("query password credentials");

        assert_eq!(
            after_second.len(),
            1,
            "seeding a second time must not add a password credential"
        );
        assert_eq!(
            after_second[0], after_first,
            "seeding a second time must leave the stored password untouched"
        );

        admin_pool
            .execute(sqlx::query(sqlx::AssertSqlSafe(format!(
                "DROP SCHEMA IF EXISTS \"{}\" CASCADE",
                schema
            ))))
            .await
            .expect("drop schema");
    }
}
