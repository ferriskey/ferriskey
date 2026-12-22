use std::str::FromStr;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use ferriskey_compass::entities::{FlowId, FlowStatus, FlowStepName};
use ferriskey_compass::recorder::FlowRecorder;
use ferriskey_compass::value_objects::StepOutcome;
use ferriskey_saml::authn::{AbsoluteUri, AuthnRequest};
use ferriskey_saml::response::render_signed_response;
use ferriskey_security::jwt::algorithm::SigningAlgorithm;
use ferriskey_security::jwt::ports::KeyStoreRepository;
use tracing::{error, warn};

use crate::domain::authentication::entities::{
    AuthOutput, AuthProtocol, AuthSession, AuthSessionParams,
};
use crate::domain::authentication::ports::AuthSessionRepository;
use crate::domain::client::entities::Client;
use crate::domain::client::entities::saml::SpEntityId;
use crate::domain::client::ports::ClientRepository;
use crate::domain::common::entities::app_errors::CoreError;
use crate::domain::realm::entities::{RealmScope, Scoped};
use crate::domain::realm::ports::RealmRepository;
use crate::domain::saml::entities::{
    AssertionBlueprint, FinishSsoInput, SamlAssertionDelivery, SamlSsoError, StartSsoInput,
    build_assertion_attributes, build_response_descriptor, derive_name_id, generate_element_id,
    idp_entity_id, needs_user_attributes, record_authn_request_id, recorded_authn_request_id,
    resolve_assertion_consumer_service_url, sso_continue_url,
};
use crate::domain::saml::ports::{SamlService, SamlServiceProviderRepository};
use crate::domain::user::ports::{UserAttributeRepository, UserRepository};

#[derive(Clone, Debug)]
pub struct SamlServiceImpl<R, C, S, U, UA, A, K>
where
    R: RealmRepository,
    C: ClientRepository,
    S: SamlServiceProviderRepository,
    U: UserRepository,
    UA: UserAttributeRepository,
    A: AuthSessionRepository,
    K: KeyStoreRepository,
{
    pub(crate) realm_repository: Arc<R>,
    pub(crate) client_repository: Arc<C>,
    pub(crate) service_provider_repository: Arc<S>,
    pub(crate) user_repository: Arc<U>,
    pub(crate) user_attribute_repository: Arc<UA>,
    pub(crate) auth_session_repository: Arc<A>,
    pub(crate) keystore_repository: Arc<K>,
    pub(crate) flow_recorder: FlowRecorder,
}

impl<R, C, S, U, UA, A, K> SamlServiceImpl<R, C, S, U, UA, A, K>
where
    R: RealmRepository,
    C: ClientRepository,
    S: SamlServiceProviderRepository,
    U: UserRepository,
    UA: UserAttributeRepository,
    A: AuthSessionRepository,
    K: KeyStoreRepository,
{
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        realm_repository: Arc<R>,
        client_repository: Arc<C>,
        service_provider_repository: Arc<S>,
        user_repository: Arc<U>,
        user_attribute_repository: Arc<UA>,
        auth_session_repository: Arc<A>,
        keystore_repository: Arc<K>,
        flow_recorder: FlowRecorder,
    ) -> Self {
        Self {
            realm_repository,
            client_repository,
            service_provider_repository,
            user_repository,
            user_attribute_repository,
            auth_session_repository,
            keystore_repository,
            flow_recorder,
        }
    }

    async fn accept_authn_request(
        &self,
        scope: &RealmScope,
        input: &StartSsoInput,
    ) -> Result<AcceptedAuthnRequest, RejectedAuthnRequest> {
        let request = AuthnRequest::parse(&input.authn_request)
            .map_err(|reason| RejectedAuthnRequest::unattributed(SamlSsoError::from(reason)))?;

        let issuer = SpEntityId::from_str(request.issuer.as_str()).map_err(|_| {
            RejectedAuthnRequest::unattributed(SamlSsoError::UnknownServiceProvider(
                request.issuer.to_string(),
            ))
        })?;

        let config = self
            .service_provider_repository
            .get_by_entity_id(scope.id(), issuer.clone())
            .await
            .map_err(RejectedAuthnRequest::unreadable)?
            .ok_or_else(|| {
                RejectedAuthnRequest::unattributed(SamlSsoError::UnknownServiceProvider(
                    issuer.to_string(),
                ))
            })?;

        let client = self
            .client_repository
            .get_by_id(scope.id(), config.client_id)
            .await
            .map_err(|_| RejectedAuthnRequest::unreadable(CoreError::InvalidClient))?
            .in_realm(scope)
            .map_err(RejectedAuthnRequest::unreadable)?
            .into_inner();

        if !client.enabled {
            warn!(
                client_id = %client.client_id,
                "rejecting a saml authn request: the service provider is disabled"
            );

            return Err(RejectedAuthnRequest::against(
                &client,
                CoreError::InvalidClient,
                "the service provider is disabled",
            ));
        }

        let protocol = client.protocol;

        if protocol != AuthProtocol::Saml {
            warn!(
                client_id = %client.client_id,
                %protocol,
                "rejecting a saml authn request: this endpoint only serves saml clients"
            );

            return Err(RejectedAuthnRequest::against(
                &client,
                CoreError::InvalidClient,
                "this endpoint only serves saml clients",
            ));
        }

        if config.want_authn_requests_signed {
            warn!(
                client_id = %client.client_id,
                "rejecting a saml authn request: this service provider requires signed requests and no verification is implemented yet"
            );

            return Err(RejectedAuthnRequest::against(
                &client,
                CoreError::InvalidRequest,
                "this service provider requires signed authn requests, which are not verified yet",
            ));
        }

        resolve_assertion_consumer_service_url(
            request
                .assertion_consumer_service_url
                .as_ref()
                .map(AbsoluteUri::as_str),
            &config.acs_url,
        )
        .map_err(|rejection| {
            warn!(
                client_id = %client.client_id,
                %rejection,
                "rejecting a saml authn request: the assertion would leave for an unregistered address"
            );

            RejectedAuthnRequest::against_with(&client, rejection)
        })?;

        Ok(AcceptedAuthnRequest { client, request })
    }

    async fn issue_assertion(
        &self,
        scope: &RealmScope,
        scoped_session: Scoped<AuthSession>,
        input: &FinishSsoInput,
    ) -> Result<SamlAssertionDelivery, CoreError> {
        let auth_session = scoped_session.get();

        if Utc::now() >= auth_session.expires_at {
            return Err(CoreError::SessionExpired);
        }

        let in_response_to = recorded_authn_request_id(auth_session)?;
        let user_id = auth_session
            .user_id
            .ok_or(CoreError::InvalidAuthorizationCode)?;

        let client = self
            .client_repository
            .get_by_id(scope.id(), auth_session.client_id)
            .await
            .map_err(|_| CoreError::InvalidClient)?
            .in_realm(scope)?;

        if !client.get().enabled {
            return Err(CoreError::InvalidClient);
        }

        let config = self
            .service_provider_repository
            .get_by_client_id(&client)
            .await?
            .ok_or(CoreError::SamlConfigNotFound)?;

        let mappers = self
            .service_provider_repository
            .get_attribute_mappers(&client)
            .await?;

        let user = self
            .user_repository
            .get_by_id(user_id)
            .await?
            .in_realm(scope)
            .map_err(|_| {
                warn!(
                    user_id = %user_id,
                    "rejecting a saml assertion: the code is bound to an account of another realm"
                );

                CoreError::InvalidAuthorizationCode
            })?
            .into_inner();

        if !user.enabled {
            return Err(CoreError::UserDisabled);
        }

        let user_attributes = if needs_user_attributes(&mappers) {
            self.user_attribute_repository
                .list_by_user_id(user.id)
                .await?
        } else {
            Vec::new()
        };

        let keypair = self
            .keystore_repository
            .get_or_generate_key(scope.id(), SigningAlgorithm::Rs256)
            .await
            .map_err(|_| CoreError::RealmKeyNotFound)?;

        let certificate = keypair
            .certificate_base64_der()
            .map_err(|reason| CoreError::InvalidKey(reason.to_string()))?;

        let session_index = auth_session.id.to_string();

        let descriptor = build_response_descriptor(AssertionBlueprint {
            response_id: generate_element_id()?,
            assertion_id: generate_element_id()?,
            in_response_to,
            idp_entity_id: idp_entity_id(&input.public_base_url, scope.name()),
            sp_entity_id: config.sp_entity_id.clone(),
            acs_url: config.acs_url.clone(),
            name_id: derive_name_id(config.name_id_format, &user, &session_index)?,
            session_index,
            attributes: build_assertion_attributes(&mappers, &user, &user_attributes),
            issued_at: Utc::now(),
        })?;

        self.auth_session_repository
            .update_authenticated(&scoped_session, true)
            .await
            .map_err(|reason| {
                error!(
                    auth_session_id = %auth_session.id,
                    %reason,
                    "refusing to issue a saml assertion the authorization code could not be spent for"
                );

                CoreError::SessionNotFound
            })?;

        let signed_response =
            render_signed_response(&descriptor, &keypair.private_key, &certificate).map_err(
                |reason| {
                    error!(
                        client_id = %client.get().client_id,
                        %reason,
                        "failed to sign a saml response"
                    );

                    CoreError::InternalServerError
                },
            )?;

        Ok(SamlAssertionDelivery {
            acs_url: config.acs_url,
            signed_response,
            relay_state: auth_session.state.clone(),
        })
    }
}

