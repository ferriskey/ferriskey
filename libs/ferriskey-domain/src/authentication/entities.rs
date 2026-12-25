use crate::certificate::Confirmation;
use std::collections::HashMap;
use std::fmt::Display;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use thiserror::Error;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::auth::Identity;
use crate::authentication::value_objects::{CodeChallengeMethod, SessionOrigin};
use crate::realm::scope::{RealmScope, Scoped};
use crate::session::entities::UserSession;
use crate::user::entities::RequiredAction;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct JwtToken {
    access_token: String,
    token_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    refresh_token: Option<String>,
    expires_in: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    refresh_expires_in: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    session_state: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    id_token: Option<String>,
}

impl JwtToken {
    pub fn new(
        access_token: String,
        token_type: String,
        refresh_token: String,
        expires_in: u32,
        refresh_expires_in: u32,
        session_state: Option<String>,
        id_token: Option<String>,
    ) -> Self {
        Self {
            access_token,
            token_type,
            refresh_token: Some(refresh_token),
            expires_in,
            refresh_expires_in: Some(refresh_expires_in),
            session_state,
            id_token,
        }
    }

    pub fn bearer(access_token: String, expires_in: u32, id_token: Option<String>) -> Self {
        Self {
            access_token,
            token_type: "Bearer".to_string(),
            refresh_token: None,
            expires_in,
            refresh_expires_in: None,
            session_state: None,
            id_token,
        }
    }

    pub fn access_token(&self) -> &str {
        &self.access_token
    }
}

#[derive(Serialize, Deserialize)]
pub struct RefreshClaims {
    pub sub: String,
    pub exp: usize,
    pub jti: String,
}

impl RefreshClaims {
    pub fn new(sub: String, exp: usize, jti: String) -> Self {
        Self { sub, exp, jti }
    }
}

/// Audience (`aud`) claim for RFC 7662 §2.2 / RFC 7519 §4.1.3 token introspection.
/// Serializes as a JSON string for a single audience and as a JSON array of
/// strings for multiple audiences.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(untagged)]
pub enum IntrospectionAudience {
    Single(String),
    Multiple(Vec<String>),
}

impl IntrospectionAudience {
    pub fn from_audiences(mut audiences: Vec<String>) -> Option<Self> {
        match audiences.len() {
            0 => None,
            1 => audiences.pop().map(Self::Single),
            _ => Some(Self::Multiple(audiences)),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema, Default)]
pub struct TokenIntrospectionResponse {
    pub active: bool,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub azp: Option<String>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub preferred_username: Option<String>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub sub: Option<String>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub sid: Option<String>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_type: Option<String>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cnf: Option<Confirmation>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub exp: Option<i64>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub iat: Option<i64>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub nbf: Option<i64>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub aud: Option<IntrospectionAudience>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub iss: Option<String>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub jti: Option<String>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub realm: Option<String>,

    /// Additional mapped claims (such as `realm_access`, `resource_access`,
    /// `groups`, or custom protocol mapper outputs) flattened at the top level.
    #[serde(flatten, default)]
    pub additional_claims: HashMap<String, serde_json::Value>,
}

#[cfg(test)]
mod tests {
    use super::{IntrospectionAudience, TokenIntrospectionResponse};
    use serde_json::json;
    use std::collections::HashMap;
    use utoipa::PartialSchema;

    #[test]
    fn inactive_serializes_to_rfc7662_minimal_shape() {
        let body = TokenIntrospectionResponse {
            active: false,
            ..Default::default()
        };

        let v = serde_json::to_value(body).unwrap();
        assert_eq!(v, json!({ "active": false }));
    }

    #[test]
    fn single_audience_serializes_as_json_string() {
        let body = TokenIntrospectionResponse {
            active: true,
            aud: IntrospectionAudience::from_audiences(vec!["billing-api".to_string()]),
            ..Default::default()
        };

        let v = serde_json::to_value(&body).unwrap();
        assert_eq!(v["aud"], json!("billing-api"));

        let round_trip: TokenIntrospectionResponse = serde_json::from_value(v).unwrap();
        assert_eq!(round_trip, body);
    }

