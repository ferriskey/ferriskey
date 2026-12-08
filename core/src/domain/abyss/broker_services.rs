use std::sync::Arc;

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, Utc};
use ferriskey_compass::{
    entities::{FlowStatus, FlowStepName},
    recorder::FlowRecorder,
    value_objects::StepOutcome,
};
use rand::RngExt;
use sha2::{Digest, Sha256};
use tracing::{error, instrument, warn};
use uuid::Uuid;

use crate::domain::abyss::identity_provider::broker::{
    BrokerAuthSessionRepository, BrokerCallbackInput, BrokerCallbackOutput, BrokerLoginInput,
    BrokerLoginOutput, BrokerService, BrokeredUserInfo, CreateBrokerAuthSessionRequest,
    CreateIdentityProviderLinkRequest, IdentityProviderLink, IdentityProviderLinkRepository,
    OAuthClient, OAuthProviderConfig, OAuthTokenResponse,
};
use crate::domain::abyss::identity_provider::{IdentityProvider, IdentityProviderRepository};
use crate::domain::authentication::assurance::{AuthenticationFactor, VerifiedFactor};
use crate::domain::authentication::entities::{
    AuthProtocol, AuthSession, AuthSessionParams, AuthenticationError,
};
use crate::domain::authentication::ports::{
    AdmitLoginInput, AuthSessionRepository, LoginAdmission, LoginAdmissionPort, OpenedSsoSession,
    SsoSessionPort,
};
use crate::domain::authentication::value_objects::CodeChallengeMethod;
use crate::domain::client::ports::{ClientRepository, RedirectUriRepository};
use crate::domain::client::redirect_uri_matching::redirect_uri_matches_any;
use crate::domain::common::entities::app_errors::CoreError;
use crate::domain::realm::entities::{RealmScope, Scoped, UnscopedOption};
use crate::domain::realm::ports::RealmRepository;
use crate::domain::user::entities::User;
use crate::domain::user::ports::UserRepository;
use crate::domain::user::value_objects::{CreateUserRequest, EmailReconciliation};

const ID_TOKEN_ALGORITHMS: &[jsonwebtoken::Algorithm] = &[
    jsonwebtoken::Algorithm::RS256,
    jsonwebtoken::Algorithm::RS384,
    jsonwebtoken::Algorithm::RS512,
    jsonwebtoken::Algorithm::PS256,
    jsonwebtoken::Algorithm::PS384,
    jsonwebtoken::Algorithm::PS512,
    jsonwebtoken::Algorithm::ES256,
    jsonwebtoken::Algorithm::ES384,
];

/// Implementation of the BrokerService trait
#[derive(Clone, Debug)]
pub struct BrokerServiceImpl<RR, IR, BR, LR, CR, RUR, UR, ASR, OC, ADM, SSO>
where
    RR: RealmRepository,
    IR: IdentityProviderRepository,
    BR: BrokerAuthSessionRepository,
    LR: IdentityProviderLinkRepository,
    CR: ClientRepository,
    RUR: RedirectUriRepository,
    UR: UserRepository,
    ASR: AuthSessionRepository,
    OC: OAuthClient,
    ADM: LoginAdmissionPort,
    SSO: SsoSessionPort,
{
    realm_repository: Arc<RR>,
    identity_provider_repository: Arc<IR>,
    broker_session_repository: Arc<BR>,
    link_repository: Arc<LR>,
    client_repository: Arc<CR>,
    redirect_uri_repository: Arc<RUR>,
    user_repository: Arc<UR>,
    auth_session_repository: Arc<ASR>,
    oauth_client: Arc<OC>,
    admission: Arc<ADM>,
    sso_session: Arc<SSO>,
    flow_recorder: FlowRecorder,
}

fn evaluate_redirect_uri(allowed: &[String], redirect_uri: &str) -> Result<(), CoreError> {
    if allowed.is_empty() {
        return Err(CoreError::RedirectUriNotFound);
    }

    if redirect_uri_matches_any(allowed.iter().map(String::as_str), redirect_uri) {
        Ok(())
    } else {
        Err(CoreError::InvalidRedirectUri)
    }
}

impl<RR, IR, BR, LR, CR, RUR, UR, ASR, OC, ADM, SSO>
    BrokerServiceImpl<RR, IR, BR, LR, CR, RUR, UR, ASR, OC, ADM, SSO>
where
    RR: RealmRepository,
    IR: IdentityProviderRepository,
    BR: BrokerAuthSessionRepository,
    LR: IdentityProviderLinkRepository,
    CR: ClientRepository,
    RUR: RedirectUriRepository,
    UR: UserRepository,
    ASR: AuthSessionRepository,
    OC: OAuthClient,
    ADM: LoginAdmissionPort,
    SSO: SsoSessionPort,
{
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        realm_repository: Arc<RR>,
        identity_provider_repository: Arc<IR>,
        broker_session_repository: Arc<BR>,
        link_repository: Arc<LR>,
        client_repository: Arc<CR>,
        redirect_uri_repository: Arc<RUR>,
        user_repository: Arc<UR>,
        auth_session_repository: Arc<ASR>,
        oauth_client: Arc<OC>,
        admission: Arc<ADM>,
        sso_session: Arc<SSO>,
        flow_recorder: FlowRecorder,
    ) -> Self {
        Self {
            realm_repository,
            identity_provider_repository,
            broker_session_repository,
            link_repository,
            client_repository,
            redirect_uri_repository,
            user_repository,
            auth_session_repository,
            oauth_client,
            admission,
            sso_session,
            flow_recorder,
        }
    }

    /// Generates a cryptographically secure random string
    fn generate_random_string(length: usize) -> String {
        let mut bytes = vec![0u8; length];
        rand::rng().fill(&mut bytes[..]);
        URL_SAFE_NO_PAD.encode(&bytes)
    }

    /// Generates a PKCE code verifier
    fn generate_pkce_verifier() -> String {
        Self::generate_random_string(32)
    }

    /// Generates a PKCE code challenge from a verifier
    fn generate_pkce_challenge(verifier: &str) -> String {
        let mut hasher = Sha256::new();
        hasher.update(verifier.as_bytes());
        let result = hasher.finalize();
        URL_SAFE_NO_PAD.encode(result)
    }

    /// Validates that the redirect URI is allowed for the client
    async fn validate_redirect_uri(
        &self,
        client_id: Uuid,
        redirect_uri: &str,
    ) -> Result<(), CoreError> {
        let redirect_uris = self
            .redirect_uri_repository
            .get_enabled_by_client_id(client_id)
            .await?;

        let values = redirect_uris
            .into_iter()
            .map(|uri| uri.value)
            .collect::<Vec<_>>();

        if let Err(error) = evaluate_redirect_uri(&values, redirect_uri) {
            warn!(
                %client_id,
                redirect_uri = %redirect_uri,
                error = %error,
                "Broker redirect URI validation failed"
            );
            return Err(error);
        }

        Ok(())
    }

    /// Builds the OAuth2 authorization URL for the IdP
    fn build_authorization_url(
        &self,
        config: &OAuthProviderConfig,
        callback_url: &str,
        broker_state: &str,
        code_challenge: Option<&str>,
        nonce: Option<&str>,
    ) -> String {
        let scopes = config.scopes.join(" ");

        let mut url = format!(
            "{}?client_id={}&redirect_uri={}&response_type=code&state={}",
            config.authorization_url,
            urlencoding::encode(&config.client_id),
            urlencoding::encode(callback_url),
            urlencoding::encode(broker_state),
        );

        // Add scopes
        if !scopes.is_empty() {
            url.push_str(&format!("&scope={}", urlencoding::encode(&scopes)));
        }

        // Add PKCE challenge if enabled
        if let Some(challenge) = code_challenge {
            url.push_str(&format!(
                "&code_challenge={}&code_challenge_method=S256",
                urlencoding::encode(challenge)
            ));
        }

        // Add nonce for OIDC
        if let Some(n) = nonce {
            url.push_str(&format!("&nonce={}", urlencoding::encode(n)));
        }

        url
    }

    /// Finds or creates a user based on the brokered user info
    async fn find_or_create_user(
        &self,
        scope: &RealmScope,
        idp: &Scoped<IdentityProvider>,
        user_info: &BrokeredUserInfo,
        access_token: Option<&str>,
    ) -> Result<(User, bool), CoreError> {
        let realm_id = scope.id();

        // 1. Check if user is already linked to this IdP
        if let Some(link) = self
            .link_repository
            .get_by_provider_and_external_id(idp, &user_info.subject)
            .await?
        {
            // get_by_id returns Result<User>, not Result<Option<User>>
            // If user doesn't exist, it returns an error
            let scoped_user = self
                .user_repository
                .get_by_id(link.user_id)
                .await
                .map_err(|_| CoreError::UserNotFound)?
                .in_realm(scope)?;

            // Update token if store_token is enabled
            if idp.get().store_token
                && let Some(token) = access_token
            {
                self.link_repository
                    .update_token(idp, link.id, Some(token.to_string()))
                    .await?;
            }

            let user = reconcile_linked_user_email(
                self.user_repository.as_ref(),
                idp,
                scoped_user,
                user_info,
            )
            .await?;

            return Ok((user, false));
        }

        if let Some(email) = &user_info.email
            && let Some(user) = self.user_repository.get_by_email(email, realm_id).await?
            && may_link_by_email(
                idp.get().trust_email,
                user_info.email_verified,
                user.email_verified,
            )
        {
            self.create_idp_link(&user, idp, user_info, access_token)
                .await?;
            return Ok((user, false));
        }

        if idp.get().link_only {
            return Err(CoreError::LinkOnlyUserNotFound);
        }

        // 4. Create new user
        let username = user_info.get_username(&idp.get().alias);

        let user = self
            .user_repository
            .create_user(CreateUserRequest {
                id: None,
                realm_id,
                client_id: None,
                username,
                firstname: user_info.given_name.clone(),
                lastname: user_info.family_name.clone(),
                email: user_info.email.clone(),
                email_verified: user_info.email_verified.unwrap_or(false) && idp.get().trust_email,
                enabled: true,
            })
            .await?;

        // 5. Create IdP link
        self.create_idp_link(&user, idp, user_info, access_token)
            .await?;

        Ok((user, true))
    }

    /// Creates a link between a user and an identity provider
    async fn create_idp_link(
        &self,
        user: &User,
        idp: &Scoped<IdentityProvider>,
        user_info: &BrokeredUserInfo,
        access_token: Option<&str>,
    ) -> Result<IdentityProviderLink, CoreError> {
        let token = if idp.get().store_token {
            access_token.map(|t| t.to_string())
        } else {
            None
        };

        let request = CreateIdentityProviderLinkRequest {
            user_id: user.id,
            identity_provider_id: idp.get().id.into(),
            identity_provider_user_id: user_info.subject.clone(),
            identity_provider_username: user_info
                .preferred_username
                .clone()
                .or_else(|| user_info.email.clone())
                .unwrap_or_else(|| user_info.subject.clone()),
            token,
        };

        self.link_repository.create(request).await
    }

    async fn verify_id_token(
        &self,
        id_token: &str,
        config: &OAuthProviderConfig,
        expected_nonce: Option<&str>,
    ) -> Result<serde_json::Value, CoreError> {
        let jwks_url = config
            .jwks_url
            .as_deref()
            .ok_or(CoreError::InvalidIdToken)?;
        let issuer = config.issuer.as_deref().ok_or(CoreError::InvalidIdToken)?;

        let jwks = self.oauth_client.fetch_jwks(jwks_url).await?;

        verify_id_token_against_jwks(id_token, &jwks, issuer, &config.client_id, expected_nonce)
    }
}

