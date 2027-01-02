use ferriskey_core::domain::authentication::assurance::AcrLoaMap;
use ferriskey_core::domain::jwt::algorithm::SigningAlgorithm;
use ferriskey_core::domain::realm::entities::{LoginAliases, ResourceOwner};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;
use validator::Validate;

#[derive(Debug, Serialize, Deserialize, Validate, ToSchema)]
pub struct CreateRealmValidator {
    #[validate(
        length(min = 1, message = "name is required"),
        custom(function = "validate_realm_slug")
    )]
    #[serde(default)]
    pub name: String,
    #[validate(length(max = 255, message = "display_name must be at most 255 characters"))]
    #[serde(default)]
    pub display_name: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, Validate, ToSchema)]
pub struct UpdateRealmValidator {
    #[validate(
        length(min = 1, message = "name is required"),
        custom(function = "validate_realm_slug")
    )]
    pub name: String,
    #[validate(length(max = 255, message = "display_name must be at most 255 characters"))]
    #[serde(default)]
    pub display_name: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, Validate, ToSchema)]
pub struct UpdateRealmSettingValidator {
    /// The algorithm new tokens are signed with. Its key is generated when the
    /// realm has none; the keys of the other algorithms stay published.
    pub default_signing_algorithm: Option<SigningAlgorithm>,

    pub user_registration_enabled: Option<bool>,
    pub forgot_password_enabled: Option<bool>,
    pub remember_me_enabled: Option<bool>,
    pub magic_link_enabled: Option<bool>,
    #[validate(range(min = 1, message = "magic_link_ttl must be greater than 0"))]
    pub magic_link_ttl: Option<u32>,
    pub passkey_enabled: Option<bool>,
    pub compass_enabled: Option<bool>,

    pub access_token_lifetime: Option<i64>,
    pub refresh_token_lifetime: Option<i64>,
    pub id_token_lifetime: Option<i64>,
    pub temporary_token_lifetime: Option<i64>,

