use crate::identity_provider::IdentityProviderConfig;
use crate::identity_provider::mapper::UpstreamClaims;
use crate::identity_provider::value_objects::{
    DEFAULT_EMAIL_VERIFIED_CLAIM, validate_email_verified_claim,
};
use chrono::{DateTime, Utc};
use ferriskey_domain::authentication::value_objects::OpenedSsoSession;
use ferriskey_domain::common::app_errors::CoreError;
use serde::{Deserialize, Deserializer, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

/// OAuth2/OIDC provider configuration extracted from the identity provider's config JSONB
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OAuthProviderConfig {
    /// OAuth client ID
    pub client_id: String,

    /// OAuth client secret
    pub client_secret: String,

    /// Authorization endpoint URL
    pub authorization_url: String,

    /// Token endpoint URL
    pub token_url: String,

    /// Userinfo endpoint URL (optional, can extract from ID token)
    pub userinfo_url: Option<String>,

    /// JWKS endpoint URL for ID token validation
    pub jwks_url: Option<String>,

    /// OAuth scopes to request
    #[serde(deserialize_with = "deserialize_scopes")]
    pub scopes: Vec<String>,

    /// Default scopes if none specified
    pub default_scopes: Option<String>,

    /// Whether to use PKCE
    pub use_pkce: Option<bool>,

    /// Expected issuer for ID token validation
    pub issuer: Option<String>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_id: Option<String>,

    /// Claim name used to check whether the provider verified the user's email
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email_verified_claim: Option<String>,
}

impl OAuthProviderConfig {
    pub fn email_verified_claim(&self) -> &str {
        self.email_verified_claim
            .as_deref()
            .filter(|claim| !claim.trim().is_empty())
            .unwrap_or(DEFAULT_EMAIL_VERIFIED_CLAIM)
    }
}

fn deserialize_scopes<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum StringOrVec {
        String(String),
        Vec(Vec<String>),
    }

    match StringOrVec::deserialize(deserializer)? {
        StringOrVec::String(s) => Ok(s.split_whitespace().map(String::from).collect()),
        StringOrVec::Vec(v) => Ok(v),
    }
}

fn is_valid_http_endpoint(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    let Ok(parsed) = url::Url::parse(trimmed) else {
        return false;
    };
    matches!(parsed.scheme(), "http" | "https")
        && parsed.host_str().is_some_and(|host| !host.is_empty())
        && parsed.port_or_known_default().is_some()
}

impl OAuthProviderConfig {
    /// Returns true when the parsed OAuth/OIDC configuration has the minimum
    /// credentials and valid HTTP(S) endpoints needed for the broker to initiate login.
    pub fn is_usable(&self) -> bool {
        !self.client_id.trim().is_empty()
            && !self.client_secret.trim().is_empty()
            && is_valid_http_endpoint(&self.authorization_url)
            && is_valid_http_endpoint(&self.token_url)
    }

    /// Returns true when a raw persisted JSON config parses into a usable
    /// broker configuration.
    pub fn is_raw_config_usable(config: &serde_json::Value) -> bool {
        Self::try_from(config.clone()).is_ok_and(|parsed| parsed.is_usable())
    }
}

impl TryFrom<serde_json::Value> for OAuthProviderConfig {
    type Error = CoreError;

    fn try_from(value: serde_json::Value) -> Result<Self, Self::Error> {
        let mut config: Self = serde_json::from_value(value).map_err(|e| {
            CoreError::InvalidProviderConfiguration(format!(
                "Failed to parse OAuth provider config: {}",
                e
            ))
        })?;

        if let Some(claim) = config.email_verified_claim.as_deref() {
            if claim.trim().is_empty() {
                config.email_verified_claim = None;
            } else {
                validate_email_verified_claim(claim)?;
            }
        }

        Ok(config)
    }
}

impl TryFrom<IdentityProviderConfig> for OAuthProviderConfig {
    type Error = CoreError;

