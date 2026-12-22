use std::collections::HashMap;
use std::sync::Arc;

use chrono::Utc;
use uuid::Uuid;

use ferriskey_compass::recorder::FlowRecorder;
use ferriskey_domain::client::certificate_rules::{CertificateRules, CertificateUse};
use ferriskey_migrate::{entities::MigrationReport, error::MigrationError};
use sea_orm::DatabaseConnection;

use crate::domain::authentication::client_authentication::{
    ClientCredential, ClientGrant, ClientPresentation, authenticate_client, token_binding,
};
use crate::domain::authentication::entities::{AuthInput, AuthenticationError};
use crate::domain::authentication::pushed_authorization::entities::{
    AuthorizationParameters, PushAuthorizationRequestInput, PushedAuthorizationResponse,
};
use crate::domain::certificate::ClientCertificate;
use crate::domain::client::entities::Client;
use crate::domain::jwt::entities::{Jwt, JwtClaim, RefreshTokenExchangeContext};
use crate::domain::realm::entities::{RealmId, RealmScope};
use crate::domain::user::entities::User;

use crate::{
    application::migrate::{build_runner, context::MigrationContext},
    domain::{
        abyss::{
            BrokerServiceImpl, IdentityProviderMapperServiceImpl, IdentityProviderServiceImpl,
        },
        aegis::services::{
            ClientScopeServiceImpl, ProtocolMapperServiceImpl, ScopeMappingServiceImpl,
        },
        authentication::{
            device_flow::{
                error::DeviceFlowError,
                ports::{DeviceFlowService, DeviceTokenIssuer},
                services::DeviceFlowServiceImpl,
                value_objects::{
                    DeviceVerificationPreview, InitiateDeviceFlowInput, InitiateDeviceFlowOutput,
                    InitiateDeviceFlowParams, PollDeviceTokenParams,
                },
            },
            entities::{ExchangeTokenInput, JwtToken},
            ports::AuthService,
            services::AuthServiceImpl,
            token_exchange::{
                SubjectTokenIssuer, TokenExchangeError, TokenExchangeInput, TokenExchangeOutput,
                TokenExchangeParams, TokenExchangeService, TokenExchangeServiceImpl,
            },
            value_objects::{
                EvaluateClientScopesInput, EvaluateClientScopesRequest, EvaluateClientScopesResult,
                GenerateTokensForUserInput, Identity,
            },
        },
        certificate::trust_anchor_services::TrustAnchorServiceImpl,
        client::{
            entities::GetClientInput,
            ports::{ClientRepository, ClientService},
            services::ClientServiceImpl,
            token_exchange_policy_services::TokenExchangePolicyServiceImpl,
        },
        common::pagination::{Page, PageRequest},
        common::{
            entities::{InitializationResult, StartupConfig, app_errors::CoreError},
            ports::CoreService,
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
        password_policy::{
            entity::{PasswordPolicy, UpdatePasswordPolicy},
            service::PasswordPolicyService,
        },
        portal_layouts::services::PortalLayoutsServiceImpl,
        portal_theme::services::PortalThemeServiceImpl,
        realm::{
            resource_owner_services::ResourceOwnerServiceImpl,
            services::{MailServiceImpl, RealmServiceImpl},
            signing_key_services::SigningKeyServiceImpl,
        },
        role::services::RoleServiceImpl,
        saml::services::SamlServiceImpl,
        seawatch::{
            entities::{EventStatus, SecurityEvent, SecurityEventType},
            ports::SecurityEventRepository,
            services::SecurityEventServiceImpl,
        },
        session::{
            entities::{SessionFilter, SessionSortField, UserSession},
            ports::UserSessionManagementService,
            services::UserSessionManagementServiceImpl,
        },
        trident::services::TridentServiceImpl,
        user::services::UserServiceImpl,
        webhook::services::WebhookServiceImpl,
    },
    infrastructure::migrate::repository::PostgresMigrationRepository,
    infrastructure::{
        abyss::federation::repository::FederationRepositoryImpl,
        account_security::repositories::{
            elevation_repository::PostgresElevationRepository,
            passkey_registration_repository::PostgresPasskeyRegistrationRepository,
        },
        aegis::repositories::{
            client_scope_postgres_repository::PostgresClientScopeRepository,
            protocol_mapper_postgres_repository::PostgresProtocolMapperRepository,
            scope_mapping_postgres_repository::PostgresScopeMappingRepository,
        },
        certificate::PostgresTrustAnchorRepository,
        client::repositories::{
            client_postgres_repository::PostgresClientRepository,
            post_logout_redirect_uri_postgres_repository::PostgresPostLogoutRedirectUriRepository,
            redirect_uri_postgres_repository::PostgresRedirectUriRepository,
            saml_postgres_repository::PostgresClientSamlRepository,
            token_exchange_policy_postgres_repository::PostgresTokenExchangePolicyRepository,
            web_origin_postgres_repository::PostgresWebOriginRepository,
        },
        compass::repositories::{PostgresCompassFlowRepository, PostgresCompassFlowStepRepository},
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
        login_mail::PostgresLoginMailOutbox,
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
            auth_session_repository::PostgresAuthSessionRepository,
            credential_repository::PostgresCredentialRepository,
            device_auth_repository::PostgresDeviceAuthRepository,
            email_verification_token_repository::PostgresEmailVerificationTokenRepository,
            keystore_repository::PostgresKeyStoreRepository,
            login_action_token_repository::PostgresLoginActionTokenRepository,
            magic_link_repository::PostgresMagicLinkRepository,
            password_hasher::PasswordHasherRepository,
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
    },
};

use crate::infrastructure::aegis::cache::{
    CachedClientScopeRepository, CachedProtocolMapperRepository, CachedScopeMappingRepository,
};
use crate::infrastructure::client::cache::CachedClientRepository;
use crate::infrastructure::realm::cache::CachedRealmRepository;
use crate::infrastructure::token_state::{
    CachedAccessTokenRepository, CachedGroupTokenRepository, CachedOrganizationAttributeRepository,
    CachedOrganizationMemberRepository, CachedOrganizationRepository,
    CachedUserAttributeRepository, CachedUserRepository, CachedUserRoleRepository,
    CachedUserSessionRepository, InvalidatingClientRepository, InvalidatingGroupMemberRepository,
    InvalidatingGroupRepository, InvalidatingGroupRoleRepository,
    InvalidatingOrganizationMemberRoleRepository, InvalidatingRealmRepository,
    InvalidatingRoleRepository, InvalidatingUserRequiredActionRepository,
};

type RealmRepo = InvalidatingRealmRepository<CachedRealmRepository<PostgresRealmRepository>>;
type ClientRepo = InvalidatingClientRepository<CachedClientRepository<PostgresClientRepository>>;
type UserRepo = CachedUserRepository<PostgresUserRepository>;
type UserRoleRepo = CachedUserRoleRepository<PostgresUserRoleRepository>;
type SecurityEventRepo = PostgresSecurityEventRepository;
type CredentialRepo = PostgresCredentialRepository;
type WebhookRepo = PostgresWebhookRepository;
type WebhookDeliveryRepo = PostgresWebhookDeliveryRepository;
type RedirectUriRepo = PostgresRedirectUriRepository;
type PostLogoutRedirectUriRepo = PostgresPostLogoutRedirectUriRepository;
type WebOriginRepo = PostgresWebOriginRepository;
type TokenExchangePolicyRepo = PostgresTokenExchangePolicyRepository;
type ClientSamlRepo = PostgresClientSamlRepository;
type ResourceOwnerRepo = PostgresResourceOwnerRepository;

type ApplicationSamlService = SamlServiceImpl<
    RealmRepo,
    ClientRepo,
    ClientSamlRepo,
    UserRepo,
    UserAttributeRepo,
    AuthSessionRepo,
    KeystoreRepo,
>;

type ApplicationClientService = ClientServiceImpl<
    RealmRepo,
    UserRepo,
    ClientRepo,
    UserRoleRepo,
    WebhookRepo,
    RedirectUriRepo,
    PostLogoutRedirectUriRepo,
    WebOriginRepo,
    ClientSamlRepo,
    RoleRepo,
    SecurityEventRepo,
    ClientScopeRepo,
    ScopeMappingRepo,
>;

type AuthzRepo = crate::infrastructure::authz::repository::PostgresAuthzRepository;

pub(crate) type ApplicationAuthzManagementService =
    ferriskey_authz::tenant::services::AuthzManagementServiceImpl<
        RealmRepo,
        PolicyImpl,
        AuthzRepo,
        AuthzRepo,
        AuthzRepo,
        AuthzRepo,
    >;

pub(crate) type ApplicationEvaluationService =
    ferriskey_authz::tenant::evaluation_service::EvaluationServiceImpl<
        RealmRepo,
        PolicyImpl,
        AuthzRepo,
        crate::infrastructure::authz::principal_slice::PostgresPrincipalSliceRepository,
        ferriskey_authz_cedar::CedarPolicyCompiler,
    >;

type ApplicationTokenExchangePolicyService = TokenExchangePolicyServiceImpl<
    RealmRepo,
    UserRepo,
    ClientRepo,
    UserRoleRepo,
    TokenExchangePolicyRepo,
>;
type RoleRepo = InvalidatingRoleRepository<PostgresRoleRepository>;
type HealthCheckRepo = PostgresHealthCheckRepository;
type RecoveryCodeRepo = RandBytesRecoveryCodeRepository<10, PasswordHasherRepository>;
type AuthSessionRepo = PostgresAuthSessionRepository;
type HasherRepo = PasswordHasherRepository;
type UserRequiredActionRepo =
    InvalidatingUserRequiredActionRepository<PostgresUserRequiredActionRepository>;
type OtpEnrollmentRepo = PostgresOtpEnrollmentRepository;
type ElevationRepo = PostgresElevationRepository;
type PasskeyRegistrationRepo = PostgresPasskeyRegistrationRepository;
type ApplicationOtherSessionsRevocation =
    crate::application::other_sessions_revocation::OtherSessionsRevocationAdapter<
        AccessTokenRepo,
        RefreshTokenRepo,
        UserSessionRepo,
    >;
type UserAttributeRepo = CachedUserAttributeRepository<PostgresUserAttributeRepository>;
type KeystoreRepo = PostgresKeyStoreRepository;
type RealmArchiveRepo =
    crate::infrastructure::realm_transfer::postgres_archive::PostgresRealmArchiveRepository;
type RefreshTokenRepo = PostgresRefreshTokenRepository;
type AccessTokenRepo = CachedAccessTokenRepository<PostgresAccessTokenRepository>;
type IdentityProviderRepo = PostgresIdentityProviderRepository;
type FederationRepo = FederationRepositoryImpl;
type BrokerAuthSessionRepo = PostgresBrokerAuthSessionRepository;
type IdentityProviderLinkRepo = PostgresIdentityProviderLinkRepository;
type OAuthClientImpl = ReqwestOAuthClient;
type IdentityProviderMapperRepo =
    crate::infrastructure::token_state::InvalidatingIdentityProviderMapperRepository<
        PostgresIdentityProviderMapperRepository,
    >;
type TrustAnchorRepo = PostgresTrustAnchorRepository;
type ClientScopeRepo = CachedClientScopeRepository<PostgresClientScopeRepository>;
type ProtocolMapperRepo = CachedProtocolMapperRepository<PostgresProtocolMapperRepository>;
type ScopeMappingRepo = CachedScopeMappingRepository<PostgresScopeMappingRepository>;
type ConsentDecisionRepo =
    crate::infrastructure::consent::repositories::consent_decision_postgres_repository::PostgresConsentDecisionRepository;
type ApplicationConsentService = ferriskey_consent::ConsentServiceImpl<ConsentDecisionRepo>;
type MagicLinkRepo = PostgresMagicLinkRepository;
type CompassFlowRepo = PostgresCompassFlowRepository;
type CompassFlowStepRepo = PostgresCompassFlowStepRepository;
type SmtpConfigRepo = PostgresSmtpConfigRepository;
type EmailPortImpl = SmtpEmailPort;
type PasswordResetTokenRepo = PostgresPasswordResetTokenRepository;
type PasswordPolicyRepo = crate::infrastructure::repositories::password_policy_repository::PostgresPasswordPolicyRepository;
type EmailTemplateRepo = PostgresEmailTemplateRepository;
type MjmlRenderer = MjmlTemplateRenderer;
type PortalThemeRepo = PostgresPortalThemeRepository;
type PortalLayoutsRepo = PostgresPortalLayoutsRepository;
type OrganizationRepo = CachedOrganizationRepository<PostgresOrganizationRepository>;
type OrganizationAttributeRepo =
    CachedOrganizationAttributeRepository<PostgresOrganizationAttributeRepository>;
type OrganizationMemberRepo =
    CachedOrganizationMemberRepository<PostgresOrganizationMemberRepository>;
type OrganizationMemberRoleRepo =
    InvalidatingOrganizationMemberRoleRepository<PostgresOrganizationMemberRoleRepository>;
type GroupRepo = InvalidatingGroupRepository<PostgresGroupRepository>;
type GroupMemberRepo = InvalidatingGroupMemberRepository<PostgresGroupMemberRepository>;
type GroupRoleRepo = InvalidatingGroupRoleRepository<PostgresGroupRoleRepository>;
type GroupAttributeRepo = PostgresGroupAttributeRepository;
type GroupTokenRepo = CachedGroupTokenRepository<PostgresGroupTokenRepository>;
type EmailVerificationTokenRepo = PostgresEmailVerificationTokenRepository;
type UserSessionRepo = CachedUserSessionRepository<
    crate::infrastructure::backchannel_logout::NotifyingUserSessionRepository<
        PostgresUserSessionRepository,
        crate::infrastructure::backchannel_logout::PostgresSessionParticipantRepository,
        crate::infrastructure::backchannel_logout::BackchannelLogoutDispatcher,
    >,
>;

type PolicyImpl =
    crate::domain::common::policies::FerriskeyPolicy<UserRepo, ClientRepo, UserRoleRepo>;

pub(crate) type ApplicationTokenRevocation =
    crate::application::token_revocation::TokenRevocationAdapter<
        AccessTokenRepo,
        RefreshTokenRepo,
        UserSessionRepo,
    >;

type ApplicationUserSessionManagementService = UserSessionManagementServiceImpl<
    RealmRepo,
    UserRepo,
    UserSessionRepo,
    PolicyImpl,
    ApplicationTokenRevocation,
>;

type ApplicationUserService = UserServiceImpl<
    RealmRepo,
    UserRepo,
    ClientRepo,
    UserRoleRepo,
    CredentialRepo,
    HasherRepo,
    RoleRepo,
    UserRequiredActionRepo,
    WebhookRepo,
    SecurityEventRepo,
    UserAttributeRepo,
    PasswordPolicyRepo,
    ApplicationTokenRevocation,
>;

type ApplicationTridentService = TridentServiceImpl<
    CredentialRepo,
    RecoveryCodeRepo,
    AuthSessionRepo,
    HasherRepo,
    UserRequiredActionRepo,
    MagicLinkRepo,
    PostgresUserRepository,
    RealmRepo,
    PostgresLoginMailOutbox,
    PasswordResetTokenRepo,
    SecurityEventRepo,
    WebhookRepo,
    PasswordPolicyRepo,
    OtpEnrollmentRepo,
    UserRoleRepo,
    ApplicationTokenRevocation,
    ApplicationSsoSession,
    ElevationRepo,
    ApplicationAuthService,
>;

type ApplicationAccountChooserService =
    crate::domain::device_session::services::AccountChooserServiceImpl<
        DeviceSessionRepo,
        UserSessionRepo,
        UserRepo,
        RealmRepo,
        crate::application::account_chooser::SessionResumptionAdapter,
    >;

type DeviceSessionRepo =
    crate::infrastructure::repositories::device_session_repository::PostgresDeviceSessionRepository;

type ApplicationSsoSession = crate::application::sso_session::SsoSessionAdapter<
    UserSessionRepo,
    SecurityEventRepo,
    RealmRepo,
    ClientRepo,
>;

type ApplicationAccountSecurityService =
    crate::domain::account_security::services::AccountSecurityServiceImpl<
        CredentialRepo,
        HasherRepo,
        PostgresUserRepository,
        RealmRepo,
        PasswordPolicyRepo,
        OtpEnrollmentRepo,
        UserRoleRepo,
        ElevationRepo,
        ApplicationOtherSessionsRevocation,
        UserRequiredActionRepo,
        PasskeyRegistrationRepo,
        SecurityEventRepo,
    >;

type MaintenanceWhitelistRepo = crate::infrastructure::maintenance::repositories::maintenance_whitelist_repository::PostgresMaintenanceWhitelistRepository;
type RealmMaintenanceWhitelistRepo = crate::infrastructure::maintenance::repositories::realm_maintenance_whitelist_repository::PostgresRealmMaintenanceWhitelistRepository;
type ApplicationEmailVerificationService = EmailVerificationServiceImpl<
    EmailVerificationTokenRepo,
    UserRepo,
    RealmRepo,
    UserRequiredActionRepo,
    EmailPortImpl,
    SmtpConfigRepo,
    EmailTemplateRepo,
    MjmlRenderer,
    WebhookRepo,
    SecurityEventRepo,
>;

type ApplicationMaintenanceService = MaintenanceServiceImpl<
    RealmRepo,
    UserRepo,
    ClientRepo,
    UserRoleRepo,
    WebhookRepo,
    SecurityEventRepo,
    MaintenanceWhitelistRepo,
    RealmMaintenanceWhitelistRepo,
>;

pub(crate) type ApplicationPushedAuthorizationService =
    crate::domain::authentication::pushed_authorization::services::PushedAuthorizationServiceImpl<
        crate::infrastructure::pushed_authorization::PostgresPushedAuthorizationRequestRepository,
    >;

pub(crate) type ApplicationClientAssertionVerifier =
    crate::domain::authentication::client_assertion::services::ClientAssertionVerifierImpl<
        crate::infrastructure::client_assertion::CachedClientJwksFetcher,
        crate::infrastructure::client_assertion::PostgresClientAssertionReplayStore,
        TrustAnchorRepo,
        crate::infrastructure::certificate::webpki_validator::WebpkiTrustValidator<
            crate::infrastructure::certificate::revocation::transport::ReqwestRevocationTransport,
        >,
    >;

type ApplicationClientMetadataFetcher =
    crate::infrastructure::client_metadata::CachedClientMetadataFetcher<
        crate::infrastructure::client_metadata::ReqwestClientMetadataFetcher,
    >;

pub(crate) type ApplicationClientMetadataResolver =
    crate::domain::client_metadata::services::ClientMetadataResolverImpl<
        ApplicationClientMetadataFetcher,
        ClientRepo,
        RedirectUriRepo,
        ClientScopeRepo,
        ScopeMappingRepo,
    >;

type ApplicationClientRegistrationService =
    crate::domain::client_registration::services::ClientRegistrationServiceImpl<
        RealmRepo,
        ClientRepo,
        RedirectUriRepo,
        ClientScopeRepo,
        ScopeMappingRepo,
    >;

pub(crate) type ApplicationAuthService = AuthServiceImpl<
    RealmRepo,
    ClientRepo,
    RedirectUriRepo,
    PostLogoutRedirectUriRepo,
    UserRepo,
    UserRoleRepo,
    CredentialRepo,
    HasherRepo,
    AuthSessionRepo,
    KeystoreRepo,
    RefreshTokenRepo,
    AccessTokenRepo,
    FederationRepo,
    ScopeMappingRepo,
    ProtocolMapperRepo,
    OrganizationMemberRepo,
    OrganizationRepo,
    OrganizationAttributeRepo,
    GroupTokenRepo,
    UserRequiredActionRepo,
    MaintenanceWhitelistRepo,
    RealmMaintenanceWhitelistRepo,
    UserAttributeRepo,
    ApplicationEmailVerificationService,
    WebhookRepo,
    SecurityEventRepo,
    UserSessionRepo,
    LoginActionTokenRepo,
    ConsentDecisionRepo,
    ApplicationClientMetadataResolver,
    ApplicationClientAssertionVerifier,
    TokenExchangePolicyRepo,
>;

type LoginActionTokenRepo = PostgresLoginActionTokenRepository;

type DeviceAuthRepo = PostgresDeviceAuthRepository;

/// The auth service is the concrete token issuer for the device flow: an
/// approved session mints tokens through its existing issuance path.
impl DeviceTokenIssuer for ApplicationAuthService {
    async fn issue_tokens_for_user(
        &self,
        input: GenerateTokensForUserInput,
    ) -> Result<JwtToken, CoreError> {
        self.generate_tokens_for_user(input).await
    }
}

type ApplicationDeviceFlowService =
    DeviceFlowServiceImpl<DeviceAuthRepo, WebhookRepo, ApplicationAuthService>;

/// The auth service verifies subject tokens and signs exchanged ones, so the
/// exchange reuses the realm keys and access token store every grant uses.
impl SubjectTokenIssuer for ApplicationAuthService {
    async fn verify_subject_token(
        &self,
        token: String,
        realm_id: RealmId,
    ) -> Result<JwtClaim, CoreError> {
        AuthServiceImpl::verify_subject_token(self, token, realm_id).await
    }

    async fn mapped_claims(
        &self,
        realm: RealmScope,
        user: User,
        client: Client,
        scope: Option<String>,
    ) -> Result<HashMap<String, serde_json::Value>, CoreError> {
        self.exchange_mapped_claims(&realm, &user, &client, scope)
            .await
    }

    async fn issue_access_token(
        &self,
        realm_id: RealmId,
        claims: JwtClaim,
    ) -> Result<Jwt, CoreError> {
        AuthServiceImpl::issue_access_token(self, realm_id, claims).await
    }

    async fn verify_active_session(
        &self,
        realm_id: RealmId,
        session_id: Uuid,
        user_id: Uuid,
    ) -> Result<chrono::DateTime<chrono::Utc>, CoreError> {
        AuthServiceImpl::verify_active_session(self, realm_id, session_id, user_id).await
    }

    async fn issue_exchanged_refresh_token(
        &self,
        realm_id: RealmId,
        claims: JwtClaim,
        session_id: Uuid,
        lifetime: i64,
        exchange_context: RefreshTokenExchangeContext,
    ) -> Result<Jwt, CoreError> {
        AuthServiceImpl::issue_exchanged_refresh_token(
            self,
            realm_id,
            claims,
            session_id,
            lifetime,
            exchange_context,
        )
        .await
    }
}

type ApplicationTokenExchangeService = TokenExchangeServiceImpl<
    ClientRepo,
    UserRepo,
    TokenExchangePolicyRepo,
    SecurityEventRepo,
    ApplicationAuthService,
    RealmRepo,
    ResourceOwnerRepo,
    ApplicationClientAssertionVerifier,
>;

type ApplicationBrokerService = BrokerServiceImpl<
    RealmRepo,
    IdentityProviderRepo,
    BrokerAuthSessionRepo,
    IdentityProviderLinkRepo,
    ClientRepo,
    RedirectUriRepo,
    UserRepo,
    AuthSessionRepo,
    OAuthClientImpl,
    ApplicationAuthService,
    ApplicationSsoSession,
    IdentityProviderMapperRepo,
    SecurityEventRepo,
>;

#[derive(Clone, Debug)]
pub struct ApplicationService {
    pub(crate) security_event_service:
        SecurityEventServiceImpl<RealmRepo, UserRepo, ClientRepo, UserRoleRepo, SecurityEventRepo>,
    pub(crate) consent_service: std::sync::Arc<ApplicationConsentService>,
    pub(crate) client_registration_service: std::sync::Arc<ApplicationClientRegistrationService>,
    pub(crate) credential_service:
        CredentialServiceImpl<RealmRepo, UserRepo, CredentialRepo, PolicyImpl>,
    pub(crate) client_service: ApplicationClientService,
    pub(crate) token_exchange_policy_service: ApplicationTokenExchangePolicyService,
    pub(crate) authz_management_service: ApplicationAuthzManagementService,
    pub(crate) authz_evaluation_service: std::sync::Arc<ApplicationEvaluationService>,
    pub(crate) saml_service: ApplicationSamlService,
    pub(crate) realm_service: RealmServiceImpl<
        RealmRepo,
        UserRepo,
        ClientRepo,
        UserRoleRepo,
        RoleRepo,
        WebhookRepo,
        IdentityProviderRepo,
        ClientScopeRepo,
        ProtocolMapperRepo,
        ScopeMappingRepo,
        RedirectUriRepo,
        SecurityEventRepo,
    >,
    pub(crate) resource_owner_service:
        ResourceOwnerServiceImpl<RealmRepo, ClientRepo, ResourceOwnerRepo, UserRepo, UserRoleRepo>,
    pub(crate) signing_key_service: SigningKeyServiceImpl<
        RealmRepo,
        ClientRepo,
        KeystoreRepo,
        SecurityEventRepo,
        UserRepo,
        UserRoleRepo,
    >,
    pub(crate) realm_transfer_service:
        crate::domain::realm_transfer::services::RealmTransferServiceImpl<
            RealmRepo,
            ClientRepo,
            RoleRepo,
            UserRepo,
            UserRoleRepo,
            SecurityEventRepo,
            RealmArchiveRepo,
            KeystoreRepo,
        >,
    pub(crate) mail_service:
        MailServiceImpl<RealmRepo, UserRepo, ClientRepo, UserRoleRepo, SmtpConfigRepo>,
    pub(crate) role_service: RoleServiceImpl<
        RealmRepo,
        UserRepo,
        ClientRepo,
        UserRoleRepo,
        RoleRepo,
        SecurityEventRepo,
        WebhookRepo,
    >,
    pub(crate) trident_service: ApplicationTridentService,
    pub(crate) account_security_service: ApplicationAccountSecurityService,
    pub(crate) user_service: ApplicationUserService,
    pub(crate) health_service: HealthServiceImpl<HealthCheckRepo>,
    pub(crate) webhook_service: WebhookServiceImpl<
        RealmRepo,
        UserRepo,
        ClientRepo,
        UserRoleRepo,
        WebhookRepo,
        WebhookDeliveryRepo,
    >,

    pub(crate) maintenance_service: ApplicationMaintenanceService,
    pub(crate) auth_service: ApplicationAuthService,
    pub(crate) device_flow_service: ApplicationDeviceFlowService,
    pub(crate) token_exchange_service: ApplicationTokenExchangeService,
    pub(crate) client_assertion_verifier: std::sync::Arc<ApplicationClientAssertionVerifier>,
    pub(crate) pushed_authorization_service: ApplicationPushedAuthorizationService,
    pub(crate) core_service: CoreServiceImpl<
        RealmRepo,
        KeystoreRepo,
        ClientRepo,
        UserRepo,
        RoleRepo,
        UserRoleRepo,
        HasherRepo,
        CredentialRepo,
        RedirectUriRepo,
    >,
    pub(crate) identity_provider_service: IdentityProviderServiceImpl<
        IdentityProviderRepo,
        PolicyImpl,
        RealmRepo,
        UserRepo,
        IdentityProviderLinkRepo,
        SecurityEventRepo,
    >,
    pub(crate) trust_anchor_service:
        TrustAnchorServiceImpl<TrustAnchorRepo, PolicyImpl, RealmRepo, SecurityEventRepo>,
    pub(crate) identity_provider_mapper_service: IdentityProviderMapperServiceImpl<
        IdentityProviderMapperRepo,
        IdentityProviderRepo,
        PolicyImpl,
        RealmRepo,
        RoleRepo,
        OrganizationRepo,
        GroupRepo,
        GroupRoleRepo,
        SecurityEventRepo,
    >,
    pub(crate) federation_service:
        crate::domain::abyss::federation::services::FederationServiceImpl<
            RealmRepo,
            FederationRepo,
            PolicyImpl,
            UserRepo,
            CredentialRepo,
        >,
    pub(crate) broker_service: ApplicationBrokerService,
    pub(crate) client_scope_service: ClientScopeServiceImpl<
        RealmRepo,
        UserRepo,
        ClientRepo,
        UserRoleRepo,
        ClientScopeRepo,
        ProtocolMapperRepo,
    >,
    pub(crate) protocol_mapper_service: ProtocolMapperServiceImpl<
        RealmRepo,
        UserRepo,
        ClientRepo,
        UserRoleRepo,
        ClientScopeRepo,
        ProtocolMapperRepo,
    >,
    pub(crate) scope_mapping_service: ScopeMappingServiceImpl<
        RealmRepo,
        UserRepo,
        ClientRepo,
        UserRoleRepo,
        ClientScopeRepo,
        ScopeMappingRepo,
    >,
    pub(crate) compass_service: CompassServiceImpl<
        RealmRepo,
        UserRepo,
        ClientRepo,
        UserRoleRepo,
        CompassFlowRepo,
        CompassFlowStepRepo,
    >,
    pub(crate) email_template_service: EmailTemplateServiceImpl<
        RealmRepo,
        UserRepo,
        ClientRepo,
        UserRoleRepo,
        EmailTemplateRepo,
        MjmlRenderer,
    >,
    #[allow(dead_code)]
    pub(crate) portal_theme_service:
        PortalThemeServiceImpl<RealmRepo, UserRepo, ClientRepo, UserRoleRepo, PortalThemeRepo>,
    #[allow(dead_code)]
    pub(crate) portal_layouts_service:
        PortalLayoutsServiceImpl<RealmRepo, UserRepo, ClientRepo, UserRoleRepo, PortalLayoutsRepo>,
    pub(crate) password_policy_service:
        PasswordPolicyService<PasswordPolicyRepo, UserRepo, ClientRepo, UserRoleRepo>,
    pub(crate) organization_service: OrganizationServiceImpl<
        RealmRepo,
        UserRepo,
        ClientRepo,
        UserRoleRepo,
        OrganizationRepo,
        OrganizationAttributeRepo,
        OrganizationMemberRepo,
    >,
    pub(crate) group_service: GroupServiceImpl<
        RealmRepo,
        UserRepo,
        ClientRepo,
        UserRoleRepo,
        RoleRepo,
        OrganizationRepo,
        GroupRepo,
        GroupMemberRepo,
        GroupRoleRepo,
        GroupAttributeRepo,
    >,
    pub(crate) organization_member_role_service: OrganizationMemberRoleServiceImpl<
        RealmRepo,
        UserRepo,
        ClientRepo,
        UserRoleRepo,
        RoleRepo,
        OrganizationRepo,
        OrganizationMemberRepo,
        OrganizationMemberRoleRepo,
    >,
    #[allow(dead_code)]
    pub(crate) flow_recorder: FlowRecorder,
    pub(crate) db: DatabaseConnection,
    pub email_verification_service: ApplicationEmailVerificationService,
    pub(crate) user_session_management_service: ApplicationUserSessionManagementService,
    pub(crate) account_chooser_service: ApplicationAccountChooserService,
    /// Held directly so facade methods that are not backed by a single domain
    /// service (session revocation) can still write to the audit trail.
    pub(crate) security_event_repository: Arc<SecurityEventRepo>,
}

impl crate::domain::device_session::ports::AccountChooserService for ApplicationService {
    async fn attach_session_to_device(
        &self,
        device_token: Option<&str>,
        scope: &RealmScope,
        user_session_id: uuid::Uuid,
    ) -> Result<crate::domain::device_session::entities::DeviceAttachment, CoreError> {
        self.account_chooser_service
            .attach_session_to_device(device_token, scope, user_session_id)
            .await
    }

    async fn device_session_id(
        &self,
        device_token: Option<&str>,
        scope: &RealmScope,
    ) -> Result<Option<uuid::Uuid>, CoreError> {
        self.account_chooser_service
            .device_session_id(device_token, scope)
            .await
    }

    async fn list_entries(
        &self,
        device_token: Option<&str>,
        scope: &RealmScope,
        active_sso_token: Option<&str>,
        requirements: crate::domain::device_session::entities::ResumeRequirements,
        client_id: uuid::Uuid,
    ) -> Result<Vec<crate::domain::device_session::entities::AccountEntry>, CoreError> {
        self.account_chooser_service
            .list_entries(
                device_token,
                scope,
                active_sso_token,
                requirements,
                client_id,
            )
            .await
    }

    async fn select_entry(
        &self,
        device_token: Option<&str>,
        scope: &RealmScope,
        session_id: uuid::Uuid,
        requirements: crate::domain::device_session::entities::ResumeRequirements,
        client_id: uuid::Uuid,
    ) -> Result<crate::domain::device_session::entities::SelectedAccount, CoreError> {
        self.account_chooser_service
            .select_entry(device_token, scope, session_id, requirements, client_id)
            .await
    }

    async fn detach_entry(
        &self,
        device_token: Option<&str>,
        scope: &RealmScope,
        session_id: uuid::Uuid,
    ) -> Result<(), CoreError> {
        self.account_chooser_service
            .detach_entry(device_token, scope, session_id)
            .await
    }
}

impl CoreService for ApplicationService {
    async fn initialize_application(
        &self,
        config: StartupConfig,
    ) -> Result<InitializationResult, CoreError> {
        self.core_service.initialize_application(config).await
    }
}

impl ApplicationService {
    pub async fn get_password_policy(
        &self,
        identity: Identity,
        realm_name: String,
    ) -> Result<PasswordPolicy, CoreError> {
        // Get realm by name
        let scope =
            RealmScope::resolve(self.realm_service.realm_repository.as_ref(), &realm_name).await?;

        // Authorization is handled inside the service
        self.password_policy_service
            .get_policy(identity, scope.realm())
            .await
    }

    pub async fn update_password_policy(
        &self,
        identity: Identity,
        realm_name: String,
        update: UpdatePasswordPolicy,
    ) -> Result<PasswordPolicy, CoreError> {
        // Get realm by name
        let scope =
            RealmScope::resolve(self.realm_service.realm_repository.as_ref(), &realm_name).await?;

        // Authorization is handled inside the service
        self.password_policy_service
            .update_policy(identity, scope.realm(), update)
            .await
    }

    pub async fn validate_password_policy(
        &self,
        realm_name: String,
        password: &str,
    ) -> Result<(), CoreError> {
        self.validate_password_policy_for_identity(realm_name, password, None, None)
            .await
    }

    pub async fn validate_password_policy_for_identity(
        &self,
        realm_name: String,
        password: &str,
        username: Option<&str>,
        email: Option<&str>,
    ) -> Result<(), CoreError> {
        let scope =
            RealmScope::resolve(self.realm_service.realm_repository.as_ref(), &realm_name).await?;

        let email_local = email.and_then(|value| value.split('@').next());

        self.password_policy_service
            .enforce_for_identity(scope.id().into(), password, username, email_local)
            .await
    }

    pub async fn get_public_password_policy(
        &self,
        realm_name: String,
    ) -> Result<PasswordPolicy, CoreError> {
        let scope =
            RealmScope::resolve(self.realm_service.realm_repository.as_ref(), &realm_name).await?;
        self.password_policy_service
            .get_policy_public(scope.id().into())
            .await
    }

    /// Preview the token claims a user would receive from a client for a given scope set,
    /// without issuing (signing/persisting) a token. Backs the "Evaluate" client-scopes tab.
    ///
    /// Authorization reuses the client view policy: `get_client_by_id` enforces
    /// `can_view_client` and returns the resolved client.
    pub async fn evaluate_client_scopes(
        &self,
        identity: Identity,
        request: EvaluateClientScopesRequest,
    ) -> Result<EvaluateClientScopesResult, CoreError> {
        let client = self
            .client_service
            .get_client_by_id(
                identity,
                GetClientInput {
                    client_id: request.client_id,
                    realm_name: request.realm_name.clone(),
                },
            )
            .await?;

        let scope = RealmScope::resolve(
            self.realm_service.realm_repository.as_ref(),
            &request.realm_name,
        )
        .await?;

        self.auth_service
            .evaluate_client_scopes(EvaluateClientScopesInput {
                base_url: request.base_url,
                realm: scope,
                client_uuid: client.id,
                client_id: client.client_id,
                user_id: request.user_id,
                scope: request.scope,
            })
            .await
    }

    /// Device authorization endpoint (RFC 8628 §3.1).
    ///
    /// Resolves the realm and client, builds the realm-scoped verification URI
    /// from `base_url`, and delegates to the device flow service. `base_url`
    /// must already be root-path scoped by the caller.
    pub async fn initiate_device_authorization(
        &self,
        input: InitiateDeviceFlowInput,
        base_url: String,
    ) -> Result<InitiateDeviceFlowOutput, DeviceFlowError> {
        // An unresolvable realm/client at the device authorization endpoint
        // is `invalid_client`, matching the token endpoint's behaviour.
        let realm_scope = RealmScope::resolve(
            self.realm_service.realm_repository.as_ref(),
            &input.realm_name,
        )
        .await
        .map_err(|_| DeviceFlowError::InvalidClient)?;

        let client = self
            .authenticate_client(
                &realm_scope,
                &input.client_id,
                ClientPresentation {
                    credential: &input.client_credential,
                    certificate: input.client_certificate.as_ref(),
                },
                ClientGrant::DeviceCode,
            )
            .await
            .map_err(device_flow_client_error)?;
        CertificateRules::try_from(&realm_scope)
            .map_err(|_| DeviceFlowError::Repository(AuthenticationError::InternalServerError))?
            .check(CertificateUse::from(&client))
            .map_err(|_| DeviceFlowError::UnauthorizedClient)?;

        let scope = self
            .auth_service
            .resolve_scopes_for_client(client.id, input.scope)
            .await
            .map_err(|_| DeviceFlowError::InvalidScope)?;

        let verification_uri = format!("{base_url}/realms/{}/device", realm_scope.name());

        self.device_flow_service
            .initiate(InitiateDeviceFlowParams {
                realm_id: realm_scope.id(),
                client_id: client.id,
                scope: Some(scope),
                oauth_device_code_grant_enabled: client.oauth_device_code_grant_enabled,
                verification_uri,
            })
            .await
    }

    /// Token endpoint polling for the device_code grant (RFC 8628 §3.4).
    ///
    /// Resolves the realm and client, then advances the device flow state
    /// machine. Errors are returned as [`DeviceFlowError`] so the HTTP layer
    /// can render the RFC 6749 §5.2 error shape with the correct OAuth code.
    /// `base_url` must already be root-path scoped by the caller.
    pub async fn poll_device_token(
        &self,
        input: ExchangeTokenInput,
    ) -> Result<JwtToken, DeviceFlowError> {
        let device_code = input
            .device_code
            .as_deref()
            .and_then(|code| uuid::Uuid::parse_str(code).ok())
            .ok_or(DeviceFlowError::InvalidDeviceCode)?;

        // An unresolvable realm/client at the token endpoint is `invalid_client`.
        let realm_scope = RealmScope::resolve(
            self.realm_service.realm_repository.as_ref(),
            &input.realm_name,
        )
        .await
        .map_err(|_| DeviceFlowError::InvalidClient)?;

        let client = self
            .authenticate_client(
                &realm_scope,
                &input.client_id,
                ClientPresentation {
                    credential: &input.client_credential,
                    certificate: input.client_certificate.as_ref(),
                },
                ClientGrant::DeviceCode,
            )
            .await
            .map_err(device_flow_client_error)?;
        CertificateRules::try_from(&realm_scope)
            .map_err(|_| DeviceFlowError::Repository(AuthenticationError::InternalServerError))?
            .check(CertificateUse::from(&client))
            .map_err(|_| DeviceFlowError::UnauthorizedClient)?;

        self.device_flow_service
            .poll(PollDeviceTokenParams {
                device_code,
                client_id: client.id,
                base_url: input.base_url,
                confirmation: token_binding(&client, input.client_certificate.as_ref())
                    .map_err(|_| DeviceFlowError::CertificateRequired)?,
            })
            .await
    }

    /// Token endpoint for the token-exchange grant (RFC 8693 §2).
    ///
    /// Resolves the realm, then hands the request to the exchange service,
    /// which authenticates the client itself. Errors stay [`TokenExchangeError`]
    /// so the HTTP layer can render the OAuth error code verbatim.
    pub async fn exchange_subject_token(
        &self,
        realm_name: String,
        client_id: String,
        client_credential: ClientCredential,
        client_certificate: Option<ClientCertificate>,
        input: TokenExchangeInput,
    ) -> Result<TokenExchangeOutput, TokenExchangeError> {
        // An unresolvable realm at the token endpoint is `invalid_client`.
        let realm = RealmScope::resolve(self.realm_service.realm_repository.as_ref(), &realm_name)
            .await
            .map_err(|_| TokenExchangeError::InvalidClient)?;

        self.token_exchange_service
            .exchange(TokenExchangeParams {
                realm,
                client_id,
                client_credential,
                client_certificate,
                input,
            })
            .await
    }

    /// Authenticates the client `client_id` of `realm` with what it presented,
    /// whatever its registered method, and checks it may use `grant`.
    pub async fn authenticate_client(
        &self,
        realm: &RealmScope,
        client_id: &str,
        presented: ClientPresentation<'_>,
        grant: ClientGrant,
    ) -> Result<Client, CoreError> {
        let client = self
            .client_service
            .client_repository
            .get_by_client_id(client_id.to_string(), realm.id())
            .await
            .map_err(|_| CoreError::ClientAuthenticationFailed)?
            .in_realm(realm)
            .map_err(|_| CoreError::ClientAuthenticationFailed)?
            .into_inner();

        authenticate_client(
            self.client_assertion_verifier.as_ref(),
            &client,
            presented,
            grant,
        )
        .await?;

        Ok(client)
    }

    /// PAR endpoint (RFC 9126 §2): authenticates the client like the token
    /// endpoint, checks the parameters like `/auth`, then stores them.
    pub async fn push_authorization_request(
        &self,
        input: PushAuthorizationRequestInput,
    ) -> Result<PushedAuthorizationResponse, CoreError> {
        let scope = RealmScope::resolve(
            self.realm_service.realm_repository.as_ref(),
            &input.realm_name,
        )
        .await
        .map_err(|_| CoreError::ClientAuthenticationFailed)?;

        let parameters = input.parameters;
        self.auth_service
            .resolve_metadata_client(
                &scope,
                &input.client_id,
                &parameters.redirect_uri,
                input.ip_address.as_deref(),
            )
            .await?;

        let client = self
            .authenticate_client(
                &scope,
                &input.client_id,
                ClientPresentation {
                    credential: &input.client_credential,
                    certificate: input.client_certificate.as_ref(),
                },
                ClientGrant::PushedAuthorization,
            )
            .await?;
        CertificateRules::try_from(&scope)?
            .check(CertificateUse::from(&client))
            .map_err(|violation| CoreError::UnauthorizedClient(violation.to_string()))?;

        let auth_input = AuthInput {
            client_id: client.client_id.clone(),
            realm_name: input.realm_name,
            redirect_uri: parameters.redirect_uri.clone(),
            response_type: parameters.response_type.clone(),
            scope: parameters.scope.clone(),
            state: parameters.state.clone(),
            nonce: parameters.nonce.clone(),
            code_challenge: parameters.code_challenge.clone(),
            code_challenge_method: parameters.code_challenge_method.clone(),
            ip_address: input.ip_address,
            user_agent: input.user_agent,
            prompt_consent: false,
            issuer: input.issuer,
            resource: parameters.resource.clone(),
            max_age: None,
            acr_values: None,
            acr_essential: false,
            pushed: true,
        };
        self.auth_service
            .resolve_scopes_for_client(client.id, parameters.scope.clone())
            .await?;
        self.auth_service
            .validate_authorization_request(&scope, &auth_input)
            .await?;

        self.pushed_authorization_service
            .push(scope.id(), client.id, parameters, Utc::now())
            .await
    }

    /// Consumes the pushed request `client_id` sent to `/auth` as
    /// `request_uri`.
    pub async fn take_pushed_authorization_request(
        &self,
        realm_name: &str,
        client_id: &str,
        request_uri: &str,
    ) -> Result<AuthorizationParameters, CoreError> {
        let scope =
            RealmScope::resolve(self.realm_service.realm_repository.as_ref(), realm_name).await?;

        let client = self
            .client_service
            .client_repository
            .get_by_client_id(client_id.to_string(), scope.id())
            .await
            .map_err(|_| CoreError::ClientNotFound)?
            .in_realm(&scope)
            .map_err(|_| CoreError::ClientNotFound)?
            .into_inner();

        self.pushed_authorization_service
            .take(scope.id(), client.id, request_uri, Utc::now())
            .await
    }

    pub async fn client_is_known(&self, realm_name: &str, client_id: &str) -> bool {
        let Ok(scope) =
            RealmScope::resolve(self.realm_service.realm_repository.as_ref(), realm_name).await
        else {
            return false;
        };

        self.client_service
            .client_repository
            .get_by_client_id(client_id.to_string(), scope.id())
            .await
            .is_ok()
    }

    /// Verification page: bind the authenticated user to the device session
    /// identified by `user_code` and mark it approved (RFC 8628 §3.3).
    pub async fn consume_login_action_token(&self, jti: uuid::Uuid) -> bool {
        use crate::domain::authentication::ports::LoginActionTokenRepository;

        self.auth_service
            .login_action_token_repository
            .consume(jti)
            .await
            .unwrap_or(false)
    }

    pub async fn purge_expired_device_sessions(&self) -> Result<u64, DeviceFlowError> {
        self.device_flow_service.purge_expired_sessions().await
    }

    pub async fn describe_device_user_code(
        &self,
        realm_name: String,
        user_code: String,
        user_realm_id: RealmId,
    ) -> Result<DeviceVerificationPreview, DeviceFlowError> {
        let scope = self
            .device_realm_for_actor(&realm_name, user_realm_id)
            .await?;

        let preview = self
            .device_flow_service
            .preview_user_code(user_code, scope.id())
            .await?;

        let client = self
            .client_service
            .client_repository
            .get_by_id(scope.id(), preview.client_id)
            .await
            .map_err(|_| DeviceFlowError::InvalidClient)?
            .in_realm(&scope)
            .map_err(|_| DeviceFlowError::InvalidClient)?
            .into_inner();

        Ok(DeviceVerificationPreview {
            client_id: client.client_id,
            client_name: client.name,
            scopes: preview
                .scope
                .unwrap_or_default()
                .split_whitespace()
                .map(str::to_string)
                .collect(),
        })
    }

    pub async fn verify_device_user_code(
        &self,
        realm_name: String,
        user_code: String,
        user_id: uuid::Uuid,
        user_realm_id: RealmId,
    ) -> Result<(), DeviceFlowError> {
        let scope = self
            .device_realm_for_actor(&realm_name, user_realm_id)
            .await?;

        self.device_flow_service
            .verify_user_code(user_code, user_id, scope.id())
            .await
    }

    async fn device_realm_for_actor(
        &self,
        realm_name: &str,
        user_realm_id: RealmId,
    ) -> Result<RealmScope, DeviceFlowError> {
        let scope = RealmScope::resolve(self.realm_service.realm_repository.as_ref(), realm_name)
            .await
            .map_err(|_| DeviceFlowError::Forbidden)?;

        if user_realm_id != scope.id() {
            return Err(DeviceFlowError::Forbidden);
        }

        Ok(scope)
    }

    /// Verification page: mark the device session identified by `user_code`
    /// as denied.
    pub async fn deny_device_user_code(
        &self,
        realm_name: String,
        user_code: String,
        user_id: uuid::Uuid,
        user_realm_id: RealmId,
    ) -> Result<(), DeviceFlowError> {
        let scope = self
            .device_realm_for_actor(&realm_name, user_realm_id)
            .await?;

        self.device_flow_service
            .deny(user_code, user_id, scope.id())
            .await
    }

    pub async fn list_user_sessions(
        &self,
        identity: Identity,
        realm_name: String,
        user_id: uuid::Uuid,
        request: PageRequest<SessionFilter, SessionSortField>,
    ) -> Result<Page<UserSession>, CoreError> {
        self.user_session_management_service
            .list_sessions(identity, realm_name, user_id, request)
            .await
    }

    pub async fn revoke_user_session(
        &self,
        identity: Identity,
        realm_name: String,
        user_id: uuid::Uuid,
        session_id: uuid::Uuid,
    ) -> Result<(), CoreError> {
        let session = self
            .user_session_management_service
            .revoke_session(identity.clone(), realm_name, user_id, session_id)
            .await?;

        // Sessions are hard-deleted, so the audit event is the only lasting trace
        // of the session having existed and been revoked.
        self.security_event_repository
            .store_event(
                SecurityEvent::new(
                    session.realm_id.into(),
                    SecurityEventType::SessionRevoked,
                    EventStatus::Success,
                    identity.id(),
                )
                .with_target("session".to_string(), session.id, None)
                .with_context(session.ip_address, session.user_agent, None),
            )
            .await?;

        Ok(())
    }

    /// The caller's own live sessions. The user is the caller's, never an
    /// argument, so no permission is involved and none can widen the answer.
    pub async fn list_own_sessions(
        &self,
        identity: Identity,
        realm_name: String,
        mut request: PageRequest<SessionFilter, SessionSortField>,
    ) -> Result<Page<UserSession>, CoreError> {
        let user_id = Self::own_session_owner(&identity)?;
        request.filter.active_only = true;

        self.list_user_sessions(identity, realm_name, user_id, request)
            .await
    }

    pub async fn revoke_own_session(
        &self,
        identity: Identity,
        realm_name: String,
        session_id: uuid::Uuid,
    ) -> Result<(), CoreError> {
        let user_id = Self::own_session_owner(&identity)?;

        self.revoke_user_session(identity, realm_name, user_id, session_id)
            .await
    }

    /// Revokes every live session of the caller except `keep_session_id`, each
    /// one through `revoke_user_session` so tokens, back-channel logout and the
    /// audit trail behave as for a single revocation. Returns how many went.
    pub async fn revoke_other_own_sessions(
        &self,
        identity: Identity,
        realm_name: String,
        keep_session_id: uuid::Uuid,
    ) -> Result<u64, CoreError> {
        let user_id = Self::own_session_owner(&identity)?;

        let sessions = self
            .user_session_management_service
            .list_other_sessions(identity.clone(), realm_name.clone(), keep_session_id)
            .await?;

        let mut revoked = 0;
        for session in sessions {
            match self
                .revoke_user_session(identity.clone(), realm_name.clone(), user_id, session.id)
                .await
            {
                Ok(()) => revoked += 1,
                // Ended on its own between the listing and the revocation.
                Err(CoreError::SessionNotFound) => {}
                Err(error) => return Err(error),
            }
        }

        Ok(revoked)
    }

    fn own_session_owner(identity: &Identity) -> Result<uuid::Uuid, CoreError> {
        if !identity.is_regular_user() {
            return Err(CoreError::Forbidden("is not user".to_string()));
        }

        Ok(identity.id())
    }

    pub async fn run_data_migrations(&self) -> Result<MigrationReport, MigrationError> {
        let ctx = MigrationContext::new(
            self.realm_service.realm_repository.clone(),
            self.realm_service.client_repository.clone(),
            self.realm_service.client_scope_repository.clone(),
            self.realm_service.protocol_mapper_repository.clone(),
            self.realm_service.client_scope_mapping_repository.clone(),
        );

        build_runner(PostgresMigrationRepository::new(self.db.clone()))
            .run(&ctx)
            .await
    }
}

fn device_flow_client_error(error: CoreError) -> DeviceFlowError {
    match error {
        CoreError::UnauthorizedClient(_) => DeviceFlowError::UnauthorizedClient,
        _ => DeviceFlowError::InvalidClient,
    }
}