    #[serde(default, deserialize_with = "deserialize_optional_field")]
    #[schema(value_type = Option<Uuid>)]
    pub reset_password_template_id: Option<Option<Uuid>>,
    #[serde(default, deserialize_with = "deserialize_optional_field")]
    #[schema(value_type = Option<Uuid>)]
    pub magic_link_template_id: Option<Option<Uuid>>,
    #[serde(default, deserialize_with = "deserialize_optional_field")]
    #[schema(value_type = Option<Uuid>)]
    pub email_verification_template_id: Option<Option<Uuid>>,
    pub email_verification_enabled: Option<bool>,
    #[validate(range(
        min = 1,
        max = 720,
        message = "email_verification_ttl_hours must be between 1 and 720"
    ))]
    pub email_verification_ttl_hours: Option<i64>,
    #[validate(range(
        min = 1,
        max = 100,
        message = "lockout_threshold must be between 1 and 100"
    ))]
    pub lockout_threshold: Option<i32>,
    #[validate(range(min = 0, message = "lockout_duration_seconds must be 0 or greater"))]
    pub lockout_duration_seconds: Option<i32>,
    #[validate(range(
        min = 0,
        message = "lockout_wait_increment_seconds must be 0 or greater"
    ))]
    pub lockout_wait_increment_seconds: Option<i32>,
    #[serde(default, deserialize_with = "deserialize_optional_field")]
    #[schema(value_type = Option<i32>)]
    pub lockout_max_wait_seconds: Option<Option<i32>>,
    #[serde(default, deserialize_with = "deserialize_optional_field")]
    #[schema(value_type = Option<i32>)]
    pub failure_window_seconds: Option<Option<i32>>,
    #[validate(range(min = 0, message = "permanent_lockout_after must be 0 or greater"))]
    pub permanent_lockout_after: Option<i32>,
    #[serde(default, deserialize_with = "deserialize_optional_field")]
    #[schema(value_type = Option<i32>)]
    pub lock_window_seconds: Option<Option<i32>>,
    #[schema(value_type = Option<Vec<String>>)]
    pub login_aliases: Option<LoginAliases>,
    #[serde(default, deserialize_with = "deserialize_optional_field")]
    #[schema(value_type = Option<String>)]
    pub default_locale: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_optional_field")]
    #[schema(value_type = Option<Vec<String>>)]
    pub supported_locales: Option<Option<Vec<String>>>,
    pub seawatch_pii_mode: Option<String>,
    #[serde(default, deserialize_with = "deserialize_optional_field")]
    #[schema(value_type = Option<String>)]
    pub seawatch_pseudo_key: Option<Option<String>>,
    pub require_mfa: Option<bool>,
    pub edit_username_enabled: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_optional_field")]
    #[schema(value_type = Option<i32>)]
    pub webhook_retry_max_attempts: Option<Option<i32>>,
    #[serde(default, deserialize_with = "deserialize_optional_field")]
    #[schema(value_type = Option<i32>)]
    pub webhook_retry_base_delay_ms: Option<Option<i32>>,
    #[serde(default, deserialize_with = "deserialize_optional_field")]
    #[schema(value_type = Option<i32>)]
    pub webhook_retry_max_delay_ms: Option<Option<i32>>,
    #[serde(default, deserialize_with = "deserialize_optional_field")]
    #[schema(value_type = Option<i32>)]
    pub webhook_retry_max_total_delay_ms: Option<Option<i32>>,
    pub cimd_enabled: Option<bool>,
    pub dcr_enabled: Option<bool>,
    #[validate(custom(function = "validate_cimd_allowed_hosts"))]
    pub cimd_allowed_hosts: Option<Vec<String>>,
    #[validate(custom(function = "validate_allowed_resources"))]
    pub allowed_resources: Option<Vec<String>>,
    pub account_chooser_enabled: Option<bool>,
    pub account_chooser_show_email: Option<bool>,
    /// Refuse `/auth` requests that were not pushed first (RFC 9126 §5).
    pub require_pushed_authorization_requests: Option<bool>,
    pub require_client_certificate_authentication: Option<bool>,
    pub require_certificate_bound_access_tokens: Option<bool>,
    /// The realm's own `acr` values, each mapped to a level of assurance
    /// (1: one factor, 2: multi-factor). Replaces the whole map.
    #[schema(value_type = Option<std::collections::BTreeMap<String, u8>>)]
    pub acr_loa_map: Option<AcrLoaMap>,
}

#[derive(Debug, Serialize, Deserialize, Validate, ToSchema)]
pub struct ReplaceResourceOwnersValidator {
    pub owners: Vec<ResourceOwner>,
}

#[derive(Debug, Serialize, Deserialize, Validate, ToSchema)]
pub struct UpsertSmtpConfigValidator {
    #[validate(length(min = 1, message = "host is required"))]
    pub host: String,
    #[validate(range(min = 1, max = 65535, message = "port must be between 1 and 65535"))]
    pub port: u16,
    #[validate(length(min = 1, message = "username is required"))]
    pub username: String,
    #[validate(length(min = 1, message = "password is required"))]
    pub password: String,
    #[validate(email(message = "from_email must be a valid email"))]
    pub from_email: String,
    #[validate(length(min = 1, message = "from_name is required"))]
    pub from_name: String,
    #[validate(custom(function = "validate_encryption"))]
    pub encryption: String,
}

#[derive(Debug, Serialize, Deserialize, Validate, ToSchema)]
pub struct UpdatePasswordPolicyValidator {
    #[validate(range(min = 1, max = 128, message = "min_length must be between 1 and 128"))]
    pub min_length: Option<i32>,
    pub require_uppercase: Option<bool>,
    pub require_lowercase: Option<bool>,
    pub require_number: Option<bool>,
    pub require_special: Option<bool>,
    #[validate(range(min = 0, message = "max_age_days must be 0 or greater"))]
    pub max_age_days: Option<i32>,
    #[validate(range(
        min = 0,
        max = 256,
        message = "min_entropy_bits must be between 0 and 256"
    ))]
    pub min_entropy_bits: Option<i32>,
    pub forbid_common: Option<bool>,
    pub check_breached: Option<bool>,
}

fn deserialize_optional_field<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: serde::Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Ok(Some(Option::deserialize(deserializer)?))
}