    fn try_from(config: IdentityProviderConfig) -> Result<Self, Self::Error> {
        let mut extra = match config.extra {
            serde_json::Value::Object(map) => map,
            serde_json::Value::Null => serde_json::Map::new(),
            _ => {
                return Err(CoreError::InvalidProviderConfiguration(
                    "Provider configuration must be a JSON object".to_string(),
                ));
            }
        };

        let client_id = config.client_id.ok_or_else(|| {
            CoreError::InvalidProviderConfiguration("Missing client_id".to_string())
        })?;
        let client_secret = config.client_secret.ok_or_else(|| {
            CoreError::InvalidProviderConfiguration("Missing client_secret".to_string())
        })?;

        extra.insert(
            "client_id".to_string(),
            serde_json::Value::String(client_id),
        );
        extra.insert(
            "client_secret".to_string(),
            serde_json::Value::String(client_secret.expose().clone()),
        );

        OAuthProviderConfig::try_from(serde_json::Value::Object(extra))
    }
}

/// Input for initiating broker login
#[derive(Debug, Clone)]
pub struct BrokerLoginInput {
    /// Realm name
    pub realm_name: String,

    /// Identity provider alias
    pub alias: String,

    /// Client ID from the original OAuth request
    pub client_id: String,

    /// Redirect URI to return to after authentication
    pub redirect_uri: String,

    /// OAuth response type (typically "code")
    pub response_type: String,

    /// Requested scopes
    pub scope: Option<String>,

    /// Client's state parameter
    pub state: Option<String>,

    /// OIDC nonce parameter
    pub nonce: Option<String>,

    pub code_challenge: Option<String>,

    pub code_challenge_method: Option<String>,

    pub cookie_session_id: Option<Uuid>,

    /// Base URL of the API server (e.g., "https://auth.example.com")
    pub base_url: String,
}

/// Output from broker login initiation
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct BrokerLoginOutput {
    /// URL to redirect the user to for IdP authentication
    pub authorization_url: String,

    /// Broker session ID for tracking
    pub broker_session_id: Uuid,
}

/// Input for broker callback handling
#[derive(Debug, Clone)]
pub struct BrokerCallbackInput {
    /// Realm name
    pub realm_name: String,

    /// Identity provider alias
    pub alias: String,

    /// Authorization code from IdP
    pub code: Option<String>,

    /// State parameter from IdP (for CSRF validation)
    pub state: String,

    /// Error code from IdP (if authentication failed)
    pub error: Option<String>,

    /// Error description from IdP
    pub error_description: Option<String>,

    /// Base URL of the API server (e.g., "https://auth.example.com")
    pub base_url: String,

    pub webapp_base_url: String,

    pub ip_address: Option<String>,

    pub user_agent: Option<String>,

    pub initiated_session_id: Option<Uuid>,
}

/// Output from broker callback handling
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct BrokerCallbackOutput {
    /// URL to redirect the user to (client's redirect_uri with code)
    pub redirect_url: String,

    /// Authorization code for the client
    pub authorization_code: Option<String>,

    /// FerrisKey user ID
    pub user_id: Uuid,

    /// Whether this is a newly created user
    pub is_new_user: bool,

    /// OAuth client ID related to this broker authentication
    pub client_id: String,

    pub browser_session_id: Option<Uuid>,

    #[serde(skip)]
    pub sso_session: Option<OpenedSsoSession>,

    /// The step token of a login that still owes a step, for the
    /// login-action cookie.
    #[serde(skip)]
    pub login_action_token: Option<String>,
}

/// User info extracted from IdP tokens
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BrokeredUserInfo {
    /// IdP's unique user ID (subject claim)
    pub subject: String,

    /// Whether `subject` was synthesized from a non-OIDC fallback claim (such as OAuth `id`)
    /// instead of an explicit string `sub` claim.
    #[serde(skip)]
    pub subject_from_fallback: bool,

    /// User's email address
    pub email: Option<String>,

    /// Whether the email is verified
    pub email_verified: Option<bool>,

    /// Full name
    pub name: Option<String>,

    /// First/given name
    pub given_name: Option<String>,

    /// Last/family name
    pub family_name: Option<String>,

    /// Preferred username
    pub preferred_username: Option<String>,

    /// Profile picture URL
    pub picture: Option<String>,

    #[serde(skip)]
    pub claims: UpstreamClaims,
}

impl BrokeredUserInfo {
    pub fn email_verified_claim(claim: &serde_json::Value) -> Option<bool> {
        match claim {
            serde_json::Value::Bool(verified) => Some(*verified),
            serde_json::Value::String(verified) => match verified.trim() {
                v if v.eq_ignore_ascii_case("true") => Some(true),
                v if v.eq_ignore_ascii_case("false") => Some(false),
                _ => None,
            },
            _ => None,
        }
    }

