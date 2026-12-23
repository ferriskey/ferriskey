use uuid::Uuid;

use crate::domain::authentication::assurance::{FactorUse, VerifiedFactor};

use crate::domain::authentication::value_objects::{
    EndSessionInput, EndSessionOutput, GenerateTokensForUserInput, GetUserInfoInput, Identity,
    IntrospectTokenInput, RevokeTokenInput, UserInfoResponse,
};
use crate::domain::device_session::entities::AccountEntry;
use crate::domain::realm::entities::{RealmScope, Scoped, Unscoped};
use crate::domain::{
    authentication::{
        entities::{
            AuthInput, AuthOutput, AuthSession, AuthenticateInput, AuthenticateOutput,
            AuthenticationError, AuthorizeRequestInput, AuthorizeRequestOutput, ExchangeTokenInput,
            JwtToken, TokenIntrospectionResponse, WebAuthnChallenge,
        },
        value_objects::{
            CreateAuthSessionRequest, GrantTypeParams, RegisterUserInput, RegisterUserOutput,
            RegisterUserUrlContext,
        },
    },
    common::entities::app_errors::CoreError,
    jwt::entities::{JwkKey, JwtClaim},
    trident::mfa_policy::PendingAuthStep,
    user::entities::User,
};

// `GrantTypeService` now lives in `ferriskey-domain` (its signature touches only plain types).
// Re-exported so existing `crate::domain::authentication::ports::GrantTypeService` sites resolve.
pub use ferriskey_domain::authentication::ports::GrantTypeService;

pub trait AuthSessionService: Send + Sync {
    fn create_session(
        &self,
        dto: CreateAuthSessionRequest,
    ) -> impl Future<Output = Result<AuthSession, AuthenticationError>> + Send;

    fn get_by_session_code(
        &self,
        session_code: Uuid,
    ) -> impl Future<Output = Result<AuthSession, AuthenticationError>> + Send;

    fn get_by_code(
        &self,
        code: String,
    ) -> impl Future<Output = Result<AuthSession, AuthenticationError>> + Send;

    fn update_code(
        &self,
        session_code: Uuid,
        code: String,
        user_id: Uuid,
    ) -> impl Future<Output = Result<AuthSession, AuthenticationError>> + Send;
}

#[cfg_attr(test, mockall::automock)]
pub trait AuthSessionRepository: Send + Sync {
    fn delete_expired(
        &self,
        before: chrono::DateTime<chrono::Utc>,
        limit: u64,
    ) -> impl Future<Output = Result<u64, AuthenticationError>> + Send;
    fn create(
        &self,
        session: &AuthSession,
    ) -> impl Future<Output = Result<AuthSession, AuthenticationError>> + Send;
    fn get_by_session_code(
        &self,
        session_code: Uuid,
    ) -> impl Future<Output = Result<Unscoped<AuthSession>, AuthenticationError>> + Send;
    fn get_by_code(
        &self,
        code: String,
    ) -> impl Future<Output = Result<Option<Unscoped<AuthSession>>, AuthenticationError>> + Send;
    fn complete_login(
        &self,
        session_code: Uuid,
        code: String,
        user_id: Uuid,
        user_session_id: Uuid,
    ) -> impl Future<Output = Result<(), AuthenticationError>> + Send;
    fn save_webauthn_challenge(
        &self,
        session_code: Uuid,
        challenge: WebAuthnChallenge,
    ) -> impl Future<Output = Result<AuthSession, AuthenticationError>> + Send;
    fn take_webauthn_challenge(
        &self,
        session_code: Uuid,
    ) -> impl Future<Output = Result<Option<WebAuthnChallenge>, AuthenticationError>> + Send;

    fn update_user_id(
        &self,
        session_code: Uuid,
        user_id: Uuid,
    ) -> impl Future<Output = Result<AuthSession, AuthenticationError>> + Send;

    fn update_code(
        &self,
        session_code: Uuid,
        code: String,
    ) -> impl Future<Output = Result<AuthSession, AuthenticationError>> + Send;

    fn update_compass_flow_id(
        &self,
        session_code: Uuid,
        compass_flow_id: Uuid,
    ) -> impl Future<Output = Result<(), AuthenticationError>> + Send;