/// Ensures a realm `name` is safe to use as a URL slug.
///
/// The realm name is embedded in every realm URL (`/realms/{name}/...`), so it
/// must not contain whitespace or characters that would need URL-encoding.
/// Human-readable labels belong in `display_name`, which is free-form.
fn validate_realm_slug(value: &str) -> Result<(), validator::ValidationError> {
    if !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        Ok(())
    } else {
        Err(validator::ValidationError::new(
            "name must contain only letters, digits, hyphens or underscores",
        ))
    }
}

pub fn is_valid_resource_indicator(value: &str) -> bool {
    let Ok(url) = url::Url::parse(value) else {
        return false;
    };

    if url.fragment().is_some() || value.contains('#') {
        return false;
    }

    match (url.scheme(), url.host()) {
        ("https", Some(_)) => true,
        ("http", Some(url::Host::Domain(domain))) => domain.eq_ignore_ascii_case("localhost"),
        ("http", Some(url::Host::Ipv4(ip))) => ip.is_loopback(),
        ("http", Some(url::Host::Ipv6(ip))) => ip.is_loopback(),
        _ => false,
    }
}

pub fn is_bare_host(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 253
        && value.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        })
}

fn validate_allowed_resources(values: &[String]) -> Result<(), validator::ValidationError> {
    if values
        .iter()
        .all(|value| is_valid_resource_indicator(value))
    {
        Ok(())
    } else {
        Err(validator::ValidationError::new(
            "allowed_resources entries must be absolute https URLs, or http on a loopback host, without fragment",
        ))
    }
}

fn validate_cimd_allowed_hosts(values: &[String]) -> Result<(), validator::ValidationError> {
    if values.iter().all(|value| is_bare_host(value)) {
        Ok(())
    } else {
        Err(validator::ValidationError::new(
            "cimd_allowed_hosts entries must be bare host names without scheme or path",
        ))
    }
}

fn validate_encryption(value: &str) -> Result<(), validator::ValidationError> {
    match value {
        "tls" | "starttls" | "none" => Ok(()),
        _ => Err(validator::ValidationError::new(
            "encryption must be one of: tls, starttls, none",
        )),
    }
}

#[cfg(test)]
mod update_realm_setting_validator_tests {
    use super::UpdateRealmSettingValidator;
    use ferriskey_core::domain::realm::entities::LoginAlias;
    use serde_json::json;

    #[test]
    fn empty_login_aliases_is_rejected() {
        let v: Result<UpdateRealmSettingValidator, _> =
            serde_json::from_value(json!({ "login_aliases": [] }));
        assert!(
            v.is_err(),
            "expected deserialization to fail for empty login_aliases"
        );
    }

    #[test]
    fn unknown_login_alias_is_rejected() {
        let v: Result<UpdateRealmSettingValidator, _> =
            serde_json::from_value(json!({ "login_aliases": ["phone"] }));
        assert!(
            v.is_err(),
            "expected deserialization to fail for unknown alias 'phone'"
        );
    }

    #[test]
    fn valid_login_aliases_are_accepted() {
        let v: UpdateRealmSettingValidator =
            serde_json::from_value(json!({ "login_aliases": ["email", "username"] }))
                .expect("deserialization should succeed for [email, username]");
        let aliases = v.login_aliases.expect("login_aliases should be Some");
        assert_eq!(
            aliases.as_slice(),
            &[LoginAlias::Email, LoginAlias::Username]
        );
    }

    #[test]
    fn missing_login_aliases_is_none_and_backward_compatible() {
        let v: UpdateRealmSettingValidator =
            serde_json::from_value(json!({ "user_registration_enabled": true }))
                .expect("deserialization should succeed when login_aliases is absent");
        assert!(
            v.login_aliases.is_none(),
            "login_aliases should be None when omitted"
        );
        assert_eq!(v.user_registration_enabled, Some(true));
    }

