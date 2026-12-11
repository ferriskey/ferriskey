use ferriskey_core::domain::authentication::entities::AuthProtocol;
use ferriskey_core::domain::certificate::CertificateSubject;
use ferriskey_core::domain::client::entities::ClientType;
use ferriskey_core::domain::client::entities::auth_method::{ClientJwks, TokenEndpointAuthMethod};
use ferriskey_core::domain::client::entities::saml::{NameIdFormat, SamlAttributeNameFormat};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;
use validator::Validate;

#[derive(Debug, Serialize, Deserialize, Validate, ToSchema)]
pub struct EvaluateScopesValidator {
    /// User whose token would be previewed.
    pub user_id: Uuid,
    /// Requested scope string (space-separated). Default scopes always apply; optional scopes
    /// apply only when named here.
    #[serde(default)]
    pub scope: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, Validate, ToSchema)]
pub struct CreateClientValidator {
    #[validate(length(min = 1, message = "name is required"))]
    #[serde(default)]
    pub name: String,
    #[validate(length(min = 1, message = "client_id is required"))]
    #[serde(default)]
    pub client_id: String,
    pub client_type: ClientType,
    #[serde(default)]
    pub service_account_enabled: bool,
    #[serde(default)]
    pub public_client: bool,
    #[serde(default)]
    pub protocol: AuthProtocol,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub direct_access_grants_enabled: bool,
    #[serde(default)]
    pub oauth_device_code_grant_enabled: bool,
    #[serde(default)]
    pub token_exchange_enabled: bool,
    #[serde(default)]
    pub consent_required: bool,
    #[serde(default = "require_pkce_by_default")]
    pub require_pkce: bool,
    /// `none` for a public client; `client_secret_basic` by default otherwise.
    #[serde(default)]
    pub token_endpoint_auth_method: Option<TokenEndpointAuthMethod>,
    /// Public keys of a `private_key_jwt` client, as a JWK set.
    #[serde(default)]
    pub jwks: Option<ClientJwks>,
    /// Where a `private_key_jwt` client publishes its JWK set.
    #[serde(default)]
    pub jwks_uri: Option<String>,
    #[serde(default)]
    pub certificate_subject: Option<CertificateSubject>,
    #[serde(default)]
    pub tls_client_certificate_bound_access_tokens: bool,
}

fn require_pkce_by_default() -> bool {
    true
}

#[derive(Debug, Serialize, Deserialize, Validate, ToSchema)]
pub struct UpdateClientValidator {
    #[serde(default)]
    pub name: Option<String>,

    #[serde(default)]
    pub client_id: Option<String>,

    #[serde(default)]
    pub enabled: Option<bool>,

    #[serde(default)]
    pub direct_access_grants_enabled: Option<bool>,

    #[serde(default)]
    pub oauth_device_code_grant_enabled: Option<bool>,

    #[serde(default)]
    pub token_exchange_enabled: Option<bool>,

    #[serde(default)]
    pub require_pkce: Option<bool>,

    /// Refuse `/auth` requests that were not pushed first (RFC 9126 §6).
    #[serde(default)]
    pub require_pushed_authorization_requests: Option<bool>,

    #[serde(default)]
    pub access_token_lifetime: Option<i64>,

    #[serde(default)]
    pub refresh_token_lifetime: Option<i64>,

    #[serde(default)]
    pub id_token_lifetime: Option<i64>,

    #[serde(default)]
    pub temporary_token_lifetime: Option<i64>,

    /// OIDC Back-Channel Logout endpoint of the client. Absent keeps the
    /// current value, `null` clears it.
    #[serde(default, deserialize_with = "deserialize_optional_field")]
    #[schema(value_type = Option<String>)]
    pub backchannel_logout_uri: Option<Option<String>>,

    #[serde(default)]
    pub backchannel_logout_session_required: Option<bool>,

    #[serde(default)]
    pub consent_required: Option<bool>,

    #[serde(default)]
    pub token_endpoint_auth_method: Option<TokenEndpointAuthMethod>,

    /// Inline JWK set of a `private_key_jwt` client. Absent keeps the current
    /// value, `null` clears it.
    #[serde(default, deserialize_with = "deserialize_optional_field")]
    #[schema(value_type = Option<Object>)]
    pub jwks: Option<Option<ClientJwks>>,

    /// Absent keeps the current value, `null` clears it.
    #[serde(default, deserialize_with = "deserialize_optional_field")]
    #[schema(value_type = Option<String>)]
    pub jwks_uri: Option<Option<String>>,

    #[serde(default, deserialize_with = "deserialize_optional_field")]
    #[schema(value_type = Option<CertificateSubject>)]
    pub certificate_subject: Option<Option<CertificateSubject>>,

    #[serde(default)]
    pub tls_client_certificate_bound_access_tokens: Option<bool>,
}

