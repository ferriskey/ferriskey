use std::collections::BTreeSet;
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
use crate::domain::abyss::identity_provider::mapper::{
    AppliedPlan, EffectOutcome, FirstContact, IdentityProviderMapper,
    IdentityProviderMapperRepository, MapperSkip, MappingEffect, UpstreamClaims, plan_mappers,
};
use crate::domain::abyss::identity_provider::{
    IdentityProvider, IdentityProviderId, IdentityProviderRepository,
};
use crate::domain::authentication::assurance::{AuthenticationFactor, VerifiedFactor};
use crate::domain::authentication::entities::{
    AuthProtocol, AuthSession, AuthSessionParams, AuthenticationError,
};
use crate::domain::authentication::ports::{
    AdmitLoginInput, AuthSessionRepository, LoginAdmission, LoginAdmissionPort, OpenedSsoSession,
    OwedLoginStep, SessionOrigin, SsoSessionPort,
};
use crate::domain::authentication::value_objects::CodeChallengeMethod;
use crate::domain::client::ports::{ClientRepository, RedirectUriRepository};
use crate::domain::client::redirect_uri_matching::redirect_uri_matches_any;
use crate::domain::common::entities::app_errors::CoreError;
use crate::domain::realm::entities::{RealmId, RealmScope, Scoped, UnscopedOption};
use crate::domain::realm::ports::RealmRepository;
use crate::domain::seawatch::{
    ActorType, EventStatus, SecurityEvent, SecurityEventRepository, SecurityEventType,
};
use crate::domain::trident::mfa_policy::PendingAuthStep;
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
pub struct BrokerServiceImpl<RR, IR, BR, LR, CR, RUR, UR, ASR, OC, ADM, SSO, MR, SR>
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
    MR: IdentityProviderMapperRepository,
    SR: SecurityEventRepository,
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
    mapper_repository: Arc<MR>,
    security_event_repository: Arc<SR>,
    flow_recorder: FlowRecorder,
}

struct ExtractedUserInfo {
    info: BrokeredUserInfo,
    userinfo_incomplete: bool,
}

fn mappers_need_userinfo(
    configured: &Result<Vec<IdentityProviderMapper>, CoreError>,
    config: &OAuthProviderConfig,
) -> bool {
    config.userinfo_url.is_some() && configured.as_ref().is_ok_and(|list| !list.is_empty())
}

struct ResolvedUser {
    user: User,
    is_new: bool,
    first_contact: FirstContact,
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

impl<RR, IR, BR, LR, CR, RUR, UR, ASR, OC, ADM, SSO, MR, SR>
    BrokerServiceImpl<RR, IR, BR, LR, CR, RUR, UR, ASR, OC, ADM, SSO, MR, SR>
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
    MR: IdentityProviderMapperRepository,
    SR: SecurityEventRepository,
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
        mapper_repository: Arc<MR>,
        security_event_repository: Arc<SR>,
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
            mapper_repository,
            security_event_repository,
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

    async fn record_broker_login_failure(
        &self,
        realm_id: RealmId,
        actor_id: Option<Uuid>,
        client_id: Uuid,
        origin: &SessionOrigin,
        details: serde_json::Value,
    ) {
        let event = match actor_id {
            Some(user_id) => SecurityEvent::new(
                realm_id,
                SecurityEventType::LoginFailure,
                EventStatus::Failure,
                user_id,
            )
            .with_actor(user_id, ActorType::User),
            None => SecurityEvent::without_actor(
                realm_id,
                SecurityEventType::LoginFailure,
                EventStatus::Failure,
            ),
        }
        .with_client(client_id)
        .with_context(
            origin.ip_address.clone(),
            origin.user_agent.clone(),
            origin.trace_id.clone(),
        )
        .with_details(details);

        let _ = self
            .security_event_repository
            .store_event(event)
            .await
            .inspect_err(|e| {
                warn!(
                    ?actor_id,
                    error = ?e,
                    "Failed to record a brokered login failure in the audit log"
                )
            });
    }

    /// Finds or creates a user based on the brokered user info
    async fn find_or_create_user(
        &self,
        scope: &RealmScope,
        idp: &Scoped<IdentityProvider>,
        user_info: &BrokeredUserInfo,
        access_token: Option<&str>,
    ) -> Result<ResolvedUser, CoreError> {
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

            return Ok(ResolvedUser {
                user,
                is_new: false,
                first_contact: FirstContact::No,
            });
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
            return Ok(ResolvedUser {
                user,
                is_new: false,
                first_contact: FirstContact::Yes,
            });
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
                email_verified: user_info.email.is_some()
                    && user_info.email_verified.unwrap_or(false)
                    && idp.get().trust_email,
                enabled: true,
            })
            .await?;

        // 5. Create IdP link
        self.create_idp_link(&user, idp, user_info, access_token)
            .await?;

        Ok(ResolvedUser {
            user,
            is_new: true,
            first_contact: FirstContact::Yes,
        })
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

    async fn extract_user_info_for(
        &self,
        config: &OAuthProviderConfig,
        token_response: &OAuthTokenResponse,
        expected_nonce: Option<&str>,
        mappers_need_userinfo: bool,
    ) -> Result<ExtractedUserInfo, CoreError> {
        let complete = |info| ExtractedUserInfo {
            info,
            userinfo_incomplete: false,
        };

        if let Some(id_token) = &token_response.id_token
            && config.jwks_url.is_some()
            && config.issuer.is_some()
        {
            let claims = self
                .verify_id_token(id_token, config, expected_nonce)
                .await?;
            let email_verified_claim = config.email_verified_claim();
            let from_token = user_info_from_claims(claims, email_verified_claim)?;
            let email_needs_userinfo =
                from_token.email.is_none() || from_token.email_verified.is_none();

            let Some(userinfo_url) = &config.userinfo_url else {
                return Ok(complete(from_token));
            };
            if !email_needs_userinfo && !mappers_need_userinfo {
                return Ok(complete(from_token));
            }

            let fetched = self
                .oauth_client
                .fetch_userinfo(
                    userinfo_url,
                    &token_response.access_token,
                    config.provider_id.as_deref(),
                    Some(email_verified_claim),
                )
                .await;
            return Ok(match fetched {
                Ok(from_userinfo) => {
                    let same_subject = userinfo_matches_oidc_subject(&from_token, &from_userinfo);
                    ExtractedUserInfo {
                        info: complete_email_from_userinfo_with_claim(
                            from_token,
                            from_userinfo,
                            email_verified_claim,
                        ),
                        userinfo_incomplete: mappers_need_userinfo && !same_subject,
                    }
                }
                Err(error) => {
                    warn!(%error, "userinfo lookup failed, keeping id_token claims");
                    ExtractedUserInfo {
                        info: from_token,
                        userinfo_incomplete: mappers_need_userinfo,
                    }
                }
            });
        }

        if let Some(userinfo_url) = &config.userinfo_url {
            return self
                .oauth_client
                .fetch_userinfo(
                    userinfo_url,
                    &token_response.access_token,
                    config.provider_id.as_deref(),
                    Some(config.email_verified_claim()),
                )
                .await
                .map(complete);
        }

        Err(CoreError::IdpUserInfoFailed(
            "No ID token and no userinfo endpoint configured".to_string(),
        ))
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

fn user_info_from_claims(
    claims: serde_json::Value,
    email_verified_claim: &str,
) -> Result<BrokeredUserInfo, CoreError> {
    let mut info = BrokeredUserInfo {
        subject: claims["sub"]
            .as_str()
            .ok_or(CoreError::InvalidIdToken)?
            .to_string(),
        subject_from_fallback: false,
        email: claims["email"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string),
        email_verified: claims
            .get(email_verified_claim)
            .and_then(BrokeredUserInfo::email_verified_claim),
        name: claims["name"].as_str().map(|s| s.to_string()),
        given_name: claims["given_name"].as_str().map(|s| s.to_string()),
        family_name: claims["family_name"].as_str().map(|s| s.to_string()),
        preferred_username: claims["preferred_username"].as_str().map(|s| s.to_string()),
        picture: claims["picture"].as_str().map(|s| s.to_string()),
        claims: UpstreamClaims::default(),
    };

    if let serde_json::Value::Object(map) = claims {
        info.claims = UpstreamClaims::new(map);
    }

    Ok(info)
}

#[cfg(test)]
fn complete_email_from_userinfo(
    from_token: BrokeredUserInfo,
    from_userinfo: BrokeredUserInfo,
) -> BrokeredUserInfo {
    complete_email_from_userinfo_with_claim(from_token, from_userinfo, "email_verified")
}

/// Per OIDC Core §5.3.2, a UserInfo response must contain an explicit string `sub`
/// claim matching the ID token's `sub` before any UserInfo claims are merged.
fn userinfo_matches_oidc_subject(
    from_token: &BrokeredUserInfo,
    from_userinfo: &BrokeredUserInfo,
) -> bool {
    !from_userinfo.subject_from_fallback && from_userinfo.subject == from_token.subject
}

fn complete_email_from_userinfo_with_claim(
    mut from_token: BrokeredUserInfo,
    from_userinfo: BrokeredUserInfo,
    email_verified_claim: &str,
) -> BrokeredUserInfo {
    if !userinfo_matches_oidc_subject(&from_token, &from_userinfo) {
        warn!("userinfo subject does not match the id_token subject, ignoring userinfo");
        return from_token;
    }

    from_token.claims = std::mem::take(&mut from_token.claims)
        .overlaid_with_email_verified_claim(from_userinfo.claims, email_verified_claim);

    let upstream_email = from_userinfo.email.filter(|s| !s.trim().is_empty());
    match (&from_token.email, upstream_email) {
        (None, upstream_email @ Some(_)) => {
            from_token.email = upstream_email;
            from_token.email_verified = from_userinfo.email_verified;
        }
        (Some(token_email), Some(upstream_email))
            if from_token.email_verified.is_none()
                && token_email.eq_ignore_ascii_case(&upstream_email) =>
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
    StepOwed {
        owed: OwedLoginStep,
        browser_session_id: Option<Uuid>,
    },
}

struct LoginUrls<'a> {
    issuer_base: &'a str,
    webapp_base: &'a str,
}

/// The sign-in page that takes `step`. The OTP page carries the application's
/// sign-in query, so leaving it returns to that application's sign-in.
fn login_step_url(
    webapp_base_url: &str,
    realm_name: &str,
    step: &PendingAuthStep,
    client_id: &str,
    redirect_uri: &str,
    state: Option<&str>,
) -> String {
    let pages = format!(
        "{}/realms/{}/authentication",
        webapp_base_url.trim_end_matches('/'),
        realm_name
    );

    match step {
        PendingAuthStep::OtpChallenge => {
            let state = state
                .map(|state| format!("&state={}", urlencoding::encode(state)))
                .unwrap_or_default();
            format!(
                "{pages}/otp?client_id={}&redirect_uri={}{state}",
                urlencoding::encode(client_id),
                urlencoding::encode(redirect_uri),
            )
        }
        PendingAuthStep::RequiredActions(actions) => {
            let execution = actions
                .first()
                .map(|action| action.to_string().to_uppercase())
                .unwrap_or_default();
            format!("{pages}/required-action?execution={execution}")
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn issue_login_code<ASR, ADM, SSO>(
    sessions: &ASR,
    admission: &ADM,
    sso: &SSO,
    scope: &RealmScope,
    user_id: Uuid,
    target: CodeTarget,
    urls: LoginUrls<'_>,
    authorization_code: &str,
    compass_flow_id: Option<Uuid>,
    origin: SessionOrigin,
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
    let resumed_flow = compass_flow_id.filter(|_| !opened_here);

    if let Some(owed) = admission
        .owed_step(user_id, &auth_session, scope, urls.issuer_base)
        .await?
    {
        if let Some(flow_id) = resumed_flow {
            sessions
                .update_compass_flow_id(auth_session_id, flow_id)
                .await?;
        }

        return Ok(CodeIssue::StepOwed {
            owed,
            browser_session_id: opened_here.then_some(auth_session_id),
        });
    }

    let client_id = auth_session.client_id;
    let remember_me = auth_session.remember_me;
    let reauth_session_id = auth_session.reauth_session_id;
    let factors = auth_session.factors_of(user_id);
    let admitted = admission
        .admit(AdmitLoginInput {
            user_id,
            auth_session,
            scope: scope.clone(),
            webapp_base_url: urls.webapp_base.to_string(),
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
            origin,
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
    if let Some(flow_id) = resumed_flow {
        sessions
            .update_compass_flow_id(auth_session_id, flow_id)
            .await?;
    }

    Ok(CodeIssue::Issued { sso_session })
}

impl<RR, IR, BR, LR, CR, RUR, UR, ASR, OC, ADM, SSO, MR, SR> BrokerService
    for BrokerServiceImpl<RR, IR, BR, LR, CR, RUR, UR, ASR, OC, ADM, SSO, MR, SR>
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
    MR: IdentityProviderMapperRepository,
    SR: SecurityEventRepository,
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

        let broker_session = self
            .broker_session_repository
            .get_by_broker_state(&input.state)
            .await?
            .in_realm(&scope)
            .map_err(|_| CoreError::BrokerSessionNotFound)?
            .ok_or(CoreError::BrokerSessionNotFound)?;

        if input.initiated_session_id != Some(broker_session.get().id) {
            warn!("refused a broker callback: this browser did not start the login");
            return Err(CoreError::BrokerSessionNotFound);
        }

        let origin = SessionOrigin {
            user_agent: input.user_agent.clone(),
            ip_address: input.ip_address.clone(),
            trace_id: input.trace_id.clone(),
        };

        // 1. Handle IdP errors - redirect to client with error
        if let Some(error) = &input.error {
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

            self.record_broker_login_failure(
                scope.id(),
                None,
                broker_session.get().client_id,
                &origin,
                serde_json::json!({ "reason": "idp_error" }),
            )
            .await;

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

        let session = broker_session.get();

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
                    StepOutcome::refused(&e)
                        .with_duration(duration)
                        .with_message(idp_error.or_else(|| Some(e.to_string()))),
                );
                self.flow_recorder
                    .complete_flow(flow_id, FlowStatus::Failure, duration, None);
                self.record_broker_login_failure(
                    scope.id(),
                    None,
                    session.client_id,
                    &origin,
                    serde_json::json!({
                        "reason": "idp_token_exchange_failed",
                        "provider": idp.get().alias,
                    }),
                )
                .await;
                return Err(e);
            }
        };

        // 7. Extract user info from tokens
        let configured_mappers = self.mapper_repository.list_by_provider(idp.get().id).await;
        let ExtractedUserInfo {
            info: user_info,
            userinfo_incomplete,
        } = match self
            .extract_user_info_for(
                &oauth_config,
                &token_response,
                session.nonce.as_deref(),
                mappers_need_userinfo(&configured_mappers, &oauth_config),
            )
            .await
        {
            Ok(extracted) => extracted,
            Err(e) => {
                self.record_broker_login_failure(
                    scope.id(),
                    None,
                    session.client_id,
                    &origin,
                    serde_json::json!({
                        "reason": "idp_userinfo_extraction_failed",
                        "provider": idp.get().alias,
                    }),
                )
                .await;
                return Err(e);
            }
        };

        // 8. Find or create user
        let ResolvedUser {
            user,
            is_new: is_new_user,
            first_contact,
        } = match self
            .find_or_create_user(&scope, &idp, &user_info, Some(&token_response.access_token))
            .await
        {
            Ok(resolved) => resolved,
            Err(CoreError::LinkOnlyUserNotFound) => {
                self.record_broker_login_failure(
                    scope.id(),
                    None,
                    session.client_id,
                    &origin,
                    serde_json::json!({
                        "reason": "link_only_user_not_found",
                        "provider": idp.get().alias,
                    }),
                )
                .await;
                return Err(CoreError::LinkOnlyUserNotFound);
            }
            Err(e) => return Err(e),
        };

        if !user.enabled {
            self.record_broker_login_failure(
                scope.id(),
                Some(user.id),
                session.client_id,
                &origin,
                serde_json::json!({ "reason": "user_disabled" }),
            )
            .await;
            return Err(CoreError::UserDisabled);
        }

        apply_identity_provider_mappers(
            self.mapper_repository.as_ref(),
            self.security_event_repository.as_ref(),
            MapperRun {
                realm_id: scope.id(),
                provider_id: idp.get().id,
                user_id: user.id,
                claims: &user_info.claims,
                first_contact,
            },
            configured_mappers,
            userinfo_incomplete,
        )
        .await;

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
            LoginUrls {
                issuer_base: &input.base_url,
                webapp_base: &input.webapp_base_url,
            },
            &authorization_code,
            flow_id.as_ref().map(|id| id.0),
            origin,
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
                    login_action_token: None,
                });
            }
            CodeIssue::StepOwed {
                owed,
                browser_session_id,
            } => {
                return Ok(BrokerCallbackOutput {
                    redirect_url: login_step_url(
                        &input.webapp_base_url,
                        scope.name(),
                        &owed.step,
                        &client.client_id,
                        &session.redirect_uri,
                        session.state.as_deref(),
                    ),
                    authorization_code: None,
                    user_id: user.id,
                    is_new_user,
                    client_id: client.client_id,
                    browser_session_id,
                    sso_session: None,
                    login_action_token: Some(owed.step_token),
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
            login_action_token: None,
        })
    }

    async fn extract_user_info(
        &self,
        config: &OAuthProviderConfig,
        token_response: &OAuthTokenResponse,
        expected_nonce: Option<&str>,
    ) -> Result<BrokeredUserInfo, CoreError> {
        self.extract_user_info_for(config, token_response, expected_nonce, false)
            .await
            .map(|extracted| extracted.info)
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

const MAPPER_TARGET: &str = "identity_provider_mapper";
const PROVIDER_TARGET: &str = "identity_provider";
const REASON_LOOKUP: &str = "lookup_failed";
const REASON_USERINFO: &str = "userinfo_failed";
const REASON_TRANSACTION: &str = "transaction_failed";

struct MapperRun<'a> {
    realm_id: RealmId,
    provider_id: IdentityProviderId,
    user_id: Uuid,
    claims: &'a UpstreamClaims,
    first_contact: FirstContact,
}

#[derive(Default)]
struct AppliedSummary {
    granted: usize,
    set: usize,
    revoked: usize,
    mapper_ids: BTreeSet<Uuid>,
}

impl AppliedSummary {
    fn of(applied: &AppliedPlan) -> Option<Self> {
        let mut summary = Self::default();
        for done in applied
            .effects
            .iter()
            .filter(|done| done.outcome == EffectOutcome::Applied)
        {
            match done.effect {
                MappingEffect::Grant { .. } => summary.granted += 1,
                MappingEffect::Set { .. } => summary.set += 1,
                MappingEffect::Revoke { .. } => summary.revoked += 1,
            }
            summary.mapper_ids.insert(done.effect.mapper_id());
        }
        (summary.granted + summary.set + summary.revoked > 0).then_some(summary)
    }
}

fn skip_reason(skip: MapperSkip) -> &'static str {
    match skip {
        MapperSkip::TargetDeleted => "target_deleted",
        MapperSkip::ClaimShape => "claim_shape",
    }
}