    fn update_authenticated(
        &self,
        auth_session: &Scoped<AuthSession>,
        authenticated: bool,
    ) -> impl Future<Output = Result<(), AuthenticationError>> + Send;

    fn claim_code(
        &self,
        auth_session: &Scoped<AuthSession>,
    ) -> impl Future<Output = Result<bool, AuthenticationError>> + Send;

    fn bind_user_session(
        &self,
        session_code: Uuid,
        user_session_id: Uuid,
    ) -> impl Future<Output = Result<(), AuthenticationError>> + Send;

    /// Remember the live SSO session a login should re-authenticate into.
    fn set_reauth_session(
        &self,
        session_code: Uuid,
        user_session_id: Uuid,
    ) -> impl Future<Output = Result<(), AuthenticationError>> + Send;

    /// Append a factor the user just answered to the login.
    fn record_verified_factor(
        &self,
        session_code: Uuid,
        factor: VerifiedFactor,
    ) -> impl Future<Output = Result<(), AuthenticationError>> + Send;

    /// Record that `user_id` replaced their password during this login.
    fn record_password_update(
        &self,
        session_code: Uuid,
        user_id: Uuid,
    ) -> impl Future<Output = Result<(), AuthenticationError>> + Send;

    /// Record the "remember me" choice made at the first step of a login.
    fn set_remember_me(
        &self,
        session_code: Uuid,
        remember_me: bool,
    ) -> impl Future<Output = Result<(), AuthenticationError>> + Send;

    fn set_consent_token_hash(
        &self,
        session_code: Uuid,
        consent_token_hash: String,
    ) -> impl Future<Output = Result<(), AuthenticationError>> + Send;

    fn get_by_consent_token_hash(
        &self,
        consent_token_hash: String,
    ) -> impl Future<Output = Result<Option<Unscoped<AuthSession>>, AuthenticationError>> + Send;

    fn clear_consent_token_hash(
        &self,
        session_code: Uuid,
        consent_token_hash: String,
    ) -> impl Future<Output = Result<(), AuthenticationError>> + Send;
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionOrigin {
    pub user_agent: Option<String>,
    pub ip_address: Option<String>,
}

pub trait AuthService: Send + Sync {
    fn auth(&self, input: AuthInput) -> impl Future<Output = Result<AuthOutput, CoreError>> + Send;
    fn get_certs(
        &self,
        realm_name: String,
    ) -> impl Future<Output = Result<Vec<JwkKey>, CoreError>> + Send;
    fn exchange_token(
        &self,
        input: ExchangeTokenInput,
    ) -> impl Future<Output = Result<JwtToken, CoreError>> + Send;
    fn authorize_request(
        &self,
        input: AuthorizeRequestInput,
    ) -> impl Future<Output = Result<AuthorizeRequestOutput, CoreError>> + Send;
    fn authorize_login_action_request(
        &self,
        input: AuthorizeRequestInput,
    ) -> impl Future<Output = Result<LoginActionGrant, CoreError>> + Send;
    /// Mint the step token for the next hop of a login whose current step token
    /// was just consumed, carrying the second-factor mark forward or setting it.
    fn issue_follow_up_login_action_token(
        &self,
        previous: JwtClaim,
        second_factor_verified: bool,
    ) -> impl Future<Output = Result<String, CoreError>> + Send;
    fn authenticate(
        &self,
        input: AuthenticateInput,
    ) -> impl Future<Output = Result<AuthenticateOutput, CoreError>> + Send;
    fn authenticate_from(
        &self,
        input: AuthenticateInput,
        origin: SessionOrigin,
    ) -> impl Future<Output = Result<AuthenticateOutput, CoreError>> + Send;
    fn register_user(
        &self,
        url_context: RegisterUserUrlContext,
        input: RegisterUserInput,
    ) -> impl Future<Output = Result<RegisterUserOutput, CoreError>> + Send;
    fn get_userinfo(
        &self,
        identity: Identity,
        input: GetUserInfoInput,
    ) -> impl Future<Output = Result<UserInfoResponse, CoreError>> + Send;

