use chrono::{DateTime, Utc};
use ferriskey_core::domain::abyss::identity_provider::{
    IdentityProvider, IdentityProviderFilter, IdentityProviderHealth,
};
use ferriskey_core::domain::common::pagination::DateRange;
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;
use validator::Validate;

#[derive(Debug, Serialize, Deserialize, Validate, ToSchema)]
pub struct CreateIdentityProviderValidator {
    #[validate(length(min = 1, message = "alias is required"))]
    #[serde(default)]
    pub alias: String,

    #[validate(length(min = 1, message = "provider_id is required"))]
    #[serde(default)]
    pub provider_id: String,

    #[serde(default)]
    pub enabled: bool,

    #[serde(default)]
    pub display_name: Option<String>,

    #[serde(default)]
    pub first_broker_login_flow_alias: Option<String>,

    #[serde(default)]
    pub post_broker_login_flow_alias: Option<String>,

    #[serde(default)]
    pub store_token: bool,

    #[serde(default)]
    pub add_read_token_role_on_create: bool,

    #[serde(default)]
    pub trust_email: bool,

    #[serde(default)]
    pub link_only: bool,

    #[serde(default)]
    pub config: serde_json::Value,
}

#[derive(Debug, Serialize, Deserialize, Validate, ToSchema)]
pub struct UpdateIdentityProviderValidator {
    #[serde(default)]
    pub enabled: Option<bool>,

    #[serde(default)]
    pub display_name: Option<String>,

    #[serde(default)]
    pub first_broker_login_flow_alias: Option<String>,

    #[serde(default)]
    pub post_broker_login_flow_alias: Option<String>,

    #[serde(default)]
    pub store_token: Option<bool>,

    #[serde(default)]
    pub add_read_token_role_on_create: Option<bool>,

    #[serde(default)]
    pub trust_email: Option<bool>,

    #[serde(default)]
    pub link_only: Option<bool>,

    #[serde(default)]
    pub config: Option<serde_json::Value>,

    #[serde(default)]
    pub client_id: Option<String>,

    #[serde(default)]
    pub client_secret: Option<String>,

    #[serde(default)]
    pub authorization_url: Option<String>,

    #[serde(default)]
    pub token_url: Option<String>,

    #[serde(default)]
    pub userinfo_url: Option<String>,

    #[serde(default)]
    pub scopes: Option<String>,

    #[serde(default)]
    pub use_pkce: Option<bool>,

    /// Claim name used to check upstream email verification. Absent keeps the
    /// current value, `null` or empty resets it to the default (`email_verified`).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_optional_field"
    )]
    #[schema(value_type = Option<String>)]
    pub email_verified_claim: Option<Option<String>>,
}

fn deserialize_optional_field<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Ok(Some(Option::deserialize(deserializer)?))
}

#[derive(Debug, Serialize, Deserialize, ToSchema, PartialEq)]
pub struct IdentityProviderResponse {
    pub alias: String,
    pub internal_id: Uuid,
    pub provider_id: String,
    pub enabled: bool,
    pub display_name: Option<String>,
    pub first_broker_login_flow_alias: Option<String>,
    pub post_broker_login_flow_alias: Option<String>,
    pub store_token: bool,
    pub add_read_token_role_on_create: bool,
    pub trust_email: bool,
    pub link_only: bool,
    pub config: serde_json::Value,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl From<IdentityProvider> for IdentityProviderResponse {
    fn from(value: IdentityProvider) -> Self {
        Self {
            alias: value.alias,
            internal_id: value.id.as_uuid(),
            provider_id: value.provider_id,
            enabled: value.enabled,
            display_name: value.display_name,
            first_broker_login_flow_alias: value.first_broker_login_flow_alias,
            post_broker_login_flow_alias: value.post_broker_login_flow_alias,
            store_token: value.store_token,
            add_read_token_role_on_create: value.add_read_token_role_on_create,
            trust_email: value.trust_email,
            link_only: value.link_only,
            config: serde_json::to_value(value.config).unwrap_or(serde_json::Value::Null),
            created_at: value.created_at,
            updated_at: value.updated_at,
        }
    }
}

#[derive(Debug, Serialize, Deserialize, ToSchema, PartialEq)]
pub struct DeleteIdentityProviderResponse {
    pub count: u32,
}

#[derive(Debug, Default, Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
#[into_params(parameter_in = Query)]
pub struct IdentityProviderListParams {
    pub search: Option<String>,
    pub alias: Option<String>,
    pub display_name: Option<String>,
    #[param(example = "oidc")]
    pub provider_id: Option<String>,
    pub enabled: Option<bool>,
    #[param(inline)]
    pub health: Option<IdentityProviderHealth>,
    pub created_from: Option<DateTime<Utc>>,
    pub created_to: Option<DateTime<Utc>>,
}

impl From<IdentityProviderListParams> for IdentityProviderFilter {
    fn from(params: IdentityProviderListParams) -> Self {
        Self {
            search: params.search,
            alias: params.alias,
            display_name: params.display_name,
            provider_id: params.provider_id,
            enabled: params.enabled,
            health: params.health,
            created: DateRange::new(params.created_from, params.created_to),
        }
    }
}

#[cfg(test)]
mod tests {
    use ferriskey_core::domain::abyss::identity_provider::IdentityProviderConfigPatch;
    use serde_json::json;

    use super::UpdateIdentityProviderValidator;

    #[test]
    fn update_validator_handles_omitted_null_and_value_for_email_verified_claim() {
        let stored = json!({
            "client_id": "ferriskey",
            "client_secret": "s3cr3t",
            "authorization_url": "https://idp.example/auth",
            "token_url": "https://idp.example/token",
            "email_verified_claim": "xms_edov"
        });

        let omitted: UpdateIdentityProviderValidator = serde_json::from_value(json!({})).unwrap();
        assert_eq!(omitted.email_verified_claim, None);
        let omitted_patch = IdentityProviderConfigPatch {
            email_verified_claim: omitted.email_verified_claim,
            ..Default::default()
        };
        assert_eq!(omitted_patch.apply(&stored).unwrap(), None);

        let reset_null: UpdateIdentityProviderValidator =
            serde_json::from_value(json!({ "email_verified_claim": null })).unwrap();
        assert_eq!(reset_null.email_verified_claim, Some(None));
        let reset_patch = IdentityProviderConfigPatch {
            email_verified_claim: reset_null.email_verified_claim,
            ..Default::default()
        };
        let cleared = reset_patch.apply(&stored).unwrap().unwrap();
        assert_eq!(cleared.get("email_verified_claim"), None);

        let updated: UpdateIdentityProviderValidator =
            serde_json::from_value(json!({ "email_verified_claim": "verified_email" })).unwrap();
        assert_eq!(
            updated.email_verified_claim,
            Some(Some("verified_email".to_string()))
        );
        let updated_patch = IdentityProviderConfigPatch {
            email_verified_claim: updated.email_verified_claim,
            ..Default::default()
        };
        let replaced = updated_patch.apply(&stored).unwrap().unwrap();
        assert_eq!(replaced["email_verified_claim"], json!("verified_email"));
    }
}