    #[test]
    fn multiple_audiences_serialize_as_json_array() {
        let body = TokenIntrospectionResponse {
            active: true,
            aud: IntrospectionAudience::from_audiences(vec![
                "master-realm".to_string(),
                "account".to_string(),
            ]),
            ..Default::default()
        };

        let v = serde_json::to_value(&body).unwrap();
        assert_eq!(v["aud"], json!(["master-realm", "account"]));

        let round_trip: TokenIntrospectionResponse = serde_json::from_value(v).unwrap();
        assert_eq!(round_trip, body);
    }

    #[test]
    fn empty_audiences_omit_aud_field() {
        assert_eq!(IntrospectionAudience::from_audiences(vec![]), None);

        let body = TokenIntrospectionResponse {
            active: true,
            aud: IntrospectionAudience::from_audiences(vec![]),
            ..Default::default()
        };

        let v = serde_json::to_value(body).unwrap();
        assert!(v.get("aud").is_none());
    }

    #[test]
    fn active_response_flattens_additional_claims_alongside_standard_fields() {
        let mut additional_claims = HashMap::new();
        additional_claims.insert(
            "realm_access".to_string(),
            json!({ "roles": ["admin", "ops"] }),
        );
        additional_claims.insert("tenant".to_string(), json!("acme"));

        let body = TokenIntrospectionResponse {
            active: true,
            client_id: Some("svc-client".to_string()),
            azp: Some("svc-client".to_string()),
            username: Some("service-account-svc-client".to_string()),
            preferred_username: Some("service-account-svc-client".to_string()),
            email: Some("svc@example.com".to_string()),
            sid: Some("session-123".to_string()),
            additional_claims,
            ..Default::default()
        };

        let v = serde_json::to_value(&body).unwrap();
        assert_eq!(v["active"], json!(true));
        assert_eq!(v["client_id"], json!("svc-client"));
        assert_eq!(v["azp"], json!("svc-client"));
        assert_eq!(v["username"], json!("service-account-svc-client"));
        assert_eq!(v["preferred_username"], json!("service-account-svc-client"));
        assert_eq!(v["email"], json!("svc@example.com"));
        assert_eq!(v["sid"], json!("session-123"));
        assert_eq!(v["realm_access"]["roles"], json!(["admin", "ops"]));
        assert_eq!(v["tenant"], json!("acme"));
        assert!(v.get("additional_claims").is_none());

        let round_trip: TokenIntrospectionResponse = serde_json::from_value(v).unwrap();
        assert_eq!(round_trip, body);
    }

    #[test]
    fn openapi_schema_exposes_new_fields_and_additional_properties() {
        let schema = serde_json::to_value(TokenIntrospectionResponse::schema()).unwrap();
        let props = schema["properties"].as_object().expect("object properties");
        for field in [
            "active",
            "azp",
            "preferred_username",
            "username",
            "email",
            "sid",
            "aud",
        ] {
            assert!(
                props.contains_key(field),
                "missing schema property {field} in {schema}"
            );
        }
        assert!(
            !props.contains_key("additional_claims"),
            "flattened additional_claims must not appear as a literal property: {schema}"
        );
    }
}

#[derive(Debug, Clone, Error)]
pub enum AuthenticationError {
    #[error("Token not found")]
    NotFound,

    #[error("Service account not found")]
    ServiceAccountNotFound,

    #[error("Invalid client")]
    Invalid,

    #[error("Invalid realm")]
    InvalidRealm,

    #[error("Invalid client")]
    InvalidClient,

    #[error("Invalid user")]
    InvalidUser,

    #[error("Password is invalid")]
    InvalidPassword,

    #[error("Invalid state")]
    InvalidState,

    #[error("Invalid refresh token")]
    InvalidRefreshToken,

    #[error("Internal server error")]
    InternalServerError,

    #[error("Invalid client secret")]
    InvalidClientSecret,

