use std::fmt;

use ferriskey_api_core::api_entities::api_error::{ApiError, ApiErrorBody};
use ferriskey_core::domain::authentication::entities::AuthProtocol;
use ferriskey_core::domain::certificate::CertificateSubject;
use ferriskey_core::domain::client::entities::ClientType;
use ferriskey_core::domain::client::entities::auth_method::{ClientJwks, TokenEndpointAuthMethod};
use ferriskey_core::domain::client::entities::saml::{NameIdFormat, SamlAttributeNameFormat};
use serde::{Deserialize, Deserializer, Serialize, de::IgnoredAny};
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

#[derive(Serialize, Deserialize, Validate, ToSchema)]
pub struct CreateClientValidator {
    /// Optional non-nil primary-key UUID to assign to the client (useful for
    /// migrations). When omitted, FerrisKey generates a UUID v7.
    #[serde(default)]
    pub id: Option<Uuid>,
    #[validate(length(min = 1, message = "name is required"))]
    #[serde(default)]
    pub name: String,
    #[validate(length(min = 1, message = "client_id is required"))]
    #[serde(default)]
    pub client_id: String,
    pub client_type: ClientType,
    #[serde(default)]
    pub service_account_enabled: bool,
    /// Optional non-nil UUID to assign to the client's service-account user
    /// (useful for migrations). Only valid when `service_account_enabled` is
    /// `true`.
    #[serde(default)]
    pub service_account_user_id: Option<Uuid>,
    #[serde(default)]
    pub public_client: bool,
    /// Optional initial client secret for confidential clients: 32 to 95
    /// printable ASCII characters, non-blank, and must not start with the
    /// reserved `fk1:` prefix. Rejected on public clients; when omitted on a
    /// confidential client, FerrisKey generates one.
    #[serde(default)]
    pub secret: Option<String>,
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
    /// Per-client secret lifetime override in seconds. Absent inherits the
    /// realm policy; `0` disables secret expiration for this client; a
    /// positive value (`1..=315_360_000`) sets a custom lifetime. Rejected on
    /// public clients.
    #[serde(default)]
    #[schema(minimum = 0, maximum = 315_360_000)]
    pub secret_lifetime_secs: Option<i64>,
}

impl fmt::Debug for CreateClientValidator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CreateClientValidator")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("client_id", &self.client_id)
            .field("client_type", &self.client_type)
            .field("service_account_enabled", &self.service_account_enabled)
            .field("service_account_user_id", &self.service_account_user_id)
            .field("public_client", &self.public_client)
            .field("secret", &self.secret.as_ref().map(|_| "[REDACTED]"))
            .field("protocol", &self.protocol)
            .field("enabled", &self.enabled)
            .field(
                "direct_access_grants_enabled",
                &self.direct_access_grants_enabled,
            )
            .field(
                "oauth_device_code_grant_enabled",
                &self.oauth_device_code_grant_enabled,
            )
            .field("token_exchange_enabled", &self.token_exchange_enabled)
            .field("consent_required", &self.consent_required)
            .field("require_pkce", &self.require_pkce)
            .field(
                "token_endpoint_auth_method",
                &self.token_endpoint_auth_method,
            )
            .field("jwks", &self.jwks)
            .field("jwks_uri", &self.jwks_uri)
            .field("certificate_subject", &self.certificate_subject)
            .field(
                "tls_client_certificate_bound_access_tokens",
                &self.tls_client_certificate_bound_access_tokens,
            )
            .field("secret_lifetime_secs", &self.secret_lifetime_secs)
            .finish()
    }
}

fn require_pkce_by_default() -> bool {
    true
}