const SAML_SSO_GRANT_TYPE: &str = "saml_sso";

struct AcceptedAuthnRequest {
    client: Client,
    request: AuthnRequest,
}

struct RejectedAuthnRequest {
    client_id: Option<String>,
    error: CoreError,
    reason: String,
}

impl RejectedAuthnRequest {
    fn unattributed(error: SamlSsoError) -> Self {
        Self {
            client_id: None,
            reason: error.to_string(),
            error: error.into(),
        }
    }

    fn unreadable(error: CoreError) -> Self {
        Self {
            client_id: None,
            reason: error.to_string(),
            error,
        }
    }

    fn against(client: &Client, error: CoreError, reason: &str) -> Self {
        Self {
            client_id: Some(client.client_id.clone()),
            error,
            reason: reason.to_string(),
        }
    }

    fn against_with(client: &Client, error: SamlSsoError) -> Self {
        Self {
            client_id: Some(client.client_id.clone()),
            reason: error.to_string(),
            error: error.into(),
        }
    }
}

fn elapsed_since(started_at: DateTime<Utc>) -> i64 {
    (Utc::now() - started_at).num_milliseconds()
}

fn error_code(error: &CoreError) -> String {
    format!("{error:?}")
}

pub fn format_login_url(client_id: &str, redirect_uri: &str, relay_state: Option<&str>) -> String {
    format!(
        "?client_id={}&redirect_uri={}&state={}",
        urlencoding::encode(client_id),
        urlencoding::encode(redirect_uri),
        urlencoding::encode(relay_state.unwrap_or_default()),
    )
}