fn verify_id_token_against_jwks(
    id_token: &str,
    jwks: &serde_json::Value,
    issuer: &str,
    audience: &str,
    expected_nonce: Option<&str>,
) -> Result<serde_json::Value, CoreError> {
    let header = jsonwebtoken::decode_header(id_token).map_err(|e| {
        warn!("id_token header is not decodable: {e}");
        CoreError::InvalidIdToken
    })?;

    let jwk_set: jsonwebtoken::jwk::JwkSet = serde_json::from_value(jwks.clone()).map_err(|e| {
        warn!("JWKS document is not a valid key set: {e}");
        CoreError::InvalidIdToken
    })?;

    if !ID_TOKEN_ALGORITHMS.contains(&header.alg) {
        warn!(
            "id_token declares algorithm {:?}, which is not accepted",
            header.alg
        );
        return Err(CoreError::InvalidIdToken);
    }

    let jwk = match header.kid.as_deref() {
        Some(kid) => jwk_set.find(kid),
        None => jwk_set.keys.first(),
    }
    .ok_or_else(|| {
        warn!("no JWKS key matches the id_token header");
        CoreError::InvalidIdToken
    })?;

    if let Some(key_alg) = jwk.common.key_algorithm
        && key_alg.to_string() != format!("{:?}", header.alg)
    {
        warn!("id_token algorithm does not match the JWKS key it selected");
        return Err(CoreError::InvalidIdToken);
    }

    let key = jsonwebtoken::DecodingKey::from_jwk(jwk).map_err(|e| {
        warn!("JWKS key is unusable: {e}");
        CoreError::InvalidIdToken
    })?;

    let mut validation = jsonwebtoken::Validation::new(header.alg);
    validation.set_issuer(&[issuer]);
    validation.set_audience(&[audience]);
    validation.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
    validation.validate_exp = true;

    let data =
        jsonwebtoken::decode::<serde_json::Value>(id_token, &key, &validation).map_err(|e| {
            warn!("id_token verification failed: {e}");
            CoreError::InvalidIdToken
        })?;

    let claims = data.claims;

    if let Some(azp) = claims.get("azp")
        && azp.as_str() != Some(audience)
    {
        warn!("id_token was issued to another authorized party");
        return Err(CoreError::InvalidIdToken);
    }

    if let Some(expected) = expected_nonce {
        let presented = claims["nonce"].as_str();
        if presented != Some(expected) {
            warn!("id_token nonce does not match the one sent to the provider");
            return Err(CoreError::InvalidIdToken);
        }
    }

    Ok(claims)
}

fn user_info_from_claims(claims: serde_json::Value) -> Result<BrokeredUserInfo, CoreError> {
    Ok(BrokeredUserInfo {
        subject: claims["sub"]
            .as_str()
            .ok_or(CoreError::InvalidIdToken)?
            .to_string(),
        email: claims["email"].as_str().map(|s| s.to_string()),
        email_verified: BrokeredUserInfo::email_verified_claim(&claims["email_verified"]),
        name: claims["name"].as_str().map(|s| s.to_string()),
        given_name: claims["given_name"].as_str().map(|s| s.to_string()),
        family_name: claims["family_name"].as_str().map(|s| s.to_string()),
        preferred_username: claims["preferred_username"].as_str().map(|s| s.to_string()),
        picture: claims["picture"].as_str().map(|s| s.to_string()),
    })
}

fn complete_email_from_userinfo(
    mut from_token: BrokeredUserInfo,
    from_userinfo: BrokeredUserInfo,
) -> BrokeredUserInfo {
    if from_userinfo.subject != from_token.subject {
        warn!("userinfo subject does not match the id_token subject, ignoring userinfo");
        return from_token;
    }

    match (&from_token.email, from_userinfo.email) {
        (None, upstream_email @ Some(_)) => {
            from_token.email = upstream_email;
            from_token.email_verified = from_userinfo.email_verified;
        }
        (Some(token_email), Some(upstream_email))
            if token_email.eq_ignore_ascii_case(&upstream_email) =>
        {
            from_token.email_verified = from_userinfo.email_verified;
        }
        _ => {}
    }

    from_token
}

fn session_continues_login(
    session: &AuthSession,
    client_id: Uuid,
    input: &BrokerLoginInput,
    now: DateTime<Utc>,
) -> bool {
    let state_of = |state: &Option<String>| state.clone().filter(|state| !state.is_empty());

    session.client_id == client_id
        && session.redirect_uri == input.redirect_uri
        && state_of(&session.state) == state_of(&input.state)
        && session.code.is_none()
        && session.expires_at > now
}

fn broker_session_expiry(resumed: Option<&AuthSession>, now: DateTime<Utc>) -> DateTime<Utc> {
    let own = now + chrono::Duration::minutes(10);

    resumed.map_or(own, |session| session.expires_at.min(own))
}

async fn resumable_session<ASR>(
    sessions: &ASR,
    scope: &RealmScope,
    client_id: Uuid,
    input: &BrokerLoginInput,
) -> Result<Option<AuthSession>, CoreError>
where
    ASR: AuthSessionRepository,
{
    let Some(session_id) = input.cookie_session_id else {
        return Ok(None);
    };

    if input.code_challenge.is_some() {
        return Ok(None);
    }

    let session = match sessions.get_by_session_code(session_id).await {
        Ok(session) => session,
        Err(AuthenticationError::NotFound) => return Ok(None),
        Err(error) => return Err(error.into()),
    };

    let Ok(session) = session.in_realm(scope) else {
        return Ok(None);
    };

    let session = session.into_inner();

    Ok(session_continues_login(&session, client_id, input, Utc::now()).then_some(session))
}

enum CodeTarget {
    Existing(Uuid),
    New(Box<AuthSession>),
}

#[derive(Debug, PartialEq, Eq)]
enum CodeIssue {
    Issued {
        sso_session: OpenedSsoSession,
    },
    ConsentRequired {
        redirect_url: String,
        browser_session_id: Option<Uuid>,
    },
}