    #[test]
    fn lockout_policy_fields_distinguish_absent_null_and_value() {
        use validator::Validate;

        let omitted: UpdateRealmSettingValidator =
            serde_json::from_value(json!({})).expect("deserializes");
        assert!(omitted.validate().is_ok());
        assert_eq!(omitted.lockout_wait_increment_seconds, None);
        assert_eq!(omitted.lockout_max_wait_seconds, None);
        assert_eq!(omitted.failure_window_seconds, None);
        assert_eq!(omitted.permanent_lockout_after, None);
        assert_eq!(omitted.lock_window_seconds, None);

        let cleared: UpdateRealmSettingValidator = serde_json::from_value(json!({
            "lockout_max_wait_seconds": null,
            "failure_window_seconds": null,
            "lock_window_seconds": null
        }))
        .expect("deserializes");
        assert!(cleared.validate().is_ok());
        assert_eq!(cleared.lockout_max_wait_seconds, Some(None));
        assert_eq!(cleared.failure_window_seconds, Some(None));
        assert_eq!(cleared.lock_window_seconds, Some(None));

        let configured: UpdateRealmSettingValidator = serde_json::from_value(json!({
            "lockout_wait_increment_seconds": 60,
            "lockout_max_wait_seconds": 1800,
            "failure_window_seconds": 600,
            "permanent_lockout_after": 3,
            "lock_window_seconds": 86400
        }))
        .expect("deserializes");
        assert!(configured.validate().is_ok());
        assert_eq!(configured.lockout_wait_increment_seconds, Some(60));
        assert_eq!(configured.lockout_max_wait_seconds, Some(Some(1800)));
        assert_eq!(configured.failure_window_seconds, Some(Some(600)));
        assert_eq!(configured.permanent_lockout_after, Some(3));
        assert_eq!(configured.lock_window_seconds, Some(Some(86400)));

        let negative_increment: UpdateRealmSettingValidator =
            serde_json::from_value(json!({ "lockout_wait_increment_seconds": -5 }))
                .expect("deserializes");
        assert!(negative_increment.validate().is_err());

        let negative_permanent: UpdateRealmSettingValidator =
            serde_json::from_value(json!({ "permanent_lockout_after": -1 })).expect("deserializes");
        assert!(negative_permanent.validate().is_err());
    }
}

#[cfg(test)]
mod account_chooser_validator_tests {
    use super::UpdateRealmSettingValidator;
    use serde_json::json;
    use validator::Validate;

    #[test]
    fn absent_flags_are_none() {
        let v: UpdateRealmSettingValidator =
            serde_json::from_value(json!({})).expect("deserializes");
        assert!(v.validate().is_ok());
        assert_eq!(v.account_chooser_enabled, None);
        assert_eq!(v.account_chooser_show_email, None);
    }

    #[test]
    fn true_and_false_are_carried() {
        let v: UpdateRealmSettingValidator = serde_json::from_value(json!({
            "account_chooser_enabled": true,
            "account_chooser_show_email": false
        }))
        .expect("deserializes");
        assert_eq!(v.account_chooser_enabled, Some(true));
        assert_eq!(v.account_chooser_show_email, Some(false));
    }
}

#[cfg(test)]
mod mcp_settings_validator_tests {
    use super::{UpdateRealmSettingValidator, is_bare_host, is_valid_resource_indicator};
    use serde_json::json;
    use validator::Validate;

    #[test]
    fn resource_accepts_https_and_loopback_http() {
        assert!(is_valid_resource_indicator("https://mcp.example.com"));
        assert!(is_valid_resource_indicator(
            "https://mcp.example.com/v1?x=1"
        ));
        assert!(is_valid_resource_indicator("http://localhost:8080/mcp"));
        assert!(is_valid_resource_indicator("http://127.0.0.1:3000"));
        assert!(is_valid_resource_indicator("http://[::1]:3000/mcp"));
    }

    #[test]
    fn resource_rejects_relative_fragment_and_plain_http() {
        assert!(!is_valid_resource_indicator("mcp.example.com"));
        assert!(!is_valid_resource_indicator("/mcp"));
        assert!(!is_valid_resource_indicator(
            "https://mcp.example.com/#frag"
        ));
        assert!(!is_valid_resource_indicator("https://mcp.example.com#"));
        assert!(!is_valid_resource_indicator("http://mcp.example.com"));
        assert!(!is_valid_resource_indicator("ftp://localhost"));
        assert!(!is_valid_resource_indicator(""));
    }

