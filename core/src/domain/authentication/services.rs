use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::sync::{Arc, LazyLock};
use std::thread;

use base64::prelude::{BASE64_URL_SAFE_NO_PAD, Engine as _};
use chrono::{DateTime, Duration, TimeZone, Utc};
use ferriskey_domain::client::certificate_rules::{CertificateRules, CertificateUse};
use ferriskey_domain::device_session::entities::SelectedAccount;
use ferriskey_domain::generate_uuid_v7;
use ferriskey_security::crypto::password_check::verify_password_credential;
use ferriskey_security::jwt::ports::KeyStoreRepository;
use jsonwebtoken::{Header, Validation};
use serde::Serialize;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::sync::Semaphore;
use tracing::{Instrument, error, info, info_span, instrument, warn};
use uuid::Uuid;

use ferriskey_aegis::entities::{ClientScope, ClientScopeSet, ProtocolMapper};
use ferriskey_aegis::ports::{ClientScopeMappingRepository, ProtocolMapperRepository};
use ferriskey_compass::entities::{FlowId, FlowStatus, FlowStepName};
use ferriskey_compass::recorder::FlowRecorder;
use ferriskey_compass::value_objects::StepOutcome;
use ferriskey_consent::{
    ConsentDecisionOutcome, ConsentEvaluation, ConsentRequestView, ConsentService,
    ConsentServiceImpl, DecideConsentInput, EvaluateConsentInput, ScopeDescriptor,
    ports::ConsentDecisionRepository,
};
use ferriskey_organization::ports::TokenGroupMembership;
use ferriskey_organization::{
    Group, GroupId, GroupTokenRepository, OrganizationAttributeRepository, OrganizationId,
    OrganizationMemberRepository, OrganizationRepository,
};

use crate::domain::authentication::assurance::{
    AcrLoaMap, AcrRequest, AuthenticationContext, AuthenticationFactor, FactorUse,
    LevelOfAssurance, VerifiedFactor,
};
use crate::domain::authentication::client_assertion::ports::{
    ClientAssertionVerifier, ClientCertificateVerifier,
};
use crate::domain::authentication::client_authentication::{
    ClientGrant, ClientPresentation, ClientProof, authenticate_client, authorize_client,
    bound_thumbprint, ensure_refresh_binding, ensure_refresh_token_bound, refresh_binding,
    token_binding,
};
use crate::domain::authentication::login_context::{LoginContext, VerifiedLogin};
use crate::domain::authentication::mapper_engine::{
    ClaimSources, ContextGroup, ContextOrganization,
};
use crate::domain::authentication::scope::resolve_requested_scope;
use crate::domain::authentication::service_account_cache::{ServiceAccount, ServiceAccountCache};
use crate::domain::authentication::token_exchange::services::resolve_scope as resolve_exchanged_scope;
use crate::domain::certificate::Confirmation;
use crate::domain::maintenance::ports::{
    MaintenanceWhitelistRepository, RealmMaintenanceWhitelistRepository,
};
use crate::domain::trident::mfa_policy::{self, PendingAuthStep};
use crate::domain::{
    abyss::federation::ports::FederationRepository,
    authentication::{
        OidcScope,
        entities::{
            AuthCompletion, AuthInput, AuthOutput, AuthProtocol, AuthSession, AuthSessionParams,
            AuthenticateOutput, AuthenticationMethod, AuthenticationStepStatus,
            AuthorizeRequestInput, AuthorizeRequestOutput, CredentialsAuthParams,
            ExchangeTokenInput, GrantType, IntrospectionAudience, JwtToken, SsoSessionBinding,
            TokenIntrospectionResponse, TokenUsage,
        },
        mapper_engine::{MapperContext, MapperEngine, TokenType, filter_claims_for_introspection},
        ports::{
            AdmitLoginInput, AuthService, AuthSessionRepository, ConsentRedirect, LoginActionGrant,
            LoginActionToken, LoginActionTokenRepository, LoginAdmission, LoginAdmissionPort,
            OwedLoginStep, SessionOrigin,
        },
        value_objects::{
            AuthenticationResult, CodeChallengeMethod, EndSessionInput, EndSessionOutput,
            EvaluateClientScopesInput, EvaluateClientScopesResult, EvaluatedMapper, EvaluatedRoles,
            EvaluatedScope, GenerateTokenInput, GenerateTokensForUserInput, GetUserInfoInput,
            GrantTypeParams, Identity, IntrospectTokenInput, RegisterUserInput, RegisterUserOutput,
            RegisterUserUrlContext, RegistrationSsoCookie, RevokeTokenInput, UserInfoResponse,
        },
    },
    client::{
        entities::{Client, ClientRegistrationSource, token_exchange_policy::TokenExchangePolicy},
        ports::{
            ClientRepository, PostLogoutRedirectUriRepository, RedirectUriRepository,
            TokenExchangePolicyRepository,
        },
        redirect_uri_matching::redirect_uri_matches_any,
    },
    client_metadata::{ports::ClientMetadataResolver, validation::client_uri_host},
    common::{
        RefreshTokenFormat, entities::app_errors::CoreError, generate_random_string,
        generate_random_token,
    },
    credential::{entities::CredentialType, ports::CredentialRepository},
    crypto::HasherRepository,
    email_verification::ports::EmailVerificationService,
    jwt::{
        JwtError, OpaqueRefreshToken, PresentedRefreshToken, RefreshTokenHash,
        entities::{
            ClaimsTyp, IdTokenClaims, JwkKey, Jwt, JwtClaim, JwtKeyPair,
            RefreshTokenExchangeContext, TokenExchangeMode,
        },
        ports::{
            AccessTokenRepository, ConsumeOutcome, NewExchangedRefreshToken, RefreshBinding,
            RefreshTokenRepository, RefreshTokenSuccessor, RotateOutcome,
        },
    },
    realm::{
        entities::{RealmId, RealmScope, RealmSetting, Scoped, Unscoped, UnscopedOption},
        ports::RealmRepository,
    },
    role::entities::Role,
    seawatch::{ActorType, EventStatus, SecurityEvent, SecurityEventRepository, SecurityEventType},
    session::{
        entities::{SessionError, UserSession},
        ports::UserSessionRepository,
    },
    user::{
        entities::{RequiredAction, User, UserAttribute},
        ports::{
            UserAttributeRepository, UserRepository, UserRequiredActionRepository,
            UserRoleRepository,
        },
        value_objects::CreateUserRequest,
    },
    webhook::{
        entities::{webhook_payload::WebhookPayload, webhook_trigger::WebhookTrigger},
        ports::WebhookRepository,
    },
};
use crate::infrastructure::common::Retention;
use ferriskey_domain::token_lifetime::TokenLifetimes;
use ferriskey_security::jwt::entities::DEFAULT_TEMPORARY_TOKEN_LIFETIME;

use crate::infrastructure::abyss::federation::ldap::LdapClientImpl;

/// Per-organization role buckets: `org_id -> (realm role names, client roles keyed by client_id)`.
/// Feeds the org-scoped role claim in token assembly.
type OrgScopedRoles = HashMap<Uuid, (Vec<String>, HashMap<String, Vec<String>>)>;

pub(crate) fn sso_token_hash(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

fn with_issuer(mut url: String, issuer: Option<&str>) -> String {
    if let Some(issuer) = issuer.filter(|issuer| !issuer.is_empty()) {
        url.push_str(&format!("&iss={}", urlencoding::encode(issuer)));
    }

    url
}

pub(crate) fn consent_error_redirect(
    redirect_uri: &str,
    error: &str,
    state: Option<&str>,
    issuer: Option<&str>,
) -> String {
    let separator = if redirect_uri.contains('?') { '&' } else { '?' };
    let mut location = format!("{redirect_uri}{separator}error={error}");

    if let Some(state) = state {
        location.push_str(&format!("&state={}", urlencoding::encode(state)));
    }

    with_issuer(location, issuer)
}

fn max_age_exceeded(
    authenticated_at: DateTime<Utc>,
    now: DateTime<Utc>,
    max_age: Option<i64>,
) -> bool {
    match max_age {
        None => false,
        Some(0) => true,
        Some(max_age) => (now - authenticated_at).num_seconds() > max_age,
    }
}

fn resource_is_allowed(allowed_resources: &[String], resource: &str) -> bool {
    allowed_resources.iter().any(|allowed| allowed == resource)
}

fn effective_code_resource(
    session_resource: Option<&str>,
    requested: Option<&str>,
    allowed_resources: &[String],
) -> Result<Option<String>, CoreError> {
    match (session_resource, requested) {
        (Some(bound), Some(requested)) if bound != requested => Err(CoreError::InvalidTarget),
        (Some(bound), _) => Ok(Some(bound.to_string())),
        (None, Some(requested)) if resource_is_allowed(allowed_resources, requested) => {
            Ok(Some(requested.to_string()))
        }
        (None, Some(_)) => Err(CoreError::InvalidTarget),
        (None, None) => Ok(None),
    }
}

fn effective_refresh_resource(
    stored: Option<&str>,
    requested: Option<&str>,
    allowed_resources: &[String],
) -> Result<Option<String>, CoreError> {
    let resource = match (stored, requested) {
        (_, None) => stored,
        (Some(stored), Some(requested)) if stored == requested => Some(stored),
        _ => return Err(CoreError::InvalidTarget),
    };

    match resource {
        Some(resource) if !resource_is_allowed(allowed_resources, resource) => {
            Err(CoreError::InvalidTarget)
        }
        other => Ok(other.map(str::to_string)),
    }
}

fn effective_direct_grant_resource(
    requested: Option<&str>,
    allowed_resources: &[String],
) -> Result<Option<String>, CoreError> {
    match requested {
        None => Ok(None),
        Some(resource) if resource_is_allowed(allowed_resources, resource) => {
            Ok(Some(resource.to_string()))
        }
        Some(_) => Err(CoreError::InvalidTarget),
    }
}

fn narrow_scope_to_consented(
    scope: &str,
    optional_names: &HashSet<&str>,
    live_granted: &HashSet<&str>,
) -> String {
    scope
        .split_whitespace()
        .filter(|name| !optional_names.contains(name) || live_granted.contains(name))
        .collect::<Vec<&str>>()
        .join(" ")
}

/// Build the OAuth2 authorization-code redirect URL sent back to the client
/// once authentication (login *or* registration) completes.
///
/// `state` is OPTIONAL per RFC 6749 §4.1.2 and OpenID Connect Core: when the
/// originating authorization request omitted it we must neither invent one nor
/// fail the flow with a 500. We only append `&state=` when the session carries
/// a non-empty value, echoing it back verbatim as required when present.
fn format_authorization_redirect_url(
    auth_session: &AuthSession,
    authorization_code: &str,
) -> String {
    // A registered redirect URI may already carry a query string
    // (`https://app.example/cb?tenant=acme`), so the separator has to be chosen
    // rather than assumed, and `state` echoed back percent-encoded.
    let separator = if auth_session.redirect_uri.contains('?') {
        '&'
    } else {
        '?'
    };

    let url = format!(
        "{}{separator}code={}",
        auth_session.redirect_uri,
        urlencoding::encode(authorization_code)
    );

    let url = match auth_session.state.as_deref() {
        Some(state) if !state.is_empty() => {
            format!("{url}&state={}", urlencoding::encode(state))
        }
        _ => url,
    };

    with_issuer(url, auth_session.issuer.as_deref())
}

pub(crate) fn format_auth_completion(
    auth_session: &AuthSession,
    authorization_code: &str,
) -> Result<AuthCompletion, CoreError> {
    match auth_session.protocol {
        AuthProtocol::OpenIdConnect | AuthProtocol::Saml => Ok(AuthCompletion::Redirect {
            url: format_authorization_redirect_url(auth_session, authorization_code),
        }),
    }
}

fn ensure_issued_for_management(
    claims: &JwtClaim,
    realm_name: &str,
    authorized_party: Option<&Client>,
) -> Result<(), CoreError> {
    let audience = format!("{realm_name}-realm");
    if !claims.aud.contains(&audience) {
        return Err(CoreError::InvalidToken);
    }

    if claims.azp.is_empty() {
        return Ok(());
    }

    match authorized_party {
        Some(client)
            if client.enabled && client.registration_source == ClientRegistrationSource::Admin =>
        {
            Ok(())
        }
        _ => Err(CoreError::InvalidToken),
    }
}

const INTROSPECTION_RESERVED_CLAIMS: &[&str] = &[
    "active",
    "scope",
    "client_id",
    "azp",
    "username",
    "preferred_username",
    "email",
    "sub",
    "sid",
    "token_type",
    "cnf",
    "exp",
    "iat",
    "nbf",
    "aud",
    "iss",
    "jti",
    "realm",
];

enum IntrospectionMapperClients {
    Resolved(Vec<(Uuid, bool)>),
    /// Token was issued without an associated client (e.g. registration or
    /// password reset where `azp` is empty); no client protocol mappers apply.
    Clientless,
    /// Issuing or target client could not be resolved within the current
    /// realm (deleted or cross-realm). Callers must fail closed on mapped claims.
    Unavailable,
}

fn clear_unverified_introspection_claims(claims: &mut JwtClaim) {
    claims.additional_claims.clear();
    claims.preferred_username = None;
    claims.email = None;
}

/// Resolve the client(s) whose protocol mappers shaped `claims`, along with
/// whether only scopes named in `claims.scope` ran at issuance.
///
/// - Normal grants carry `[<realm>-realm, "account", ...]` in `aud` (len >= 2)
///   or an RFC 8707 `allowed_resources` URI (len == 1), and use `azp`'s mappers.
/// - RFC 8693 token exchange with an `audience` (delegation with `act` or
///   impersonation without `act`) runs the target client's mappers with
///   `only_token_scopes = true` while keeping the requester in `azp` and
///   setting `aud = [target.client_id]`.
/// - When `!has_act` and `aud` matches both `allowed_resources` and an existing
///   client in the realm, both the target client and `azp` are returned so
///   neither standard RFC 8707 exclusions nor impersonation exclusions can leak.
///
/// Repository/DB errors are propagated (`Err`). A missing (`NotFound`) or
/// cross-realm client returns `Unavailable` so introspection fails closed.
async fn resolve_introspection_mapper_clients<C: ClientRepository>(
    client_repository: &C,
    scope: &RealmScope,
    caller: &Client,
    claims: &JwtClaim,
) -> Result<IntrospectionMapperClients, CoreError> {
    let has_act = claims.additional_claims.contains_key("act");
    let mut resolved: Vec<(Uuid, bool)> = Vec::new();

    if claims.aud.len() == 1 {
        let aud = claims.aud[0].as_str();
        let is_allowed_resource = scope
            .realm()
            .settings
            .as_ref()
            .is_some_and(|settings| settings.allowed_resources.iter().any(|r| r == aud));

        if !aud.is_empty() && aud != claims.azp {
            if aud == caller.client_id {
                resolved.push((caller.id, true));
                if !(!has_act && is_allowed_resource) {
                    return Ok(IntrospectionMapperClients::Resolved(resolved));
                }
            } else {
                match client_repository
                    .get_by_client_id(aud.to_string(), scope.id())
                    .await
                {
                    Ok(target) => match target.in_realm(scope) {
                        Ok(target) => {
                            resolved.push((target.into_inner().id, true));
                            if !(!has_act && is_allowed_resource) {
                                return Ok(IntrospectionMapperClients::Resolved(resolved));
                            }
                        }
                        Err(_) => return Ok(IntrospectionMapperClients::Unavailable),
                    },
                    Err(CoreError::NotFound) if !has_act && is_allowed_resource => {}
                    Err(CoreError::NotFound) => {
                        return Ok(IntrospectionMapperClients::Unavailable);
                    }
                    Err(err) => return Err(err),
                }
            }
        }
    }

    if claims.azp.is_empty() {
        return Ok(if resolved.is_empty() {
            IntrospectionMapperClients::Clientless
        } else {
            IntrospectionMapperClients::Resolved(resolved)
        });
    }

    if claims.azp == caller.client_id {
        if !resolved.iter().any(|(id, _)| *id == caller.id) {
            resolved.push((caller.id, has_act));
        }
        return Ok(IntrospectionMapperClients::Resolved(resolved));
    }

    match client_repository
        .get_by_client_id(claims.azp.clone(), scope.id())
        .await
    {
        Ok(issuing_client) => match issuing_client.in_realm(scope) {
            Ok(issuing_client) => {
                let id = issuing_client.into_inner().id;
                if !resolved.iter().any(|(existing, _)| *existing == id) {
                    resolved.push((id, has_act));
                }
                Ok(IntrospectionMapperClients::Resolved(resolved))
            }
            Err(_) => Ok(IntrospectionMapperClients::Unavailable),
        },
        Err(CoreError::NotFound) => Ok(IntrospectionMapperClients::Unavailable),
        Err(err) => Err(err),
    }
}

async fn filter_introspection_claims_with<C, CSM, PM>(
    client_repository: &C,
    scope_mapping_repository: &CSM,
    protocol_mapper_repository: &PM,
    scope: &RealmScope,
    caller: &Client,
    claims: &mut JwtClaim,
) -> Result<(), CoreError>
where
    C: ClientRepository,
    CSM: ClientScopeMappingRepository,
    PM: ProtocolMapperRepository,
{
    if claims.typ != ClaimsTyp::Bearer {
        return Ok(());
    }

    let mapper_clients =
        match resolve_introspection_mapper_clients(client_repository, scope, caller, claims).await?
        {
            IntrospectionMapperClients::Resolved(clients) => clients,
            IntrospectionMapperClients::Clientless => {
                return Ok(());
            }
            IntrospectionMapperClients::Unavailable => {
                clear_unverified_introspection_claims(claims);
                return Ok(());
            }
        };

    for (mapper_client_id, only_token_scopes) in mapper_clients {
        let client_scopes = scope_mapping_repository
            .get_scope_set(mapper_client_id)
            .await?;
        let applicable_scopes =
            client_scopes.applicable(claims.scope.as_deref(), only_token_scopes);
        let scope_ids: Vec<Uuid> = applicable_scopes.iter().map(|s| s.id).collect();
        if scope_ids.is_empty() {
            continue;
        }

        let mut mappers_by_scope = protocol_mapper_repository
            .get_by_scope_ids(&scope_ids)
            .await?;
        let all_mappers: Vec<ProtocolMapper> = applicable_scopes
            .iter()
            .flat_map(|s| mappers_by_scope.remove(&s.id).unwrap_or_default())
            .collect();

        filter_claims_for_introspection(&all_mappers, claims);
    }
    Ok(())
}

fn claims_to_introspection_response(
    mut claims: JwtClaim,
    realm_name: String,
) -> TokenIntrospectionResponse {
    let preferred_username = claims.preferred_username.or_else(|| {
        claims
            .additional_claims
            .remove("preferred_username")
            .and_then(|v| v.as_str().map(str::to_string))
    });
    let email = claims.email.or_else(|| {
        claims
            .additional_claims
            .remove("email")
            .and_then(|v| v.as_str().map(str::to_string))
    });

    for reserved in INTROSPECTION_RESERVED_CLAIMS {
        claims.additional_claims.remove(*reserved);
    }

    let azp = (!claims.azp.is_empty()).then(|| claims.azp.clone());
    let client_id = claims.client_id.or_else(|| azp.clone());

    TokenIntrospectionResponse {
        active: true,
        scope: claims.scope,
        client_id,
        azp,
        username: preferred_username.clone(),
        preferred_username,
        email,
        sub: Some(claims.sub.to_string()),
        sid: claims.sid.map(|sid| sid.to_string()),
        cnf: claims.cnf,
        token_type: Some(match claims.typ {
            ClaimsTyp::Bearer => "Bearer".to_string(),
            ClaimsTyp::Refresh | ClaimsTyp::ExchangedRefresh => "Refresh".to_string(),
            ClaimsTyp::Temporary => "Temporary".to_string(),
            ClaimsTyp::Id => "ID".to_string(),
        }),
        exp: claims.exp,
        iat: Some(claims.iat),
        nbf: Some(claims.iat),
        aud: IntrospectionAudience::from_audiences(claims.aud),
        iss: Some(claims.iss),
        jti: Some(claims.jti.to_string()),
        realm: Some(realm_name),
        additional_claims: claims.additional_claims,
    }
}

/// Decide whether a registration that carried a `FERRISKEY_SESSION` cookie
/// should resume the originating OIDC authorization flow (issue an
/// authorization code and redirect back to the client) instead of falling back
/// to standalone self-service sign-up.
///
/// We only resume a session that is still live (`expires_at` in the future) and
/// has not already been consumed by a prior authentication — a session that
/// already has a `user_id` *and* is flagged `authenticated` is spent, and
/// replaying it would mint a second authorization code for a stale request.
fn auth_session_can_resume(
    auth_session: &AuthSession,
    realm_id: RealmId,
    now: DateTime<Utc>,
) -> bool {
    auth_session.realm_id == realm_id
        && auth_session.expires_at >= now
        && !(auth_session.user_id.is_some() && auth_session.authenticated)
}

fn validate_session_binding(
    claimed_sid: Option<Uuid>,
    session: Option<&UserSession>,
    realm_id: RealmId,
    now: DateTime<Utc>,
) -> Result<(), CoreError> {
    let Some(sid) = claimed_sid else {
        return Ok(());
    };

    let Some(session) = session else {
        warn!(session_id = %sid, "Rejecting token: the session it names no longer exists");
        return Err(CoreError::SessionRevoked);
    };

    if session.realm_id != Uuid::from(realm_id) {
        warn!(
            session_id = %sid,
            session_realm_id = %session.realm_id,
            token_realm_id = %Uuid::from(realm_id),
            "Rejecting token: the session it names belongs to another realm"
        );
        return Err(CoreError::SessionRevoked);
    }

    if session.expires_at < now {
        warn!(session_id = %sid, "Rejecting token: the session it names has expired");
        return Err(CoreError::SessionRevoked);
    }

    Ok(())
}

/// Open the SSO session a login completes into, or re-authenticate into the
/// live session the browser still held when it was sent to the login page, so
/// signing in again does not leave a second session behind.
struct Finalization {
    binding: SsoSessionBinding,
    origin: SessionOrigin,
}

impl From<SsoSessionBinding> for Finalization {
    fn from(binding: SsoSessionBinding) -> Self {
        Self {
            binding,
            origin: SessionOrigin::default(),
        }
    }
}

struct ResumedSession {
    user_id: Uuid,
    session: Scoped<UserSession>,
    cookie: String,
}

pub(crate) struct NewSession<'a> {
    pub(crate) lifetime_seconds: i64,
    pub(crate) persistent: bool,
    pub(crate) origin: &'a SessionOrigin,
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn open_or_reauthenticate_session<S, E>(
    sessions: &S,
    events: &E,
    reauth_session_id: Option<Uuid>,
    user_id: Uuid,
    scope: &RealmScope,
    new_session: NewSession<'_>,
    factors: &[FactorUse],
) -> Result<(UserSession, String), CoreError>
where
    S: UserSessionRepository,
    E: SecurityEventRepository,
{
    let NewSession {
        lifetime_seconds: session_lifetime_seconds,
        persistent,
        origin,
    } = new_session;

    if let Some(candidate) = reauth_session_id
        && let Some(reauthenticated) = reauthenticate_session(
            sessions,
            events,
            candidate,
            user_id,
            scope,
            session_lifetime_seconds,
            persistent,
            factors,
        )
        .await?
    {
        return Ok(reauthenticated);
    }

    open_user_session(
        sessions,
        events,
        user_id,
        scope.id(),
        session_lifetime_seconds,
        persistent,
        origin,
        factors,
    )
    .await
}

/// Record a fresh authentication in `candidate`: new secret, new
/// `authenticated_at`, the factors of this login, a lifetime restarted from
/// now. `None` when the session is gone, revoked meanwhile, or belongs to
/// another account.
#[allow(clippy::too_many_arguments)]
async fn reauthenticate_session<S, E>(
    sessions: &S,
    events: &E,
    candidate: Uuid,
    user_id: Uuid,
    scope: &RealmScope,
    session_lifetime_seconds: i64,
    persistent: bool,
    factors: &[FactorUse],
) -> Result<Option<(UserSession, String)>, CoreError>
where
    S: UserSessionRepository,
    E: SecurityEventRepository,
{
    let Some(mut session) = find_live_bound_session(sessions, candidate, scope).await else {
        return Ok(None);
    };

    if session.user_id != user_id {
        return Ok(None);
    }

    let session_duration = Duration::try_seconds(session_lifetime_seconds).ok_or_else(|| {
        warn!(
            "Refusing to re-authenticate a session: refresh token lifetime {} is out of range",
            session_lifetime_seconds
        );
        CoreError::SessionCreateError
    })?;

    let now = Utc::now();
    let sso_token = generate_random_token();
    session.sso_token_hash = Some(sso_token_hash(&sso_token));
    session.authenticated_at = now;
    session.expires_at = now + session_duration;
    session.persistent = persistent;
    session.authentication_factors = factors.to_vec();

    let scoped = Unscoped::new(session.clone()).in_realm(scope)?;
    match sessions.reauthenticate(&scoped).await {
        Ok(()) => {}
        Err(SessionError::NotFound) => return Ok(None),
        Err(e) => {
            warn!(session_id = %candidate, error = ?e, "Failed to re-authenticate a session");
            return Err(CoreError::SessionCreateError);
        }
    }

    if let Err(e) = events
        .store_event(
            SecurityEvent::new(
                scope.id(),
                SecurityEventType::LoginSuccess,
                EventStatus::Success,
                user_id,
            )
            .with_actor(user_id, ActorType::User)
            .with_target("session".to_string(), session.id, None)
            .with_details(serde_json::json!({ "method": "reauthentication" })),
        )
        .await
    {
        warn!(session_id = %session.id, error = %e, "Failed to record a login in the audit log");
    }

    Ok(Some((session, sso_token)))
}

/// Load a session an authorization code is bound to, only if it is still alive:
/// present, in the realm, not expired, and still carrying its SSO secret, which
/// revocation clears first.
async fn find_live_bound_session<S: UserSessionRepository>(
    sessions: &S,
    session_id: Uuid,
    scope: &RealmScope,
) -> Option<UserSession> {
    let session = sessions
        .find_by_id(session_id)
        .await
        .inspect_err(|e| {
            warn!(session_id = %session_id, error = ?e, "Failed to load a bound SSO session");
        })
        .ok()??
        .in_realm(scope)
        .ok()?
        .into_inner();

    (!session.is_expired() && session.sso_token_hash.is_some()).then_some(session)
}

/// Re-read a bound session after tokens were persisted against it.
///
/// Revocation cuts the SSO secret (or deletes the row) before revoking the
/// session's tokens. So if the session still looks alive here, any later
/// revocation will catch the tokens just written; if it does not, the
/// revocation may already have run past them, and they are revoked here.
async fn revoke_tokens_unless_bound_session_survived<S, R, A>(
    sessions: &S,
    refresh_tokens: &R,
    access_tokens: &A,
    session_id: Uuid,
    scope: &RealmScope,
) -> Result<(), CoreError>
where
    S: UserSessionRepository,
    R: RefreshTokenRepository,
    A: AccessTokenRepository,
{
    if find_live_bound_session(sessions, session_id, scope)
        .await
        .is_some()
    {
        return Ok(());
    }

    warn!(
        session_id = %session_id,
        "SSO session revoked during a code exchange, revoking the tokens just issued"
    );

    let refresh = refresh_tokens.revoke_by_session_id(session_id).await;
    let access = access_tokens.revoke_by_session_id(session_id).await;

    if refresh.is_err() || access.is_err() {
        error!(
            session_id = %session_id,
            refresh = ?refresh,
            access = ?access,
            "Failed to revoke tokens issued against a revoked SSO session"
        );
        return Err(CoreError::InternalServerError);
    }

    Err(CoreError::InvalidAuthorizationCode)
}

/// Revoke a session and every token minted against it.
///
/// The SSO secret goes first: while it resolves, `/auth` can mint tokens bound
/// to the session that the token revocation below would miss, and a code
/// exchange re-checking the session would see it alive. Once it is cut, a
/// failure to delete the row leaves nothing usable behind.
async fn revoke_session_and_its_tokens<S, A, R>(
    sessions: &S,
    access_tokens: &A,
    refresh_tokens: &R,
    session: &Scoped<UserSession>,
) -> Result<(u64, u64), CoreError>
where
    S: UserSessionRepository,
    A: AccessTokenRepository,
    R: RefreshTokenRepository,
{
    let session_id = session.get().id;

    sessions.clear_sso_token_hash(session).await.map_err(|e| {
        warn!(
            session_id = %session_id,
            error = ?e,
            "Failed to cut the SSO secret of a session being revoked"
        );
        CoreError::InternalServerError
    })?;

    let revoked = tokio::try_join!(
        access_tokens.revoke_by_session_id(session_id),
        refresh_tokens.revoke_by_session_id(session_id),
    )
    .map_err(|e| {
        warn!(
            session_id = %session_id,
            error = ?e,
            "Failed to revoke the tokens minted against a session"
        );
        CoreError::InternalServerError
    })?;

    if let Err(e) = sessions.delete(session).await {
        warn!(
            session_id = %session_id,
            error = ?e,
            "Tokens revoked but the session row could not be deleted"
        );
    }

    Ok(revoked)
}

/// Open an SSO session for a user who just authenticated, and record the login
/// in the audit trail. Returns the session with the cookie secret whose hash it
/// stores.
///
/// The session is given the same lifetime as the refresh token, so that the
/// window in which a user can keep renewing tokens is exactly the window in
/// which their session is alive. A dedicated realm-level SSO session lifetime
/// would be a better fit and is left for follow-up.
///
/// `origin` carries the browser's `user_agent` and `ip_address` when the caller
/// has them; the logins that complete outside the credential request leave
/// them unset.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn open_user_session<S, E>(
    sessions: &S,
    events: &E,
    user_id: Uuid,
    realm_id: RealmId,
    session_lifetime_seconds: i64,
    persistent: bool,
    origin: &SessionOrigin,
    factors: &[FactorUse],
) -> Result<(UserSession, String), CoreError>
where
    S: UserSessionRepository,
    E: SecurityEventRepository,
{
    // The lifetime comes from realm/client settings, so it is operator-supplied.
    // `Duration::seconds` panics out of range — never let a bad setting take the
    // token endpoint down.
    let session_duration = Duration::try_seconds(session_lifetime_seconds).ok_or_else(|| {
        warn!(
            "Refusing to open a session: refresh token lifetime {} is out of range",
            session_lifetime_seconds
        );
        CoreError::SessionCreateError
    })?;

    let mut session = UserSession::new(
        user_id,
        realm_id.into(),
        origin.user_agent.clone(),
        origin.ip_address.clone(),
        session_duration,
        None,
    );

    let sso_token = generate_random_token();
    session.sso_token_hash = Some(sso_token_hash(&sso_token));
    session.persistent = persistent;
    session.authentication_factors = factors.to_vec();

    sessions.create(&session).await.map_err(|e| {
        warn!(
            "Failed to create user session for user {}: {:?}",
            user_id, e
        );
        CoreError::SessionCreateError
    })?;

    // The session exists at this point, so an audit outage must not turn a
    // completed login into a failure, as for the SSO resume path.
    let recorded = events
        .store_events(vec![
            SecurityEvent::new(
                realm_id,
                SecurityEventType::LoginSuccess,
                EventStatus::Success,
                user_id,
            )
            .with_actor(user_id, ActorType::User)
            .with_target("session".to_string(), session.id, None),
            SecurityEvent::new(
                realm_id,
                SecurityEventType::SessionCreated,
                EventStatus::Success,
                user_id,
            )
            .with_target("session".to_string(), session.id, None),
        ])
        .await;
    if let Err(e) = recorded {
        warn!(
            session_id = %session.id,
            error = %e,
            "Failed to record a login in the audit log"
        );
    }

    Ok((session, sso_token))
}

/// Translate a revoked-session rejection into the token endpoint's vocabulary.
///
/// `verify_token` speaks in authentication terms (`SessionRevoked` -> 401) because
/// most of its callers guard protected resources. The token endpoint answers with
/// the OAuth2 error shape instead, where a grant that can no longer be honoured is
/// `invalid_grant` with HTTP 400.
fn revoked_session_is_an_invalid_grant(error: CoreError) -> CoreError {
    match error {
        CoreError::SessionRevoked => CoreError::InvalidGrant(
            "The session backing this refresh token has been revoked or has expired.".to_string(),
        ),
        other => other,
    }
}

/// Re-derive the required actions that gate the token-refresh path (FK-003).
///
/// `ConfigureOtp` is *computed*, never written to `user_required_actions`: the
/// credentials path builds it on the fly in `using_session_code`. So a path
/// that only reads the persisted `user.required_actions` sees an empty list and
/// finalizes, silently bypassing mandatory MFA enrolment. Replaying the same
/// policy here closes that hole.
///
/// Unlike the credentials path we do not suspend enforcement for a temporary
/// password: no password is presented on this path, so there is nothing to make
/// the exception for, and defaulting to "enforce" is the safe direction.
fn resolve_refresh_required_actions(
    persisted_actions: &[RequiredAction],
    realm_settings: Option<&RealmSetting>,
    user_roles: &[Role],
    has_otp_credential: bool,
) -> Vec<RequiredAction> {
    let mut actions = persisted_actions.to_vec();

    let mfa_required_action = mfa_policy::user_requires_mfa(realm_settings, user_roles)
        .then(|| {
            mfa_policy::required_action_for_mfa(has_otp_credential).filter(|a| !actions.contains(a))
        })
        .flatten();

    if let Some(action) = mfa_required_action {
        actions.push(action);
    }

    actions
}

/// What an account owes a login, with the facts that decided it.
struct LoginStanding {
    pending_step: Option<PendingAuthStep>,
    roles: Vec<Role>,
    has_otp_credential: bool,
}

fn pending_step_message(step: &mfa_policy::PendingAuthStep) -> String {
    match step {
        mfa_policy::PendingAuthStep::RequiredActions(actions) => format!(
            "the required action(s) {} are still owed",
            actions
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        ),
        mfa_policy::PendingAuthStep::OtpChallenge => {
            "a second authentication factor is still owed".to_string()
        }
    }
}

fn owed_step_sentence(step: &mfa_policy::PendingAuthStep) -> String {
    format!(
        "Tokens cannot be issued for this account because {}.",
        pending_step_message(step)
    )
}

fn pending_step_refusal(step: &mfa_policy::PendingAuthStep) -> CoreError {
    CoreError::Forbidden(format!(
        "{} Sign in through the browser-based authorization_code flow to complete the remaining step.",
        owed_step_sentence(step)
    ))
}

fn refuse_token_issuance_when_step_pending(
    step: Option<&mfa_policy::PendingAuthStep>,
) -> Result<(), CoreError> {
    match step {
        Some(step) => Err(pending_step_refusal(step)),
        None => Ok(()),
    }
}

fn refuse_token_issuance_when_actions_pending(
    step: Option<&mfa_policy::PendingAuthStep>,
) -> Result<(), CoreError> {
    match step {
        Some(step @ mfa_policy::PendingAuthStep::RequiredActions(_)) => {
            Err(pending_step_refusal(step))
        }
        _ => Ok(()),
    }
}

fn refuse_token_issuance_after_browser_login(
    step: Option<&mfa_policy::PendingAuthStep>,
) -> Result<(), CoreError> {
    match step {
        Some(step @ mfa_policy::PendingAuthStep::RequiredActions(_)) => {
            Err(CoreError::Forbidden(owed_step_sentence(step)))
        }
        _ => Ok(()),
    }
}

/// Lifetime, in seconds, of a `Temporary` step token.
///
/// A step token only has to survive one hop of the login flow (OTP challenge,
/// required-action screen), so it must not borrow the access-token lifetime a
/// realm may have widened to hours. Realms expose a dedicated
/// `temporary_token_lifetime`; when a realm has no settings row we fall back to
/// `DEFAULT_TEMPORARY_TOKEN_LIFETIME` rather than to the access-token default.
pub const LOGIN_ACTION_SESSION_CLAIM: &str = "afs";

/// Set on a step token once the user answered their second factor during this
/// login. Absent on the token handed out after the password alone.
pub const LOGIN_ACTION_SECOND_FACTOR_CLAIM: &str = "asf";

fn temporary_token_lifetime(realm_settings: Option<&RealmSetting>) -> i64 {
    realm_settings
        .map(|s| s.temporary_token_lifetime)
        .unwrap_or(DEFAULT_TEMPORARY_TOKEN_LIFETIME)
}

/// The `acr` and `amr` a refresh asserts: the level the session reached under
/// its built-in name, since the original request is gone.
fn session_authentication(
    session: Option<&UserSession>,
    acr_loa_map: &AcrLoaMap,
) -> Option<AuthenticationContext> {
    AuthenticationContext::resolve(
        &session?.authentication_factors,
        acr_loa_map,
        &AcrRequest::default(),
    )
}

pub fn second_factor_verified(claims: &JwtClaim) -> bool {
    claims
        .additional_claims
        .get(LOGIN_ACTION_SECOND_FACTOR_CLAIM)
        .and_then(|value| value.as_bool())
        .unwrap_or(false)
}

/// Constant-time comparison of a configured client secret against the one
/// presented on the token endpoint. `(None, None)` means "no secret configured
/// and none presented", which is only ever reached for public clients.
pub fn normalize_login_email(email: &str) -> String {
    email.trim().to_lowercase()
}

pub fn resolve_registration_username(username: Option<&str>, normalized_email: &str) -> String {
    username
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or(normalized_email)
        .to_string()
}

pub(crate) fn client_secret_matches(stored: Option<&str>, provided: Option<&str>) -> bool {
    match (stored, provided) {
        (Some(s), Some(p)) => {
            let s_hash = Sha256::digest(s.as_bytes());
            let p_hash = Sha256::digest(p.as_bytes());
            s_hash.ct_eq(&p_hash).into()
        }
        (None, None) => true,
        _ => false,
    }
}

/// Bind an incoming `authorization_code` token request back to the authorization
/// request that minted the code (RFC 6749 §4.1.3, §10.5).
///
/// A bearer authorization code is not a credential on its own: it only proves
/// that *someone* completed a login, not that the caller is the client the code
/// was issued to. Every check below re-establishes one half of that binding, so
/// a code obtained out-of-band (referrer leak, browser history, open redirect)
/// cannot be redeemed by a different client, against a different realm, at a
/// different redirect target, or indefinitely.
///
/// `now` is injected so the expiry branch is testable.
fn validate_authorization_code_request(
    auth_session: &AuthSession,
    client: &Client,
    request_realm_id: RealmId,
    request_redirect_uri: Option<&str>,
    client_proof: ClientProof,
    now: DateTime<Utc>,
) -> Result<(), CoreError> {
    if auth_session.protocol != AuthProtocol::OpenIdConnect {
        warn!(
            client_id = %auth_session.client_id,
            protocol = ?auth_session.protocol,
            "authorization_code: refusing to redeem a code minted for another protocol"
        );
        return Err(CoreError::InvalidAuthorizationCode);
    }

    authorize_client(client, client_proof, ClientGrant::AuthorizationCode)?;

    // The code belongs to one client. Without this, any client_id in the realm
    // could redeem another client's code and receive tokens minted under its own
    // `azp`, crossing the client boundary.
    if client.id != auth_session.client_id {
        warn!(
            client_id = %client.client_id,
            expected_client = %auth_session.client_id,
            "authorization_code: code was issued to a different client"
        );
        return Err(CoreError::InvalidAuthorizationCode);
    }

    // Codes are looked up globally by value, so without a realm check a code
    // could be redeemed at another realm's token endpoint and come back signed
    // with that realm's key — a tenant-isolation break.
    if auth_session.realm_id != request_realm_id {
        warn!(
            session_realm = ?auth_session.realm_id,
            request_realm = ?request_realm_id,
            "authorization_code: code was issued for a different realm"
        );
        return Err(CoreError::InvalidAuthorizationCode);
    }

    // RFC 6749 §4.1.3: `redirect_uri` is REQUIRED when the authorization request
    // carried one, and must be identical. Our /auth endpoint always requires it,
    // so an absent value here is a mismatch.
    if request_redirect_uri != Some(auth_session.redirect_uri.as_str()) {
        warn!(
            client_id = %client.client_id,
            "authorization_code: redirect_uri does not match the authorization request"
        );
        return Err(CoreError::InvalidAuthorizationCode);
    }

    if now >= auth_session.expires_at {
        warn!(
            client_id = %client.client_id,
            expires_at = %auth_session.expires_at,
            "authorization_code: code has expired"
        );
        return Err(CoreError::InvalidAuthorizationCode);
    }

    Ok(())
}

/// Verify a PKCE `code_verifier` against the stored `code_challenge`.
///
/// RFC 7636 §4.6: S256 → BASE64URL-ENCODE(SHA256(ASCII(code_verifier)));
///                plain → code_verifier == code_challenge.
fn pkce_verify(code_verifier: &str, code_challenge: &str, method: &CodeChallengeMethod) -> bool {
    match method {
        CodeChallengeMethod::S256 => {
            let digest = Sha256::digest(code_verifier.as_bytes());
            let computed = BASE64_URL_SAFE_NO_PAD.encode(digest);
            computed.as_bytes().ct_eq(code_challenge.as_bytes()).into()
        }
        CodeChallengeMethod::Plain => code_verifier
            .as_bytes()
            .ct_eq(code_challenge.as_bytes())
            .into(),
    }
}

/// A request sent straight to `/auth` is refused when the client or its
/// realm requires pushed authorization requests (RFC 9126 §5, §6).
fn unpushed_request_allowed(client: &Client, realm: &RealmSetting) -> Result<(), CoreError> {
    if client.require_pushed_authorization_requests || realm.require_pushed_authorization_requests {
        return Err(CoreError::PushedAuthorizationRequired);
    }
    Ok(())
}

/// Enforce the PKCE policy of an authorization request (RFC 7636 §4.3).
///
/// A client that requires PKCE must send an S256 challenge. A public client
/// that sends a challenge must name S256: an omitted method would silently
/// mean `plain` (RFC 7636 §4.3), and `plain` hands a challenge intercepted on
/// the front channel the power to redeem the code.
fn pkce_request_allowed(
    client: &Client,
    challenge: Option<&str>,
    method: Option<&CodeChallengeMethod>,
) -> Result<(), CoreError> {
    let s256 = matches!(method, Some(CodeChallengeMethod::S256));
    if client.require_pkce && (challenge.is_none() || !s256) {
        return Err(CoreError::PkceRequired);
    }
    let public = client.public_client
        || client.client_type == ferriskey_domain::client::entities::ClientType::Public;
    if public && challenge.is_some() && !s256 {
        return Err(CoreError::PkceRequired);
    }
    Ok(())
}

/// Validate `code_verifier` per RFC 7636 §4.1:
/// length 43–128, characters in `[A-Z a-z 0-9 \-._~]`.
fn pkce_validate_verifier(verifier: &str) -> bool {
    let len = verifier.len();
    if !(43..=128).contains(&len) {
        return false;
    }
    verifier
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_' | '~'))
}

/// Build `ContextGroup`s (with full `/parent/child` paths) from a flat list of the user's
/// effective groups (which already includes every ancestor, so all parents are present).
/// `direct_ids` marks which of those groups are direct memberships (vs. inherited ancestors).
fn build_context_groups(groups: &[Group], direct_ids: &HashSet<Uuid>) -> Vec<ContextGroup> {
    let by_id: HashMap<GroupId, &Group> = groups.iter().map(|g| (g.id, g)).collect();

    groups
        .iter()
        .map(|group| {
            // Walk up to the root collecting names, then reverse to root-first order.
            let mut names = vec![group.name.clone()];
            let mut cursor = group.parent_group_id;
            while let Some(parent_id) = cursor {
                match by_id.get(&parent_id) {
                    Some(parent) => {
                        names.push(parent.name.clone());
                        cursor = parent.parent_group_id;
                    }
                    None => break,
                }
            }
            names.reverse();
            ContextGroup {
                id: group.id.as_uuid(),
                organization_id: group.organization_id.as_uuid(),
                name: group.name.clone(),
                path: format!("/{}", names.join("/")),
                direct: direct_ids.contains(&group.id.as_uuid()),
            }
        })
        .collect()
}

/// Token claims assembled from a client's scopes + protocol mappers for a given user,
/// independent of signing and persistence. Reused by `create_jwt` (real issuance) and by the
/// client-scope evaluation preview, so the preview reflects exactly what a real token carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IdTokenIssuance {
    FollowScope,
    Withheld,
}

struct RefreshPlan {
    jti: Uuid,
    expires_at: DateTime<Utc>,
    lifetime: i64,
    opaque: Option<OpaqueRefreshToken>,
}

impl RefreshPlan {
    fn new(format: RefreshTokenFormat, lifetime: i64) -> Result<Self, CoreError> {
        let expires_at = Utc
            .timestamp_opt(Utc::now().timestamp() + lifetime, 0)
            .single()
            .ok_or(CoreError::InternalServerError)?;

        Ok(Self::with_expiry(format, expires_at, lifetime))
    }

    fn new_exchanged(format: RefreshTokenFormat, lifetime: i64) -> Result<Self, CoreError> {
        let expires_at = Utc
            .timestamp_opt(Utc::now().timestamp() + lifetime, 0)
            .single()
            .ok_or(CoreError::InternalServerError)?;

        Ok(Self::with_expiry_exchanged(format, expires_at, lifetime))
    }

    fn with_expiry(format: RefreshTokenFormat, expires_at: DateTime<Utc>, lifetime: i64) -> Self {
        Self {
            jti: Uuid::new_v4(),
            expires_at,
            lifetime,
            opaque: match format {
                RefreshTokenFormat::Jwt => None,
                RefreshTokenFormat::Opaque => Some(OpaqueRefreshToken::generate()),
            },
        }
    }

    fn with_expiry_exchanged(
        format: RefreshTokenFormat,
        expires_at: DateTime<Utc>,
        lifetime: i64,
    ) -> Self {
        Self {
            jti: Uuid::new_v4(),
            expires_at,
            lifetime,
            opaque: match format {
                RefreshTokenFormat::Jwt => None,
                RefreshTokenFormat::Opaque => Some(OpaqueRefreshToken::generate_exchanged()),
            },
        }
    }

    fn hash(&self) -> Option<RefreshTokenHash> {
        self.opaque.as_ref().map(OpaqueRefreshToken::hash)
    }

    fn opaque_token(&self) -> Option<Jwt> {
        self.opaque.as_ref().map(|token| Jwt {
            token: token.as_str().to_owned(),
            expires_at: self.expires_at.timestamp(),
        })
    }

    fn claims(&self, access: &JwtClaim, session_id: Option<Uuid>) -> JwtClaim {
        let mut claims = JwtClaim::new_refresh_token(
            access.sub,
            access.iss.clone(),
            access.aud.clone(),
            access.azp.clone(),
            access.scope.clone(),
            self.lifetime,
        );
        claims.sid = session_id;
        claims.jti = self.jti;
        claims.exp = Some(self.expires_at.timestamp());
        claims
    }

    fn exchanged_claims(&self, access: &JwtClaim, session_id: Option<Uuid>) -> JwtClaim {
        let mut claims = self.claims(access, session_id);
        claims.typ = ClaimsTyp::ExchangedRefresh;
        claims
    }
}

enum RefreshRow {
    Insert,
    AlreadyStored,
}

struct SignedAccessToken {
    key: JwtKeyPair,
    claims: JwtClaim,
    jwt: Jwt,
    id_token: Option<Jwt>,
}

struct AssembledClaims {
    access_claims: JwtClaim,
    /// ID-token additional claims produced by `IdToken` mappers; `None` when the `openid`
    /// scope is absent (no ID token is issued in that case).
    id_mapper_claims: Option<HashMap<String, serde_json::Value>>,
    /// Client scopes that applied (default scopes + requested optional scopes).
    effective_scopes: Vec<ClientScope>,
    /// Protocol mappers gathered from the effective scopes.
    effective_mappers: Vec<ProtocolMapper>,
}

#[derive(Clone, Debug)]
pub struct AuthServiceImpl<
    R,
    C,
    RU,
    PLRU,
    U,
    UR,
    CR,
    H,
    AS,
    KS,
    RT,
    AT,
    F,
    CSM,
    PM,
    OM,
    OR,
    OAR,
    GT,
    URA,
    MW,
    RMW,
    UAR,
    EV,
    WR,
    SER,
    USR,
    LAT,
    CO,
    CM,
    CAV,
    TEP,
> where
    R: RealmRepository,
    C: ClientRepository,
    RU: RedirectUriRepository,
    PLRU: PostLogoutRedirectUriRepository,
    U: UserRepository,
    UR: UserRoleRepository,
    CR: CredentialRepository,
    H: HasherRepository,
    AS: AuthSessionRepository,
    KS: KeyStoreRepository,
    RT: RefreshTokenRepository,
    AT: AccessTokenRepository,
    F: FederationRepository,
    CSM: ClientScopeMappingRepository,
    PM: ProtocolMapperRepository,
    OM: OrganizationMemberRepository,
    OR: OrganizationRepository,
    OAR: OrganizationAttributeRepository,
    GT: GroupTokenRepository,
    URA: UserRequiredActionRepository,
    MW: MaintenanceWhitelistRepository,
    RMW: RealmMaintenanceWhitelistRepository,
    UAR: UserAttributeRepository,
    EV: EmailVerificationService,
    WR: WebhookRepository,
    SER: SecurityEventRepository,
    USR: UserSessionRepository,
    LAT: LoginActionTokenRepository,
    CO: ConsentDecisionRepository,
    CM: ClientMetadataResolver,
    CAV: ClientAssertionVerifier + ClientCertificateVerifier,
    TEP: TokenExchangePolicyRepository,
{
    pub(crate) realm_repository: Arc<R>,
    pub(crate) client_repository: Arc<C>,
    pub(crate) redirect_uri_repository: Arc<RU>,
    pub(crate) post_logout_redirect_uri_repository: Arc<PLRU>,
    pub(crate) user_repository: Arc<U>,
    pub(crate) user_role_repository: Arc<UR>,
    pub(crate) credential_repository: Arc<CR>,
    pub(crate) hasher_repository: Arc<H>,
    pub(crate) auth_session_repository: Arc<AS>,
    pub(crate) keystore_repository: Arc<KS>,
    pub(crate) refresh_token_repository: Arc<RT>,
    pub(crate) access_token_repository: Arc<AT>,
    pub(crate) federation_repository: Arc<F>,
    pub(crate) scope_mapping_repository: Arc<CSM>,
    pub(crate) protocol_mapper_repository: Arc<PM>,
    pub(crate) organization_member_repository: Arc<OM>,
    pub(crate) organization_repository: Arc<OR>,
    pub(crate) organization_attribute_repository: Arc<OAR>,
    pub(crate) group_token_repository: Arc<GT>,
    pub(crate) user_required_action_repository: Arc<URA>,
    pub(crate) maintenance_whitelist_repository: Arc<MW>,
    pub(crate) realm_maintenance_whitelist_repository: Arc<RMW>,
    pub(crate) user_attribute_repository: Arc<UAR>,
    pub(crate) email_verification_service: EV,
    pub(crate) webhook_repository: Arc<WR>,
    pub(crate) security_event_repository: Arc<SER>,
    pub(crate) user_session_repository: Arc<USR>,
    pub(crate) login_action_token_repository: Arc<LAT>,
    pub(crate) mapper_engine: Arc<MapperEngine>,
    pub(crate) ldap_client: LdapClientImpl,
    pub(crate) flow_recorder: FlowRecorder,
    pub(crate) consent_service: Arc<ConsentServiceImpl<CO>>,
    pub(crate) client_metadata_resolver: Arc<CM>,
    pub(crate) service_account_cache: Arc<ServiceAccountCache>,
    pub(crate) client_assertion_verifier: Arc<CAV>,
    pub(crate) token_exchange_policy_repository: Arc<TEP>,
    pub(crate) refresh_token_format: RefreshTokenFormat,
}

impl<
    R,
    C,
    RU,
    PLRU,
    U,
    UR,
    CR,
    H,
    AS,
    KS,
    RT,
    AT,
    F,
    CSM,
    PM,
    OM,
    OR,
    OAR,
    GT,
    URA,
    MW,
    RMW,
    UAR,
    EV,
    WR,
    SER,
    USR,
    LAT,
    CO,
    CM,
    CAV,
    TEP,
>
    AuthServiceImpl<
        R,
        C,
        RU,
        PLRU,
        U,
        UR,
        CR,
        H,
        AS,
        KS,
        RT,
        AT,
        F,
        CSM,
        PM,
        OM,
        OR,
        OAR,
        GT,
        URA,
        MW,
        RMW,
        UAR,
        EV,
        WR,
        SER,
        USR,
        LAT,
        CO,
        CM,
        CAV,
        TEP,
    >
where
    R: RealmRepository,
    C: ClientRepository,
    RU: RedirectUriRepository,
    PLRU: PostLogoutRedirectUriRepository,
    U: UserRepository,
    UR: UserRoleRepository,
    CR: CredentialRepository,
    H: HasherRepository,
    AS: AuthSessionRepository,
    KS: KeyStoreRepository,
    RT: RefreshTokenRepository,
    AT: AccessTokenRepository,
    F: FederationRepository,
    CSM: ClientScopeMappingRepository,
    PM: ProtocolMapperRepository,
    OM: OrganizationMemberRepository,
    OR: OrganizationRepository,
    OAR: OrganizationAttributeRepository,
    GT: GroupTokenRepository,
    URA: UserRequiredActionRepository,
    MW: MaintenanceWhitelistRepository,
    RMW: RealmMaintenanceWhitelistRepository,
    UAR: UserAttributeRepository,
    EV: EmailVerificationService,
    WR: WebhookRepository,
    SER: SecurityEventRepository,
    USR: UserSessionRepository,
    LAT: LoginActionTokenRepository,
    CO: ConsentDecisionRepository,
    CM: ClientMetadataResolver,
    CAV: ClientAssertionVerifier + ClientCertificateVerifier,
    TEP: TokenExchangePolicyRepository,
{
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        realm_repository: Arc<R>,
        client_repository: Arc<C>,
        redirect_uri_repository: Arc<RU>,
        post_logout_redirect_uri_repository: Arc<PLRU>,
        user_repository: Arc<U>,
        user_role_repository: Arc<UR>,
        credential_repository: Arc<CR>,
        hasher_repository: Arc<H>,
        auth_session_repository: Arc<AS>,
        keystore_repository: Arc<KS>,
        refresh_token_repository: Arc<RT>,
        access_token_repository: Arc<AT>,
        federation_repository: Arc<F>,
        scope_mapping_repository: Arc<CSM>,
        protocol_mapper_repository: Arc<PM>,
        organization_member_repository: Arc<OM>,
        organization_repository: Arc<OR>,
        organization_attribute_repository: Arc<OAR>,
        group_token_repository: Arc<GT>,
        user_required_action_repository: Arc<URA>,
        maintenance_whitelist_repository: Arc<MW>,
        realm_maintenance_whitelist_repository: Arc<RMW>,
        user_attribute_repository: Arc<UAR>,
        email_verification_service: EV,
        webhook_repository: Arc<WR>,
        security_event_repository: Arc<SER>,
        user_session_repository: Arc<USR>,
        login_action_token_repository: Arc<LAT>,
        mapper_engine: Arc<MapperEngine>,
        flow_recorder: FlowRecorder,
        consent_service: Arc<ConsentServiceImpl<CO>>,
        client_metadata_resolver: Arc<CM>,
        service_account_cache: Arc<ServiceAccountCache>,
        client_assertion_verifier: Arc<CAV>,
        token_exchange_policy_repository: Arc<TEP>,
    ) -> Self {
        Self {
            realm_repository,
            client_repository,
            redirect_uri_repository,
            post_logout_redirect_uri_repository,
            user_repository,
            user_role_repository,
            credential_repository,
            hasher_repository,
            auth_session_repository,
            keystore_repository,
            refresh_token_repository,
            access_token_repository,
            federation_repository,
            scope_mapping_repository,
            protocol_mapper_repository,
            organization_member_repository,
            organization_repository,
            organization_attribute_repository,
            group_token_repository,
            user_required_action_repository,
            maintenance_whitelist_repository,
            realm_maintenance_whitelist_repository,
            user_attribute_repository,
            email_verification_service,
            webhook_repository,
            security_event_repository,
            user_session_repository,
            login_action_token_repository,
            mapper_engine,
            ldap_client: LdapClientImpl,
            flow_recorder,
            consent_service,
            client_metadata_resolver,
            service_account_cache,
            client_assertion_verifier,
            token_exchange_policy_repository,
            refresh_token_format: RefreshTokenFormat::default(),
        }
    }

    #[must_use]
    pub fn with_refresh_token_format(mut self, refresh_token_format: RefreshTokenFormat) -> Self {
        self.refresh_token_format = refresh_token_format;
        self
    }
}

impl<
    R,
    C,
    RU,
    PLRU,
    U,
    UR,
    CR,
    H,
    AS,
    KS,
    RT,
    AT,
    F,
    CSM,
    PM,
    OM,
    OR,
    OAR,
    GT,
    URA,
    MW,
    RMW,
    UAR,
    EV,
    WR,
    SER,
    USR,
    LAT,
    CO,
    CM,
    CAV,
    TEP,
>
    AuthServiceImpl<
        R,
        C,
        RU,
        PLRU,
        U,
        UR,
        CR,
        H,
        AS,
        KS,
        RT,
        AT,
        F,
        CSM,
        PM,
        OM,
        OR,
        OAR,
        GT,
        URA,
        MW,
        RMW,
        UAR,
        EV,
        WR,
        SER,
        USR,
        LAT,
        CO,
        CM,
        CAV,
        TEP,
    >
where
    R: RealmRepository,
    C: ClientRepository,
    RU: RedirectUriRepository,
    PLRU: PostLogoutRedirectUriRepository,
    U: UserRepository,
    UR: UserRoleRepository,
    CR: CredentialRepository,
    H: HasherRepository,
    AS: AuthSessionRepository,
    KS: KeyStoreRepository,
    RT: RefreshTokenRepository,
    AT: AccessTokenRepository,
    F: FederationRepository,
    CSM: ClientScopeMappingRepository,
    PM: ProtocolMapperRepository,
    OM: OrganizationMemberRepository,
    OR: OrganizationRepository,
    OAR: OrganizationAttributeRepository,
    GT: GroupTokenRepository,
    URA: UserRequiredActionRepository,
    MW: MaintenanceWhitelistRepository,
    RMW: RealmMaintenanceWhitelistRepository,
    UAR: UserAttributeRepository,
    EV: EmailVerificationService,
    WR: WebhookRepository,
    SER: SecurityEventRepository,
    USR: UserSessionRepository,
    LAT: LoginActionTokenRepository,
    CO: ConsentDecisionRepository,
    CM: ClientMetadataResolver,
    CAV: ClientAssertionVerifier + ClientCertificateVerifier,
    TEP: TokenExchangePolicyRepository,
{
    /// Everything `/auth` checks before it opens a login session. The PAR
    /// endpoint runs the same checks before it stores a request.
    pub(crate) async fn resolve_metadata_client(
        &self,
        scope: &RealmScope,
        client_id: &str,
        redirect_uri: &str,
        ip_address: Option<&str>,
    ) -> Result<(), CoreError> {
        let source_ip = ip_address.and_then(|raw| raw.parse::<IpAddr>().ok());

        self.client_metadata_resolver
            .resolve(scope, client_id, redirect_uri, source_ip)
            .await?;

        Ok(())
    }

    pub(crate) async fn validate_authorization_request(
        &self,
        scope: &RealmScope,
        input: &AuthInput,
    ) -> Result<Client, CoreError> {
        self.resolve_metadata_client(
            scope,
            &input.client_id,
            &input.redirect_uri,
            input.ip_address.as_deref(),
        )
        .await?;

        let client = self
            .client_repository
            .get_by_client_id(input.client_id.clone(), scope.id())
            .await?
            .in_realm(scope)?
            .into_inner();

        let cimd_enabled = scope
            .realm()
            .settings
            .as_ref()
            .is_some_and(|settings| settings.cimd_enabled);
        if client.registration_source == ClientRegistrationSource::MetadataDocument && !cimd_enabled
        {
            warn!(
                client_id = %input.client_id,
                "rejecting a metadata document client: the realm has turned the feature off"
            );

            return Err(CoreError::InvalidClient);
        }

        let protocol = client.protocol;

        if protocol != AuthProtocol::OpenIdConnect {
            warn!(
                client_id = %input.client_id,
                %protocol,
                "rejecting an authorization request: this endpoint only serves openid-connect clients"
            );

            return Err(CoreError::InvalidClient);
        }

        let client_redirect_uris = self
            .redirect_uri_repository
            .get_enabled_by_client_id(client.id)
            .await?;

        if !redirect_uri_matches_any(
            client_redirect_uris.iter().map(|uri| uri.value.as_str()),
            &input.redirect_uri,
        ) {
            return Err(CoreError::InvalidRedirectUri);
        }

        if !client.enabled {
            return Err(CoreError::InvalidClient);
        }

        if !input.pushed {
            let realm_settings = self.realm_settings_of(scope).await?;
            unpushed_request_allowed(&client, &realm_settings)?;
        }

        pkce_request_allowed(
            &client,
            input.code_challenge.as_deref(),
            input.code_challenge_method.as_ref(),
        )?;

        if input.acr_essential {
            let acr_request = AcrRequest::parse(input.acr_values.as_deref());
            let default_acr_loa_map = AcrLoaMap::default();
            let acr_loa_map = scope
                .realm()
                .settings
                .as_ref()
                .map_or(&default_acr_loa_map, |settings| &settings.acr_loa_map);

            if !acr_request.names_a_known_level(acr_loa_map) {
                return Err(CoreError::UnmetAuthenticationRequirements);
            }
        }

        if let Some(resource) = input.resource.as_deref() {
            let allowed_resources = self
                .realm_repository
                .get_realm_settings(scope.id())
                .await?
                .map(|settings| settings.allowed_resources)
                .unwrap_or_default();

            if !resource_is_allowed(&allowed_resources, resource) {
                return Err(CoreError::InvalidTarget);
            }
        }

        Ok(client)
    }

    fn expires_in_from(exp: i64) -> u32 {
        let now = Utc::now().timestamp();
        if exp <= now { 0 } else { (exp - now) as u32 }
    }

    async fn resolve_token_lifetimes(
        &self,
        scope: &RealmScope,
        client: &Client,
    ) -> Result<TokenLifetimes, CoreError> {
        let realm_settings = self.realm_settings_of(scope).await?;

        Ok(TokenLifetimes::resolve(&realm_settings, client))
    }

    async fn direct_grant_resource(
        &self,
        scope: &RealmScope,
        requested: Option<&str>,
    ) -> Result<Option<String>, CoreError> {
        let settings = self.realm_settings_of(scope).await?;
        effective_direct_grant_resource(requested, &settings.allowed_resources)
    }

    async fn resolve_token_lifetimes_of(
        &self,
        scope: &RealmScope,
        client_uuid: Uuid,
    ) -> Result<TokenLifetimes, CoreError> {
        let client = self
            .client_repository
            .get_by_id(scope.id(), client_uuid)
            .await
            .map_err(|_| CoreError::InvalidClient)?
            .in_realm(scope)
            .map_err(|_| CoreError::InvalidClient)?
            .into_inner();

        self.resolve_token_lifetimes(scope, &client).await
    }

    async fn generate_token(&self, claims: JwtClaim, realm_id: RealmId) -> Result<Jwt, CoreError> {
        let jwt_key_pair = self
            .keystore_repository
            .get_or_generate_key(realm_id)
            .await
            .map_err(|_| CoreError::InternalServerError)?;

        encode_token_with_key(&claims, claims.exp.unwrap_or(0), &jwt_key_pair).await
    }

    /// Assemble access-token claims (and the ID-token mapper claims) for `input`, applying the
    /// client's scopes and protocol mappers. Pure computation: it neither signs nor persists a
    /// token. `create_jwt` uses it before signing/persisting; the client-scope evaluation
    /// preview uses it directly to show exactly what a real token would contain.
    async fn assemble_token_claims(
        &self,
        client_scopes: &ClientScopeSet,
        user_roles: &[Role],
        input: &GenerateTokenInput,
        membership: Option<&TokenGroupMembership>,
    ) -> Result<AssembledClaims, CoreError> {
        self.assemble_token_claims_for(client_scopes, user_roles, input, false, membership)
            .await
    }

    /// See [`Self::assemble_token_claims`]. With `only_token_scopes`, the
    /// client's default scopes apply only when the token scope names them, so
    /// a narrowed scope also narrows the mapped claims (RFC 8693 exchange).
    async fn organizations_for_token(
        &self,
        membership: &TokenGroupMembership,
        input: &GenerateTokenInput,
    ) -> Vec<ContextOrganization> {
        let mut org_role_ids: HashMap<Uuid, HashSet<Uuid>> = HashMap::new();
        for (org_id, role_id) in membership
            .member_role_ids_by_org
            .iter()
            .chain(&membership.group_role_ids_by_org)
        {
            org_role_ids.entry(*org_id).or_default().insert(*role_id);
        }

        let mut org_roles: OrgScopedRoles = HashMap::new();
        if !org_role_ids.is_empty() {
            let distinct_ids: Vec<Uuid> = org_role_ids
                .values()
                .flatten()
                .copied()
                .collect::<HashSet<Uuid>>()
                .into_iter()
                .collect();
            let resolved: HashMap<Uuid, _> = self
                .user_role_repository
                .get_roles_by_ids(distinct_ids)
                .await
                .unwrap_or_default()
                .into_iter()
                .map(|role| (role.id, role))
                .collect();

            for (org_id, role_ids) in &org_role_ids {
                let entry = org_roles.entry(*org_id).or_default();
                for rid in role_ids {
                    if let Some(role) = resolved.get(rid) {
                        match &role.client {
                            Some(client) => entry
                                .1
                                .entry(client.client_id.clone())
                                .or_default()
                                .push(role.name.clone()),
                            None => entry.0.push(role.name.clone()),
                        }
                    }
                }
            }
        }

        let org_memberships = self
            .organization_member_repository
            .list_organizations_for_user(input.realm.id(), input.user_id)
            .await
            .unwrap_or_default();

        let mut org_ids: Vec<OrganizationId> = Vec::new();
        let mut seen_org_ids: HashSet<Uuid> = HashSet::new();
        for membership in &org_memberships {
            if seen_org_ids.insert(membership.organization_id.as_uuid()) {
                org_ids.push(membership.organization_id);
            }
        }
        for org_id in org_roles.keys() {
            if seen_org_ids.insert(*org_id) {
                org_ids.push(OrganizationId::new(*org_id));
            }
        }

        let mut organizations = Vec::new();
        for org_id in org_ids {
            if let Ok(Some(org)) = self
                .organization_repository
                .get_organization_by_id(org_id)
                .await
                .and_then(|org| org.in_realm(&input.realm))
                .map(|org| org.map(Scoped::into_inner))
            {
                let raw_attrs = self
                    .organization_attribute_repository
                    .list_attributes(org.id)
                    .await
                    .unwrap_or_default();

                let attributes = raw_attrs.into_iter().map(|a| (a.key, a.value)).collect();

                let (roles, client_roles) = org_roles.remove(&org.id.as_uuid()).unwrap_or_default();

                organizations.push(ContextOrganization {
                    id: org.id,
                    name: org.name,
                    alias: org.alias,
                    domain: org.domain,
                    attributes,
                    roles,
                    client_roles,
                });
            }
        }

        organizations
    }

    async fn user_attributes_for_token(&self, user_id: Uuid) -> HashMap<String, serde_json::Value> {
        self.user_attribute_repository
            .list_by_user_id(user_id)
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|a: UserAttribute| (a.key, serde_json::Value::String(a.value)))
            .collect()
    }

    async fn assemble_token_claims_for(
        &self,
        client_scopes: &ClientScopeSet,
        user_roles: &[Role],
        input: &GenerateTokenInput,
        only_token_scopes: bool,
        prefetched_membership: Option<&TokenGroupMembership>,
    ) -> Result<AssembledClaims, CoreError> {
        let iss = format!("{}/realms/{}", input.base_url, input.realm.name());
        let realm_audit = format!("{}-realm", input.realm.name());

        let applicable_scopes = client_scopes.applicable(input.scope.as_deref(), only_token_scopes);
        let scope_ids: Vec<Uuid> = applicable_scopes.iter().map(|scope| scope.id).collect();
        let mut mappers_by_scope = self
            .protocol_mapper_repository
            .get_by_scope_ids(&scope_ids)
            .await?;
        let all_mappers: Vec<ProtocolMapper> = applicable_scopes
            .iter()
            .flat_map(|scope| mappers_by_scope.remove(&scope.id).unwrap_or_default())
            .collect();
        let sources = ClaimSources::needed_by(&all_mappers);

        let mut realm_roles: Vec<String> = Vec::new();
        let mut client_roles: HashMap<String, Vec<String>> = HashMap::new();
        for role in user_roles {
            match &role.client {
                Some(client) => client_roles
                    .entry(client.client_id.clone())
                    .or_default()
                    .push(role.name.clone()),
                None => realm_roles.push(role.name.clone()),
            }
        }

        let fetched_membership;
        let membership = match prefetched_membership {
            Some(membership) => membership,
            None => {
                fetched_membership = self
                    .group_token_repository
                    .token_membership(input.user_id)
                    .await
                    .unwrap_or_default();
                &fetched_membership
            }
        };

        // Roles inherited from the user's effective (recursive) group memberships, merged into
        // the role maps so they flow into tokens exactly like directly-assigned roles.
        let group_role_ids = membership.effective_role_ids();
        if !group_role_ids.is_empty() {
            let group_roles = self
                .user_role_repository
                .get_roles_by_ids(group_role_ids)
                .await
                .unwrap_or_default();
            for role in &group_roles {
                match &role.client {
                    Some(client) => client_roles
                        .entry(client.client_id.clone())
                        .or_default()
                        .push(role.name.clone()),
                    None => realm_roles.push(role.name.clone()),
                }
            }
        }

        // Organization-scoped roles: roles that apply only within a specific organization,
        // aggregated per org from (a) roles assigned directly to the membership and
        // (b) roles inherited from the user's groups in that org. These are surfaced *only*
        // under the `organizations.<alias>` claim (via the org-role mapper), never flattened
        // into the global `realm_access` / `resource_access` claims above.
        let groups =
            build_context_groups(&membership.effective_groups, &membership.direct_group_ids);

        let organizations = if sources.organizations {
            self.organizations_for_token(membership, input).await
        } else {
            Vec::new()
        };

        let user_attributes = if sources.user_attributes {
            self.user_attributes_for_token(input.user_id).await
        } else {
            HashMap::new()
        };

        let context = MapperContext {
            user_id: input.user_id,
            username: input.username.clone(),
            email: input.email.clone(),
            email_verified: input.email_verified,
            firstname: input.firstname.clone(),
            lastname: input.lastname.clone(),
            realm_roles,
            client_roles,
            client_id: input.client_id.clone(),
            client_uuid: input.client_uuid,
            realm_name: input.realm.name().to_owned(),
            realm_id: input.realm.id(),
            user_attributes,
            organizations,
            groups,
        };

        // Apply mappers for access token
        let access_mapper_output =
            self.mapper_engine
                .apply_mappers(&all_mappers, &context, TokenType::AccessToken)?;

        let mut access_claims = JwtClaim::new(
            input.user_id,
            input.username.clone(),
            iss,
            vec![realm_audit, "account".to_string()],
            ClaimsTyp::Bearer,
            input.client_id.clone(),
            Some(input.email.clone()),
            input.scope.clone(),
            input.access_token_lifetime,
        );

        // Apply mapper output to claims
        for aud in &access_mapper_output.additional_audiences {
            if !access_claims.aud.contains(aud) {
                access_claims.aud.push(aud.clone());
            }
        }
        if let Some(resource) = &input.resource {
            access_claims.aud = vec![resource.clone()];
        }
        access_claims.additional_claims = access_mapper_output.claims;
        access_claims.cnf = input.confirmation.clone();

        // `preferred_username` and `email` are now injected exclusively via protocol
        // mappers bound to the `profile` / `email` scopes.  Clearing the hard-coded
        // defaults here ensures they never leak into tokens whose scope set does not
        // include those scopes.
        access_claims.preferred_username = None;
        access_claims.email = None;

        // ID-token mapper claims are only produced when the `openid` scope is present.
        let id_mapper_claims = if input.scope.as_ref().is_some_and(|s| s.contains("openid")) {
            let id_mapper_output =
                self.mapper_engine
                    .apply_mappers(&all_mappers, &context, TokenType::IdToken)?;
            Some(id_mapper_output.claims)
        } else {
            None
        };

        Ok(AssembledClaims {
            access_claims,
            id_mapper_claims,
            effective_scopes: applicable_scopes.into_iter().cloned().collect(),
            effective_mappers: all_mappers,
        })
    }

    /// Build the ID-token claims from already-assembled access-token claims plus the ID-token
    /// mapper output. `at_hash` is passed in because it depends on the *signed* access token
    /// (so it is `None` for previews that never sign a token).
    fn build_id_token_claims(
        access_claims: &JwtClaim,
        id_mapper_claims: HashMap<String, serde_json::Value>,
        at_hash: Option<String>,
        nonce: Option<String>,
        id_token_lifetime: i64,
    ) -> IdTokenClaims {
        let iat = Utc::now().timestamp();
        // Identity claims (preferred_username, email, email_verified) are injected into
        // `additional_claims` by the protocol mappers attached to the `profile`/`email`
        // scopes. The dedicated struct fields are intentionally left `None` to avoid
        // duplicate keys in the serialised JWT payload.
        IdTokenClaims {
            iss: access_claims.iss.clone(),
            aud: access_claims.azp.clone(),
            azp: Some(access_claims.azp.clone()),
            auth_time: None,
            acr: None,
            amr: None,
            email: None,
            email_verified: None,
            exp: iat + id_token_lifetime,
            iat,
            jti: Uuid::new_v4(),
            // OIDC `sid`, mirrored from the access token so RP-initiated logout and
            // back-channel logout can identify the session.
            sid: access_claims.sid.map(|sid| sid.to_string()),
            at_hash,
            nonce,
            preferred_username: None,
            sub: access_claims.sub,
            typ: ClaimsTyp::Id,
            additional_claims: id_mapper_claims,
        }
    }

    /// Compute the token claims a user would receive from this client for the given scopes,
    /// **without signing or persisting anything**. Powers the "Evaluate" client-scopes preview.
    /// Authorization and realm/client resolution are the caller's responsibility.
    pub async fn evaluate_client_scopes(
        &self,
        input: EvaluateClientScopesInput,
    ) -> Result<EvaluateClientScopesResult, CoreError> {
        let user = self
            .user_repository
            .get_by_id(input.user_id)
            .await?
            .in_realm(&input.realm)?
            .into_inner();
        let lifetimes = self
            .resolve_token_lifetimes_of(&input.realm, input.client_uuid)
            .await?;
        let client_scopes = self
            .scope_mapping_repository
            .get_scope_set(input.client_uuid)
            .await?;

        let gen_input = GenerateTokenInput {
            base_url: input.base_url,
            realm: input.realm,
            user_id: user.id,
            username: user.username.clone(),
            firstname: user.firstname.clone().unwrap_or_default(),
            lastname: user.lastname.clone().unwrap_or_default(),
            email_verified: user.email_verified,
            client_id: input.client_id,
            client_uuid: input.client_uuid,
            email: user.email.clone().unwrap_or_default(),
            scope: input.scope,
            access_token_lifetime: lifetimes.access_token,
            refresh_token_lifetime: lifetimes.refresh_token,
            id_token_lifetime: lifetimes.id_token,
            nonce: None,
            // Preview only — nothing is signed or persisted, so there is no session.
            session_id: None,
            auth_time: None,
            authentication: None,
            resource: None,
            confirmation: None,
        };

        // Effective role scope mappings: the user's directly-assigned roles plus roles inherited
        // from their effective (recursive) group memberships — matching what tokens carry.
        let mut user_roles = self
            .user_role_repository
            .get_user_roles(user.id)
            .await
            .unwrap_or_default();

        let assembled = self
            .assemble_token_claims(&client_scopes, &user_roles, &gen_input, None)
            .await?;

        let group_role_ids = self
            .group_token_repository
            .list_effective_role_ids_for_user(user.id)
            .await
            .unwrap_or_default();
        if !group_role_ids.is_empty() {
            let group_roles = self
                .user_role_repository
                .get_roles_by_ids(group_role_ids)
                .await
                .unwrap_or_default();
            user_roles.extend(group_roles);
        }
        let mut realm_roles = Vec::new();
        let mut client_roles: HashMap<String, Vec<String>> = HashMap::new();
        for role in &user_roles {
            match &role.client {
                Some(client) => client_roles
                    .entry(client.client_id.clone())
                    .or_default()
                    .push(role.name.clone()),
                None => realm_roles.push(role.name.clone()),
            }
        }
        realm_roles.sort();
        realm_roles.dedup();
        for roles in client_roles.values_mut() {
            roles.sort();
            roles.dedup();
        }

        let access_token = serde_json::to_value(&assembled.access_claims)
            .map_err(|_| CoreError::InternalServerError)?;

        let sub = assembled.access_claims.sub.to_string();
        let (id_token, userinfo) = match assembled.id_mapper_claims {
            Some(id_mapper_claims) => {
                // No signed access token in a preview → no `at_hash`.
                let id_claims = Self::build_id_token_claims(
                    &assembled.access_claims,
                    id_mapper_claims.clone(),
                    None,
                    None,
                    gen_input.id_token_lifetime,
                );
                let id_token =
                    serde_json::to_value(&id_claims).map_err(|_| CoreError::InternalServerError)?;

                // OIDC userinfo carries at least `sub` plus the ID-token mapper claims.
                let mut userinfo: serde_json::Map<String, serde_json::Value> =
                    id_mapper_claims.into_iter().collect();
                userinfo.insert("sub".to_string(), serde_json::Value::String(sub));
                (Some(id_token), serde_json::Value::Object(userinfo))
            }
            None => {
                let mut userinfo = serde_json::Map::new();
                userinfo.insert("sub".to_string(), serde_json::Value::String(sub));
                (None, serde_json::Value::Object(userinfo))
            }
        };

        let effective_scopes = assembled
            .effective_scopes
            .into_iter()
            .map(|s| EvaluatedScope {
                name: s.name,
                protocol: s.protocol,
                default_scope_type: format!("{:?}", s.default_scope_type),
            })
            .collect();

        let effective_mappers = assembled
            .effective_mappers
            .into_iter()
            .map(|m| EvaluatedMapper {
                name: m.name,
                mapper_type: m.mapper_type,
                config: m.config,
            })
            .collect();

        Ok(EvaluateClientScopesResult {
            effective_scopes,
            effective_mappers,
            effective_roles: EvaluatedRoles {
                realm_roles,
                client_roles,
            },
            access_token,
            id_token,
            userinfo,
        })
    }

    async fn record_login_failure(&self, realm_id: RealmId, user_id: Option<Uuid>, reason: &str) {
        let event = match user_id {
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
        };

        let _ = self
            .security_event_repository
            .store_event(event.with_details(serde_json::json!({ "reason": reason })))
            .await
            .inspect_err(|e| {
                warn!(
                    reason,
                    error = ?e,
                    "Failed to record a login failure in the audit log"
                )
            });
    }

    async fn enforce_maintenance_mode(
        &self,
        realm_id: RealmId,
        client: &Client,
        user_id: Uuid,
        username: &str,
    ) -> Result<(), CoreError> {
        if !client.maintenance_enabled {
            return Ok(());
        }

        let user_roles = self
            .user_role_repository
            .get_user_roles(user_id)
            .await
            .map_err(|_| CoreError::InternalServerError)?;
        let role_ids: Vec<Uuid> = user_roles.iter().map(|r| r.id).collect();

        let allowed_user_ids = self
            .maintenance_whitelist_repository
            .get_whitelisted_user_ids(client.id)
            .await?;
        let allowed_role_ids = self
            .maintenance_whitelist_repository
            .get_whitelisted_role_ids(client.id)
            .await?;
        let realm_allowed_user_ids = self
            .realm_maintenance_whitelist_repository
            .get_whitelisted_user_ids(realm_id)
            .await?;
        let realm_allowed_role_ids = self
            .realm_maintenance_whitelist_repository
            .get_whitelisted_role_ids(realm_id)
            .await?;

        let is_allowed = allowed_user_ids.contains(&user_id)
            || role_ids.iter().any(|r| allowed_role_ids.contains(r))
            || realm_allowed_user_ids.contains(&user_id)
            || role_ids.iter().any(|r| realm_allowed_role_ids.contains(r));

        if is_allowed {
            return Ok(());
        }

        warn!(
            "User {} denied access to client {} (maintenance mode)",
            username, client.name
        );

        Err(Self::maintenance_denial(client))
    }

    fn maintenance_denial(client: &Client) -> CoreError {
        let reason = client
            .maintenance_reason
            .clone()
            .unwrap_or_else(|| "This service is currently under maintenance".to_string());

        CoreError::ClientUnderMaintenance(reason)
    }

    fn refuse_registration_in_maintenance(client: &Client) -> Result<(), CoreError> {
        if !client.maintenance_enabled {
            return Ok(());
        }

        warn!(
            "Registration refused for client {} (maintenance mode)",
            client.name
        );

        Err(Self::maintenance_denial(client))
    }

    /// The SSO session an authorization code was minted against, if any.
    ///
    /// A code bound to a session may only be exchanged while that session is
    /// alive: present, in the realm, not expired, and still carrying its SSO
    /// secret, which revocation clears first. Falling back to a fresh session
    /// here would let a code issued before a revocation mint tokens the
    /// revocation never saw. Only an unbound code (`Ok(None)`) opens one.
    async fn revoke_tokens_of_a_replayed_code(
        &self,
        auth_session: &AuthSession,
    ) -> Result<(), CoreError> {
        let Some(session_id) = auth_session.user_session_id else {
            return Ok(());
        };

        let refresh = self
            .refresh_token_repository
            .revoke_by_session_id(session_id)
            .await;
        let access = self
            .access_token_repository
            .revoke_by_session_id(session_id)
            .await;

        if refresh.is_err() || access.is_err() {
            error!(
                session_id = %session_id,
                refresh = ?refresh,
                access = ?access,
                "Failed to revoke the tokens issued from a replayed authorization code"
            );
            return Err(CoreError::InternalServerError);
        }

        warn!(
            session_id = %session_id,
            "Revoked the tokens issued from a replayed authorization code"
        );
        Ok(())
    }

    async fn bound_session_for_exchange(
        &self,
        auth_session: &AuthSession,
        scope: &RealmScope,
    ) -> Result<Option<UserSession>, CoreError> {
        let Some(session_id) = auth_session.user_session_id else {
            return Ok(None);
        };

        match find_live_bound_session(self.user_session_repository.as_ref(), session_id, scope)
            .await
        {
            Some(session) => Ok(Some(session)),
            None => {
                warn!(
                    session_id = %session_id,
                    "Refusing an authorization code: its SSO session is gone, expired or revoked"
                );
                Err(CoreError::InvalidAuthorizationCode)
            }
        }
    }

    /// Open the SSO session a login is bound to. See [`open_user_session`].
    async fn create_user_session(
        &self,
        user_id: Uuid,
        realm_id: RealmId,
        session_lifetime_seconds: i64,
        persistent: bool,
        factors: &[FactorUse],
    ) -> Result<(UserSession, String), CoreError> {
        open_user_session(
            self.user_session_repository.as_ref(),
            self.security_event_repository.as_ref(),
            user_id,
            realm_id,
            session_lifetime_seconds,
            persistent,
            &SessionOrigin::default(),
            factors,
        )
        .await
    }

    async fn revoke_session_cascade(
        &self,
        session: &Scoped<UserSession>,
        realm_id: RealmId,
        user_id: Uuid,
    ) -> Result<(), CoreError> {
        let session_id = session.get().id;

        let (access_revoked, refresh_revoked) = revoke_session_and_its_tokens(
            self.user_session_repository.as_ref(),
            self.access_token_repository.as_ref(),
            self.refresh_token_repository.as_ref(),
            session,
        )
        .await?;

        info!(
            session_id = %session_id,
            access_revoked,
            refresh_revoked,
            "Revoked a session and every token minted against it"
        );

        self.security_event_repository
            .store_event(
                SecurityEvent::new(
                    realm_id,
                    SecurityEventType::SessionRevoked,
                    EventStatus::Success,
                    user_id,
                )
                .with_target("session".to_string(), session_id, None),
            )
            .await
            .map_err(|err| warn!("Failed to store SessionRevoked security event: {}", err))
            .ok();

        Ok(())
    }

    async fn sign_access_token(
        &self,
        client_scopes: &ClientScopeSet,
        user_roles: &[Role],
        input: &GenerateTokenInput,
        id_token: IdTokenIssuance,
        membership: Option<&TokenGroupMembership>,
    ) -> Result<SignedAccessToken, CoreError> {
        let key = self
            .keystore_repository
            .get_or_generate_key(input.realm.id())
            .instrument(info_span!("auth.create_jwt.key"))
            .await
            .map_err(|_| CoreError::InternalServerError)?;

        let AssembledClaims {
            access_claims: mut claims,
            id_mapper_claims,
            ..
        } = self
            .assemble_token_claims(client_scopes, user_roles, input, membership)
            .instrument(info_span!("auth.create_jwt.claims"))
            .await?;

        // Bind the token pair to the SSO session so introspection and refresh can
        // check it is still alive. Absent for flows that establish no session.
        claims.sid = input.session_id;

        if let Some(authentication) = &input.authentication {
            claims.additional_claims.remove("amr");
            claims.additional_claims.insert(
                "acr".to_string(),
                serde_json::Value::String(authentication.acr.clone()),
            );
            if !authentication.amr.is_empty() {
                claims
                    .additional_claims
                    .insert("amr".to_string(), serde_json::json!(authentication.amr));
            }
        }

        let jwt = encode_token_with_key(&claims, claims.exp.unwrap_or(0), &key)
            .instrument(info_span!("auth.create_jwt.sign_access"))
            .await
            .map_err(|e| {
                warn!("Failed to generate JWT: {:?}", e);
                e
            })?;

        let id_token = match (id_token, id_mapper_claims) {
            (IdTokenIssuance::FollowScope, Some(id_mapper_claims)) => {
                // at_hash = base64url(left-half of SHA-256(access_token))
                let digest = Sha256::digest(jwt.token.as_bytes());
                let at_hash = Some(BASE64_URL_SAFE_NO_PAD.encode(&digest[..digest.len() / 2]));
                let mut id_claims = Self::build_id_token_claims(
                    &claims,
                    id_mapper_claims,
                    at_hash,
                    input.nonce.clone(),
                    input.id_token_lifetime,
                );
                id_claims.auth_time = input.auth_time;
                if let Some(authentication) = &input.authentication {
                    id_claims.additional_claims.remove("acr");
                    id_claims.additional_claims.remove("amr");
                    id_claims.acr = Some(authentication.acr.clone());
                    id_claims.amr = (!authentication.amr.is_empty()).then(|| {
                        authentication
                            .amr
                            .iter()
                            .map(|amr| amr.to_string())
                            .collect()
                    });
                }
                Some(
                    encode_token_with_key(&id_claims, id_claims.exp, &key)
                        .instrument(info_span!("auth.create_jwt.sign_id"))
                        .await?,
                )
            }
            _ => None,
        };

        Ok(SignedAccessToken {
            key,
            claims,
            jwt,
            id_token,
        })
    }

    async fn record_participant(
        &self,
        claims: &JwtClaim,
        realm_id: RealmId,
    ) -> Result<(), CoreError> {
        let Some(session_id) = claims.sid else {
            return Ok(());
        };

        self.access_token_repository
            .record_session_participant(
                realm_id,
                session_id,
                claims.azp.clone(),
                claims.iss.clone(),
            )
            .await
            .map_err(|_| CoreError::InternalServerError)
    }

    async fn create_access_token(
        &self,
        client_scopes: &ClientScopeSet,
        user_roles: &[Role],
        input: GenerateTokenInput,
        id_token: IdTokenIssuance,
        membership: &TokenGroupMembership,
    ) -> Result<(Jwt, Option<Jwt>), CoreError> {
        let signed = self
            .sign_access_token(
                client_scopes,
                user_roles,
                &input,
                id_token,
                Some(membership),
            )
            .await?;
        // Not persisted: a client_credentials token has no session, so nothing could
        // revoke it by session. Revoking one by hash records it on demand.
        Ok((signed.jwt, signed.id_token))
    }

    async fn create_jwt(
        &self,
        client_scopes: &ClientScopeSet,
        user_roles: &[Role],
        input: GenerateTokenInput,
    ) -> Result<(Jwt, Jwt, Option<Jwt>), CoreError> {
        let plan = RefreshPlan::new(self.refresh_token_format, input.refresh_token_lifetime)?;

        self.mint_token_set(client_scopes, user_roles, input, plan, RefreshRow::Insert)
            .await
    }

    async fn mint_token_set(
        &self,
        client_scopes: &ClientScopeSet,
        user_roles: &[Role],
        input: GenerateTokenInput,
        plan: RefreshPlan,
        refresh_row: RefreshRow,
    ) -> Result<(Jwt, Jwt, Option<Jwt>), CoreError> {
        let signed = self
            .sign_access_token(
                client_scopes,
                user_roles,
                &input,
                IdTokenIssuance::FollowScope,
                None,
            )
            .await?;

        let refresh_token = match plan.opaque_token() {
            Some(token) => token,
            None => {
                let claims = plan.claims(&signed.claims, input.session_id);
                encode_token_with_key(&claims, claims.exp.unwrap_or(0), &signed.key)
                    .instrument(info_span!("auth.create_jwt.sign_refresh"))
                    .await?
            }
        };

        match refresh_row {
            RefreshRow::AlreadyStored => {}
            RefreshRow::Insert => {
                let persist_access = self.record_participant(&signed.claims, input.realm.id());
                let refresh_token_expires_at = Utc
                    .timestamp_opt(refresh_token.expires_at, 0)
                    .single()
                    .ok_or(CoreError::InternalServerError)?;
                let persist_refresh = async {
                    self.refresh_token_repository
                        .create(
                            plan.jti,
                            input.user_id,
                            Some(refresh_token_expires_at),
                            input.session_id,
                            input.resource.clone(),
                            plan.hash(),
                            Some(input.client_id.clone()),
                            signed.claims.scope.clone(),
                            bound_thumbprint(input.confirmation.as_ref()),
                        )
                        .await
                        .map_err(|_| CoreError::InternalServerError)
                };
                async { tokio::try_join!(persist_access, persist_refresh) }
                    .instrument(info_span!("auth.create_jwt.persist"))
                    .await?;
            }
        }

        Ok((signed.jwt, refresh_token, signed.id_token))
    }

    /// Verify a token this realm signed, for the RFC 8693 exchange. See
    /// [`Self::verify_token`].
    pub(crate) async fn verify_subject_token(
        &self,
        token: String,
        realm_id: RealmId,
    ) -> Result<JwtClaim, CoreError> {
        self.verify_token(token, realm_id).await
    }

    /// The claims `client`'s protocol mappers produce for `user`, restricted
    /// to the scopes `scope` names, for the RFC 8693 exchange. Only the mapped
    /// claims come back: the exchange keeps the subject token's `iss`, `sub`,
    /// `sid` and lifetime, so nothing else of the assembled token is used.
    pub(crate) async fn exchange_mapped_claims(
        &self,
        realm: &RealmScope,
        user: &User,
        client: &Client,
        scope: Option<String>,
    ) -> Result<HashMap<String, serde_json::Value>, CoreError> {
        let input = GenerateTokenInput {
            // Only feeds `iss`, which the exchange discards.
            base_url: String::new(),
            realm: realm.clone(),
            user_id: user.id,
            username: user.username.clone(),
            firstname: user.firstname.clone().unwrap_or_default(),
            lastname: user.lastname.clone().unwrap_or_default(),
            email_verified: user.email_verified,
            client_id: client.client_id.clone(),
            client_uuid: client.id,
            email: user.email.clone().unwrap_or_default(),
            scope,
            access_token_lifetime: 0,
            refresh_token_lifetime: 0,
            id_token_lifetime: 0,
            nonce: None,
            session_id: None,
            auth_time: None,
            authentication: None,
            resource: None,
            confirmation: None,
        };

        let client_scopes = self
            .scope_mapping_repository
            .get_scope_set(client.id)
            .await?;
        let user_roles = self
            .user_role_repository
            .get_user_roles(user.id)
            .await
            .unwrap_or_default();
        let assembled = self
            .assemble_token_claims_for(&client_scopes, &user_roles, &input, true, None)
            .await?;
        Ok(assembled.access_claims.additional_claims)
    }

    /// Sign `claims` as a lone access token (no refresh or ID token), recording
    /// its client as a participant of the session it is bound to. The token itself
    /// is not stored: revoking it by hash records it on demand.
    pub(crate) async fn issue_access_token(
        &self,
        realm_id: RealmId,
        claims: JwtClaim,
    ) -> Result<Jwt, CoreError> {
        let jwt_key_pair = self
            .keystore_repository
            .get_or_generate_key(realm_id)
            .await
            .map_err(|_| CoreError::InternalServerError)?;

        let jwt = encode_token_with_key(&claims, claims.exp.unwrap_or(0), &jwt_key_pair).await?;

        self.record_participant(&claims, realm_id).await?;

        Ok(jwt)
    }

    /// Validate that `session_id` names a live SSO session in `realm_id` owned
    /// by `user_id`, returning its expiration timestamp.
    pub(crate) async fn verify_active_session(
        &self,
        realm_id: RealmId,
        session_id: Uuid,
        user_id: Uuid,
    ) -> Result<DateTime<Utc>, CoreError> {
        let session = self
            .ensure_session_binding(Some(session_id), realm_id)
            .await?
            .ok_or(CoreError::SessionRevoked)?;

        if session.user_id != user_id {
            warn!(
                session_id = %session_id,
                session_user_id = %session.user_id,
                subject_user_id = %user_id,
                "Rejecting token: the session it names belongs to another user"
            );
            return Err(CoreError::SessionRevoked);
        }

        if session.expires_at <= Utc::now() || session.sso_token_hash.is_none() {
            return Err(CoreError::SessionRevoked);
        }

        Ok(session.expires_at)
    }

    /// Issue and persist a session-bound refresh token for an RFC 8693 token
    /// exchange. Its lifetime is capped by the live SSO session (not by the
    /// short-lived subject access token) so it outlives the caller's access
    /// token while still being cut off when the session ends.
    pub(crate) async fn issue_exchanged_refresh_token(
        &self,
        realm_id: RealmId,
        claims: JwtClaim,
        session_id: Uuid,
        lifetime: i64,
        exchange_context: RefreshTokenExchangeContext,
    ) -> Result<Jwt, CoreError> {
        let session_expires_at = self
            .verify_active_session(realm_id, session_id, claims.sub)
            .await?;

        let now = Utc::now();
        let requested_expires_at =
            now + Duration::try_seconds(lifetime).ok_or(CoreError::InternalServerError)?;
        let effective_expires_at = requested_expires_at.min(session_expires_at);
        if effective_expires_at <= now {
            return Err(CoreError::SessionRevoked);
        }

        let effective_lifetime = (effective_expires_at.timestamp() - now.timestamp()).max(1);
        let plan = RefreshPlan::with_expiry_exchanged(
            self.refresh_token_format,
            effective_expires_at,
            effective_lifetime,
        );

        let refresh_token = match plan.opaque_token() {
            Some(token) => token,
            None => {
                let jwt_key_pair = self
                    .keystore_repository
                    .get_or_generate_key(realm_id)
                    .await
                    .map_err(|_| CoreError::InternalServerError)?;
                let refresh_claims = plan.exchanged_claims(&claims, Some(session_id));
                encode_token_with_key(
                    &refresh_claims,
                    effective_expires_at.timestamp(),
                    &jwt_key_pair,
                )
                .await?
            }
        };

        self.refresh_token_repository
            .create_exchanged(NewExchangedRefreshToken {
                jti: plan.jti,
                user_id: claims.sub,
                expires_at: effective_expires_at,
                session_id,
                token_hash: plan.hash(),
                client_id: claims.azp,
                scope: claims.scope,
                certificate_thumbprint: bound_thumbprint(claims.cnf.as_ref()),
                exchange_context,
            })
            .await
            .map_err(|_| CoreError::InternalServerError)?;

        Ok(refresh_token)
    }

    /// The live session a token names, if it names one.
    async fn ensure_session_binding(
        &self,
        claimed_sid: Option<Uuid>,
        realm_id: RealmId,
    ) -> Result<Option<UserSession>, CoreError> {
        let session = match claimed_sid {
            Some(sid) => self
                .user_session_repository
                .find_by_id(sid)
                .await
                .map_err(|e| {
                    warn!(session_id = %sid, error = ?e, "Failed to load the session backing a token");
                    CoreError::InternalServerError
                })?
                .map(Unscoped::across_realms),
            None => None,
        };

        validate_session_binding(claimed_sid, session.as_ref(), realm_id, Utc::now())?;

        Ok(session)
    }

    #[instrument(skip(self, token))]
    async fn verify_token(&self, token: String, realm_id: RealmId) -> Result<JwtClaim, CoreError> {
        self.verify_token_and_session(token, realm_id)
            .await
            .map(|(claims, _)| claims)
    }

    /// [`Self::verify_token`], also handing back the session the token names.
    async fn verify_token_and_session(
        &self,
        token: String,
        realm_id: RealmId,
    ) -> Result<(JwtClaim, Option<UserSession>), CoreError> {
        let mut validation = Validation::new(jsonwebtoken::Algorithm::RS256);

        let kid = jsonwebtoken::decode_header(&token)
            .map_err(|e| CoreError::TokenValidationError(format!("{:?}: {}", e.kind(), e)))?
            .kid;
        let key_set = self
            .keystore_repository
            .get_key_set(realm_id)
            .await
            .map_err(|_| CoreError::InternalServerError)?;
        let jwt_key_pair = key_set
            .verification_key(kid.as_deref(), Utc::now())
            .ok_or_else(|| CoreError::TokenValidationError("unknown signing key".to_string()))?;

        validation.validate_aud = false;
        let token_data =
            jsonwebtoken::decode::<JwtClaim>(&token, &jwt_key_pair.decoding_key, &validation)
                .map_err(|e| CoreError::TokenValidationError(format!("{:?}: {}", e.kind(), e)))?;

        let current_time = Utc::now().timestamp();

        if let Some(exp) = token_data.claims.exp
            && exp < current_time
        {
            return Err(CoreError::ExpiredToken);
        }

        let session = self
            .ensure_session_binding(token_data.claims.sid, realm_id)
            .await?;

        // Enforce immediate revocation: of this token, or of all the user's tokens.
        if token_data.claims.typ == ClaimsTyp::Bearer {
            let token_hash = hex::encode(Sha256::digest(token.as_bytes()));
            if self
                .access_token_repository
                .is_revoked(
                    token_hash,
                    token_data.claims.sub,
                    token_data.claims.sid,
                    token_data.claims.iat,
                )
                .await
                .map_err(|_| CoreError::InternalServerError)?
            {
                return Err(CoreError::InvalidToken);
            }
        }

        Ok((token_data.claims, session))
    }

    async fn refuse_login_identifier_collision(
        &self,
        realm: &crate::domain::realm::entities::Realm,
        username: &str,
        email: &str,
    ) -> Result<(), CoreError> {
        let aliases = realm
            .settings
            .as_ref()
            .map(|settings| settings.login_aliases.clone())
            .unwrap_or_default();

        if aliases.as_slice().len() < 2 {
            return Ok(());
        }

        if self
            .user_repository
            .get_by_email(username, realm.id)
            .await?
            .is_some()
        {
            return Err(CoreError::UsernameAlreadyExists);
        }

        if self
            .user_repository
            .find_by_username(email.to_string(), realm.id)
            .await?
            .is_some()
        {
            return Err(CoreError::EmailAlreadyExists);
        }

        Ok(())
    }

    /// `login` is the authorization request the step would complete: a level
    /// it asked for and its factors do not reach yet holds the user to MFA.
    async fn resolve_pending_auth_step(
        &self,
        user: &User,
        scope: &RealmScope,
        login: Option<&AuthSession>,
    ) -> Result<LoginStanding, CoreError> {
        let credentials = self
            .credential_repository
            .get_credentials_by_user_id(user.id)
            .await
            .map_err(|_| CoreError::GetUserCredentialsError)?;

        let user_roles = self
            .user_role_repository
            .get_user_roles(user.id)
            .await
            .map_err(|_| CoreError::InternalServerError)?;

        let realm_settings = self.realm_settings_of(scope).await.ok();
        let requested_level = login.and_then(|login| {
            let default_map = AcrLoaMap::default();
            let map = realm_settings
                .as_deref()
                .map_or(&default_map, |settings| &settings.acr_loa_map);
            login.level_still_owed(user.id, map)
        });

        let has_otp_credential = credentials
            .iter()
            .any(|credential| matches!(credential.credential_type, CredentialType::Otp));

        let pending_step = mfa_policy::pending_auth_step(
            &user.required_actions,
            realm_settings.as_deref(),
            &user_roles,
            has_otp_credential,
            credentials.iter().any(|credential| credential.temporary),
            requested_level,
        );

        Ok(LoginStanding {
            pending_step,
            roles: user_roles,
            has_otp_credential,
        })
    }

    async fn verify_refresh_token(
        &self,
        token: String,
        realm_id: RealmId,
    ) -> Result<
        (
            JwtClaim,
            crate::domain::jwt::entities::RefreshToken,
            Option<UserSession>,
        ),
        CoreError,
    > {
        let (claims, session) = self.verify_token_and_session(token, realm_id).await?;

        let refresh_token = self
            .refresh_token_repository
            .get_by_jti(claims.jti)
            .await
            .map_err(|error| match error {
                JwtError::InvalidToken | JwtError::ExpiredToken => CoreError::InvalidRefreshToken,
                _ => CoreError::InternalServerError,
            })?;

        if let Some(expires_at) = refresh_token.expires_at
            && expires_at < chrono::Utc::now()
        {
            return Err(CoreError::ExpiredToken);
        }

        Ok((claims, refresh_token, session))
    }

    /// Resolve the final scope string for a given client and requested scope.
    ///
    /// Rules:
    /// - Client's default scopes are always included.
    /// - Client's optional scopes are included only when explicitly requested.
    /// - Standard OIDC scopes (openid, profile, email, etc.) are always permitted.
    /// - Any requested scope not in the above sets returns `CoreError::InvalidScope`.
    /// - Falls back to `profile email` defaults when the client has no configured scopes.
    pub(crate) async fn resolve_scopes_for_client(
        &self,
        client_uuid: Uuid,
        requested_scope: Option<String>,
    ) -> Result<String, CoreError> {
        let (scope, _) = self
            .resolve_client_scopes(client_uuid, requested_scope.as_deref())
            .await?;

        Ok(scope)
    }

    async fn resolve_client_scopes(
        &self,
        client_uuid: Uuid,
        requested_scope: Option<&str>,
    ) -> Result<(String, ClientScopeSet), CoreError> {
        let client_scopes = self
            .scope_mapping_repository
            .get_scope_set(client_uuid)
            .await?;
        let scope = resolve_requested_scope(&client_scopes, requested_scope)?;

        Ok((scope, client_scopes))
    }

    async fn narrow_scope_by_consent_decision(
        &self,
        realm_id: RealmId,
        user_id: Uuid,
        client: &Client,
        scope: String,
    ) -> Result<String, CoreError> {
        if !client.consent_is_required() {
            return Ok(scope);
        }

        let client_id = client.id;

        let optional_scopes = self
            .scope_mapping_repository
            .get_optional_scopes(client_id)
            .await
            .unwrap_or_default();

        if optional_scopes.is_empty() {
            return Ok(scope);
        }

        let optional_names: HashSet<&str> =
            optional_scopes.iter().map(|s| s.name.as_str()).collect();

        let decision = self
            .consent_service
            .find_decision(realm_id, user_id, client_id)
            .await?;

        let live_granted: HashSet<&str> = decision
            .as_ref()
            .filter(|decision| decision.is_live(Utc::now()))
            .map(|decision| decision.granted_scopes.iter().map(String::as_str).collect())
            .unwrap_or_default();

        Ok(narrow_scope_to_consented(
            &scope,
            &optional_names,
            &live_granted,
        ))
    }

    fn verify_pkce(
        code_verifier: &str,
        code_challenge: &str,
        method: &CodeChallengeMethod,
    ) -> bool {
        pkce_verify(code_verifier, code_challenge, method)
    }

    fn validate_code_verifier(verifier: &str) -> bool {
        pkce_validate_verifier(verifier)
    }

    async fn authorization_code(&self, params: GrantTypeParams) -> Result<JwtToken, CoreError> {
        let code = params.code.ok_or(CoreError::InternalServerError)?;
        let step_start = Utc::now();

        // Authenticate the caller before touching the code, so an unauthenticated
        // request can never reach the code lookup at all.
        let client = params.client;

        // The code itself is a secret: never log it, since log exposure is one of
        // the ways it gets into an attacker's hands in the first place.
        let scoped_session = self
            .auth_session_repository
            .get_by_code(code.clone())
            .await
            .map_err(|e| {
                warn!(client_id = %params.client_id, error = ?e, "Auth session lookup failed");

                CoreError::MissingAuthorizationCode
            })?
            .ok_or(CoreError::InvalidAuthorizationCode)?
            .in_realm(&params.realm)
            .map_err(|_| CoreError::InvalidAuthorizationCode)?;
        let auth_session = scoped_session.get();

        if auth_session.authenticated {
            warn!(
                client_id = %params.client_id,
                "Authorization code has already been used"
            );
            self.revoke_tokens_of_a_replayed_code(auth_session).await?;
            return Err(CoreError::InvalidAuthorizationCode);
        }

        validate_authorization_code_request(
            auth_session,
            &client,
            params.realm.id(),
            params.redirect_uri.as_deref(),
            params.client_proof,
            Utc::now(),
        )?;

        let realm_settings = self.realm_settings_of(&params.realm).await?;
        let resource = effective_code_resource(
            auth_session.resource.as_deref(),
            params.resource.as_deref(),
            &realm_settings.allowed_resources,
        )?;

        // PKCE verification (RFC 7636 §4.6).
        match (
            &auth_session.code_challenge,
            &auth_session.code_challenge_method,
        ) {
            (Some(challenge), method) => {
                let verifier = params
                    .code_verifier
                    .as_deref()
                    .ok_or(CoreError::CodeVerifierMissing)?;

                if !Self::validate_code_verifier(verifier) {
                    return Err(CoreError::InvalidCodeVerifier);
                }

                let method = method.as_ref().unwrap_or(&CodeChallengeMethod::Plain);
                if !Self::verify_pkce(verifier, challenge, method) {
                    warn!(client_id = %params.client_id, "PKCE verification failed");
                    return Err(CoreError::InvalidCodeVerifier);
                }
            }
            (None, _) if params.code_verifier.is_some() => {
                warn!(client_id = %params.client_id, "Refused a code_verifier for a code issued without PKCE");
                return Err(CoreError::CodeVerifierWithoutChallenge);
            }
            (None, _) => {}
        }

        let claimed = self
            .auth_session_repository
            .claim_code(&scoped_session)
            .await
            .map_err(|e| {
                warn!("Failed to claim an authorization code: {:?}", e);
                CoreError::InternalServerError
            })?;
        if !claimed {
            warn!(
                client_id = %params.client_id,
                "Authorization code was redeemed by a concurrent request"
            );
            self.revoke_tokens_of_a_replayed_code(auth_session).await?;
            return Err(CoreError::InvalidAuthorizationCode);
        }

        let flow_id = auth_session.compass_flow_id.map(FlowId);
        let user_id = auth_session.user_id.ok_or(CoreError::NotFound)?;
        let user = self
            .user_repository
            .get_by_id(user_id)
            .await?
            .in_realm(&params.realm)
            .map_err(|_| CoreError::InvalidAuthorizationCode)?
            .into_inner();

        if !user.enabled {
            warn!(user_id = %user.id, "Refused a code exchange: the account is disabled");
            return Err(CoreError::UserDisabled);
        }

        let LoginStanding {
            pending_step,
            roles: user_roles,
            has_otp_credential,
        } = self
            .resolve_pending_auth_step(&user, &params.realm, None)
            .await?;

        if let Err(error) = refuse_token_issuance_when_actions_pending(pending_step.as_ref()) {
            warn!(
                user_id = %user_id,
                client_id = %params.client_id,
                step = ?pending_step,
                "Refusing an authorization code: the account still owes a required action"
            );
            return Err(error);
        }

        let (final_scope, client_scopes) = self
            .resolve_client_scopes(auth_session.client_id, auth_session.scope.as_deref())
            .await?;

        let final_scope = self
            .narrow_scope_by_consent_decision(params.realm.id(), user_id, &client, final_scope)
            .await?;

        info!("Final scope for authorization code grant: {}", final_scope);

        let lifetimes = TokenLifetimes::resolve(&realm_settings, &client);

        // The SSO session backing this login. Every token minted below carries its
        // id as `sid`, which is what lets revocation take effect on introspection
        // and refresh.
        let bound_session = self
            .bound_session_for_exchange(auth_session, &params.realm)
            .await?;
        let is_bound = bound_session.is_some();

        let login_level = match &bound_session {
            Some(session) => LevelOfAssurance::of(&session.authentication_factors),
            None => LevelOfAssurance::of(&auth_session.factors_of(user.id)),
        };
        if mfa_policy::session_lacks_second_factor(has_otp_credential, login_level) {
            warn!(
                user_id = %user_id,
                client_id = %params.client_id,
                "Refused a code exchange: the login holds no second factor of an account that has one"
            );
            return Err(CoreError::InvalidAuthorizationCode);
        }
        let user_session = match bound_session {
            Some(session) => session,
            None => {
                self.create_user_session(
                    user.id,
                    params.realm.id(),
                    lifetimes.refresh_token,
                    false,
                    &auth_session.factors_of(user.id),
                )
                .await?
                .0
            }
        };

        // An essential `acr` is met or the request fails (OIDC Core 5.5.1.1):
        // the session may have re-authenticated with fewer factors since.
        if auth_session.acr_essential
            && !auth_session.acr_request().is_satisfied_by(
                &realm_settings.acr_loa_map,
                LevelOfAssurance::of(&user_session.authentication_factors),
            )
        {
            warn!(
                user_id = %user_id,
                session_id = %user_session.id,
                "Refused a code exchange: the session no longer meets the essential acr"
            );
            return Err(CoreError::InvalidAuthorizationCode);
        }

        let (jwt, refresh_token, id_token) = self
            .create_jwt(
                &client_scopes,
                &user_roles,
                GenerateTokenInput {
                    base_url: params.base_url,
                    client_id: params.client_id.clone(),
                    client_uuid: auth_session.client_id,
                    email: user.email.clone().unwrap_or_default(),
                    email_verified: user.email_verified,
                    firstname: user.firstname.clone().unwrap_or_default(),
                    lastname: user.lastname.clone().unwrap_or_default(),
                    realm: params.realm.clone(),
                    user_id: user.id,
                    username: user.username.clone(),
                    scope: Some(final_scope.clone()),
                    access_token_lifetime: lifetimes.access_token,
                    refresh_token_lifetime: lifetimes.refresh_token,
                    id_token_lifetime: lifetimes.id_token,
                    nonce: auth_session.nonce.clone(),
                    session_id: Some(user_session.id),
                    auth_time: Some(user_session.authenticated_at.timestamp()),
                    authentication: AuthenticationContext::resolve(
                        &user_session.authentication_factors,
                        &realm_settings.acr_loa_map,
                        &auth_session.acr_request(),
                    ),
                    resource,
                    confirmation: params.confirmation,
                },
            )
            .await
            .map_err(|e| {
                warn!("Failed to create JWT for authorization code grant: {:?}", e);
                let duration = (Utc::now() - step_start).num_milliseconds();
                self.flow_recorder.record_step(
                    flow_id.clone(),
                    FlowStepName::TokenExchange,
                    StepOutcome::refused(&e).with_duration(duration),
                );
                self.flow_recorder.complete_flow(
                    flow_id.clone(),
                    FlowStatus::Failure,
                    duration,
                    Some(user_id),
                );
                e
            })?;

        if is_bound {
            revoke_tokens_unless_bound_session_survived(
                self.user_session_repository.as_ref(),
                self.refresh_token_repository.as_ref(),
                self.access_token_repository.as_ref(),
                user_session.id,
                &params.realm,
            )
            .await
            .inspect_err(|e| {
                let duration = (Utc::now() - step_start).num_milliseconds();
                self.flow_recorder.record_step(
                    flow_id.clone(),
                    FlowStepName::TokenExchange,
                    StepOutcome::refused(e).with_duration(duration),
                );
                self.flow_recorder.complete_flow(
                    flow_id.clone(),
                    FlowStatus::Failure,
                    duration,
                    Some(user_id),
                );
            })?;
        }

        let duration = (Utc::now() - step_start).num_milliseconds();
        self.flow_recorder.record_step(
            flow_id.clone(),
            FlowStepName::TokenExchange,
            StepOutcome::success().with_duration(duration),
        );
        self.flow_recorder.complete_flow(
            flow_id.clone(),
            FlowStatus::Success,
            duration,
            Some(user_id),
        );

        let id_token_value = id_token.map(|t| t.token);

        info!(
            "Generated JWT for authorization code grant, user_id: {}, client_id: {}, scope: {}",
            user.id, params.client_id, final_scope
        );

        Ok(JwtToken::new(
            jwt.token,
            "Bearer".to_string(),
            refresh_token.token,
            Self::expires_in_from(jwt.expires_at),
            Self::expires_in_from(refresh_token.expires_at),
            None,
            id_token_value,
        ))
    }

    async fn client_credential(&self, params: GrantTypeParams) -> Result<JwtToken, CoreError> {
        let client = params.client;

        authorize_client(&client, params.client_proof, ClientGrant::ClientCredentials)?;

        let mut id_token = IdTokenIssuance::Withheld;
        if let Some(ref scope_str) = params.scope {
            for scope in scope_str.split_whitespace() {
                if scope == OidcScope::OfflineAccess.as_str() {
                    return Err(CoreError::InvalidScope(
                        "Scope 'offline_access' is not allowed for client credentials grant"
                            .to_string(),
                    ));
                }
                if scope == OidcScope::OpenId.as_str() {
                    id_token = IdTokenIssuance::FollowScope;
                }
            }
        }

        let account = self
            .service_account_cache
            .load(&client.id, || async {
                let (user, user_roles, membership) = tokio::join!(
                    self.user_repository
                        .get_by_client_id(client.id)
                        .instrument(info_span!("auth.client_credentials.service_account")),
                    self.user_role_repository
                        .get_service_account_roles(client.id)
                        .instrument(info_span!("auth.client_credentials.roles")),
                    self.group_token_repository
                        .token_membership_of_service_account(client.id)
                        .instrument(info_span!("auth.client_credentials.membership")),
                );

                let user = user.map_err(|e| match e {
                    CoreError::NotFound => CoreError::ServiceAccountNotFound,
                    _ => CoreError::InternalServerError,
                })?;
                let retention = if user_roles.is_ok() && membership.is_ok() {
                    Retention::Keep
                } else {
                    Retention::Own
                };
                let account = Arc::new(ServiceAccount {
                    user,
                    roles: user_roles.unwrap_or_default(),
                    membership: membership.unwrap_or_default(),
                });

                Ok::<_, CoreError>((account, retention))
            })
            .await?;

        let user = account
            .user
            .clone()
            .in_realm(&params.realm)
            .map_err(|_| CoreError::ServiceAccountNotFound)?
            .into_inner();

        if !user.enabled {
            return Err(CoreError::UnauthorizedClient(
                "The service account is disabled.".to_string(),
            ));
        }

        let (final_scope, client_scopes) = self
            .resolve_client_scopes(client.id, params.scope.as_deref())
            .instrument(info_span!("auth.client_credentials.scopes"))
            .await?;

        let lifetimes = self
            .resolve_token_lifetimes(&params.realm, &client)
            .instrument(info_span!("auth.client_credentials.lifetimes"))
            .await?;
        let resource = self
            .direct_grant_resource(&params.realm, params.resource.as_deref())
            .await?;

        let (jwt, id_token) = self
            .create_access_token(
                &client_scopes,
                &account.roles,
                GenerateTokenInput {
                    base_url: params.base_url,
                    client_id: params.client_id,
                    client_uuid: client.id,
                    email: user.email.clone().unwrap_or_default(),
                    email_verified: user.email_verified,
                    firstname: user.firstname.clone().unwrap_or_default(),
                    lastname: user.lastname.clone().unwrap_or_default(),
                    realm: params.realm,
                    user_id: user.id,
                    username: user.username,
                    scope: Some(final_scope),
                    access_token_lifetime: lifetimes.access_token,
                    refresh_token_lifetime: lifetimes.refresh_token,
                    id_token_lifetime: lifetimes.id_token,
                    nonce: None,
                    // Machine-to-machine: no user is present, so no SSO session exists.
                    session_id: None,
                    auth_time: None,
                    authentication: None,
                    resource,
                    confirmation: params.confirmation,
                },
                id_token,
                &account.membership,
            )
            .instrument(info_span!("auth.client_credentials.create_jwt"))
            .await?;

        Ok(JwtToken::bearer(
            jwt.token,
            Self::expires_in_from(jwt.expires_at),
            id_token.map(|token| token.token),
        ))
    }

    async fn trace_failed_credentials_grant(
        &self,
        realm_name: &str,
        client_id: String,
        ip_address: Option<String>,
        user_agent: Option<String>,
        duration: i64,
        error: &CoreError,
    ) {
        let Ok(scope) = RealmScope::resolve(self.realm_repository.as_ref(), realm_name).await
        else {
            return;
        };

        let flow_id = self.flow_recorder.start_flow(
            scope.realm(),
            Some(client_id),
            GrantType::Credentials.to_string(),
            ip_address,
            user_agent,
        );
        self.flow_recorder.record_step(
            flow_id.clone(),
            FlowStepName::TokenExchange,
            StepOutcome::refused(error).with_duration(duration),
        );
        self.flow_recorder
            .complete_flow(flow_id, FlowStatus::Failure, duration, None);
    }

    async fn client_of_session(
        &self,
        scope: &RealmScope,
        auth_session: &AuthSession,
    ) -> Result<Client, CoreError> {
        self.client_repository
            .get_by_id(scope.id(), auth_session.client_id)
            .await
            .map_err(|e| {
                warn!(client_id = %auth_session.client_id, error = ?e, "Client of the auth session not found");
                CoreError::InvalidClient
            })?
            .in_realm(scope)
            .map_err(|_| CoreError::InvalidClient)
            .map(|client| client.into_inner())
    }

    async fn resumable_registration_flow(
        &self,
        scope: &RealmScope,
        session_code: Option<Uuid>,
    ) -> Result<Option<(AuthSession, Client)>, CoreError> {
        let Some(session_code) = session_code else {
            return Ok(None);
        };

        let Ok(unscoped_session) = self
            .auth_session_repository
            .get_by_session_code(session_code)
            .await
        else {
            return Ok(None);
        };

        let Ok(scoped_session) = unscoped_session.in_realm(scope) else {
            return Ok(None);
        };

        if !auth_session_can_resume(scoped_session.get(), scope.id(), Utc::now()) {
            return Ok(None);
        }

        let auth_session = scoped_session.into_inner();
        let client = self.client_of_session(scope, &auth_session).await?;

        Ok(Some((auth_session, client)))
    }

    async fn realm_settings_of<'s>(
        &self,
        scope: &'s RealmScope,
    ) -> Result<Cow<'s, RealmSetting>, CoreError> {
        if let Some(settings) = scope.settings() {
            return Ok(Cow::Borrowed(settings));
        }

        self.realm_repository
            .get_realm_settings(scope.id())
            .await?
            .map(Cow::Owned)
            .ok_or(CoreError::InvalidRealm)
    }

    async fn verify_login<'c>(
        &self,
        scope: &RealmScope,
        client: &'c Client,
        username: &str,
        password: &str,
        requested_level: Option<LevelOfAssurance>,
    ) -> Result<VerifiedLogin<'c>, CoreError> {
        let realm_id = scope.id();
        let settings = self.realm_settings_of(scope).await.ok();
        let settings = settings.as_deref();
        let login_aliases = settings
            .map(|settings| settings.login_aliases.clone())
            .unwrap_or_default();

        let user = crate::domain::authentication::login_resolver::resolve_user_by_identifier(
            self.user_repository.as_ref(),
            username,
            realm_id,
            &login_aliases,
        )
        .await?;

        let Some(user) = user else {
            self.record_login_failure(realm_id, None, "user_not_found")
                .await;
            let _ = self.hasher_repository.hash_password(password).await;
            return Err(CoreError::InvalidPassword);
        };

        let now = Utc::now();
        if user.is_locked(now) {
            self.record_login_failure(realm_id, Some(user.id), "account_locked")
                .await;
            let _ = self.hasher_repository.hash_password(password).await;
            return Err(CoreError::InvalidPassword);
        }

        let federated_by = user.federation_provider_id;
        let credentials = self
            .credential_repository
            .get_credentials_by_user_id(user.id)
            .await
            .map_err(|_| CoreError::GetUserCredentialsError)?;
        let context = LoginContext {
            client,
            user,
            federated_by,
            credentials,
        };

        let (is_valid, failure) = match context.federated_by {
            Some(provider_id) => (
                self.verify_federated_password(scope, &context, provider_id, password)
                    .await?,
                "ldap_authentication_failed",
            ),
            None => (
                self.verify_local_password(&context, password).await,
                "invalid_credentials",
            ),
        };

        if !is_valid {
            let lockout_threshold = settings
                .map(|settings| settings.lockout_threshold)
                .unwrap_or(10);
            let lockout_duration_seconds = settings
                .map(|settings| settings.lockout_duration_seconds)
                .unwrap_or(900);
            let _ = self
                .user_repository
                .increment_failed_login_attempts(
                    context.user.id,
                    lockout_threshold,
                    now + Duration::seconds(lockout_duration_seconds as i64),
                )
                .await;
            self.record_login_failure(realm_id, Some(context.user.id), failure)
                .await;
            return Err(CoreError::InvalidPassword);
        }

        if !context.user.enabled {
            self.record_login_failure(realm_id, Some(context.user.id), "user_disabled")
                .await;
            return Err(CoreError::UserDisabled);
        }

        self.enforce_maintenance_mode(realm_id, client, context.user.id, &context.user.username)
            .await?;

        let roles = self
            .user_role_repository
            .get_user_roles(context.user.id)
            .await
            .map_err(|_| CoreError::InternalServerError)?;
        let pending_step = context.pending_step(settings, &roles, requested_level);

        Ok(VerifiedLogin {
            context,
            roles,
            pending_step,
        })
    }

    async fn verify_local_password(&self, context: &LoginContext<'_>, password: &str) -> bool {
        match context.password_credential() {
            Some(credential) => {
                verify_password_credential(
                    self.hasher_repository.as_ref(),
                    self.credential_repository.as_ref(),
                    Some(credential),
                    password,
                )
                .instrument(info_span!("auth.verify_login.password"))
                .await
            }
            None => {
                let _ = self.hasher_repository.hash_password(password).await;
                false
            }
        }
    }

    async fn verify_federated_password(
        &self,
        scope: &RealmScope,
        context: &LoginContext<'_>,
        provider_id: Uuid,
        password: &str,
    ) -> Result<bool, CoreError> {
        let provider = self
            .federation_repository
            .get_by_id(provider_id)
            .await
            .map_err(|_| CoreError::InternalServerError)?
            .ok_or(CoreError::InternalServerError)?
            .in_realm(scope)?
            .into_inner();

        if !provider.enabled {
            error!(provider = %provider.name, "Refused a login through a disabled federation provider");
            self.record_login_failure(scope.id(), Some(context.user.id), "provider_disabled")
                .await;
            return Err(CoreError::InvalidPassword);
        }

        match self
            .ldap_client
            .authenticate_user(&provider, &context.user.username, password)
            .await
        {
            Ok(_) => Ok(true),
            Err(e) => {
                error!(user_id = %context.user.id, error = %e, "LDAP authentication failed");
                Ok(false)
            }
        }
    }

    async fn issue_step_token(
        &self,
        scope: &RealmScope,
        user: &User,
        client: &Client,
        auth_session: &AuthSession,
        base_url: &str,
    ) -> Result<String, CoreError> {
        let settings = self.realm_settings_of(scope).await.ok();
        let temporary_lifetime = temporary_token_lifetime(settings.as_deref());
        let iss = format!("{}/realms/{}", base_url, scope.name());

        let mut jwt_claim = JwtClaim::new(
            user.id,
            user.username.clone(),
            iss,
            vec![format!("{}-realm", scope.name()), "account".to_string()],
            ClaimsTyp::Temporary,
            client.client_id.clone(),
            user.email.clone(),
            auth_session.scope.clone(),
            temporary_lifetime,
        );
        jwt_claim.additional_claims.insert(
            LOGIN_ACTION_SESSION_CLAIM.to_string(),
            serde_json::Value::String(auth_session.id.to_string()),
        );

        self.login_action_token_repository
            .create(LoginActionToken {
                jti: jwt_claim.jti,
                user_id: user.id,
                realm_id: scope.id().into(),
                auth_session_id: auth_session.id,
                expires_at: Utc::now() + Duration::seconds(temporary_lifetime),
                consumed_at: None,
            })
            .await
            .map_err(|_| CoreError::InternalServerError)?;

        Ok(self.generate_token(jwt_claim, scope.id()).await?.token)
    }

    async fn password(&self, params: GrantTypeParams) -> Result<JwtToken, CoreError> {
        let username = params.username.ok_or(CoreError::InternalServerError)?;
        let password = params.password.ok_or(CoreError::InternalServerError)?;
        let client = params.client;

        authorize_client(&client, params.client_proof, ClientGrant::Password)?;
        let resource = self
            .direct_grant_resource(&params.realm, params.resource.as_deref())
            .await?;

        let login = self
            .verify_login(&params.realm, &client, &username, &password, None)
            .instrument(info_span!("auth.password.verify_login"))
            .await
            .map_err(|error| match error {
                CoreError::InvalidPassword => CoreError::Invalid,
                other => other,
            })?;
        let user = login.context.user;

        if let Err(error) = refuse_token_issuance_when_step_pending(login.pending_step.as_ref()) {
            warn!(
                user_id = %user.id,
                client_id = %params.client_id,
                step = ?login.pending_step,
                "Refusing a direct grant: the account still owes an authentication step"
            );
            return Err(error);
        }

        if user.needs_lockout_reset() {
            let _ = self
                .user_repository
                .reset_failed_login_attempts(user.id)
                .await;
        }

        let realm_settings = params.realm.settings().ok_or(CoreError::InvalidRealm)?;
        let (final_scope, client_scopes) = self
            .resolve_client_scopes(client.id, params.scope.as_deref())
            .await?;

        let lifetimes = TokenLifetimes::resolve(realm_settings, &client);

        let (user_session, _) = self
            .create_user_session(
                user.id,
                params.realm.id(),
                lifetimes.refresh_token,
                false,
                &[FactorUse::now(AuthenticationFactor::Password)],
            )
            .await?;

        let authentication = AuthenticationContext::resolve(
            &user_session.authentication_factors,
            &realm_settings.acr_loa_map,
            &AcrRequest::default(),
        );

        let (jwt, refresh_token, id_token) = self
            .create_jwt(
                &client_scopes,
                &login.roles,
                GenerateTokenInput {
                    base_url: params.base_url,
                    client_id: params.client_id,
                    client_uuid: client.id,
                    email: user.email.clone().unwrap_or_default(),
                    email_verified: user.email_verified,
                    firstname: user.firstname.clone().unwrap_or_default(),
                    lastname: user.lastname.clone().unwrap_or_default(),
                    realm: params.realm,
                    user_id: user.id,
                    username: user.username,
                    scope: Some(final_scope),
                    access_token_lifetime: lifetimes.access_token,
                    refresh_token_lifetime: lifetimes.refresh_token,
                    id_token_lifetime: lifetimes.id_token,
                    nonce: None,
                    session_id: Some(user_session.id),
                    auth_time: Some(user_session.authenticated_at.timestamp()),
                    authentication,
                    resource,
                    confirmation: params.confirmation,
                },
            )
            .instrument(info_span!("auth.password.create_jwt"))
            .await?;

        let id_token_value = id_token.map(|t| t.token);

        Ok(JwtToken::new(
            jwt.token,
            "Bearer".to_string(),
            refresh_token.token,
            Self::expires_in_from(jwt.expires_at),
            Self::expires_in_from(refresh_token.expires_at),
            None,
            id_token_value,
        ))
    }

    async fn refresh_token(&self, params: GrantTypeParams) -> Result<JwtToken, CoreError> {
        let presented = params
            .refresh_token
            .as_deref()
            .ok_or(CoreError::InvalidRefreshToken)?;

        match PresentedRefreshToken::parse(presented) {
            Ok(PresentedRefreshToken::Opaque(token)) => {
                self.refresh_with_opaque_token(&token, params).await
            }
            Ok(PresentedRefreshToken::Legacy(token)) => {
                self.refresh_with_legacy_token(token, params).await
            }
            Err(_) => Err(CoreError::InvalidGrant(
                "The refresh token is invalid.".to_string(),
            )),
        }
    }

    async fn revoke_family_then(&self, family_id: Uuid, error: CoreError) -> CoreError {
        match self.refresh_token_repository.revoke_family(family_id).await {
            Ok(()) => error,
            Err(_) => CoreError::InternalServerError,
        }
    }

    async fn refusal_for_unconsumed_refresh_token(
        &self,
        hash: RefreshTokenHash,
        realm_id: RealmId,
        expect_exchanged: bool,
        binding: &RefreshBinding,
    ) -> CoreError {
        let stored = match self
            .refresh_token_repository
            .get_by_hash(hash, realm_id.into())
            .await
        {
            Ok(Some(stored)) if stored.exchange_context.is_some() != expect_exchanged => {
                return CoreError::InvalidGrant("The refresh token is invalid.".to_string());
            }
            Ok(Some(stored)) => stored,
            Ok(None) => {
                return CoreError::InvalidGrant("The refresh token is invalid.".to_string());
            }
            Err(_) => return CoreError::InternalServerError,
        };
        let bound = stored.certificate_thumbprint.as_deref();

        if let Err(refused) = ensure_refresh_binding(bound, binding) {
            return refused;
        }
        if !stored.status.is_active() {
            warn!(
                family_id = %stored.family_id,
                status = stored.status.as_str(),
                "refresh token reuse detected — revoking family"
            );
            return self
                .revoke_family_then(
                    stored.family_id,
                    CoreError::InvalidGrant(
                        "This refresh token has already been used.".to_string(),
                    ),
                )
                .await;
        }

        ensure_refresh_token_bound(bound, binding)
            .err()
            .unwrap_or_else(|| CoreError::InvalidGrant("The refresh token is invalid.".to_string()))
    }

    async fn audit_exchanged_refresh(
        &self,
        realm: &RealmScope,
        client: &Client,
        user_id: Option<Uuid>,
        exchange_ctx: &RefreshTokenExchangeContext,
        status: EventStatus,
        details: serde_json::Value,
    ) {
        let event = match user_id {
            Some(actor_id) => SecurityEvent::new(
                realm.id(),
                SecurityEventType::ExchangedTokenRefreshed,
                status,
                actor_id,
            ),
            None => SecurityEvent::without_actor(
                realm.id(),
                SecurityEventType::ExchangedTokenRefreshed,
                status,
            ),
        }
        .with_target(
            "client".to_string(),
            client.id,
            Some(client.client_id.clone()),
        )
        .with_details(details);

        if let Err(err) = self.security_event_repository.store_event(event).await {
            warn!(
                policy_id = %exchange_ctx.policy_id,
                client_id = %client.client_id,
                "Failed to store ExchangedTokenRefreshed security event: {err}"
            );
        }
    }

    async fn audit_exchanged_refresh_failure(
        &self,
        realm: &RealmScope,
        client: &Client,
        user_id: Option<Uuid>,
        exchange_ctx: &RefreshTokenExchangeContext,
        reason: &str,
    ) {
        self.audit_exchanged_refresh(
            realm,
            client,
            user_id,
            exchange_ctx,
            EventStatus::Failure,
            serde_json::json!({
                "client_id": client.client_id,
                "audience": exchange_ctx.audience,
                "policy_id": exchange_ctx.policy_id,
                "error_code": "invalid_grant",
                "reason": reason,
            }),
        )
        .await;
    }

    async fn resolve_exchanged_target_client(
        &self,
        realm: &RealmScope,
        client: &Client,
        user_id: Option<Uuid>,
        exchange_ctx: &RefreshTokenExchangeContext,
    ) -> Result<Client, CoreError> {
        let target_client = match self
            .client_repository
            .get_by_id(realm.id(), exchange_ctx.target_client_id)
            .await
        {
            Ok(found) => found
                .in_realm(realm)
                .ok()
                .map(Scoped::into_inner)
                .filter(|target| {
                    target.enabled
                        && target.id == exchange_ctx.target_client_id
                        && target.client_id == exchange_ctx.audience
                }),
            Err(CoreError::NotFound) => None,
            Err(_) => return Err(CoreError::InternalServerError),
        };

        let Some(target_client) = target_client else {
            self.audit_exchanged_refresh_failure(
                realm,
                client,
                user_id,
                exchange_ctx,
                "target_unavailable",
            )
            .await;
            return Err(CoreError::InvalidGrant(
                "The target audience client is no longer available.".to_string(),
            ));
        };

        Ok(target_client)
    }

    async fn validate_exchanged_refresh_client(
        &self,
        realm: &RealmScope,
        client: &Client,
        user_id: Option<Uuid>,
        exchange_ctx: &RefreshTokenExchangeContext,
    ) -> Result<(), CoreError> {
        if !client.enabled
            || !client.token_exchange_enabled
            || client.registration_source != ClientRegistrationSource::Admin
        {
            self.audit_exchanged_refresh_failure(
                realm,
                client,
                user_id,
                exchange_ctx,
                "token_exchange_disabled",
            )
            .await;
            return Err(CoreError::InvalidGrant(
                "Token exchange is no longer enabled for this client.".to_string(),
            ));
        }
        Ok(())
    }

    async fn validate_exchanged_refresh_policy(
        &self,
        realm: &RealmScope,
        client: &Client,
        user_id: Option<Uuid>,
        exchange_ctx: &RefreshTokenExchangeContext,
        policy: &TokenExchangePolicy,
    ) -> Result<(), CoreError> {
        if policy.client_id != client.id
            || policy.target_audience != exchange_ctx.audience
            || !policy.allow_refresh_token
        {
            self.audit_exchanged_refresh_failure(
                realm,
                client,
                user_id,
                exchange_ctx,
                "refresh_token_disabled",
            )
            .await;
            return Err(CoreError::InvalidGrant(
                "The token exchange policy no longer permits refresh tokens.".to_string(),
            ));
        }

        let mode_allowed = match exchange_ctx.mode {
            TokenExchangeMode::Delegation => policy.allow_delegation,
            TokenExchangeMode::Impersonation => policy.allow_impersonation,
        };
        if !mode_allowed {
            self.audit_exchanged_refresh_failure(
                realm,
                client,
                user_id,
                exchange_ctx,
                "exchange_mode_disabled",
            )
            .await;
            return Err(CoreError::InvalidGrant(
                "The token exchange policy no longer permits this exchange mode.".to_string(),
            ));
        }

        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn validate_exchanged_refresh(
        &self,
        realm: &RealmScope,
        client: &Client,
        user: &User,
        session: Option<&UserSession>,
        exchange_ctx: &RefreshTokenExchangeContext,
        original_scope: Option<&str>,
        requested_scope: Option<&str>,
        requested_resource: Option<&str>,
        preloaded_policy: Option<TokenExchangePolicy>,
        preloaded_target: Option<Client>,
    ) -> Result<(Client, Option<String>, Option<String>, UserSession), CoreError> {
        let Some(session) = session else {
            self.audit_exchanged_refresh_failure(
                realm,
                client,
                Some(user.id),
                exchange_ctx,
                "session_missing",
            )
            .await;
            return Err(CoreError::InvalidGrant(
                "The session backing this refresh token has been revoked or has expired."
                    .to_string(),
            ));
        };

        if session.sso_token_hash.is_none() || session.expires_at <= Utc::now() {
            self.audit_exchanged_refresh_failure(
                realm,
                client,
                Some(user.id),
                exchange_ctx,
                "session_revoked",
            )
            .await;
            return Err(CoreError::InvalidGrant(
                "The session backing this refresh token has been revoked or has expired."
                    .to_string(),
            ));
        }

        if session.realm_id != Uuid::from(realm.id()) || session.user_id != user.id {
            self.audit_exchanged_refresh_failure(
                realm,
                client,
                Some(user.id),
                exchange_ctx,
                "session_owner_mismatch",
            )
            .await;
            return Err(CoreError::InvalidGrant(
                "The session backing this refresh token is invalid.".to_string(),
            ));
        }

        self.validate_exchanged_refresh_client(realm, client, Some(user.id), exchange_ctx)
            .await?;

        if requested_resource.is_some() {
            self.audit_exchanged_refresh_failure(
                realm,
                client,
                Some(user.id),
                exchange_ctx,
                "resource_not_allowed",
            )
            .await;
            return Err(CoreError::InvalidGrant(
                "Cannot change resource on an exchanged refresh token.".to_string(),
            ));
        }

        let policy = match preloaded_policy {
            Some(policy) => policy,
            None => {
                let policy = self
                    .token_exchange_policy_repository
                    .find_by_id(exchange_ctx.policy_id)
                    .await
                    .map_err(|_| CoreError::InternalServerError)?
                    .in_realm(realm)
                    .ok()
                    .flatten()
                    .map(Scoped::into_inner);

                let Some(policy) = policy else {
                    self.audit_exchanged_refresh_failure(
                        realm,
                        client,
                        Some(user.id),
                        exchange_ctx,
                        "policy_not_found",
                    )
                    .await;
                    return Err(CoreError::InvalidGrant(
                        "The token exchange policy for this refresh token no longer exists."
                            .to_string(),
                    ));
                };
                policy
            }
        };

        self.validate_exchanged_refresh_policy(realm, client, Some(user.id), exchange_ctx, &policy)
            .await?;

        let target_client = match preloaded_target {
            Some(target) => target,
            None => {
                self.resolve_exchanged_target_client(realm, client, Some(user.id), exchange_ctx)
                    .await?
            }
        };

        let Ok(effective_scope) = resolve_exchanged_scope(
            requested_scope,
            original_scope,
            policy.allowed_scopes.as_deref(),
        ) else {
            self.audit_exchanged_refresh_failure(
                realm,
                client,
                Some(user.id),
                exchange_ctx,
                "invalid_scope",
            )
            .await;
            return Err(CoreError::InvalidGrant(
                "Requested scope exceeds the token exchange policy or original grant.".to_string(),
            ));
        };

        if original_scope.is_some_and(|s| !s.trim().is_empty()) && effective_scope.is_none() {
            self.audit_exchanged_refresh_failure(
                realm,
                client,
                Some(user.id),
                exchange_ctx,
                "invalid_scope",
            )
            .await;
            return Err(CoreError::InvalidGrant(
                "The token exchange policy no longer permits any of the granted scopes."
                    .to_string(),
            ));
        }

        let rotated_refresh_scope =
            resolve_exchanged_scope(None, original_scope, policy.allowed_scopes.as_deref())
                .unwrap_or_else(|_| effective_scope.clone());

        Ok((
            target_client,
            effective_scope,
            rotated_refresh_scope,
            session.clone(),
        ))
    }

    #[allow(clippy::too_many_arguments)]
    async fn mint_exchanged_refresh_response(
        &self,
        realm: &RealmScope,
        base_url: &str,
        client: &Client,
        target_client: &Client,
        user: &User,
        session: &UserSession,
        exchange_ctx: &RefreshTokenExchangeContext,
        effective_scope: Option<String>,
        rotated_refresh_scope: Option<String>,
        response_scope: Option<String>,
        confirmation: Option<Confirmation>,
        lifetimes: TokenLifetimes,
        mut plan: RefreshPlan,
        successor_expires_at: Option<DateTime<Utc>>,
    ) -> Result<JwtToken, CoreError> {
        let now = Utc::now().timestamp();
        let access_exp = (now + lifetimes.access_token).min(session.expires_at.timestamp());
        if access_exp <= now {
            self.audit_exchanged_refresh_failure(
                realm,
                client,
                Some(user.id),
                exchange_ctx,
                "session_expired",
            )
            .await;
            return Err(CoreError::InvalidGrant(
                "The session backing this refresh token has expired.".to_string(),
            ));
        }

        let mut additional_claims = self
            .exchange_mapped_claims(realm, user, target_client, effective_scope.clone())
            .await?;
        if let Some(act) = exchange_ctx.act.clone() {
            additional_claims.insert("act".to_string(), act);
        }

        let iss = format!("{base_url}/realms/{}", realm.name());
        let access_claims = JwtClaim {
            sub: user.id,
            iat: now,
            jti: generate_uuid_v7(),
            iss,
            typ: ClaimsTyp::Bearer,
            azp: client.client_id.clone(),
            aud: vec![exchange_ctx.audience.clone()],
            scope: effective_scope.clone(),
            exp: Some(access_exp),
            preferred_username: None,
            email: None,
            client_id: None,
            sid: Some(session.id),
            additional_claims,
            cnf: confirmation,
        };

        let jwt = self
            .issue_access_token(realm.id(), access_claims.clone())
            .await?;

        if let Some(capped) = successor_expires_at {
            plan.expires_at = capped;
            plan.lifetime = (capped.timestamp() - now).max(1);
        }

        let rotated_refresh_token = match plan.opaque_token() {
            Some(token) => token,
            None => {
                let mut refresh_claims = plan.exchanged_claims(&access_claims, Some(session.id));
                refresh_claims.scope = rotated_refresh_scope;
                let jwt_key_pair = self
                    .keystore_repository
                    .get_or_generate_key(realm.id())
                    .await
                    .map_err(|_| CoreError::InternalServerError)?;
                encode_token_with_key(&refresh_claims, plan.expires_at.timestamp(), &jwt_key_pair)
                    .await?
            }
        };

        self.audit_exchanged_refresh(
            realm,
            client,
            Some(user.id),
            exchange_ctx,
            EventStatus::Success,
            serde_json::json!({
                "client_id": client.client_id,
                "audience": exchange_ctx.audience,
                "policy_id": exchange_ctx.policy_id,
                "scope": effective_scope,
                "session_id": session.id,
            }),
        )
        .await;

        trace_refreshed_tokens(Uuid::from(realm.id()), client.id, user.id, Some(session.id));

        let refresh_expires_in = Self::expires_in_from(
            successor_expires_at
                .map(|dt| dt.timestamp())
                .unwrap_or(plan.expires_at.timestamp()),
        );

        Ok(JwtToken::new(
            jwt.token,
            "Bearer".to_string(),
            rotated_refresh_token.token,
            Self::expires_in_from(jwt.expires_at),
            refresh_expires_in,
            None,
            None,
        )
        .with_scope(response_scope))
    }

    async fn refresh_with_opaque_token(
        &self,
        token: &OpaqueRefreshToken,
        params: GrantTypeParams,
    ) -> Result<JwtToken, CoreError> {
        let client = params.client;

        authorize_client(&client, params.client_proof, ClientGrant::RefreshToken)?;

        let settings = self.realm_settings_of(&params.realm).await?;
        let lifetimes = TokenLifetimes::resolve(&settings, &client);
        let expect_exchanged = token.is_exchanged();
        let plan = if expect_exchanged {
            RefreshPlan::new_exchanged(self.refresh_token_format, lifetimes.refresh_token)?
        } else {
            RefreshPlan::new(self.refresh_token_format, lifetimes.refresh_token)?
        };
        let hash = token.hash();

        let binding = refresh_binding(&client, params.presented_certificate.as_ref());
        let mut successor_scope = None;
        let mut preloaded_policy = None;
        let mut preloaded_target = None;

        // Only pre-read for exchanged (`fkrx_`) tokens or resource-bearing requests,
        // keeping ordinary (`fkr_`) refreshes within the 1-statement budget.
        if (expect_exchanged || params.resource.is_some())
            && let Some(stored) = self
                .refresh_token_repository
                .get_by_hash(hash, params.realm.id().into())
                .await
                .map_err(|_| CoreError::InternalServerError)?
        {
            if stored.exchange_context.is_some() != expect_exchanged {
                return Err(CoreError::InvalidGrant(
                    "The refresh token is invalid.".to_string(),
                ));
            }
            if stored.status.is_active() {
                if let Some(exchange_ctx) = stored.exchange_context.as_ref() {
                    if stored.client_id.as_deref() == Some(params.client_id.as_str()) {
                        self.validate_exchanged_refresh_client(
                            &params.realm,
                            &client,
                            Some(stored.user_id),
                            exchange_ctx,
                        )
                        .await?;

                        if params.resource.is_some() {
                            self.audit_exchanged_refresh_failure(
                                &params.realm,
                                &client,
                                Some(stored.user_id),
                                exchange_ctx,
                                "resource_not_allowed",
                            )
                            .await;
                            return Err(CoreError::InvalidGrant(
                                "Cannot change resource on an exchanged refresh token.".to_string(),
                            ));
                        }

                        let policy = self
                            .token_exchange_policy_repository
                            .find_by_id(exchange_ctx.policy_id)
                            .await
                            .map_err(|_| CoreError::InternalServerError)?
                            .in_realm(&params.realm)
                            .ok()
                            .flatten()
                            .map(Scoped::into_inner);

                        let Some(policy) = policy else {
                            self.audit_exchanged_refresh_failure(
                                &params.realm,
                                &client,
                                Some(stored.user_id),
                                exchange_ctx,
                                "policy_not_found",
                            )
                            .await;
                            return Err(CoreError::InvalidGrant(
                                "The token exchange policy for this refresh token no longer exists."
                                    .to_string(),
                            ));
                        };

                        self.validate_exchanged_refresh_policy(
                            &params.realm,
                            &client,
                            Some(stored.user_id),
                            exchange_ctx,
                            &policy,
                        )
                        .await?;

                        let effective = match resolve_exchanged_scope(
                            params.scope.as_deref(),
                            stored.scope.as_deref(),
                            policy.allowed_scopes.as_deref(),
                        ) {
                            Ok(effective) => effective,
                            Err(_) => {
                                self.audit_exchanged_refresh_failure(
                                    &params.realm,
                                    &client,
                                    Some(stored.user_id),
                                    exchange_ctx,
                                    "invalid_scope",
                                )
                                .await;
                                return Err(CoreError::InvalidGrant(
                                    "Requested scope exceeds the token exchange policy or original grant."
                                        .to_string(),
                                ));
                            }
                        };

                        if stored
                            .scope
                            .as_deref()
                            .is_some_and(|s| !s.trim().is_empty())
                            && effective.is_none()
                        {
                            self.audit_exchanged_refresh_failure(
                                &params.realm,
                                &client,
                                Some(stored.user_id),
                                exchange_ctx,
                                "invalid_scope",
                            )
                            .await;
                            return Err(CoreError::InvalidGrant(
                                "The token exchange policy no longer permits any of the granted scopes."
                                    .to_string(),
                            ));
                        }

                        preloaded_target = Some(
                            self.resolve_exchanged_target_client(
                                &params.realm,
                                &client,
                                Some(stored.user_id),
                                exchange_ctx,
                            )
                            .await?,
                        );

                        // RFC 6749 §6: a narrowed `scope` parameter narrows the
                        // issued access token without shrinking the replacement
                        // refresh token's underlying grant scope (still capped by
                        // the policy's current `allowed_scopes`).
                        let rotated_refresh_scope = resolve_exchanged_scope(
                            None,
                            stored.scope.as_deref(),
                            policy.allowed_scopes.as_deref(),
                        )
                        .unwrap_or_else(|_| effective.clone());

                        preloaded_policy = Some(policy);
                        successor_scope = rotated_refresh_scope;
                    }
                } else if params.resource.is_some() {
                    effective_refresh_resource(
                        stored.resource.as_deref(),
                        params.resource.as_deref(),
                        &settings.allowed_resources,
                    )?;
                }
            }
        }

        let outcome = self
            .refresh_token_repository
            .consume_and_rotate(
                hash,
                &params.client_id,
                params.realm.id().into(),
                expect_exchanged,
                RefreshTokenSuccessor {
                    jti: plan.jti,
                    expires_at: Some(plan.expires_at),
                    token_hash: plan.hash(),
                    scope: successor_scope,
                    certificate_thumbprint: bound_thumbprint(params.confirmation.as_ref()),
                },
                binding.clone(),
            )
            .await
            .map_err(|_| CoreError::InternalServerError)?;

        let ConsumeOutcome::Rotated {
            consumed,
            successor,
        } = outcome
        else {
            return Err(self
                .refusal_for_unconsumed_refresh_token(
                    hash,
                    params.realm.id(),
                    expect_exchanged,
                    &binding,
                )
                .await);
        };
        let family_id = consumed.family_id;

        let session = match self
            .ensure_session_binding(consumed.session_id, params.realm.id())
            .await
        {
            Ok(session) => session,
            Err(error @ CoreError::SessionRevoked) => {
                if let Some(exchange_ctx) = consumed.exchange_context.as_ref() {
                    self.audit_exchanged_refresh_failure(
                        &params.realm,
                        &client,
                        Some(consumed.user_id),
                        exchange_ctx,
                        "session_revoked",
                    )
                    .await;
                }
                return Err(self
                    .revoke_family_then(family_id, revoked_session_is_an_invalid_grant(error))
                    .await);
            }
            Err(error) => return Err(error),
        };

        let user = self
            .user_repository
            .get_by_id_without_relations(consumed.user_id)
            .await
            .map_err(|_| CoreError::InternalServerError)?;
        let user = match user.in_realm(&params.realm) {
            Ok(user) => user.into_inner(),
            Err(_) => {
                return Err(self
                    .revoke_family_then(
                        family_id,
                        CoreError::InvalidGrant("The refresh token is invalid.".to_string()),
                    )
                    .await);
            }
        };

        if !user.enabled {
            if let Some(exchange_ctx) = consumed.exchange_context.as_ref() {
                self.audit_exchanged_refresh_failure(
                    &params.realm,
                    &client,
                    Some(user.id),
                    exchange_ctx,
                    "user_disabled",
                )
                .await;
            }
            return Err(self
                .revoke_family_then(family_id, CoreError::UserDisabled)
                .await);
        }

        if let Some(exchange_ctx) = consumed.exchange_context.as_ref() {
            let (target_client, effective_scope, rotated_refresh_scope, session) = match self
                .validate_exchanged_refresh(
                    &params.realm,
                    &client,
                    &user,
                    session.as_ref(),
                    exchange_ctx,
                    consumed.scope.as_deref(),
                    params.scope.as_deref(),
                    params.resource.as_deref(),
                    preloaded_policy,
                    preloaded_target,
                )
                .await
            {
                Ok(validated) => validated,
                Err(error @ CoreError::InternalServerError) => return Err(error),
                Err(error) => return Err(self.revoke_family_then(family_id, error).await),
            };

            let requested_or_prior_scope = params.scope.as_deref().or(consumed.scope.as_deref());
            let response_scope = (effective_scope.as_deref() != requested_or_prior_scope)
                .then(|| effective_scope.clone())
                .flatten();

            return self
                .mint_exchanged_refresh_response(
                    &params.realm,
                    &params.base_url,
                    &client,
                    &target_client,
                    &user,
                    &session,
                    exchange_ctx,
                    effective_scope,
                    rotated_refresh_scope,
                    response_scope,
                    params.confirmation,
                    lifetimes,
                    plan,
                    successor.expires_at,
                )
                .await;
        }

        let resource = match effective_refresh_resource(
            consumed.resource.as_deref(),
            params.resource.as_deref(),
            &settings.allowed_resources,
        ) {
            Ok(resource) => resource,
            Err(error) => return Err(self.revoke_family_then(family_id, error).await),
        };

        let client_scopes = self
            .scope_mapping_repository
            .get_scope_set(client.id)
            .await?;
        let user_roles = self
            .user_role_repository
            .get_user_roles(user.id)
            .await
            .unwrap_or_default();

        let authentication = session_authentication(session.as_ref(), &settings.acr_loa_map);
        let realm_id = Uuid::from(params.realm.id());
        let user_id = user.id;
        let session_id = consumed.session_id;

        let (jwt, refresh_token, id_token) = self
            .mint_token_set(
                &client_scopes,
                &user_roles,
                GenerateTokenInput {
                    base_url: params.base_url,
                    client_id: params.client_id,
                    client_uuid: client.id,
                    email: user.email.clone().unwrap_or_default(),
                    email_verified: user.email_verified,
                    firstname: user.firstname.clone().unwrap_or_default(),
                    lastname: user.lastname.clone().unwrap_or_default(),
                    realm: params.realm,
                    user_id: user.id,
                    username: user.username,
                    scope: consumed.scope,
                    access_token_lifetime: lifetimes.access_token,
                    refresh_token_lifetime: lifetimes.refresh_token,
                    id_token_lifetime: lifetimes.id_token,
                    nonce: None,
                    session_id: consumed.session_id,
                    auth_time: None,
                    authentication,
                    resource,
                    confirmation: params.confirmation,
                },
                plan,
                RefreshRow::AlreadyStored,
            )
            .await?;

        trace_refreshed_tokens(realm_id, client.id, user_id, session_id);

        Ok(JwtToken::new(
            jwt.token,
            "Bearer".to_string(),
            refresh_token.token,
            Self::expires_in_from(jwt.expires_at),
            Self::expires_in_from(successor.expires_at.map(|dt| dt.timestamp()).unwrap_or(0)),
            None,
            id_token.map(|token| token.token),
        ))
    }

    async fn refresh_with_legacy_token(
        &self,
        token_str: String,
        params: GrantTypeParams,
    ) -> Result<JwtToken, CoreError> {
        let (claims, stored, session) = self
            .verify_refresh_token(token_str, params.realm.id())
            .await
            .map_err(revoked_session_is_an_invalid_grant)?;

        if !matches!(claims.typ, ClaimsTyp::Refresh | ClaimsTyp::ExchangedRefresh) {
            return Err(CoreError::InvalidToken);
        }

        let typ_is_exchanged = claims.typ == ClaimsTyp::ExchangedRefresh;
        if typ_is_exchanged != stored.exchange_context.is_some() {
            return Err(CoreError::InvalidGrant(
                "The refresh token is invalid.".to_string(),
            ));
        }

        if claims.azp != params.client_id {
            tracing::warn!("invalid client id: {:?}", claims.azp);
            return Err(CoreError::InvalidToken);
        }

        let client = params.client;

        authorize_client(&client, params.client_proof, ClientGrant::RefreshToken)?;

        let bound = stored.certificate_thumbprint.as_deref();
        let binding = refresh_binding(&client, params.presented_certificate.as_ref());
        ensure_refresh_binding(bound, &binding)?;

        if !stored.status.is_active() {
            warn!(
                family_id = %stored.family_id,
                status = stored.status.as_str(),
                "refresh token reuse detected — revoking family"
            );
            self.refresh_token_repository
                .revoke_family(stored.family_id)
                .await
                .map_err(|_| CoreError::InternalServerError)?;
            return Err(CoreError::InvalidGrant(
                "This refresh token has already been used.".to_string(),
            ));
        }
        ensure_refresh_token_bound(bound, &binding)?;

        let settings = self.realm_settings_of(&params.realm).await?;

        let user = self
            .user_repository
            .get_by_id_without_relations(claims.sub)
            .await
            .map_err(|_| CoreError::InternalServerError)?
            .in_realm(&params.realm)
            .map_err(|_| CoreError::InvalidRefreshToken)?
            .into_inner();

        if !user.enabled {
            if let Some(exchange_ctx) = stored.exchange_context.as_ref() {
                self.audit_exchanged_refresh_failure(
                    &params.realm,
                    &client,
                    Some(user.id),
                    exchange_ctx,
                    "user_disabled",
                )
                .await;
            }
            return Err(CoreError::UserDisabled);
        }

        let lifetimes = TokenLifetimes::resolve(&settings, &client);

        if let Some(exchange_ctx) = stored.exchange_context.as_ref() {
            let (target_client, effective_scope, rotated_refresh_scope, session) = self
                .validate_exchanged_refresh(
                    &params.realm,
                    &client,
                    &user,
                    session.as_ref(),
                    exchange_ctx,
                    stored.scope.as_deref(),
                    params.scope.as_deref(),
                    params.resource.as_deref(),
                    None,
                    None,
                )
                .await?;

            let now = Utc::now();
            let requested_expires_at = now
                + Duration::try_seconds(lifetimes.refresh_token)
                    .ok_or(CoreError::InternalServerError)?;
            let effective_expires_at = requested_expires_at.min(session.expires_at);
            if effective_expires_at <= now {
                self.audit_exchanged_refresh_failure(
                    &params.realm,
                    &client,
                    Some(user.id),
                    exchange_ctx,
                    "session_expired",
                )
                .await;
                return Err(CoreError::InvalidGrant(
                    "The session backing this refresh token has expired.".to_string(),
                ));
            }
            let effective_lifetime = (effective_expires_at.timestamp() - now.timestamp()).max(1);
            let plan = RefreshPlan::with_expiry_exchanged(
                self.refresh_token_format,
                effective_expires_at,
                effective_lifetime,
            );

            let outcome = self
                .refresh_token_repository
                .rotate(
                    stored.id,
                    stored.jti,
                    plan.jti,
                    user.id,
                    stored.family_id,
                    Some(plan.expires_at),
                    plan.hash(),
                    Some(params.client_id.clone()),
                    rotated_refresh_scope.clone(),
                    bound_thumbprint(params.confirmation.as_ref()),
                )
                .await
                .map_err(|_| CoreError::InternalServerError)?;

            return match outcome {
                RotateOutcome::Conflict => {
                    warn!(
                        family_id = %stored.family_id,
                        "concurrent refresh token rotation detected — revoking family"
                    );
                    self.refresh_token_repository
                        .revoke_family(stored.family_id)
                        .await
                        .map_err(|_| CoreError::InternalServerError)?;
                    Err(CoreError::InvalidGrant(
                        "This refresh token has already been used.".to_string(),
                    ))
                }
                RotateOutcome::Rotated(new_stored) => {
                    let requested_or_prior_scope =
                        params.scope.as_deref().or(stored.scope.as_deref());
                    let response_scope = (effective_scope.as_deref() != requested_or_prior_scope)
                        .then(|| effective_scope.clone())
                        .flatten();
                    self.mint_exchanged_refresh_response(
                        &params.realm,
                        &params.base_url,
                        &client,
                        &target_client,
                        &user,
                        &session,
                        exchange_ctx,
                        effective_scope,
                        rotated_refresh_scope,
                        response_scope,
                        params.confirmation,
                        lifetimes,
                        plan,
                        new_stored.expires_at,
                    )
                    .await
                }
            };
        }

        let resource = effective_refresh_resource(
            stored.resource.as_deref(),
            params.resource.as_deref(),
            &settings.allowed_resources,
        )?;

        let client_scopes = self
            .scope_mapping_repository
            .get_scope_set(client.id)
            .await?;
        let user_roles = self
            .user_role_repository
            .get_user_roles(user.id)
            .await
            .unwrap_or_default();

        let plan = RefreshPlan::new(self.refresh_token_format, lifetimes.refresh_token)?;
        let authentication = session_authentication(session.as_ref(), &settings.acr_loa_map);

        let outcome = self
            .refresh_token_repository
            .rotate(
                stored.id,
                stored.jti,
                plan.jti,
                user.id,
                stored.family_id,
                Some(plan.expires_at),
                plan.hash(),
                Some(params.client_id.clone()),
                claims.scope.clone(),
                bound_thumbprint(params.confirmation.as_ref()),
            )
            .await
            .map_err(|_| CoreError::InternalServerError)?;

        match outcome {
            RotateOutcome::Conflict => {
                warn!(
                    family_id = %stored.family_id,
                    "concurrent refresh token rotation detected — revoking family"
                );
                self.refresh_token_repository
                    .revoke_family(stored.family_id)
                    .await
                    .map_err(|_| CoreError::InternalServerError)?;
                Err(CoreError::InvalidGrant(
                    "This refresh token has already been used.".to_string(),
                ))
            }
            RotateOutcome::Rotated(new_stored) => {
                let realm_id = Uuid::from(params.realm.id());
                let user_id = user.id;
                let session_id = claims.sid;

                let (jwt, rotated_refresh_token, id_token) = self
                    .mint_token_set(
                        &client_scopes,
                        &user_roles,
                        GenerateTokenInput {
                            base_url: params.base_url,
                            client_id: params.client_id,
                            client_uuid: client.id,
                            email: user.email.clone().unwrap_or_default(),
                            email_verified: user.email_verified,
                            firstname: user.firstname.clone().unwrap_or_default(),
                            lastname: user.lastname.clone().unwrap_or_default(),
                            realm: params.realm,
                            user_id: user.id,
                            username: user.username,
                            scope: claims.scope.clone(),
                            access_token_lifetime: lifetimes.access_token,
                            refresh_token_lifetime: lifetimes.refresh_token,
                            id_token_lifetime: lifetimes.id_token,
                            nonce: None,
                            session_id: claims.sid,
                            auth_time: None,
                            authentication,
                            resource,
                            confirmation: params.confirmation,
                        },
                        plan,
                        RefreshRow::AlreadyStored,
                    )
                    .await?;

                trace_refreshed_tokens(realm_id, client.id, user_id, session_id);

                let id_token_value = id_token.map(|t| t.token);
                let refresh_expires_in = Self::expires_in_from(
                    new_stored.expires_at.map(|dt| dt.timestamp()).unwrap_or(0),
                );

                Ok(JwtToken::new(
                    jwt.token,
                    "Bearer".to_string(),
                    rotated_refresh_token.token,
                    Self::expires_in_from(jwt.expires_at),
                    refresh_expires_in,
                    None,
                    id_token_value,
                ))
            }
        }
    }

    async fn authenticate_with_grant_type(
        &self,
        grant_type: GrantType,
        params: GrantTypeParams,
    ) -> Result<JwtToken, CoreError> {
        match grant_type {
            GrantType::Code => self.authorization_code(params).await,
            GrantType::Password => self.password(params).await,
            GrantType::Credentials => self.client_credential(params).await,
            GrantType::RefreshToken => self.refresh_token(params).await,
            // Device flow token exchange is not wired up yet (see #1020).
            GrantType::DeviceCode => Err(CoreError::InvalidRequest),
            // RFC 8693 token exchange has its own service with its own errors
            // (`ApplicationService::exchange_subject_token`); the token endpoint
            // routes the grant there directly (#1054), never through here.
            GrantType::TokenExchange => Err(CoreError::InvalidRequest),
        }
    }

    async fn handle_user_credentials_authentication(
        &self,
        params: CredentialsAuthParams,
        auth_session: AuthSession,
        origin: &SessionOrigin,
    ) -> Result<AuthenticateOutput, CoreError> {
        let flow_id = auth_session.compass_flow_id.map(FlowId);
        let step_start = Utc::now();

        let client = self.client_of_session(&params.realm, &auth_session).await?;
        let auth_result = self
            .using_session_code(
                &params.realm,
                &client,
                &auth_session,
                &params.username,
                &params.password,
                &params.base_url,
            )
            .await
            .map_err(|e| {
                warn!("authentication using session code error: {:?}", e);
                let duration = (Utc::now() - step_start).num_milliseconds();
                self.flow_recorder.record_step(
                    flow_id.clone(),
                    FlowStepName::CredentialValidation,
                    StepOutcome::refused(&e).with_duration(duration),
                );
                e
            })?;

        let duration = (Utc::now() - step_start).num_milliseconds();
        self.flow_recorder.record_step(
            flow_id.clone(),
            FlowStepName::CredentialValidation,
            StepOutcome::success().with_duration(duration),
        );

        // Kept on the authorization request: the session may only open after
        // an OTP challenge or a required action, several requests later.
        let mut auth_session = auth_session;
        if auth_session.remember_me != params.remember_me {
            self.auth_session_repository
                .set_remember_me(params.session_code, params.remember_me)
                .await
                .map_err(|e| {
                    warn!(error = ?e, "Failed to record the remember-me choice");
                    CoreError::InternalServerError
                })?;
            auth_session.remember_me = params.remember_me;
        }

        self.determine_next_step(auth_result, auth_session, &params, &client, origin.clone())
            .await
    }

    async fn determine_next_step(
        &self,
        auth_result: AuthenticationResult,
        mut auth_session: AuthSession,
        params: &CredentialsAuthParams,
        client: &Client,
        origin: SessionOrigin,
    ) -> Result<AuthenticateOutput, CoreError> {
        let scope = &params.realm;
        let session_code = params.session_code;
        let webapp_base_url = params.webapp_base_url.as_str();
        let flow_id = auth_session.compass_flow_id.map(FlowId);
        let password = VerifiedFactor::now(auth_result.user_id, AuthenticationFactor::Password);
        auth_session.verified_factors.push(password);

        if !auth_result.required_actions.is_empty() {
            self.keep_for_next_step(session_code, password).await?;
            return Ok(AuthenticateOutput::requires_actions(
                auth_result.user_id,
                auth_result.required_actions,
                auth_result.token.ok_or(CoreError::InternalServerError)?,
            ));
        }

        let has_otp_credentials = auth_result.credentials.iter().any(|cred| cred == "otp");

        if has_otp_credentials {
            // No step here: the challenge is only being handed to the user. Whether
            // they pass it is decided in `challenge_otp`, which records the outcome.
            self.keep_for_next_step(session_code, password).await?;
            let token = auth_result.token.ok_or(CoreError::InternalServerError)?;
            let email = self
                .user_repository
                .get_by_id(auth_result.user_id)
                .await
                .ok()
                .and_then(|user| user.in_realm(scope).ok())
                .and_then(|user| user.into_inner().email);
            return Ok(AuthenticateOutput::requires_otp_challenge(
                auth_result.user_id,
                token,
                email,
            ));
        }

        self.flow_recorder.record_step(
            flow_id.clone(),
            FlowStepName::MfaChallenge,
            StepOutcome::skipped(),
        );

        if let Some(output) = self
            .consent_gate(
                auth_result.user_id,
                session_code,
                &auth_session,
                scope,
                webapp_base_url,
                client,
            )
            .await?
        {
            self.keep_for_next_step(session_code, password).await?;
            return Ok(output);
        }

        self.finalize_authentication(
            auth_result.user_id,
            session_code,
            auth_session,
            Finalization {
                binding: SsoSessionBinding::Open,
                origin,
            },
            scope,
            client,
        )
        .await
    }

    /// Persist a factor for the step that will finish the login. A login
    /// finished in the same request hands it to its session directly.
    async fn keep_for_next_step(
        &self,
        session_code: Uuid,
        factor: VerifiedFactor,
    ) -> Result<(), CoreError> {
        self.auth_session_repository
            .record_verified_factor(session_code, factor)
            .await
            .map_err(|e| {
                warn!(error = ?e, "Failed to record a factor on the login");
                CoreError::InternalServerError
            })
    }

    async fn consent_scope_view(
        &self,
        client_id: Uuid,
        requested_scope: Option<&str>,
    ) -> Result<(Vec<ScopeDescriptor>, Vec<ScopeDescriptor>), CoreError> {
        let default_scopes = self
            .scope_mapping_repository
            .get_default_scopes(client_id)
            .await
            .unwrap_or_default();
        let optional_scopes = self
            .scope_mapping_repository
            .get_optional_scopes(client_id)
            .await
            .unwrap_or_default();

        self.resolve_scopes_for_client(client_id, requested_scope.map(str::to_string))
            .await?;

        let requested_names: HashSet<&str> = requested_scope
            .unwrap_or_default()
            .split_whitespace()
            .collect();

        let requested_optional_scopes: Vec<ScopeDescriptor> = optional_scopes
            .into_iter()
            .filter(|scope| requested_names.contains(scope.name.as_str()))
            .map(|scope| ScopeDescriptor {
                name: scope.name,
                description: scope.description,
            })
            .collect();

        let default_scope_descriptors: Vec<ScopeDescriptor> = default_scopes
            .into_iter()
            .map(|scope| ScopeDescriptor {
                name: scope.name,
                description: scope.description,
            })
            .collect();

        Ok((default_scope_descriptors, requested_optional_scopes))
    }

    async fn client_consent_identity(
        &self,
        scope: &RealmScope,
        client_id: Uuid,
    ) -> (String, Option<String>) {
        let Some(client) = self
            .client_repository
            .get_by_id(scope.id(), client_id)
            .await
            .ok()
            .and_then(|client| client.in_realm(scope).ok())
            .map(|client| client.into_inner())
        else {
            return (String::new(), None);
        };

        let first_redirect_uri = match client.registration_source {
            ClientRegistrationSource::Dynamic => self
                .redirect_uri_repository
                .get_enabled_by_client_id(client.id)
                .await
                .ok()
                .and_then(|uris| uris.into_iter().next().map(|uri| uri.value)),
            _ => None,
        };

        let host = client_uri_host(
            client.registration_source,
            &client.client_id,
            first_redirect_uri.as_deref(),
        );

        (client.name, host)
    }

    async fn consent_gate(
        &self,
        user_id: Uuid,
        session_code: Uuid,
        auth_session: &AuthSession,
        scope: &RealmScope,
        webapp_base_url: &str,
        client: &Client,
    ) -> Result<Option<AuthenticateOutput>, CoreError> {
        if !client.consent_is_required() {
            return Ok(None);
        }

        let always_consents = client.registration_source != ClientRegistrationSource::Admin;

        let (default_scope_descriptors, requested_optional_scopes) = self
            .consent_scope_view(auth_session.client_id, auth_session.scope.as_deref())
            .await?;

        let evaluation = self
            .consent_service
            .evaluate(EvaluateConsentInput {
                realm_id: scope.id(),
                user_id,
                client_id: auth_session.client_id,
                consent_required: true,
                default_scopes: default_scope_descriptors,
                requested_optional_scopes,
                force_screen: auth_session.prompt_consent || always_consents,
            })
            .await?;

        if matches!(evaluation, ConsentEvaluation::Skip { .. }) {
            return Ok(None);
        }

        let consent_token = generate_random_token();
        let consent_token_hash = sso_token_hash(&consent_token);

        self.auth_session_repository
            .update_user_id(session_code, user_id)
            .await
            .map_err(|_| CoreError::SessionNotFound)?;
        self.auth_session_repository
            .set_consent_token_hash(session_code, consent_token_hash)
            .await
            .map_err(|_| CoreError::SessionNotFound)?;

        let redirect_url = format!(
            "{}/realms/{}/authentication/consent?consent_token={}",
            webapp_base_url.trim_end_matches('/'),
            scope.name(),
            consent_token
        );

        Ok(Some(AuthenticateOutput {
            user_id,
            status: AuthenticationStepStatus::Success,
            authorization_code: None,
            temporary_token: None,
            required_actions: Vec::new(),
            redirect_url: Some(redirect_url),
            completion: None,
            session_state: None,
            email: None,
            sso_cookie: None,
            sso_session_max_age_secs: None,
        }))
    }

    async fn auth_session_by_consent_token(
        &self,
        scope: &RealmScope,
        consent_token: &str,
        browser_session: Option<Uuid>,
    ) -> Result<AuthSession, CoreError> {
        let hash = sso_token_hash(consent_token);

        let auth_session = self
            .auth_session_repository
            .get_by_consent_token_hash(hash)
            .await
            .map_err(|_| CoreError::NotFound)?
            .ok_or(CoreError::NotFound)?
            .in_realm(scope)
            .map_err(|_| CoreError::NotFound)?
            .into_inner();

        if auth_session.expires_at <= Utc::now() {
            return Err(CoreError::NotFound);
        }

        if browser_session != Some(auth_session.id) {
            return Err(CoreError::NotFound);
        }

        Ok(auth_session)
    }

    pub async fn get_consent_view(
        &self,
        realm_name: &str,
        consent_token: &str,
        browser_session: Option<Uuid>,
    ) -> Result<ConsentRequestView, CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), realm_name).await?;
        let auth_session = self
            .auth_session_by_consent_token(&scope, consent_token, browser_session)
            .await?;

        let (default_scopes, optional_scopes) = self
            .consent_scope_view(auth_session.client_id, auth_session.scope.as_deref())
            .await?;
        let (client_name, client_uri_host) = self
            .client_consent_identity(&scope, auth_session.client_id)
            .await;

        Ok(ConsentRequestView {
            client_name,
            client_uri_host,
            default_scopes,
            optional_scopes,
        })
    }

    pub async fn decide_consent(
        &self,
        realm_name: &str,
        consent_token: &str,
        browser_session: Option<Uuid>,
        approved_scopes: Vec<String>,
    ) -> Result<ConsentRedirect, CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), realm_name).await?;
        let auth_session = self
            .auth_session_by_consent_token(&scope, consent_token, browser_session)
            .await?;

        self.auth_session_repository
            .clear_consent_token_hash(auth_session.id, sso_token_hash(consent_token))
            .await
            .map_err(|_| CoreError::NotFound)?;

        let (default_scopes, optional_scopes) = self
            .consent_scope_view(auth_session.client_id, auth_session.scope.as_deref())
            .await?;
        let default_scope_names: Vec<String> = default_scopes.into_iter().map(|s| s.name).collect();
        let requested_optional_scope_names: Vec<String> =
            optional_scopes.into_iter().map(|s| s.name).collect();

        let ttl_days = self
            .consent_service
            .decision_repository
            .get_consent_ttl_days(scope.id())
            .await?
            .map(i64::from);

        let user_id = auth_session.user_id.ok_or(CoreError::InternalServerError)?;

        let outcome = self
            .consent_service
            .decide(DecideConsentInput {
                realm_id: scope.id(),
                user_id,
                client_id: auth_session.client_id,
                default_scope_names,
                requested_optional_scope_names,
                approved_scope_names: approved_scopes,
                ttl_days,
            })
            .await?;

        match outcome {
            ConsentDecisionOutcome::Denied => Ok(ConsentRedirect {
                redirect_url: consent_error_redirect(
                    &auth_session.redirect_uri,
                    "access_denied",
                    auth_session.state.as_deref(),
                    auth_session.issuer.as_deref(),
                ),
                sso_cookie: None,
                sso_session_max_age_secs: None,
            }),
            ConsentDecisionOutcome::Approved { .. } => {
                let output = self
                    .finalize_after_consent(auth_session.id, user_id, &scope)
                    .await?;

                Ok(ConsentRedirect {
                    redirect_url: output.redirect_url.ok_or(CoreError::InternalServerError)?,
                    sso_cookie: output.sso_cookie,
                    sso_session_max_age_secs: output.sso_session_max_age_secs,
                })
            }
        }
    }

    async fn finalize_after_consent(
        &self,
        session_code: Uuid,
        user_id: Uuid,
        scope: &RealmScope,
    ) -> Result<AuthenticateOutput, CoreError> {
        let auth_session = self
            .auth_session_repository
            .get_by_session_code(session_code)
            .await
            .map_err(|_| CoreError::SessionNotFound)?
            .in_realm(scope)
            .map_err(|_| CoreError::SessionNotFound)?
            .into_inner();

        let client = self.client_of_session(scope, &auth_session).await?;

        let binding = match auth_session.user_session_id {
            Some(resumed) => {
                let session =
                    find_live_bound_session(self.user_session_repository.as_ref(), resumed, scope)
                        .await
                        .filter(|session| session.user_id == user_id)
                        .ok_or_else(|| {
                            warn!(
                                session_id = %resumed,
                                "Refusing a consent: the SSO session it resumed is gone"
                            );
                            CoreError::ReauthenticationRequired
                        })?;
                SsoSessionBinding::Keep {
                    session: Box::new(session),
                }
            }
            None => SsoSessionBinding::Open,
        };

        self.finalize_authentication(
            user_id,
            session_code,
            auth_session,
            binding.into(),
            scope,
            &client,
        )
        .await
    }

    async fn finalize_authentication(
        &self,
        user_id: Uuid,
        session_code: Uuid,
        auth_session: AuthSession,
        finalization: Finalization,
        scope: &RealmScope,
        client: &Client,
    ) -> Result<AuthenticateOutput, CoreError> {
        let authorization_code = generate_random_string();
        let Finalization {
            binding: sso_session,
            origin,
        } = finalization;

        let (sso_session, sso_cookie) = match sso_session {
            SsoSessionBinding::Resume { session, cookie } => {
                ((*session).into_inner(), Some(cookie))
            }
            SsoSessionBinding::Keep { session } => (*session, None),
            SsoSessionBinding::Open => {
                let settings = self.realm_settings_of(scope).await?;
                let lifetimes = TokenLifetimes::resolve(&settings, client);
                let persistent = auth_session.remember_me && settings.remember_me_enabled;

                let (session, cookie) = open_or_reauthenticate_session(
                    self.user_session_repository.as_ref(),
                    self.security_event_repository.as_ref(),
                    auth_session.reauth_session_id,
                    user_id,
                    scope,
                    NewSession {
                        lifetime_seconds: lifetimes.refresh_token,
                        persistent,
                        origin: &origin,
                    },
                    &auth_session.factors_of(user_id),
                )
                .await?;
                (session, Some(cookie))
            }
        };

        let sso_session_id = sso_session.id;
        let sso_session_max_age_secs = sso_session.cookie_max_age();

        self.auth_session_repository
            .complete_login(
                session_code,
                authorization_code.clone(),
                user_id,
                sso_session_id,
            )
            .await
            .map_err(|e| {
                warn!(
                    client_id = %auth_session.client_id,
                    sso_session_id = %sso_session_id,
                    error = ?e,
                    "failed to complete the login on the auth session"
                );
                CoreError::SessionNotFound
            })?;

        let completion = self.build_auth_completion(&auth_session, &authorization_code)?;

        // The interactive part of the login is over: the user is identified and
        // holds an authorization code. The flow stays open until the code is
        // exchanged for a token, which is where it is completed.
        self.flow_recorder.record_step(
            auth_session.compass_flow_id.map(FlowId),
            FlowStepName::Finalize,
            StepOutcome::success(),
        );

        Ok(AuthenticateOutput::complete(
            user_id,
            authorization_code,
            completion,
            sso_cookie,
            sso_session_max_age_secs,
        ))
    }

    async fn using_session_code(
        &self,
        scope: &RealmScope,
        client: &Client,
        auth_session: &AuthSession,
        username: &str,
        password: &str,
        base_url: &str,
    ) -> Result<AuthenticationResult, CoreError> {
        let requested_level = auth_session
            .acr_request()
            .required_level(&self.realm_settings_of(scope).await?.acr_loa_map);
        let login = self
            .verify_login(scope, client, username, password, requested_level)
            .await?;
        let user_id = login.context.user.id;

        if !login.otp_challenge_follows() && login.context.user.needs_lockout_reset() {
            let _ = self
                .user_repository
                .reset_failed_login_attempts(user_id)
                .await;
        }

        let credentials = login.context.credential_names();

        match login.pending_step {
            Some(PendingAuthStep::RequiredActions(required_actions)) => {
                let token = self
                    .issue_step_token(
                        scope,
                        &login.context.user,
                        login.context.client,
                        auth_session,
                        base_url,
                    )
                    .await?;

                Ok(AuthenticationResult {
                    code: None,
                    required_actions,
                    user_id,
                    token: Some(token),
                    credentials,
                })
            }
            Some(PendingAuthStep::OtpChallenge) => {
                let token = self
                    .issue_step_token(
                        scope,
                        &login.context.user,
                        login.context.client,
                        auth_session,
                        base_url,
                    )
                    .await?;

                Ok(AuthenticationResult {
                    code: None,
                    required_actions: Vec::new(),
                    user_id,
                    token: Some(token),
                    credentials,
                })
            }
            None => Ok(AuthenticationResult {
                code: Some(generate_random_string()),
                required_actions: Vec::new(),
                user_id,
                token: None,
                credentials,
            }),
        }
    }

    async fn find_sso_session(
        &self,
        cookie: &str,
        scope: &RealmScope,
    ) -> Result<Scoped<UserSession>, CoreError> {
        self.user_session_repository
            .find_by_sso_token_hash(&sso_token_hash(cookie))
            .await
            .map_err(|e| {
                warn!(error = ?e, "Failed to load an SSO session");
                CoreError::InternalServerError
            })?
            .in_realm(scope)?
            .ok_or(CoreError::SessionNotFound)
    }

    /// The live SSO session a `FERRISKEY_SSO` cookie names in this realm, with
    /// its user, refusing an expired session or a disabled account.
    async fn load_sso_session_user(
        &self,
        cookie: &str,
        scope: &RealmScope,
    ) -> Result<(Scoped<UserSession>, User), CoreError> {
        let session = self.find_sso_session(cookie, scope).await?;

        self.live_session_user(session, scope).await
    }

    async fn live_session_user(
        &self,
        session: Scoped<UserSession>,
        scope: &RealmScope,
    ) -> Result<(Scoped<UserSession>, User), CoreError> {
        if session.get().is_expired() {
            return Err(CoreError::SessionExpired);
        }

        let user = self
            .user_repository
            .get_by_id(session.get().user_id)
            .await
            .map_err(|_| CoreError::InternalServerError)?
            .in_realm(scope)
            .map_err(|_| CoreError::SessionNotFound)?
            .into_inner();

        if !user.enabled {
            self.record_login_failure(scope.id(), Some(user.id), "user_disabled")
                .await;
            return Err(CoreError::UserDisabled);
        }

        Ok((session, user))
    }

    pub(crate) async fn resumable_session(
        &self,
        session: Scoped<UserSession>,
        scope: &RealmScope,
        max_age: Option<i64>,
        acr_request: &AcrRequest,
        client_id: Uuid,
    ) -> Result<(Scoped<UserSession>, User, Client), CoreError> {
        let realm_id = scope.id();

        let (session, user) = self.live_session_user(session, scope).await?;

        if max_age_exceeded(session.get().authenticated_at, Utc::now(), max_age) {
            return Err(CoreError::ReauthenticationRequired);
        }

        let client = self
            .client_repository
            .get_by_id(realm_id, client_id)
            .await
            .map_err(|_| CoreError::InvalidClient)?
            .in_realm(scope)
            .map_err(|_| CoreError::InvalidClient)?
            .into_inner();

        self.enforce_maintenance_mode(realm_id, &client, user.id, &user.username)
            .await?;

        let realm_settings = self.realm_repository.get_realm_settings(realm_id).await?;

        let default_acr_loa_map = AcrLoaMap::default();
        let acr_loa_map = realm_settings
            .as_ref()
            .map_or(&default_acr_loa_map, |settings| &settings.acr_loa_map);
        let session_level = LevelOfAssurance::of(&session.get().authentication_factors);
        if !acr_request.is_satisfied_by(acr_loa_map, session_level) {
            info!(
                session_id = %session.get().id,
                level = ?session_level,
                "The SSO session is below the requested acr: the login must step up"
            );
            return Err(CoreError::ReauthenticationRequired);
        }

        let user_roles = self
            .user_role_repository
            .get_user_roles(user.id)
            .await
            .map_err(|_| CoreError::InternalServerError)?;

        let has_otp_credential = self
            .credential_repository
            .get_credentials_by_user_id(user.id)
            .await
            .map_err(|_| CoreError::GetUserCredentialsError)?
            .iter()
            .any(|cred| cred.credential_type == CredentialType::Otp);

        if mfa_policy::session_lacks_second_factor(has_otp_credential, session_level) {
            info!(
                session_id = %session.get().id,
                "The SSO session holds no second factor of an account that has one: the login must step up"
            );
            return Err(CoreError::ReauthenticationRequired);
        }

        let required_actions = resolve_refresh_required_actions(
            &user.required_actions,
            realm_settings.as_ref(),
            &user_roles,
            has_otp_credential,
        );

        if !required_actions.is_empty() {
            warn!(
                user_id = %user.id,
                ?required_actions,
                "Refusing to resume an SSO session while the account owes a required action"
            );
            return Err(CoreError::Forbidden(
                "an authentication step is still due for this user".to_string(),
            ));
        }

        Ok((session, user, client))
    }

    async fn handle_sso_session(
        &self,
        cookie: String,
        max_age: Option<i64>,
        scope: RealmScope,
        auth_session: AuthSession,
        session_code: Uuid,
        webapp_base_url: &str,
    ) -> Result<AuthenticateOutput, CoreError> {
        let realm_id = scope.id();

        let session = self.find_sso_session(&cookie, &scope).await?;
        let (session, user, client) = self
            .resumable_session(
                session,
                &scope,
                max_age,
                &auth_session.acr_request(),
                auth_session.client_id,
            )
            .await?;
        let user_session_id = session.get().id;

        if let Err(e) = self
            .user_session_repository
            .update_last_seen(&session)
            .await
        {
            warn!(session_id = %user_session_id, error = ?e, "Failed to slide the SSO session last_seen_at");
        }

        self.security_event_repository
            .store_event(
                SecurityEvent::new(
                    realm_id,
                    SecurityEventType::LoginSuccess,
                    EventStatus::Success,
                    user.id,
                )
                .with_actor(user.id, ActorType::User)
                .with_target("session".to_string(), user_session_id, None)
                .with_details(serde_json::json!({ "method": "sso_session" })),
            )
            .await
            .map_err(|e| warn!("Failed to record an SSO login in the audit log: {e}"))
            .ok();

        self.resume_into_flow(
            ResumedSession {
                user_id: user.id,
                session,
                cookie,
            },
            session_code,
            auth_session,
            &scope,
            &client,
            webapp_base_url,
        )
        .await
    }

    async fn resume_into_flow(
        &self,
        resumed: ResumedSession,
        session_code: Uuid,
        auth_session: AuthSession,
        scope: &RealmScope,
        client: &Client,
        webapp_base_url: &str,
    ) -> Result<AuthenticateOutput, CoreError> {
        let ResumedSession {
            user_id,
            session,
            cookie,
        } = resumed;

        if let Some(output) = self
            .consent_gate(
                user_id,
                session_code,
                &auth_session,
                scope,
                webapp_base_url,
                client,
            )
            .await?
        {
            self.auth_session_repository
                .bind_user_session(session_code, session.get().id)
                .await
                .map_err(|e| {
                    warn!(error = ?e, "Failed to record the session to resume after consent");
                    CoreError::SessionNotFound
                })?;

            return Ok(output);
        }

        self.finalize_authentication(
            user_id,
            session_code,
            auth_session,
            SsoSessionBinding::Resume {
                session: Box::new(session),
                cookie,
            }
            .into(),
            scope,
            client,
        )
        .await
    }

    pub(crate) async fn open_selection_auth_session(
        &self,
        scope: &RealmScope,
        session_code: Uuid,
    ) -> Result<AuthSession, CoreError> {
        let auth_session = self
            .auth_session_repository
            .get_by_session_code(session_code)
            .await
            .map_err(|e| {
                warn!("Failed to get auth session by session code: {:?}", e);
                CoreError::SessionNotFound
            })?
            .in_realm(scope)
            .map_err(|_| CoreError::InvalidSession)?
            .into_inner();

        if auth_session.expires_at < Utc::now() {
            return Err(CoreError::SessionExpired);
        }

        if auth_session.user_id.is_some() && auth_session.authenticated {
            return Err(CoreError::InvalidSession);
        }

        Ok(auth_session)
    }

    pub(crate) async fn finalize_selected_session(
        &self,
        scope: &RealmScope,
        auth_session: AuthSession,
        session_code: Uuid,
        selected: SelectedAccount,
        webapp_base_url: &str,
    ) -> Result<AuthenticateOutput, CoreError> {
        let session = self
            .find_sso_session(&selected.new_sso_secret, scope)
            .await?;
        let client = self.client_of_session(scope, &auth_session).await?;
        let rotated_secret = selected.new_sso_secret.clone();

        let mut output = self
            .resume_into_flow(
                ResumedSession {
                    user_id: selected.user_id,
                    session,
                    cookie: selected.new_sso_secret,
                },
                session_code,
                auth_session,
                scope,
                &client,
                webapp_base_url,
            )
            .await?;

        if output.sso_cookie.is_none() {
            output.sso_cookie = Some(rotated_secret);
            output.sso_session_max_age_secs = selected.cookie_max_age;
        }

        Ok(output)
    }

    pub(crate) async fn remember_reauthentication_into(
        &self,
        scope: &RealmScope,
        session_code: Uuid,
        session_id: Uuid,
    ) -> Result<String, CoreError> {
        let session =
            find_live_bound_session(self.user_session_repository.as_ref(), session_id, scope)
                .await
                .ok_or(CoreError::SessionNotFound)?;

        let user = self
            .user_repository
            .get_by_id(session.user_id)
            .await
            .map_err(|_| CoreError::InternalServerError)?
            .in_realm(scope)
            .map_err(|_| CoreError::SessionNotFound)?
            .into_inner();

        self.auth_session_repository
            .set_reauth_session(session_code, session.id)
            .await
            .map_err(|e| {
                warn!(error = ?e, "Failed to remember the session to re-authenticate into");
                CoreError::InternalServerError
            })?;

        Ok(user.username)
    }

    pub(crate) async fn session_in_scope(
        &self,
        scope: &RealmScope,
        session_id: Uuid,
    ) -> Option<UserSession> {
        self.user_session_repository
            .find_by_id(session_id)
            .await
            .ok()??
            .in_realm(scope)
            .ok()
            .map(Scoped::into_inner)
    }

    pub(crate) async fn session_id_of_sso_secret(
        &self,
        scope: &RealmScope,
        secret: &str,
    ) -> Option<Uuid> {
        self.find_sso_session(secret, scope)
            .await
            .ok()
            .map(|session| session.get().id)
    }

    pub(crate) async fn client_uuid_of(&self, scope: &RealmScope, client_id: &str) -> Option<Uuid> {
        self.client_repository
            .get_by_client_id(client_id.to_string(), scope.id())
            .await
            .ok()?
            .in_realm(scope)
            .ok()
            .map(|client| client.into_inner().id)
    }

    fn build_auth_completion(
        &self,
        auth_session: &AuthSession,
        authorization_code: &str,
    ) -> Result<AuthCompletion, CoreError> {
        format_auth_completion(auth_session, authorization_code)
    }

    async fn introspect_opaque_refresh_token(
        &self,
        token: &OpaqueRefreshToken,
        client: &Client,
        scope: &RealmScope,
    ) -> Result<TokenIntrospectionResponse, CoreError> {
        let inactive = TokenIntrospectionResponse {
            active: false,
            ..Default::default()
        };

        let stored = self
            .refresh_token_repository
            .get_by_hash(token.hash(), scope.id().into())
            .await
            .map_err(|_| CoreError::InternalServerError)?;

        let Some(stored) = stored else {
            return Ok(inactive);
        };

        if stored.client_id.as_deref() != Some(client.client_id.as_str())
            || stored.exchange_context.is_some() != token.is_exchanged()
            || !stored.status.is_active()
            || stored
                .expires_at
                .is_some_and(|expires_at| expires_at < Utc::now())
        {
            return Ok(inactive);
        }

        let effective_scope = if let Some(exchange_ctx) = stored.exchange_context.as_ref() {
            let Some(effective_scope) = self
                .exchanged_refresh_policy_effective_scope(
                    scope,
                    client,
                    exchange_ctx,
                    stored.scope.as_deref(),
                )
                .await?
            else {
                return Ok(inactive);
            };
            effective_scope
        } else {
            stored.scope
        };

        match self
            .ensure_session_binding(stored.session_id, scope.id())
            .await
        {
            Ok(session)
                if stored.exchange_context.is_none()
                    || session.as_ref().is_some_and(|s| s.sso_token_hash.is_some()) => {}
            Ok(_) | Err(CoreError::SessionRevoked) => return Ok(inactive),
            Err(error) => return Err(error),
        }

        let Ok(user) = self
            .user_repository
            .get_by_id_without_relations(stored.user_id)
            .await
        else {
            return Ok(inactive);
        };
        let Ok(user) = user.in_realm(scope) else {
            return Ok(inactive);
        };
        let user = user.into_inner();

        Ok(TokenIntrospectionResponse {
            active: true,
            scope: effective_scope,
            client_id: stored.client_id,
            username: Some(user.username),
            sub: Some(stored.user_id.to_string()),
            token_type: Some("Refresh".to_string()),
            exp: stored.expires_at.map(|expires_at| expires_at.timestamp()),
            iat: Some(stored.created_at.timestamp()),
            nbf: Some(stored.created_at.timestamp()),
            aud: stored
                .exchange_context
                .as_ref()
                .map(|ctx| IntrospectionAudience::Single(ctx.audience.clone())),
            jti: Some(stored.jti.to_string()),
            realm: Some(scope.name().to_owned()),
            ..Default::default()
        })
    }

    async fn filter_introspection_claims(
        &self,
        scope: &RealmScope,
        caller: &Client,
        claims: &mut JwtClaim,
    ) -> Result<(), CoreError> {
        filter_introspection_claims_with(
            self.client_repository.as_ref(),
            self.scope_mapping_repository.as_ref(),
            self.protocol_mapper_repository.as_ref(),
            scope,
            caller,
            claims,
        )
        .await
    }

    async fn exchanged_refresh_policy_effective_scope(
        &self,
        scope: &RealmScope,
        client: &Client,
        exchange_ctx: &RefreshTokenExchangeContext,
        stored_scope: Option<&str>,
    ) -> Result<Option<Option<String>>, CoreError> {
        if !client.enabled
            || !client.token_exchange_enabled
            || client.registration_source != ClientRegistrationSource::Admin
        {
            return Ok(None);
        }

        let policy = self
            .token_exchange_policy_repository
            .find_by_id(exchange_ctx.policy_id)
            .await
            .map_err(|_| CoreError::InternalServerError)?
            .in_realm(scope)
            .ok()
            .flatten()
            .map(Scoped::into_inner);

        let Some(policy) = policy else {
            return Ok(None);
        };

        let mode_allowed = match exchange_ctx.mode {
            TokenExchangeMode::Delegation => policy.allow_delegation,
            TokenExchangeMode::Impersonation => policy.allow_impersonation,
        };
        if policy.client_id != client.id
            || policy.target_audience != exchange_ctx.audience
            || !policy.allow_refresh_token
            || !mode_allowed
        {
            return Ok(None);
        }

        let target_active = match self
            .client_repository
            .get_by_id(scope.id(), exchange_ctx.target_client_id)
            .await
        {
            Ok(found) => found
                .in_realm(scope)
                .ok()
                .map(Scoped::into_inner)
                .is_some_and(|target| {
                    target.enabled
                        && target.id == exchange_ctx.target_client_id
                        && target.client_id == exchange_ctx.audience
                }),
            Err(CoreError::NotFound) => false,
            Err(_) => return Err(CoreError::InternalServerError),
        };
        if !target_active {
            return Ok(None);
        }

        let Ok(effective_scope) =
            resolve_exchanged_scope(None, stored_scope, policy.allowed_scopes.as_deref())
        else {
            return Ok(None);
        };
        if stored_scope.is_some_and(|s| !s.trim().is_empty()) && effective_scope.is_none() {
            return Ok(None);
        }
        Ok(Some(effective_scope))
    }

    fn claims_to_introspection_response(
        claims: JwtClaim,
        realm_name: String,
    ) -> TokenIntrospectionResponse {
        claims_to_introspection_response(claims, realm_name)
    }

    async fn verify_id_token_hint(
        &self,
        id_token_hint: &str,
        realm_id: RealmId,
        expected_issuer: &str,
    ) -> Result<IdTokenClaims, CoreError> {
        let mut validation = Validation::new(jsonwebtoken::Algorithm::RS256);
        validation.validate_aud = false;
        validation.validate_exp = false;

        let kid = jsonwebtoken::decode_header(id_token_hint)
            .map_err(|_| CoreError::InvalidToken)?
            .kid;
        let key_set = self
            .keystore_repository
            .get_key_set(realm_id)
            .await
            .map_err(|_| CoreError::InternalServerError)?;
        let jwt_key_pair = key_set
            .verification_key(kid.as_deref(), Utc::now())
            .ok_or(CoreError::InvalidToken)?;

        let token_data = jsonwebtoken::decode::<IdTokenClaims>(
            id_token_hint,
            &jwt_key_pair.decoding_key,
            &validation,
        )
        .map_err(|_| CoreError::InvalidToken)?;

        if token_data.claims.iss != expected_issuer {
            return Err(CoreError::InvalidToken);
        }

        Ok(token_data.claims)
    }

    fn append_state_to_redirect_uri(redirect_uri: &str, state: Option<&str>) -> String {
        match state {
            Some(state) if !state.is_empty() => {
                let separator = if redirect_uri.contains('?') { '&' } else { '?' };
                format!(
                    "{redirect_uri}{separator}state={}",
                    urlencoding::encode(state)
                )
            }
            _ => redirect_uri.to_string(),
        }
    }
}

impl<
    R,
    C,
    RU,
    PLRU,
    U,
    UR,
    CR,
    H,
    AS,
    KS,
    RT,
    AT,
    F,
    CSM,
    PM,
    OM,
    OR,
    OAR,
    GT,
    URA,
    MW,
    RMW,
    UAR,
    EV,
    WR,
    SER,
    USR,
    LAT,
    CO,
    CM,
    CAV,
    TEP,
> LoginAdmissionPort
    for AuthServiceImpl<
        R,
        C,
        RU,
        PLRU,
        U,
        UR,
        CR,
        H,
        AS,
        KS,
        RT,
        AT,
        F,
        CSM,
        PM,
        OM,
        OR,
        OAR,
        GT,
        URA,
        MW,
        RMW,
        UAR,
        EV,
        WR,
        SER,
        USR,
        LAT,
        CO,
        CM,
        CAV,
        TEP,
    >
where
    R: RealmRepository,
    C: ClientRepository,
    RU: RedirectUriRepository,
    PLRU: PostLogoutRedirectUriRepository,
    U: UserRepository,
    UR: UserRoleRepository,
    CR: CredentialRepository,
    H: HasherRepository,
    AS: AuthSessionRepository,
    KS: KeyStoreRepository,
    RT: RefreshTokenRepository,
    AT: AccessTokenRepository,
    F: FederationRepository,
    CSM: ClientScopeMappingRepository,
    PM: ProtocolMapperRepository,
    OM: OrganizationMemberRepository,
    OR: OrganizationRepository,
    OAR: OrganizationAttributeRepository,
    GT: GroupTokenRepository,
    URA: UserRequiredActionRepository,
    MW: MaintenanceWhitelistRepository,
    RMW: RealmMaintenanceWhitelistRepository,
    UAR: UserAttributeRepository,
    EV: EmailVerificationService,
    WR: WebhookRepository,
    SER: SecurityEventRepository,
    USR: UserSessionRepository,
    LAT: LoginActionTokenRepository,
    CO: ConsentDecisionRepository,
    CM: ClientMetadataResolver,
    CAV: ClientAssertionVerifier + ClientCertificateVerifier,
    TEP: TokenExchangePolicyRepository,
{
    async fn admit(&self, input: AdmitLoginInput) -> Result<LoginAdmission, CoreError> {
        let client = self
            .client_repository
            .get_by_id(input.scope.id(), input.auth_session.client_id)
            .await
            .map_err(|_| CoreError::InvalidClient)?
            .in_realm(&input.scope)
            .map_err(|_| CoreError::InvalidClient)?
            .into_inner();

        let user = self
            .user_repository
            .get_by_id(input.user_id)
            .await?
            .in_realm(&input.scope)?
            .into_inner();

        self.enforce_maintenance_mode(input.scope.id(), &client, user.id, &user.username)
            .await?;

        let consent = self
            .consent_gate(
                input.user_id,
                input.auth_session.id,
                &input.auth_session,
                &input.scope,
                &input.webapp_base_url,
                &client,
            )
            .await?;

        match consent {
            Some(output) => Ok(LoginAdmission::ConsentRequired {
                redirect_url: output.redirect_url.ok_or(CoreError::InternalServerError)?,
            }),
            None => Ok(LoginAdmission::Proceed),
        }
    }

    async fn owed_step(
        &self,
        user_id: Uuid,
        auth_session: &AuthSession,
        scope: &RealmScope,
        base_url: &str,
    ) -> Result<Option<OwedLoginStep>, CoreError> {
        let user = self
            .user_repository
            .get_by_id(user_id)
            .await?
            .in_realm(scope)?
            .into_inner();

        let standing = self
            .resolve_pending_auth_step(&user, scope, Some(auth_session))
            .await?;

        let Some(step) = mfa_policy::step_owed_at(
            standing.pending_step,
            standing.has_otp_credential,
            LevelOfAssurance::of(&auth_session.factors_of(user_id)),
        ) else {
            return Ok(None);
        };

        let client = self
            .client_repository
            .get_by_id(scope.id(), auth_session.client_id)
            .await
            .map_err(|_| CoreError::InvalidClient)?
            .in_realm(scope)
            .map_err(|_| CoreError::InvalidClient)?
            .into_inner();

        let step_token = self
            .issue_step_token(scope, &user, &client, auth_session, base_url)
            .await?;

        Ok(Some(OwedLoginStep { step, step_token }))
    }
}

impl<
    R,
    C,
    RU,
    PLRU,
    U,
    UR,
    CR,
    H,
    AS,
    KS,
    RT,
    AT,
    F,
    CSM,
    PM,
    OM,
    OR,
    OAR,
    GT,
    URA,
    MW,
    RMW,
    UAR,
    EV,
    WR,
    SER,
    USR,
    LAT,
    CO,
    CM,
    CAV,
    TEP,
> AuthService
    for AuthServiceImpl<
        R,
        C,
        RU,
        PLRU,
        U,
        UR,
        CR,
        H,
        AS,
        KS,
        RT,
        AT,
        F,
        CSM,
        PM,
        OM,
        OR,
        OAR,
        GT,
        URA,
        MW,
        RMW,
        UAR,
        EV,
        WR,
        SER,
        USR,
        LAT,
        CO,
        CM,
        CAV,
        TEP,
    >
where
    R: RealmRepository,
    C: ClientRepository,
    RU: RedirectUriRepository,
    PLRU: PostLogoutRedirectUriRepository,
    U: UserRepository,
    UR: UserRoleRepository,
    CR: CredentialRepository,
    H: HasherRepository,
    AS: AuthSessionRepository,
    KS: KeyStoreRepository,
    RT: RefreshTokenRepository,
    AT: AccessTokenRepository,
    F: FederationRepository,
    CSM: ClientScopeMappingRepository,
    PM: ProtocolMapperRepository,
    OM: OrganizationMemberRepository,
    OR: OrganizationRepository,
    OAR: OrganizationAttributeRepository,
    GT: GroupTokenRepository,
    URA: UserRequiredActionRepository,
    MW: MaintenanceWhitelistRepository,
    RMW: RealmMaintenanceWhitelistRepository,
    UAR: UserAttributeRepository,
    EV: EmailVerificationService,
    WR: WebhookRepository,
    SER: SecurityEventRepository,
    USR: UserSessionRepository,
    LAT: LoginActionTokenRepository,
    CO: ConsentDecisionRepository,
    CM: ClientMetadataResolver,
    CAV: ClientAssertionVerifier + ClientCertificateVerifier,
    TEP: TokenExchangePolicyRepository,
{
    async fn auth(&self, input: AuthInput) -> Result<AuthOutput, CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;
        let client = self.validate_authorization_request(&scope, &input).await?;
        let protocol = client.protocol;
        let redirect_uri = input.redirect_uri.clone();

        let flow_id = self.flow_recorder.start_flow(
            scope.realm(),
            Some(input.client_id.clone()),
            "authorization_code".to_string(),
            input.ip_address.clone(),
            input.user_agent.clone(),
        );

        let acr_request = AcrRequest::parse(input.acr_values.as_deref());
        let params = AuthSessionParams {
            realm_id: scope.id(),
            client_id: client.id,
            protocol,
            redirect_uri,
            response_type: Some(input.response_type),
            scope: Some(input.scope.unwrap_or_default()),
            state: input.state.clone(),
            nonce: input.nonce,
            user_id: None,
            code: None,
            authenticated: false,
            webauthn_challenge: None,
            webauthn_challenge_issued_at: None,
            compass_flow_id: flow_id.as_ref().map(|id| id.0),
            code_challenge: input.code_challenge,
            code_challenge_method: input.code_challenge_method,
            prompt_consent: input.prompt_consent,
            issuer: input.issuer,
            resource: input.resource,
            max_age: input.max_age,
            acr_values: acr_request.to_param(),
            acr_essential: input.acr_essential,
        };
        let session = self
            .auth_session_repository
            .create(&AuthSession::new(params))
            .await
            .map_err(|_| CoreError::SessionCreateError)?;

        self.flow_recorder
            .record_step(flow_id, FlowStepName::Authorize, StepOutcome::success());

        let login_url = format!(
            "?client_id={}&redirect_uri={}&state={}",
            urlencoding::encode(&client.client_id),
            urlencoding::encode(&input.redirect_uri),
            urlencoding::encode(&input.state.unwrap_or_default())
        );

        Ok(AuthOutput {
            login_url,
            session,
            registration_enabled: scope.user_registration_enabled(),
        })
    }

    async fn get_certs(&self, realm_name: String) -> Result<Vec<JwkKey>, CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &realm_name).await?;

        let key_set = self
            .keystore_repository
            .get_key_set(scope.id())
            .await
            .map_err(|_| CoreError::RealmKeyNotFound)?;

        key_set
            .published_at(Utc::now())
            .map(|key| {
                key.to_jwk_key()
                    .map_err(|e| CoreError::InvalidKey(e.to_string()))
            })
            .collect()
    }

    #[instrument(
        skip(self, input),
        fields(
            realm_name = %input.realm_name,
            client_id = %input.client_id,
            grant_type = ?input.grant_type,
            has_client_credential = input.client_credential.is_present(),
            has_username = input.username.is_some(),
            has_password = input.password.is_some(),
            has_code = input.code.is_some(),
            has_refresh_token = input.refresh_token.is_some()
        )
    )]
    async fn exchange_token(&self, input: ExchangeTokenInput) -> Result<JwtToken, CoreError> {
        let exchange_start = Utc::now();
        let grant_type = input.grant_type.clone();
        let is_code_grant = grant_type == GrantType::Code;

        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name)
            .instrument(info_span!("auth.exchange_token.realm_lookup"))
            .await?;

        let client = self
            .client_repository
            .get_by_client_id(input.client_id.clone(), scope.id())
            .instrument(info_span!("auth.exchange_token.client_lookup"))
            .await
            .map_err(|e| {
                warn!(
                    "Client not found for client_id {}: {:?}",
                    input.client_id, e
                );
                match e {
                    CoreError::NotFound => CoreError::ClientAuthenticationFailed,
                    other => other,
                }
            })?
            .in_realm(&scope)
            .map_err(|_| CoreError::ClientAuthenticationFailed)?
            .into_inner();

        let client_proof = authenticate_client(
            self.client_assertion_verifier.as_ref(),
            &client,
            ClientPresentation {
                credential: &input.client_credential,
                certificate: input.client_certificate.as_ref(),
            },
            ClientGrant::for_token_grant(&grant_type)?,
        )
        .await?;
        let admitted = CertificateRules::try_from(&scope)?
            .check(CertificateUse::from(&client))
            .map_err(|violation| CoreError::UnauthorizedClient(violation.to_string()))
            .and_then(|()| token_binding(&client, input.client_certificate.as_ref()));

        // The code grant continues the flow the authorize step already opened.
        // The refresh grant stays untraced for now: it fires on every token
        // renewal and would dominate the table (see #1307). The client
        // credentials grant is the same kind of machine traffic: only its
        // failures are traced.
        let is_refresh_grant = grant_type == GrantType::RefreshToken;
        let is_credentials_grant = grant_type == GrantType::Credentials;
        let credentials_client_id = is_credentials_grant.then(|| input.client_id.clone());
        let standalone_flow_id = if is_code_grant || is_refresh_grant || is_credentials_grant {
            None
        } else {
            self.flow_recorder.start_flow(
                scope.realm(),
                Some(input.client_id.clone()),
                grant_type.to_string(),
                input.ip_address.clone(),
                input.user_agent.clone(),
            )
        };

        let presented_certificate = input
            .client_certificate
            .as_ref()
            .map(Confirmation::of_certificate);

        let result = match admitted {
            Ok(confirmation) => {
                let params = GrantTypeParams {
                    realm: scope,
                    client,
                    base_url: input.base_url,
                    client_id: input.client_id,
                    client_proof,
                    code: input.code,
                    username: input.username,
                    password: input.password,
                    refresh_token: input.refresh_token,
                    redirect_uri: input.redirect_uri,
                    scope: input.scope,
                    code_verifier: input.code_verifier,
                    resource: input.resource,
                    confirmation,
                    presented_certificate,
                };

                self.authenticate_with_grant_type(grant_type, params)
                    .instrument(info_span!(
                        "auth.exchange_token.authenticate_with_grant_type"
                    ))
                    .await
            }
            Err(refused) => Err(refused),
        };

        let duration = (Utc::now() - exchange_start).num_milliseconds();
        match &result {
            Ok(_) => {
                self.flow_recorder.record_step(
                    standalone_flow_id.clone(),
                    FlowStepName::TokenExchange,
                    StepOutcome::success().with_duration(duration),
                );
                self.flow_recorder.complete_flow(
                    standalone_flow_id.clone(),
                    FlowStatus::Success,
                    duration,
                    None,
                );
            }
            Err(error) => {
                self.flow_recorder.record_step(
                    standalone_flow_id.clone(),
                    FlowStepName::TokenExchange,
                    StepOutcome::refused(error).with_duration(duration),
                );
                self.flow_recorder.complete_flow(
                    standalone_flow_id.clone(),
                    FlowStatus::Failure,
                    duration,
                    None,
                );
            }
        }

        if let (Err(error), Some(client_id)) = (&result, credentials_client_id) {
            self.trace_failed_credentials_grant(
                &input.realm_name,
                client_id,
                input.ip_address.clone(),
                input.user_agent.clone(),
                duration,
                error,
            )
            .await;
        }

        if let Err(error) = &result {
            warn!(
                error = ?error,
                "Token exchange failed"
            )
        }

        result
    }

    #[instrument(skip(self, input), fields(claims.sub = %input.claims.sub))]
    async fn authorize_request(
        &self,
        input: AuthorizeRequestInput,
    ) -> Result<AuthorizeRequestOutput, CoreError> {
        if input.claims.typ != ClaimsTyp::Bearer {
            return Err(CoreError::InvalidToken);
        }

        let realm_name =
            realm_name_from_issuer(&input.claims.iss).ok_or(CoreError::InvalidToken)?;
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), realm_name)
            .await
            .map_err(|_| CoreError::InvalidToken)?;

        let verified = self.verify_token(input.token, scope.id()).await?;

        if let Some(confirmation) = &verified.cnf
            && !confirmation.is_satisfied_by(input.client_certificate.as_ref())
        {
            return Err(CoreError::InvalidToken);
        }

        let user = self
            .user_repository
            .get_by_id(verified.sub)
            .await?
            .in_realm(&scope)
            .map_err(|_| CoreError::InvalidToken)?
            .into_inner();

        if input.usage == TokenUsage::ManagementApi {
            let authorized_party = if verified.azp.is_empty() {
                None
            } else {
                self.client_repository
                    .get_by_client_id(verified.azp.clone(), scope.id())
                    .await
                    .ok()
                    .map(|client| client.across_realms())
            };
            ensure_issued_for_management(&verified, scope.name(), authorized_party.as_ref())?;
        }

        let identity: Identity = match verified.is_service_account() {
            true => {
                let client_id = verified.client_id.ok_or(CoreError::InvalidClient)?;
                let client_id = Uuid::parse_str(&client_id).map_err(|e| {
                    tracing::error!("failed to parse client id: {:?}", e);
                    CoreError::InvalidClient
                })?;

                let client = self
                    .client_repository
                    .get_by_id(user.realm_id, client_id)
                    .await?
                    .across_realms();

                Identity::Client(client)
            }
            false => Identity::User(user),
        };

        Ok(AuthorizeRequestOutput { identity })
    }

    async fn authorize_login_action_request(
        &self,
        input: AuthorizeRequestInput,
    ) -> Result<LoginActionGrant, CoreError> {
        if input.claims.typ != ClaimsTyp::Temporary {
            return Err(CoreError::InvalidToken);
        }

        let user = self.user_repository.get_by_id(input.claims.sub).await?;

        let scope = match input.realm_name.as_deref() {
            Some(realm_name) => {
                Some(RealmScope::resolve(self.realm_repository.as_ref(), realm_name).await?)
            }
            None => None,
        };

        let user = match scope.as_ref() {
            Some(scope) => user
                .in_realm(scope)
                .map_err(|_| CoreError::InvalidToken)?
                .into_inner(),
            None => user.across_realms(),
        };

        let session_id = input
            .claims
            .additional_claims
            .get(LOGIN_ACTION_SESSION_CLAIM)
            .and_then(|value| value.as_str())
            .and_then(|raw| Uuid::parse_str(raw).ok())
            .ok_or(CoreError::InvalidToken)?;

        let auth_session = self
            .auth_session_repository
            .get_by_session_code(session_id)
            .await
            .map_err(|_| CoreError::InvalidToken)?;

        let auth_session = match scope.as_ref() {
            Some(scope) => auth_session
                .in_realm(scope)
                .map_err(|_| CoreError::InvalidToken)?
                .into_inner(),
            None => auth_session.across_realms(),
        };

        if auth_session.user_id.is_some_and(|owner| owner != user.id) {
            return Err(CoreError::InvalidToken);
        }

        if auth_session.realm_id != user.realm_id {
            warn!(
                client_id = %auth_session.client_id,
                session_realm = ?auth_session.realm_id,
                user_realm = ?user.realm_id,
                "Refusing a login action: the authorization request belongs to another realm"
            );
            return Err(CoreError::InvalidToken);
        }

        if auth_session.expires_at <= Utc::now() {
            return Err(CoreError::InvalidToken);
        }

        let jti = input.claims.jti;
        let persisted = self
            .login_action_token_repository
            .get_by_jti(jti)
            .await
            .map_err(|_| CoreError::InvalidToken)?
            .ok_or(CoreError::InvalidToken)?;

        if persisted.consumed_at.is_some() || persisted.user_id != user.id {
            return Err(CoreError::InvalidToken);
        }

        self.verify_token(input.token, user.realm_id).await?;

        let second_factor_pending = !second_factor_verified(&input.claims)
            && self
                .credential_repository
                .get_credentials_by_user_id(user.id)
                .await
                .map_err(|_| CoreError::GetUserCredentialsError)?
                .iter()
                .any(|credential| credential.credential_type == CredentialType::Otp);

        Ok(LoginActionGrant {
            identity: Identity::User(user),
            auth_session_id: auth_session.id,
            second_factor_pending,
        })
    }

    async fn issue_follow_up_login_action_token(
        &self,
        previous: JwtClaim,
        second_factor_verified: bool,
    ) -> Result<String, CoreError> {
        let auth_session_id = previous
            .additional_claims
            .get(LOGIN_ACTION_SESSION_CLAIM)
            .and_then(|value| value.as_str())
            .and_then(|raw| Uuid::parse_str(raw).ok())
            .ok_or(CoreError::InvalidToken)?;

        let user = self
            .user_repository
            .get_by_id(previous.sub)
            .await?
            .across_realms();
        let realm_id = user.realm_id;
        let settings = self
            .realm_repository
            .get_realm_settings(realm_id)
            .await
            .ok()
            .flatten();
        let lifetime = temporary_token_lifetime(settings.as_ref());

        let mut claims = JwtClaim::new(
            previous.sub,
            user.username,
            previous.iss,
            previous.aud,
            ClaimsTyp::Temporary,
            previous.azp,
            previous.email,
            previous.scope,
            lifetime,
        );
        claims.additional_claims.insert(
            LOGIN_ACTION_SESSION_CLAIM.to_string(),
            serde_json::Value::String(auth_session_id.to_string()),
        );
        if second_factor_verified {
            claims.additional_claims.insert(
                LOGIN_ACTION_SECOND_FACTOR_CLAIM.to_string(),
                serde_json::Value::Bool(true),
            );
        }

        self.login_action_token_repository
            .create(LoginActionToken {
                jti: claims.jti,
                user_id: user.id,
                realm_id: realm_id.into(),
                auth_session_id,
                expires_at: Utc::now() + Duration::seconds(lifetime),
                consumed_at: None,
            })
            .await
            .map_err(|_| CoreError::InternalServerError)?;

        Ok(self.generate_token(claims, realm_id).await?.token)
    }

    async fn authenticate(
        &self,
        input: super::entities::AuthenticateInput,
    ) -> Result<super::entities::AuthenticateOutput, CoreError> {
        self.authenticate_from(input, SessionOrigin::default())
            .await
    }

    async fn authenticate_from(
        &self,
        input: super::entities::AuthenticateInput,
        origin: SessionOrigin,
    ) -> Result<super::entities::AuthenticateOutput, CoreError> {
        let auth_session = self
            .auth_session_repository
            .get_by_session_code(input.session_code)
            .await
            .map_err(|e| {
                warn!("Failed to get auth session by session code: {:?}", e);
                CoreError::SessionNotFound
            })?;

        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;

        let auth_session = auth_session
            .in_realm(&scope)
            .map_err(|_| CoreError::InvalidSession)?
            .into_inner();

        if auth_session.expires_at < Utc::now() {
            return Err(CoreError::SessionExpired);
        }

        if auth_session.user_id.is_some() && auth_session.authenticated {
            return Err(CoreError::InvalidSession);
        }

        match input.auth_method {
            AuthenticationMethod::SsoSession { cookie, max_age } => {
                self.handle_sso_session(
                    cookie,
                    max_age,
                    scope,
                    auth_session,
                    input.session_code,
                    &input.webapp_base_url,
                )
                .await
            }
            AuthenticationMethod::UserCredentials {
                username,
                password,
                remember_me,
            } => {
                let params = CredentialsAuthParams {
                    realm: scope,
                    session_code: input.session_code,
                    base_url: input.base_url,
                    webapp_base_url: input.webapp_base_url,
                    username,
                    password,
                    remember_me,
                };

                self.handle_user_credentials_authentication(params, auth_session, &origin)
                    .await
                    .map_err(|_| CoreError::InvalidCredentials)
            }
        }
    }

    async fn register_user(
        &self,
        url_context: RegisterUserUrlContext,
        input: RegisterUserInput,
    ) -> Result<RegisterUserOutput, CoreError> {
        let RegisterUserUrlContext {
            issuer_base_url,
            verification_base_url,
        } = url_context;

        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;
        let realm = scope.realm().clone();

        let firstname = input.first_name;
        let lastname = input.last_name;

        let email = normalize_login_email(&input.email);

        if email.is_empty() {
            return Err(CoreError::InvalidRequest);
        }

        let username = resolve_registration_username(input.username.as_deref(), &email);

        let email_verification_enabled = realm
            .settings
            .as_ref()
            .map(|s| s.email_verification_enabled)
            .unwrap_or(false);

        let resumable = self
            .resumable_registration_flow(&scope, input.session_code)
            .await?;

        if let Some((_, client)) = &resumable {
            Self::refuse_registration_in_maintenance(client)?;
        }

        self.refuse_login_identifier_collision(&realm, &username, &email)
            .await?;

        let user = self
            .user_repository
            .create_user(CreateUserRequest {
                id: None,
                client_id: None,
                email: Some(email),
                email_verified: false,
                enabled: true,
                firstname,
                lastname,
                realm_id: realm.id,
                username,
            })
            .await?;

        // create user credentials
        let hash_result = self
            .hasher_repository
            .hash_password(&input.password)
            .await
            .map_err(|e| CoreError::HashPasswordError(e.to_string()))?;

        self.credential_repository
            .create_credential(user.id, "password".into(), hash_result, "".into(), false)
            .await
            .map_err(|_| CoreError::CreateCredentialError)?;

        if email_verification_enabled {
            // Add verify_email required action
            self.user_required_action_repository
                .add_required_action(user.id, RequiredAction::VerifyEmail)
                .await
                .map_err(|e| {
                    tracing::error!(user_id = %user.id, error = %e, "Failed to add VerifyEmail required action");
                    CoreError::InternalServerError
                })?;

            if let Err(err) = self
                .email_verification_service
                .send_verification_email(
                    user.id,
                    input.realm_name,
                    verification_base_url,
                    input.user_agent,
                )
                .await
            {
                // Avoid leaving behind an unverified user that can no longer re-register.
                let registered = Unscoped::new(user.clone()).in_realm(&scope);

                if let Ok(registered) = registered
                    && let Err(cleanup_err) = self.user_repository.delete_user(&registered).await
                {
                    warn!(
                        user_id = %user.id,
                        error = %cleanup_err,
                        "Failed to roll back user after verification email delivery error"
                    );
                }

                return Err(err);
            }

            self.security_event_repository
                .store_event(
                    SecurityEvent::new(
                        realm.id,
                        SecurityEventType::UserCreated,
                        EventStatus::Success,
                        user.id,
                    )
                    .with_target("user".to_string(), user.id, None),
                )
                .await
                .map_err(|err| warn!("Failed to store UserCreated security event: {}", err))
                .ok();

            self.webhook_repository
                .notify(
                    realm.id,
                    WebhookPayload::new(
                        WebhookTrigger::UserCreated,
                        realm.id.into(),
                        Some(user.clone()),
                    ),
                )
                .await
                .map_err(|err| warn!("Failed to notify UserCreated webhook: {}", err))
                .ok();

            return Ok(RegisterUserOutput::PendingAction {
                message: "Please check your email to verify your account.".to_string(),
                user_id: user.id,
            });
        }

        self.security_event_repository
            .store_event(
                SecurityEvent::new(
                    realm.id,
                    SecurityEventType::UserCreated,
                    EventStatus::Success,
                    user.id,
                )
                .with_target("user".to_string(), user.id, None),
            )
            .await
            .map_err(|err| warn!("Failed to store UserCreated security event: {}", err))
            .ok();

        self.webhook_repository
            .notify(
                realm.id,
                WebhookPayload::new(
                    WebhookTrigger::UserCreated,
                    realm.id.into(),
                    Some(user.clone()),
                ),
            )
            .await
            .map_err(|err| warn!("Failed to notify UserCreated webhook: {}", err))
            .ok();

        let pending_step = self
            .resolve_pending_auth_step(
                &user,
                &scope,
                resumable.as_ref().map(|(auth_session, _)| auth_session),
            )
            .await?
            .pending_step;

        // If the registration happened inside an active OIDC authorization flow
        // (a FERRISKEY_SESSION cookie was present), resume that flow by
        // finalizing the auth session and returning the redirect URL back to
        // the original client, mirroring the behavior of the login handler.
        if let Some(session_code) = input.session_code
            && let Some((mut auth_session, client)) = resumable
            && pending_step.is_none()
        {
            // The password the user just chose is the factor of this login.
            let password = VerifiedFactor::now(user.id, AuthenticationFactor::Password);
            self.auth_session_repository
                .record_verified_factor(auth_session.id, password)
                .await
                .map_err(|e| {
                    warn!(user_id = %user.id, error = ?e, "Failed to record the registration password on the login");
                    CoreError::InternalServerError
                })?;
            auth_session.verified_factors.push(password);

            let output = match self
                .consent_gate(
                    user.id,
                    session_code,
                    &auth_session,
                    &scope,
                    &verification_base_url,
                    &client,
                )
                .await?
            {
                Some(pending) => pending,
                None => {
                    self.finalize_authentication(
                        user.id,
                        session_code,
                        auth_session,
                        SsoSessionBinding::Open.into(),
                        &scope,
                        &client,
                    )
                    .await?
                }
            };
            let redirect_url = output.redirect_url.ok_or(CoreError::InternalServerError)?;
            let sso_cookie = output.sso_cookie.map(|secret| RegistrationSsoCookie {
                secret,
                max_age_secs: output.sso_session_max_age_secs,
            });
            return Ok(RegisterUserOutput::Redirect {
                url: redirect_url,
                sso_cookie,
            });
        }

        if let Some(step) = pending_step {
            return Ok(RegisterUserOutput::PendingAction {
                message: pending_step_message(&step),
                user_id: user.id,
            });
        }

        let token = self
            .generate_tokens_for_user(GenerateTokensForUserInput {
                user_id: user.id,
                realm_id: realm.id.into(),
                base_url: issuer_base_url,
                client_id: None,
                scope: None,
                confirmation: None,
                browser_login_completed: false,
            })
            .await?;

        Ok(RegisterUserOutput::Authenticated(token))
    }

    async fn get_userinfo(
        &self,
        identity: Identity,
        input: GetUserInfoInput,
    ) -> Result<UserInfoResponse, CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;

        let user = match identity {
            Identity::User(user) => Unscoped::new(user),
            Identity::Client(client) => self.user_repository.get_by_id(client.id).await?,
        }
        .in_realm(&scope)
        .map_err(|_| CoreError::InvalidToken)?
        .into_inner();

        let scopes = input
            .claims
            .scope
            .as_ref()
            .map(|s| s.split_whitespace().map(String::from).collect::<Vec<_>>())
            .unwrap_or_default();

        let contains_openid = scopes.contains(&"openid".to_string());
        if scopes.is_empty() || !contains_openid {
            return Err(CoreError::InvalidToken);
        }

        let mut response = UserInfoResponse {
            sub: user.id.to_string(),
            ..Default::default()
        };

        if scopes.contains(&"profile".to_string()) {
            response.name = Some(format!(
                "{} {}",
                user.firstname.as_deref().unwrap_or(""),
                user.lastname.as_deref().unwrap_or("")
            ));
            response.given_name = user.firstname.clone();
            response.family_name = user.lastname.clone();
            response.preferred_username = Some(user.username.clone());
        }

        if scopes.contains(&"email".to_string()) {
            response.email = user.email.clone();
            response.email_verified = Some(user.email_verified);
        }

        Ok(response)
    }

    async fn introspect_token(
        &self,
        input: IntrospectTokenInput,
    ) -> Result<TokenIntrospectionResponse, CoreError> {
        let inactive = TokenIntrospectionResponse {
            active: false,
            ..Default::default()
        };

        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;

        let client = self
            .client_repository
            .get_by_client_id(input.client_id.clone(), scope.id())
            .await
            .map_err(|_| CoreError::ClientAuthenticationFailed)?
            .in_realm(&scope)?
            .into_inner();

        authenticate_client(
            self.client_assertion_verifier.as_ref(),
            &client,
            ClientPresentation {
                credential: &input.client_credential,
                certificate: input.client_certificate.as_ref(),
            },
            ClientGrant::Introspection,
        )
        .await?;
        CertificateRules::try_from(&scope)?
            .on_authentication()
            .check(CertificateUse::from(&client))
            .map_err(|violation| CoreError::UnauthorizedClient(violation.to_string()))?;

        let token = input.token;

        if let Ok(PresentedRefreshToken::Opaque(opaque)) = PresentedRefreshToken::parse(&token) {
            return self
                .introspect_opaque_refresh_token(&opaque, &client, &scope)
                .await;
        }

        let token_hash = hex::encode(Sha256::digest(token.as_bytes()));

        // Opaque token support: prefer DB lookup by hash. This also enables immediate revocation.
        let stored = self
            .access_token_repository
            .get_by_token_hash(token_hash.clone())
            .await
            .map_err(|_| CoreError::InternalServerError)?
            .in_realm(&scope);

        let Ok(stored) = stored else {
            return Ok(inactive);
        };

        if let Some(stored) = stored {
            let stored = stored.into_inner();

            if stored.revoked {
                return Ok(inactive);
            }

            if let Some(expires_at) = stored.expires_at
                && expires_at < Utc::now()
            {
                return Ok(inactive);
            }

            let mut claims: JwtClaim = serde_json::from_value(stored.claims)
                .map_err(|_| CoreError::InternalServerError)?;

            match self.ensure_session_binding(claims.sid, scope.id()).await {
                Ok(_) => {}
                Err(CoreError::SessionRevoked) => return Ok(inactive),
                Err(error) => return Err(error),
            }

            self.filter_introspection_claims(&scope, &client, &mut claims)
                .await?;

            return Ok(Self::claims_to_introspection_response(
                claims,
                scope.name().to_owned(),
            ));
        }

        // Backward-compatible JWT introspection: validate signature + expiry even if not persisted.
        let parts: Vec<&str> = token.split('.').collect();
        if parts.len() != 3 {
            return Ok(inactive);
        }

        let mut claims = match self.verify_token(token.clone(), scope.id()).await {
            Ok(c) => c,
            Err(_) => return Ok(inactive),
        };

        if matches!(claims.typ, ClaimsTyp::Temporary | ClaimsTyp::Id) {
            return Ok(inactive);
        }

        // If the token is a refresh token (or hinted as such), enforce refresh token repository checks.
        if input.token_type_hint.as_deref() == Some("refresh_token")
            || matches!(claims.typ, ClaimsTyp::Refresh | ClaimsTyp::ExchangedRefresh)
        {
            if claims.azp != client.client_id {
                return Ok(inactive);
            }

            let (mut verified_claims, stored) = match self
                .verify_refresh_token(token, scope.id())
                .await
            {
                Ok((c, stored, session))
                    if stored.status.is_active()
                        && (c.typ == ClaimsTyp::ExchangedRefresh)
                            == stored.exchange_context.is_some()
                        && (stored.exchange_context.is_none()
                            || session.as_ref().is_some_and(|s| s.sso_token_hash.is_some())) =>
                {
                    (c, stored)
                }
                _ => return Ok(inactive),
            };

            if let Some(exchange_ctx) = stored.exchange_context.as_ref() {
                let Some(effective_scope) = self
                    .exchanged_refresh_policy_effective_scope(
                        &scope,
                        &client,
                        exchange_ctx,
                        stored.scope.as_deref(),
                    )
                    .await?
                else {
                    return Ok(inactive);
                };
                verified_claims.scope = effective_scope;
            }

            claims = verified_claims;
        }

        self.filter_introspection_claims(&scope, &client, &mut claims)
            .await?;

        Ok(Self::claims_to_introspection_response(
            claims,
            scope.name().to_owned(),
        ))
    }

    async fn revoke_token(&self, input: RevokeTokenInput) -> Result<(), CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;

        let client = self
            .client_repository
            .get_by_client_id(input.client_id.clone(), scope.id())
            .await
            .map_err(|_| CoreError::ClientAuthenticationFailed)?
            .in_realm(&scope)
            .map_err(|_| CoreError::ClientAuthenticationFailed)?
            .into_inner();

        authenticate_client(
            self.client_assertion_verifier.as_ref(),
            &client,
            ClientPresentation {
                credential: &input.client_credential,
                certificate: input.client_certificate.as_ref(),
            },
            ClientGrant::Revocation,
        )
        .await?;

        match PresentedRefreshToken::parse(&input.token) {
            Ok(PresentedRefreshToken::Opaque(opaque)) => {
                self.refresh_token_repository
                    .revoke_by_hash(opaque.hash(), &input.client_id, scope.id().into())
                    .await
                    .map_err(|_| CoreError::InternalServerError)?;
                return Ok(());
            }
            Err(_) => return Ok(()),
            Ok(PresentedRefreshToken::Legacy(_)) => {}
        }

        let claims = match self.verify_token(input.token.clone(), scope.id()).await {
            Ok(claims) => claims,
            // RFC 7009 behavior: revocation is idempotent and should not reveal token validity.
            Err(CoreError::InvalidToken)
            | Err(CoreError::ExpiredToken)
            | Err(CoreError::TokenValidationError(_))
            | Err(CoreError::TokenParsingError(_))
            | Err(CoreError::SessionRevoked) => return Ok(()),
            Err(e) => return Err(e),
        };

        // Avoid cross-client revocation: only allow a client to revoke its own tokens.
        if claims.azp != input.client_id {
            return Ok(());
        }

        match claims.typ {
            ClaimsTyp::Refresh | ClaimsTyp::ExchangedRefresh => {
                self.refresh_token_repository
                    .revoke_by_jti(claims.jti)
                    .await
                    .map_err(|_| CoreError::InternalServerError)?;
            }
            ClaimsTyp::Bearer => {
                let token_hash = hex::encode(Sha256::digest(input.token.as_bytes()));
                let expires_at = claims
                    .exp
                    .and_then(|exp| Utc.timestamp_opt(exp, 0).single());
                let stored_claims =
                    serde_json::to_value(&claims).map_err(|_| CoreError::InternalServerError)?;
                self.access_token_repository
                    .revoke_by_token_hash(
                        token_hash,
                        Some(claims.jti),
                        claims.sub,
                        scope.id(),
                        expires_at,
                        stored_claims,
                    )
                    .await
                    .map_err(|_| CoreError::InternalServerError)?;
            }
            ClaimsTyp::Temporary => {}
            ClaimsTyp::Id => {}
        }

        Ok(())
    }

    async fn end_session(&self, input: EndSessionInput) -> Result<EndSessionOutput, CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;

        let id_token_claims = if let Some(id_token_hint) = input.id_token_hint.as_deref() {
            match self
                .verify_id_token_hint(id_token_hint, scope.id(), &input.expected_issuer)
                .await
            {
                Ok(claims) => Some(claims),
                Err(e) if input.post_logout_redirect_uri.is_none() => {
                    // Keep logout robust for local-session logout when a stale/invalid id_token_hint is sent.
                    tracing::warn!(
                        "Ignoring invalid id_token_hint for non-redirect logout: {:?}",
                        e
                    );
                    None
                }
                Err(e) => return Err(e),
            }
        } else {
            None
        };

        let token_client_id = id_token_claims
            .as_ref()
            .and_then(|claims| claims.azp.clone())
            .or_else(|| {
                id_token_claims.as_ref().and_then(|claims| {
                    if claims.aud.contains(' ') {
                        None
                    } else {
                        Some(claims.aud.clone())
                    }
                })
            });

        if let (Some(client_id), Some(token_client_id)) = (&input.client_id, &token_client_id)
            && client_id != token_client_id
        {
            warn!(
                "Logout rejected: client_id does not match id_token_hint (client_id={}, token_client_id={})",
                client_id, token_client_id
            );
            return Err(CoreError::InvalidRequest);
        }

        let hinted_session = match id_token_claims.as_ref().and_then(|claims| {
            claims
                .sid
                .as_deref()
                .and_then(|sid| Uuid::parse_str(sid).ok())
                .map(|session_id| (session_id, claims.sub))
        }) {
            Some((session_id, user_id)) => self
                .user_session_repository
                .find_by_id(session_id)
                .await
                .map_err(|e| {
                    warn!(session_id = %session_id, error = ?e, "Failed to load the session a logout names");
                    CoreError::InternalServerError
                })?
                .in_realm(&scope)?
                .map(|session| (session, user_id)),
            None => None,
        };

        let mut ended_session_id = None;

        if let Some((session, user_id)) = hinted_session {
            self.revoke_session_cascade(&session, scope.id(), user_id)
                .await?;
            ended_session_id = Some(session.get().id);
        } else if let Some(cookie) = input.sso_cookie.as_deref() {
            let session = self
                .user_session_repository
                .find_by_sso_token_hash(&sso_token_hash(cookie))
                .await
                .map_err(|e| {
                    warn!(error = ?e, "Failed to load the session an SSO cookie names");
                    CoreError::InternalServerError
                })?
                .in_realm(&scope)?;

            if let Some(session) = session {
                let user_id = session.get().user_id;
                self.revoke_session_cascade(&session, scope.id(), user_id)
                    .await?;
                ended_session_id = Some(session.get().id);
            }
        }

        if let Some(post_logout_redirect_uri) = input.post_logout_redirect_uri {
            let resolved_client_id = input
                .client_id
                .or(token_client_id)
                .ok_or(CoreError::InvalidRequest)?;

            let client = self
                .client_repository
                .get_by_client_id(resolved_client_id, scope.id())
                .await?
                .in_realm(&scope)?
                .into_inner();

            let enabled_redirect_uris = self
                .post_logout_redirect_uri_repository
                .get_enabled_by_client_id(client.id)
                .await?;

            if !enabled_redirect_uris
                .iter()
                .any(|uri| uri.value == post_logout_redirect_uri)
            {
                warn!(
                    "Logout rejected: post_logout_redirect_uri is not registered for client (client_id={}, uri={}, registered_enabled_count={})",
                    client.client_id,
                    post_logout_redirect_uri,
                    enabled_redirect_uris.len()
                );
                return Err(CoreError::InvalidRedirectUri);
            }

            return Ok(EndSessionOutput {
                redirect_uri: Some(Self::append_state_to_redirect_uri(
                    &post_logout_redirect_uri,
                    input.state.as_deref(),
                )),
                ended_session_id,
            });
        }

        Ok(EndSessionOutput {
            redirect_uri: None,
            ended_session_id,
        })
    }

    async fn remember_reauthentication(
        &self,
        realm_name: String,
        session_code: Uuid,
        cookie: String,
    ) -> Result<bool, CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &realm_name).await?;

        let Some(session) = self
            .user_session_repository
            .find_by_sso_token_hash(&sso_token_hash(&cookie))
            .await
            .map_err(|e| {
                warn!(error = ?e, "Failed to load an SSO session");
                CoreError::InternalServerError
            })?
            .in_realm(&scope)?
            .filter(|session| !session.get().is_expired())
        else {
            return Ok(false);
        };

        self.auth_session_repository
            .set_reauth_session(session_code, session.get().id)
            .await
            .map_err(|e| {
                warn!(error = ?e, "Failed to remember the session to re-authenticate into");
                CoreError::InternalServerError
            })?;

        Ok(true)
    }

    async fn resolve_sso_user(
        &self,
        realm_name: String,
        cookie: String,
    ) -> Result<User, CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &realm_name).await?;
        let (session, user) = self.load_sso_session_user(&cookie, &scope).await?;

        let has_otp_credential = self
            .credential_repository
            .get_credentials_by_user_id(user.id)
            .await
            .map_err(|_| CoreError::GetUserCredentialsError)?
            .iter()
            .any(|credential| credential.credential_type == CredentialType::Otp);
        let session_level = LevelOfAssurance::of(&session.get().authentication_factors);

        if mfa_policy::session_lacks_second_factor(has_otp_credential, session_level) {
            info!(
                session_id = %session.get().id,
                "The SSO session holds no second factor of an account that has one: it cannot act for the user"
            );
            return Err(CoreError::ReauthenticationRequired);
        }

        Ok(user)
    }

    async fn generate_tokens_for_user(
        &self,
        input: GenerateTokensForUserInput,
    ) -> Result<JwtToken, CoreError> {
        let realm = self
            .realm_repository
            .get_by_id(input.realm_id.into())
            .await?
            .ok_or(CoreError::InvalidRealm)?;
        let realm_scope = RealmScope::from_realm(realm);

        let lifetimes = match input.client_id {
            Some(client_uuid) => {
                self.resolve_token_lifetimes_of(&realm_scope, client_uuid)
                    .await?
            }
            None => {
                let realm_settings = self
                    .realm_repository
                    .get_realm_settings(realm_scope.id())
                    .await?
                    .ok_or(CoreError::InvalidRealm)?;
                TokenLifetimes::from_realm(&realm_settings)
            }
        };

        let user = self
            .user_repository
            .get_by_id(input.user_id)
            .await?
            .in_realm(&realm_scope)?
            .into_inner();

        if !user.enabled {
            warn!(
                user_id = %user.id,
                "Refusing to mint tokens: the account is disabled"
            );
            return Err(CoreError::Forbidden("account is disabled".to_string()));
        }

        let LoginStanding {
            pending_step,
            roles: user_roles,
            ..
        } = self
            .resolve_pending_auth_step(&user, &realm_scope, None)
            .await?;

        let refusal = if input.browser_login_completed {
            refuse_token_issuance_after_browser_login(pending_step.as_ref())
        } else {
            refuse_token_issuance_when_step_pending(pending_step.as_ref())
        };

        if let Err(error) = refusal {
            warn!(
                user_id = %user.id,
                step = ?pending_step,
                "Refusing to mint tokens: the account still owes an authentication step"
            );
            return Err(error);
        }

        let client = match input.client_id {
            Some(client_uuid) => Some(
                self.client_repository
                    .get_by_id(realm_scope.id(), client_uuid)
                    .await?
                    .in_realm(&realm_scope)?
                    .into_inner(),
            ),
            None => None,
        };

        if let Some(client) = &client {
            self.enforce_maintenance_mode(realm_scope.id(), client, user.id, &user.username)
                .await?;
        }

        let (user_session, _) = self
            .create_user_session(
                user.id,
                realm_scope.id(),
                lifetimes.refresh_token,
                false,
                &[],
            )
            .await?;

        if let Some(client) = client {
            let client_uuid = client.id;
            let confirmation = match input.confirmation {
                None if client.tls_client_certificate_bound_access_tokens => {
                    return Err(CoreError::InvalidRequest);
                }
                confirmation => confirmation,
            };
            let (scope, client_scopes) = self
                .resolve_client_scopes(client_uuid, input.scope.as_deref())
                .await?;

            let (jwt, refresh_token, id_token) = self
                .create_jwt(
                    &client_scopes,
                    &user_roles,
                    GenerateTokenInput {
                        base_url: input.base_url.clone(),
                        realm: realm_scope.clone(),
                        user_id: user.id,
                        username: user.username.clone(),
                        firstname: user.firstname.clone().unwrap_or_default(),
                        lastname: user.lastname.clone().unwrap_or_default(),
                        email_verified: user.email_verified,
                        client_id: client.client_id,
                        client_uuid,
                        email: user.email.clone().unwrap_or_default(),
                        scope: Some(scope),
                        access_token_lifetime: lifetimes.access_token,
                        refresh_token_lifetime: lifetimes.refresh_token,
                        id_token_lifetime: lifetimes.id_token,
                        nonce: None,
                        session_id: Some(user_session.id),
                        auth_time: Some(user_session.authenticated_at.timestamp()),
                        authentication: None,
                        resource: None,
                        confirmation,
                    },
                )
                .await?;

            return Ok(JwtToken::new(
                jwt.token,
                "Bearer".to_string(),
                refresh_token.token,
                lifetimes.access_token as u32,
                lifetimes.refresh_token as u32,
                None,
                id_token.map(|token| token.token),
            ));
        }

        let azp = String::new();
        let scope = None;

        let iss = format!("{}/realms/{}", input.base_url, realm_scope.name());
        let mut claims = JwtClaim::new(
            user.id,
            user.username.clone(),
            iss.clone(),
            vec![
                format!("{}-realm", realm_scope.name()),
                "account".to_string(),
            ],
            ClaimsTyp::Bearer,
            azp,
            user.email.clone(),
            scope.clone(),
            lifetimes.access_token,
        );
        claims.sid = Some(user_session.id);

        let jwt = self
            .generate_token(claims.clone(), realm_scope.id())
            .await?;

        let plan = RefreshPlan::new(self.refresh_token_format, lifetimes.refresh_token)?;
        let refresh_token = match plan.opaque_token() {
            Some(token) => token,
            None => {
                let refresh_claims = plan.claims(&claims, Some(user_session.id));
                self.generate_token(refresh_claims, realm_scope.id())
                    .await?
            }
        };

        let refresh_token_expires_at = Utc
            .timestamp_opt(refresh_token.expires_at, 0)
            .single()
            .ok_or(CoreError::InternalServerError)?;

        tokio::try_join!(self.record_participant(&claims, realm_scope.id()), async {
            self.refresh_token_repository
                .create(
                    plan.jti,
                    user.id,
                    Some(refresh_token_expires_at),
                    Some(user_session.id),
                    None,
                    plan.hash(),
                    Some(String::new()),
                    claims.scope.clone(),
                    None,
                )
                .await
                .map_err(|_| CoreError::InternalServerError)
        })
        .map_err(|e| {
            warn!(
                user_id = %user.id,
                error = ?e,
                "Failed to persist tokens generated for a user"
            );
            CoreError::InternalServerError
        })?;

        Ok(JwtToken::new(
            jwt.token,
            "Bearer".to_string(),
            refresh_token.token,
            Self::expires_in_from(jwt.expires_at),
            Self::expires_in_from(refresh_token.expires_at),
            None,
            None,
        ))
    }
}

static SIGNING_PERMITS: LazyLock<Semaphore> =
    LazyLock::new(|| Semaphore::new(thread::available_parallelism().map_or(1, usize::from)));

async fn encode_token_with_key<T: Serialize>(
    claims: &T,
    expires_at: i64,
    key_pair: &JwtKeyPair,
) -> Result<Jwt, CoreError> {
    let mut header = Header::new(jsonwebtoken::Algorithm::RS256);
    header.kid = Some(key_pair.id.to_string());
    let signing_input = signing_input(&header, claims).map_err(token_generation_error)?;

    let permit = SIGNING_PERMITS
        .acquire()
        .await
        .map_err(token_generation_error)?;
    let signer = key_pair.signer();
    let (signing_input, signature) = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        signer
            .sign_rs256(signing_input.as_bytes())
            .map(|signature| (signing_input, signature))
    })
    .await
    .map_err(token_generation_error)?
    .map_err(token_generation_error)?;

    Ok(Jwt {
        token: format!(
            "{signing_input}.{}",
            BASE64_URL_SAFE_NO_PAD.encode(signature)
        ),
        expires_at,
    })
}

fn signing_input<T: Serialize>(header: &Header, claims: &T) -> Result<String, String> {
    let header = serde_json::to_vec(header).map_err(|e| e.to_string())?;
    let claims = serde_json::to_vec(claims).map_err(|e| e.to_string())?;

    Ok(format!(
        "{}.{}",
        BASE64_URL_SAFE_NO_PAD.encode(header),
        BASE64_URL_SAFE_NO_PAD.encode(claims)
    ))
}

fn realm_name_from_issuer(issuer: &str) -> Option<&str> {
    let (_, name) = issuer.rsplit_once("/realms/")?;
    (!name.is_empty() && !name.contains('/')).then_some(name)
}

fn token_generation_error(error: impl ToString) -> CoreError {
    let message = error.to_string();
    tracing::error!("JWT generation error: {}", message);

    CoreError::TokenGenerationError(message)
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_zero_max_age_always_demands_a_new_authentication() {
        let now = chrono::Utc::now();

        assert!(super::max_age_exceeded(now, now, Some(0)));
        assert!(super::max_age_exceeded(
            now + chrono::Duration::seconds(5),
            now,
            Some(0)
        ));
    }

    #[test]
    fn a_positive_max_age_compares_whole_seconds() {
        let now = chrono::Utc::now();
        let authenticated_at = now - chrono::Duration::seconds(100);

        assert!(!super::max_age_exceeded(authenticated_at, now, None));
        assert!(!super::max_age_exceeded(authenticated_at, now, Some(100)));
        assert!(super::max_age_exceeded(authenticated_at, now, Some(99)));
    }

    #[test]
    fn sso_token_hash_is_lowercase_sha256_hex() {
        assert_eq!(
            super::sso_token_hash("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[tokio::test]
    async fn an_offloaded_signature_equals_the_library_encoding_and_verifies() {
        use ferriskey_security::jwt::entities::JwtKeyPair;
        use jsonwebtoken::{Algorithm, DecodingKey, Header, Validation};

        let (private, public) = JwtKeyPair::generate().expect("generate a key");
        let certificate =
            JwtKeyPair::self_signed_certificate(&private, "test").expect("certificate");
        let key = JwtKeyPair::from_pem(
            &private,
            &public,
            &certificate,
            Uuid::new_v4(),
            Uuid::new_v4(),
        )
        .expect("key pair");
        let claims = serde_json::json!({ "sub": "service-account", "exp": 4_102_444_800_i64 });

        let jwt = super::encode_token_with_key(&claims, 4_102_444_800, &key)
            .await
            .expect("sign");

        let mut header = Header::new(Algorithm::RS256);
        header.kid = Some(key.id.to_string());
        let reference = jsonwebtoken::encode(&header, &claims, &key.encoding_key).expect("encode");
        assert_eq!(jwt.token, reference);
        assert_eq!(jwt.expires_at, 4_102_444_800);

        let decoding = DecodingKey::from_rsa_pem(public.as_bytes()).expect("public key");
        let mut validation = Validation::new(Algorithm::RS256);
        validation.validate_aud = false;
        jsonwebtoken::decode::<serde_json::Value>(&jwt.token, &decoding, &validation)
            .expect("the signature verifies");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_signatures_all_verify_and_return_every_permit() {
        use ferriskey_security::jwt::entities::JwtKeyPair;
        use jsonwebtoken::{Algorithm, DecodingKey, Validation};

        let (private, public) = JwtKeyPair::generate().expect("generate a key");
        let certificate =
            JwtKeyPair::self_signed_certificate(&private, "test").expect("certificate");
        let key = JwtKeyPair::from_pem(
            &private,
            &public,
            &certificate,
            Uuid::new_v4(),
            Uuid::new_v4(),
        )
        .expect("key pair");
        let capacity = std::thread::available_parallelism().map_or(1, usize::from);
        let signing = (0..capacity * 4).map(|n| {
            let key = key.clone();
            tokio::spawn(async move {
                let claims = serde_json::json!({ "sub": n, "exp": 4_102_444_800_i64 });
                super::encode_token_with_key(&claims, 4_102_444_800, &key).await
            })
        });

        let decoding = DecodingKey::from_rsa_pem(public.as_bytes()).expect("public key");
        let mut validation = Validation::new(Algorithm::RS256);
        validation.validate_aud = false;
        for task in signing.collect::<Vec<_>>() {
            let jwt = task.await.expect("join").expect("sign");
            jsonwebtoken::decode::<serde_json::Value>(&jwt.token, &decoding, &validation)
                .expect("the signature verifies");
        }

        let every_permit = u32::try_from(capacity).expect("the capacity fits in a u32");
        let _every_permit = tokio::time::timeout(
            std::time::Duration::from_secs(30),
            super::SIGNING_PERMITS.acquire_many(every_permit),
        )
        .await
        .expect("every permit comes back")
        .expect("the semaphore stays open");
    }

    #[test]
    fn the_realm_is_the_last_segment_of_the_issuer() {
        use super::realm_name_from_issuer;

        assert_eq!(
            realm_name_from_issuer("https://auth.example/realms/master"),
            Some("master")
        );
        assert_eq!(
            realm_name_from_issuer("http://localhost:3333/root/realms/acme"),
            Some("acme")
        );
    }

    #[test]
    fn an_issuer_without_a_realm_names_none() {
        use super::realm_name_from_issuer;

        assert_eq!(realm_name_from_issuer(""), None);
        assert_eq!(realm_name_from_issuer("https://auth.example"), None);
        assert_eq!(realm_name_from_issuer("https://auth.example/realms/"), None);
        assert_eq!(
            realm_name_from_issuer("https://auth.example/realms/master/extra"),
            None
        );
    }

    use super::{
        auth_session_can_resume, consent_error_redirect, effective_code_resource,
        effective_refresh_resource, ensure_issued_for_management, format_auth_completion,
        format_authorization_redirect_url, narrow_scope_to_consented,
        validate_authorization_code_request,
    };
    use chrono::{Duration, Utc};
    use std::collections::HashSet;
    use uuid::Uuid;

    use crate::domain::authentication::entities::{AuthCompletion, AuthProtocol, AuthSession};
    use crate::domain::client::entities::{
        Client, ClientRegistrationSource, ClientType, MaintenanceSessionStrategy,
    };
    use crate::domain::common::entities::app_errors::CoreError;
    use crate::domain::realm::entities::RealmId;
    use ferriskey_security::jwt::entities::{ClaimsTyp, JwtClaim};

    /// Build an [`AuthSession`] with only the fields these helpers read, so the
    /// tests stay focused on redirect formatting / resume eligibility.
    fn auth_session(
        state: Option<&str>,
        redirect_uri: &str,
        expires_at: chrono::DateTime<Utc>,
        user_id: Option<Uuid>,
        authenticated: bool,
    ) -> AuthSession {
        AuthSession {
            id: Uuid::new_v4(),
            realm_id: RealmId::from(Uuid::new_v4()),
            client_id: Uuid::new_v4(),
            protocol: AuthProtocol::OpenIdConnect,
            redirect_uri: redirect_uri.to_string(),
            response_type: Some("code".to_string()),
            scope: Some("openid".to_string()),
            state: state.map(str::to_string),
            nonce: None,
            user_id,
            code: None,
            authenticated,
            created_at: Utc::now(),
            expires_at,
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

    // ---- format_authorization_redirect_url -------------------------------

    #[test]
    fn redirect_url_carries_the_percent_encoded_issuer() {
        let mut session = auth_session(
            Some("xyz"),
            "https://client.example/callback",
            Utc::now(),
            None,
            false,
        );
        session.issuer = Some("https://auth.example/realms/demo".to_string());

        assert_eq!(
            format_authorization_redirect_url(&session, "C"),
            "https://client.example/callback?code=C&state=xyz&iss=https%3A%2F%2Fauth.example%2Frealms%2Fdemo"
        );
    }

    #[test]
    fn a_consent_denial_carries_the_issuer() {
        assert_eq!(
            consent_error_redirect(
                "https://client.example/cb",
                "access_denied",
                Some("s"),
                Some("https://auth.example/realms/demo"),
            ),
            "https://client.example/cb?error=access_denied&state=s&iss=https%3A%2F%2Fauth.example%2Frealms%2Fdemo"
        );
    }

    #[test]
    fn a_code_bound_to_a_resource_refuses_another_one() {
        let allowed = vec!["https://a".to_string(), "https://b".to_string()];

        assert!(matches!(
            effective_code_resource(Some("https://a"), Some("https://b"), &allowed),
            Err(CoreError::InvalidTarget)
        ));
        assert_eq!(
            effective_code_resource(Some("https://a"), Some("https://a"), &allowed).ok(),
            Some(Some("https://a".to_string()))
        );
        assert_eq!(
            effective_code_resource(Some("https://a"), None, &allowed).ok(),
            Some(Some("https://a".to_string()))
        );
    }

    #[test]
    fn a_code_without_a_resource_takes_an_allowed_requested_one_only() {
        let allowed = vec!["https://a".to_string()];

        assert_eq!(
            effective_code_resource(None, Some("https://a"), &allowed).ok(),
            Some(Some("https://a".to_string()))
        );
        assert!(matches!(
            effective_code_resource(None, Some("https://z"), &allowed),
            Err(CoreError::InvalidTarget)
        ));
        assert_eq!(
            effective_code_resource(None, None, &allowed).ok(),
            Some(None)
        );
    }

    #[test]
    fn a_refresh_keeps_its_resource_and_refuses_any_other() {
        let allowed = vec!["https://a".to_string(), "https://b".to_string()];

        assert_eq!(
            effective_refresh_resource(Some("https://a"), None, &allowed).ok(),
            Some(Some("https://a".to_string()))
        );
        assert_eq!(
            effective_refresh_resource(Some("https://a"), Some("https://a"), &allowed).ok(),
            Some(Some("https://a".to_string()))
        );
        assert!(matches!(
            effective_refresh_resource(Some("https://a"), Some("https://b"), &allowed),
            Err(CoreError::InvalidTarget)
        ));
        assert!(matches!(
            effective_refresh_resource(None, Some("https://a"), &allowed),
            Err(CoreError::InvalidTarget)
        ));
        assert_eq!(
            effective_refresh_resource(None, None, &allowed).ok(),
            Some(None)
        );
    }

    #[test]
    fn a_refresh_refuses_a_resource_the_realm_no_longer_allows() {
        let allowed = vec!["https://b".to_string()];

        assert!(matches!(
            effective_refresh_resource(Some("https://a"), None, &allowed),
            Err(CoreError::InvalidTarget)
        ));
        assert!(matches!(
            effective_refresh_resource(Some("https://a"), Some("https://a"), &[]),
            Err(CoreError::InvalidTarget)
        ));
    }

    #[test]
    fn redirect_url_includes_state_when_present() {
        let session = auth_session(
            Some("xyz-state"),
            "https://client.example/callback",
            Utc::now(),
            None,
            false,
        );

        assert_eq!(
            format_authorization_redirect_url(&session, "AUTH_CODE"),
            "https://client.example/callback?code=AUTH_CODE&state=xyz-state"
        );
    }

    #[test]
    fn redirect_url_omits_state_when_absent() {
        // RFC 6749 §4.1.2: `state` is echoed back only when the client supplied
        // it. A missing state must neither fail the flow nor emit `&state=`.
        let session = auth_session(
            None,
            "https://client.example/callback",
            Utc::now(),
            None,
            false,
        );

        assert_eq!(
            format_authorization_redirect_url(&session, "AUTH_CODE"),
            "https://client.example/callback?code=AUTH_CODE"
        );
    }

    #[test]
    fn redirect_url_treats_empty_state_as_absent() {
        let session = auth_session(
            Some(""),
            "https://client.example/callback",
            Utc::now(),
            None,
            false,
        );

        assert_eq!(
            format_authorization_redirect_url(&session, "AUTH_CODE"),
            "https://client.example/callback?code=AUTH_CODE"
        );
    }

    #[test]
    fn redirect_url_preserves_redirect_uri_verbatim() {
        let session = auth_session(
            Some("s"),
            "https://client.example/app/oidc",
            Utc::now(),
            None,
            false,
        );

        assert_eq!(
            format_authorization_redirect_url(&session, "C"),
            "https://client.example/app/oidc?code=C&state=s"
        );
    }

    #[test]
    fn redirect_url_appends_to_an_existing_query_string() {
        // A registered redirect URI may legitimately carry query parameters. Joining
        // with `?` unconditionally produced `...?tenant=acme?code=...`, which no
        // client can parse.
        let session = auth_session(
            Some("s"),
            "https://client.example/callback?tenant=acme",
            Utc::now(),
            None,
            false,
        );

        assert_eq!(
            format_authorization_redirect_url(&session, "C"),
            "https://client.example/callback?tenant=acme&code=C&state=s"
        );
    }

    #[test]
    fn redirect_url_percent_encodes_state() {
        // `state` is echoed back verbatim from the client, so it has to be encoded
        // or it can inject extra query parameters into the callback.
        let session = auth_session(
            Some("a b&next=https://evil.example"),
            "https://client.example/callback",
            Utc::now(),
            None,
            false,
        );

        assert_eq!(
            format_authorization_redirect_url(&session, "C"),
            "https://client.example/callback?code=C&state=a%20b%26next%3Dhttps%3A%2F%2Fevil.example"
        );
    }

    #[test]
    fn an_openid_connect_session_completes_with_the_untouched_redirect_url() {
        let session = auth_session(
            Some("xyz-state"),
            "https://client.example/callback",
            Utc::now(),
            None,
            false,
        );

        assert_eq!(
            format_auth_completion(&session, "AUTH_CODE").expect("openid-connect must complete"),
            AuthCompletion::Redirect {
                url: format_authorization_redirect_url(&session, "AUTH_CODE"),
            }
        );
    }

    #[test]
    fn a_saml_session_completes_on_the_continue_endpoint_that_will_issue_the_assertion() {
        let session = AuthSession {
            protocol: AuthProtocol::Saml,
            ..auth_session(
                Some("relay"),
                "https://auth.example.com/realms/master/protocol/saml/continue",
                Utc::now(),
                None,
                false,
            )
        };

        assert_eq!(
            format_auth_completion(&session, "AUTH_CODE").expect("a saml session must complete"),
            AuthCompletion::Redirect {
                url:
                    "https://auth.example.com/realms/master/protocol/saml/continue?code=AUTH_CODE&state=relay"
                        .to_string(),
            }
        );
    }

    #[test]
    fn a_saml_session_never_completes_on_an_address_the_service_provider_chose() {
        let session = AuthSession {
            protocol: AuthProtocol::Saml,
            ..auth_session(
                None,
                "https://auth.example.com/realms/master/protocol/saml/continue",
                Utc::now(),
                None,
                false,
            )
        };

        let completion =
            format_auth_completion(&session, "AUTH_CODE").expect("a saml session must complete");

        assert_eq!(
            completion.redirect_url(),
            Some("https://auth.example.com/realms/master/protocol/saml/continue?code=AUTH_CODE"),
            "the browser is sent back to us, never straight to the assertion consumer service"
        );
    }

    // ---- auth_session_can_resume -----------------------------------------

    #[test]
    fn resume_allowed_for_fresh_unconsumed_session() {
        let now = Utc::now();
        let session = auth_session(
            Some("s"),
            "https://c/cb",
            now + Duration::minutes(5),
            None,
            false,
        );

        assert!(auth_session_can_resume(&session, session.realm_id, now));
    }

    #[test]
    fn resume_allowed_at_exact_expiry_boundary() {
        // `expires_at == now` is still live because the check is `>=`.
        let now = Utc::now();
        let session = auth_session(Some("s"), "https://c/cb", now, None, false);

        assert!(auth_session_can_resume(&session, session.realm_id, now));
    }

    #[test]
    fn resume_rejected_for_expired_session() {
        let now = Utc::now();
        let session = auth_session(
            Some("s"),
            "https://c/cb",
            now - Duration::seconds(1),
            None,
            false,
        );

        assert!(!auth_session_can_resume(&session, session.realm_id, now));
    }

    #[test]
    fn resume_rejected_for_spent_session() {
        // Already bound to a user *and* authenticated → an authorization code was
        // already minted for this request; replaying it is forbidden.
        let now = Utc::now();
        let session = auth_session(
            Some("s"),
            "https://c/cb",
            now + Duration::minutes(5),
            Some(Uuid::new_v4()),
            true,
        );

        assert!(!auth_session_can_resume(&session, session.realm_id, now));
    }

    #[test]
    fn resume_allowed_when_user_bound_but_not_yet_authenticated() {
        // Mid-flow (user_id set, authenticated still false) is not yet spent.
        let now = Utc::now();
        let session = auth_session(
            Some("s"),
            "https://c/cb",
            now + Duration::minutes(5),
            Some(Uuid::new_v4()),
            false,
        );

        assert!(auth_session_can_resume(&session, session.realm_id, now));
    }

    #[test]
    fn resume_rejected_for_a_session_opened_in_another_realm() {
        let now = Utc::now();
        let session = auth_session(
            Some("s"),
            "https://c/cb",
            now + Duration::minutes(5),
            None,
            false,
        );

        assert!(!auth_session_can_resume(
            &session,
            RealmId::from(Uuid::new_v4()),
            now
        ));
    }

    // ---- PKCE (RFC 7636) unit tests --------------------------------------

    use super::{
        pkce_request_allowed, pkce_validate_verifier, pkce_verify, unpushed_request_allowed,
    };
    use crate::domain::authentication::client_authentication::ClientProof;
    use crate::domain::authentication::value_objects::CodeChallengeMethod;

    /// RFC 7636 Appendix B: known S256 test vector.
    ///
    /// verifier  = dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk
    /// challenge = E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM
    #[test]
    fn pkce_s256_rfc7636_appendix_b_vector() {
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        let challenge = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";

        assert!(
            pkce_verify(verifier, challenge, &CodeChallengeMethod::S256),
            "RFC 7636 Appendix B S256 vector must verify"
        );
    }

    #[test]
    fn pkce_s256_wrong_verifier_rejected() {
        let challenge = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
        assert!(
            !pkce_verify(
                "wrong-verifier-123456789012345678901234567890",
                challenge,
                &CodeChallengeMethod::S256
            ),
            "Wrong verifier must not match"
        );
    }

    #[test]
    fn pkce_plain_matches_when_equal() {
        let secret = "abcdefghijklmnopqrstuvwxyz0123456789ABCDE67";
        assert!(pkce_verify(secret, secret, &CodeChallengeMethod::Plain));
    }

    #[test]
    fn pkce_plain_rejects_when_different() {
        let verifier = "abcdefghijklmnopqrstuvwxyz0123456789ABCDE67";
        let challenge = "different-challenge-abcdefghijklmnopqrstuv";
        assert!(!pkce_verify(
            verifier,
            challenge,
            &CodeChallengeMethod::Plain
        ));
    }

    #[test]
    fn validate_code_verifier_accepts_valid() {
        let min_len = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        assert_eq!(min_len.len(), 43);
        assert!(pkce_validate_verifier(min_len));
    }

    #[test]
    fn validate_code_verifier_rejects_too_short() {
        assert!(!pkce_validate_verifier("tooshort"));
    }

    #[test]
    fn validate_code_verifier_rejects_too_long() {
        let long = "a".repeat(129);
        assert!(!pkce_validate_verifier(&long));
    }

    #[test]
    fn validate_code_verifier_rejects_invalid_char() {
        // '+' is not in the unreserved set (RFC 7636 §4.1)
        assert!(!pkce_validate_verifier(
            "abcdefghijklmnopqrstuvwxyz0123456789ABCDE+7"
        ));
    }

    #[test]
    fn validate_code_verifier_accepts_all_unreserved_chars() {
        // All four special unreserved characters: - . _ ~
        // 43 chars: 26 uppercase + 4 special + 13 lowercase
        let verifier = "ABCDEFGHIJKLMNOPQRSTUVWXYZ-._~abcdefghijklm";
        assert_eq!(verifier.len(), 43);
        assert!(pkce_validate_verifier(verifier));
    }

    #[test]
    fn validate_code_verifier_accepts_128_chars() {
        let max_len = "a".repeat(128);
        assert!(pkce_validate_verifier(&max_len));
    }

    #[test]
    fn a_public_client_must_name_s256_when_it_sends_a_challenge() {
        let realm_id = RealmId::from(Uuid::new_v4());
        let mut public = confidential_client(Uuid::new_v4(), realm_id);
        public.client_type = ClientType::Public;
        public.public_client = true;

        assert!(pkce_request_allowed(&public, Some("c"), Some(&CodeChallengeMethod::S256)).is_ok());
        assert!(matches!(
            pkce_request_allowed(&public, Some("c"), None),
            Err(CoreError::PkceRequired)
        ));
        assert!(matches!(
            pkce_request_allowed(&public, Some("c"), Some(&CodeChallengeMethod::Plain)),
            Err(CoreError::PkceRequired)
        ));
        assert!(pkce_request_allowed(&public, None, None).is_ok());
    }

    #[test]
    fn a_confidential_client_keeps_the_rfc_default_unless_it_requires_pkce() {
        let confidential = confidential_client(Uuid::new_v4(), RealmId::from(Uuid::new_v4()));
        assert!(pkce_request_allowed(&confidential, Some("c"), None).is_ok());

        let mut strict = confidential;
        strict.require_pkce = true;
        assert!(pkce_request_allowed(&strict, Some("c"), None).is_err());
        assert!(pkce_request_allowed(&strict, None, None).is_err());
        assert!(pkce_request_allowed(&strict, Some("c"), Some(&CodeChallengeMethod::S256)).is_ok());
    }

    #[test]
    fn an_unpushed_request_is_refused_when_the_client_or_the_realm_requires_par() {
        let realm_id = RealmId::from(Uuid::new_v4());
        let mut realm = RealmSetting::new(realm_id, None);
        let mut client = confidential_client(Uuid::new_v4(), realm_id);

        assert!(unpushed_request_allowed(&client, &realm).is_ok());

        client.require_pushed_authorization_requests = true;
        assert!(matches!(
            unpushed_request_allowed(&client, &realm),
            Err(CoreError::PushedAuthorizationRequired)
        ));

        client.require_pushed_authorization_requests = false;
        realm.require_pushed_authorization_requests = true;
        assert!(matches!(
            unpushed_request_allowed(&client, &realm),
            Err(CoreError::PushedAuthorizationRequired)
        ));
    }

    // ---- validate_authorization_code_request -----------------------------

    const REDIRECT_URI: &str = "https://client.example/callback";

    fn confidential_client(id: Uuid, realm_id: RealmId) -> Client {
        Client {
            id,
            enabled: true,
            client_id: "app".to_string(),
            secret: Some(maskass::Masked::new("s3cr3t".to_string())),
            previous_secret: None,
            realm_id,
            protocol: AuthProtocol::OpenIdConnect,
            public_client: false,
            service_account_enabled: false,
            direct_access_grants_enabled: false,
            oauth_device_code_grant_enabled: false,
            token_exchange_enabled: false,
            require_pkce: false,
            require_pushed_authorization_requests: false,
            client_type: ClientType::Confidential,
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
            registration_source: crate::domain::client::entities::ClientRegistrationSource::Admin,
            token_endpoint_auth_method: crate::domain::client::entities::auth_method::TokenEndpointAuthMethod::ClientSecretBasic,
            jwks: None,
            jwks_uri: None,
            certificate_subject: None,
            tls_client_certificate_bound_access_tokens: false,
        }
    }

    /// A session and a client that agree on realm, client and redirect_uri, so
    /// each test can break exactly one binding.
    fn matching_pair() -> (AuthSession, Client) {
        let realm_id = RealmId::from(Uuid::new_v4());
        let client_uuid = Uuid::new_v4();

        let mut session = auth_session(
            Some("state"),
            REDIRECT_URI,
            Utc::now() + Duration::minutes(5),
            Some(Uuid::new_v4()),
            false,
        );
        session.realm_id = realm_id;
        session.client_id = client_uuid;

        (session, confidential_client(client_uuid, realm_id))
    }

    #[test]
    fn code_request_accepted_when_every_binding_matches() {
        let (session, client) = matching_pair();

        assert!(
            validate_authorization_code_request(
                &session,
                &client,
                session.realm_id,
                Some(REDIRECT_URI),
                ClientProof::Secret,
                Utc::now(),
            )
            .is_ok()
        );
    }

    #[test]
    fn code_request_rejected_without_client_authentication() {
        // The core of the CVE: a confidential client's code was redeemable with
        // no client authentication at all.
        let (session, client) = matching_pair();

        assert!(matches!(
            validate_authorization_code_request(
                &session,
                &client,
                session.realm_id,
                Some(REDIRECT_URI),
                ClientProof::None,
                Utc::now(),
            ),
            Err(CoreError::ClientAuthenticationFailed)
        ));
    }

    #[test]
    fn code_request_rejected_with_a_proof_of_another_method() {
        let (session, client) = matching_pair();

        assert!(matches!(
            validate_authorization_code_request(
                &session,
                &client,
                session.realm_id,
                Some(REDIRECT_URI),
                ClientProof::PrivateKeyJwt,
                Utc::now(),
            ),
            Err(CoreError::ClientAuthenticationFailed)
        ));
    }

    #[test]
    fn public_client_needs_no_secret() {
        let (session, mut client) = matching_pair();
        client.public_client = true;
        client.secret = None;
        client.client_type = ClientType::Public;

        assert!(
            validate_authorization_code_request(
                &session,
                &client,
                session.realm_id,
                Some(REDIRECT_URI),
                ClientProof::None,
                Utc::now(),
            )
            .is_ok()
        );
    }

    #[test]
    fn code_request_rejected_for_a_different_client() {
        // Another client in the same realm presenting someone else's code.
        let (session, mut client) = matching_pair();
        client.id = Uuid::new_v4();

        assert!(matches!(
            validate_authorization_code_request(
                &session,
                &client,
                session.realm_id,
                Some(REDIRECT_URI),
                ClientProof::Secret,
                Utc::now(),
            ),
            Err(CoreError::InvalidAuthorizationCode)
        ));
    }

    #[test]
    fn a_saml_authorization_code_is_not_redeemable_at_the_token_endpoint() {
        let (mut session, client) = matching_pair();
        session.protocol = AuthProtocol::Saml;

        assert!(matches!(
            validate_authorization_code_request(
                &session,
                &client,
                session.realm_id,
                Some(REDIRECT_URI),
                ClientProof::Secret,
                Utc::now(),
            ),
            Err(CoreError::InvalidAuthorizationCode)
        ));
    }

    #[test]
    fn code_request_rejected_for_a_different_realm() {
        // Cross-tenant redemption: the code would come back signed with the
        // target realm's key.
        let (session, client) = matching_pair();
        let other_realm = RealmId::from(Uuid::new_v4());

        assert!(matches!(
            validate_authorization_code_request(
                &session,
                &client,
                other_realm,
                Some(REDIRECT_URI),
                ClientProof::Secret,
                Utc::now(),
            ),
            Err(CoreError::InvalidAuthorizationCode)
        ));
    }

    #[test]
    fn code_request_rejected_on_redirect_uri_mismatch() {
        let (session, client) = matching_pair();

        assert!(matches!(
            validate_authorization_code_request(
                &session,
                &client,
                session.realm_id,
                Some("https://attacker.example/callback"),
                ClientProof::Secret,
                Utc::now(),
            ),
            Err(CoreError::InvalidAuthorizationCode)
        ));
    }

    #[test]
    fn code_request_rejected_when_redirect_uri_is_absent() {
        // RFC 6749 §4.1.3: the authorization request always carries a
        // redirect_uri here, so omitting it at the token endpoint is a mismatch.
        let (session, client) = matching_pair();

        assert!(matches!(
            validate_authorization_code_request(
                &session,
                &client,
                session.realm_id,
                None,
                ClientProof::Secret,
                Utc::now(),
            ),
            Err(CoreError::InvalidAuthorizationCode)
        ));
    }

    #[test]
    fn code_request_rejected_once_expired() {
        let (mut session, client) = matching_pair();
        session.expires_at = Utc::now() - Duration::seconds(1);

        assert!(matches!(
            validate_authorization_code_request(
                &session,
                &client,
                session.realm_id,
                Some(REDIRECT_URI),
                ClientProof::Secret,
                Utc::now(),
            ),
            Err(CoreError::InvalidAuthorizationCode)
        ));
    }

    #[test]
    fn code_request_rejected_for_disabled_client() {
        let (session, mut client) = matching_pair();
        client.enabled = false;

        assert!(matches!(
            validate_authorization_code_request(
                &session,
                &client,
                session.realm_id,
                Some(REDIRECT_URI),
                ClientProof::Secret,
                Utc::now(),
            ),
            Err(CoreError::ClientAuthenticationFailed)
        ));
    }

    use super::{resolve_refresh_required_actions, temporary_token_lifetime};
    use crate::domain::authentication::entities::{AuthenticateOutput, AuthenticationStepStatus};
    use crate::domain::realm::entities::RealmSetting;
    use crate::domain::role::entities::Role;
    use crate::domain::user::entities::RequiredAction;
    use ferriskey_security::jwt::entities::DEFAULT_TEMPORARY_TOKEN_LIFETIME;

    fn realm_setting(require_mfa: bool) -> RealmSetting {
        let mut s = RealmSetting::new(RealmId::from(Uuid::new_v4()), None);
        s.require_mfa = require_mfa;
        s
    }

    fn role(require_mfa: bool) -> Role {
        Role {
            id: Uuid::new_v4(),
            name: "r".to_string(),
            description: None,
            permissions: vec![],
            realm_id: RealmId::from(Uuid::new_v4()),
            client_id: None,
            client: None,
            require_mfa,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    // ---- FK-003: MFA policy re-evaluated on the refresh path --------------

    #[test]
    fn refresh_injects_configure_otp_when_realm_requires_mfa() {
        // `ConfigureOtp` is computed, never persisted, so reading
        // `user.required_actions` alone lets mandatory enrolment be skipped.
        let actions = resolve_refresh_required_actions(&[], Some(&realm_setting(true)), &[], false);

        assert_eq!(actions, vec![RequiredAction::ConfigureOtp]);
    }

    #[test]
    fn refresh_injects_configure_otp_when_a_role_requires_mfa() {
        let actions = resolve_refresh_required_actions(
            &[],
            Some(&realm_setting(false)),
            &[role(true)],
            false,
        );

        assert_eq!(actions, vec![RequiredAction::ConfigureOtp]);
    }

    #[test]
    fn refresh_requires_actions_output_carries_no_authorization_code() {
        // The security property: an enrolment-pending user gets a step token,
        // never an authorization code.
        let actions = resolve_refresh_required_actions(&[], Some(&realm_setting(true)), &[], false);
        assert!(!actions.is_empty());

        let output =
            AuthenticateOutput::requires_actions(Uuid::new_v4(), actions, "step-token".to_string());

        assert_eq!(output.status, AuthenticationStepStatus::RequiresActions);
        assert!(output.authorization_code.is_none());
        assert!(output.redirect_url.is_none());
        assert_eq!(output.required_actions, vec![RequiredAction::ConfigureOtp]);
    }

    #[test]
    fn refresh_keeps_persisted_actions_when_mfa_is_not_enforced() {
        let actions = resolve_refresh_required_actions(
            &[RequiredAction::VerifyEmail],
            Some(&realm_setting(false)),
            &[role(false)],
            false,
        );

        assert_eq!(actions, vec![RequiredAction::VerifyEmail]);
    }

    #[test]
    fn refresh_does_not_duplicate_an_already_persisted_configure_otp() {
        let actions = resolve_refresh_required_actions(
            &[RequiredAction::ConfigureOtp],
            Some(&realm_setting(true)),
            &[],
            false,
        );

        assert_eq!(actions, vec![RequiredAction::ConfigureOtp]);
    }

    #[test]
    fn refresh_adds_no_action_when_the_user_already_enrolled_an_authenticator() {
        // Enrolment is done; the OTP-challenge gate owns the prompt from here.
        let actions = resolve_refresh_required_actions(&[], Some(&realm_setting(true)), &[], true);

        assert!(actions.is_empty());
    }

    #[test]
    fn refresh_enforces_mfa_even_without_realm_settings() {
        let actions = resolve_refresh_required_actions(&[], None, &[role(true)], false);

        assert_eq!(actions, vec![RequiredAction::ConfigureOtp]);
    }

    // ---- FK-003: step tokens are short-lived ------------------------------

    #[test]
    fn temporary_lifetime_uses_the_realm_temporary_setting_not_the_access_one() {
        let mut settings = realm_setting(false);
        settings.access_token_lifetime = 3600;
        settings.temporary_token_lifetime = 120;

        assert_eq!(temporary_token_lifetime(Some(&settings)), 120);
    }

    #[test]
    fn temporary_lifetime_falls_back_to_the_temporary_default() {
        assert_eq!(
            temporary_token_lifetime(None),
            DEFAULT_TEMPORARY_TOKEN_LIFETIME
        );
    }

    use super::validate_session_binding;
    use ferriskey_domain::session::entities::UserSession;

    fn user_session(expires_at: chrono::DateTime<Utc>) -> UserSession {
        UserSession {
            id: Uuid::new_v4(),
            user_id: Uuid::new_v4(),
            realm_id: Uuid::new_v4(),
            user_agent: None,
            ip_address: None,
            created_at: Utc::now(),
            expires_at,
            last_seen_at: None,
            soft_expiry_duration: None,
            sso_token_hash: None,
            persistent: false,
            authenticated_at: chrono::Utc::now(),
            device_session_id: None,
            authentication_factors: Vec::new(),
        }
    }

    #[test]
    fn token_rejected_when_its_session_was_revoked() {
        let now = Utc::now();

        assert!(
            matches!(
                validate_session_binding(
                    Some(Uuid::new_v4()),
                    None,
                    RealmId::new(Uuid::new_v4()),
                    now
                ),
                Err(CoreError::SessionRevoked)
            ),
            "a token naming a session that no longer exists must not validate"
        );
    }

    #[test]
    fn token_rejected_when_its_session_expired() {
        let now = Utc::now();
        let session = user_session(now - Duration::seconds(1));

        assert!(
            matches!(
                validate_session_binding(
                    Some(session.id),
                    Some(&session),
                    RealmId::new(session.realm_id),
                    now
                ),
                Err(CoreError::SessionRevoked)
            ),
            "a token naming an expired session must not validate"
        );
    }

    #[test]
    fn a_revoked_session_becomes_invalid_grant_on_the_token_endpoint() {
        assert!(
            matches!(
                super::revoked_session_is_an_invalid_grant(CoreError::SessionRevoked),
                CoreError::InvalidGrant(_)
            ),
            "refreshing against a revoked session must answer 400 invalid_grant"
        );
    }

    #[test]
    fn other_refresh_failures_keep_their_own_error() {
        assert!(
            matches!(
                super::revoked_session_is_an_invalid_grant(CoreError::ExpiredToken),
                CoreError::ExpiredToken
            ),
            "only the revoked-session case is rewritten"
        );
    }

    #[test]
    fn token_without_a_sid_is_still_accepted() {
        assert!(
            validate_session_binding(None, None, RealmId::new(Uuid::new_v4()), Utc::now()).is_ok(),
            "a token that never claimed a session must keep working"
        );
    }

    #[test]
    fn token_accepted_while_its_session_lives() {
        let now = Utc::now();
        let session = user_session(now + Duration::hours(1));

        assert!(
            validate_session_binding(
                Some(session.id),
                Some(&session),
                RealmId::new(session.realm_id),
                now
            )
            .is_ok(),
            "the normal path must not regress"
        );
    }

    #[test]
    fn session_binding_holds_at_the_exact_expiry_boundary() {
        let now = Utc::now();
        let session = user_session(now);

        assert!(
            validate_session_binding(
                Some(session.id),
                Some(&session),
                RealmId::new(session.realm_id),
                now
            )
            .is_ok()
        );
    }

    #[test]
    fn token_rejected_when_its_session_belongs_to_another_realm() {
        let now = Utc::now();
        let session = user_session(now + Duration::hours(1));

        assert!(
            matches!(
                validate_session_binding(
                    Some(session.id),
                    Some(&session),
                    RealmId::new(Uuid::new_v4()),
                    now
                ),
                Err(CoreError::SessionRevoked)
            ),
            "a token naming a live session of another realm must not validate"
        );
    }

    use super::{
        refuse_token_issuance_after_browser_login, refuse_token_issuance_when_actions_pending,
        refuse_token_issuance_when_step_pending,
    };
    use crate::domain::trident::mfa_policy::{PendingAuthStep, pending_auth_step};

    fn step(
        persisted: &[RequiredAction],
        require_mfa: bool,
        has_otp_credential: bool,
        has_temporary_password: bool,
    ) -> Option<PendingAuthStep> {
        let settings = realm_setting(require_mfa);
        pending_auth_step(
            persisted,
            Some(&settings),
            &[role(false)],
            has_otp_credential,
            has_temporary_password,
            None,
        )
    }

    #[test]
    fn a_refusal_after_a_browser_login_names_no_other_flow() {
        let owed = step(&[], true, false, false);

        assert!(matches!(
            refuse_token_issuance_after_browser_login(owed.as_ref()),
            Err(CoreError::Forbidden(reason))
                if reason == "Tokens cannot be issued for this account because the required action(s) configure_otp are still owed."
        ));
        assert!(
            refuse_token_issuance_after_browser_login(step(&[], false, true, false).as_ref())
                .is_ok()
        );
        assert!(refuse_token_issuance_after_browser_login(None).is_ok());
    }

    #[test]
    fn an_admin_owing_nothing_still_gets_a_direct_grant() {
        let pending = step(&[], false, false, false);

        assert_eq!(pending, None);
        assert!(refuse_token_issuance_when_step_pending(pending.as_ref()).is_ok());
    }

    #[test]
    fn a_direct_grant_is_refused_for_a_temporary_password() {
        assert!(matches!(
            refuse_token_issuance_when_step_pending(step(&[], false, false, true).as_ref()),
            Err(CoreError::Forbidden(_))
        ));
    }

    #[test]
    fn a_direct_grant_is_refused_for_an_enrolled_authenticator() {
        assert!(matches!(
            refuse_token_issuance_when_step_pending(step(&[], false, true, false).as_ref()),
            Err(CoreError::Forbidden(_))
        ));
    }

    #[test]
    fn a_direct_grant_is_refused_when_the_realm_mandates_mfa_enrolment() {
        assert!(matches!(
            refuse_token_issuance_when_step_pending(step(&[], true, false, false).as_ref()),
            Err(CoreError::Forbidden(_))
        ));
    }

    #[test]
    fn a_direct_grant_is_refused_when_a_role_mandates_mfa_enrolment() {
        let pending = pending_auth_step(&[], None, &[role(true)], false, false, None);

        assert!(matches!(
            refuse_token_issuance_when_step_pending(pending.as_ref()),
            Err(CoreError::Forbidden(_))
        ));
    }

    #[test]
    fn a_direct_grant_is_refused_for_a_persisted_action() {
        assert!(matches!(
            refuse_token_issuance_when_step_pending(
                step(&[RequiredAction::VerifyEmail], false, false, false).as_ref()
            ),
            Err(CoreError::Forbidden(_))
        ));
    }

    #[test]
    fn a_refusal_names_the_step_and_sends_the_client_to_the_browser() {
        let Err(CoreError::Forbidden(message)) =
            refuse_token_issuance_when_step_pending(step(&[], false, false, true).as_ref())
        else {
            panic!("a temporary password must be refused");
        };

        assert!(
            message.contains("update_password"),
            "the client must learn which step is owed: {message}"
        );
        assert!(
            message.contains("authorization_code"),
            "the client must be told where to continue: {message}"
        );

        let Err(CoreError::Forbidden(otp_message)) =
            refuse_token_issuance_when_step_pending(step(&[], false, true, false).as_ref())
        else {
            panic!("an enrolled authenticator must be refused");
        };

        assert!(
            otp_message.contains("authorization_code"),
            "the client must be told where to continue: {otp_message}"
        );
    }

    #[test]
    fn auto_login_survives_a_reset_that_leaves_nothing_pending() {
        assert!(
            refuse_token_issuance_when_step_pending(step(&[], false, false, false).as_ref())
                .is_ok()
        );
    }

    #[test]
    fn auto_login_is_refused_when_a_second_factor_is_enrolled() {
        assert!(matches!(
            refuse_token_issuance_when_step_pending(step(&[], false, true, false).as_ref()),
            Err(CoreError::Forbidden(_))
        ));
    }

    #[test]
    fn a_code_grant_survives_an_otp_challenge() {
        assert!(
            refuse_token_issuance_when_actions_pending(step(&[], false, true, false).as_ref())
                .is_ok()
        );
    }

    #[test]
    fn a_code_grant_is_refused_while_actions_are_owed() {
        assert!(matches!(
            refuse_token_issuance_when_actions_pending(
                step(&[RequiredAction::VerifyEmail], false, false, false).as_ref()
            ),
            Err(CoreError::Forbidden(_))
        ));
    }

    #[test]
    fn a_code_grant_survives_an_empty_slate() {
        assert!(
            refuse_token_issuance_when_actions_pending(step(&[], false, false, false).as_ref())
                .is_ok()
        );
    }

    #[test]
    fn an_optional_scope_with_no_stored_decision_is_dropped() {
        let optional = HashSet::from(["contacts"]);
        let granted = HashSet::new();

        assert_eq!(
            narrow_scope_to_consented("openid profile contacts", &optional, &granted),
            "openid profile"
        );
    }

    #[test]
    fn an_optional_scope_the_decision_denied_is_dropped() {
        let optional = HashSet::from(["contacts", "calendar"]);
        let granted = HashSet::from(["calendar"]);

        assert_eq!(
            narrow_scope_to_consented("openid contacts calendar", &optional, &granted),
            "openid calendar"
        );
    }

    #[test]
    fn an_optional_scope_the_decision_granted_survives() {
        let optional = HashSet::from(["contacts"]);
        let granted = HashSet::from(["contacts"]);

        assert_eq!(
            narrow_scope_to_consented("openid contacts", &optional, &granted),
            "openid contacts"
        );
    }

    #[test]
    fn a_default_scope_is_never_dropped_even_without_a_decision() {
        let optional = HashSet::new();
        let granted = HashSet::new();

        assert_eq!(
            narrow_scope_to_consented("openid profile", &optional, &granted),
            "openid profile"
        );
    }

    fn claims_for(audience: &[&str], azp: &str) -> JwtClaim {
        JwtClaim::new(
            Uuid::new_v4(),
            "user".to_string(),
            "https://auth.example/realms/acme".to_string(),
            audience.iter().map(|value| value.to_string()).collect(),
            ClaimsTyp::Bearer,
            azp.to_string(),
            None,
            None,
            300,
        )
    }

    fn client_from(source: ClientRegistrationSource, enabled: bool) -> Client {
        let mut client = confidential_client(Uuid::new_v4(), RealmId::from(Uuid::new_v4()));
        client.registration_source = source;
        client.enabled = enabled;
        client
    }

    #[test]
    fn a_token_issued_for_the_realm_to_an_admin_client_may_call_the_management_api() {
        let claims = claims_for(&["acme-realm", "account"], "console");
        let client = client_from(ClientRegistrationSource::Admin, true);

        assert!(ensure_issued_for_management(&claims, "acme", Some(&client)).is_ok());
    }

    #[test]
    fn a_token_without_a_client_is_a_token_of_the_realm_itself() {
        let claims = claims_for(&["acme-realm", "account"], "");

        assert!(ensure_issued_for_management(&claims, "acme", None).is_ok());
    }

    #[test]
    fn a_token_bound_to_a_resource_server_is_refused() {
        let claims = claims_for(&["https://mcp.example/api"], "console");
        let client = client_from(ClientRegistrationSource::Admin, true);

        assert!(matches!(
            ensure_issued_for_management(&claims, "acme", Some(&client)),
            Err(CoreError::InvalidToken)
        ));
    }

    #[test]
    fn a_token_issued_for_another_realm_is_refused() {
        let claims = claims_for(&["other-realm", "account"], "console");
        let client = client_from(ClientRegistrationSource::Admin, true);

        assert!(ensure_issued_for_management(&claims, "acme", Some(&client)).is_err());
    }

    #[test]
    fn tokens_of_clients_that_registered_themselves_are_refused() {
        let claims = claims_for(&["acme-realm", "account"], "dynamic");

        for source in [
            ClientRegistrationSource::Dynamic,
            ClientRegistrationSource::MetadataDocument,
        ] {
            let client = client_from(source, true);
            assert!(
                ensure_issued_for_management(&claims, "acme", Some(&client)).is_err(),
                "{source:?}"
            );
        }
    }

    #[test]
    fn a_token_of_a_disabled_or_unknown_client_is_refused() {
        let claims = claims_for(&["acme-realm", "account"], "console");
        let disabled = client_from(ClientRegistrationSource::Admin, false);

        assert!(ensure_issued_for_management(&claims, "acme", Some(&disabled)).is_err());
        assert!(ensure_issued_for_management(&claims, "acme", None).is_err());
    }
}

#[cfg(test)]
mod client_secret_tests {
    use super::client_secret_matches;

    #[test]
    fn the_registered_secret_authenticates_the_client() {
        assert!(client_secret_matches(Some("s3cr3t"), Some("s3cr3t")));
    }

    #[test]
    fn a_different_secret_is_refused() {
        assert!(!client_secret_matches(Some("s3cr3t"), Some("s3cr3T")));
        assert!(!client_secret_matches(Some("s3cr3t"), Some("s3cr3t ")));
        assert!(!client_secret_matches(Some("s3cr3t"), Some("")));
    }

    #[test]
    fn a_confidential_client_without_a_presented_secret_is_refused() {
        assert!(!client_secret_matches(Some("s3cr3t"), None));
    }

    #[test]
    fn a_presented_secret_is_refused_when_none_is_registered() {
        assert!(!client_secret_matches(None, Some("anything")));
    }
}

#[cfg(test)]
mod password_hash_tests {
    use ferriskey_security::SecurityError;
    use ferriskey_security::crypto::password_check::{
        rehash_password_if_needed, verify_password_hash,
    };
    use mockall::predicate::eq;
    use uuid::Uuid;

    use crate::domain::credential::entities::CredentialError;
    use crate::domain::credential::ports::MockCredentialRepository;
    use crate::domain::crypto::{HashResult, MockHasherRepository};

    const LEGACY_HASH: &str = "$2a$10$legacy";

    fn argon2id_hash() -> HashResult {
        HashResult::new(
            "$argon2id$new".to_string(),
            "new_salt".to_string(),
            5,
            "argon2id".to_string(),
        )
    }

    #[tokio::test]
    async fn verify_passes_an_empty_salt_when_the_credential_has_none() {
        let mut hasher = MockHasherRepository::new();
        hasher
            .expect_verify_password()
            .withf(|password, secret_data, iterations, algorithm, salt| {
                password == "secret"
                    && secret_data == "$2a$10$hash"
                    && *iterations == 10
                    && algorithm == "bcrypt"
                    && salt.is_empty()
            })
            .times(1)
            .returning(|_, _, _, _, _| Box::pin(async { Ok(true) }));

        let is_valid = verify_password_hash(&hasher, "$2a$10$hash", None, 10, "bcrypt", "secret")
            .await
            .expect("verification should succeed");

        assert!(is_valid);
    }

    #[tokio::test]
    async fn verify_forwards_the_stored_salt() {
        let mut hasher = MockHasherRepository::new();
        hasher
            .expect_verify_password()
            .withf(|_, _, _, _, salt| salt == "stored_salt")
            .times(1)
            .returning(|_, _, _, _, _| Box::pin(async { Ok(false) }));

        let is_valid = verify_password_hash(
            &hasher,
            "$argon2id$hash",
            Some("stored_salt"),
            5,
            "argon2id",
            "secret",
        )
        .await
        .expect("verification should succeed");

        assert!(!is_valid);
    }

    #[tokio::test]
    async fn rehash_is_skipped_for_current_algorithm() {
        let mut hasher = MockHasherRepository::new();
        hasher
            .expect_needs_rehash()
            .withf(|algorithm, _| algorithm == "argon2id")
            .return_const(false);
        hasher.expect_hash_password().never();
        let mut credentials = MockCredentialRepository::new();
        credentials.expect_update_password_credential().never();

        rehash_password_if_needed(
            &hasher,
            &credentials,
            Uuid::new_v4(),
            LEGACY_HASH,
            "secret",
            "argon2id",
            false,
        )
        .await;
    }

    #[tokio::test]
    async fn rehash_replaces_a_legacy_hash_with_argon2id() {
        let user_id = Uuid::new_v4();
        let mut hasher = MockHasherRepository::new();
        hasher
            .expect_needs_rehash()
            .withf(|algorithm, _| algorithm == "bcrypt")
            .return_const(true);
        hasher
            .expect_hash_password()
            .with(eq("secret"))
            .times(1)
            .returning(|_| Box::pin(async { Ok(argon2id_hash()) }));
        let mut credentials = MockCredentialRepository::new();
        credentials
            .expect_update_password_credential()
            .withf(move |id, expected, hash_result, temporary| {
                *id == user_id
                    && expected == LEGACY_HASH
                    && hash_result.hash == "$argon2id$new"
                    && hash_result.algorithm == "argon2id"
                    && !*temporary
            })
            .times(1)
            .returning(|_, _, _, _| Box::pin(async { Ok(()) }));

        rehash_password_if_needed(
            &hasher,
            &credentials,
            user_id,
            LEGACY_HASH,
            "secret",
            "bcrypt",
            false,
        )
        .await;
    }

    #[tokio::test]
    async fn rehash_carries_the_temporary_flag_through_untouched() {
        let mut hasher = MockHasherRepository::new();
        hasher.expect_needs_rehash().return_const(true);
        hasher
            .expect_hash_password()
            .returning(|_| Box::pin(async { Ok(argon2id_hash()) }));
        let mut credentials = MockCredentialRepository::new();
        credentials
            .expect_update_password_credential()
            .withf(|_, _, _, temporary| *temporary)
            .times(1)
            .returning(|_, _, _, _| Box::pin(async { Ok(()) }));

        rehash_password_if_needed(
            &hasher,
            &credentials,
            Uuid::new_v4(),
            LEGACY_HASH,
            "secret",
            "bcrypt",
            true,
        )
        .await;
    }

    #[tokio::test]
    async fn rehash_does_not_persist_when_hashing_fails() {
        let mut hasher = MockHasherRepository::new();
        hasher.expect_needs_rehash().return_const(true);
        hasher.expect_hash_password().times(1).returning(|_| {
            Box::pin(async { Err(SecurityError::HashingError("boom".to_string())) })
        });
        let mut credentials = MockCredentialRepository::new();
        credentials.expect_update_password_credential().never();

        rehash_password_if_needed(
            &hasher,
            &credentials,
            Uuid::new_v4(),
            LEGACY_HASH,
            "secret",
            "bcrypt",
            false,
        )
        .await;
    }

    #[tokio::test]
    async fn rehash_swallows_persistence_failures() {
        let mut hasher = MockHasherRepository::new();
        hasher.expect_needs_rehash().return_const(true);
        hasher
            .expect_hash_password()
            .returning(|_| Box::pin(async { Ok(argon2id_hash()) }));
        let mut credentials = MockCredentialRepository::new();
        credentials
            .expect_update_password_credential()
            .times(1)
            .returning(|_, _, _, _| {
                Box::pin(async { Err(CredentialError::UpdateCredentialError) })
            });

        rehash_password_if_needed(
            &hasher,
            &credentials,
            Uuid::new_v4(),
            LEGACY_HASH,
            "secret",
            "bcrypt",
            false,
        )
        .await;
    }
}

#[cfg(test)]
mod bound_session_tests {
    use super::{
        NewSession, SessionOrigin, find_live_bound_session, open_or_reauthenticate_session,
        open_user_session, revoke_session_and_its_tokens,
        revoke_tokens_unless_bound_session_survived,
    };
    use crate::domain::common::entities::app_errors::CoreError;
    use crate::domain::seawatch::ports::MockSecurityEventRepository;
    use chrono::{Duration, Utc};
    use ferriskey_domain::realm::scope::{RealmScope, Unscoped};
    use ferriskey_domain::realm::{Realm, RealmId};
    use ferriskey_domain::session::entities::{SessionError, UserSession};
    use ferriskey_domain::session::ports::MockUserSessionRepository;
    use ferriskey_security::jwt::ports::{MockAccessTokenRepository, MockRefreshTokenRepository};
    use uuid::Uuid;

    fn scope(realm_id: Uuid) -> RealmScope {
        let mut realm = Realm::new("bound-session".to_string());
        realm.id = RealmId::new(realm_id);
        RealmScope::from_realm(realm)
    }

    fn live_session(realm_id: Uuid) -> UserSession {
        UserSession {
            id: Uuid::new_v4(),
            user_id: Uuid::new_v4(),
            realm_id,
            user_agent: None,
            ip_address: None,
            created_at: Utc::now(),
            expires_at: Utc::now() + Duration::hours(1),
            last_seen_at: None,
            soft_expiry_duration: None,
            sso_token_hash: Some("hash".to_string()),
            persistent: false,
            authenticated_at: chrono::Utc::now(),
            device_session_id: None,
            authentication_factors: Vec::new(),
        }
    }

    fn sessions_returning(session: Option<UserSession>) -> MockUserSessionRepository {
        let mut sessions = MockUserSessionRepository::new();
        sessions
            .expect_find_by_id()
            .return_once(move |_| Box::pin(async move { Ok(session.map(Unscoped::new)) }));
        sessions
    }

    fn scoped(
        session: UserSession,
        realm_id: Uuid,
    ) -> ferriskey_domain::realm::scope::Scoped<UserSession> {
        Unscoped::new(session)
            .in_realm(&scope(realm_id))
            .expect("a session of the scoped realm must be accepted")
    }

    #[tokio::test]
    async fn revoking_a_session_cuts_its_sso_secret_before_its_tokens() {
        let realm_id = Uuid::new_v4();
        let session = scoped(live_session(realm_id), realm_id);
        let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));

        let mut sessions = MockUserSessionRepository::new();
        let log = calls.clone();
        sessions
            .expect_clear_sso_token_hash()
            .times(1)
            .return_once(move |_| {
                log.lock().unwrap_or_else(|p| p.into_inner()).push("secret");
                Box::pin(async { Ok(()) })
            });
        let log = calls.clone();
        sessions.expect_delete().times(1).return_once(move |_| {
            log.lock().unwrap_or_else(|p| p.into_inner()).push("row");
            Box::pin(async { Ok(()) })
        });

        let mut access = MockAccessTokenRepository::new();
        let log = calls.clone();
        access
            .expect_revoke_by_session_id()
            .times(1)
            .return_once(move |_| {
                log.lock().unwrap_or_else(|p| p.into_inner()).push("tokens");
                Box::pin(async { Ok(1) })
            });
        let mut refresh = MockRefreshTokenRepository::new();
        let log = calls.clone();
        refresh
            .expect_revoke_by_session_id()
            .times(1)
            .return_once(move |_| {
                log.lock().unwrap_or_else(|p| p.into_inner()).push("tokens");
                Box::pin(async { Ok(1) })
            });

        let result = revoke_session_and_its_tokens(&sessions, &access, &refresh, &session).await;

        assert_eq!(result.ok(), Some((1, 1)));
        assert_eq!(
            *calls.lock().unwrap_or_else(|p| p.into_inner()),
            ["secret", "tokens", "tokens", "row"]
        );
    }

    #[tokio::test]
    async fn a_session_whose_secret_cannot_be_cut_is_left_alone() {
        let realm_id = Uuid::new_v4();
        let session = scoped(live_session(realm_id), realm_id);

        let mut sessions = MockUserSessionRepository::new();
        sessions
            .expect_clear_sso_token_hash()
            .return_once(|_| Box::pin(async { Err(SessionError::UpdateError) }));
        sessions.expect_delete().never();
        let mut access = MockAccessTokenRepository::new();
        access.expect_revoke_by_session_id().never();
        let mut refresh = MockRefreshTokenRepository::new();
        refresh.expect_revoke_by_session_id().never();

        let result = revoke_session_and_its_tokens(&sessions, &access, &refresh, &session).await;

        assert!(
            result.is_err(),
            "a logout whose SSO cookie still resolves must not report success"
        );
    }

    fn sessions_holding(session: UserSession) -> MockUserSessionRepository {
        let mut sessions = MockUserSessionRepository::new();
        sessions.expect_find_by_id().returning(move |_| {
            let s = session.clone();
            Box::pin(async move { Ok(Some(Unscoped::new(s))) })
        });
        sessions
    }

    fn quiet_events() -> MockSecurityEventRepository {
        let mut events = MockSecurityEventRepository::new();
        events
            .expect_store_event()
            .returning(|_| Box::pin(async { Ok(()) }));
        events
            .expect_store_events()
            .returning(|_| Box::pin(async { Ok(()) }));
        events
    }

    #[tokio::test]
    async fn signing_in_again_re_authenticates_into_the_same_session() {
        let realm_id = Uuid::new_v4();
        let session = live_session(realm_id);
        let (session_id, user_id) = (session.id, session.user_id);
        let old_hash = session.sso_token_hash.clone();

        let mut sessions = sessions_holding(session);
        sessions
            .expect_reauthenticate()
            .withf(move |s| s.get().id == session_id)
            .times(1)
            .returning(|_| Box::pin(async { Ok(()) }));
        sessions.expect_create().never();

        let (reauthenticated, cookie) = open_or_reauthenticate_session(
            &sessions,
            &quiet_events(),
            Some(session_id),
            user_id,
            &scope(realm_id),
            NewSession {
                lifetime_seconds: 3600,
                persistent: true,
                origin: &SessionOrigin::default(),
            },
            &[],
        )
        .await
        .expect("re-authentication succeeds");

        assert_eq!(
            reauthenticated.id, session_id,
            "no second session for one browser"
        );
        assert_ne!(
            reauthenticated.sso_token_hash, old_hash,
            "the cookie secret must rotate on a fresh authentication"
        );
        assert_eq!(
            reauthenticated.sso_token_hash,
            Some(super::sso_token_hash(&cookie))
        );
        assert!(reauthenticated.persistent);
        assert!((Utc::now() - reauthenticated.authenticated_at).num_seconds() < 5);
    }

    #[tokio::test]
    async fn another_account_signing_in_opens_its_own_session() {
        let realm_id = Uuid::new_v4();
        let session = live_session(realm_id);
        let session_id = session.id;

        let mut sessions = sessions_holding(session);
        sessions.expect_reauthenticate().never();
        sessions
            .expect_create()
            .times(1)
            .returning(|_| Box::pin(async { Ok(()) }));

        let (opened, _) = open_or_reauthenticate_session(
            &sessions,
            &quiet_events(),
            Some(session_id),
            Uuid::new_v4(),
            &scope(realm_id),
            NewSession {
                lifetime_seconds: 3600,
                persistent: false,
                origin: &SessionOrigin::default(),
            },
            &[],
        )
        .await
        .expect("a new session opens");

        assert_ne!(
            opened.id, session_id,
            "one user must never inherit another's session"
        );
    }

    #[tokio::test]
    async fn a_session_revoked_during_the_login_is_not_revived() {
        let realm_id = Uuid::new_v4();
        let session = live_session(realm_id);
        let (session_id, user_id) = (session.id, session.user_id);

        let mut sessions = sessions_holding(session);
        sessions
            .expect_reauthenticate()
            .times(1)
            .returning(|_| Box::pin(async { Err(SessionError::NotFound) }));
        sessions
            .expect_create()
            .times(1)
            .returning(|_| Box::pin(async { Ok(()) }));

        let (opened, _) = open_or_reauthenticate_session(
            &sessions,
            &quiet_events(),
            Some(session_id),
            user_id,
            &scope(realm_id),
            NewSession {
                lifetime_seconds: 3600,
                persistent: false,
                origin: &SessionOrigin::default(),
            },
            &[],
        )
        .await
        .expect("the login still completes into a new session");

        assert_ne!(opened.id, session_id);
    }

    #[tokio::test]
    async fn an_opened_session_records_the_browser_it_was_opened_from() {
        let mut sessions = MockUserSessionRepository::new();
        sessions
            .expect_create()
            .withf(|session| {
                session.user_agent.as_deref() == Some("Mozilla/5.0")
                    && session.ip_address.as_deref() == Some("203.0.113.9")
            })
            .times(1)
            .returning(|_| Box::pin(async { Ok(()) }));

        let origin = SessionOrigin {
            user_agent: Some("Mozilla/5.0".to_string()),
            ip_address: Some("203.0.113.9".to_string()),
        };

        open_user_session(
            &sessions,
            &quiet_events(),
            Uuid::new_v4(),
            RealmId::new(Uuid::new_v4()),
            3600,
            false,
            &origin,
            &[],
        )
        .await
        .expect("the session opens");
    }

    #[tokio::test]
    async fn an_audit_outage_does_not_fail_an_opened_session() {
        let realm_id = Uuid::new_v4();

        let mut sessions = MockUserSessionRepository::new();
        sessions
            .expect_create()
            .times(1)
            .returning(|_| Box::pin(async { Ok(()) }));

        let mut events = MockSecurityEventRepository::new();
        events
            .expect_store_events()
            .times(1)
            .returning(|_| Box::pin(async { Err(CoreError::InternalServerError) }));

        let opened = open_user_session(
            &sessions,
            &events,
            Uuid::new_v4(),
            RealmId::new(realm_id),
            3600,
            false,
            &SessionOrigin::default(),
            &[],
        )
        .await;

        let (session, cookie) = opened.expect("the session was created, so the login stands");
        assert_eq!(session.sso_token_hash, Some(super::sso_token_hash(&cookie)));
    }

    #[tokio::test]
    async fn a_live_session_is_accepted() {
        let realm_id = Uuid::new_v4();
        let session = live_session(realm_id);
        let session_id = session.id;

        let found = find_live_bound_session(
            &sessions_returning(Some(session)),
            session_id,
            &scope(realm_id),
        )
        .await;

        assert_eq!(found.map(|s| s.id), Some(session_id));
    }

    #[tokio::test]
    async fn a_session_whose_sso_secret_was_cut_is_refused() {
        let realm_id = Uuid::new_v4();
        let mut session = live_session(realm_id);
        session.sso_token_hash = None;
        let session_id = session.id;

        let found = find_live_bound_session(
            &sessions_returning(Some(session)),
            session_id,
            &scope(realm_id),
        )
        .await;

        assert!(found.is_none(), "revocation clears the secret first");
    }

    #[tokio::test]
    async fn an_expired_or_foreign_or_missing_session_is_refused() {
        let realm_id = Uuid::new_v4();

        let mut expired = live_session(realm_id);
        expired.expires_at = Utc::now() - Duration::minutes(1);
        let foreign = live_session(Uuid::new_v4());

        for session in [Some(expired), Some(foreign), None] {
            let found = find_live_bound_session(
                &sessions_returning(session),
                Uuid::new_v4(),
                &scope(realm_id),
            )
            .await;
            assert!(found.is_none());
        }
    }

    #[tokio::test]
    async fn tokens_are_kept_when_the_session_survived() {
        let realm_id = Uuid::new_v4();
        let session = live_session(realm_id);
        let session_id = session.id;

        let mut refresh = MockRefreshTokenRepository::new();
        refresh.expect_revoke_by_session_id().never();
        let mut access = MockAccessTokenRepository::new();
        access.expect_revoke_by_session_id().never();

        let result = revoke_tokens_unless_bound_session_survived(
            &sessions_returning(Some(session)),
            &refresh,
            &access,
            session_id,
            &scope(realm_id),
        )
        .await;

        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn tokens_are_revoked_when_the_session_was_revoked_meanwhile() {
        let realm_id = Uuid::new_v4();
        let session_id = Uuid::new_v4();

        let mut refresh = MockRefreshTokenRepository::new();
        refresh
            .expect_revoke_by_session_id()
            .with(mockall::predicate::eq(session_id))
            .times(1)
            .return_once(|_| Box::pin(async { Ok(1) }));
        let mut access = MockAccessTokenRepository::new();
        access
            .expect_revoke_by_session_id()
            .with(mockall::predicate::eq(session_id))
            .times(1)
            .return_once(|_| Box::pin(async { Ok(1) }));

        let result = revoke_tokens_unless_bound_session_survived(
            &sessions_returning(None),
            &refresh,
            &access,
            session_id,
            &scope(realm_id),
        )
        .await;

        assert!(matches!(result, Err(CoreError::InvalidAuthorizationCode)));
    }

    #[tokio::test]
    async fn a_failed_self_revocation_is_reported_as_an_internal_error() {
        let realm_id = Uuid::new_v4();

        let mut refresh = MockRefreshTokenRepository::new();
        refresh.expect_revoke_by_session_id().return_once(|_| {
            Box::pin(async {
                Err(ferriskey_security::SecurityError::GenerationError(
                    "boom".to_string(),
                ))
            })
        });
        let mut access = MockAccessTokenRepository::new();
        access
            .expect_revoke_by_session_id()
            .times(1)
            .return_once(|_| Box::pin(async { Ok(1) }));

        let result = revoke_tokens_unless_bound_session_survived(
            &sessions_returning(None),
            &refresh,
            &access,
            Uuid::new_v4(),
            &scope(realm_id),
        )
        .await;

        assert!(matches!(result, Err(CoreError::InternalServerError)));
    }
}

#[cfg(test)]
mod direct_grant_resource_tests {
    use super::effective_direct_grant_resource;
    use crate::domain::common::entities::app_errors::CoreError;

    #[test]
    fn no_resource_asked_means_no_resource() {
        assert!(matches!(
            effective_direct_grant_resource(None, &["https://api.example".to_string()]),
            Ok(None)
        ));
    }

    #[test]
    fn an_allowed_resource_is_kept() {
        assert!(matches!(
            effective_direct_grant_resource(
                Some("https://api.example"),
                &["https://api.example".to_string()]
            ),
            Ok(Some(resource)) if resource == "https://api.example"
        ));
    }

    #[test]
    fn a_resource_outside_the_allowed_list_is_an_invalid_target() {
        assert!(matches!(
            effective_direct_grant_resource(Some("https://other.example"), &[]),
            Err(CoreError::InvalidTarget)
        ));
    }
}

#[cfg(test)]
mod registration_username_tests {
    use super::resolve_registration_username;

    #[test]
    fn a_registration_without_username_takes_the_normalized_email() {
        assert_eq!(
            resolve_registration_username(None, "contact@a.fr"),
            "contact@a.fr"
        );
    }

    #[test]
    fn two_emails_sharing_a_local_part_get_distinct_usernames() {
        let first = resolve_registration_username(None, "contact@a.fr");
        let second = resolve_registration_username(None, "contact@b.fr");

        assert_ne!(first, second);
    }

    #[test]
    fn a_provided_username_is_kept_trimmed() {
        assert_eq!(
            resolve_registration_username(Some("  jdoe  "), "contact@a.fr"),
            "jdoe"
        );
    }

    #[test]
    fn a_blank_username_takes_the_normalized_email_like_an_absent_one() {
        for blank in ["", "   ", "\t\n"] {
            assert_eq!(
                resolve_registration_username(Some(blank), "contact@a.fr"),
                "contact@a.fr",
                "blank value {blank:?}"
            );
        }
    }

    #[test]
    fn the_resolved_username_is_never_empty_for_a_non_empty_email() {
        for username in [None, Some(""), Some("  "), Some("jdoe")] {
            assert!(!resolve_registration_username(username, "contact@a.fr").is_empty());
        }
    }
}

fn trace_refreshed_tokens(
    realm_id: Uuid,
    client_id: Uuid,
    user_id: Uuid,
    session_id: Option<Uuid>,
) {
    info!(
        realm_id = %realm_id,
        client_id = %client_id,
        user_id = %user_id,
        session_id = session_id.map(tracing::field::display),
        "Refreshed the tokens of a session"
    );
}

#[cfg(test)]
mod refresh_trace_tests {
    use std::collections::BTreeMap;
    use std::fmt::Debug;
    use std::sync::{Arc, Mutex};

    use tracing::field::{Field, Visit};
    use tracing::span::{Attributes, Id, Record};
    use tracing::{Event, Level, Metadata, Subscriber};
    use uuid::Uuid;

    use super::trace_refreshed_tokens;

    #[derive(Clone, Default)]
    struct Recorder {
        fields: Arc<Mutex<BTreeMap<String, String>>>,
        levels: Arc<Mutex<Vec<Level>>>,
    }

    impl Visit for Recorder {
        fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
            self.fields
                .lock()
                .expect("fields")
                .insert(field.name().to_string(), format!("{value:?}"));
        }
    }

    impl Subscriber for Recorder {
        fn enabled(&self, _: &Metadata<'_>) -> bool {
            true
        }

        fn new_span(&self, _: &Attributes<'_>) -> Id {
            Id::from_u64(1)
        }

        fn record(&self, _: &Id, _: &Record<'_>) {}

        fn record_follows_from(&self, _: &Id, _: &Id) {}

        fn event(&self, event: &Event<'_>) {
            self.levels
                .lock()
                .expect("levels")
                .push(*event.metadata().level());
            event.record(&mut self.clone());
        }

        fn enter(&self, _: &Id) {}

        fn exit(&self, _: &Id) {}
    }

    fn traced(session_id: Option<Uuid>) -> (Recorder, [Uuid; 3]) {
        let recorder = Recorder::default();
        let ids = [Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4()];

        tracing::subscriber::with_default(recorder.clone(), || {
            trace_refreshed_tokens(ids[0], ids[1], ids[2], session_id);
        });

        (recorder, ids)
    }

    #[test]
    fn a_refresh_is_traced_at_info_with_the_ids_that_tie_it_to_a_session() {
        let session_id = Uuid::new_v4();
        let (recorder, [realm_id, client_id, user_id]) = traced(Some(session_id));
        let fields = recorder.fields.lock().expect("fields");

        assert_eq!(*recorder.levels.lock().expect("levels"), vec![Level::INFO]);
        assert_eq!(fields["realm_id"], realm_id.to_string());
        assert_eq!(fields["client_id"], client_id.to_string());
        assert_eq!(fields["user_id"], user_id.to_string());
        assert_eq!(fields["session_id"], session_id.to_string());
    }

    #[test]
    fn a_refresh_trace_carries_the_ids_and_nothing_else() {
        let (recorder, _) = traced(Some(Uuid::new_v4()));
        let fields = recorder.fields.lock().expect("fields");

        assert_eq!(
            fields.keys().map(String::as_str).collect::<Vec<_>>(),
            ["client_id", "message", "realm_id", "session_id", "user_id"]
        );
    }

    #[test]
    fn a_refresh_without_a_session_leaves_the_session_out_of_the_trace() {
        let (recorder, _) = traced(None);

        assert!(
            !recorder
                .fields
                .lock()
                .expect("fields")
                .contains_key("session_id")
        );
    }
}

#[cfg(test)]
mod refresh_plan_tests {
    use super::*;

    #[test]
    fn an_opaque_plan_carries_the_hash_of_the_token_it_hands_out() {
        let plan = RefreshPlan::new(RefreshTokenFormat::Opaque, 3600).expect("a plan");

        let token = plan.opaque_token().expect("an opaque token");

        let parsed = token
            .token
            .parse::<OpaqueRefreshToken>()
            .expect("well formed");
        assert_eq!(plan.hash(), Some(parsed.hash()));
        assert_eq!(token.expires_at, plan.expires_at.timestamp());
    }

    #[test]
    fn a_jwt_plan_hands_out_no_opaque_token_and_stores_no_hash() {
        let plan = RefreshPlan::new(RefreshTokenFormat::Jwt, 3600).expect("a plan");

        assert!(plan.opaque_token().is_none());
        assert!(plan.hash().is_none());
    }

    #[test]
    fn the_claims_of_a_jwt_plan_carry_the_planned_jti_and_session() {
        let plan = RefreshPlan::new(RefreshTokenFormat::Jwt, 3600).expect("a plan");
        let session_id = Uuid::new_v4();
        let access = JwtClaim::new(
            Uuid::new_v4(),
            "alice".to_string(),
            "http://localhost/realms/r".to_string(),
            vec!["r-realm".to_string()],
            ClaimsTyp::Bearer,
            "web".to_string(),
            None,
            Some("openid".to_string()),
            300,
        );

        let claims = plan.claims(&access, Some(session_id));

        assert_eq!(claims.jti, plan.jti);
        assert_eq!(claims.sid, Some(session_id));
        assert_eq!(claims.sub, access.sub);
        assert_eq!(claims.azp, "web");
        assert_eq!(claims.scope.as_deref(), Some("openid"));
        assert_eq!(claims.typ, ClaimsTyp::Refresh);
    }

    #[test]
    fn an_exchanged_plan_uses_fkrx_for_opaque_and_exchanged_refresh_typ_for_jwt() {
        let opaque_plan =
            RefreshPlan::new_exchanged(RefreshTokenFormat::Opaque, 3600).expect("opaque plan");
        let opaque = opaque_plan.opaque_token().expect("opaque token");
        assert!(opaque.token.starts_with("fkrx_"), "{}", opaque.token);
        let parsed = opaque
            .token
            .parse::<OpaqueRefreshToken>()
            .expect("well formed");
        assert!(parsed.is_exchanged());
        assert_eq!(opaque_plan.hash(), Some(parsed.hash()));

        let jwt_plan = RefreshPlan::new_exchanged(RefreshTokenFormat::Jwt, 3600).expect("jwt plan");
        assert!(jwt_plan.opaque_token().is_none());
        let access = JwtClaim::new(
            Uuid::new_v4(),
            "alice".to_string(),
            "http://localhost/realms/r".to_string(),
            vec!["orders".to_string()],
            ClaimsTyp::Bearer,
            "gateway".to_string(),
            None,
            Some("profile".to_string()),
            300,
        );
        let claims = jwt_plan.exchanged_claims(&access, Some(Uuid::new_v4()));
        assert_eq!(claims.typ, ClaimsTyp::ExchangedRefresh);
    }
}

#[cfg(test)]
mod introspection_response_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn active_access_token_exposes_mapped_and_standard_claims_with_array_aud() {
        let sid = Uuid::new_v4();
        let sub = Uuid::new_v4();
        let mut claims = JwtClaim::new(
            sub,
            "service-account-orders".to_string(),
            "https://auth.example/realms/acme".to_string(),
            vec!["acme-realm".to_string(), "account".to_string()],
            ClaimsTyp::Bearer,
            "orders-service".to_string(),
            Some("orders@example.com".to_string()),
            Some("openid profile email roles".to_string()),
            300,
        )
        .with_session(sid);
        claims.additional_claims.insert(
            "realm_access".to_string(),
            json!({ "roles": ["service-admin", "reader"] }),
        );
        claims.additional_claims.insert(
            "resource_access".to_string(),
            json!({ "billing-api": { "roles": ["charge"] } }),
        );
        claims
            .additional_claims
            .insert("groups".to_string(), json!(["/engineering/platform"]));
        claims
            .additional_claims
            .insert("tenant".to_string(), json!("acme-prod"));

        let response = claims_to_introspection_response(claims, "acme".to_string());
        let body = serde_json::to_value(&response).expect("serialize introspection response");

        assert_eq!(body["active"], json!(true));
        assert_eq!(body["client_id"], json!("orders-service"));
        assert_eq!(body["azp"], json!("orders-service"));
        assert_eq!(body["username"], json!("service-account-orders"));
        assert_eq!(body["preferred_username"], json!("service-account-orders"));
        assert_eq!(body["email"], json!("orders@example.com"));
        assert_eq!(body["sub"], json!(sub.to_string()));
        assert_eq!(body["sid"], json!(sid.to_string()));
        assert_eq!(body["token_type"], json!("Bearer"));
        assert_eq!(body["aud"], json!(["acme-realm", "account"]));
        assert_eq!(body["realm"], json!("acme"));
        assert_eq!(
            body["realm_access"]["roles"],
            json!(["service-admin", "reader"])
        );
        assert_eq!(
            body["resource_access"]["billing-api"]["roles"],
            json!(["charge"])
        );
        assert_eq!(body["groups"], json!(["/engineering/platform"]));
        assert_eq!(body["tenant"], json!("acme-prod"));
        assert!(body.get("additional_claims").is_none());
    }

    #[test]
    fn single_audience_serializes_as_string_and_empty_omits_aud() {
        let single = JwtClaim::new(
            Uuid::new_v4(),
            "alice".to_string(),
            "https://auth.example/realms/acme".to_string(),
            vec!["https://api.example.com".to_string()],
            ClaimsTyp::Bearer,
            "web".to_string(),
            None,
            Some("openid".to_string()),
            300,
        );
        let body =
            serde_json::to_value(claims_to_introspection_response(single, "acme".to_string()))
                .expect("serialize single aud");
        assert_eq!(body["aud"], json!("https://api.example.com"));

        let empty = JwtClaim::new(
            Uuid::new_v4(),
            "alice".to_string(),
            "https://auth.example/realms/acme".to_string(),
            vec![],
            ClaimsTyp::Bearer,
            "web".to_string(),
            None,
            None,
            300,
        );
        let body =
            serde_json::to_value(claims_to_introspection_response(empty, "acme".to_string()))
                .expect("serialize empty aud");
        assert!(body.get("aud").is_none());
    }

    #[test]
    fn additional_claims_cannot_override_standard_rfc7662_fields() {
        let sub = Uuid::new_v4();
        let mut claims = JwtClaim::new(
            sub,
            "alice".to_string(),
            "https://auth.example/realms/acme".to_string(),
            vec!["acme-realm".to_string()],
            ClaimsTyp::Bearer,
            "web".to_string(),
            Some("alice@example.com".to_string()),
            Some("openid".to_string()),
            300,
        );
        for (k, v) in [
            ("active", json!(false)),
            ("sub", json!("forged-sub")),
            ("client_id", json!("forged-client")),
            ("azp", json!("forged-azp")),
            ("username", json!("forged-user")),
            ("preferred_username", json!("forged-preferred")),
            ("email", json!("forged@example.com")),
            ("token_type", json!("Forged")),
            ("aud", json!("forged-aud")),
            ("nbf", json!(0)),
            ("realm", json!("forged-realm")),
            ("custom_ok", json!("kept")),
        ] {
            claims.additional_claims.insert(k.to_string(), v);
        }

        let response = claims_to_introspection_response(claims, "acme".to_string());
        let body = serde_json::to_value(&response).expect("serialize");

        assert_eq!(body["active"], json!(true));
        assert_eq!(body["sub"], json!(sub.to_string()));
        assert_eq!(body["client_id"], json!("web"));
        assert_eq!(body["azp"], json!("web"));
        assert_eq!(body["username"], json!("alice"));
        assert_eq!(body["preferred_username"], json!("alice"));
        assert_eq!(body["email"], json!("alice@example.com"));
        assert_eq!(body["token_type"], json!("Bearer"));
        assert_eq!(body["aud"], json!("acme-realm"));
        assert_eq!(body["realm"], json!("acme"));
        assert_eq!(body["custom_ok"], json!("kept"));
    }

    #[test]
    fn claims_with_identity_in_additional_claims_promote_to_declared_fields() {
        let mut claims = JwtClaim::new(
            Uuid::new_v4(),
            "ignored".to_string(),
            "https://auth.example/realms/acme".to_string(),
            vec!["acme-realm".to_string()],
            ClaimsTyp::Bearer,
            "web".to_string(),
            None,
            Some("profile email".to_string()),
            300,
        );
        claims.preferred_username = None;
        claims.email = None;
        claims
            .additional_claims
            .insert("preferred_username".to_string(), json!("bob"));
        claims
            .additional_claims
            .insert("email".to_string(), json!("bob@example.com"));

        let response = claims_to_introspection_response(claims, "acme".to_string());
        assert_eq!(response.username.as_deref(), Some("bob"));
        assert_eq!(response.preferred_username.as_deref(), Some("bob"));
        assert_eq!(response.email.as_deref(), Some("bob@example.com"));
        assert!(
            !response
                .additional_claims
                .contains_key("preferred_username")
        );
        assert!(!response.additional_claims.contains_key("email"));
    }

    #[test]
    fn introspection_disabled_mapper_is_excluded_from_response_but_kept_in_jwt() {
        let engine = MapperEngine::new();
        let context = MapperContext {
            user_id: Uuid::new_v4(),
            username: "service-account-api".to_string(),
            email: "svc@example.com".to_string(),
            email_verified: true,
            firstname: String::new(),
            lastname: String::new(),
            realm_roles: vec!["admin".to_string()],
            client_roles: HashMap::new(),
            client_id: "api-client".to_string(),
            client_uuid: Uuid::new_v4(),
            realm_name: "acme".to_string(),
            realm_id: RealmId::new(Uuid::new_v4()),
            user_attributes: HashMap::new(),
            organizations: vec![],
            groups: vec![],
        };

        let mappers = vec![
            ProtocolMapper {
                id: Uuid::new_v4(),
                client_scope_id: Uuid::new_v4(),
                name: "realm-roles".to_string(),
                mapper_type: "oidc-usermodel-realm-role-mapper".to_string(),
                config: json!({
                    "claim.name": "realm_access.roles",
                    "access.token.claim": "true",
                }),
                created_at: Utc::now(),
            },
            ProtocolMapper {
                id: Uuid::new_v4(),
                client_scope_id: Uuid::new_v4(),
                name: "hardcoded-public".to_string(),
                mapper_type: "oidc-hardcoded-claim-mapper".to_string(),
                config: json!({
                    "claim.name": "env",
                    "claim.value": "prod",
                    "access.token.claim": "true",
                }),
                created_at: Utc::now(),
            },
            ProtocolMapper {
                id: Uuid::new_v4(),
                client_scope_id: Uuid::new_v4(),
                name: "hardcoded-jwt-only".to_string(),
                mapper_type: "oidc-hardcoded-claim-mapper".to_string(),
                config: json!({
                    "claim.name": "internal_flag",
                    "claim.value": "jwt-only",
                    "access.token.claim": "true",
                    "introspection.token.claim": "false",
                }),
                created_at: Utc::now(),
            },
        ];

        let access_output = engine
            .apply_mappers(&mappers, &context, TokenType::AccessToken)
            .expect("apply access mappers");
        let mut jwt_claims = JwtClaim::new(
            context.user_id,
            context.username.clone(),
            "https://auth.example/realms/acme".to_string(),
            vec!["acme-realm".to_string(), "account".to_string()],
            ClaimsTyp::Bearer,
            context.client_id.clone(),
            Some(context.email.clone()),
            Some("openid profile".to_string()),
            300,
        );
        jwt_claims.additional_claims = access_output.claims;

        // JWT access token carries all three mapped claims.
        assert_eq!(
            jwt_claims.additional_claims.get("internal_flag"),
            Some(&json!("jwt-only"))
        );
        assert_eq!(
            jwt_claims.additional_claims.get("env"),
            Some(&json!("prod"))
        );
        assert_eq!(
            jwt_claims.additional_claims.get("realm_access"),
            Some(&json!({ "roles": ["admin"] }))
        );

        // Introspection excludes only the mapper with introspection.token.claim = "false".
        let mut introspected_claims = jwt_claims.clone();
        filter_claims_for_introspection(&mappers, &mut introspected_claims);
        let body = serde_json::to_value(claims_to_introspection_response(
            introspected_claims,
            "acme".to_string(),
        ))
        .expect("serialize");

        assert_eq!(body["active"], json!(true));
        assert_eq!(body["azp"], json!("api-client"));
        assert_eq!(body["preferred_username"], json!("service-account-api"));
        assert_eq!(body["username"], json!("service-account-api"));
        assert_eq!(body["realm_access"]["roles"], json!(["admin"]));
        assert_eq!(body["env"], json!("prod"));
        assert!(body.get("internal_flag").is_none());
        assert_eq!(body["aud"], json!(["acme-realm", "account"]));
    }

    #[tokio::test]
    async fn exchanged_token_with_act_does_not_apply_omitted_default_scopes_at_introspection() {
        use crate::domain::aegis::mocks::{
            MockClientScopeMappingRepository, MockProtocolMapperRepository,
        };
        use crate::domain::client::ports::MockClientRepository;
        use ferriskey_domain::realm::Realm;

        let realm_id = RealmId::new(Uuid::new_v4());
        let mut realm = Realm::new("acme".to_string());
        realm.id = realm_id;
        let realm_scope = RealmScope::from_realm(realm);
        let gateway = Client::from_realm_and_client_id(realm_id, "gateway".to_string());

        let omitted_default = ClientScope::new(
            realm_id,
            "default-hidden".to_string(),
            None,
            "openid-connect".to_string(),
        );
        let active_optional = ClientScope::new(
            realm_id,
            "active-scope".to_string(),
            None,
            "openid-connect".to_string(),
        );
        let client_scopes = ClientScopeSet {
            default: vec![omitted_default.clone()],
            optional: vec![active_optional.clone()],
        };

        let mappers_by_scope: HashMap<Uuid, Vec<ProtocolMapper>> = HashMap::from([
            (
                omitted_default.id,
                vec![ProtocolMapper {
                    id: Uuid::new_v4(),
                    client_scope_id: omitted_default.id,
                    name: "default-hides-tenant".to_string(),
                    mapper_type: "oidc-hardcoded-claim-mapper".to_string(),
                    config: json!({
                        "claim.name": "tenant",
                        "claim.value": "from-default",
                        "access.token.claim": "true",
                        "introspection.token.claim": "false",
                    }),
                    created_at: Utc::now(),
                }],
            ),
            (
                active_optional.id,
                vec![ProtocolMapper {
                    id: Uuid::new_v4(),
                    client_scope_id: active_optional.id,
                    name: "active-other".to_string(),
                    mapper_type: "oidc-hardcoded-claim-mapper".to_string(),
                    config: json!({
                        "claim.name": "tier",
                        "claim.value": "gold",
                        "access.token.claim": "true",
                    }),
                    created_at: Utc::now(),
                }],
            ),
        ]);

        async fn run_filter(
            client_scopes: &ClientScopeSet,
            mappers_by_scope: &HashMap<Uuid, Vec<ProtocolMapper>>,
            realm_scope: &RealmScope,
            gateway: &Client,
            claims: &mut JwtClaim,
        ) {
            let client_scopes = client_scopes.clone();
            let mappers_by_scope = mappers_by_scope.clone();
            let clients = MockClientRepository::new();
            let mut scope_mappings = MockClientScopeMappingRepository::new();
            scope_mappings
                .expect_get_scope_set()
                .times(1)
                .returning(move |_| {
                    let cs = client_scopes.clone();
                    Box::pin(async move { Ok(cs) })
                });
            let mut protocol_mappers = MockProtocolMapperRepository::new();
            protocol_mappers
                .expect_get_by_scope_ids()
                .times(1)
                .returning(move |ids| {
                    let filtered = ids
                        .iter()
                        .filter_map(|id| mappers_by_scope.get(id).map(|m| (*id, m.clone())))
                        .collect();
                    Box::pin(async move { Ok(filtered) })
                });

            filter_introspection_claims_with(
                &clients,
                &scope_mappings,
                &protocol_mappers,
                realm_scope,
                gateway,
                claims,
            )
            .await
            .expect("filter succeeds");
        }

        // 1. Delegated (RFC 8693) token narrowed to "active-scope" excludes "default-hidden".
        let mut exchanged = JwtClaim::new(
            Uuid::new_v4(),
            "alice".to_string(),
            "https://auth.example/realms/acme".to_string(),
            vec!["gateway".to_string()],
            ClaimsTyp::Bearer,
            "gateway".to_string(),
            None,
            Some("active-scope".to_string()),
            300,
        );
        exchanged.additional_claims.insert(
            "act".to_string(),
            json!({ "sub": "actor-1", "client_id": "gateway" }),
        );
        exchanged
            .additional_claims
            .insert("tenant".to_string(), json!("acme"));
        exchanged
            .additional_claims
            .insert("tier".to_string(), json!("gold"));

        run_filter(
            &client_scopes,
            &mappers_by_scope,
            &realm_scope,
            &gateway,
            &mut exchanged,
        )
        .await;
        assert_eq!(
            exchanged.additional_claims.get("tenant"),
            Some(&json!("acme"))
        );
        assert_eq!(
            exchanged.additional_claims.get("tier"),
            Some(&json!("gold"))
        );

        // 2. Delegated token that explicitly retained "default-hidden" still filters it.
        let mut exchanged_with_default = exchanged.clone();
        exchanged_with_default.scope = Some("active-scope default-hidden".to_string());
        run_filter(
            &client_scopes,
            &mappers_by_scope,
            &realm_scope,
            &gateway,
            &mut exchanged_with_default,
        )
        .await;
        assert!(
            !exchanged_with_default
                .additional_claims
                .contains_key("tenant")
        );
        assert_eq!(
            exchanged_with_default.additional_claims.get("tier"),
            Some(&json!("gold"))
        );

        // 3. Regular (non-exchanged) token still applies default scopes even when omitted from `scope`.
        let mut regular = exchanged.clone();
        regular.additional_claims.remove("act");
        regular.aud = vec!["acme-realm".to_string(), "account".to_string()];
        run_filter(
            &client_scopes,
            &mappers_by_scope,
            &realm_scope,
            &gateway,
            &mut regular,
        )
        .await;
        assert!(!regular.additional_claims.contains_key("tenant"));
        assert_eq!(regular.additional_claims.get("tier"), Some(&json!("gold")));
    }

    #[tokio::test]
    async fn token_exchange_introspection_applies_target_client_mappers_with_and_without_act() {
        use crate::domain::aegis::mocks::{
            MockClientScopeMappingRepository, MockProtocolMapperRepository,
        };
        use crate::domain::client::ports::MockClientRepository;
        use ferriskey_domain::realm::Realm;
        use ferriskey_domain::realm::scope::Unscoped;

        let realm_id = RealmId::new(Uuid::new_v4());
        let mut realm = Realm::new("acme".to_string());
        realm.id = realm_id;
        let realm_scope = RealmScope::from_realm(realm);

        let gateway = Client::from_realm_and_client_id(realm_id, "gateway".to_string());
        let billing_api = Client::from_realm_and_client_id(realm_id, "billing-api".to_string());
        let billing_id = billing_api.id;

        let billing_scope = ClientScope::new(
            realm_id,
            "billing".to_string(),
            None,
            "openid-connect".to_string(),
        );
        let billing_scope_id = billing_scope.id;
        let billing_scopes = ClientScopeSet {
            default: vec![billing_scope],
            optional: vec![],
        };

        let billing_mappers = vec![
            ProtocolMapper {
                id: Uuid::new_v4(),
                client_scope_id: billing_scope_id,
                name: "billing-secret".to_string(),
                mapper_type: "oidc-hardcoded-claim-mapper".to_string(),
                config: json!({
                    "claim.name": "billing_secret",
                    "claim.value": "top-secret",
                    "access.token.claim": "true",
                    "introspection.token.claim": "false",
                }),
                created_at: Utc::now(),
            },
            ProtocolMapper {
                id: Uuid::new_v4(),
                client_scope_id: billing_scope_id,
                name: "billing-tier".to_string(),
                mapper_type: "oidc-hardcoded-claim-mapper".to_string(),
                config: json!({
                    "claim.name": "billing_tier",
                    "claim.value": "enterprise",
                    "access.token.claim": "true",
                }),
                created_at: Utc::now(),
            },
        ];

        for with_act in [false, true] {
            for caller in [&gateway, &billing_api] {
                let mut claims = JwtClaim::new(
                    Uuid::new_v4(),
                    "alice".to_string(),
                    "https://auth.example/realms/acme".to_string(),
                    vec!["billing-api".to_string()],
                    ClaimsTyp::Bearer,
                    "gateway".to_string(),
                    None,
                    Some("billing".to_string()),
                    300,
                );
                claims
                    .additional_claims
                    .insert("billing_secret".to_string(), json!("top-secret"));
                claims
                    .additional_claims
                    .insert("billing_tier".to_string(), json!("enterprise"));
                if with_act {
                    claims.additional_claims.insert(
                        "act".to_string(),
                        json!({ "sub": "actor-1", "client_id": "gateway" }),
                    );
                }

                let mut clients = MockClientRepository::new();
                if caller.client_id != "billing-api" {
                    let target = billing_api.clone();
                    clients
                        .expect_get_by_client_id()
                        .times(1)
                        .withf(move |cid, rid| cid == "billing-api" && *rid == realm_id)
                        .returning(move |_, _| {
                            let target = target.clone();
                            Box::pin(async move { Ok(Unscoped::new(target)) })
                        });
                }

                let mut scope_mappings = MockClientScopeMappingRepository::new();
                let scopes = billing_scopes.clone();
                scope_mappings
                    .expect_get_scope_set()
                    .times(1)
                    .withf(move |cid| *cid == billing_id)
                    .returning(move |_| {
                        let scopes = scopes.clone();
                        Box::pin(async move { Ok(scopes) })
                    });

                let mut protocol_mappers = MockProtocolMapperRepository::new();
                let mappers = billing_mappers.clone();
                protocol_mappers
                    .expect_get_by_scope_ids()
                    .times(1)
                    .returning(move |_| {
                        let map = HashMap::from([(billing_scope_id, mappers.clone())]);
                        Box::pin(async move { Ok(map) })
                    });

                filter_introspection_claims_with(
                    &clients,
                    &scope_mappings,
                    &protocol_mappers,
                    &realm_scope,
                    caller,
                    &mut claims,
                )
                .await
                .expect("filter exchanged token");

                assert!(
                    !claims.additional_claims.contains_key("billing_secret"),
                    "target client exclusion must filter billing_secret (with_act={with_act}, caller={})",
                    caller.client_id
                );
                assert_eq!(
                    claims.additional_claims.get("billing_tier"),
                    Some(&json!("enterprise"))
                );
            }
        }
    }

    #[tokio::test]
    async fn filter_introspection_claims_propagates_db_errors_and_fails_closed_when_client_missing()
    {
        use crate::domain::aegis::mocks::{
            MockClientScopeMappingRepository, MockProtocolMapperRepository,
        };
        use crate::domain::client::ports::MockClientRepository;
        use ferriskey_domain::realm::Realm;
        use ferriskey_domain::realm::scope::Unscoped;

        let realm_id = RealmId::new(Uuid::new_v4());
        let other_realm_id = RealmId::new(Uuid::new_v4());
        let mut realm = Realm::new("acme".to_string());
        realm.id = realm_id;
        let realm_scope = RealmScope::from_realm(realm);

        let caller = Client::from_realm_and_client_id(realm_id, "introspecting-client".to_string());

        let make_claims = || {
            let mut claims = JwtClaim::new(
                Uuid::new_v4(),
                "alice".to_string(),
                "https://auth.example/realms/acme".to_string(),
                vec!["acme-realm".to_string(), "account".to_string()],
                ClaimsTyp::Bearer,
                "deleted-issuer".to_string(),
                Some("alice@example.com".to_string()),
                Some("openid profile email".to_string()),
                300,
            );
            claims
                .additional_claims
                .insert("secret_claim".to_string(), json!("must-not-leak"));
            claims
        };

        // 1. DB error on client lookup must propagate instead of failing open.
        {
            let mut claims = make_claims();
            let mut clients = MockClientRepository::new();
            clients
                .expect_get_by_client_id()
                .times(1)
                .returning(|_, _| Box::pin(async { Err(CoreError::InternalServerError) }));
            let scope_mappings = MockClientScopeMappingRepository::new();
            let protocol_mappers = MockProtocolMapperRepository::new();

            let err = filter_introspection_claims_with(
                &clients,
                &scope_mappings,
                &protocol_mappers,
                &realm_scope,
                &caller,
                &mut claims,
            )
            .await
            .expect_err("DB error must propagate");
            assert!(matches!(err, CoreError::InternalServerError));
        }

        // 2. Deleted issuing client (NotFound) must fail closed on mapped claims.
        {
            let mut claims = make_claims();
            let mut clients = MockClientRepository::new();
            clients
                .expect_get_by_client_id()
                .times(1)
                .returning(|_, _| Box::pin(async { Err(CoreError::NotFound) }));
            let scope_mappings = MockClientScopeMappingRepository::new();
            let protocol_mappers = MockProtocolMapperRepository::new();

            filter_introspection_claims_with(
                &clients,
                &scope_mappings,
                &protocol_mappers,
                &realm_scope,
                &caller,
                &mut claims,
            )
            .await
            .expect("missing client succeeds fail-closed");

            assert!(claims.additional_claims.is_empty());
            assert!(claims.preferred_username.is_none());
            assert!(claims.email.is_none());
        }

        // 3. Cross-realm issuing client must fail closed on mapped claims.
        {
            let mut claims = make_claims();
            let foreign_client =
                Client::from_realm_and_client_id(other_realm_id, "deleted-issuer".to_string());
            let mut clients = MockClientRepository::new();
            clients
                .expect_get_by_client_id()
                .times(1)
                .returning(move |_, _| {
                    let c = foreign_client.clone();
                    Box::pin(async move { Ok(Unscoped::new(c)) })
                });
            let scope_mappings = MockClientScopeMappingRepository::new();
            let protocol_mappers = MockProtocolMapperRepository::new();

            filter_introspection_claims_with(
                &clients,
                &scope_mappings,
                &protocol_mappers,
                &realm_scope,
                &caller,
                &mut claims,
            )
            .await
            .expect("cross-realm client succeeds fail-closed");

            assert!(claims.additional_claims.is_empty());
            assert!(claims.preferred_username.is_none());
            assert!(claims.email.is_none());
        }

        // 4. Deleted delegated target client (act + single aud) must fail closed.
        {
            let mut claims = make_claims();
            claims.azp = caller.client_id.clone();
            claims.aud = vec!["deleted-target".to_string()];
            claims.additional_claims.insert(
                "act".to_string(),
                json!({ "sub": "actor-1", "client_id": caller.client_id }),
            );
            let mut clients = MockClientRepository::new();
            clients
                .expect_get_by_client_id()
                .times(1)
                .returning(|_, _| Box::pin(async { Err(CoreError::NotFound) }));
            let scope_mappings = MockClientScopeMappingRepository::new();
            let protocol_mappers = MockProtocolMapperRepository::new();

            filter_introspection_claims_with(
                &clients,
                &scope_mappings,
                &protocol_mappers,
                &realm_scope,
                &caller,
                &mut claims,
            )
            .await
            .expect("deleted delegated target succeeds fail-closed");

            assert!(claims.additional_claims.is_empty());
            assert!(claims.preferred_username.is_none());
            assert!(claims.email.is_none());
        }

        // 5. Clientless tokens (empty azp, e.g. registration / password reset) have no
        // client mappers and must keep their standard preferred_username claim.
        {
            let mut claims = make_claims();
            claims.azp = String::new();
            let clients = MockClientRepository::new();
            let scope_mappings = MockClientScopeMappingRepository::new();
            let protocol_mappers = MockProtocolMapperRepository::new();

            filter_introspection_claims_with(
                &clients,
                &scope_mappings,
                &protocol_mappers,
                &realm_scope,
                &caller,
                &mut claims,
            )
            .await
            .expect("clientless token succeeds");

            assert_eq!(claims.preferred_username.as_deref(), Some("alice"));
            assert_eq!(claims.email.as_deref(), Some("alice@example.com"));
        }

        // 6. Delegated tokens (has act) still resolve their target client even if the
        // target client_id also appears in realm.settings.allowed_resources.
        {
            let mut realm_with_resource = realm_scope.realm().clone();
            let mut settings = RealmSetting::new(realm_id, Some("RS256".to_string()));
            settings.allowed_resources = vec!["billing-api".to_string()];
            realm_with_resource.settings = Some(settings);
            let scope_with_resource = RealmScope::from_realm(realm_with_resource);

            let target = Client::from_realm_and_client_id(realm_id, "billing-api".to_string());
            let target_id = target.id;
            let billing_scope = ClientScope::new(
                realm_id,
                "billing".to_string(),
                None,
                "openid-connect".to_string(),
            );
            let scope_id = billing_scope.id;
            let hidden_mapper = ProtocolMapper {
                id: Uuid::new_v4(),
                client_scope_id: scope_id,
                name: "billing-secret".to_string(),
                mapper_type: "oidc-hardcoded-claim-mapper".to_string(),
                config: json!({
                    "claim.name": "secret_claim",
                    "claim.value": "top-secret",
                    "introspection.token.claim": "false"
                }),
                created_at: Utc::now(),
            };

            let mut claims = make_claims();
            claims.azp = caller.client_id.clone();
            claims.aud = vec!["billing-api".to_string()];
            claims.scope = Some("billing".to_string());
            claims.additional_claims.insert(
                "act".to_string(),
                json!({ "sub": "actor-1", "client_id": caller.client_id }),
            );

            let mut clients = MockClientRepository::new();
            clients
                .expect_get_by_client_id()
                .withf(move |cid, rid| cid == "billing-api" && *rid == realm_id)
                .times(1)
                .returning(move |_, _| {
                    let t = target.clone();
                    Box::pin(async move { Ok(Unscoped::new(t)) })
                });
            let mut scope_mappings = MockClientScopeMappingRepository::new();
            scope_mappings
                .expect_get_scope_set()
                .withf(move |cid| *cid == target_id)
                .times(1)
                .returning(move |_| {
                    let s = billing_scope.clone();
                    Box::pin(async move {
                        Ok(ClientScopeSet {
                            default: vec![],
                            optional: vec![s],
                        })
                    })
                });
            let mut protocol_mappers = MockProtocolMapperRepository::new();
            protocol_mappers
                .expect_get_by_scope_ids()
                .times(1)
                .returning(move |_| {
                    let m = hidden_mapper.clone();
                    Box::pin(async move { Ok(HashMap::from([(scope_id, vec![m])])) })
                });

            filter_introspection_claims_with(
                &clients,
                &scope_mappings,
                &protocol_mappers,
                &scope_with_resource,
                &caller,
                &mut claims,
            )
            .await
            .expect("delegated target resolved despite allowed_resources overlap");

            assert!(!claims.additional_claims.contains_key("secret_claim"));
        }

        // 7. Impersonation tokens (without `act`) whose target client was deleted
        // must fail closed rather than falling back to the `azp` client's mappers.
        {
            let mut claims = make_claims();
            claims.azp = caller.client_id.clone();
            claims.aud = vec!["deleted-impersonated-target".to_string()];

            let mut clients = MockClientRepository::new();
            clients
                .expect_get_by_client_id()
                .withf(move |cid, rid| cid == "deleted-impersonated-target" && *rid == realm_id)
                .times(1)
                .returning(|_, _| Box::pin(async { Err(CoreError::NotFound) }));
            let scope_mappings = MockClientScopeMappingRepository::new();
            let protocol_mappers = MockProtocolMapperRepository::new();

            filter_introspection_claims_with(
                &clients,
                &scope_mappings,
                &protocol_mappers,
                &realm_scope,
                &caller,
                &mut claims,
            )
            .await
            .expect("deleted impersonation target succeeds fail-closed");

            assert!(claims.additional_claims.is_empty());
            assert!(claims.preferred_username.is_none());
            assert!(claims.email.is_none());
        }

        // 8. When `!has_act` and `aud` matches both `allowed_resources` and an
        // existing client in the realm, exclusions from BOTH the target client
        // and the `azp` client are applied so neither impersonation nor RFC 8707
        // standard tokens can leak hidden claims.
        {
            let mut realm_with_resource = realm_scope.realm().clone();
            let mut settings = RealmSetting::new(realm_id, Some("RS256".to_string()));
            settings.allowed_resources = vec!["billing-api".to_string()];
            realm_with_resource.settings = Some(settings);
            let scope_with_resource = RealmScope::from_realm(realm_with_resource);

            let target = Client::from_realm_and_client_id(realm_id, "billing-api".to_string());
            let target_id = target.id;
            let caller_id = caller.id;
            let billing_scope = ClientScope::new(
                realm_id,
                "billing".to_string(),
                None,
                "openid-connect".to_string(),
            );
            let scope_id = billing_scope.id;
            let caller_default_scope = ClientScope::new(
                realm_id,
                "caller-default".to_string(),
                None,
                "openid-connect".to_string(),
            );
            let caller_scope_id = caller_default_scope.id;
            let hidden_target_mapper = ProtocolMapper {
                id: Uuid::new_v4(),
                client_scope_id: scope_id,
                name: "billing-secret".to_string(),
                mapper_type: "oidc-hardcoded-claim-mapper".to_string(),
                config: json!({
                    "claim.name": "secret_claim",
                    "claim.value": "top-secret",
                    "introspection.token.claim": "false"
                }),
                created_at: Utc::now(),
            };
            let hidden_caller_mapper = ProtocolMapper {
                id: Uuid::new_v4(),
                client_scope_id: caller_scope_id,
                name: "caller-secret".to_string(),
                mapper_type: "oidc-hardcoded-claim-mapper".to_string(),
                config: json!({
                    "claim.name": "azp_secret_claim",
                    "claim.value": "caller-only",
                    "introspection.token.claim": "false"
                }),
                created_at: Utc::now(),
            };

            let mut claims = make_claims();
            claims.azp = caller.client_id.clone();
            claims.aud = vec!["billing-api".to_string()];
            claims.scope = Some("billing".to_string());
            claims
                .additional_claims
                .insert("azp_secret_claim".to_string(), json!("caller-only"));

            let mut clients = MockClientRepository::new();
            clients
                .expect_get_by_client_id()
                .withf(move |cid, rid| cid == "billing-api" && *rid == realm_id)
                .times(1)
                .returning(move |_, _| {
                    let t = target.clone();
                    Box::pin(async move { Ok(Unscoped::new(t)) })
                });
            let mut scope_mappings = MockClientScopeMappingRepository::new();
            scope_mappings
                .expect_get_scope_set()
                .withf(move |cid| *cid == target_id)
                .times(1)
                .returning(move |_| {
                    let s = billing_scope.clone();
                    Box::pin(async move {
                        Ok(ClientScopeSet {
                            default: vec![],
                            optional: vec![s],
                        })
                    })
                });
            scope_mappings
                .expect_get_scope_set()
                .withf(move |cid| *cid == caller_id)
                .times(1)
                .returning(move |_| {
                    let s = caller_default_scope.clone();
                    Box::pin(async move {
                        Ok(ClientScopeSet {
                            default: vec![s],
                            optional: vec![],
                        })
                    })
                });
            let mut protocol_mappers = MockProtocolMapperRepository::new();
            protocol_mappers
                .expect_get_by_scope_ids()
                .times(2)
                .returning(move |ids| {
                    let target_m = hidden_target_mapper.clone();
                    let caller_m = hidden_caller_mapper.clone();
                    let mut map = HashMap::new();
                    if ids.contains(&scope_id) {
                        map.insert(scope_id, vec![target_m]);
                    }
                    if ids.contains(&caller_scope_id) {
                        map.insert(caller_scope_id, vec![caller_m]);
                    }
                    Box::pin(async move { Ok(map) })
                });

            filter_introspection_claims_with(
                &clients,
                &scope_mappings,
                &protocol_mappers,
                &scope_with_resource,
                &caller,
                &mut claims,
            )
            .await
            .expect("both target and azp exclusions applied on allowed_resources overlap");

            assert!(!claims.additional_claims.contains_key("secret_claim"));
            assert!(!claims.additional_claims.contains_key("azp_secret_claim"));
        }
    }
}