    /// Get the best username to use for account creation
    pub fn get_username(&self, idp_alias: &str) -> String {
        self.preferred_username
            .clone()
            .or_else(|| self.email.clone())
            .unwrap_or_else(|| format!("{}_{}", idp_alias, self.subject))
    }
}

/// OAuth token response from IdP
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OAuthTokenResponse {
    /// Access token
    pub access_token: String,

    /// Token type (usually "Bearer")
    pub token_type: String,

    /// Token expiration in seconds
    pub expires_in: Option<u64>,

    /// Refresh token (optional)
    pub refresh_token: Option<String>,

    /// ID token (for OIDC)
    pub id_token: Option<String>,

    /// Scopes granted
    pub scope: Option<String>,
}

/// Request to create an identity provider link
#[derive(Debug, Clone)]
pub struct CreateIdentityProviderLinkRequest {
    pub user_id: Uuid,
    pub identity_provider_id: Uuid,
    pub identity_provider_user_id: String,
    pub identity_provider_username: String,
    pub token: Option<String>,
}

/// Request to create a broker auth session
#[derive(Debug, Clone)]
pub struct CreateBrokerAuthSessionRequest {
    pub realm_id: Uuid,
    pub identity_provider_id: Uuid,
    pub client_id: Uuid,
    pub redirect_uri: String,
    pub response_type: String,
    pub scope: String,
    pub state: Option<String>,
    pub nonce: Option<String>,
    pub broker_state: String,
    pub code_verifier: Option<String>,
    pub code_challenge: Option<String>,
    pub code_challenge_method: Option<String>,
    pub auth_session_id: Option<Uuid>,
    pub expires_at: DateTime<Utc>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_oauth_provider_config_from_json() {
        let json = json!({
            "client_id": "my-client-id",
            "client_secret": "my-secret",
            "authorization_url": "https://accounts.google.com/o/oauth2/v2/auth",
            "token_url": "https://oauth2.googleapis.com/token",
            "userinfo_url": "https://openidconnect.googleapis.com/v1/userinfo",
            "scopes": ["openid", "email", "profile"],
            "use_pkce": true
        });

        let config: OAuthProviderConfig = json.try_into().unwrap();

        assert_eq!(config.client_id, "my-client-id");
        assert_eq!(
            config.authorization_url,
            "https://accounts.google.com/o/oauth2/v2/auth"
        );
        assert_eq!(config.scopes, vec!["openid", "email", "profile"]);
        assert_eq!(config.use_pkce, Some(true));
        assert_eq!(config.email_verified_claim, None);
        assert_eq!(config.email_verified_claim(), "email_verified");
    }

    #[test]
    fn oauth_provider_config_parses_and_validates_email_verified_claim() {
        let base = |claim: serde_json::Value| {
            json!({
                "client_id": "my-client-id",
                "client_secret": "my-secret",
                "authorization_url": "https://login.microsoftonline.com/common/oauth2/v2.0/authorize",
                "token_url": "https://login.microsoftonline.com/common/oauth2/v2.0/token",
                "scopes": ["openid", "email", "profile"],
                "email_verified_claim": claim
            })
        };

        let custom: OAuthProviderConfig = base(json!("xms_edov")).try_into().unwrap();
        assert_eq!(custom.email_verified_claim.as_deref(), Some("xms_edov"));
        assert_eq!(custom.email_verified_claim(), "xms_edov");

        let empty: OAuthProviderConfig = base(json!("")).try_into().unwrap();
        assert_eq!(empty.email_verified_claim, None);
        assert_eq!(empty.email_verified_claim(), "email_verified");

        let blank: OAuthProviderConfig = base(json!("   ")).try_into().unwrap();
        assert_eq!(blank.email_verified_claim, None);
        assert_eq!(blank.email_verified_claim(), "email_verified");

        let null_value: OAuthProviderConfig = base(serde_json::Value::Null).try_into().unwrap();
        assert_eq!(null_value.email_verified_claim, None);
        assert_eq!(null_value.email_verified_claim(), "email_verified");

        for invalid in [
            json!(" xms_edov"),
            json!("xms edov"),
            json!("xms\nedov"),
            json!(42),
        ] {
            let error = OAuthProviderConfig::try_from(base(invalid.clone()))
                .expect_err(&format!("invalid claim {invalid} must be rejected"));
            assert!(matches!(error, CoreError::InvalidProviderConfiguration(_)));
        }
    }