fn deserialize_optional_field<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: serde::Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Ok(Some(Option::deserialize(deserializer)?))
}

#[derive(Debug, Serialize, Deserialize, Validate, ToSchema)]
pub struct CreateRedirectUriValidator {
    #[validate(length(min = 1, message = "Uri value is required"))]
    #[serde(default)]
    pub value: String,
    #[serde(default)]
    pub enabled: bool,
}

#[derive(Debug, Serialize, Deserialize, Validate, ToSchema)]
pub struct UpdateRedirectUriValidator {
    #[serde(default)]
    pub enabled: bool,
}

#[derive(Debug, Serialize, Deserialize, Validate, ToSchema)]
pub struct CreateWebOriginValidator {
    #[validate(length(min = 1, message = "Origin value is required"))]
    #[serde(default)]
    pub value: String,
}

#[derive(Debug, Serialize, Deserialize, Validate, ToSchema)]
pub struct CreateTokenExchangePolicyValidator {
    #[validate(length(min = 1, message = "target_audience is required"))]
    #[serde(default)]
    pub target_audience: String,
    #[serde(default)]
    pub allowed_scopes: Option<Vec<String>>,
    #[serde(default)]
    pub allow_impersonation: bool,
    #[serde(default)]
    pub allow_delegation: bool,
}

fn assertions_are_signed_by_default() -> bool {
    true
}

fn default_name_id_format() -> String {
    NameIdFormat::default().to_string()
}

fn default_attribute_name_format() -> String {
    SamlAttributeNameFormat::default().to_string()
}

#[derive(Debug, Serialize, Deserialize, Validate, ToSchema)]
pub struct SetClientSamlConfigValidator {
    #[validate(length(min = 1, message = "sp_entity_id is required"))]
    #[serde(default)]
    pub sp_entity_id: String,

    #[validate(length(min = 1, message = "acs_url is required"))]
    #[serde(default)]
    pub acs_url: String,

    #[validate(length(min = 1, message = "name_id_format is required"))]
    #[serde(default = "default_name_id_format")]
    pub name_id_format: String,

    #[serde(default = "assertions_are_signed_by_default")]
    pub sign_assertions: bool,

    #[serde(default)]
    pub sign_documents: bool,

    #[serde(default)]
    pub want_authn_requests_signed: bool,
}

#[derive(Debug, Serialize, Deserialize, Validate, ToSchema)]
pub struct CreateSamlAttributeMapperValidator {
    #[validate(length(min = 1, message = "name is required"))]
    #[serde(default)]
    pub name: String,

    #[validate(length(min = 1, message = "name_format is required"))]
    #[serde(default = "default_attribute_name_format")]
    pub name_format: String,

    #[validate(length(min = 1, message = "source is required"))]
    #[serde(default)]
    pub source: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_exchange_stays_off_when_a_create_payload_omits_it() {
        let payload: CreateClientValidator = serde_json::from_value(serde_json::json!({
            "name": "api",
            "client_id": "api",
            "client_type": "confidential",
        }))
        .expect("valid payload");

        assert!(!payload.token_exchange_enabled);
    }

    #[test]
    fn an_update_payload_can_turn_token_exchange_on() {
        let payload: UpdateClientValidator =
            serde_json::from_value(serde_json::json!({ "token_exchange_enabled": true }))
                .expect("valid payload");

        assert_eq!(payload.token_exchange_enabled, Some(true));
    }

    #[test]
    fn an_update_payload_without_the_flag_leaves_it_untouched() {
        let payload: UpdateClientValidator =
            serde_json::from_value(serde_json::json!({})).expect("valid payload");

        assert_eq!(payload.token_exchange_enabled, None);
    }

    #[test]
    fn consent_required_stays_off_when_a_create_payload_omits_it() {
        let payload: CreateClientValidator = serde_json::from_value(serde_json::json!({
            "name": "api",
            "client_id": "api",
            "client_type": "confidential",
        }))
        .expect("valid payload");

        assert!(!payload.consent_required);
    }

    #[test]
    fn a_create_payload_can_turn_consent_required_on() {
        let payload: CreateClientValidator = serde_json::from_value(serde_json::json!({
            "name": "api",
            "client_id": "api",
            "client_type": "confidential",
            "consent_required": true,
        }))
        .expect("valid payload");

        assert!(payload.consent_required);
    }

    #[test]
    fn an_update_payload_can_turn_consent_required_on() {
        let payload: UpdateClientValidator =
            serde_json::from_value(serde_json::json!({ "consent_required": true }))
                .expect("valid payload");

        assert_eq!(payload.consent_required, Some(true));
    }

    #[test]
    fn an_update_payload_without_consent_required_leaves_it_untouched() {
        let payload: UpdateClientValidator =
            serde_json::from_value(serde_json::json!({})).expect("valid payload");

        assert_eq!(payload.consent_required, None);
    }
}