    fn introspect_token(
        &self,
        input: IntrospectTokenInput,
    ) -> impl Future<Output = Result<TokenIntrospectionResponse, CoreError>> + Send;
    fn revoke_token(
        &self,
        input: RevokeTokenInput,
    ) -> impl Future<Output = Result<(), CoreError>> + Send;
    fn end_session(
        &self,
        input: EndSessionInput,
    ) -> impl Future<Output = Result<EndSessionOutput, CoreError>> + Send;

    fn generate_tokens_for_user(
        &self,
        input: GenerateTokensForUserInput,
    ) -> impl Future<Output = Result<JwtToken, CoreError>> + Send;

    /// When `/auth` sends a browser to the login page while its `FERRISKEY_SSO`
    /// cookie still names a live session, remember that session on the
    /// authorization request so the login re-authenticates into it. Returns
    /// whether the cookie named a live session, so the caller keeps it.
    fn remember_reauthentication(
        &self,
        realm_name: String,
        session_code: Uuid,
        cookie: String,
    ) -> impl Future<Output = Result<bool, CoreError>> + Send;

    /// The user behind a `FERRISKEY_SSO` cookie in `realm_name`, for the
    /// browser endpoints that act as the signed-in user outside a login flow.
    fn resolve_sso_user(
        &self,
        realm_name: String,
        cookie: String,
    ) -> impl Future<Output = Result<User, CoreError>> + Send;
}

pub struct SelectAccountInput {
    pub realm_name: String,
    pub device_token: Option<String>,
    pub session_code: Uuid,
    pub session_id: Uuid,
    pub max_age: Option<i64>,
    pub webapp_base_url: String,
    pub origin: SessionOrigin,
}

pub enum SelectAccountOutcome {
    Resumed(Box<AuthenticateOutput>),
    RequiresCredentials { login_hint: String },
}

pub struct AttachedDevice {
    pub token: String,
    pub max_age_secs: i64,
}

pub struct ListAccountsInput {
    pub realm_name: String,
    pub device_token: Option<String>,
    pub active_sso_token: Option<String>,
    pub max_age: Option<i64>,
    pub client_id: String,
    pub session_code: Option<Uuid>,
}

pub struct AuthorizeAccounts {
    pub chooser_enabled: bool,
    pub entries: Vec<AccountEntry>,
}

pub trait AccountSelectionService: Send + Sync {
    fn authorize_accounts(
        &self,
        input: ListAccountsInput,
    ) -> impl Future<Output = Result<AuthorizeAccounts, CoreError>> + Send;

    fn select_account(
        &self,
        input: SelectAccountInput,
    ) -> impl Future<Output = Result<SelectAccountOutcome, CoreError>> + Send;

    fn list_accounts(
        &self,
        input: ListAccountsInput,
    ) -> impl Future<Output = Result<Vec<AccountEntry>, CoreError>> + Send;

    fn client_name_of_auth_session(
        &self,
        realm_name: String,
        session_code: Uuid,
        client_id: String,
    ) -> impl Future<Output = Result<Option<String>, CoreError>> + Send;

    fn detach_account(
        &self,
        realm_name: String,
        device_token: Option<String>,
        session_id: Uuid,
    ) -> impl Future<Output = Result<(), CoreError>> + Send;

    fn attach_login_to_device(
        &self,
        realm_name: String,
        device_token: Option<String>,
        sso_cookie: String,
    ) -> impl Future<Output = Result<Option<AttachedDevice>, CoreError>> + Send;

    fn session_id_of_sso_cookie(
        &self,
        realm_name: String,
        sso_cookie: String,
    ) -> impl Future<Output = Result<Option<Uuid>, CoreError>> + Send;
}

/// A strategy for handling different OAuth2 grant types during authentication.
///
/// This trait defines the contract for implementing specific grant type strategies,
/// such as `AuthorizationCode`, `ClientCredentials`, or `Password` grant types.
/// Each implementation of this trait should handle the logic for its respective grant type.
pub trait GrantTypeStrategy: Send + Sync {
    fn authorization_code(
        &self,
        params: GrantTypeParams,
    ) -> impl Future<Output = Result<JwtToken, CoreError>> + Send;
    fn client_credential(
        &self,
        params: GrantTypeParams,
    ) -> impl Future<Output = Result<JwtToken, CoreError>> + Send;
    fn refresh_token(
        &self,
        params: GrantTypeParams,
    ) -> impl Future<Output = Result<JwtToken, CoreError>> + Send;
    fn password(
        &self,
        params: GrantTypeParams,
    ) -> impl Future<Output = Result<JwtToken, CoreError>> + Send;
}

/// What a login step token lets its holder do. Until the second factor of a
/// user who has one is answered, the token only reaches the second-factor
/// routes, whatever required action the account also carries.
pub struct LoginActionGrant {
    pub identity: Identity,
    pub auth_session_id: Uuid,
    pub second_factor_pending: bool,
}

pub struct LoginActionToken {
    pub jti: Uuid,
    pub user_id: Uuid,
    pub realm_id: Uuid,
    pub auth_session_id: Uuid,
    pub expires_at: chrono::DateTime<chrono::Utc>,
    pub consumed_at: Option<chrono::DateTime<chrono::Utc>>,
}

pub trait LoginActionTokenRepository: Send + Sync {
    fn create(
        &self,
        token: LoginActionToken,
    ) -> impl Future<Output = Result<(), AuthenticationError>> + Send;