    #[error("Invalid authorization request")]
    InvalidRequest,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub enum GrantType {
    #[default]
    #[serde(rename = "authorization_code")]
    Code,

    #[serde(rename = "password")]
    Password,

    #[serde(rename = "client_credentials")]
    Credentials,

    #[serde(rename = "refresh_token")]
    RefreshToken,

    #[serde(rename = "urn:ietf:params:oauth:grant-type:device_code")]
    DeviceCode,

    #[serde(rename = "urn:ietf:params:oauth:grant-type:token-exchange")]
    TokenExchange,
}

impl Display for GrantType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GrantType::Code => write!(f, "code"),
            GrantType::Password => write!(f, "password"),
            GrantType::Credentials => write!(f, "credentials"),
            GrantType::RefreshToken => write!(f, "refresh_token"),
            GrantType::DeviceCode => write!(f, "urn:ietf:params:oauth:grant-type:device_code"),
            GrantType::TokenExchange => {
                write!(f, "urn:ietf:params:oauth:grant-type:token-exchange")
            }
        }
    }
}

pub const OPENID_CONNECT_PROTOCOL: &str = "openid-connect";
pub const SAML_PROTOCOL: &str = "saml";

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default, Serialize, Deserialize, ToSchema,
)]
pub enum AuthProtocol {
    #[default]
    #[serde(rename = "openid-connect")]
    OpenIdConnect,
    #[serde(rename = "saml")]
    Saml,
}

impl AuthProtocol {
    pub fn as_str(self) -> &'static str {
        match self {
            AuthProtocol::OpenIdConnect => OPENID_CONNECT_PROTOCOL,
            AuthProtocol::Saml => SAML_PROTOCOL,
        }
    }
}

impl Display for AuthProtocol {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for AuthProtocol {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            OPENID_CONNECT_PROTOCOL => Ok(AuthProtocol::OpenIdConnect),
            SAML_PROTOCOL => Ok(AuthProtocol::Saml),
            other => Err(format!("unsupported authentication protocol: {other}")),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthCompletion {
    Redirect {
        url: String,
    },
    FormPost {
        action_url: String,
        body: String,
        relay_state: Option<String>,
    },
}

impl AuthCompletion {
    pub fn redirect_url(&self) -> Option<&str> {
        match self {
            AuthCompletion::Redirect { url } => Some(url),
            AuthCompletion::FormPost { .. } => None,
        }
    }