impl<R, C, S, U, UA, A, K> SamlService for SamlServiceImpl<R, C, S, U, UA, A, K>
where
    R: RealmRepository,
    C: ClientRepository,
    S: SamlServiceProviderRepository,
    U: UserRepository,
    UA: UserAttributeRepository,
    A: AuthSessionRepository,
    K: KeyStoreRepository,
{
    async fn start_sso(&self, input: StartSsoInput) -> Result<AuthOutput, CoreError> {
        let started_at = Utc::now();

        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;

        let accepted = match self.accept_authn_request(&scope, &input).await {
            Ok(accepted) => accepted,
            Err(rejection) => {
                let flow_id = self.flow_recorder.start_flow(
                    scope.realm(),
                    rejection.client_id,
                    SAML_SSO_GRANT_TYPE.to_string(),
                    input.ip_address.clone(),
                    input.user_agent.clone(),
                );

                let duration = elapsed_since(started_at);

                self.flow_recorder.record_step(
                    flow_id.clone(),
                    FlowStepName::SamlAuthnRequest,
                    StepOutcome::failure(error_code(&rejection.error))
                        .with_duration(duration)
                        .with_message(Some(rejection.reason)),
                );

                self.flow_recorder
                    .complete_flow(flow_id, FlowStatus::Failure, duration, None);

                return Err(rejection.error);
            }
        };

        let redirect_uri = sso_continue_url(&input.public_base_url, scope.name());

        let flow_id = self.flow_recorder.start_flow(
            scope.realm(),
            Some(accepted.client.client_id.clone()),
            SAML_SSO_GRANT_TYPE.to_string(),
            input.ip_address.clone(),
            input.user_agent.clone(),
        );

        let parked = self
            .auth_session_repository
            .create(&AuthSession::new(AuthSessionParams {
                realm_id: scope.id(),
                client_id: accepted.client.id,
                protocol: AuthProtocol::Saml,
                redirect_uri: redirect_uri.clone(),
                response_type: None,
                scope: None,
                state: input.relay_state.clone(),
                nonce: record_authn_request_id(&accepted.request.id),
                user_id: None,
                code: None,
                authenticated: false,
                webauthn_challenge: None,
                webauthn_challenge_issued_at: None,
                compass_flow_id: flow_id.as_ref().map(|id| id.0),
                code_challenge: None,
                code_challenge_method: None,
                prompt_consent: false,
                issuer: None,
                resource: None,
                max_age: None,
                acr_values: None,
                acr_essential: false,
            }))
            .await;

        let session = match parked {
            Ok(session) => session,
            Err(reason) => {
                warn!(
                    client_id = %accepted.client.client_id,
                    %reason,
                    "a saml authn request could not be parked for the login page"
                );

                let duration = elapsed_since(started_at);
                let error = CoreError::SessionCreateError;

                self.flow_recorder.record_step(
                    flow_id.clone(),
                    FlowStepName::SamlAuthnRequest,
                    StepOutcome::failure(error_code(&error))
                        .with_duration(duration)
                        .with_message(Some(reason.to_string())),
                );

                self.flow_recorder
                    .complete_flow(flow_id, FlowStatus::Failure, duration, None);

                return Err(error);
            }
        };

        self.flow_recorder.record_step(
            flow_id,
            FlowStepName::SamlAuthnRequest,
            StepOutcome::success().with_duration(elapsed_since(started_at)),
        );

        Ok(AuthOutput {
            login_url: format_login_url(
                &accepted.client.client_id,
                &redirect_uri,
                input.relay_state.as_deref(),
            ),
            session,
            registration_enabled: scope.user_registration_enabled(),
        })
    }

    async fn idp_signing_certificates(&self, realm_name: String) -> Result<Vec<String>, CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &realm_name).await?;

        let key_set = self
            .keystore_repository
            .get_key_set(scope.id())
            .await
            .map_err(|_| CoreError::RealmKeyNotFound)?;

        key_set
            .published_at(Utc::now())
            .filter(|keypair| keypair.algorithm == SigningAlgorithm::Rs256)
            .map(|keypair| {
                keypair
                    .certificate_base64_der()
                    .map_err(|reason| CoreError::InvalidKey(reason.to_string()))
            })
            .collect()
    }

    async fn finish_sso(&self, input: FinishSsoInput) -> Result<SamlAssertionDelivery, CoreError> {
        let started_at = Utc::now();

        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;

        let scoped_session = self
            .auth_session_repository
            .get_by_code(input.authorization_code.clone())
            .await
            .map_err(|_| CoreError::MissingAuthorizationCode)?
            .ok_or(CoreError::InvalidAuthorizationCode)?
            .in_realm(&scope)
            .map_err(|_| CoreError::InvalidAuthorizationCode)?;
        let auth_session = scoped_session.get();

        if auth_session.protocol != AuthProtocol::Saml {
            warn!(
                auth_session_id = %auth_session.id,
                protocol = %auth_session.protocol,
                "rejecting a saml continuation: the code was minted for another protocol"
            );

            return Err(SamlSsoError::NotASamlAuthentication.into());
        }

        if auth_session.authenticated {
            warn!(
                auth_session_id = %auth_session.id,
                "rejecting a saml continuation: the code has already been redeemed"
            );

            return Err(CoreError::InvalidAuthorizationCode);
        }

        let flow_id = auth_session.compass_flow_id.map(FlowId);
        let user_id = auth_session.user_id;

        let delivery = self.issue_assertion(&scope, scoped_session, &input).await;

        let duration = elapsed_since(started_at);

        match &delivery {
            Ok(_) => {
                self.flow_recorder.record_step(
                    flow_id.clone(),
                    FlowStepName::SamlAssertion,
                    StepOutcome::success().with_duration(duration),
                );

                self.flow_recorder
                    .complete_flow(flow_id, FlowStatus::Success, duration, user_id);
            }
            Err(error) => {
                self.flow_recorder.record_step(
                    flow_id.clone(),
                    FlowStepName::SamlAssertion,
                    StepOutcome::failure(error_code(error))
                        .with_duration(duration)
                        .with_message(Some(error.to_string())),
                );

                self.flow_recorder
                    .complete_flow(flow_id, FlowStatus::Failure, duration, user_id);
            }
        }

        delivery
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    use std::sync::OnceLock;

    use ferriskey_compass::entities::{CompassFlow, CompassFlowStep, StepStatus};
    use ferriskey_compass::recorder::CompassEvent;
    use ferriskey_security::SecurityError;
    use mockall::predicate::eq;
    use tokio::sync::mpsc;
    use tokio::task::JoinHandle;
    use uuid::Uuid;

    use crate::domain::authentication::entities::AuthenticationError;
    use crate::domain::client::entities::saml::{
        ClientSamlConfig, NameIdFormat, SamlAttributeSource, SamlConfigSettings,
    };
    use crate::domain::client::entities::{Client, ClientType, MaintenanceSessionStrategy};
    use crate::domain::client::ports::MockClientRepository;
    use crate::domain::jwt::entities::JwtKeyPair;
    use crate::domain::jwt::signing_keys::RealmKeySet;
    use crate::domain::realm::entities::{Realm, RealmId, Unscoped};
    use crate::domain::realm::ports::MockRealmRepository;
    use crate::domain::saml::entities::fixtures::{acs_url, sp_entity_id};
    use crate::domain::saml::entities::{
        SamlAssertionDelivery, needs_user_attributes, record_authn_request_id,
    };
    use crate::domain::saml::ports::MockSamlServiceProviderRepository;
    use crate::domain::user::entities::User;
    use crate::domain::user::ports::{MockUserAttributeRepository, MockUserRepository};

    use crate::domain::authentication::ports::MockAuthSessionRepository;

    const REALM_NAME: &str = "master";
    const PUBLIC_BASE_URL: &str = "https://auth.example.com";
    const SP_ENTITY_ID: &str = "https://chat.example.com/saml/sp/1";
    const REGISTERED_ACS: &str = "https://chat.example.com/omniauth/saml/callback?account_id=1";

    struct FixedKeyStore {
        rs256: JwtKeyPair,
        es256: JwtKeyPair,
    }

    impl KeyStoreRepository for FixedKeyStore {
        async fn get_or_generate_key(
            &self,
            realm_id: RealmId,
            algorithm: SigningAlgorithm,
        ) -> Result<JwtKeyPair, SecurityError> {
            self.get_key_set(realm_id)
                .await?
                .active(algorithm)
                .cloned()
                .ok_or(SecurityError::RealmKeyNotFound)
        }

        async fn get_key_set(&self, _realm_id: RealmId) -> Result<Arc<RealmKeySet>, SecurityError> {
            RealmKeySet::new(
                SigningAlgorithm::Es256,
                [self.es256.clone(), self.rs256.clone()],
                Vec::new(),
            )
            .map(Arc::new)
        }
    }

    fn signing_material() -> &'static (String, String, String) {
        static MATERIAL: OnceLock<(String, String, String)> = OnceLock::new();

        MATERIAL.get_or_init(|| {
            let (private_pem, public_pem) = JwtKeyPair::generate(SigningAlgorithm::Rs256)
                .expect("the test suite needs one rsa key pair");
            let certificate = JwtKeyPair::self_signed_certificate(&private_pem, "auth.example.com")
                .expect("the test suite needs one self-signed certificate");

            (private_pem, public_pem, certificate)
        })
    }

    fn key_store() -> FixedKeyStore {
        let (private_pem, public_pem, certificate) = signing_material();

        let (es256_private, es256_public) =
            JwtKeyPair::generate(SigningAlgorithm::Es256).expect("an es256 key pair");

        FixedKeyStore {
            rs256: JwtKeyPair::from_pem(
                SigningAlgorithm::Rs256,
                private_pem,
                public_pem,
                Some(certificate),
                Uuid::new_v4(),
                Uuid::new_v4(),
            )
            .expect("the generated pem must load"),
            es256: JwtKeyPair::from_pem(
                SigningAlgorithm::Es256,
                &es256_private,
                &es256_public,
                None,
                Uuid::new_v4(),
                Uuid::new_v4(),
            )
            .expect("the generated es256 pem must load"),
        }
    }

    fn realm() -> Realm {
        Realm {
            id: RealmId::default(),
            name: REALM_NAME.to_string(),
            display_name: None,
            settings: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    fn saml_client(realm_id: RealmId) -> Client {
        Client {
            id: Uuid::new_v4(),
            enabled: true,
            client_id: "chatwoot".to_string(),
            secret: None,
            previous_secret: None,
            realm_id,
            protocol: AuthProtocol::Saml,
            public_client: true,
            service_account_enabled: false,
            direct_access_grants_enabled: false,
            oauth_device_code_grant_enabled: false,
            token_exchange_enabled: false,
            require_pkce: false,
            require_pushed_authorization_requests: false,
            client_type: ClientType::Public,
            name: "Chatwoot".to_string(),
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
            registration_source: crate::domain::client::entities::ClientRegistrationSource::Admin,
            token_endpoint_auth_method:
                crate::domain::client::entities::auth_method::TokenEndpointAuthMethod::None,
            jwks: None,
            jwks_uri: None,
            certificate_subject: None,
            tls_client_certificate_bound_access_tokens: false,
        }
    }

    fn saml_config(
        realm_id: RealmId,
        client_id: Uuid,
        name_id_format: NameIdFormat,
    ) -> ClientSamlConfig {
        ClientSamlConfig::new(
            realm_id,
            client_id,
            SamlConfigSettings {
                sp_entity_id: sp_entity_id(SP_ENTITY_ID),
                acs_url: acs_url(REGISTERED_ACS),
                name_id_format,
                sign_assertions: true,
                sign_documents: false,
                want_authn_requests_signed: false,
            },
        )
    }

    fn authn_request(acs: Option<&str>) -> String {
        let acs_attribute = acs
            .map(|value| format!(r#" AssertionConsumerServiceURL="{value}""#))
            .unwrap_or_default();

        format!(
            r#"<samlp:AuthnRequest xmlns:samlp="urn:oasis:names:tc:SAML:2.0:protocol" xmlns:saml="urn:oasis:names:tc:SAML:2.0:assertion" ID="_324d8ca747d9c07921d2abe9df447832" Version="2.0" IssueInstant="2026-08-25T18:51:18.334Z" Destination="https://auth.example.com/realms/master/protocol/saml"{acs_attribute}><saml:Issuer>{SP_ENTITY_ID}</saml:Issuer></samlp:AuthnRequest>"#
        )
    }

    pub(crate) fn saml_auth_session(recorded_request_id: Option<String>) -> AuthSession {
        AuthSession {
            id: Uuid::new_v4(),
            realm_id: RealmId::default(),
            client_id: Uuid::new_v4(),
            protocol: AuthProtocol::Saml,
            redirect_uri: format!("{PUBLIC_BASE_URL}/realms/{REALM_NAME}/protocol/saml/continue"),
            response_type: None,
            scope: None,
            state: None,
            nonce: recorded_request_id,
            user_id: Some(Uuid::new_v4()),
            code: Some("AUTH_CODE".to_string()),
            authenticated: false,
            created_at: Utc::now(),
            expires_at: Utc::now() + chrono::Duration::minutes(5),
            webauthn_challenge: None,
            webauthn_challenge_issued_at: None,
            compass_flow_id: None,
            code_challenge: None,
            code_challenge_method: None,
            user_session_id: None,
            remember_me: false,
            reauth_session_id: None,
            consent_token_hash: None,
            prompt_consent: false,
            issuer: None,
            resource: None,
            max_age: None,
            acr_values: None,
            acr_essential: false,
            verified_factors: Vec::new(),
            password_updated_by: None,
        }
    }

    fn authenticated_user(realm_id: RealmId, user_id: Uuid) -> User {
        let mut user = crate::domain::saml::entities::fixtures::user(realm_id);
        user.id = user_id;
        user
    }

    type TestSamlService = SamlServiceImpl<
        MockRealmRepository,
        MockClientRepository,
        MockSamlServiceProviderRepository,
        MockUserRepository,
        MockUserAttributeRepository,
        MockAuthSessionRepository,
        FixedKeyStore,
    >;

    #[derive(Debug)]
    enum Recorded {
        FlowStarted(CompassFlow),
        Step(CompassFlowStep),
        FlowCompleted {
            status: FlowStatus,
            user_id: Option<Uuid>,
        },
    }

    fn started_flow(recorded: &[Recorded]) -> &CompassFlow {
        recorded
            .iter()
            .find_map(|event| match event {
                Recorded::FlowStarted(flow) => Some(flow),
                _ => None,
            })
            .expect("the login must open a compass flow")
    }

    fn recorded_steps(recorded: &[Recorded]) -> Vec<&CompassFlowStep> {
        recorded
            .iter()
            .filter_map(|event| match event {
                Recorded::Step(step) => Some(step),
                _ => None,
            })
            .collect()
    }

    fn completion(recorded: &[Recorded]) -> Option<(&FlowStatus, &Option<Uuid>)> {
        recorded.iter().find_map(|event| match event {
            Recorded::FlowCompleted { status, user_id } => Some((status, user_id)),
            _ => None,
        })
    }

    async fn drain(
        service: TestSamlService,
        collector: JoinHandle<Vec<Recorded>>,
    ) -> Vec<Recorded> {
        drop(service);
        collector
            .await
            .expect("the compass collector must not panic")
    }

    struct Harness {
        realm: Realm,
        client: Client,
        realm_repository: MockRealmRepository,
        client_repository: MockClientRepository,
        service_provider_repository: MockSamlServiceProviderRepository,
        user_repository: MockUserRepository,
        user_attribute_repository: MockUserAttributeRepository,
        auth_session_repository: MockAuthSessionRepository,
        flow_recorder: FlowRecorder,
        compass_events: Option<mpsc::Receiver<CompassEvent>>,
    }

    impl Harness {
        fn new() -> Self {
            let realm = realm();
            let client = saml_client(realm.id);
            let (compass_sender, compass_events) = mpsc::channel(64);

            Self {
                realm,
                client,
                realm_repository: MockRealmRepository::new(),
                client_repository: MockClientRepository::new(),
                service_provider_repository: MockSamlServiceProviderRepository::new(),
                user_repository: MockUserRepository::new(),
                user_attribute_repository: MockUserAttributeRepository::new(),
                auth_session_repository: MockAuthSessionRepository::new(),
                flow_recorder: FlowRecorder::new(compass_sender),
                compass_events: Some(compass_events),
            }
        }

        fn with_realm(mut self) -> Self {
            let realm = self.realm.clone();

            self.realm_repository
                .expect_get_by_name()
                .with(eq(REALM_NAME))
                .returning(move |_| {
                    let realm = realm.clone();
                    Box::pin(async move { Ok(Some(realm)) })
                });

            self
        }

        fn with_client(mut self) -> Self {
            let client = self.client.clone();

            self.client_repository
                .expect_get_by_id()
                .returning(move |_, _| {
                    let client = client.clone();
                    Box::pin(async move { Ok(Unscoped::new(client)) })
                });

            self
        }

        fn demanding_signed_authn_requests(mut self) -> Self {
            let mut config = saml_config(self.realm.id, self.client.id, NameIdFormat::EmailAddress);
            config.want_authn_requests_signed = true;
            let by_entity_id = config.clone();

            self.service_provider_repository
                .expect_get_by_entity_id()
                .returning(move |_, _| {
                    let config = by_entity_id.clone();
                    Box::pin(async move { Ok(Some(config)) })
                });

            self.service_provider_repository
                .expect_get_by_client_id()
                .returning(move |_| {
                    let config = config.clone();
                    Box::pin(async move { Ok(Some(config)) })
                });

            self
        }

        fn with_registered_service_provider(mut self, name_id_format: NameIdFormat) -> Self {
            let config = saml_config(self.realm.id, self.client.id, name_id_format);
            let by_entity_id = config.clone();

            self.service_provider_repository
                .expect_get_by_entity_id()
                .returning(move |_, _| {
                    let config = by_entity_id.clone();
                    Box::pin(async move { Ok(Some(config)) })
                });

            self.service_provider_repository
                .expect_get_by_client_id()
                .returning(move |_| {
                    let config = config.clone();
                    Box::pin(async move { Ok(Some(config)) })
                });

            self
        }

        fn build(self) -> TestSamlService {
            SamlServiceImpl::new(
                Arc::new(self.realm_repository),
                Arc::new(self.client_repository),
                Arc::new(self.service_provider_repository),
                Arc::new(self.user_repository),
                Arc::new(self.user_attribute_repository),
                Arc::new(self.auth_session_repository),
                Arc::new(key_store()),
                self.flow_recorder,
            )
        }

        fn build_recording(mut self) -> (TestSamlService, JoinHandle<Vec<Recorded>>) {
            let mut events = self
                .compass_events
                .take()
                .expect("the harness opens exactly one compass channel");

            let collector = tokio::spawn(async move {
                let mut recorded = Vec::new();

                while let Some(event) = events.recv().await {
                    match event {
                        CompassEvent::FlowStarted(flow) => {
                            recorded.push(Recorded::FlowStarted(flow));
                        }
                        CompassEvent::StepRecorded(step) => recorded.push(Recorded::Step(step)),
                        CompassEvent::FlowCompleted(completion) => {
                            recorded.push(Recorded::FlowCompleted {
                                status: completion.status,
                                user_id: completion.user_id,
                            })
                        }
                    }
                }

                recorded
            });

            (self.build(), collector)
        }
    }

    fn start_input(relay_state: Option<&str>, acs: Option<&str>) -> StartSsoInput {
        StartSsoInput {
            realm_name: REALM_NAME.to_string(),
            authn_request: authn_request(acs),
            relay_state: relay_state.map(str::to_string),
            public_base_url: PUBLIC_BASE_URL.to_string(),
            ip_address: None,
            user_agent: None,
        }
    }

    fn refusal<T>(result: Result<T, CoreError>, context: &str) -> CoreError {
        match result {
            Ok(_) => panic!("{context}"),
            Err(rejection) => rejection,
        }
    }

    fn finish_input() -> FinishSsoInput {
        FinishSsoInput {
            realm_name: REALM_NAME.to_string(),
            authorization_code: "AUTH_CODE".to_string(),
            public_base_url: PUBLIC_BASE_URL.to_string(),
        }
    }

    #[tokio::test]
    async fn a_started_sso_parks_the_login_on_our_own_continue_endpoint() {
        let mut harness = Harness::new()
            .with_realm()
            .with_client()
            .with_registered_service_provider(NameIdFormat::EmailAddress);

        harness
            .auth_session_repository
            .expect_create()
            .returning(|session| {
                let session = session.clone();
                Box::pin(async move { Ok(session) })
            });

        let output = harness
            .build()
            .start_sso(start_input(Some("relay-me"), Some(REGISTERED_ACS)))
            .await
            .expect("a registered service provider starts an sso");

        assert_eq!(
            output.session.redirect_uri,
            "https://auth.example.com/realms/master/protocol/saml/continue"
        );
        assert_eq!(output.session.protocol, AuthProtocol::Saml);
        assert_eq!(output.session.state.as_deref(), Some("relay-me"));
        assert_eq!(output.session.response_type, None);
        assert_eq!(output.session.scope, None);
    }

    #[tokio::test]
    async fn a_started_sso_records_the_inbound_request_id_so_it_can_be_echoed_back() {
        let mut harness = Harness::new()
            .with_realm()
            .with_client()
            .with_registered_service_provider(NameIdFormat::EmailAddress);

        harness
            .auth_session_repository
            .expect_create()
            .returning(|session| {
                let session = session.clone();
                Box::pin(async move { Ok(session) })
            });

        let output = harness
            .build()
            .start_sso(start_input(None, None))
            .await
            .expect("a registered service provider starts an sso");

        assert_eq!(
            crate::domain::saml::entities::recorded_authn_request_id(&output.session)
                .expect("the inbound request id must survive the round trip")
                .as_str(),
            "_324d8ca747d9c07921d2abe9df447832"
        );
    }

    #[tokio::test]
    async fn a_started_sso_accepts_an_absent_relay_state_because_saml_makes_it_optional() {
        let mut harness = Harness::new()
            .with_realm()
            .with_client()
            .with_registered_service_provider(NameIdFormat::EmailAddress);

        harness
            .auth_session_repository
            .expect_create()
            .returning(|session| {
                let session = session.clone();
                Box::pin(async move { Ok(session) })
            });

        let output = harness
            .build()
            .start_sso(start_input(None, None))
            .await
            .expect("a service provider may omit the relay state");

        assert_eq!(output.session.state, None);
    }

    #[tokio::test]
    async fn a_started_sso_hands_the_login_page_the_client_and_the_relay_state() {
        let mut harness = Harness::new()
            .with_realm()
            .with_client()
            .with_registered_service_provider(NameIdFormat::EmailAddress);

        harness
            .auth_session_repository
            .expect_create()
            .returning(|session| {
                let session = session.clone();
                Box::pin(async move { Ok(session) })
            });

        let output = harness
            .build()
            .start_sso(start_input(Some("a b&c"), None))
            .await
            .expect("a registered service provider starts an sso");

        assert_eq!(
            output.login_url,
            "?client_id=chatwoot&redirect_uri=https%3A%2F%2Fauth.example.com%2Frealms%2Fmaster%2Fprotocol%2Fsaml%2Fcontinue&state=a%20b%26c"
        );
    }

    #[tokio::test]
    async fn an_authn_request_from_an_unregistered_issuer_starts_nothing() {
        let mut harness = Harness::new().with_realm();

        harness
            .service_provider_repository
            .expect_get_by_entity_id()
            .returning(|_, _| Box::pin(async move { Ok(None) }));

        let rejection = refusal(
            harness.build().start_sso(start_input(None, None)).await,
            "an unknown issuer cannot start an sso",
        );

        assert!(matches!(rejection, CoreError::SamlConfigNotFound));
    }

    #[tokio::test]
    async fn an_authn_request_naming_an_attacker_chosen_acs_url_starts_nothing() {
        let harness = Harness::new()
            .with_realm()
            .with_client()
            .with_registered_service_provider(NameIdFormat::EmailAddress);

        let rejection = refusal(
            harness
                .build()
                .start_sso(start_input(None, Some("https://evil.example.com/steal")))
                .await,
            "an unregistered acs url cannot start an sso",
        );

        assert!(
            matches!(rejection, CoreError::InvalidRedirectUri),
            "the session must never be created, or the assertion would later be delivered"
        );
    }

    #[tokio::test]
    async fn a_service_provider_demanding_signed_requests_is_refused_rather_than_served_unsigned() {
        let harness = Harness::new()
            .with_realm()
            .with_client()
            .demanding_signed_authn_requests();

        let rejection = refusal(
            harness.build().start_sso(start_input(None, None)).await,
            "a signature we cannot verify must not be silently waived",
        );

        assert!(
            matches!(rejection, CoreError::InvalidRequest),
            "the administrator asked for signed requests, so serving an unsigned one is a lie"
        );
    }

    #[tokio::test]
    async fn an_authn_request_for_a_disabled_service_provider_starts_nothing() {
        let mut harness = Harness::new().with_realm();
        harness.client.enabled = false;
        let harness = harness
            .with_client()
            .with_registered_service_provider(NameIdFormat::EmailAddress);

        let rejection = refusal(
            harness.build().start_sso(start_input(None, None)).await,
            "a disabled client cannot start an sso",
        );

        assert!(matches!(rejection, CoreError::InvalidClient));
    }

    #[tokio::test]
    async fn an_authn_request_for_an_openid_connect_client_starts_nothing() {
        let mut harness = Harness::new().with_realm();
        harness.client.protocol = AuthProtocol::OpenIdConnect;
        let harness = harness
            .with_client()
            .with_registered_service_provider(NameIdFormat::EmailAddress);

        let rejection = refusal(
            harness.build().start_sso(start_input(None, None)).await,
            "an openid-connect client cannot start an sso",
        );

        assert!(matches!(rejection, CoreError::InvalidClient));
    }

    #[tokio::test]
    async fn a_malformed_authn_request_starts_nothing() {
        let harness = Harness::new().with_realm();

        let mut input = start_input(None, None);
        input.authn_request = "<not-a-saml-request/>".to_string();

        let rejection = refusal(
            harness.build().start_sso(input).await,
            "a malformed request cannot start an sso",
        );

        assert!(matches!(rejection, CoreError::InvalidRequest));
    }

    #[tokio::test]
    async fn a_started_sso_opens_a_compass_flow_the_console_can_follow() {
        let mut harness = Harness::new()
            .with_realm()
            .with_client()
            .with_registered_service_provider(NameIdFormat::EmailAddress);

        harness
            .auth_session_repository
            .expect_create()
            .returning(|session| {
                let session = session.clone();
                Box::pin(async move { Ok(session) })
            });

        let (service, collector) = harness.build_recording();
        let output = service
            .start_sso(start_input(Some("relay-me"), Some(REGISTERED_ACS)))
            .await
            .expect("a registered service provider starts an sso");
        let recorded = drain(service, collector).await;

        let flow = started_flow(&recorded);
        assert_eq!(flow.grant_type, "saml_sso");
        assert_eq!(flow.client_id.as_deref(), Some("chatwoot"));
        assert_eq!(
            output.session.compass_flow_id,
            Some(flow.id.0),
            "the login must carry the flow so the later steps land on the same timeline"
        );

        let steps = recorded_steps(&recorded);
        assert_eq!(steps.len(), 1);
        assert_eq!(steps[0].step_name, FlowStepName::SamlAuthnRequest);
        assert_eq!(steps[0].status, StepStatus::Success);
        assert_eq!(steps[0].error_message, None);

        assert!(
            completion(&recorded).is_none(),
            "the flow stays open until the assertion is issued"
        );
    }

    #[tokio::test]
    async fn an_authn_request_naming_an_attacker_chosen_acs_url_is_recorded_as_a_dead_flow() {
        let harness = Harness::new()
            .with_realm()
            .with_client()
            .with_registered_service_provider(NameIdFormat::EmailAddress);

        let (service, collector) = harness.build_recording();
        let outcome = service
            .start_sso(start_input(None, Some("https://evil.example.com/steal")))
            .await;
        let recorded = drain(service, collector).await;

        refusal(outcome, "an unregistered acs url cannot start an sso");

        let flow = started_flow(&recorded);
        assert_eq!(flow.client_id.as_deref(), Some("chatwoot"));

        let steps = recorded_steps(&recorded);
        assert_eq!(steps.len(), 1);
        assert_eq!(steps[0].step_name, FlowStepName::SamlAuthnRequest);
        assert_eq!(steps[0].status, StepStatus::Failure);
        assert_eq!(steps[0].error_code.as_deref(), Some("InvalidRedirectUri"));
        assert!(
            steps[0]
                .error_message
                .as_deref()
                .is_some_and(|reason| reason.contains("evil.example.com")),
            "the timeline must name the address the assertion would have left for"
        );

        let (status, user_id) =
            completion(&recorded).expect("a rejected request must not leave a pending flow");
        assert_eq!(status, &FlowStatus::Failure);
        assert_eq!(user_id, &None);
    }

    #[tokio::test]
    async fn a_malformed_authn_request_is_recorded_against_no_client() {
        let harness = Harness::new().with_realm();

        let mut input = start_input(None, None);
        input.authn_request = "<not-a-saml-request/>".to_string();

        let (service, collector) = harness.build_recording();
        let outcome = service.start_sso(input).await;
        let recorded = drain(service, collector).await;

        refusal(outcome, "a malformed request cannot start an sso");

        let flow = started_flow(&recorded);
        assert_eq!(
            flow.client_id, None,
            "an unparsable request names no service provider"
        );
        assert_eq!(flow.grant_type, "saml_sso");

        let steps = recorded_steps(&recorded);
        assert_eq!(steps.len(), 1);
        assert_eq!(steps[0].step_name, FlowStepName::SamlAuthnRequest);
        assert_eq!(steps[0].status, StepStatus::Failure);

        let (status, _) =
            completion(&recorded).expect("a rejected request must not leave a pending flow");
        assert_eq!(status, &FlowStatus::Failure);
    }

    struct FinishHarness {
        harness: Harness,
        session: AuthSession,
        user: User,
    }

    impl FinishHarness {
        fn new(
            name_id_format: NameIdFormat,
            mappers: Vec<crate::domain::client::entities::saml::SamlAttributeMapper>,
        ) -> Self {
            let mut harness = Harness::new()
                .with_realm()
                .with_client()
                .with_registered_service_provider(name_id_format);

            let mut session = saml_auth_session(record_authn_request_id(
                &crate::domain::saml::entities::fixtures::request_id(
                    "_324d8ca747d9c07921d2abe9df447832",
                ),
            ));
            session.realm_id = harness.realm.id;
            session.client_id = harness.client.id;

            let user = authenticated_user(
                harness.realm.id,
                session.user_id.expect("the fixture session carries a user"),
            );

            let needs_attributes = needs_user_attributes(&mappers);
            harness
                .service_provider_repository
                .expect_get_attribute_mappers()
                .returning(move |_| {
                    let mappers = mappers.clone();
                    Box::pin(async move { Ok(mappers) })
                });

            if needs_attributes {
                harness
                    .user_attribute_repository
                    .expect_list_by_user_id()
                    .returning(|_| Box::pin(async move { Ok(Vec::new()) }));
            }

            Self {
                harness,
                session,
                user,
            }
        }

        fn expecting_consumption(mut self) -> Self {
            let expected = self.session.id;
            self.harness
                .auth_session_repository
                .expect_update_authenticated()
                .withf(move |session, authenticated| session.get().id == expected && *authenticated)
                .times(1)
                .returning(|_, _| Box::pin(async move { Ok(()) }));

            self
        }

        fn under_a_compass_flow(mut self) -> Self {
            self.session.compass_flow_id = Some(Uuid::new_v4());

            self
        }

        fn arm(&mut self) {
            let session = self.session.clone();
            self.harness
                .auth_session_repository
                .expect_get_by_code()
                .returning(move |_| {
                    let session = session.clone();
                    Box::pin(async move { Ok(Some(Unscoped::new(session))) })
                });

            let user = self.user.clone();
            self.harness
                .user_repository
                .expect_get_by_id()
                .returning(move |_| {
                    let user = user.clone();
                    Box::pin(async move { Ok(Unscoped::new(user)) })
                });
        }

        async fn finish(mut self) -> Result<SamlAssertionDelivery, CoreError> {
            self.arm();

            self.harness.build().finish_sso(finish_input()).await
        }

        async fn finish_recording(
            mut self,
        ) -> (Result<SamlAssertionDelivery, CoreError>, Vec<Recorded>) {
            self.arm();

            let (service, collector) = self.harness.build_recording();
            let outcome = service.finish_sso(finish_input()).await;

            (outcome, drain(service, collector).await)
        }
    }

    #[tokio::test]
    async fn a_finished_sso_answers_the_inbound_request_in_both_places_that_bind_the_assertion() {
        let delivery = FinishHarness::new(NameIdFormat::EmailAddress, Vec::new())
            .expecting_consumption()
            .finish()
            .await
            .expect("a consumable saml code yields an assertion");

        assert_eq!(
            delivery
                .signed_response
                .matches(r#"InResponseTo="_324d8ca747d9c07921d2abe9df447832""#)
                .count(),
            2,
            "the envelope and the subject confirmation must both name the request they answer"
        );
    }

    #[tokio::test]
    async fn a_finished_sso_targets_the_registered_acs_url_and_the_registered_audience() {
        let delivery = FinishHarness::new(NameIdFormat::EmailAddress, Vec::new())
            .expecting_consumption()
            .finish()
            .await
            .expect("a consumable saml code yields an assertion");

        assert_eq!(delivery.acs_url, acs_url(REGISTERED_ACS));
        assert!(
            delivery
                .signed_response
                .contains(&format!(r#"Destination="{REGISTERED_ACS}""#))
        );
        assert!(
            delivery
                .signed_response
                .contains(&format!("<saml:Audience>{SP_ENTITY_ID}</saml:Audience>"))
        );
    }

    #[tokio::test]
    async fn a_finished_sso_is_signed_and_carries_the_realm_certificate() {
        let delivery = FinishHarness::new(NameIdFormat::EmailAddress, Vec::new())
            .expecting_consumption()
            .finish()
            .await
            .expect("a consumable saml code yields an assertion");

        assert!(delivery.signed_response.contains("<ds:Signature"));
        assert!(delivery.signed_response.contains("<ds:X509Certificate>"));
    }

    #[tokio::test]
    async fn a_finished_sso_carries_the_mapped_attributes() {
        let delivery = FinishHarness::new(
            NameIdFormat::EmailAddress,
            vec![
                crate::domain::saml::entities::fixtures::mapper(
                    "email",
                    SamlAttributeSource::Email,
                ),
                crate::domain::saml::entities::fixtures::mapper(
                    "first_name",
                    SamlAttributeSource::FirstName,
                ),
            ],
        )
        .expecting_consumption()
        .finish()
        .await
        .expect("a consumable saml code yields an assertion");

        assert!(delivery.signed_response.contains(r#"Name="email""#));
        assert!(delivery.signed_response.contains(r#"Name="first_name""#));
        assert!(delivery.signed_response.contains("alice@example.com"));
    }

    #[tokio::test]
    async fn a_finished_sso_echoes_the_relay_state_the_service_provider_sent() {
        let mut harness = FinishHarness::new(NameIdFormat::EmailAddress, Vec::new());
        harness.session.state = Some("relay-me".to_string());

        let delivery = harness
            .expecting_consumption()
            .finish()
            .await
            .expect("a consumable saml code yields an assertion");

        assert_eq!(delivery.relay_state.as_deref(), Some("relay-me"));
    }

    #[tokio::test]
    async fn an_authorization_code_from_an_openid_connect_login_yields_no_assertion() {
        let mut harness = FinishHarness::new(NameIdFormat::EmailAddress, Vec::new());
        harness.session.protocol = AuthProtocol::OpenIdConnect;

        let rejection = refusal(
            harness.finish().await,
            "an openid-connect code must not be redeemable for an assertion",
        );

        assert!(matches!(rejection, CoreError::InvalidAuthorizationCode));
    }

    #[tokio::test]
    async fn an_already_consumed_authorization_code_yields_no_second_assertion() {
        let mut harness = FinishHarness::new(NameIdFormat::EmailAddress, Vec::new());
        harness.session.authenticated = true;

        let rejection = refusal(
            harness.finish().await,
            "a spent code must not mint a second assertion",
        );

        assert!(matches!(rejection, CoreError::InvalidAuthorizationCode));
    }

    #[tokio::test]
    async fn an_expired_authorization_code_yields_no_assertion() {
        let mut harness = FinishHarness::new(NameIdFormat::EmailAddress, Vec::new());
        harness.session.expires_at = Utc::now() - chrono::Duration::seconds(1);

        let rejection = refusal(
            harness.finish().await,
            "an expired session must not mint an assertion",
        );

        assert!(matches!(rejection, CoreError::SessionExpired));
    }

    #[tokio::test]
    async fn an_authorization_code_from_another_realm_yields_no_assertion() {
        let mut harness = FinishHarness::new(NameIdFormat::EmailAddress, Vec::new());
        harness.session.realm_id = RealmId::default();

        let rejection = refusal(
            harness.finish().await,
            "a code from another realm must not be signed with this realm's key",
        );

        assert!(matches!(rejection, CoreError::InvalidAuthorizationCode));
    }

    #[tokio::test]
    async fn an_account_of_another_realm_yields_no_assertion() {
        let mut harness = FinishHarness::new(NameIdFormat::EmailAddress, Vec::new());
        harness.user.realm_id = RealmId::default();

        let rejection = refusal(
            harness.finish().await,
            "an account of another realm must not be attested to this realm's service provider",
        );

        assert!(matches!(rejection, CoreError::InvalidAuthorizationCode));
    }

    #[tokio::test]
    async fn an_unknown_authorization_code_yields_no_assertion() {
        let mut harness = Harness::new().with_realm();

        harness
            .auth_session_repository
            .expect_get_by_code()
            .returning(|_| Box::pin(async move { Ok(None) }));

        let rejection = refusal(
            harness.build().finish_sso(finish_input()).await,
            "an unknown code must not mint an assertion",
        );

        assert!(matches!(rejection, CoreError::InvalidAuthorizationCode));
    }

    #[tokio::test]
    async fn a_login_that_never_completed_yields_no_assertion() {
        let mut harness = FinishHarness::new(NameIdFormat::EmailAddress, Vec::new());
        harness.session.user_id = None;

        let rejection = refusal(
            harness.finish().await,
            "a session with no authenticated user must not mint an assertion",
        );

        assert!(matches!(rejection, CoreError::InvalidAuthorizationCode));
    }

    #[tokio::test]
    async fn a_session_that_recorded_no_request_id_yields_no_assertion() {
        let mut harness = FinishHarness::new(NameIdFormat::EmailAddress, Vec::new());
        harness.session.nonce = None;

        let rejection = refusal(
            harness.finish().await,
            "an assertion that answers nothing could be replayed anywhere",
        );

        assert!(matches!(rejection, CoreError::InvalidSession));
    }

    #[tokio::test]
    async fn a_disabled_user_yields_no_assertion() {
        let mut harness = FinishHarness::new(NameIdFormat::EmailAddress, Vec::new());
        harness.user.enabled = false;

        let rejection = refusal(
            harness.finish().await,
            "a disabled user must not mint an assertion",
        );

        assert!(matches!(rejection, CoreError::UserDisabled));
    }

    #[tokio::test]
    async fn a_failed_lookup_of_the_code_never_reads_as_a_valid_login() {
        let mut harness = Harness::new().with_realm();

        harness
            .auth_session_repository
            .expect_get_by_code()
            .returning(|_| Box::pin(async move { Err(AuthenticationError::InternalServerError) }));

        let rejection = refusal(
            harness.build().finish_sso(finish_input()).await,
            "a lookup failure must not mint an assertion",
        );

        assert!(matches!(rejection, CoreError::MissingAuthorizationCode));
    }

    #[tokio::test]
    async fn a_finished_sso_completes_the_flow_its_authn_request_opened() {
        let harness = FinishHarness::new(NameIdFormat::EmailAddress, Vec::new())
            .under_a_compass_flow()
            .expecting_consumption();

        let flow_id = harness
            .session
            .compass_flow_id
            .expect("the fixture session runs under a compass flow");
        let user_id = harness.session.user_id;

        let (outcome, recorded) = harness.finish_recording().await;
        outcome.expect("a consumable saml code yields an assertion");

        let steps = recorded_steps(&recorded);
        assert_eq!(steps.len(), 1);
        assert_eq!(steps[0].flow_id.0, flow_id);
        assert_eq!(steps[0].step_name, FlowStepName::SamlAssertion);
        assert_eq!(steps[0].status, StepStatus::Success);
        assert_eq!(steps[0].error_message, None);

        let (status, recorded_user) =
            completion(&recorded).expect("an issued assertion closes the login");
        assert_eq!(status, &FlowStatus::Success);
        assert_eq!(recorded_user, &user_id);
    }

    #[tokio::test]
    async fn a_finished_sso_that_mints_no_assertion_completes_the_flow_as_a_failure() {
        let mut harness =
            FinishHarness::new(NameIdFormat::EmailAddress, Vec::new()).under_a_compass_flow();
        harness.user.enabled = false;

        let (outcome, recorded) = harness.finish_recording().await;
        let rejection = refusal(outcome, "a disabled user must not mint an assertion");
        assert!(matches!(rejection, CoreError::UserDisabled));

        let steps = recorded_steps(&recorded);
        assert_eq!(steps.len(), 1);
        assert_eq!(steps[0].step_name, FlowStepName::SamlAssertion);
        assert_eq!(steps[0].status, StepStatus::Failure);
        assert_eq!(steps[0].error_code.as_deref(), Some("UserDisabled"));

        let (status, _) = completion(&recorded).expect("a dead login must not stay pending");
        assert_eq!(status, &FlowStatus::Failure);
    }

    #[tokio::test]
    async fn an_authorization_code_from_an_openid_connect_login_leaves_its_flow_untouched() {
        let mut harness =
            FinishHarness::new(NameIdFormat::EmailAddress, Vec::new()).under_a_compass_flow();
        harness.session.protocol = AuthProtocol::OpenIdConnect;

        let (outcome, recorded) = harness.finish_recording().await;
        refusal(
            outcome,
            "an openid-connect code must not be redeemable for an assertion",
        );

        assert!(
            recorded.is_empty(),
            "a saml rejection must not write on a login another protocol still owns"
        );
    }

    #[tokio::test]
    async fn a_replayed_authorization_code_never_reopens_a_settled_flow() {
        let mut harness =
            FinishHarness::new(NameIdFormat::EmailAddress, Vec::new()).under_a_compass_flow();
        harness.session.authenticated = true;

        let (outcome, recorded) = harness.finish_recording().await;
        refusal(outcome, "a spent code must not mint a second assertion");

        assert!(
            recorded.is_empty(),
            "the first assertion already settled this flow"
        );
    }

    #[tokio::test]
    async fn spec_2098_9_only_rs256_certificates_are_listed_beside_another_active_key() {
        let service = Harness::new().with_realm().build();
        let (_, _, certificate) = signing_material();
        let body: String = certificate
            .lines()
            .filter(|line| !line.starts_with("-----"))
            .collect();

        let certificates = service
            .idp_signing_certificates(REALM_NAME.to_string())
            .await
            .expect("certificates");

        assert_eq!(certificates, [body]);
    }

    #[tokio::test]
    async fn spec_2098_9_an_assertion_is_signed_with_the_rs256_key_beside_another_active_key() {
        let delivery = FinishHarness::new(NameIdFormat::EmailAddress, Vec::new())
            .expecting_consumption()
            .finish()
            .await
            .expect("an assertion");
        let (_, _, certificate) = signing_material();
        let first_line = certificate.lines().nth(1).expect("certificate body");

        assert!(delivery.signed_response.contains("rsa-sha256"));
        assert!(delivery.signed_response.contains(first_line));
    }
}