fn mapper_applied_event(run: &MapperRun<'_>, summary: &AppliedSummary) -> SecurityEvent {
    let provider_id = Uuid::from(run.provider_id);
    SecurityEvent::without_actor(
        run.realm_id,
        SecurityEventType::IdentityProviderMapperApplied,
        EventStatus::Success,
    )
    .with_actor(run.user_id, ActorType::User)
    .with_target(PROVIDER_TARGET.to_string(), provider_id, None)
    .with_details(serde_json::json!({
        "identity_provider_id": provider_id,
        "granted": summary.granted,
        "set": summary.set,
        "revoked": summary.revoked,
        "mapper_ids": summary.mapper_ids,
    }))
}

fn mapper_failed_event(
    run: &MapperRun<'_>,
    mapper_id: Option<Uuid>,
    reason: &'static str,
) -> SecurityEvent {
    let provider_id = Uuid::from(run.provider_id);
    let event = SecurityEvent::without_actor(
        run.realm_id,
        SecurityEventType::IdentityProviderMapperFailed,
        EventStatus::Failure,
    )
    .with_actor(run.user_id, ActorType::User);
    let event = match mapper_id {
        Some(id) => event.with_target(MAPPER_TARGET.to_string(), id, None),
        None => event.with_target(PROVIDER_TARGET.to_string(), provider_id, None),
    };
    event.with_details(serde_json::json!({
        "identity_provider_id": provider_id,
        "mapper_id": mapper_id,
        "reason": reason,
    }))
}

async fn record_mapper_event<SR>(events: &SR, event: SecurityEvent)
where
    SR: SecurityEventRepository,
{
    if let Err(error) = events.store_event(event).await {
        warn!(%error, "could not record an identity provider mapper event");
    }
}