    #[test]
    fn email_verified_claim_accepts_booleans_and_their_string_form() {
        let cases = [
            (json!(true), Some(true)),
            (json!(false), Some(false)),
            (json!("true"), Some(true)),
            (json!(" TRUE "), Some(true)),
            (json!("false"), Some(false)),
            (json!("yes"), None),
            (json!(1), None),
            (serde_json::Value::Null, None),
        ];

        for (claim, expected) in cases {
            assert_eq!(
                BrokeredUserInfo::email_verified_claim(&claim),
                expected,
                "claim={claim}"
            );
        }
    }

    #[test]
    fn test_brokered_user_info_get_username() {
        let mut info = BrokeredUserInfo {
            subject: "12345".to_string(),
            ..Default::default()
        };

        // Falls back to alias_subject format
        assert_eq!(info.get_username("google"), "google_12345");

        // Prefers email if available
        info.email = Some("user@example.com".to_string());
        assert_eq!(info.get_username("google"), "user@example.com");

        // Prefers preferred_username if available
        info.preferred_username = Some("myuser".to_string());
        assert_eq!(info.get_username("google"), "myuser");
    }

    #[test]
    fn upstream_claims_are_never_serialized_and_debug_prints_keys_only() {
        let claims = match json!({"department": "finance-secret", "groups": ["g-secret"]}) {
            serde_json::Value::Object(map) => UpstreamClaims::new(map),
            _ => UpstreamClaims::default(),
        };
        let info = BrokeredUserInfo {
            subject: "42".to_string(),
            claims,
            ..Default::default()
        };

        let serialized = serde_json::to_string(&info).unwrap();
        assert!(!serialized.contains("secret"));
        assert!(!serialized.contains("department"));
        let restored: BrokeredUserInfo = serde_json::from_str(&serialized).unwrap();
        assert_eq!(restored.subject, "42");

        let printed = format!("{info:?}");
        assert!(printed.contains("department"));
        assert!(!printed.contains("secret"));
    }

    #[test]
    fn oauth_provider_config_is_usable_validates_credentials_and_http_endpoints() {
        let valid = json!({
            "client_id": "cid",
            "client_secret": "csecret",
            "authorization_url": "https://idp.example.com/oauth/authorize",
            "token_url": "https://idp.example.com/oauth/token",
            "scopes": ["openid"]
        });
        assert!(OAuthProviderConfig::is_raw_config_usable(&valid));

        let invalid_cases = [
            json!({
                "client_id": "cid",
                "client_secret": "   ",
                "authorization_url": "https://idp.example.com/oauth/authorize",
                "token_url": "https://idp.example.com/oauth/token",
                "scopes": ["openid"]
            }),
            json!({
                "client_id": "cid",
                "client_secret": "csecret",
                "authorization_url": "not-a-url",
                "token_url": "https://idp.example.com/oauth/token",
                "scopes": ["openid"]
            }),
            json!({
                "client_id": "cid",
                "client_secret": "csecret",
                "authorization_url": "https://idp.example.com/oauth/authorize",
                "token_url": "ftp://idp.example.com/oauth/token",
                "scopes": ["openid"]
            }),
            json!({
                "client_id": "cid",
                "client_secret": "csecret",
                "authorization_url": "https://",
                "token_url": "https://idp.example.com/oauth/token",
                "scopes": ["openid"]
            }),
            json!({
                "client_id": "cid",
                "client_secret": "csecret",
                "authorization_url": "https://idp.example.com:99999/oauth/authorize",
                "token_url": "https://idp.example.com/oauth/token",
                "scopes": ["openid"]
            }),
            json!({
                "client_id": "cid",
                "client_secret": "csecret",
                "authorization_url": "javascript:alert(1)",
                "token_url": "https://idp.example.com/oauth/token",
                "scopes": ["openid"]
            }),
        ];

        for invalid in invalid_cases {
            assert!(
                !OAuthProviderConfig::is_raw_config_usable(&invalid),
                "config must not be treated as usable: {invalid}"
            );
        }
    }
}