#[allow(clippy::too_many_arguments)]
async fn issue_login_code<ASR, ADM, SSO>(
    sessions: &ASR,
    admission: &ADM,
    sso: &SSO,
    scope: &RealmScope,
    user_id: Uuid,
    target: CodeTarget,
    webapp_base_url: &str,
    authorization_code: &str,
    compass_flow_id: Option<Uuid>,
) -> Result<CodeIssue, CoreError>
where
    ASR: AuthSessionRepository,
    ADM: LoginAdmissionPort,
    SSO: SsoSessionPort,
{
    let brokered = VerifiedFactor::now(user_id, AuthenticationFactor::IdentityProvider);
    let (auth_session, opened_here) = match target {
        CodeTarget::Existing(auth_session_id) => {
            let mut auth_session = sessions
                .get_by_session_code(auth_session_id)
                .await?
                .in_realm(scope)
                .map_err(|_| CoreError::SessionNotFound)?
                .into_inner();
            if auth_session.expires_at <= Utc::now() {
                return Err(CoreError::SessionExpired);
            }
            sessions
                .record_verified_factor(auth_session_id, brokered)
                .await?;
            auth_session.verified_factors.push(brokered);
            (auth_session, false)
        }
        CodeTarget::New(mut auth_session) => {
            auth_session.verified_factors.push(brokered);
            sessions.create(&auth_session).await?;
            (*auth_session, true)
        }
    };

    let auth_session_id = auth_session.id;
    let client_id = auth_session.client_id;
    let remember_me = auth_session.remember_me;
    let reauth_session_id = auth_session.reauth_session_id;
    let factors = auth_session.factors_of(user_id);
    let admitted = admission
        .admit(AdmitLoginInput {
            user_id,
            auth_session,
            scope: scope.clone(),
            webapp_base_url: webapp_base_url.to_string(),
        })
        .await?;

    if let LoginAdmission::ConsentRequired { redirect_url } = admitted {
        return Ok(CodeIssue::ConsentRequired {
            redirect_url,
            browser_session_id: opened_here.then_some(auth_session_id),
        });
    }

    let sso_session = sso
        .open_for_login(
            scope,
            user_id,
            client_id,
            remember_me,
            reauth_session_id,
            factors,
        )
        .await?;

    sessions
        .complete_login(
            auth_session_id,
            authorization_code.to_string(),
            user_id,
            sso_session.session_id,
        )
        .await?;
    if let Some(flow_id) = compass_flow_id.filter(|_| !opened_here) {
        sessions
            .update_compass_flow_id(auth_session_id, flow_id)
            .await?;
    }

    Ok(CodeIssue::Issued { sso_session })
}

impl<RR, IR, BR, LR, CR, RUR, UR, ASR, OC, ADM, SSO> BrokerService
    for BrokerServiceImpl<RR, IR, BR, LR, CR, RUR, UR, ASR, OC, ADM, SSO>
where
    RR: RealmRepository,
    IR: IdentityProviderRepository,
    BR: BrokerAuthSessionRepository,
    LR: IdentityProviderLinkRepository,
    CR: ClientRepository,
    RUR: RedirectUriRepository,
    UR: UserRepository,
    ASR: AuthSessionRepository,
    OC: OAuthClient,
    ADM: LoginAdmissionPort,
    SSO: SsoSessionPort,
{
    #[instrument(
        skip(self, input),
        fields(
            realm.name = %input.realm_name,
            provider.alias = %input.alias,
            client.id = %input.client_id,
        )
    )]
    async fn initiate_login(
        &self,
        input: BrokerLoginInput,
    ) -> Result<BrokerLoginOutput, CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;

        let client = self
            .client_repository
            .get_by_client_id(input.client_id.clone(), scope.id())
            .await
            .map_err(|_| CoreError::ClientNotFound)?
            .in_realm(&scope)?
            .into_inner();

        self.validate_redirect_uri(client.id, &input.redirect_uri)
            .await?;

        // 3. Get identity provider by alias
        let idp = self
            .identity_provider_repository
            .get_identity_provider_by_realm_and_alias(scope.id(), &input.alias)
            .await?
            .ok_or(CoreError::ProviderNotFound)?;

        if !idp.enabled {
            return Err(CoreError::ProviderDisabled);
        }

        let challenge_method = input
            .code_challenge_method
            .as_deref()
            .map(|method| {
                method
                    .parse::<CodeChallengeMethod>()
                    .map_err(|_| CoreError::InvalidRequest)
            })
            .transpose()?;

        let resumed = resumable_session(
            self.auth_session_repository.as_ref(),
            &scope,
            client.id,
            &input,
        )
        .await?;

        let (has_challenge, effective_method) = match &resumed {
            Some(session) => (
                session.code_challenge.is_some(),
                session.code_challenge_method.clone(),
            ),
            None => (input.code_challenge.is_some(), challenge_method),
        };

        if client.require_pkce
            && !(has_challenge && effective_method == Some(CodeChallengeMethod::S256))
        {
            return Err(CoreError::PkceRequired);
        }

        // 4. Parse OAuth config from idp.config
        let oauth_config: OAuthProviderConfig = idp.config.clone().try_into().map_err(|e| {
            error!("error: {e}");
            e
        })?;

        // 5. Generate secure random state for CSRF protection
        let broker_state = Self::generate_random_string(32);

        // 6. Generate PKCE if enabled
        let (code_verifier, code_challenge) = if oauth_config.use_pkce.unwrap_or(false) {
            let verifier = Self::generate_pkce_verifier();
            let challenge = Self::generate_pkce_challenge(&verifier);
            (Some(verifier), Some(challenge))
        } else {
            (None, None)
        };

        // 7. Create broker session
        let request = CreateBrokerAuthSessionRequest {
            realm_id: scope.id().into(),
            identity_provider_id: idp.id.into(),
            client_id: client.id,
            redirect_uri: input.redirect_uri.clone(),
            response_type: input.response_type.clone(),
            scope: input.scope.clone().unwrap_or_default(),
            state: input.state.clone(),
            nonce: input.nonce.clone(),
            broker_state: broker_state.clone(),
            code_verifier,
            code_challenge: input.code_challenge.clone(),
            code_challenge_method: input.code_challenge_method.clone(),
            auth_session_id: resumed.as_ref().map(|session| session.id),
            expires_at: broker_session_expiry(resumed.as_ref(), Utc::now()),
        };

        let broker_session = self.broker_session_repository.create(request).await?;

        // 8. Build IdP authorization URL
        let callback_url = format!(
            "{}/realms/{}/broker/{}/endpoint",
            input.base_url, input.realm_name, input.alias
        );

        let authorization_url = self.build_authorization_url(
            &oauth_config,
            &callback_url,
            &broker_state,
            code_challenge.as_deref(),
            input.nonce.as_deref(),
        );

        Ok(BrokerLoginOutput {
            authorization_url,
            broker_session_id: broker_session.id,
        })
    }

    #[instrument(
        skip(self, input),
        fields(
            realm.name = %input.realm_name,
            provider.alias = %input.alias,
        )
    )]
    async fn handle_callback(
        &self,
        input: BrokerCallbackInput,
    ) -> Result<BrokerCallbackOutput, CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;

        // 1. Handle IdP errors - redirect to client with error
        if let Some(error) = &input.error {
            let broker_session = self
                .broker_session_repository
                .get_by_broker_state(&input.state)
                .await?
                .in_realm(&scope)
                .map_err(|_| CoreError::BrokerSessionNotFound)?
                .ok_or(CoreError::BrokerSessionNotFound)?;

            let error_desc = input.error_description.as_deref().unwrap_or("");
            let mut redirect_url = broker_session.get().redirect_uri.clone();
            redirect_url.push_str(&format!(
                "?error={}&error_description={}",
                urlencoding::encode(error),
                urlencoding::encode(error_desc)
            ));
            if let Some(state) = &broker_session.get().state {
                redirect_url.push_str(&format!("&state={}", urlencoding::encode(state)));
            }

            // Clean up the broker session
            self.broker_session_repository
                .delete(&broker_session)
                .await?;

            return Err(CoreError::IdpAuthenticationFailed(format!(
                "{}: {}",
                error, error_desc
            )));
        }

        // 2. Validate code is present
        let code = input
            .code
            .as_ref()
            .ok_or(CoreError::MissingAuthorizationCode)?;

        // 3. Lookup broker session by state
        let broker_session = self
            .broker_session_repository
            .get_by_broker_state(&input.state)
            .await?
            .in_realm(&scope)
            .map_err(|_| CoreError::BrokerSessionNotFound)?
            .ok_or(CoreError::BrokerSessionNotFound)?;

        let session = broker_session.get();

        if input.initiated_session_id != Some(session.id) {
            warn!("refused a broker callback: this browser did not start the login");
            return Err(CoreError::BrokerSessionNotFound);
        }

        // 4. Check expiration
        if session.is_expired() {
            self.broker_session_repository
                .delete(&broker_session)
                .await?;
            return Err(CoreError::BrokerSessionExpired);
        }

        // 5. Resolve realm and IdP
        let realm = scope.realm().clone();

        let idp = self
            .identity_provider_repository
            .get_identity_provider_by_id(session.identity_provider_id.into())
            .await?
            .ok_or(CoreError::ProviderNotFound)?
            .in_realm(&scope)?;

        let client = self
            .client_repository
            .get_by_id(scope.id(), session.client_id)
            .await?
            .in_realm(&scope)?
            .into_inner();

        let mut oauth_config: OAuthProviderConfig = idp.get().config.clone().try_into()?;
        oauth_config.provider_id = Some(idp.get().provider_id.clone());

        // Start compass flow for broker authentication
        let flow_id = self.flow_recorder.start_flow(
            &realm,
            Some(client.client_id.clone()),
            format!("broker_{}", idp.get().alias),
            input.ip_address.clone(),
            input.user_agent.clone(),
        );

        // Step 1: IdP Redirect (the user was redirected to the external IdP)
        self.flow_recorder.record_step(
            flow_id.clone(),
            FlowStepName::IdpRedirect,
            StepOutcome::success(),
        );

        // 6. Exchange authorization code for tokens (IdP callback)
        let callback_url = format!(
            "{}/realms/{}/broker/{}/endpoint",
            input.base_url,
            scope.name(),
            idp.get().alias
        );

        // Only the IdP's own error fields. The callback also carries `code` and
        // `state`; those are credentials, not diagnostics, and the dashboard
        // renders whatever lands in this column.
        let idp_error = [
            input.error.as_ref().map(|e| format!("error={e}")),
            input
                .error_description
                .as_ref()
                .map(|d| format!("error_description={d}")),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
        let idp_error = (!idp_error.is_empty()).then(|| idp_error.join("&"));

        let cred_start = Utc::now();
        let token_response = match self
            .oauth_client
            .exchange_code(
                &oauth_config.token_url,
                code,
                &callback_url,
                &oauth_config.client_id,
                &oauth_config.client_secret,
                session.code_verifier.as_deref(),
            )
            .await
        {
            Ok(response) => {
                let duration = (Utc::now() - cred_start).num_milliseconds();
                // Step 2: IdP Callback (received tokens from external IdP)
                self.flow_recorder.record_step(
                    flow_id.clone(),
                    FlowStepName::IdpCallback,
                    StepOutcome::success()
                        .with_duration(duration)
                        .with_details(serde_json::json!({ "provider": idp.get().alias })),
                );
                response
            }
            Err(e) => {
                let duration = (Utc::now() - cred_start).num_milliseconds();
                self.flow_recorder.record_step(
                    flow_id.clone(),
                    FlowStepName::IdpCallback,
                    StepOutcome::failure(format!("{:?}", e))
                        .with_duration(duration)
                        .with_message(idp_error),
                );
                self.flow_recorder
                    .complete_flow(flow_id, FlowStatus::Failure, duration, None);
                return Err(e);
            }
        };

        // 7. Extract user info from tokens
        let user_info = self
            .extract_user_info(&oauth_config, &token_response, session.nonce.as_deref())
            .await?;

        // 8. Find or create user
        let (user, is_new_user) = self
            .find_or_create_user(&scope, &idp, &user_info, Some(&token_response.access_token))
            .await?;

        if !user.enabled {
            return Err(CoreError::UserDisabled);
        }

        // 9. Create or update auth session with authorization code
        let authorization_code = Self::generate_random_string(32);

        let target = match session.auth_session_id {
            Some(auth_session_id) => CodeTarget::Existing(auth_session_id),
            None => {
                let challenge_method = session
                    .code_challenge_method
                    .as_deref()
                    .map(|method| {
                        method.parse::<CodeChallengeMethod>().map_err(|_| {
                            warn!("broker session carries an unusable code_challenge_method");
                            CoreError::InvalidRequest
                        })
                    })
                    .transpose()?;

                CodeTarget::New(Box::new(AuthSession::new(AuthSessionParams {
                    realm_id: scope.id(),
                    client_id: session.client_id,
                    protocol: AuthProtocol::OpenIdConnect,
                    redirect_uri: session.redirect_uri.clone(),
                    response_type: Some(session.response_type.clone()),
                    scope: Some(session.scope.clone()),
                    state: session.state.clone(),
                    nonce: session.nonce.clone(),
                    user_id: Some(user.id),
                    code: None,
                    authenticated: false,
                    webauthn_challenge: None,
                    webauthn_challenge_issued_at: None,
                    compass_flow_id: flow_id.as_ref().map(|id| id.0),
                    code_challenge: session.code_challenge.clone(),
                    code_challenge_method: challenge_method,
                    prompt_consent: false,
                    issuer: None,
                    resource: None,
                    max_age: None,
                    acr_values: None,
                    acr_essential: false,
                })))
            }
        };

        let issue = issue_login_code(
            self.auth_session_repository.as_ref(),
            self.admission.as_ref(),
            self.sso_session.as_ref(),
            &scope,
            user.id,
            target,
            &input.webapp_base_url,
            &authorization_code,
            flow_id.as_ref().map(|id| id.0),
        )
        .await?;

        // 10. Clean up broker session
        self.broker_session_repository
            .delete(&broker_session)
            .await?;

        let sso_session = match issue {
            CodeIssue::Issued { sso_session } => sso_session,
            CodeIssue::ConsentRequired {
                redirect_url,
                browser_session_id,
            } => {
                return Ok(BrokerCallbackOutput {
                    redirect_url,
                    authorization_code: None,
                    user_id: user.id,
                    is_new_user,
                    client_id: client.client_id,
                    browser_session_id,
                    sso_session: None,
                });
            }
        };

        // 11. Build redirect URL back to client
        let mut redirect_url = session.redirect_uri.clone();
        redirect_url.push_str(&format!(
            "?code={}",
            urlencoding::encode(&authorization_code)
        ));
        if let Some(state) = &session.state {
            redirect_url.push_str(&format!("&state={}", urlencoding::encode(state)));
        }

        Ok(BrokerCallbackOutput {
            redirect_url,
            authorization_code: Some(authorization_code),
            user_id: user.id,
            is_new_user,
            client_id: client.client_id,
            browser_session_id: None,
            sso_session: Some(sso_session),
        })
    }

    async fn extract_user_info(
        &self,
        config: &OAuthProviderConfig,
        token_response: &OAuthTokenResponse,
        expected_nonce: Option<&str>,
    ) -> Result<BrokeredUserInfo, CoreError> {
        if let Some(id_token) = &token_response.id_token
            && config.jwks_url.is_some()
            && config.issuer.is_some()
        {
            let claims = self
                .verify_id_token(id_token, config, expected_nonce)
                .await?;
            let from_token = user_info_from_claims(claims)?;

            if from_token.email_verified.is_some() {
                return Ok(from_token);
            }
            let Some(userinfo_url) = &config.userinfo_url else {
                return Ok(from_token);
            };

            return match self
                .oauth_client
                .fetch_userinfo(
                    userinfo_url,
                    &token_response.access_token,
                    config.provider_id.as_deref(),
                )
                .await
            {
                Ok(from_userinfo) => Ok(complete_email_from_userinfo(from_token, from_userinfo)),
                Err(error) => {
                    warn!(%error, "userinfo lookup for email_verified failed, keeping id_token claims");
                    Ok(from_token)
                }
            };
        }

        // Fall back to userinfo endpoint
        if let Some(userinfo_url) = &config.userinfo_url {
            return self
                .oauth_client
                .fetch_userinfo(
                    userinfo_url,
                    &token_response.access_token,
                    config.provider_id.as_deref(),
                )
                .await;
        }

        Err(CoreError::IdpUserInfoFailed(
            "No ID token and no userinfo endpoint configured".to_string(),
        ))
    }
}