fn mark_present<'de, D: Deserializer<'de>>(deserializer: D) -> Result<bool, D::Error> {
    IgnoredAny::deserialize(deserializer)?;
    Ok(true)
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

    /// Access token lifetime override in seconds. Absent keeps the current
    /// value, `null` clears it to inherit the realm default.
    #[serde(default, deserialize_with = "deserialize_optional_field")]
    #[schema(value_type = Option<i64>)]
    pub access_token_lifetime: Option<Option<i64>>,

    /// Refresh token lifetime override in seconds. Absent keeps the current
    /// value, `null` clears it to inherit the realm default.
    #[serde(default, deserialize_with = "deserialize_optional_field")]
    #[schema(value_type = Option<i64>)]
    pub refresh_token_lifetime: Option<Option<i64>>,

    /// ID token lifetime override in seconds. Absent keeps the current value,
    /// `null` clears it to inherit the realm default.
    #[serde(default, deserialize_with = "deserialize_optional_field")]
    #[schema(value_type = Option<i64>)]
    pub id_token_lifetime: Option<Option<i64>>,

    /// Temporary token lifetime override in seconds. Absent keeps the current
    /// value, `null` clears it to inherit the realm default.
    #[serde(default, deserialize_with = "deserialize_optional_field")]
    #[schema(value_type = Option<i64>)]
    pub temporary_token_lifetime: Option<Option<i64>>,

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

    /// Per-client secret lifetime override in seconds. Absent keeps the
    /// current value, `null` inherits the realm policy, `0` disables secret
    /// expiration, and a positive value (`1..=315_360_000`) sets a custom
    /// lifetime. Rejected on public clients.
    #[serde(default, deserialize_with = "deserialize_optional_field")]
    #[schema(value_type = Option<i64>, minimum = 0, maximum = 315_360_000)]
    pub secret_lifetime_secs: Option<Option<i64>>,

    #[serde(
        default,
        skip_serializing,
        rename = "id",
        deserialize_with = "mark_present"
    )]
    #[schema(ignore)]
    pub(crate) supplied_id: bool,

    #[serde(
        default,
        skip_serializing,
        rename = "service_account_user_id",
        deserialize_with = "mark_present"
    )]
    #[schema(ignore)]
    pub(crate) supplied_service_account_user_id: bool,

    #[serde(
        default,
        skip_serializing,
        rename = "secret",
        deserialize_with = "mark_present"
    )]
    #[schema(ignore)]
    pub(crate) supplied_secret: bool,
}

