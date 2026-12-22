use std::fmt;

use crate::certificate::CertificateSubject;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::authentication::entities::AuthProtocol;
use crate::client::entities::auth_method::{
    ClientAuthSettings, ClientJwks, TokenEndpointAuthMethod,
};
use crate::client::entities::{ClientRegistrationSource, ClientType, MaintenanceSessionStrategy};
use crate::common::app_errors::CoreError;
use crate::realm::RealmId;

#[derive(Clone, Serialize, Deserialize)]
pub struct CreateClientRequest {
    pub id: Option<Uuid>,
    pub realm_id: RealmId,
    pub name: String,
    pub client_id: String,
    pub secret: Option<String>,
    pub secret_expires_at: Option<DateTime<Utc>>,
    pub secret_lifetime_secs: Option<i64>,
    pub enabled: bool,
    pub protocol: AuthProtocol,
    pub public_client: bool,
    pub service_account_enabled: bool,
    pub direct_access_grants_enabled: bool,
    pub oauth_device_code_grant_enabled: bool,
    pub token_exchange_enabled: bool,
    pub client_type: ClientType,
    /// Public clients have no secret to authenticate with, so PKCE is the only
    /// thing binding an authorization code to the instance that requested it.
    pub require_pkce: bool,
    pub consent_required: bool,
    pub registration_source: ClientRegistrationSource,
    pub auth: ClientAuthSettings,
    pub tls_client_certificate_bound_access_tokens: bool,
}

impl fmt::Debug for CreateClientRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CreateClientRequest")
            .field("id", &self.id)
            .field("realm_id", &self.realm_id)
            .field("name", &self.name)
            .field("client_id", &self.client_id)
            .field("secret", &self.secret.as_ref().map(|_| "[REDACTED]"))
            .field("enabled", &self.enabled)
            .field("protocol", &self.protocol)
            .field("public_client", &self.public_client)
            .field("service_account_enabled", &self.service_account_enabled)
            .field(
                "direct_access_grants_enabled",
                &self.direct_access_grants_enabled,
            )
            .field(
                "oauth_device_code_grant_enabled",
                &self.oauth_device_code_grant_enabled,
            )
            .field("token_exchange_enabled", &self.token_exchange_enabled)
            .field("client_type", &self.client_type)
            .field("require_pkce", &self.require_pkce)
            .field("consent_required", &self.consent_required)
            .field("registration_source", &self.registration_source)
            .field("auth", &self.auth)
            .field(
                "tls_client_certificate_bound_access_tokens",
                &self.tls_client_certificate_bound_access_tokens,
            )
            .finish()
    }
}

impl CreateClientRequest {
    pub fn create_realm_system_client(
        realm_id: RealmId,
        client_name: String,
    ) -> CreateClientRequest {
        CreateClientRequest {
            id: None,
            realm_id,
            client_id: client_name.clone(),
            client_type: ClientType::System,
            direct_access_grants_enabled: false,
            oauth_device_code_grant_enabled: false,
            token_exchange_enabled: false,
            enabled: true,
            name: client_name,
            protocol: AuthProtocol::OpenIdConnect,
            public_client: true,
            secret: None,
            secret_expires_at: None,
            secret_lifetime_secs: None,
            service_account_enabled: false,
            require_pkce: false,
            consent_required: false,
            registration_source: ClientRegistrationSource::Admin,
            auth: ClientAuthSettings::default_for(true),
            tls_client_certificate_bound_access_tokens: false,
        }
    }
}

pub const BROWSER_SYSTEM_CLIENTS: [&str; 2] = ["security-admin-console", "ferriskey-account"];