async fn apply_identity_provider_mappers<MR, SR>(
    mappers: &MR,
    events: &SR,
    run: MapperRun<'_>,
    configured: Result<Vec<IdentityProviderMapper>, CoreError>,
    userinfo_incomplete: bool,
) where
    MR: IdentityProviderMapperRepository,
    SR: SecurityEventRepository,
{
    let provider_id = Uuid::from(run.provider_id);

    let configured = match configured {
        Ok(configured) if configured.is_empty() => return,
        Ok(configured) => configured,
        Err(error) => {
            warn!(%provider_id, %error, "identity provider mappers could not be loaded; the login continues");
            record_mapper_event(events, mapper_failed_event(&run, None, REASON_LOOKUP)).await;
            return;
        }
    };

    if userinfo_incomplete {
        warn!(%provider_id, "userinfo could not complete the upstream claims; mappers skipped for this login");
        record_mapper_event(events, mapper_failed_event(&run, None, REASON_USERINFO)).await;
        return;
    }

    let owned = match mappers.list_owned(run.provider_id, run.user_id).await {
        Ok(owned) => owned,
        Err(error) => {
            warn!(%provider_id, %error, "mapper grants could not be loaded; the login continues");
            record_mapper_event(events, mapper_failed_event(&run, None, REASON_LOOKUP)).await;
            return;
        }
    };

    let plan = plan_mappers(&configured, run.claims, run.first_contact, &owned);
    if plan.is_empty() {
        return;
    }

    let applied = match mappers.apply_plan(run.user_id, run.realm_id, &plan).await {
        Ok(applied) => applied,
        Err(error) => {
            warn!(%provider_id, %error, "identity provider mappers were rolled back; the login continues");
            record_mapper_event(events, mapper_failed_event(&run, None, REASON_TRANSACTION)).await;
            return;
        }
    };

    for done in &applied.effects {
        if let EffectOutcome::Skipped(skip) = done.outcome {
            let mapper_id = done.effect.mapper_id();
            warn!(%provider_id, %mapper_id, reason = skip_reason(skip), "identity provider mapper skipped");
            record_mapper_event(
                events,
                mapper_failed_event(&run, Some(mapper_id), skip_reason(skip)),
            )
            .await;
        }
    }

    if let Some(summary) = AppliedSummary::of(&applied) {
        record_mapper_event(events, mapper_applied_event(&run, &summary)).await;
    }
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
    use crate::domain::user::entities::RequiredAction;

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
        owing_nothing(&mut admission);
        admission.expect_admit().times(1).returning(|_| {
            Box::pin(async {
                Ok(LoginAdmission::ConsentRequired {
                    redirect_url: "https://app.example/consent?consent_token=t".to_string(),
                })
            })
        });
        admission
    }

    fn urls() -> LoginUrls<'static> {
        LoginUrls {
            issuer_base: "https://auth.example",
            webapp_base: "https://app.example",
        }
    }

    fn owing_nothing(admission: &mut MockLoginAdmissionPort) {
        admission
            .expect_owed_step()
            .returning(|_, _, _, _| Box::pin(async { Ok(None) }));
    }

    fn admitting() -> MockLoginAdmissionPort {
        let mut admission = MockLoginAdmissionPort::new();
        owing_nothing(&mut admission);
        admission
            .expect_admit()
            .times(1)
            .returning(|_| Box::pin(async { Ok(LoginAdmission::Proceed) }));
        admission
    }

    fn owing(step: PendingAuthStep) -> MockLoginAdmissionPort {
        let mut admission = MockLoginAdmissionPort::new();
        admission
            .expect_owed_step()
            .times(1)
            .returning(move |_, _, _, _| {
                let step = step.clone();
                Box::pin(async move {
                    Ok(Some(OwedLoginStep {
                        step,
                        step_token: "step-token".to_string(),
                    }))
                })
            });
        admission.expect_admit().never();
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
            .withf(move |_, user, client, remember_me, reauth, factors, _| {
                *user == user_id
                    && *client == client_id
                    && !*remember_me
                    && reauth.is_none()
                    && factors
                        .iter()
                        .any(|used| used.factor == AuthenticationFactor::IdentityProvider)
            })
            .times(1)
            .returning(move |_, _, _, _, _, _, _| {
                Box::pin(async move { Ok(opened(sso_session_id)) })
            });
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
            urls(),
            "the-code",
            None,
            SessionOrigin::default(),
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
            urls(),
            "the-code",
            None,
            SessionOrigin::default(),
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
            urls(),
            "the-code",
            None,
            SessionOrigin::default(),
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
            urls(),
            "the-code",
            None,
            SessionOrigin::default(),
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
    async fn ghsa_8rr8_cchv_m6vv_a_brokered_login_owing_the_otp_gets_a_step_token_and_no_code() {
        let (scope, session) = scope_and_session();
        let session_id = session.id;
        let user_id = Uuid::new_v4();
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
        sessions.expect_complete_login().never();

        let issue = issue_login_code(
            &sessions,
            &owing(PendingAuthStep::OtpChallenge),
            &opening_nothing(),
            &scope,
            user_id,
            CodeTarget::Existing(session_id),
            urls(),
            "the-code",
            None,
            SessionOrigin::default(),
        )
        .await
        .expect("an owed step is not an error");

        assert_eq!(
            issue,
            CodeIssue::StepOwed {
                owed: OwedLoginStep {
                    step: PendingAuthStep::OtpChallenge,
                    step_token: "step-token".to_string(),
                },
                browser_session_id: None,
            }
        );
    }

    #[tokio::test]
    async fn ghsa_8rr8_cchv_m6vv_the_step_is_judged_on_the_factors_the_login_holds() {
        let (scope, session) = scope_and_session();
        let session_id = session.id;
        let user_id = Uuid::new_v4();
        let mut sessions = MockAuthSessionRepository::new();
        let found = session.clone();
        sessions.expect_get_by_session_code().returning(move |_| {
            let found = found.clone();
            Box::pin(async move { Ok(Unscoped::new(found)) })
        });
        sessions
            .expect_record_verified_factor()
            .returning(|_, _| Box::pin(async { Ok(()) }));
        let mut admission = MockLoginAdmissionPort::new();
        admission
            .expect_owed_step()
            .withf(move |user, login, _, issuer_base| {
                *user == user_id
                    && login.id == session_id
                    && login
                        .factors_of(user_id)
                        .iter()
                        .any(|used| used.factor == AuthenticationFactor::IdentityProvider)
                    && issuer_base == "https://auth.example"
            })
            .times(1)
            .returning(|_, _, _, _| {
                Box::pin(async {
                    Ok(Some(OwedLoginStep {
                        step: PendingAuthStep::OtpChallenge,
                        step_token: "step-token".to_string(),
                    }))
                })
            });

        let issue = issue_login_code(
            &sessions,
            &admission,
            &opening_nothing(),
            &scope,
            user_id,
            CodeTarget::Existing(session_id),
            urls(),
            "the-code",
            None,
            SessionOrigin::default(),
        )
        .await
        .expect("an owed step is not an error");

        assert!(matches!(issue, CodeIssue::StepOwed { .. }));
    }

    #[tokio::test]
    async fn ghsa_8rr8_cchv_m6vv_a_step_owed_on_a_session_the_callback_opened_names_it() {
        let (scope, session) = scope_and_session();
        let stored = session.clone();
        let session_id = session.id;
        let mut sessions = MockAuthSessionRepository::new();
        sessions.expect_create().times(1).returning({
            let stored = stored.clone();
            move |_| {
                let stored = stored.clone();
                Box::pin(async move { Ok(stored) })
            }
        });
        sessions.expect_complete_login().never();
        let enrolment = PendingAuthStep::RequiredActions(vec![RequiredAction::ConfigureOtp]);

        let issue = issue_login_code(
            &sessions,
            &owing(enrolment.clone()),
            &opening_nothing(),
            &scope,
            Uuid::new_v4(),
            CodeTarget::New(Box::new(session)),
            urls(),
            "the-code",
            None,
            SessionOrigin::default(),
        )
        .await
        .expect("an owed step is not an error");

        assert_eq!(
            issue,
            CodeIssue::StepOwed {
                owed: OwedLoginStep {
                    step: enrolment,
                    step_token: "step-token".to_string(),
                },
                browser_session_id: Some(session_id),
            }
        );
    }

    #[tokio::test]
    async fn a_step_owed_on_a_resumed_login_is_recorded_on_the_broker_flow() {
        let (scope, session) = scope_and_session();
        let session_id = session.id;
        let flow_id = Uuid::new_v4();
        let mut sessions = MockAuthSessionRepository::new();
        let found = session.clone();
        sessions.expect_get_by_session_code().returning(move |_| {
            let found = found.clone();
            Box::pin(async move { Ok(Unscoped::new(found)) })
        });
        sessions
            .expect_record_verified_factor()
            .returning(|_, _| Box::pin(async { Ok(()) }));
        sessions
            .expect_update_compass_flow_id()
            .withf(move |id, flow| *id == session_id && *flow == flow_id)
            .times(1)
            .returning(|_, _| Box::pin(async { Ok(()) }));

        issue_login_code(
            &sessions,
            &owing(PendingAuthStep::OtpChallenge),
            &opening_nothing(),
            &scope,
            Uuid::new_v4(),
            CodeTarget::Existing(session_id),
            urls(),
            "the-code",
            Some(flow_id),
            SessionOrigin::default(),
        )
        .await
        .expect("an owed step is not an error");
    }

    #[test]
    fn the_otp_page_keeps_the_sign_in_query_of_the_application() {
        assert_eq!(
            login_step_url(
                "https://app.example/",
                "realm",
                &PendingAuthStep::OtpChallenge,
                "my spa",
                "https://client.example/cb?x=1",
                Some("s&t"),
            ),
            "https://app.example/realms/realm/authentication/otp?client_id=my%20spa&redirect_uri=https%3A%2F%2Fclient.example%2Fcb%3Fx%3D1&state=s%26t"
        );
    }

    #[test]
    fn the_otp_page_url_leaves_out_a_state_the_application_did_not_send() {
        assert_eq!(
            login_step_url(
                "https://app.example",
                "realm",
                &PendingAuthStep::OtpChallenge,
                "spa",
                "https://client.example/cb",
                None,
            ),
            "https://app.example/realms/realm/authentication/otp?client_id=spa&redirect_uri=https%3A%2F%2Fclient.example%2Fcb"
        );
    }

    #[test]
    fn required_actions_open_on_the_first_one() {
        assert_eq!(
            login_step_url(
                "https://app.example",
                "realm",
                &PendingAuthStep::RequiredActions(vec![
                    RequiredAction::ConfigureOtp,
                    RequiredAction::VerifyEmail,
                ]),
                "spa",
                "https://client.example/cb",
                None,
            ),
            "https://app.example/realms/realm/authentication/required-action?execution=CONFIGURE_OTP"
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
        owing_nothing(&mut admission);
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
            urls(),
            "the-code",
            None,
            SessionOrigin::default(),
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
            urls(),
            "the-code",
            None,
            SessionOrigin::default(),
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
    fn userinfo_without_email_verified_keeps_the_id_token_verification() {
        let merged = complete_email_from_userinfo(
            brokered("42", Some("jane@example.com"), Some(true)),
            brokered("42", Some("jane@example.com"), None),
        );

        assert_eq!(merged.email.as_deref(), Some("jane@example.com"));
        assert_eq!(merged.email_verified, Some(true));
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
    fn custom_email_verified_claim_is_cleared_when_userinfo_changes_email() {
        use ferriskey_abyss::identity_provider::mapper::{ClaimPath, UpstreamClaims};

        let make_claims = |value: serde_json::Value| match value {
            serde_json::Value::Object(map) => UpstreamClaims::new(map),
            _ => UpstreamClaims::default(),
        };

        let token = BrokeredUserInfo {
            subject: "42".to_string(),
            email: Some("old@example.com".to_string()),
            email_verified: Some(true),
            claims: make_claims(
                serde_json::json!({"sub": "42", "email": "old@example.com", "custom_verified": true}),
            ),
            ..Default::default()
        };
        let userinfo = BrokeredUserInfo {
            subject: "42".to_string(),
            email: Some("new@example.com".to_string()),
            email_verified: None,
            claims: make_claims(serde_json::json!({"sub": "42", "email": "new@example.com"})),
            ..Default::default()
        };

        let merged = complete_email_from_userinfo_with_claim(token, userinfo, "custom_verified");
        assert_eq!(
            merged
                .claims
                .get(&"custom_verified".parse::<ClaimPath>().unwrap()),
            None
        );
    }

    #[test]
    fn userinfo_completes_missing_email_even_when_token_had_custom_verified_claim() {
        let token = brokered("42", None, Some(true));
        let userinfo = brokered("42", Some("jane@example.com"), Some(false));

        let merged = complete_email_from_userinfo_with_claim(token, userinfo, "custom_verified");
        assert_eq!(merged.email.as_deref(), Some("jane@example.com"));
        assert_eq!(merged.email_verified, Some(false));
    }

    #[test]
    fn userinfo_with_oauth_id_fallback_subject_is_ignored_for_oidc_merge() {
        let token = brokered("42", None, Some(true));
        let mut userinfo = brokered("42", Some("jane@example.com"), Some(true));
        userinfo.subject_from_fallback = true;

        assert!(!userinfo_matches_oidc_subject(&token, &userinfo));
        let merged = complete_email_from_userinfo_with_claim(token, userinfo, "custom_verified");
        assert_eq!(merged.email, None);
        assert_eq!(merged.email_verified, Some(true));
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

#[cfg(test)]
mod mapper_step_tests {
    use std::sync::Mutex;

    use chrono::{TimeZone, Utc};
    use serde_json::json;

    use super::*;
    use crate::domain::abyss::identity_provider::broker::BrokerAuthSession;
    use crate::domain::abyss::identity_provider::broker::entities::IdentityProviderLinkParams;
    use crate::domain::abyss::identity_provider::broker::ports::MockIdentityProviderLinkRepository;
    use crate::domain::abyss::identity_provider::mapper::ports::MockIdentityProviderMapperRepository;
    use crate::domain::abyss::identity_provider::mapper::{
        AppliedEffect, ClaimCondition, ClaimMatch, ClaimPath, Conditions, IdentityProviderMapper,
        IdpMapperConfig, IdpMapperSyncMode, MapperTarget,
    };
    use crate::domain::abyss::identity_provider::ports::MockIdentityProviderRepository;
    use crate::domain::abyss::identity_provider::{
        IdentityProviderConfig, IdentityProviderCreationConfig,
    };
    use crate::domain::authentication::ports::{
        MockAuthSessionRepository, MockLoginAdmissionPort, MockSsoSessionPort,
    };
    use crate::domain::client::ports::{MockClientRepository, MockRedirectUriRepository};
    use crate::domain::common::services::tests::{
        create_test_realm_with_name, create_test_user_with_realm,
    };
    use crate::domain::realm::entities::Unscoped;
    use crate::domain::realm::ports::MockRealmRepository;
    use crate::domain::seawatch::ports::MockSecurityEventRepository;
    use crate::domain::user::ports::MockUserRepository;
    use ferriskey_compass::recorder::FlowRecorder;

    type Captured = Arc<Mutex<Vec<SecurityEvent>>>;

    const ADMIN_ROLE: u128 = 500;

    fn provider_id() -> IdentityProviderId {
        IdentityProviderId::new(Uuid::from_u128(1000))
    }

    fn realm_id() -> RealmId {
        RealmId::new(Uuid::from_u128(2000))
    }

    fn user_id() -> Uuid {
        Uuid::from_u128(3000)
    }

    fn claims(value: serde_json::Value) -> UpstreamClaims {
        match value {
            serde_json::Value::Object(map) => UpstreamClaims::new(map),
            _ => UpstreamClaims::default(),
        }
    }

    fn admin_mapper(n: u128, sync_mode: IdpMapperSyncMode) -> IdentityProviderMapper {
        let conditions = Conditions::try_from(vec![ClaimCondition {
            claim: "groups".parse::<ClaimPath>().unwrap(),
            matches: ClaimMatch::Contains("data-admins".to_string()),
        }])
        .unwrap();
        let at = Utc.timestamp_opt(1_700_000_000 + n as i64, 0).unwrap();
        IdentityProviderMapper {
            id: Uuid::from_u128(n),
            identity_provider_id: provider_id(),
            realm_id: realm_id(),
            name: format!("mapper-{n}"),
            sync_mode,
            config: IdpMapperConfig::ClaimToRole {
                conditions,
                role_id: Uuid::from_u128(ADMIN_ROLE),
            },
            created_at: at,
            updated_at: at,
        }
    }

    fn admin_grant(mapper: u128) -> MappingEffect {
        MappingEffect::Grant {
            mapper_id: Uuid::from_u128(mapper),
            target: MapperTarget::Role(Uuid::from_u128(ADMIN_ROLE)),
        }
    }

    fn applied(effect: MappingEffect, outcome: EffectOutcome) -> AppliedPlan {
        AppliedPlan {
            effects: vec![AppliedEffect { effect, outcome }],
        }
    }

    fn recording_events(store_fails: bool) -> (MockSecurityEventRepository, Captured) {
        let captured = Captured::default();
        let sink = Arc::clone(&captured);
        let mut events = MockSecurityEventRepository::new();
        events.expect_store_event().returning(move |event| {
            sink.lock().unwrap().push(event);
            Box::pin(async move {
                if store_fails {
                    Err(CoreError::InternalServerError)
                } else {
                    Ok(())
                }
            })
        });
        (events, captured)
    }

    fn silent_events() -> MockSecurityEventRepository {
        let mut events = MockSecurityEventRepository::new();
        events.expect_store_event().never();
        events
    }

    fn mappers_listing(
        configured: Vec<IdentityProviderMapper>,
    ) -> MockIdentityProviderMapperRepository {
        let mut mappers = MockIdentityProviderMapperRepository::new();
        mappers
            .expect_list_by_provider()
            .times(1)
            .returning(move |_| {
                let configured = configured.clone();
                Box::pin(async move { Ok(configured) })
            });
        mappers
    }

    async fn apply_all<MR, SR>(mappers: &MR, events: &SR, run: MapperRun<'_>)
    where
        MR: IdentityProviderMapperRepository,
        SR: SecurityEventRepository,
    {
        let configured = mappers.list_by_provider(run.provider_id).await;
        apply_identity_provider_mappers(mappers, events, run, configured, false).await;
    }

    fn run(claims: &UpstreamClaims, first_contact: FirstContact) -> MapperRun<'_> {
        MapperRun {
            realm_id: realm_id(),
            provider_id: provider_id(),
            user_id: user_id(),
            claims,
            first_contact,
        }
    }

    fn matching_claims() -> UpstreamClaims {
        claims(json!({"groups": ["a", "data-admins"]}))
    }

    fn event_types(captured: &Captured) -> Vec<SecurityEventType> {
        captured
            .lock()
            .unwrap()
            .iter()
            .map(|event| event.event_type.clone())
            .collect()
    }

    #[tokio::test]
    async fn first_contact_applies_the_import_mappers() {
        let mut mappers = mappers_listing(vec![admin_mapper(1, IdpMapperSyncMode::Import)]);
        mappers
            .expect_list_owned()
            .times(1)
            .returning(|_, _| Box::pin(async { Ok(Vec::new()) }));
        mappers
            .expect_apply_plan()
            .times(1)
            .withf(|user, realm, plan| {
                *user == user_id() && *realm == realm_id() && plan.effects == [admin_grant(1)]
            })
            .returning(|_, _, _| {
                Box::pin(async { Ok(applied(admin_grant(1), EffectOutcome::Applied)) })
            });
        let (events, captured) = recording_events(false);
        let claims = matching_claims();

        apply_all(&mappers, &events, run(&claims, FirstContact::Yes)).await;

        assert_eq!(
            event_types(&captured),
            vec![SecurityEventType::IdentityProviderMapperApplied]
        );
        let stored = captured.lock().unwrap();
        let details = stored[0].details.as_ref().unwrap();
        assert_eq!(details["granted"], 1);
        assert_eq!(details["set"], 0);
        assert_eq!(details["revoked"], 0);
        assert_eq!(details["mapper_ids"], json!([Uuid::from_u128(1)]));
    }

    #[tokio::test]
    async fn a_returning_login_with_only_import_mappers_applies_nothing() {
        let mut mappers = mappers_listing(vec![admin_mapper(1, IdpMapperSyncMode::Import)]);
        mappers
            .expect_list_owned()
            .times(1)
            .returning(|_, _| Box::pin(async { Ok(Vec::new()) }));
        mappers.expect_apply_plan().never();
        let claims = matching_claims();

        apply_all(&mappers, &silent_events(), run(&claims, FirstContact::No)).await;
    }

    #[tokio::test]
    async fn a_login_without_mappers_loads_nothing_else() {
        let mut mappers = mappers_listing(Vec::new());
        mappers.expect_list_owned().never();
        mappers.expect_apply_plan().never();
        let claims = matching_claims();

        apply_all(&mappers, &silent_events(), run(&claims, FirstContact::Yes)).await;
    }

    #[tokio::test]
    async fn a_failing_transaction_records_one_failed_event_and_returns() {
        let mut mappers = mappers_listing(vec![admin_mapper(1, IdpMapperSyncMode::Force)]);
        mappers
            .expect_list_owned()
            .returning(|_, _| Box::pin(async { Ok(Vec::new()) }));
        mappers
            .expect_apply_plan()
            .times(1)
            .returning(|_, _, _| Box::pin(async { Err(CoreError::InternalServerError) }));
        let (events, captured) = recording_events(false);
        let claims = matching_claims();

        apply_all(&mappers, &events, run(&claims, FirstContact::No)).await;

        assert_eq!(
            event_types(&captured),
            vec![SecurityEventType::IdentityProviderMapperFailed]
        );
        let stored = captured.lock().unwrap();
        assert_eq!(
            stored[0].details.as_ref().unwrap()["reason"],
            REASON_TRANSACTION
        );
    }

    #[tokio::test]
    async fn a_deleted_target_records_a_failed_event_naming_the_mapper() {
        let mut mappers = mappers_listing(vec![admin_mapper(7, IdpMapperSyncMode::Import)]);
        mappers
            .expect_list_owned()
            .returning(|_, _| Box::pin(async { Ok(Vec::new()) }));
        mappers.expect_apply_plan().times(1).returning(|_, _, _| {
            Box::pin(async {
                Ok(applied(
                    admin_grant(7),
                    EffectOutcome::Skipped(MapperSkip::TargetDeleted),
                ))
            })
        });
        let (events, captured) = recording_events(false);
        let claims = matching_claims();

        apply_all(&mappers, &events, run(&claims, FirstContact::Yes)).await;

        assert_eq!(
            event_types(&captured),
            vec![SecurityEventType::IdentityProviderMapperFailed]
        );
        let stored = captured.lock().unwrap();
        let details = stored[0].details.as_ref().unwrap();
        assert_eq!(details["reason"], "target_deleted");
        assert_eq!(details["mapper_id"], json!(Uuid::from_u128(7)));
        assert_eq!(stored[0].target_id, Some(Uuid::from_u128(7)));
        assert_eq!(stored[0].status, EventStatus::Failure);
    }

    #[tokio::test]
    async fn an_already_present_effect_records_no_event() {
        let mut mappers = mappers_listing(vec![admin_mapper(1, IdpMapperSyncMode::Import)]);
        mappers
            .expect_list_owned()
            .returning(|_, _| Box::pin(async { Ok(Vec::new()) }));
        mappers.expect_apply_plan().times(1).returning(|_, _, _| {
            Box::pin(async { Ok(applied(admin_grant(1), EffectOutcome::AlreadyPresent)) })
        });
        let claims = matching_claims();

        apply_all(&mappers, &silent_events(), run(&claims, FirstContact::Yes)).await;
    }

    #[tokio::test]
    async fn a_failing_event_store_does_not_stop_the_login_path() {
        let mut mappers = mappers_listing(vec![admin_mapper(1, IdpMapperSyncMode::Import)]);
        mappers
            .expect_list_owned()
            .returning(|_, _| Box::pin(async { Ok(Vec::new()) }));
        mappers
            .expect_apply_plan()
            .returning(|_, _, _| Box::pin(async { Err(CoreError::InternalServerError) }));
        let (events, captured) = recording_events(true);
        let claims = matching_claims();

        apply_all(&mappers, &events, run(&claims, FirstContact::Yes)).await;

        assert_eq!(captured.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn an_unreadable_mapper_list_records_a_failed_event() {
        let mut mappers = MockIdentityProviderMapperRepository::new();
        mappers
            .expect_list_by_provider()
            .returning(|_| Box::pin(async { Err(CoreError::InternalServerError) }));
        mappers.expect_apply_plan().never();
        let (events, captured) = recording_events(false);
        let claims = matching_claims();

        apply_all(&mappers, &events, run(&claims, FirstContact::Yes)).await;

        assert_eq!(
            event_types(&captured),
            vec![SecurityEventType::IdentityProviderMapperFailed]
        );
    }

    #[tokio::test]
    async fn events_never_carry_claim_values() {
        let mut mappers = mappers_listing(vec![admin_mapper(1, IdpMapperSyncMode::Import)]);
        mappers
            .expect_list_owned()
            .returning(|_, _| Box::pin(async { Ok(Vec::new()) }));
        mappers.expect_apply_plan().returning(|_, _, _| {
            Box::pin(async {
                Ok(AppliedPlan {
                    effects: vec![
                        AppliedEffect {
                            effect: admin_grant(1),
                            outcome: EffectOutcome::Applied,
                        },
                        AppliedEffect {
                            effect: MappingEffect::Set {
                                mapper_id: Uuid::from_u128(1),
                                target: MapperTarget::Attribute("department".to_string()),
                                value: "finance-secret".to_string(),
                            },
                            outcome: EffectOutcome::Skipped(MapperSkip::ClaimShape),
                        },
                    ],
                })
            })
        });
        let (events, captured) = recording_events(false);
        let claims = claims(json!({"groups": ["data-admins"], "department": "finance-secret"}));

        apply_all(&mappers, &events, run(&claims, FirstContact::Yes)).await;

        let rendered = format!("{:?}", captured.lock().unwrap());
        assert!(!rendered.contains("finance-secret"));
        assert_eq!(captured.lock().unwrap().len(), 2);
    }

    #[test]
    fn userinfo_overrides_profile_claims_but_never_the_token_owned_ones() {
        let token = BrokeredUserInfo {
            subject: "42".to_string(),
            claims: claims(json!({"sub": "42", "iss": "https://idp", "department": "from-token"})),
            ..Default::default()
        };
        let userinfo = BrokeredUserInfo {
            subject: "42".to_string(),
            claims: claims(
                json!({"sub": "42", "iss": "https://evil", "department": "from-userinfo", "groups": ["g"]}),
            ),
            ..Default::default()
        };

        let merged = complete_email_from_userinfo(token, userinfo);

        let read = |raw: &str| {
            merged
                .claims
                .get(&raw.parse::<ClaimPath>().unwrap())
                .cloned()
        };
        assert_eq!(read("department"), Some(json!("from-userinfo")));
        assert_eq!(read("groups"), Some(json!(["g"])));
        assert_eq!(read("iss"), Some(json!("https://idp")));
    }

    #[test]
    fn userinfo_for_another_subject_contributes_no_claims() {
        let token = BrokeredUserInfo {
            subject: "42".to_string(),
            claims: claims(json!({"sub": "42"})),
            ..Default::default()
        };
        let userinfo = BrokeredUserInfo {
            subject: "43".to_string(),
            claims: claims(json!({"groups": ["g"]})),
            ..Default::default()
        };

        let merged = complete_email_from_userinfo(token, userinfo);

        assert_eq!(
            merged.claims.get(&"groups".parse::<ClaimPath>().unwrap()),
            None
        );
    }

    #[test]
    fn id_token_claims_are_kept_whole() {
        let info = user_info_from_claims(
            json!({"sub": "42", "groups": ["g"], "n": {"a": 1}}),
            "email_verified",
        )
        .unwrap();

        assert_eq!(
            info.claims.get(&"n.a".parse::<ClaimPath>().unwrap()),
            Some(&json!(1))
        );
        assert_eq!(
            info.claims.get(&"groups".parse::<ClaimPath>().unwrap()),
            Some(&json!(["g"]))
        );
    }

    #[test]
    fn the_debug_output_of_the_claims_holds_keys_and_no_values() {
        let info = BrokeredUserInfo {
            subject: "42".to_string(),
            claims: claims(json!({"department": "finance-secret"})),
            ..Default::default()
        };

        let printed = format!("{info:?}");

        assert!(printed.contains("department"));
        assert!(!printed.contains("finance-secret"));
    }

    struct NoBrokerSessions;

    impl BrokerAuthSessionRepository for NoBrokerSessions {
        async fn create(
            &self,
            _request: CreateBrokerAuthSessionRequest,
        ) -> Result<BrokerAuthSession, CoreError> {
            Err(CoreError::InternalServerError)
        }

        async fn get_by_broker_state(
            &self,
            _broker_state: &str,
        ) -> Result<Option<Unscoped<BrokerAuthSession>>, CoreError> {
            Ok(None)
        }

        async fn get_by_id(
            &self,
            _id: Uuid,
        ) -> Result<Option<Unscoped<BrokerAuthSession>>, CoreError> {
            Ok(None)
        }

        async fn delete(&self, _session: &Scoped<BrokerAuthSession>) -> Result<(), CoreError> {
            Ok(())
        }

        async fn delete_expired(
            &self,
            _before: DateTime<Utc>,
            _limit: u64,
        ) -> Result<u64, CoreError> {
            Ok(0)
        }
    }

    struct NoOAuth;

    impl OAuthClient for NoOAuth {
        async fn exchange_code(
            &self,
            _token_url: &str,
            _code: &str,
            _redirect_uri: &str,
            _client_id: &str,
            _client_secret: &str,
            _code_verifier: Option<&str>,
        ) -> Result<OAuthTokenResponse, CoreError> {
            Err(CoreError::InternalServerError)
        }

        async fn fetch_userinfo(
            &self,
            _userinfo_url: &str,
            _access_token: &str,
            _provider_id: Option<&str>,
            _email_verified_claim: Option<&str>,
        ) -> Result<BrokeredUserInfo, CoreError> {
            Err(CoreError::InternalServerError)
        }

        async fn fetch_jwks(&self, _jwks_url: &str) -> Result<serde_json::Value, CoreError> {
            Err(CoreError::InternalServerError)
        }
    }

    type TestBroker = BrokerServiceImpl<
        MockRealmRepository,
        MockIdentityProviderRepository,
        NoBrokerSessions,
        MockIdentityProviderLinkRepository,
        MockClientRepository,
        MockRedirectUriRepository,
        MockUserRepository,
        MockAuthSessionRepository,
        NoOAuth,
        MockLoginAdmissionPort,
        MockSsoSessionPort,
        MockIdentityProviderMapperRepository,
        MockSecurityEventRepository,
    >;

    fn broker(users: MockUserRepository, links: MockIdentityProviderLinkRepository) -> TestBroker {
        BrokerServiceImpl::new(
            Arc::new(MockRealmRepository::new()),
            Arc::new(MockIdentityProviderRepository::new()),
            Arc::new(NoBrokerSessions),
            Arc::new(links),
            Arc::new(MockClientRepository::new()),
            Arc::new(MockRedirectUriRepository::new()),
            Arc::new(users),
            Arc::new(MockAuthSessionRepository::new()),
            Arc::new(NoOAuth),
            Arc::new(MockLoginAdmissionPort::new()),
            Arc::new(MockSsoSessionPort::new()),
            Arc::new(MockIdentityProviderMapperRepository::new()),
            Arc::new(MockSecurityEventRepository::new()),
            FlowRecorder::disabled(),
        )
    }

    fn scope() -> RealmScope {
        RealmScope::from_realm(create_test_realm_with_name("realm"))
    }

    fn provider(scope: &RealmScope, trust_email: bool) -> Scoped<IdentityProvider> {
        let provider = IdentityProvider::new(IdentityProviderCreationConfig {
            realm_id: scope.id(),
            alias: "idp".to_string(),
            provider_id: "oidc".to_string(),
            enabled: true,
            display_name: None,
            first_broker_login_flow_alias: None,
            post_broker_login_flow_alias: None,
            store_token: false,
            add_read_token_role_on_create: false,
            trust_email,
            link_only: false,
            config: IdentityProviderConfig {
                client_id: Some("client".to_string()),
                client_secret: None,
                extra: json!({}),
            },
        });
        Unscoped::new(provider).in_realm(scope).unwrap()
    }

    fn link_for(user: &User, idp: &Scoped<IdentityProvider>) -> IdentityProviderLink {
        IdentityProviderLink::new(IdentityProviderLinkParams {
            user_id: user.id,
            identity_provider_id: idp.get().id,
            identity_provider_user_id: "42".to_string(),
            identity_provider_username: "jane".to_string(),
            token: None,
        })
    }

    fn created_link() -> MockIdentityProviderLinkRepository {
        let mut links = MockIdentityProviderLinkRepository::new();
        links
            .expect_get_by_provider_and_external_id()
            .returning(|_, _| Box::pin(async { Ok(None) }));
        links.expect_create().times(1).returning(|request| {
            let link = IdentityProviderLink::new(IdentityProviderLinkParams {
                user_id: request.user_id,
                identity_provider_id: IdentityProviderId::new(request.identity_provider_id),
                identity_provider_user_id: request.identity_provider_user_id,
                identity_provider_username: request.identity_provider_username,
                token: None,
            });
            Box::pin(async move { Ok(link) })
        });
        links
    }

    #[tokio::test]
    async fn a_user_linked_by_trusted_email_on_this_login_is_a_first_contact() {
        let scope = scope();
        let idp = provider(&scope, true);
        let mut local = create_test_user_with_realm(scope.realm());
        local.email = Some("jane@example.com".to_string());
        local.email_verified = true;
        let mut users = MockUserRepository::new();
        let found = local.clone();
        users.expect_get_by_email().returning(move |_, _| {
            let found = found.clone();
            Box::pin(async move { Ok(Some(found)) })
        });
        let info = BrokeredUserInfo {
            subject: "42".to_string(),
            email: Some("jane@example.com".to_string()),
            email_verified: Some(true),
            ..Default::default()
        };

        let resolved = broker(users, created_link())
            .find_or_create_user(&scope, &idp, &info, None)
            .await
            .unwrap();

        assert_eq!(resolved.user.id, local.id);
        assert!(!resolved.is_new);
        assert_eq!(resolved.first_contact, FirstContact::Yes);
    }

    #[tokio::test]
    async fn a_new_user_is_a_first_contact() {
        let scope = scope();
        let idp = provider(&scope, false);
        let created = create_test_user_with_realm(scope.realm());
        let mut users = MockUserRepository::new();
        users.expect_create_user().times(1).returning(move |_| {
            let created = created.clone();
            Box::pin(async move { Ok(created) })
        });
        let info = BrokeredUserInfo {
            subject: "42".to_string(),
            ..Default::default()
        };

        let resolved = broker(users, created_link())
            .find_or_create_user(&scope, &idp, &info, None)
            .await
            .unwrap();

        assert!(resolved.is_new);
        assert_eq!(resolved.first_contact, FirstContact::Yes);
    }

    #[tokio::test]
    async fn a_user_with_an_existing_link_is_a_returning_login() {
        let scope = scope();
        let idp = provider(&scope, false);
        let local = create_test_user_with_realm(scope.realm());
        let link = link_for(&local, &idp);
        let mut links = MockIdentityProviderLinkRepository::new();
        links
            .expect_get_by_provider_and_external_id()
            .returning(move |_, _| {
                let link = link.clone();
                Box::pin(async move { Ok(Some(link)) })
            });
        links.expect_create().never();
        let mut users = MockUserRepository::new();
        let found = local.clone();
        users.expect_get_by_id().returning(move |_| {
            let found = found.clone();
            Box::pin(async move { Ok(Unscoped::new(found)) })
        });
        let info = BrokeredUserInfo {
            subject: "42".to_string(),
            ..Default::default()
        };

        let resolved = broker(users, links)
            .find_or_create_user(&scope, &idp, &info, None)
            .await
            .unwrap();

        assert!(!resolved.is_new);
        assert_eq!(resolved.first_contact, FirstContact::No);
    }

    struct StubOAuth {
        jwks: serde_json::Value,
        userinfo: Option<BrokeredUserInfo>,
        userinfo_calls: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl OAuthClient for StubOAuth {
        async fn exchange_code(
            &self,
            _token_url: &str,
            _code: &str,
            _redirect_uri: &str,
            _client_id: &str,
            _client_secret: &str,
            _code_verifier: Option<&str>,
        ) -> Result<OAuthTokenResponse, CoreError> {
            Err(CoreError::InternalServerError)
        }

        async fn fetch_userinfo(
            &self,
            _userinfo_url: &str,
            _access_token: &str,
            _provider_id: Option<&str>,
            _email_verified_claim: Option<&str>,
        ) -> Result<BrokeredUserInfo, CoreError> {
            self.userinfo_calls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.userinfo
                .clone()
                .ok_or_else(|| CoreError::IdpUserInfoFailed("upstream request failed".to_string()))
        }

        async fn fetch_jwks(&self, _jwks_url: &str) -> Result<serde_json::Value, CoreError> {
            Ok(self.jwks.clone())
        }
    }

    const ISSUER: &str = "https://idp.example.com";
    const AUDIENCE: &str = "ferriskey-client";

    fn oauth_config() -> OAuthProviderConfig {
        OAuthProviderConfig::try_from(json!({
            "client_id": AUDIENCE,
            "client_secret": "s",
            "authorization_url": "https://idp.example.com/authorize",
            "token_url": "https://idp.example.com/token",
            "userinfo_url": "https://idp.example.com/userinfo",
            "jwks_url": "https://idp.example.com/jwks",
            "issuer": ISSUER,
            "scopes": ["openid"],
        }))
        .unwrap()
    }

    fn signed_token_and_jwks() -> (String, serde_json::Value) {
        use ferriskey_security::jwt::entities::JwtKeyPair;
        let (private_pem, public_pem) = JwtKeyPair::generate().unwrap();
        let pair =
            JwtKeyPair::from_pem(&private_pem, &public_pem, "", Uuid::nil(), Uuid::nil()).unwrap();
        let public = pair.to_jwk_key().unwrap();
        let jwks = json!({"keys": [{
            "kty": "RSA", "use": "sig", "kid": "k", "alg": "RS256",
            "n": public.n, "e": public.e,
        }]});
        let mut header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::RS256);
        header.kid = Some("k".to_string());
        let claims = json!({
            "sub": "42", "iss": ISSUER, "aud": AUDIENCE,
            "exp": (Utc::now() + chrono::Duration::minutes(5)).timestamp(),
            "iat": Utc::now().timestamp(),
            "email": "alice@example.com",
            "email_verified": true,
            "department": "from-token",
        });
        (
            jsonwebtoken::encode(&header, &claims, &pair.encoding_key).unwrap(),
            jwks,
        )
    }

    fn userinfo_with(sub: &str) -> BrokeredUserInfo {
        BrokeredUserInfo {
            subject: sub.to_string(),
            claims: claims(
                json!({"sub": sub, "groups": ["data-admins"], "department": "from-userinfo"}),
            ),
            ..Default::default()
        }
    }

    async fn extract(
        userinfo: Option<BrokeredUserInfo>,
        mappers_need_userinfo: bool,
    ) -> (ExtractedUserInfo, usize) {
        let (id_token, jwks) = signed_token_and_jwks();
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let broker = BrokerServiceImpl::new(
            Arc::new(MockRealmRepository::new()),
            Arc::new(MockIdentityProviderRepository::new()),
            Arc::new(NoBrokerSessions),
            Arc::new(MockIdentityProviderLinkRepository::new()),
            Arc::new(MockClientRepository::new()),
            Arc::new(MockRedirectUriRepository::new()),
            Arc::new(MockUserRepository::new()),
            Arc::new(MockAuthSessionRepository::new()),
            Arc::new(StubOAuth {
                jwks,
                userinfo,
                userinfo_calls: Arc::clone(&calls),
            }),
            Arc::new(MockLoginAdmissionPort::new()),
            Arc::new(MockSsoSessionPort::new()),
            Arc::new(MockIdentityProviderMapperRepository::new()),
            Arc::new(MockSecurityEventRepository::new()),
            FlowRecorder::disabled(),
        );
        let tokens = OAuthTokenResponse {
            access_token: "at".to_string(),
            token_type: "Bearer".to_string(),
            expires_in: None,
            refresh_token: None,
            id_token: Some(id_token),
            scope: None,
        };
        let extracted = broker
            .extract_user_info_for(&oauth_config(), &tokens, None, mappers_need_userinfo)
            .await
            .unwrap();
        (extracted, calls.load(std::sync::atomic::Ordering::SeqCst))
    }

    #[tokio::test]
    async fn mappers_present_fetch_userinfo_even_when_the_id_token_has_email_verified() {
        let (extracted, calls) = extract(Some(userinfo_with("42")), true).await;

        assert_eq!(calls, 1);
        assert!(!extracted.userinfo_incomplete);
        let read = |raw: &str| {
            extracted
                .info
                .claims
                .get(&raw.parse::<ClaimPath>().unwrap())
                .cloned()
        };
        assert_eq!(read("groups"), Some(json!(["data-admins"])));
        assert_eq!(read("department"), Some(json!("from-userinfo")));
    }

    #[tokio::test]
    async fn no_mappers_means_no_userinfo_call() {
        let (extracted, calls) = extract(Some(userinfo_with("42")), false).await;

        assert_eq!(calls, 0);
        assert!(!extracted.userinfo_incomplete);
    }

    #[test]
    fn userinfo_is_wanted_only_with_mappers_and_a_userinfo_url() {
        let with_url = oauth_config();
        let mut without_url = oauth_config();
        without_url.userinfo_url = None;
        let one = Ok(vec![admin_mapper(1, IdpMapperSyncMode::Force)]);

        assert!(mappers_need_userinfo(&one, &with_url));
        assert!(!mappers_need_userinfo(&one, &without_url));
        assert!(!mappers_need_userinfo(&Ok(Vec::new()), &with_url));
        assert!(!mappers_need_userinfo(
            &Err(CoreError::InternalServerError),
            &with_url
        ));
    }

    #[tokio::test]
    async fn a_failing_userinfo_keeps_the_login_but_flags_the_claims_incomplete() {
        let (failed, _) = extract(None, true).await;
        let (mismatch, _) = extract(Some(userinfo_with("43")), true).await;

        for extracted in [failed, mismatch] {
            assert!(extracted.userinfo_incomplete);
            assert_eq!(extracted.info.subject, "42");
        }
    }

    #[tokio::test]
    async fn incomplete_claims_skip_every_mapper_query_and_record_userinfo_failed() {
        let mut mappers = MockIdentityProviderMapperRepository::new();
        mappers.expect_list_owned().never();
        mappers.expect_apply_plan().never();
        let (events, captured) = recording_events(false);
        let claims = matching_claims();

        apply_identity_provider_mappers(
            &mappers,
            &events,
            run(&claims, FirstContact::No),
            Ok(vec![admin_mapper(1, IdpMapperSyncMode::Force)]),
            true,
        )
        .await;

        assert_eq!(
            event_types(&captured),
            vec![SecurityEventType::IdentityProviderMapperFailed]
        );
        let stored = captured.lock().unwrap();
        assert_eq!(
            stored[0].details.as_ref().unwrap()["reason"],
            "userinfo_failed"
        );
    }

    struct ClaimCapturingOAuth {
        jwks: serde_json::Value,
        userinfo_json: Option<serde_json::Value>,
        requested_claims: Arc<std::sync::Mutex<Vec<Option<String>>>>,
    }

    impl OAuthClient for ClaimCapturingOAuth {
        async fn exchange_code(
            &self,
            _token_url: &str,
            _code: &str,
            _redirect_uri: &str,
            _client_id: &str,
            _client_secret: &str,
            _code_verifier: Option<&str>,
        ) -> Result<OAuthTokenResponse, CoreError> {
            Err(CoreError::InternalServerError)
        }

        async fn fetch_userinfo(
            &self,
            _userinfo_url: &str,
            _access_token: &str,
            _provider_id: Option<&str>,
            email_verified_claim: Option<&str>,
        ) -> Result<BrokeredUserInfo, CoreError> {
            self.requested_claims
                .lock()
                .unwrap()
                .push(email_verified_claim.map(str::to_string));

            let Some(json) = &self.userinfo_json else {
                return Err(CoreError::IdpUserInfoFailed("missing userinfo".to_string()));
            };

            let claim_name = email_verified_claim
                .filter(|c| !c.is_empty())
                .unwrap_or("email_verified");

            let mut info = BrokeredUserInfo {
                subject: json["sub"].as_str().unwrap_or_default().to_string(),
                email: json["email"].as_str().map(str::to_string),
                email_verified: json
                    .get(claim_name)
                    .and_then(BrokeredUserInfo::email_verified_claim),
                ..Default::default()
            };
            if let serde_json::Value::Object(map) = json.clone() {
                info.claims = UpstreamClaims::new(map);
            }
            Ok(info)
        }

        async fn fetch_jwks(&self, _jwks_url: &str) -> Result<serde_json::Value, CoreError> {
            Ok(self.jwks.clone())
        }
    }

    fn signed_id_token_with_claims(extra: serde_json::Value) -> (String, serde_json::Value) {
        use ferriskey_security::jwt::entities::JwtKeyPair;

        let (private_pem, public_pem) = JwtKeyPair::generate().unwrap();
        let pair =
            JwtKeyPair::from_pem(&private_pem, &public_pem, "", Uuid::nil(), Uuid::nil()).unwrap();
        let public = pair.to_jwk_key().unwrap();
        let jwks = json!({"keys": [{
            "kty": "RSA", "use": "sig", "kid": "k", "alg": "RS256",
            "n": public.n, "e": public.e,
        }]});
        let mut header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::RS256);
        header.kid = Some("k".to_string());
        let mut body = json!({
            "sub": "42",
            "iss": ISSUER,
            "aud": AUDIENCE,
            "exp": (Utc::now() + chrono::Duration::minutes(5)).timestamp(),
            "iat": Utc::now().timestamp(),
        });
        if let (Some(target), Some(source)) = (body.as_object_mut(), extra.as_object()) {
            for (k, v) in source {
                target.insert(k.clone(), v.clone());
            }
        }
        (
            jsonwebtoken::encode(&header, &body, &pair.encoding_key).unwrap(),
            jwks,
        )
    }

    fn oauth_config_with_claim(
        email_verified_claim: Option<&str>,
        with_id_token_validation: bool,
    ) -> OAuthProviderConfig {
        let mut raw = json!({
            "client_id": AUDIENCE,
            "client_secret": "s",
            "authorization_url": "https://idp.example.com/authorize",
            "token_url": "https://idp.example.com/token",
            "userinfo_url": "https://idp.example.com/userinfo",
            "scopes": ["openid", "email"],
        });
        if with_id_token_validation {
            raw["jwks_url"] = json!("https://idp.example.com/jwks");
            raw["issuer"] = json!(ISSUER);
        }
        if let Some(claim) = email_verified_claim {
            raw["email_verified_claim"] = json!(claim);
        }
        OAuthProviderConfig::try_from(raw).unwrap()
    }

    async fn run_extract_and_link(
        config: &OAuthProviderConfig,
        id_token_claims: Option<serde_json::Value>,
        userinfo_json: Option<serde_json::Value>,
        trust_email: bool,
        local_email_verified: bool,
    ) -> (BrokeredUserInfo, bool, Vec<Option<String>>) {
        let (id_token, jwks) = match id_token_claims {
            Some(claims) => {
                let (token, jwks) = signed_id_token_with_claims(claims);
                (Some(token), jwks)
            }
            None => (None, json!({"keys": []})),
        };

        let scope = scope();
        let idp = provider(&scope, trust_email);
        let mut local = create_test_user_with_realm(scope.realm());
        local.email = Some("jane@example.com".to_string());
        local.email_verified = local_email_verified;
        let local_id = local.id;

        let created_user = create_test_user_with_realm(scope.realm());
        let mut users = MockUserRepository::new();
        let found = local.clone();
        users.expect_get_by_email().returning(move |_, _| {
            let found = found.clone();
            Box::pin(async move { Ok(Some(found)) })
        });
        users.expect_create_user().returning(move |_| {
            let created_user = created_user.clone();
            Box::pin(async move { Ok(created_user) })
        });

        let requested_claims = Arc::new(std::sync::Mutex::new(Vec::new()));
        let broker = BrokerServiceImpl::new(
            Arc::new(MockRealmRepository::new()),
            Arc::new(MockIdentityProviderRepository::new()),
            Arc::new(NoBrokerSessions),
            Arc::new(created_link()),
            Arc::new(MockClientRepository::new()),
            Arc::new(MockRedirectUriRepository::new()),
            Arc::new(users),
            Arc::new(MockAuthSessionRepository::new()),
            Arc::new(ClaimCapturingOAuth {
                jwks,
                userinfo_json,
                requested_claims: Arc::clone(&requested_claims),
            }),
            Arc::new(MockLoginAdmissionPort::new()),
            Arc::new(MockSsoSessionPort::new()),
            Arc::new(MockIdentityProviderMapperRepository::new()),
            Arc::new(MockSecurityEventRepository::new()),
            FlowRecorder::disabled(),
        );

        let tokens = OAuthTokenResponse {
            access_token: "at".to_string(),
            token_type: "Bearer".to_string(),
            expires_in: None,
            refresh_token: None,
            id_token,
            scope: None,
        };

        let info = broker
            .extract_user_info(config, &tokens, None)
            .await
            .unwrap();
        let resolved = broker
            .find_or_create_user(&scope, &idp, &info, Some("at"))
            .await
            .unwrap();
        let linked_silently = !resolved.is_new && resolved.user.id == local_id;
        let seen_claims = requested_claims.lock().unwrap().clone();
        (info, linked_silently, seen_claims)
    }

    #[tokio::test]
    async fn default_email_verified_claim_keeps_existing_linking_behavior() {
        let config = oauth_config_with_claim(None, true);

        let (verified, linked, userinfo_calls) = run_extract_and_link(
            &config,
            Some(json!({"email": "jane@example.com", "email_verified": true})),
            None,
            true,
            true,
        )
        .await;
        assert_eq!(verified.email_verified, Some(true));
        assert!(linked);
        assert!(userinfo_calls.is_empty());

        let (unconfigured_xms, linked, userinfo_calls) = run_extract_and_link(
            &config,
            Some(json!({"email": "jane@example.com", "xms_edov": true})),
            Some(json!({"sub": "42", "email": "jane@example.com", "xms_edov": true})),
            true,
            true,
        )
        .await;
        assert_eq!(unconfigured_xms.email_verified, None);
        assert!(!linked);
        assert_eq!(userinfo_calls, vec![Some("email_verified".to_string())]);
    }

    #[tokio::test]
    async fn custom_xms_edov_claim_in_id_token_links_silently_for_bool_and_string_true() {
        let config = oauth_config_with_claim(Some("xms_edov"), true);

        for value in [json!(true), json!("true"), json!(" TRUE ")] {
            let (info, linked, userinfo_calls) = run_extract_and_link(
                &config,
                Some(json!({"email": "jane@example.com", "xms_edov": value})),
                None,
                true,
                true,
            )
            .await;

            assert_eq!(info.email_verified, Some(true), "value={value}");
            assert!(linked, "value={value} must link silently");
            assert!(userinfo_calls.is_empty());
        }
    }

    #[tokio::test]
    async fn custom_xms_edov_claim_false_or_missing_in_id_token_does_not_link_silently() {
        let config = oauth_config_with_claim(Some("xms_edov"), true);

        // Explicitly false (even when standard email_verified is true)
        let (false_info, linked, userinfo_calls) = run_extract_and_link(
            &config,
            Some(json!({
                "email": "jane@example.com",
                "email_verified": true,
                "xms_edov": false
            })),
            Some(json!({"sub": "42", "email": "jane@example.com", "xms_edov": true})),
            true,
            true,
        )
        .await;
        assert_eq!(false_info.email_verified, Some(false));
        assert!(!linked);
        assert!(userinfo_calls.is_empty());

        // Missing from both ID token and userinfo (even when email_verified is true)
        let (missing_info, linked, userinfo_calls) = run_extract_and_link(
            &config,
            Some(json!({"email": "jane@example.com", "email_verified": true})),
            Some(json!({"sub": "42", "email": "jane@example.com", "email_verified": true})),
            true,
            true,
        )
        .await;
        assert_eq!(missing_info.email_verified, None);
        assert!(!linked);
        assert_eq!(userinfo_calls, vec![Some("xms_edov".to_string())]);
    }

    #[tokio::test]
    async fn custom_xms_edov_claim_still_requires_trust_email_and_verified_local_email() {
        let config = oauth_config_with_claim(Some("xms_edov"), true);

        let (info_untrusted, linked_untrusted, _) = run_extract_and_link(
            &config,
            Some(json!({"email": "jane@example.com", "xms_edov": true})),
            None,
            false,
            true,
        )
        .await;
        assert_eq!(info_untrusted.email_verified, Some(true));
        assert!(!linked_untrusted);

        let (info_local_unverified, linked_local_unverified, _) = run_extract_and_link(
            &config,
            Some(json!({"email": "jane@example.com", "xms_edov": true})),
            None,
            true,
            false,
        )
        .await;
        assert_eq!(info_local_unverified.email_verified, Some(true));
        assert!(!linked_local_unverified);
    }

    #[tokio::test]
    async fn custom_xms_edov_claim_works_via_userinfo_completion_after_id_token() {
        let config = oauth_config_with_claim(Some("xms_edov"), true);

        for value in [json!(true), json!("true")] {
            let (info, linked, userinfo_calls) = run_extract_and_link(
                &config,
                Some(json!({"email": "jane@example.com"})),
                Some(json!({"sub": "42", "email": "jane@example.com", "xms_edov": value})),
                true,
                true,
            )
            .await;

            assert_eq!(info.email_verified, Some(true), "value={value}");
            assert!(linked, "value={value} must link silently");
            assert_eq!(userinfo_calls, vec![Some("xms_edov".to_string())]);
        }

        let (false_info, linked, userinfo_calls) = run_extract_and_link(
            &config,
            Some(json!({"email": "jane@example.com"})),
            Some(json!({"sub": "42", "email": "jane@example.com", "xms_edov": false})),
            true,
            true,
        )
        .await;
        assert_eq!(false_info.email_verified, Some(false));
        assert!(!linked);
        assert_eq!(userinfo_calls, vec![Some("xms_edov".to_string())]);
    }

    #[tokio::test]
    async fn custom_xms_edov_claim_works_via_pure_userinfo_fallback_without_id_token() {
        let config = oauth_config_with_claim(Some("xms_edov"), false);

        for value in [json!(true), json!("true")] {
            let (info, linked, userinfo_calls) = run_extract_and_link(
                &config,
                None,
                Some(json!({"sub": "42", "email": "jane@example.com", "xms_edov": value})),
                true,
                true,
            )
            .await;

            assert_eq!(info.email_verified, Some(true), "value={value}");
            assert!(linked, "value={value} must link silently");
            assert_eq!(userinfo_calls, vec![Some("xms_edov".to_string())]);
        }

        for body in [
            json!({"sub": "42", "email": "jane@example.com", "xms_edov": false}),
            json!({"sub": "42", "email": "jane@example.com", "email_verified": true}),
        ] {
            let (_, linked, userinfo_calls) =
                run_extract_and_link(&config, None, Some(body.clone()), true, true).await;

            assert!(!linked, "body={body} must not link silently");
            assert_eq!(userinfo_calls, vec![Some("xms_edov".to_string())]);
        }
    }

    #[tokio::test]
    async fn blank_id_token_email_triggers_userinfo_and_never_creates_verified_empty_email() {
        let config = oauth_config_with_claim(Some("xms_edov"), true);
        let (id_token, jwks) = signed_id_token_with_claims(json!({
            "email": "   ",
            "xms_edov": true
        }));

        let scope = scope();
        let idp = provider(&scope, true);
        let created_requests = Arc::new(std::sync::Mutex::new(Vec::<CreateUserRequest>::new()));
        let captured = Arc::clone(&created_requests);
        let created_user = create_test_user_with_realm(scope.realm());
        let mut users = MockUserRepository::new();
        users.expect_create_user().returning(move |req| {
            captured.lock().unwrap().push(req);
            let created_user = created_user.clone();
            Box::pin(async move { Ok(created_user) })
        });

        let requested_claims = Arc::new(std::sync::Mutex::new(Vec::new()));
        let broker = BrokerServiceImpl::new(
            Arc::new(MockRealmRepository::new()),
            Arc::new(MockIdentityProviderRepository::new()),
            Arc::new(NoBrokerSessions),
            Arc::new(created_link()),
            Arc::new(MockClientRepository::new()),
            Arc::new(MockRedirectUriRepository::new()),
            Arc::new(users),
            Arc::new(MockAuthSessionRepository::new()),
            Arc::new(ClaimCapturingOAuth {
                jwks,
                userinfo_json: Some(json!({"sub": "42", "email": "", "xms_edov": true})),
                requested_claims: Arc::clone(&requested_claims),
            }),
            Arc::new(MockLoginAdmissionPort::new()),
            Arc::new(MockSsoSessionPort::new()),
            Arc::new(MockIdentityProviderMapperRepository::new()),
            Arc::new(MockSecurityEventRepository::new()),
            FlowRecorder::disabled(),
        );

        let tokens = OAuthTokenResponse {
            access_token: "at".to_string(),
            token_type: "Bearer".to_string(),
            expires_in: None,
            refresh_token: None,
            id_token: Some(id_token),
            scope: None,
        };

        let info = broker
            .extract_user_info(&config, &tokens, None)
            .await
            .unwrap();
        assert_eq!(info.email, None);
        assert_eq!(
            requested_claims.lock().unwrap().clone(),
            vec![Some("xms_edov".to_string())]
        );

        let resolved = broker
            .find_or_create_user(&scope, &idp, &info, Some("at"))
            .await
            .unwrap();
        assert!(resolved.is_new);
        let reqs = created_requests.lock().unwrap();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].email, None);
        assert!(!reqs[0].email_verified);
    }

    #[tokio::test]
    async fn creating_new_user_propagates_configured_email_verified_claim() {
        let config = oauth_config_with_claim(Some("xms_edov"), true);
        let (id_token, jwks) = signed_id_token_with_claims(json!({
            "email": "new@example.com",
            "xms_edov": true
        }));

        let scope = scope();
        let idp = provider(&scope, true);
        let created_requests = Arc::new(std::sync::Mutex::new(Vec::<CreateUserRequest>::new()));
        let captured = Arc::clone(&created_requests);
        let created_user = create_test_user_with_realm(scope.realm());
        let mut users = MockUserRepository::new();
        users
            .expect_get_by_email()
            .returning(|_, _| Box::pin(async { Ok(None) }));
        users.expect_create_user().returning(move |req| {
            captured.lock().unwrap().push(req);
            let created_user = created_user.clone();
            Box::pin(async move { Ok(created_user) })
        });

        let broker = BrokerServiceImpl::new(
            Arc::new(MockRealmRepository::new()),
            Arc::new(MockIdentityProviderRepository::new()),
            Arc::new(NoBrokerSessions),
            Arc::new(created_link()),
            Arc::new(MockClientRepository::new()),
            Arc::new(MockRedirectUriRepository::new()),
            Arc::new(users),
            Arc::new(MockAuthSessionRepository::new()),
            Arc::new(ClaimCapturingOAuth {
                jwks,
                userinfo_json: None,
                requested_claims: Arc::new(std::sync::Mutex::new(Vec::new())),
            }),
            Arc::new(MockLoginAdmissionPort::new()),
            Arc::new(MockSsoSessionPort::new()),
            Arc::new(MockIdentityProviderMapperRepository::new()),
            Arc::new(MockSecurityEventRepository::new()),
            FlowRecorder::disabled(),
        );

        let tokens = OAuthTokenResponse {
            access_token: "at".to_string(),
            token_type: "Bearer".to_string(),
            expires_in: None,
            refresh_token: None,
            id_token: Some(id_token),
            scope: None,
        };

        let info = broker
            .extract_user_info(&config, &tokens, None)
            .await
            .unwrap();
        let resolved = broker
            .find_or_create_user(&scope, &idp, &info, Some("at"))
            .await
            .unwrap();
        assert!(resolved.is_new);
        let reqs = created_requests.lock().unwrap();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].email.as_deref(), Some("new@example.com"));
        assert!(reqs[0].email_verified);
    }

    struct SingleBrokerSession {
        session: BrokerAuthSession,
    }

    impl BrokerAuthSessionRepository for SingleBrokerSession {
        async fn create(
            &self,
            _request: CreateBrokerAuthSessionRequest,
        ) -> Result<BrokerAuthSession, CoreError> {
            Err(CoreError::InternalServerError)
        }

        async fn get_by_broker_state(
            &self,
            broker_state: &str,
        ) -> Result<Option<Unscoped<BrokerAuthSession>>, CoreError> {
            if self.session.broker_state == broker_state {
                Ok(Some(Unscoped::new(self.session.clone())))
            } else {
                Ok(None)
            }
        }

        async fn get_by_id(
            &self,
            id: Uuid,
        ) -> Result<Option<Unscoped<BrokerAuthSession>>, CoreError> {
            if self.session.id == id {
                Ok(Some(Unscoped::new(self.session.clone())))
            } else {
                Ok(None)
            }
        }

        async fn delete(&self, _session: &Scoped<BrokerAuthSession>) -> Result<(), CoreError> {
            Ok(())
        }

        async fn delete_expired(
            &self,
            _before: chrono::DateTime<chrono::Utc>,
            _limit: u64,
        ) -> Result<u64, CoreError> {
            Ok(0)
        }
    }

    struct CallbackOAuth {
        exchange: Result<OAuthTokenResponse, CoreError>,
        jwks: serde_json::Value,
    }

    impl OAuthClient for CallbackOAuth {
        async fn exchange_code(
            &self,
            _token_url: &str,
            _code: &str,
            _redirect_uri: &str,
            _client_id: &str,
            _client_secret: &str,
            _code_verifier: Option<&str>,
        ) -> Result<OAuthTokenResponse, CoreError> {
            self.exchange.clone()
        }

        async fn fetch_userinfo(
            &self,
            _userinfo_url: &str,
            _access_token: &str,
            _provider_id: Option<&str>,
            _email_verified_claim: Option<&str>,
        ) -> Result<BrokeredUserInfo, CoreError> {
            Err(CoreError::IdpUserInfoFailed("unused".to_string()))
        }

        async fn fetch_jwks(&self, _jwks_url: &str) -> Result<serde_json::Value, CoreError> {
            Ok(self.jwks.clone())
        }
    }

    type FailureTestBrokerService = BrokerServiceImpl<
        MockRealmRepository,
        MockIdentityProviderRepository,
        SingleBrokerSession,
        MockIdentityProviderLinkRepository,
        MockClientRepository,
        MockRedirectUriRepository,
        MockUserRepository,
        MockAuthSessionRepository,
        CallbackOAuth,
        MockLoginAdmissionPort,
        MockSsoSessionPort,
        MockIdentityProviderMapperRepository,
        MockSecurityEventRepository,
    >;

    fn broker_failure_fixture(
        link_only: bool,
        exchange: Result<OAuthTokenResponse, CoreError>,
        jwks: serde_json::Value,
    ) -> (FailureTestBrokerService, Captured, BrokerAuthSession) {
        let realm = crate::domain::realm::entities::Realm::new("broker-fail".to_string());
        let realm_id = realm.id;
        let client_uuid = Uuid::new_v4();
        let idp_id = IdentityProviderId::new(Uuid::new_v4());

        let mut realms = MockRealmRepository::new();
        let realm_clone = realm.clone();
        realms
            .expect_get_by_name()
            .returning(move |_| Box::pin(std::future::ready(Ok(Some(realm_clone.clone())))));

        let idp = IdentityProvider {
            id: idp_id,
            realm_id,
            alias: "corp-oidc".to_string(),
            provider_id: "oidc".to_string(),
            enabled: true,
            display_name: None,
            first_broker_login_flow_alias: None,
            post_broker_login_flow_alias: None,
            store_token: false,
            add_read_token_role_on_create: false,
            trust_email: false,
            link_only,
            config: serde_json::from_value(json!({
                "client_id": AUDIENCE,
                "client_secret": "s",
                "authorization_url": "https://idp.example.com/authorize",
                "token_url": "https://idp.example.com/token",
                "jwks_url": "https://idp.example.com/jwks",
                "issuer": ISSUER,
                "scopes": ["openid"],
            }))
            .expect("valid idp config"),
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };
        let mut idps = MockIdentityProviderRepository::new();
        idps.expect_get_identity_provider_by_id()
            .returning(move |_| {
                let idp = idp.clone();
                Box::pin(async move { Ok(Some(Unscoped::new(idp))) })
            });

        let mut client = crate::domain::client::entities::Client::new(
            crate::domain::client::entities::ClientConfig {
                realm_id,
                name: "app".to_string(),
                client_id: "app".to_string(),
                secret: None,
                enabled: true,
                protocol: AuthProtocol::OpenIdConnect,
                public_client: true,
                service_account_enabled: false,
                direct_access_grants_enabled: Some(false),
                oauth_device_code_grant_enabled: Some(false),
                token_exchange_enabled: Some(false),
                client_type: crate::domain::client::entities::ClientType::Public,
                access_token_lifetime: None,
                refresh_token_lifetime: None,
                id_token_lifetime: None,
                temporary_token_lifetime: None,
            },
        );
        client.id = client_uuid;

        let mut clients = MockClientRepository::new();
        clients.expect_get_by_id().returning(move |_, _| {
            let client = client.clone();
            Box::pin(async move { Ok(Unscoped::new(client)) })
        });

        let mut links = MockIdentityProviderLinkRepository::new();
        links
            .expect_get_by_provider_and_external_id()
            .returning(|_, _| Box::pin(async { Ok(None) }));

        let mut users = MockUserRepository::new();
        users
            .expect_get_by_email()
            .returning(|_, _| Box::pin(async { Ok(None) }));

        let mut mappers = MockIdentityProviderMapperRepository::new();
        mappers
            .expect_list_by_provider()
            .returning(|_| Box::pin(async { Ok(Vec::new()) }));

        let session = BrokerAuthSession::new(
            crate::domain::abyss::identity_provider::broker::entities::BrokerAuthSessionParams {
                realm_id,
                identity_provider_id: idp_id,
                client_id: client_uuid,
                redirect_uri: "https://app.example.test/cb".to_string(),
                response_type: "code".to_string(),
                scope: "openid".to_string(),
                state: Some("client-state".to_string()),
                nonce: None,
                broker_state: "broker-state-123".to_string(),
                code_verifier: None,
                code_challenge: None,
                code_challenge_method: None,
                auth_session_id: None,
            },
        );

        let (events, captured) = recording_events(false);
        let broker = BrokerServiceImpl::new(
            Arc::new(realms),
            Arc::new(idps),
            Arc::new(SingleBrokerSession {
                session: session.clone(),
            }),
            Arc::new(links),
            Arc::new(clients),
            Arc::new(MockRedirectUriRepository::new()),
            Arc::new(users),
            Arc::new(MockAuthSessionRepository::new()),
            Arc::new(CallbackOAuth { exchange, jwks }),
            Arc::new(MockLoginAdmissionPort::new()),
            Arc::new(MockSsoSessionPort::new()),
            Arc::new(mappers),
            Arc::new(events),
            FlowRecorder::disabled(),
        );

        (broker, captured, session)
    }

    #[tokio::test]
    async fn broker_callback_records_login_failure_on_idp_refusal_exchange_failure_and_link_only() {
        // 1. IdP refusal
        {
            let (broker, captured, session) = broker_failure_fixture(
                false,
                Err(CoreError::InternalServerError),
                json!({"keys": []}),
            );
            let err = broker
                .handle_callback(BrokerCallbackInput {
                    realm_name: "broker-fail".to_string(),
                    alias: "corp-oidc".to_string(),
                    code: None,
                    state: session.broker_state.clone(),
                    error: Some("access_denied".to_string()),
                    error_description: Some("User cancelled".to_string()),
                    base_url: "https://auth.example.test".to_string(),
                    webapp_base_url: "https://app.example.test".to_string(),
                    ip_address: Some("198.51.100.31".to_string()),
                    user_agent: Some("BrokerBrowser/1.0".to_string()),
                    trace_id: Some("trace-idp-refusal".to_string()),
                    initiated_session_id: Some(session.id),
                })
                .await;
            assert!(matches!(err, Err(CoreError::IdpAuthenticationFailed(_))));
            let events = captured.lock().unwrap();
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].event_type, SecurityEventType::LoginFailure);
            assert_eq!(events[0].client_id, Some(session.client_id));
            assert_eq!(events[0].ip_address.as_deref(), Some("198.51.100.31"));
            assert_eq!(events[0].user_agent.as_deref(), Some("BrokerBrowser/1.0"));
            assert_eq!(events[0].trace_id.as_deref(), Some("trace-idp-refusal"));
            assert_eq!(
                events[0].details.as_ref().unwrap()["reason"],
                json!("idp_error")
            );
        }

        // 2. Token exchange failure
        {
            let (broker, captured, session) = broker_failure_fixture(
                false,
                Err(CoreError::IdpTokenExchangeFailed("bad_code".to_string())),
                json!({"keys": []}),
            );
            let err = broker
                .handle_callback(BrokerCallbackInput {
                    realm_name: "broker-fail".to_string(),
                    alias: "corp-oidc".to_string(),
                    code: Some("bad-code".to_string()),
                    state: session.broker_state.clone(),
                    error: None,
                    error_description: None,
                    base_url: "https://auth.example.test".to_string(),
                    webapp_base_url: "https://app.example.test".to_string(),
                    ip_address: Some("198.51.100.32".to_string()),
                    user_agent: Some("BrokerBrowser/2.0".to_string()),
                    trace_id: Some("trace-idp-exchange".to_string()),
                    initiated_session_id: Some(session.id),
                })
                .await;
            assert!(matches!(err, Err(CoreError::IdpTokenExchangeFailed(_))));
            let events = captured.lock().unwrap();
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].event_type, SecurityEventType::LoginFailure);
            assert_eq!(events[0].client_id, Some(session.client_id));
            assert_eq!(events[0].ip_address.as_deref(), Some("198.51.100.32"));
            assert_eq!(events[0].user_agent.as_deref(), Some("BrokerBrowser/2.0"));
            assert_eq!(events[0].trace_id.as_deref(), Some("trace-idp-exchange"));
            assert_eq!(
                events[0].details.as_ref().unwrap()["reason"],
                json!("idp_token_exchange_failed")
            );
        }

        // 3. Link-only missing local account
        {
            let (id_token, jwks) = signed_token_and_jwks();
            let (broker, captured, session) = broker_failure_fixture(
                true,
                Ok(OAuthTokenResponse {
                    access_token: "at".to_string(),
                    token_type: "Bearer".to_string(),
                    expires_in: None,
                    refresh_token: None,
                    id_token: Some(id_token),
                    scope: None,
                }),
                jwks,
            );
            let err = broker
                .handle_callback(BrokerCallbackInput {
                    realm_name: "broker-fail".to_string(),
                    alias: "corp-oidc".to_string(),
                    code: Some("valid-code".to_string()),
                    state: session.broker_state.clone(),
                    error: None,
                    error_description: None,
                    base_url: "https://auth.example.test".to_string(),
                    webapp_base_url: "https://app.example.test".to_string(),
                    ip_address: Some("198.51.100.33".to_string()),
                    user_agent: Some("BrokerBrowser/3.0".to_string()),
                    trace_id: Some("trace-link-only".to_string()),
                    initiated_session_id: Some(session.id),
                })
                .await;
            assert!(matches!(err, Err(CoreError::LinkOnlyUserNotFound)));
            let events = captured.lock().unwrap();
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].event_type, SecurityEventType::LoginFailure);
            assert_eq!(events[0].client_id, Some(session.client_id));
            assert_eq!(events[0].ip_address.as_deref(), Some("198.51.100.33"));
            assert_eq!(events[0].user_agent.as_deref(), Some("BrokerBrowser/3.0"));
            assert_eq!(events[0].trace_id.as_deref(), Some("trace-link-only"));
            assert_eq!(
                events[0].details.as_ref().unwrap()["reason"],
                json!("link_only_user_not_found")
            );
        }
    }
}