    pub fn into_redirect_url(self) -> Option<String> {
        match self {
            AuthCompletion::Redirect { url } => Some(url),
            AuthCompletion::FormPost { .. } => None,
        }
    }
}

pub struct AuthInput {
    pub client_id: String,
    pub realm_name: String,
    pub redirect_uri: String,
    pub response_type: String,
    pub scope: Option<String>,
    pub state: Option<String>,
    pub nonce: Option<String>,
    pub code_challenge: Option<String>,
    pub code_challenge_method: Option<CodeChallengeMethod>,
    pub ip_address: Option<String>,
    pub user_agent: Option<String>,
    pub prompt_consent: bool,
    pub issuer: Option<String>,
    pub resource: Option<String>,
    pub max_age: Option<i64>,
    /// Whether the parameters come from a pushed authorization request
    /// (RFC 9126) rather than from the query string.
    pub pushed: bool,
    /// The `acr` values the client asked for, space-separated in its order
    /// of preference.
    pub acr_values: Option<String>,
    /// The `acr` was requested as an essential claim: refuse the request
    /// when the realm knows none of the values.
    pub acr_essential: bool,
}

pub struct ExchangeTokenInput {
    pub realm_name: String,
    pub client_id: String,
    pub client_credential: crate::authentication::client_credential::ClientCredential,
    pub client_certificate: Option<crate::certificate::ClientCertificate>,
    pub code: Option<String>,
    pub username: Option<String>,
    pub password: Option<String>,
    pub refresh_token: Option<String>,
    pub base_url: String,
    pub grant_type: GrantType,
    pub scope: Option<String>,
    /// Set for the `urn:ietf:params:oauth:grant-type:device_code` grant.
    pub device_code: Option<String>,
    pub code_verifier: Option<String>,
    /// REQUIRED for the `authorization_code` grant (RFC 6749 §4.1.3): must be
    /// identical to the one sent in the authorization request.
    pub redirect_uri: Option<String>,
    pub ip_address: Option<String>,
    pub user_agent: Option<String>,
    pub trace_id: Option<String>,
    pub resource: Option<String>,
}

impl ExchangeTokenInput {
    pub fn origin(&self) -> SessionOrigin {
        SessionOrigin {
            user_agent: self.user_agent.clone(),
            ip_address: self.ip_address.clone(),
            trace_id: self.trace_id.clone(),
        }
    }
}

pub struct AuthorizeRequestOutput {
    pub identity: Identity,
}

pub struct AuthenticateInput {
    pub realm_name: String,
    pub client_id: String,
    pub session_code: Uuid,
    pub base_url: String,
    /// Origin of the webapp the browser is sent to when a step needs a page,
    /// such as the consent screen.
    pub webapp_base_url: String,
    pub auth_method: AuthenticationMethod,
}

impl AuthenticateInput {
    #[allow(clippy::too_many_arguments)]
    pub fn with_user_credentials(
        realm_name: String,
        client_id: String,
        session_code: Uuid,
        base_url: String,
        webapp_base_url: String,
        username: String,
        password: String,
        remember_me: bool,
    ) -> Self {
        Self {
            realm_name,
            client_id,
            session_code,
            base_url,
            webapp_base_url,
            auth_method: AuthenticationMethod::UserCredentials {
                username,
                password,
                remember_me,
            },
        }
    }

    pub fn with_sso_session(
        realm_name: String,
        client_id: String,
        session_code: Uuid,
        base_url: String,
        webapp_base_url: String,
        cookie: String,
        max_age: Option<i64>,
    ) -> Self {
        Self {
            realm_name,
            client_id,
            session_code,
            base_url,
            webapp_base_url,
            auth_method: AuthenticationMethod::SsoSession { cookie, max_age },
        }
    }

    pub fn is_credential_auth(&self) -> bool {
        matches!(
            self.auth_method,
            AuthenticationMethod::UserCredentials { .. }
        )
    }
}

pub struct AuthenticateOutput {
    pub user_id: Uuid,
    pub status: AuthenticationStepStatus,
    pub authorization_code: Option<String>,
    pub temporary_token: Option<String>,
    pub required_actions: Vec<RequiredAction>,
    pub redirect_url: Option<String>,
    pub completion: Option<AuthCompletion>,
    pub session_state: Option<String>,
    pub email: Option<String>,
    pub sso_cookie: Option<String>,
    /// `Max-Age` of `sso_cookie`; `None` makes it a browser-session cookie.
    pub sso_session_max_age_secs: Option<i64>,
}

impl AuthenticateOutput {
    pub fn complete(
        user_id: Uuid,
        authorization_code: String,
        completion: AuthCompletion,
        sso_cookie: Option<String>,
        sso_session_max_age_secs: Option<i64>,
    ) -> Self {
        Self {
            user_id,
            status: AuthenticationStepStatus::Success,
            authorization_code: Some(authorization_code),
            temporary_token: None,
            required_actions: Vec::new(),
            redirect_url: completion.redirect_url().map(str::to_string),
            completion: Some(completion),
            session_state: None,
            email: None,
            sso_cookie,
            sso_session_max_age_secs,
        }
    }

    pub fn requires_actions(
        user_id: Uuid,
        required_actions: Vec<RequiredAction>,
        temporary_token: String,
    ) -> Self {
        Self {
            user_id,
            status: AuthenticationStepStatus::RequiresActions,
            authorization_code: None,
            temporary_token: Some(temporary_token),
            required_actions,
            redirect_url: None,
            completion: None,
            session_state: None,
            email: None,
            sso_cookie: None,
            sso_session_max_age_secs: None,
        }
    }