pub fn refuse_bound_browser_client(client_id: &str, bound: bool) -> Result<(), CoreError> {
    if bound && BROWSER_SYSTEM_CLIENTS.contains(&client_id) {
        return Err(CoreError::InvalidClientAuthentication(format!(
            "{client_id} signs in from a browser, which presents no client certificate, so its access tokens cannot be bound to one"
        )));
    }

    Ok(())
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateClientRequest {
    pub name: Option<String>,
    pub client_id: Option<String>,
    pub enabled: Option<bool>,
    pub direct_access_grants_enabled: Option<bool>,
    pub oauth_device_code_grant_enabled: Option<bool>,
    pub token_exchange_enabled: Option<bool>,
    pub require_pkce: Option<bool>,
    pub require_pushed_authorization_requests: Option<bool>,
    pub backchannel_logout_uri: Option<Option<String>>,
    pub backchannel_logout_session_required: Option<bool>,
    #[serde(default)]
    pub access_token_lifetime: Option<Option<i64>>,
    #[serde(default)]
    pub refresh_token_lifetime: Option<Option<i64>>,
    #[serde(default)]
    pub id_token_lifetime: Option<Option<i64>>,
    #[serde(default)]
    pub temporary_token_lifetime: Option<Option<i64>>,
    pub maintenance_enabled: Option<bool>,
    pub maintenance_reason: Option<Option<String>>,
    pub maintenance_session_strategy: Option<MaintenanceSessionStrategy>,
    pub consent_required: Option<bool>,
    pub token_endpoint_auth_method: Option<TokenEndpointAuthMethod>,
    pub jwks: Option<Option<ClientJwks>>,
    pub jwks_uri: Option<Option<String>>,
    pub certificate_subject: Option<Option<CertificateSubject>>,
    pub tls_client_certificate_bound_access_tokens: Option<bool>,
    #[serde(default)]
    pub secret_lifetime_secs: Option<Option<i64>>,
    #[serde(default)]
    pub secret_expires_at: Option<Option<DateTime<Utc>>>,
}

impl UpdateClientRequest {
    pub fn touches_authentication(&self) -> bool {
        self.token_endpoint_auth_method.is_some()
            || self.jwks.is_some()
            || self.jwks_uri.is_some()
            || self.certificate_subject.is_some()
            || self.secret_lifetime_secs.is_some()
    }

    pub fn keeps_browser_client_unbound(
        &self,
        client: &crate::client::entities::Client,
    ) -> Result<(), CoreError> {
        let client_id = self.client_id.as_deref().unwrap_or(&client.client_id);
        let bound = self
            .tls_client_certificate_bound_access_tokens
            .unwrap_or(client.tls_client_certificate_bound_access_tokens);
        let becomes_bound = bound
            && (!client.tls_client_certificate_bound_access_tokens
                || client_id != client.client_id);

        refuse_bound_browser_client(client_id, becomes_bound)
    }

    /// The authentication settings `client` would have once this update applies.
    pub fn merged_auth(&self, client: &crate::client::entities::Client) -> ClientAuthSettings {
        ClientAuthSettings {
            method: self
                .token_endpoint_auth_method
                .unwrap_or(client.token_endpoint_auth_method),
            jwks: self.jwks.clone().unwrap_or_else(|| client.jwks.clone()),
            jwks_uri: self
                .jwks_uri
                .clone()
                .unwrap_or_else(|| client.jwks_uri.clone()),
            certificate_subject: self
                .certificate_subject
                .clone()
                .unwrap_or_else(|| client.certificate_subject.clone()),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateRedirectUriRequest {
    pub value: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateWebOriginRequest {
    pub value: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateTokenExchangePolicyRequest {
    pub target_audience: String,
    pub allowed_scopes: Option<Vec<String>>,
    pub allow_impersonation: bool,
    pub allow_delegation: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetClientSamlConfigRequest {
    pub sp_entity_id: String,
    pub acs_url: String,
    pub name_id_format: String,
    pub sign_assertions: bool,
    pub sign_documents: bool,
    pub want_authn_requests_signed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateSamlAttributeMapperRequest {
    pub name: String,
    pub name_format: String,
    pub source: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_client_request_debug_redacts_secret() {
        let secret = "super-sensitive-initial-client-secret-value";
        let mut req = CreateClientRequest::create_realm_system_client(
            RealmId::from(Uuid::new_v4()),
            "api".to_string(),
        );
        req.secret = Some(secret.to_string());

        let rendered = format!("{req:?}");
        assert!(
            !rendered.contains(secret),
            "Debug output must redact client secret: {rendered}"
        );
        assert!(rendered.contains("[REDACTED]"));
    }
}
