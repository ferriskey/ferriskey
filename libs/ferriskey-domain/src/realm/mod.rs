pub mod ports;
pub mod scope;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::str::FromStr;
use thiserror::Error;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::authentication::assurance::AcrLoaMap;
use crate::common::locale::Locale;
use crate::role::entities::Role;
use crate::{generate_timestamp, generate_uuid_v7};

#[derive(Debug, Copy, Clone, PartialEq, Eq, Serialize, Deserialize, Ord, PartialOrd, ToSchema)]
pub struct RealmId(Uuid);

impl RealmId {
    pub fn new(value: Uuid) -> Self {
        Self(value)
    }
}

impl Default for RealmId {
    fn default() -> Self {
        Self::new(generate_uuid_v7())
    }
}

impl From<Uuid> for RealmId {
    fn from(value: Uuid) -> Self {
        Self(value)
    }
}

impl From<RealmId> for Uuid {
    fn from(id: RealmId) -> Self {
        id.0
    }
}

impl PartialEq<Uuid> for RealmId {
    fn eq(&self, other: &Uuid) -> bool {
        self.0.eq(other)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SmtpConfig {
    pub id: Uuid,
    pub realm_id: Uuid,
    pub host: String,
    pub port: u16,
    pub username: String,
    #[serde(skip_serializing)]
    pub password: String,
    pub from_email: String,
    pub from_name: String,
    pub encryption: SmtpEncryption,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum SmtpEncryption {
    Tls,
    StartTls,
    None,
}

impl SmtpEncryption {
    pub fn as_str(&self) -> &str {
        match self {
            SmtpEncryption::Tls => "tls",
            SmtpEncryption::StartTls => "starttls",
            SmtpEncryption::None => "none",
        }
    }
}

impl FromStr for SmtpEncryption {
    type Err = std::convert::Infallible;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s {
            "starttls" => SmtpEncryption::StartTls,
            "none" => SmtpEncryption::None,
            _ => SmtpEncryption::Tls,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Ord, PartialOrd, ToSchema)]
pub struct Realm {
    pub id: RealmId,
    pub name: String,
    /// Human-readable label shown in the login and admin UI.
    ///
    /// Unlike `name` (which is the URL slug and must stay URL-safe), this can
    /// contain whitespace and be changed freely without breaking realm URLs.
    /// Falls back to `name` when unset.
    pub display_name: Option<String>,
    pub settings: Option<RealmSetting>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RealmFilter {
    pub search: Option<String>,
    pub name: Option<String>,
    pub display_name: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RealmSortField {
    Name,
    #[default]
    CreatedAt,
    UpdatedAt,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LoginAlias {
    Username,
    Email,
}

impl std::fmt::Display for LoginAlias {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LoginAlias::Username => write!(f, "username"),
            LoginAlias::Email => write!(f, "email"),
        }
    }
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum LoginAliasesError {
    #[error("login aliases list must not be empty")]
    Empty,
    #[error("login aliases list must not contain duplicates")]
    Duplicate,
    #[error("unknown login alias: {0}")]
    Unknown(String),
}

impl FromStr for LoginAlias {
    type Err = LoginAliasesError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "username" => Ok(LoginAlias::Username),
            "email" => Ok(LoginAlias::Email),
            other => Err(LoginAliasesError::Unknown(other.to_string())),
        }
    }
}

/// Ordered, non-empty, duplicate-free list of login identifiers a realm accepts.
/// Order encodes precedence: the first alias that resolves a user wins.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, ToSchema)]
#[serde(try_from = "Vec<LoginAlias>", into = "Vec<LoginAlias>")]
#[schema(value_type = Vec<LoginAlias>)]
pub struct LoginAliases(Vec<LoginAlias>);

impl LoginAliases {
    pub fn try_new(aliases: Vec<LoginAlias>) -> Result<Self, LoginAliasesError> {
        if aliases.is_empty() {
            return Err(LoginAliasesError::Empty);
        }
        let mut seen = Vec::with_capacity(aliases.len());
        for alias in &aliases {
            if seen.contains(alias) {
                return Err(LoginAliasesError::Duplicate);
            }
            seen.push(*alias);
        }
        Ok(Self(aliases))
    }

    pub fn as_slice(&self) -> &[LoginAlias] {
        &self.0
    }
}

impl Default for LoginAliases {
    fn default() -> Self {
        Self(vec![LoginAlias::Username])
    }
}

impl TryFrom<Vec<LoginAlias>> for LoginAliases {
    type Error = LoginAliasesError;
    fn try_from(value: Vec<LoginAlias>) -> Result<Self, Self::Error> {
        LoginAliases::try_new(value)
    }
}

impl From<LoginAliases> for Vec<LoginAlias> {
    fn from(value: LoginAliases) -> Self {
        value.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Ord, PartialOrd, ToSchema)]
pub struct RealmSetting {
    pub id: Uuid,
    pub realm_id: RealmId,
    pub default_signing_algorithm: Option<String>,
    pub user_registration_enabled: bool,
    pub forgot_password_enabled: bool,
    pub remember_me_enabled: bool,
    pub magic_link_enabled: bool,
    pub magic_link_ttl: u32,
    pub passkey_enabled: bool,
    pub compass_enabled: bool,
    pub access_token_lifetime: i64,
    pub refresh_token_lifetime: i64,
    pub id_token_lifetime: i64,
    pub temporary_token_lifetime: i64,
    pub reset_password_template_id: Option<Uuid>,
    pub magic_link_template_id: Option<Uuid>,
    pub email_verification_template_id: Option<Uuid>,
    pub email_verification_enabled: bool,
    pub email_verification_ttl_hours: i64,
    pub login_aliases: LoginAliases,
    pub default_locale: String,
    pub supported_locales: Vec<String>,
    pub require_mfa: bool,
    /// Whether users may change their own username from the self-service
    /// account page. Off by default: usernames are used as-is by login
    /// aliases and federation mappings, so letting every user rename
    /// themselves is an operator choice, not a default.
    pub edit_username_enabled: bool,
    pub updated_at: DateTime<Utc>,
    pub lockout_threshold: i32,
    pub lockout_duration_seconds: i32,
    pub seawatch_pii_mode: String,
    #[serde(skip_serializing)]
    pub seawatch_pseudo_key: Option<String>,
    pub webhook_retry_max_attempts: Option<i32>,
    pub webhook_retry_base_delay_ms: Option<i32>,
    pub webhook_retry_max_delay_ms: Option<i32>,
    pub webhook_retry_max_total_delay_ms: Option<i32>,
    pub cimd_enabled: bool,
    pub dcr_enabled: bool,
    pub cimd_allowed_hosts: Vec<String>,
    pub allowed_resources: Vec<String>,
    pub account_chooser_enabled: bool,
    pub account_chooser_show_email: bool,
    /// Whether every client of the realm must push its authorization
    /// requests (RFC 9126 §5).
    pub require_pushed_authorization_requests: bool,
    pub require_client_certificate_authentication: bool,
    pub require_certificate_bound_access_tokens: bool,
    pub acr_loa_map: AcrLoaMap,
    pub password_login_enabled: bool,
    pub password_login_exempt_role_id: Option<Uuid>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ResourceOwner {
    pub uri: String,
    pub client_id: Uuid,
}

/// The settings a write replaced and the ones it left.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RealmSettingUpdate {
    pub before: RealmSetting,
    pub after: RealmSetting,
}

impl RealmSetting {
    pub fn new(realm_id: RealmId, default_signing_algorithm: Option<String>) -> Self {
        let (now, timestamp) = generate_timestamp();

        Self {
            id: Uuid::new_v7(timestamp),
            realm_id,
            default_signing_algorithm,
            forgot_password_enabled: false,
            remember_me_enabled: false,
            user_registration_enabled: false,
            magic_link_enabled: false,
            magic_link_ttl: 15,
            passkey_enabled: false,
            compass_enabled: true,
            access_token_lifetime: 300,
            refresh_token_lifetime: 86400,
            id_token_lifetime: 300,
            temporary_token_lifetime: 300,
            reset_password_template_id: None,
            magic_link_template_id: None,
            email_verification_template_id: None,
            email_verification_enabled: false,
            email_verification_ttl_hours: 24,
            login_aliases: LoginAliases::default(),
            default_locale: Locale::en().to_string(),
            supported_locales: vec![Locale::en().to_string()],
            require_mfa: false,
            edit_username_enabled: false,
            updated_at: now,
            lockout_threshold: 10,
            lockout_duration_seconds: 900,
            seawatch_pii_mode: "off".to_string(),
            seawatch_pseudo_key: None,
            webhook_retry_max_attempts: None,
            webhook_retry_base_delay_ms: None,
            webhook_retry_max_delay_ms: None,
            webhook_retry_max_total_delay_ms: None,
            cimd_enabled: false,
            dcr_enabled: false,
            cimd_allowed_hosts: Vec::new(),
            allowed_resources: Vec::new(),
            account_chooser_enabled: false,
            account_chooser_show_email: false,
            require_pushed_authorization_requests: false,
            require_client_certificate_authentication: false,
            require_certificate_bound_access_tokens: false,
            acr_loa_map: AcrLoaMap::default(),
            password_login_enabled: true,
            password_login_exempt_role_id: None,
        }
    }

    /// Returns whether a user holding `user_roles` may authenticate with a
    /// local/federated password or magic link under this realm's settings.
    pub fn allows_password_login_for(&self, user_roles: &[Role]) -> bool {
        if self.password_login_enabled {
            return true;
        }
        let Some(exempt_role_id) = self.password_login_exempt_role_id else {
            return false;
        };
        user_roles.iter().any(|role| role.id == exempt_role_id)
    }
}

impl Realm {
    pub fn new(name: String) -> Self {
        let now = Utc::now();

        Self {
            id: RealmId::default(),
            name,
            display_name: None,
            settings: None,
            created_at: now,
            updated_at: now,
        }
    }

    pub fn can_delete(&self) -> bool {
        self.name != "master"
    }
}

#[cfg(test)]
mod login_alias_tests {
    use super::*;
    use std::str::FromStr;

    #[test]
    fn parses_known_aliases() {
        assert_eq!(
            LoginAlias::from_str("username").unwrap(),
            LoginAlias::Username
        );
        assert_eq!(LoginAlias::from_str("email").unwrap(), LoginAlias::Email);
    }

    #[test]
    fn rejects_unknown_alias() {
        assert!(LoginAlias::from_str("phone").is_err());
    }

    #[test]
    fn display_roundtrips() {
        assert_eq!(LoginAlias::Username.to_string(), "username");
        assert_eq!(LoginAlias::Email.to_string(), "email");
    }

    #[test]
    fn try_new_rejects_empty() {
        assert!(matches!(
            LoginAliases::try_new(vec![]),
            Err(LoginAliasesError::Empty)
        ));
    }

    #[test]
    fn try_new_rejects_duplicates() {
        let dup = vec![LoginAlias::Email, LoginAlias::Email];
        assert!(matches!(
            LoginAliases::try_new(dup),
            Err(LoginAliasesError::Duplicate)
        ));
    }

    #[test]
    fn try_new_preserves_order() {
        let aliases = LoginAliases::try_new(vec![LoginAlias::Email, LoginAlias::Username]).unwrap();
        assert_eq!(
            aliases.as_slice(),
            &[LoginAlias::Email, LoginAlias::Username]
        );
    }

    #[test]
    fn default_is_username_only() {
        assert_eq!(LoginAliases::default().as_slice(), &[LoginAlias::Username]);
    }

    #[test]
    fn serde_rejects_empty_array() {
        let json = "[]";
        assert!(serde_json::from_str::<LoginAliases>(json).is_err());
    }

    #[test]
    fn serde_roundtrips_valid_list() {
        let json = r#"["email","username"]"#;
        let parsed: LoginAliases = serde_json::from_str(json).unwrap();
        assert_eq!(
            parsed.as_slice(),
            &[LoginAlias::Email, LoginAlias::Username]
        );
        assert_eq!(serde_json::to_string(&parsed).unwrap(), json);
    }
}

#[cfg(test)]
mod password_login_setting_tests {
    use super::*;

    fn role(realm_id: RealmId, client_id: Option<Uuid>) -> Role {
        let now = Utc::now();
        Role {
            id: Uuid::now_v7(),
            name: "break-glass".to_string(),
            description: None,
            permissions: vec![],
            realm_id,
            client_id,
            client: None,
            require_mfa: false,
            created_at: now,
            updated_at: now,
        }
    }

    #[test]
    fn defaults_allow_password_login() {
        let realm_id = RealmId::default();
        let settings = RealmSetting::new(realm_id, None);
        assert!(settings.password_login_enabled);
        assert_eq!(settings.password_login_exempt_role_id, None);
        assert!(settings.allows_password_login_for(&[]));
    }

    #[test]
    fn disabled_without_exempt_role_refuses_everyone() {
        let realm_id = RealmId::default();
        let mut settings = RealmSetting::new(realm_id, None);
        settings.password_login_enabled = false;
        let other = role(realm_id, None);

        assert!(!settings.allows_password_login_for(&[]));
        assert!(!settings.allows_password_login_for(&[other]));
    }

    #[test]
    fn disabled_with_exempt_realm_or_client_role_allows_only_holders() {
        let realm_id = RealmId::default();
        let realm_role = role(realm_id, None);
        let client_role = role(realm_id, Some(Uuid::now_v7()));
        let other_role = role(realm_id, None);

        let mut settings = RealmSetting::new(realm_id, None);
        settings.password_login_enabled = false;
        settings.password_login_exempt_role_id = Some(realm_role.id);

        assert!(settings.allows_password_login_for(std::slice::from_ref(&realm_role)));
        assert!(!settings.allows_password_login_for(std::slice::from_ref(&other_role)));
        assert!(!settings.allows_password_login_for(&[]));

        settings.password_login_exempt_role_id = Some(client_role.id);
        assert!(settings.allows_password_login_for(std::slice::from_ref(&client_role)));
        assert!(!settings.allows_password_login_for(std::slice::from_ref(&realm_role)));
    }
}