    pub fn requires_otp_challenge(
        user_id: Uuid,
        temporary_token: String,
        email: Option<String>,
    ) -> Self {
        Self {
            user_id,
            status: AuthenticationStepStatus::RequiresOtpChallenge,
            authorization_code: None,
            temporary_token: Some(temporary_token),
            required_actions: Vec::new(),
            redirect_url: None,
            completion: None,
            session_state: None,
            email,
            sso_cookie: None,
            sso_session_max_age_secs: None,
        }
    }
}

#[derive(Debug)]
pub struct CredentialsAuthParams {
    pub realm: RealmScope,
    pub session_code: Uuid,
    pub base_url: String,
    pub webapp_base_url: String,
    pub username: String,
    pub password: String,
    pub remember_me: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum AuthenticationStepStatus {
    Success,
    RequiresActions,
    RequiresOtpChallenge,
    Failed,
}

#[derive(Debug, Clone)]
pub enum SsoSessionBinding {
    Open,
    Resume {
        session: Box<Scoped<UserSession>>,
        cookie: String,
    },
    Keep {
        session: Box<UserSession>,
    },
}

#[derive(Debug, Clone)]
pub enum AuthenticationMethod {
    UserCredentials {
        username: String,
        password: String,
        remember_me: bool,
    },
    /// `max_age` is the OIDC parameter: refuse a session whose last
    /// interactive authentication is older than that many seconds.
    SsoSession {
        cookie: String,
        max_age: Option<i64>,
    },
}

#[cfg(test)]
mod grant_type_tests {
    use super::*;

    const TOKEN_EXCHANGE_URN: &str = "urn:ietf:params:oauth:grant-type:token-exchange";

    #[test]
    fn grant_type_token_exchange_serde_round_trips_to_exact_urn() {
        let json = format!("\"{TOKEN_EXCHANGE_URN}\"");
        let parsed: GrantType = serde_json::from_str(&json)
            .expect("token-exchange URN should deserialize into GrantType");
        assert_eq!(serde_json::to_string(&parsed).unwrap(), json);
    }

    #[test]
    fn grant_type_token_exchange_displays_full_urn() {
        let json = format!("\"{TOKEN_EXCHANGE_URN}\"");
        let parsed: GrantType = serde_json::from_str(&json)
            .expect("token-exchange URN should deserialize into GrantType");
        assert_eq!(parsed.to_string(), TOKEN_EXCHANGE_URN);
    }
}

#[cfg(test)]
mod auth_protocol_tests {
    use super::*;

    #[test]
    fn auth_protocol_round_trips_through_the_value_stored_in_the_client_row() {
        for protocol in [AuthProtocol::OpenIdConnect, AuthProtocol::Saml] {
            assert_eq!(
                protocol.to_string().parse::<AuthProtocol>(),
                Ok(protocol),
                "{protocol} must survive a database round trip"
            );
        }
    }

    #[test]
    fn auth_protocol_defaults_to_the_value_every_existing_row_carries() {
        assert_eq!(AuthProtocol::default().as_str(), "openid-connect");
    }

    #[test]
    fn an_unknown_protocol_is_rejected_rather_than_treated_as_openid_connect() {
        assert!("ws-federation".parse::<AuthProtocol>().is_err());
    }

    #[test]
    fn only_a_redirect_completion_yields_a_redirect_url() {
        let redirect = AuthCompletion::Redirect {
            url: "https://client.example/cb?code=C".to_string(),
        };
        assert_eq!(
            redirect.redirect_url(),
            Some("https://client.example/cb?code=C")
        );

        let form_post = AuthCompletion::FormPost {
            action_url: "https://sp.example/acs".to_string(),
            body: "PHNhbWxwOlJlc3BvbnNlLz4=".to_string(),
            relay_state: Some("relay".to_string()),
        };
        assert_eq!(form_post.redirect_url(), None);
        assert_eq!(form_post.into_redirect_url(), None);
    }
}