fn plan_linked_email_update(
    user: &User,
    idp: &IdentityProvider,
    user_info: &BrokeredUserInfo,
) -> Option<EmailReconciliation> {
    if !idp.trust_email {
        return None;
    }

    let upstream_verified = user_info.email_verified.unwrap_or(false);
    match (&user.email, &user_info.email) {
        (Some(local_email), Some(upstream_email))
            if !user.email_verified
                && upstream_verified
                && local_email.eq_ignore_ascii_case(upstream_email) =>
        {
            Some(EmailReconciliation::VerifyMatching {
                email: local_email.clone(),
            })
        }
        (None, Some(upstream_email)) => Some(EmailReconciliation::BackfillMissing {
            email: upstream_email.clone(),
            verified: upstream_verified,
        }),
        _ => None,
    }
}

async fn reconcile_linked_user_email<UR>(
    users: &UR,
    idp: &Scoped<IdentityProvider>,
    scoped_user: Scoped<User>,
    user_info: &BrokeredUserInfo,
) -> Result<User, CoreError>
where
    UR: UserRepository,
{
    let Some(plan) = plan_linked_email_update(scoped_user.get(), idp.get(), user_info) else {
        return Ok(scoped_user.into_inner());
    };

    let is_backfill = match &plan {
        EmailReconciliation::VerifyMatching { .. } => false,
        EmailReconciliation::BackfillMissing { email, .. } => {
            if users
                .get_by_email(email, scoped_user.get().realm_id)
                .await?
                .is_some()
            {
                return Ok(scoped_user.into_inner());
            }
            true
        }
    };

    match users.reconcile_email(&scoped_user, plan).await {
        Ok(mut updated) => {
            let previous = scoped_user.into_inner();
            updated.required_actions = previous.required_actions;
            updated.realm = previous.realm;
            Ok(updated)
        }
        Err(CoreError::EmailAlreadyExists) if is_backfill => Ok(scoped_user.into_inner()),
        Err(error) => Err(error),
    }
}

fn may_link_by_email(
    trust_email: bool,
    upstream_email_verified: Option<bool>,
    local_email_verified: bool,
) -> bool {
    trust_email && upstream_email_verified.unwrap_or(false) && local_email_verified
}

#[cfg(test)]
mod tests {
    use super::*;

    use chrono::Duration;
    use ferriskey_security::jwt::entities::JwtKeyPair;
    use uuid::Uuid;

    const ISSUER: &str = "https://idp.example.com";
    const AUDIENCE: &str = "ferriskey-client";

    struct IdpKey {
        encoding: jsonwebtoken::EncodingKey,
        jwks: serde_json::Value,
    }