    fn get_by_jti(
        &self,
        jti: Uuid,
    ) -> impl Future<Output = Result<Option<LoginActionToken>, AuthenticationError>> + Send;

    fn consume(&self, jti: Uuid) -> impl Future<Output = Result<bool, AuthenticationError>> + Send;
}

pub use ferriskey_domain::authentication::value_objects::OpenedSsoSession;

pub struct ConsentRedirect {
    pub redirect_url: String,
    pub sso_cookie: Option<String>,
    pub sso_session_max_age_secs: Option<i64>,
}

/// Opens the SSO session a login completes into, for the login steps that do
/// not go through the authentication service (the MFA terminal steps).
#[cfg_attr(test, mockall::automock)]
pub trait SsoSessionPort: Send + Sync {
    /// Open a session for `user_id`, with the lifetime `client_id` grants,
    /// persistent when the user asked to be remembered and the realm allows it.
    /// With `reauth_session_id`, re-authenticate into that session instead
    /// when it is still live and belongs to the same user. `factors` are the
    /// ones the login answered; the session keeps them.
    fn open_for_login(
        &self,
        scope: &RealmScope,
        user_id: Uuid,
        client_id: Uuid,
        remember_me: bool,
        reauth_session_id: Option<Uuid>,
        factors: Vec<FactorUse>,
    ) -> impl Future<Output = Result<OpenedSsoSession, CoreError>> + Send;

    /// Open a session after completing an email action link (e.g. execute-actions).
    /// Uses the optional client's token lifetimes when a client was supplied, or
    /// the realm's default lifetimes when redirecting to the account page.
    fn open_for_action_link(
        &self,
        scope: &RealmScope,
        user_id: Uuid,
        client_id: Option<Uuid>,
        factors: Vec<FactorUse>,
    ) -> impl Future<Output = Result<OpenedSsoSession, CoreError>> + Send;

    /// Best-effort cleanup for a newly opened SSO session when finalization fails
    /// before the session cookie is returned to the caller.
    fn revoke_opened_session(
        &self,
        scope: &RealmScope,
        session_id: Uuid,
    ) -> impl Future<Output = Result<(), CoreError>> + Send;
}

pub struct AdmitLoginInput {
    pub user_id: Uuid,
    pub auth_session: AuthSession,
    pub scope: RealmScope,
    pub webapp_base_url: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoginAdmission {
    Proceed,
    ConsentRequired { redirect_url: String },
}

/// A step a login owes before it gets its code, with the step token the
/// browser answers it with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwedLoginStep {
    pub step: PendingAuthStep,
    pub step_token: String,
}

#[cfg_attr(test, mockall::automock)]
pub trait LoginAdmissionPort: Send + Sync {
    fn admit(
        &self,
        input: AdmitLoginInput,
    ) -> impl Future<Output = Result<LoginAdmission, CoreError>> + Send;

    /// The step `user_id` still owes `auth_session` after the factors that
    /// login holds, for a login whose first factor was not the password.
    /// `base_url` is the issuer base of the step token.
    fn owed_step(
        &self,
        user_id: Uuid,
        auth_session: &AuthSession,
        scope: &RealmScope,
        base_url: &str,
    ) -> impl Future<Output = Result<Option<OwedLoginStep>, CoreError>> + Send;
}