    #[test]
    fn host_accepts_bare_names_only() {
        assert!(is_bare_host("example.com"));
        assert!(is_bare_host("sub-domain.example.com"));
        assert!(is_bare_host("localhost"));
        assert!(!is_bare_host("https://example.com"));
        assert!(!is_bare_host("example.com/path"));
        assert!(!is_bare_host("example.com:443"));
        assert!(!is_bare_host(""));
        assert!(!is_bare_host("a..b"));
        assert!(!is_bare_host("-a.com"));
    }

    #[test]
    fn validator_rejects_invalid_entries() {
        let bad_resource: UpdateRealmSettingValidator =
            serde_json::from_value(json!({ "allowed_resources": ["http://example.com"] }))
                .expect("deserializes");
        assert!(bad_resource.validate().is_err());

        let bad_host: UpdateRealmSettingValidator =
            serde_json::from_value(json!({ "cimd_allowed_hosts": ["https://example.com"] }))
                .expect("deserializes");
        assert!(bad_host.validate().is_err());
    }

    #[test]
    fn validator_accepts_valid_entries_and_absence() {
        let ok: UpdateRealmSettingValidator = serde_json::from_value(json!({
            "cimd_enabled": true,
            "dcr_enabled": false,
            "allowed_resources": ["https://mcp.example.com"],
            "cimd_allowed_hosts": ["example.com"],
            "require_pushed_authorization_requests": true,
            "require_client_certificate_authentication": true,
            "require_certificate_bound_access_tokens": false
        }))
        .expect("deserializes");
        assert!(ok.validate().is_ok());
        assert_eq!(ok.cimd_enabled, Some(true));
        assert_eq!(ok.require_pushed_authorization_requests, Some(true));
        assert_eq!(ok.require_client_certificate_authentication, Some(true));
        assert_eq!(ok.require_certificate_bound_access_tokens, Some(false));

        let empty: UpdateRealmSettingValidator =
            serde_json::from_value(json!({})).expect("deserializes");
        assert_eq!(empty.require_client_certificate_authentication, None);
        assert_eq!(empty.require_certificate_bound_access_tokens, None);
        assert!(empty.validate().is_ok());
        assert!(empty.allowed_resources.is_none());
    }
}

#[derive(Debug, Serialize, Deserialize, Validate, ToSchema)]
pub struct CreateTrustAnchorValidator {
    #[validate(length(min = 1, max = 255, message = "name must be 1 to 255 characters"))]
    pub name: String,
    #[validate(length(
        min = 1,
        max = 16384,
        message = "certificate_pem must be 1 to 16384 characters"
    ))]
    pub certificate_pem: String,
    #[validate(length(max = 2048, message = "crl_url must be at most 2048 characters"))]
    #[serde(default)]
    pub crl_url: Option<String>,
    #[validate(length(max = 2048, message = "ocsp_url must be at most 2048 characters"))]
    #[serde(default)]
    pub ocsp_url: Option<String>,
    #[serde(default)]
    pub accept_unknown_revocation_status: bool,
}

#[derive(Debug, Serialize, Deserialize, Validate, ToSchema)]
pub struct UpdateTrustAnchorValidator {
    #[validate(length(min = 1, max = 255, message = "name must be 1 to 255 characters"))]
    pub name: String,
    /// Absent keeps the current address, `null` removes it.
    #[validate(length(max = 2048, message = "crl_url must be at most 2048 characters"))]
    #[serde(default, deserialize_with = "deserialize_optional_field")]
    #[schema(value_type = Option<String>)]
    pub crl_url: Option<Option<String>>,
    /// Absent keeps the current address, `null` removes it.
    #[validate(length(max = 2048, message = "ocsp_url must be at most 2048 characters"))]
    #[serde(default, deserialize_with = "deserialize_optional_field")]
    #[schema(value_type = Option<String>)]
    pub ocsp_url: Option<Option<String>>,
    /// Absent keeps the current value.
    #[serde(default)]
    pub accept_unknown_revocation_status: Option<bool>,
}