impl UpdateClientValidator {
    pub fn immutable_field_present(&self) -> Option<&'static str> {
        if self.supplied_id {
            Some("id")
        } else if self.supplied_service_account_user_id {
            Some("service_account_user_id")
        } else if self.supplied_secret {
            Some("secret")
        } else {
            None
        }
    }

    pub fn reject_immutable_fields(&self) -> Result<(), ApiError> {
        if let Some(field) = self.immutable_field_present() {
            return Err(ApiError::BadRequest(ApiErrorBody::new(
                format!("{field} cannot be modified on an existing client"),
                "immutable_field",
            )));
        }

        Ok(())
    }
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

    #[test]
    fn create_payload_defaults_migration_fields_to_none_and_accepts_them_when_present() {
        let minimal: CreateClientValidator = serde_json::from_value(serde_json::json!({
            "name": "api",
            "client_id": "api",
            "client_type": "confidential",
        }))
        .expect("minimal payload");
        assert!(minimal.id.is_none());
        assert!(minimal.service_account_user_id.is_none());
        assert!(minimal.secret.is_none());

        let id = Uuid::new_v4();
        let sa_id = Uuid::new_v4();
        let secret = "migrated-secret-with-at-least-32-characters";
        let full: CreateClientValidator = serde_json::from_value(serde_json::json!({
            "id": id,
            "name": "api",
            "client_id": "api",
            "client_type": "confidential",
            "service_account_enabled": true,
            "service_account_user_id": sa_id,
            "secret": secret,
        }))
        .expect("full payload");
        assert_eq!(full.id, Some(id));
        assert_eq!(full.service_account_user_id, Some(sa_id));
        assert_eq!(full.secret.as_deref(), Some(secret));

        let rendered = format!("{full:?}");
        assert!(
            !rendered.contains(secret),
            "Debug output must redact client secret: {rendered}"
        );
        assert!(rendered.contains("[REDACTED]"));
    }

    #[test]
    fn create_payload_ignores_unrelated_unknown_fields() {
        let payload: CreateClientValidator = serde_json::from_value(serde_json::json!({
            "name": "api",
            "client_id": "api",
            "client_type": "confidential",
            "created_at": "2025-01-01T00:00:00Z",
            "legacy_flag": true,
        }))
        .expect("unrelated unknown fields should be ignored");

        assert_eq!(payload.name, "api");
        assert_eq!(payload.client_id, "api");
        assert!(payload.id.is_none());
        assert!(payload.service_account_user_id.is_none());
        assert!(payload.secret.is_none());
    }

    #[test]
    fn update_payload_refuses_mutating_id_secret_or_service_account_user_id() {
        for (expected_field, body) in [
            ("id", serde_json::json!({ "id": Uuid::new_v4() })),
            ("id", serde_json::json!({ "id": null })),
            (
                "service_account_user_id",
                serde_json::json!({ "service_account_user_id": Uuid::new_v4() }),
            ),
            (
                "secret",
                serde_json::json!({ "secret": "migrated-secret-with-at-least-32-characters" }),
            ),
        ] {
            let payload: UpdateClientValidator =
                serde_json::from_value(body.clone()).expect("deserializes to check immutable keys");
            assert_eq!(
                payload.immutable_field_present(),
                Some(expected_field),
                "update payload must detect immutable field in {body}"
            );
            assert!(
                matches!(
                    payload.reject_immutable_fields(),
                    Err(ApiError::BadRequest(_))
                ),
                "update payload must return 400 BadRequest for {body}"
            );
        }
    }

    #[test]
    fn update_payload_ignores_unrelated_unknown_fields() {
        let payload: UpdateClientValidator = serde_json::from_value(serde_json::json!({
            "name": "renamed-client",
            "created_at": "2025-01-01T00:00:00Z",
            "protocol": "openid-connect",
            "public_client": false,
        }))
        .expect("unrelated unknown fields should be ignored");

        assert_eq!(payload.name.as_deref(), Some("renamed-client"));
        assert_eq!(payload.immutable_field_present(), None);
        assert!(payload.reject_immutable_fields().is_ok());
    }

    #[test]
    fn openapi_exposes_migration_fields_on_create_but_not_on_update() {
        use utoipa::PartialSchema;

        let create_schema =
            serde_json::to_value(CreateClientValidator::schema()).expect("create schema");
        let create_props = create_schema["properties"]
            .as_object()
            .expect("create properties");
        for field in ["id", "service_account_user_id", "secret"] {
            assert!(
                create_props.contains_key(field),
                "CreateClientValidator schema must expose {field}"
            );
        }

        let update_schema =
            serde_json::to_value(UpdateClientValidator::schema()).expect("update schema");
        let update_props = update_schema["properties"]
            .as_object()
            .expect("update properties");
        for field in [
            "id",
            "supplied_id",
            "service_account_user_id",
            "supplied_service_account_user_id",
            "secret",
            "supplied_secret",
        ] {
            assert!(
                !update_props.contains_key(field),
                "UpdateClientValidator schema must not expose {field}"
            );
        }
    }

    #[test]
    fn update_secret_lifetime_distinguishes_absent_null_zero_and_positive() {
        let absent: UpdateClientValidator =
            serde_json::from_value(serde_json::json!({})).expect("absent");
        assert_eq!(absent.secret_lifetime_secs, None);

        let cleared: UpdateClientValidator =
            serde_json::from_value(serde_json::json!({ "secret_lifetime_secs": null }))
                .expect("null");
        assert_eq!(cleared.secret_lifetime_secs, Some(None));

        let never_expires: UpdateClientValidator =
            serde_json::from_value(serde_json::json!({ "secret_lifetime_secs": 0 })).expect("zero");
        assert_eq!(never_expires.secret_lifetime_secs, Some(Some(0)));

        let custom: UpdateClientValidator =
            serde_json::from_value(serde_json::json!({ "secret_lifetime_secs": 86_400 }))
                .expect("custom");
        assert_eq!(custom.secret_lifetime_secs, Some(Some(86_400)));
    }

    #[test]
    fn update_token_lifetimes_distinguish_absent_null_and_value() {
        let absent: UpdateClientValidator =
            serde_json::from_value(serde_json::json!({ "secret_lifetime_secs": 86_400 }))
                .expect("absent");
        assert_eq!(absent.access_token_lifetime, None);
        assert_eq!(absent.refresh_token_lifetime, None);
        assert_eq!(absent.id_token_lifetime, None);
        assert_eq!(absent.temporary_token_lifetime, None);

        let cleared: UpdateClientValidator = serde_json::from_value(serde_json::json!({
            "access_token_lifetime": null,
            "refresh_token_lifetime": 3_600,
        }))
        .expect("cleared");
        assert_eq!(cleared.access_token_lifetime, Some(None));
        assert_eq!(cleared.refresh_token_lifetime, Some(Some(3_600)));
        assert_eq!(cleared.id_token_lifetime, None);
        assert_eq!(cleared.temporary_token_lifetime, None);
    }
}