    fn idp_key(kid: &str) -> IdpKey {
        let (private_pem, public_pem) = JwtKeyPair::generate().expect("generate rsa key");
        let key_pair =
            JwtKeyPair::from_pem(&private_pem, &public_pem, "", Uuid::nil(), Uuid::nil())
                .expect("idp key pair");
        let public = key_pair.to_jwk_key().expect("idp jwk");
        let encoding = key_pair.encoding_key;
        let jwks = serde_json::json!({
            "keys": [{
                "kty": "RSA",
                "use": "sig",
                "kid": kid,
                "alg": "RS256",
                "n": public.n,
                "e": public.e,
            }]
        });

        IdpKey { encoding, jwks }
    }

    fn sign(key: &IdpKey, kid: &str, claims: serde_json::Value) -> String {
        let mut header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::RS256);
        header.kid = Some(kid.to_string());
        jsonwebtoken::encode(&header, &claims, &key.encoding).expect("sign id_token")
    }

    fn claims(overrides: serde_json::Value) -> serde_json::Value {
        let mut base = serde_json::json!({
            "sub": "idp-user-1",
            "iss": ISSUER,
            "aud": AUDIENCE,
            "exp": (Utc::now() + Duration::minutes(5)).timestamp(),
            "iat": Utc::now().timestamp(),
            "nonce": "the-nonce",
        });

        for (k, v) in overrides.as_object().expect("object").iter() {
            base[k] = v.clone();
        }

        base
    }

    fn claims_without(name: &str) -> serde_json::Value {
        let mut base = claims(serde_json::json!({}));
        base.as_object_mut().expect("object").remove(name);
        base
    }

    #[test]
    fn an_account_is_linked_by_email_only_when_every_side_vouches_for_it() {
        let cases = [
            (true, Some(true), true, true),
            (true, Some(true), false, false),
            (true, Some(false), true, false),
            (true, None, true, false),
            (false, Some(true), true, false),
        ];

        for (trust_email, upstream_verified, local_verified, expected) in cases {
            assert_eq!(
                may_link_by_email(trust_email, upstream_verified, local_verified),
                expected,
                "trust_email={trust_email} upstream={upstream_verified:?} local={local_verified}"
            );
        }
    }

    #[test]
    fn a_token_without_an_issuer_is_refused() {
        let key = idp_key("kid-1");
        let token = sign(&key, "kid-1", claims_without("iss"));

        let result =
            verify_id_token_against_jwks(&token, &key.jwks, ISSUER, AUDIENCE, Some("the-nonce"));

        assert!(matches!(result, Err(CoreError::InvalidIdToken)));
    }

    #[test]
    fn a_token_without_an_audience_is_refused() {
        let key = idp_key("kid-1");
        let token = sign(&key, "kid-1", claims_without("aud"));

        let result =
            verify_id_token_against_jwks(&token, &key.jwks, ISSUER, AUDIENCE, Some("the-nonce"));

        assert!(matches!(result, Err(CoreError::InvalidIdToken)));
    }

    #[test]
    fn a_token_without_a_subject_is_refused() {
        let key = idp_key("kid-1");
        let token = sign(&key, "kid-1", claims_without("sub"));

        let result =
            verify_id_token_against_jwks(&token, &key.jwks, ISSUER, AUDIENCE, Some("the-nonce"));

        assert!(matches!(result, Err(CoreError::InvalidIdToken)));
    }

    #[test]
    fn a_token_authorized_for_another_party_is_refused() {
        let key = idp_key("kid-1");
        let token = sign(
            &key,
            "kid-1",
            claims(serde_json::json!({ "aud": [AUDIENCE, "other-app"], "azp": "other-app" })),
        );

        let result =
            verify_id_token_against_jwks(&token, &key.jwks, ISSUER, AUDIENCE, Some("the-nonce"));

        assert!(matches!(result, Err(CoreError::InvalidIdToken)));
    }

    #[test]
    fn a_token_authorized_for_this_client_is_accepted() {
        let key = idp_key("kid-1");
        let token = sign(
            &key,
            "kid-1",
            claims(serde_json::json!({ "aud": [AUDIENCE, "other-app"], "azp": AUDIENCE })),
        );

        let result =
            verify_id_token_against_jwks(&token, &key.jwks, ISSUER, AUDIENCE, Some("the-nonce"));

        assert!(result.is_ok(), "{result:?}");
    }

    #[test]
    fn a_well_formed_id_token_is_accepted() {
        let key = idp_key("kid-1");
        let token = sign(&key, "kid-1", claims(serde_json::json!({})));

        let verified =
            verify_id_token_against_jwks(&token, &key.jwks, ISSUER, AUDIENCE, Some("the-nonce"))
                .expect("a token signed by the advertised key must verify");

        assert_eq!(verified["sub"], "idp-user-1");
    }

    #[test]
    fn a_token_signed_by_another_key_is_refused() {
        let key = idp_key("kid-1");
        let impostor = idp_key("kid-1");
        let token = sign(&impostor, "kid-1", claims(serde_json::json!({})));

        let result =
            verify_id_token_against_jwks(&token, &key.jwks, ISSUER, AUDIENCE, Some("the-nonce"));

        assert!(matches!(result, Err(CoreError::InvalidIdToken)));
    }

    #[test]
    fn a_token_from_another_issuer_is_refused() {
        let key = idp_key("kid-1");
        let token = sign(
            &key,
            "kid-1",
            claims(serde_json::json!({ "iss": "https://evil.example.com" })),
        );

        let result =
            verify_id_token_against_jwks(&token, &key.jwks, ISSUER, AUDIENCE, Some("the-nonce"));

        assert!(matches!(result, Err(CoreError::InvalidIdToken)));
    }

    #[test]
    fn a_token_for_another_audience_is_refused() {
        let key = idp_key("kid-1");
        let token = sign(
            &key,
            "kid-1",
            claims(serde_json::json!({ "aud": "someone-else" })),
        );

        let result =
            verify_id_token_against_jwks(&token, &key.jwks, ISSUER, AUDIENCE, Some("the-nonce"));

        assert!(matches!(result, Err(CoreError::InvalidIdToken)));
    }

    #[test]
    fn an_expired_token_is_refused() {
        let key = idp_key("kid-1");
        let expired = (Utc::now() - Duration::hours(1)).timestamp();
        let token = sign(&key, "kid-1", claims(serde_json::json!({ "exp": expired })));

        let result =
            verify_id_token_against_jwks(&token, &key.jwks, ISSUER, AUDIENCE, Some("the-nonce"));

        assert!(matches!(result, Err(CoreError::InvalidIdToken)));
    }

    #[test]
    fn a_replayed_nonce_is_refused() {
        let key = idp_key("kid-1");
        let token = sign(
            &key,
            "kid-1",
            claims(serde_json::json!({ "nonce": "a-different-login" })),
        );

        let result =
            verify_id_token_against_jwks(&token, &key.jwks, ISSUER, AUDIENCE, Some("the-nonce"));

        assert!(matches!(result, Err(CoreError::InvalidIdToken)));
    }

    #[test]
    fn a_token_naming_an_unknown_key_is_refused() {
        let key = idp_key("kid-1");
        let token = sign(&key, "kid-unknown", claims(serde_json::json!({})));

        let result =
            verify_id_token_against_jwks(&token, &key.jwks, ISSUER, AUDIENCE, Some("the-nonce"));

        assert!(matches!(result, Err(CoreError::InvalidIdToken)));
    }

    #[test]
    fn evaluate_redirect_uri_returns_not_found_when_allowed_list_is_empty() {
        let result = evaluate_redirect_uri(&[], "https://app.example/cb");

        assert!(matches!(result, Err(CoreError::RedirectUriNotFound)));
    }

    #[test]
    fn evaluate_redirect_uri_returns_invalid_when_no_entries_match() {
        let allowed = vec!["https://other.example/cb".to_string()];

        let result = evaluate_redirect_uri(&allowed, "https://app.example/cb");

        assert!(matches!(result, Err(CoreError::InvalidRedirectUri)));
    }

    #[test]
    fn evaluate_redirect_uri_accepts_exact_match() {
        let allowed = vec!["https://app.example/cb".to_string()];

        let result = evaluate_redirect_uri(&allowed, "https://app.example/cb");

        assert!(result.is_ok());
    }

    #[test]
    fn evaluate_redirect_uri_accepts_anchored_regex_match() {
        let allowed = vec!["^https://app\\.example/.*$".to_string()];

        let result = evaluate_redirect_uri(&allowed, "https://app.example/cb");

        assert!(result.is_ok());
    }

    #[test]
    fn evaluate_redirect_uri_rejects_catch_all_pattern() {
        let allowed = vec!["^/*".to_string()];

        let result = evaluate_redirect_uri(&allowed, "https://attacker.example/steal");

        assert!(matches!(result, Err(CoreError::InvalidRedirectUri)));
    }

    #[test]
    fn evaluate_redirect_uri_rejects_uri_merely_containing_a_registered_one() {
        let allowed = vec!["https://app.example/cb".to_string()];

        let result = evaluate_redirect_uri(
            &allowed,
            "https://attacker.example/?next=https://app.example/cb",
        );

        assert!(matches!(result, Err(CoreError::InvalidRedirectUri)));
    }

    #[test]
    fn evaluate_redirect_uri_does_not_treat_dots_in_a_literal_uri_as_wildcards() {
        let allowed = vec!["https://app.example/cb".to_string()];

        let result = evaluate_redirect_uri(&allowed, "https://appXexample/cb");

        assert!(matches!(result, Err(CoreError::InvalidRedirectUri)));
    }

    #[test]
    fn evaluate_redirect_uri_ignores_an_unanchored_pattern() {
        let allowed = vec!["https://app\\.example/.*".to_string()];

        let result = evaluate_redirect_uri(&allowed, "https://app.example/cb");

        assert!(matches!(result, Err(CoreError::InvalidRedirectUri)));
    }

    #[test]
    fn evaluate_redirect_uri_rejects_an_anchored_pattern_matching_the_empty_string() {
        let allowed = vec!["^.*$".to_string()];

        let result = evaluate_redirect_uri(&allowed, "https://attacker.example/steal");

        assert!(matches!(result, Err(CoreError::InvalidRedirectUri)));
    }

    #[test]
    fn evaluate_redirect_uri_anchors_each_branch_of_an_alternation() {
        let allowed = vec!["^https://app\\.example/cb|attacker$".to_string()];

        let result = evaluate_redirect_uri(&allowed, "https://evil.example/attacker");

        assert!(matches!(result, Err(CoreError::InvalidRedirectUri)));
    }

    use crate::domain::authentication::entities::AuthSession;
    use crate::domain::authentication::ports::{
        MockAuthSessionRepository, MockLoginAdmissionPort, MockSsoSessionPort,
    };
    use crate::domain::realm::entities::Unscoped;

    fn scope_and_session() -> (RealmScope, AuthSession) {
        let realm = crate::domain::common::services::tests::create_test_realm_with_name("realm");
        let session = AuthSession::new(AuthSessionParams {
            realm_id: realm.id,
            client_id: Uuid::new_v4(),
            protocol: AuthProtocol::OpenIdConnect,
            redirect_uri: "https://app.example/callback".to_string(),
            response_type: Some("code".to_string()),
            scope: Some("openid".to_string()),
            state: None,
            nonce: None,
            user_id: None,
            code: None,
            authenticated: false,
            webauthn_challenge: None,
            webauthn_challenge_issued_at: None,
            compass_flow_id: None,
            code_challenge: None,
            code_challenge_method: None,
            prompt_consent: false,
            issuer: None,
            resource: None,
            max_age: None,
            acr_values: None,
            acr_essential: false,
        });
        (RealmScope::from_realm(realm), session)
    }

    fn consenting() -> MockLoginAdmissionPort {
        let mut admission = MockLoginAdmissionPort::new();
        admission.expect_admit().times(1).returning(|_| {
            Box::pin(async {
                Ok(LoginAdmission::ConsentRequired {
                    redirect_url: "https://app.example/consent?consent_token=t".to_string(),
                })
            })
        });
        admission
    }

    fn admitting() -> MockLoginAdmissionPort {
        let mut admission = MockLoginAdmissionPort::new();
        admission
            .expect_admit()
            .times(1)
            .returning(|_| Box::pin(async { Ok(LoginAdmission::Proceed) }));
        admission
    }

    fn opening_nothing() -> MockSsoSessionPort {
        let mut sso = MockSsoSessionPort::new();
        sso.expect_open_for_login().never();
        sso
    }

    fn opened(session_id: Uuid) -> OpenedSsoSession {
        OpenedSsoSession {
            session_id,
            cookie: "sso-secret".to_string(),
            max_age_secs: None,
        }
    }

    fn opening(session: &AuthSession, user_id: Uuid, sso_session_id: Uuid) -> MockSsoSessionPort {
        let client_id = session.client_id;
        let mut sso = MockSsoSessionPort::new();
        sso.expect_open_for_login()
            .withf(move |_, user, client, remember_me, reauth, factors| {
                *user == user_id
                    && *client == client_id
                    && !*remember_me
                    && reauth.is_none()
                    && factors
                        .iter()
                        .any(|used| used.factor == AuthenticationFactor::IdentityProvider)
            })
            .times(1)
            .returning(move |_, _, _, _, _, _| Box::pin(async move { Ok(opened(sso_session_id)) }));
        sso
    }

    fn completing(
        sessions: &mut MockAuthSessionRepository,
        session_id: Uuid,
        user_id: Uuid,
        sso_session_id: Uuid,
    ) {
        sessions
            .expect_complete_login()
            .withf(move |id, code, user, sso_session| {
                *id == session_id
                    && code == "the-code"
                    && *user == user_id
                    && *sso_session == sso_session_id
            })
            .times(1)
            .returning(|_, _, _, _| Box::pin(async { Ok(()) }));
    }

    #[tokio::test]
    async fn a_brokered_login_that_needs_consent_gets_no_code_on_an_existing_session() {
        let (scope, session) = scope_and_session();
        let session_id = session.id;
        let mut sessions = MockAuthSessionRepository::new();
        let found = session.clone();
        sessions.expect_get_by_session_code().returning(move |_| {
            let found = found.clone();
            Box::pin(async move { Ok(Unscoped::new(found)) })
        });
        sessions
            .expect_record_verified_factor()
            .returning(|_, _| Box::pin(async { Ok(()) }));
        sessions.expect_complete_login().never();

        let issue = issue_login_code(
            &sessions,
            &consenting(),
            &opening_nothing(),
            &scope,
            Uuid::new_v4(),
            CodeTarget::Existing(session_id),
            "https://app.example",
            "the-code",
            None,
        )
        .await
        .expect("consent is not an error");

        assert_eq!(
            issue,
            CodeIssue::ConsentRequired {
                redirect_url: "https://app.example/consent?consent_token=t".to_string(),
                browser_session_id: None,
            }
        );
    }

    #[tokio::test]
    async fn an_admitted_brokered_login_binds_its_code_to_the_sso_session_it_opens() {
        let (scope, session) = scope_and_session();
        let session_id = session.id;
        let user_id = Uuid::new_v4();
        let sso_session_id = Uuid::new_v4();
        let mut sessions = MockAuthSessionRepository::new();
        let found = session.clone();
        sessions.expect_get_by_session_code().returning(move |_| {
            let found = found.clone();
            Box::pin(async move { Ok(Unscoped::new(found)) })
        });
        sessions
            .expect_record_verified_factor()
            .withf(move |id, verified| {
                *id == session_id
                    && verified.user_id == user_id
                    && verified.factor.factor == AuthenticationFactor::IdentityProvider
            })
            .times(1)
            .returning(|_, _| Box::pin(async { Ok(()) }));
        completing(&mut sessions, session_id, user_id, sso_session_id);

        let issue = issue_login_code(
            &sessions,
            &admitting(),
            &opening(&session, user_id, sso_session_id),
            &scope,
            user_id,
            CodeTarget::Existing(session_id),
            "https://app.example",
            "the-code",
            None,
        )
        .await
        .expect("an admitted login gets its code");

        assert_eq!(
            issue,
            CodeIssue::Issued {
                sso_session: opened(sso_session_id)
            }
        );
    }

    #[tokio::test]
    async fn a_brokered_login_that_needs_consent_opens_a_session_without_a_code_and_names_it() {
        let (scope, session) = scope_and_session();
        let stored = session.clone();
        let session_id = session.id;
        let mut sessions = MockAuthSessionRepository::new();
        sessions
            .expect_create()
            .withf(|created| created.code.is_none())
            .times(1)
            .returning({
                let stored = stored.clone();
                move |_| {
                    let stored = stored.clone();
                    Box::pin(async move { Ok(stored) })
                }
            });
        sessions.expect_complete_login().never();

        let issue = issue_login_code(
            &sessions,
            &consenting(),
            &opening_nothing(),
            &scope,
            Uuid::new_v4(),
            CodeTarget::New(Box::new(session)),
            "https://app.example",
            "the-code",
            None,
        )
        .await
        .expect("consent is not an error");

        assert_eq!(
            issue,
            CodeIssue::ConsentRequired {
                redirect_url: "https://app.example/consent?consent_token=t".to_string(),
                browser_session_id: Some(session_id),
            }
        );
    }

    #[tokio::test]
    async fn an_admitted_brokered_login_binds_the_session_it_opened_to_an_sso_session() {
        let (scope, session) = scope_and_session();
        let stored = session.clone();
        let session_id = session.id;
        let user_id = Uuid::new_v4();
        let sso_session_id = Uuid::new_v4();
        let mut sessions = MockAuthSessionRepository::new();
        sessions.expect_create().times(1).returning({
            let stored = stored.clone();
            move |_| {
                let stored = stored.clone();
                Box::pin(async move { Ok(stored) })
            }
        });
        completing(&mut sessions, session_id, user_id, sso_session_id);
        let sso = opening(&session, user_id, sso_session_id);

        let issue = issue_login_code(
            &sessions,
            &admitting(),
            &sso,
            &scope,
            user_id,
            CodeTarget::New(Box::new(session)),
            "https://app.example",
            "the-code",
            None,
        )
        .await
        .expect("an admitted login gets its code");

        assert_eq!(
            issue,
            CodeIssue::Issued {
                sso_session: opened(sso_session_id)
            }
        );
    }

    #[tokio::test]
    async fn a_refusal_by_the_admission_leaves_the_brokered_session_without_a_code() {
        let (scope, session) = scope_and_session();
        let stored = session.clone();
        let mut sessions = MockAuthSessionRepository::new();
        sessions.expect_create().returning({
            let stored = stored.clone();
            move |_| {
                let stored = stored.clone();
                Box::pin(async move { Ok(stored) })
            }
        });
        sessions.expect_complete_login().never();
        let mut admission = MockLoginAdmissionPort::new();
        admission
            .expect_admit()
            .returning(|_| Box::pin(async { Err(CoreError::Forbidden("maintenance".into())) }));

        let result = issue_login_code(
            &sessions,
            &admission,
            &opening_nothing(),
            &scope,
            Uuid::new_v4(),
            CodeTarget::New(Box::new(session)),
            "https://app.example",
            "the-code",
            None,
        )
        .await;

        assert!(matches!(result, Err(CoreError::Forbidden(_))));
    }

    fn login_input(session: &AuthSession) -> BrokerLoginInput {
        BrokerLoginInput {
            realm_name: "realm".to_string(),
            alias: "google".to_string(),
            client_id: "my-spa".to_string(),
            redirect_uri: session.redirect_uri.clone(),
            response_type: "code".to_string(),
            scope: None,
            state: session.state.clone(),
            nonce: None,
            code_challenge: None,
            code_challenge_method: None,
            cookie_session_id: Some(session.id),
            base_url: "https://auth.example".to_string(),
        }
    }

    fn sessions_holding(session: &AuthSession) -> MockAuthSessionRepository {
        let mut sessions = MockAuthSessionRepository::new();
        let found = session.clone();
        sessions.expect_get_by_session_code().returning(move |_| {
            let found = found.clone();
            Box::pin(async move { Ok(Unscoped::new(found)) })
        });
        sessions
    }

    fn sessions_never_read() -> MockAuthSessionRepository {
        let mut sessions = MockAuthSessionRepository::new();
        sessions.expect_get_by_session_code().never();
        sessions
    }

    #[test]
    fn a_session_opened_for_the_same_login_is_continued() {
        let (_, mut session) = scope_and_session();
        session.state = Some("abc".to_string());
        let input = login_input(&session);

        assert!(session_continues_login(
            &session,
            session.client_id,
            &input,
            Utc::now()
        ));
    }

    #[test]
    fn a_session_opened_by_another_client_is_not_continued() {
        let (_, session) = scope_and_session();
        let input = login_input(&session);

        assert!(!session_continues_login(
            &session,
            Uuid::new_v4(),
            &input,
            Utc::now()
        ));
    }

    #[test]
    fn a_session_opened_for_another_redirect_uri_is_not_continued() {
        let (_, session) = scope_and_session();
        let mut input = login_input(&session);
        input.redirect_uri = "https://elsewhere.example/callback".to_string();

        assert!(!session_continues_login(
            &session,
            session.client_id,
            &input,
            Utc::now()
        ));
    }

    #[test]
    fn a_session_opened_for_another_state_is_not_continued() {
        let (_, mut session) = scope_and_session();
        session.state = Some("abc".to_string());
        let mut input = login_input(&session);
        input.state = Some("xyz".to_string());

        assert!(!session_continues_login(
            &session,
            session.client_id,
            &input,
            Utc::now()
        ));
    }

    #[test]
    fn an_empty_state_matches_a_session_opened_without_one() {
        let (_, session) = scope_and_session();
        let mut input = login_input(&session);
        input.state = Some(String::new());

        assert!(session_continues_login(
            &session,
            session.client_id,
            &input,
            Utc::now()
        ));
    }

    #[test]
    fn a_session_that_already_holds_a_code_is_not_continued() {
        let (_, mut session) = scope_and_session();
        session.code = Some("issued".to_string());
        let input = login_input(&session);

        assert!(!session_continues_login(
            &session,
            session.client_id,
            &input,
            Utc::now()
        ));
    }

    #[test]
    fn an_expired_session_is_not_continued() {
        let (_, session) = scope_and_session();
        let input = login_input(&session);

        assert!(!session_continues_login(
            &session,
            session.client_id,
            &input,
            session.expires_at + Duration::seconds(1)
        ));
    }

    #[tokio::test]
    async fn the_session_of_the_cookie_is_resumed_when_it_continues_the_login() {
        let (scope, session) = scope_and_session();
        let input = login_input(&session);
        let sessions = sessions_holding(&session);

        let resumed = resumable_session(&sessions, &scope, session.client_id, &input)
            .await
            .expect("lookup succeeds");

        assert_eq!(resumed.map(|resumed| resumed.id), Some(session.id));
    }

    #[tokio::test]
    async fn no_session_is_looked_up_without_a_cookie() {
        let (scope, session) = scope_and_session();
        let mut input = login_input(&session);
        input.cookie_session_id = None;

        let resumed = resumable_session(&sessions_never_read(), &scope, session.client_id, &input)
            .await
            .expect("lookup succeeds");

        assert!(resumed.is_none());
    }

    #[tokio::test]
    async fn the_cookie_is_ignored_when_the_request_brings_its_own_challenge() {
        let (scope, session) = scope_and_session();
        let mut input = login_input(&session);
        input.code_challenge = Some("E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM".to_string());

        let resumed = resumable_session(&sessions_never_read(), &scope, session.client_id, &input)
            .await
            .expect("lookup succeeds");

        assert!(resumed.is_none());
    }

    #[tokio::test]
    async fn a_cookie_naming_no_session_resumes_nothing() {
        let (scope, session) = scope_and_session();
        let input = login_input(&session);
        let mut sessions = MockAuthSessionRepository::new();
        sessions
            .expect_get_by_session_code()
            .returning(|_| Box::pin(async { Err(AuthenticationError::NotFound) }));

        let resumed = resumable_session(&sessions, &scope, session.client_id, &input)
            .await
            .expect("an unknown session is not an error");

        assert!(resumed.is_none());
    }

    #[tokio::test]
    async fn the_session_of_another_realm_is_not_resumed() {
        let (scope, mut session) = scope_and_session();
        session.realm_id = crate::domain::realm::entities::RealmId::new(Uuid::new_v4());
        let input = login_input(&session);
        let sessions = sessions_holding(&session);

        let resumed = resumable_session(&sessions, &scope, session.client_id, &input)
            .await
            .expect("lookup succeeds");

        assert!(resumed.is_none());
    }

    #[tokio::test]
    async fn a_failing_lookup_is_reported_not_swallowed() {
        let (scope, session) = scope_and_session();
        let input = login_input(&session);
        let mut sessions = MockAuthSessionRepository::new();
        sessions
            .expect_get_by_session_code()
            .returning(|_| Box::pin(async { Err(AuthenticationError::InternalServerError) }));

        let resumed = resumable_session(&sessions, &scope, session.client_id, &input).await;

        assert!(resumed.is_err());
    }

    #[tokio::test]
    async fn a_resumed_session_that_has_expired_gets_no_code() {
        let (scope, mut session) = scope_and_session();
        session.expires_at = Utc::now() - Duration::seconds(1);
        let session_id = session.id;
        let mut sessions = sessions_holding(&session);
        sessions.expect_complete_login().never();
        let mut admission = MockLoginAdmissionPort::new();
        admission.expect_admit().never();

        let result = issue_login_code(
            &sessions,
            &admission,
            &opening_nothing(),
            &scope,
            Uuid::new_v4(),
            CodeTarget::Existing(session_id),
            "https://app.example",
            "the-code",
            None,
        )
        .await;

        assert!(matches!(result, Err(CoreError::SessionExpired)));
    }

    #[test]
    fn a_broker_session_ends_with_the_session_it_resumes() {
        let (_, mut session) = scope_and_session();
        let now = Utc::now();
        session.expires_at = now + Duration::minutes(1);

        assert_eq!(
            broker_session_expiry(Some(&session), now),
            session.expires_at
        );
    }

    #[test]
    fn a_broker_session_keeps_its_own_lifetime_when_the_resumed_one_lasts_longer() {
        let (_, mut session) = scope_and_session();
        let now = Utc::now();
        session.expires_at = now + Duration::hours(1);

        assert_eq!(
            broker_session_expiry(Some(&session), now),
            now + Duration::minutes(10)
        );
    }

    #[test]
    fn a_broker_session_on_its_own_lives_ten_minutes() {
        let now = Utc::now();

        assert_eq!(
            broker_session_expiry(None, now),
            now + Duration::minutes(10)
        );
    }

    enum EmailTrust {
        Trusted,
        Untrusted,
    }

    fn trusted_github_idp(scope: &RealmScope) -> Scoped<IdentityProvider> {
        build_github_idp(scope, EmailTrust::Trusted)
    }

    fn untrusted_github_idp(scope: &RealmScope) -> Scoped<IdentityProvider> {
        build_github_idp(scope, EmailTrust::Untrusted)
    }

    fn build_github_idp(scope: &RealmScope, trust: EmailTrust) -> Scoped<IdentityProvider> {
        use crate::domain::abyss::identity_provider::{
            IdentityProviderConfig, IdentityProviderCreationConfig,
        };

        let provider = IdentityProvider::new(IdentityProviderCreationConfig {
            realm_id: scope.id(),
            alias: "github".to_string(),
            provider_id: "github".to_string(),
            enabled: true,
            display_name: Some("GitHub".to_string()),
            first_broker_login_flow_alias: None,
            post_broker_login_flow_alias: None,
            store_token: false,
            add_read_token_role_on_create: false,
            trust_email: matches!(trust, EmailTrust::Trusted),
            link_only: false,
            config: IdentityProviderConfig {
                client_id: Some("gh-client".to_string()),
                client_secret: None,
                extra: serde_json::json!({}),
            },
        });

        Unscoped::new(provider).in_realm(scope).unwrap()
    }

    fn brokered(subject: &str, email: Option<&str>, verified: Option<bool>) -> BrokeredUserInfo {
        BrokeredUserInfo {
            subject: subject.to_string(),
            email: email.map(str::to_string),
            email_verified: verified,
            ..Default::default()
        }
    }

    #[test]
    fn userinfo_supplies_email_verified_missing_from_the_id_token() {
        let merged = complete_email_from_userinfo(
            brokered("42", Some("jane@example.com"), None),
            brokered("42", Some("Jane@Example.com"), Some(true)),
        );

        assert_eq!(merged.email.as_deref(), Some("jane@example.com"));
        assert_eq!(merged.email_verified, Some(true));
    }

    #[test]
    fn userinfo_supplies_the_email_when_the_id_token_has_none() {
        let merged = complete_email_from_userinfo(
            brokered("42", None, None),
            brokered("42", Some("jane@example.com"), Some(true)),
        );

        assert_eq!(merged.email.as_deref(), Some("jane@example.com"));
        assert_eq!(merged.email_verified, Some(true));
    }

    #[test]
    fn userinfo_for_another_email_does_not_verify_the_id_token_email() {
        let merged = complete_email_from_userinfo(
            brokered("42", Some("jane@example.com"), None),
            brokered("42", Some("other@example.com"), Some(true)),
        );

        assert_eq!(merged.email.as_deref(), Some("jane@example.com"));
        assert_eq!(merged.email_verified, None);
    }

    #[test]
    fn userinfo_for_another_subject_is_ignored() {
        let merged = complete_email_from_userinfo(
            brokered("42", None, None),
            brokered("43", Some("jane@example.com"), Some(true)),
        );

        assert_eq!(merged.email, None);
        assert_eq!(merged.email_verified, None);
    }

    #[test]
    fn plan_linked_email_update_decisions() {
        use crate::domain::common::services::tests::create_test_user_with_realm;

        let (scope, _) = scope_and_session();
        let trusted = trusted_github_idp(&scope);
        let untrusted = untrusted_github_idp(&scope);

        let mut user = create_test_user_with_realm(scope.realm());
        user.email = Some("octocat@github.com".to_string());
        user.email_verified = false;

        let verified_info = BrokeredUserInfo {
            subject: "42".to_string(),
            email: Some("Octocat@GitHub.com".to_string()),
            email_verified: Some(true),
            ..Default::default()
        };

        assert_eq!(
            plan_linked_email_update(&user, trusted.get(), &verified_info),
            Some(EmailReconciliation::VerifyMatching {
                email: "octocat@github.com".to_string(),
            })
        );
        assert_eq!(
            plan_linked_email_update(&user, untrusted.get(), &verified_info),
            None
        );

        user.email = None;
        assert_eq!(
            plan_linked_email_update(&user, trusted.get(), &verified_info),
            Some(EmailReconciliation::BackfillMissing {
                email: "Octocat@GitHub.com".to_string(),
                verified: true,
            })
        );
        assert_eq!(
            plan_linked_email_update(&user, untrusted.get(), &verified_info),
            None
        );
    }

    #[tokio::test]
    async fn a_linked_user_with_matching_unverified_email_is_marked_verified_when_idp_vouches() {
        use crate::domain::common::services::tests::create_test_user_with_realm;
        use crate::domain::user::ports::MockUserRepository;

        let (scope, _) = scope_and_session();
        let idp = trusted_github_idp(&scope);
        let mut user = create_test_user_with_realm(scope.realm());
        user.email = Some("octocat@github.com".to_string());
        user.email_verified = false;
        user.enabled = true;
        user.firstname = Some("Stale".to_string());
        user.lastname = Some("Snapshot".to_string());
        let scoped_user = Unscoped::new(user).in_realm(&scope).unwrap();

        let mut users = MockUserRepository::new();
        users.expect_update_user().never();
        users
            .expect_reconcile_email()
            .withf(|_, req| {
                *req == EmailReconciliation::VerifyMatching {
                    email: "octocat@github.com".to_string(),
                }
            })
            .times(1)
            .returning(|target, _| {
                let mut live = target.get().clone();
                live.email_verified = true;
                live.enabled = false;
                live.firstname = Some("Concurrent".to_string());
                live.lastname = Some("Edit".to_string());
                Box::pin(async move { Ok(live) })
            });

        let info = BrokeredUserInfo {
            subject: "42".to_string(),
            email: Some("Octocat@GitHub.com".to_string()),
            email_verified: Some(true),
            ..Default::default()
        };

        let reconciled = reconcile_linked_user_email(&users, &idp, scoped_user, &info)
            .await
            .unwrap();

        assert!(reconciled.email_verified);
        assert_eq!(reconciled.email.as_deref(), Some("octocat@github.com"));
        assert!(!reconciled.enabled);
        assert_eq!(reconciled.firstname.as_deref(), Some("Concurrent"));
        assert_eq!(reconciled.lastname.as_deref(), Some("Edit"));
    }

    #[tokio::test]
    async fn a_linked_user_missing_email_receives_verified_upstream_email_when_unclaimed() {
        use crate::domain::common::services::tests::create_test_user_with_realm;
        use crate::domain::user::ports::MockUserRepository;

        let (scope, _) = scope_and_session();
        let idp = trusted_github_idp(&scope);
        let mut user = create_test_user_with_realm(scope.realm());
        user.email = None;
        user.email_verified = false;
        let scoped_user = Unscoped::new(user).in_realm(&scope).unwrap();

        let mut users = MockUserRepository::new();
        users.expect_update_user().never();
        users
            .expect_get_by_email()
            .withf(|email, _| email == "octocat@github.com")
            .times(1)
            .returning(|_, _| Box::pin(async { Ok(None) }));
        users
            .expect_reconcile_email()
            .withf(|_, req| {
                *req == EmailReconciliation::BackfillMissing {
                    email: "octocat@github.com".to_string(),
                    verified: true,
                }
            })
            .times(1)
            .returning(|target, _| {
                let mut updated = target.get().clone();
                updated.email = Some("octocat@github.com".to_string());
                updated.email_verified = true;
                Box::pin(async move { Ok(updated) })
            });

        let info = BrokeredUserInfo {
            subject: "42".to_string(),
            email: Some("octocat@github.com".to_string()),
            email_verified: Some(true),
            ..Default::default()
        };

        let reconciled = reconcile_linked_user_email(&users, &idp, scoped_user, &info)
            .await
            .unwrap();

        assert!(reconciled.email_verified);
        assert_eq!(reconciled.email.as_deref(), Some("octocat@github.com"));
    }

    #[tokio::test]
    async fn a_linked_user_is_untouched_when_provider_does_not_trust_email_or_email_differs() {
        use crate::domain::common::services::tests::create_test_user_with_realm;
        use crate::domain::user::ports::MockUserRepository;

        let (scope, _) = scope_and_session();
        let untrusted_idp = untrusted_github_idp(&scope);
        let trusted_idp = trusted_github_idp(&scope);

        let mut user = create_test_user_with_realm(scope.realm());
        user.email = Some("octocat@github.com".to_string());
        user.email_verified = false;

        let mut users = MockUserRepository::new();
        users.expect_update_user().never();
        users.expect_reconcile_email().never();
        users.expect_get_by_email().never();

        let same_email_info = BrokeredUserInfo {
            subject: "42".to_string(),
            email: Some("octocat@github.com".to_string()),
            email_verified: Some(true),
            ..Default::default()
        };

        let reconciled = reconcile_linked_user_email(
            &users,
            &untrusted_idp,
            Unscoped::new(user.clone()).in_realm(&scope).unwrap(),
            &same_email_info,
        )
        .await
        .unwrap();
        assert!(!reconciled.email_verified);

        let mut missing_email_user = user.clone();
        missing_email_user.email = None;
        let reconciled = reconcile_linked_user_email(
            &users,
            &untrusted_idp,
            Unscoped::new(missing_email_user).in_realm(&scope).unwrap(),
            &same_email_info,
        )
        .await
        .unwrap();
        assert!(reconciled.email.is_none());
        assert!(!reconciled.email_verified);

        let different_email_info = BrokeredUserInfo {
            subject: "42".to_string(),
            email: Some("other@github.com".to_string()),
            email_verified: Some(true),
            ..Default::default()
        };

        let reconciled = reconcile_linked_user_email(
            &users,
            &trusted_idp,
            Unscoped::new(user).in_realm(&scope).unwrap(),
            &different_email_info,
        )
        .await
        .unwrap();
        assert!(!reconciled.email_verified);
    }
}
