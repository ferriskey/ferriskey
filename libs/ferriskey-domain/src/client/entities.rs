use crate::certificate::CertificateSubject;
use std::fmt;
use std::str::FromStr;

use chrono::{DateTime, Utc};
use maskass::Masked;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::authentication::entities::AuthProtocol;
use crate::client::entities::auth_method::{ClientJwks, ClientKeySource, TokenEndpointAuthMethod};
use crate::client::entities::saml::InvalidSamlConfig;
use crate::common::pagination::DateRange;
use crate::realm::scope::RealmOwned;
use crate::{generate_random_string, generate_timestamp, realm::RealmId};

pub mod auth_method;
pub mod redirect_uri;
pub mod saml;
pub mod token_exchange_policy;
pub mod web_origin;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, PartialOrd, Ord, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum ClientType {
    Confidential,
    Public,
    System,
}

#[derive(
    Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, PartialOrd, Ord, ToSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum MaintenanceSessionStrategy {
    Terminate,
    #[default]
    Expire,
}

impl fmt::Display for MaintenanceSessionStrategy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MaintenanceSessionStrategy::Terminate => write!(f, "terminate"),
            MaintenanceSessionStrategy::Expire => write!(f, "expire"),
        }
    }
}

impl FromStr for MaintenanceSessionStrategy {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "terminate" => Ok(MaintenanceSessionStrategy::Terminate),
            "expire" => Ok(MaintenanceSessionStrategy::Expire),
            _ => Err(format!("unknown maintenance session strategy: {s}")),
        }
    }
}

impl fmt::Display for ClientType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ClientType::Confidential => write!(f, "confidential"),
            ClientType::Public => write!(f, "public"),
            ClientType::System => write!(f, "system"),
        }
    }
}

impl FromStr for ClientType {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "confidential" => Ok(ClientType::Confidential),
            "public" => Ok(ClientType::Public),
            "system" => Ok(ClientType::System),
            _ => Err(format!("unknown client type: {s}")),
        }
    }
}

#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, PartialOrd, Ord, ToSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ClientRegistrationSource {
    #[default]
    Admin,
    Dynamic,
    MetadataDocument,
}

impl ClientRegistrationSource {
    pub fn as_str(&self) -> &'static str {
        match self {
            ClientRegistrationSource::Admin => "admin",
            ClientRegistrationSource::Dynamic => "dynamic",
            ClientRegistrationSource::MetadataDocument => "metadata_document",
        }
    }
}

impl fmt::Display for ClientRegistrationSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ClientRegistrationSource {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "admin" => Ok(ClientRegistrationSource::Admin),
            "dynamic" => Ok(ClientRegistrationSource::Dynamic),
            "metadata_document" => Ok(ClientRegistrationSource::MetadataDocument),
            _ => Err(format!("unknown client registration source: {s}")),
        }
    }
}

impl TryFrom<&str> for ClientRegistrationSource {
    type Error = String;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        value.parse()
    }
}

impl From<ClientRegistrationSource> for String {
    fn from(value: ClientRegistrationSource) -> Self {
        value.as_str().to_string()
    }
}

/// The secret a client had before its last rotation, kept alive until
/// `expires_at` so every deployment of the client can switch over.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, ToSchema)]
pub struct PreviousClientSecret {
    pub secret: Masked<String>,
    pub expires_at: DateTime<Utc>,
}

impl PreviousClientSecret {
    pub fn is_valid_at(&self, now: DateTime<Utc>) -> bool {
        now < self.expires_at
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, ToSchema)]
pub struct Client {
    pub id: Uuid,
    pub enabled: bool,
    pub client_id: String,
    pub secret: Option<Masked<String>>,
    /// When the current client secret expires. `None` means it does not expire.
    pub secret_expires_at: Option<DateTime<Utc>>,
    /// Per-client secret lifetime override in seconds.
    /// `None` inherits the realm policy; `Some(0)` disables expiry; `Some(n)` sets a custom lifetime.
    pub secret_lifetime_secs: Option<i64>,
    pub previous_secret: Option<PreviousClientSecret>,
    pub realm_id: RealmId,
    pub protocol: AuthProtocol,
    pub public_client: bool,
    pub service_account_enabled: bool,
    pub direct_access_grants_enabled: bool,
    /// Whether this client is allowed to use the OAuth 2.0 Device
    /// Authorization Grant (RFC 8628). Opt-in: most clients should keep
    /// this disabled; only browserless devices (CLI, IoT, TVs) need it.
    pub oauth_device_code_grant_enabled: bool,
    pub require_pkce: bool,
    /// Whether `/auth` only accepts requests pushed first to the PAR endpoint
    /// (RFC 9126 §6).
    pub require_pushed_authorization_requests: bool,
    pub token_exchange_enabled: bool,
    /// Where FerrisKey POSTs a logout token when a session this client took
    /// part in ends (OIDC Back-Channel Logout 1.0). `None` opts out.
    pub backchannel_logout_uri: Option<String>,
    /// Whether the client needs the `sid` claim in its logout tokens.
    /// FerrisKey always sends it, so this only records what the client asked.
    pub backchannel_logout_session_required: bool,
    pub client_type: ClientType,
    pub name: String,
    pub redirect_uris: Option<Vec<redirect_uri::RedirectUri>>,
    pub access_token_lifetime: Option<i64>,
    pub refresh_token_lifetime: Option<i64>,
    pub id_token_lifetime: Option<i64>,
    pub temporary_token_lifetime: Option<i64>,
    pub maintenance_enabled: bool,
    pub maintenance_reason: Option<String>,
    pub maintenance_session_strategy: MaintenanceSessionStrategy,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub consent_required: bool,
    pub registration_source: ClientRegistrationSource,
    /// `None` exactly when `public_client` is true.
    pub token_endpoint_auth_method: TokenEndpointAuthMethod,
    /// Inline public keys of a `private_key_jwt` client (RFC 7591 §2).
    pub jwks: Option<ClientJwks>,
    /// Where the public keys of a `private_key_jwt` client are published.
    pub jwks_uri: Option<String>,
    pub certificate_subject: Option<CertificateSubject>,
    pub tls_client_certificate_bound_access_tokens: bool,
}

pub struct ClientConfig {
    pub realm_id: RealmId,
    pub name: String,
    pub client_id: String,
    pub secret: Option<String>,
    pub enabled: bool,
    pub protocol: AuthProtocol,
    pub public_client: bool,
    pub service_account_enabled: bool,
    pub client_type: ClientType,
    pub direct_access_grants_enabled: Option<bool>,
    pub oauth_device_code_grant_enabled: Option<bool>,
    pub token_exchange_enabled: Option<bool>,
    pub access_token_lifetime: Option<i64>,
    pub refresh_token_lifetime: Option<i64>,
    pub id_token_lifetime: Option<i64>,
    pub temporary_token_lifetime: Option<i64>,
}

const REALM_MANAGEMENT_SUFFIX: &str = "-realm";

// The authorization engine finds who administers a realm through the master
// client named `{realm}-realm`, so these names carry authority over a realm.
pub fn names_a_realm_management_client(value: &str) -> bool {
    value.ends_with(REALM_MANAGEMENT_SUFFIX)
}

impl Client {
    pub fn is_realm_management_client(&self) -> bool {
        self.client_type == ClientType::System
            || names_a_realm_management_client(&self.client_id)
            || names_a_realm_management_client(&self.name)
    }

    pub fn ensure_speaks_saml(&self) -> Result<(), InvalidSamlConfig> {
        match self.protocol {
            AuthProtocol::Saml => Ok(()),
            other => Err(InvalidSamlConfig::ClientIsNotSaml(other.to_string())),
        }
    }

    pub fn secret_str(&self) -> Option<&str> {
        self.secret.as_ref().map(|secret| secret.expose().as_str())
    }

    pub fn is_secret_expired_at(&self, now: DateTime<Utc>) -> bool {
        self.secret_expires_at
            .is_some_and(|expires_at| expires_at <= now)
    }

    pub fn is_current_secret_valid_at(&self, now: DateTime<Utc>) -> bool {
        !self.is_secret_expired_at(now)
    }

    pub fn key_source(&self) -> Option<ClientKeySource<'_>> {
        match (&self.jwks, &self.jwks_uri) {
            (Some(jwks), _) => Some(ClientKeySource::Inline(jwks)),
            (None, Some(uri)) => Some(ClientKeySource::Uri(uri)),
            (None, None) => None,
        }
    }

    pub fn consent_is_required(&self) -> bool {
        self.consent_required || self.registration_source != ClientRegistrationSource::Admin
    }

    pub fn new(config: ClientConfig) -> Self {
        let (now, timestamp) = generate_timestamp();
        Self {
            id: Uuid::new_v7(timestamp),
            enabled: config.enabled,
            client_id: config.client_id,
            secret: config.secret.map(Masked::new),
            secret_expires_at: None,
            secret_lifetime_secs: None,
            previous_secret: None,
            realm_id: config.realm_id,
            protocol: config.protocol,
            public_client: config.public_client,
            service_account_enabled: config.service_account_enabled,
            direct_access_grants_enabled: config.direct_access_grants_enabled.unwrap_or_default(),
            oauth_device_code_grant_enabled: config
                .oauth_device_code_grant_enabled
                .unwrap_or_default(),
            require_pkce: false,
            require_pushed_authorization_requests: false,
            token_exchange_enabled: config.token_exchange_enabled.unwrap_or_default(),
            backchannel_logout_uri: None,
            backchannel_logout_session_required: true,
            client_type: config.client_type,
            name: config.name,
            redirect_uris: None,
            access_token_lifetime: config.access_token_lifetime,
            refresh_token_lifetime: config.refresh_token_lifetime,
            id_token_lifetime: config.id_token_lifetime,
            temporary_token_lifetime: config.temporary_token_lifetime,
            maintenance_enabled: false,
            maintenance_reason: None,
            maintenance_session_strategy: MaintenanceSessionStrategy::default(),
            created_at: now,
            updated_at: now,
            consent_required: false,
            registration_source: ClientRegistrationSource::Admin,
            token_endpoint_auth_method: TokenEndpointAuthMethod::default_for(config.public_client),
            jwks: None,
            jwks_uri: None,
            certificate_subject: None,
            tls_client_certificate_bound_access_tokens: false,
        }
    }

    pub fn from_realm_and_client_id(realm_id: RealmId, client_id: String) -> Self {
        let (now, timestamp) = generate_timestamp();

        Self {
            id: Uuid::new_v7(timestamp),
            enabled: true,
            client_id: client_id.clone(),
            secret: Some(Masked::new(generate_random_string())),
            secret_expires_at: None,
            secret_lifetime_secs: None,
            previous_secret: None,
            realm_id,
            protocol: AuthProtocol::OpenIdConnect,
            public_client: false,
            service_account_enabled: false,
            direct_access_grants_enabled: false,
            oauth_device_code_grant_enabled: false,
            require_pkce: false,
            require_pushed_authorization_requests: false,
            token_exchange_enabled: false,
            backchannel_logout_uri: None,
            backchannel_logout_session_required: true,
            client_type: ClientType::Confidential,
            name: format!("{client_id} Client"),
            redirect_uris: None,
            access_token_lifetime: None,
            refresh_token_lifetime: None,
            id_token_lifetime: None,
            temporary_token_lifetime: None,
            maintenance_enabled: false,
            maintenance_reason: None,
            maintenance_session_strategy: MaintenanceSessionStrategy::default(),
            created_at: now,
            updated_at: now,
            consent_required: false,
            registration_source: ClientRegistrationSource::Admin,
            token_endpoint_auth_method: TokenEndpointAuthMethod::ClientSecretBasic,
            jwks: None,
            jwks_uri: None,
            certificate_subject: None,
            tls_client_certificate_bound_access_tokens: false,
        }
    }
}

impl RealmOwned for Client {
    fn realm_id(&self) -> RealmId {
        self.realm_id
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClientFilter {
    pub search: Option<String>,
    pub name: Option<String>,
    pub client_id: Option<String>,
    pub client_id_exact: Option<String>,
    pub enabled: Option<bool>,
    pub public_client: Option<bool>,
    pub service_account_enabled: Option<bool>,
    pub oauth_device_code_grant_enabled: Option<bool>,
    pub protocol: Option<AuthProtocol>,
    pub client_type: Option<ClientType>,
    pub application_type: Option<ApplicationType>,
    pub has_redirect_uris: Option<bool>,
    pub maintenance_enabled: Option<bool>,
    pub ids: Option<Vec<Uuid>>,
    pub created: DateRange,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ApplicationType {
    M2m,
    Device,
    Spa,
    Native,
    Web,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ClientSortField {
    Name,
    ClientId,
    Enabled,
    #[default]
    CreatedAt,
    UpdatedAt,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn client_speaking(protocol: AuthProtocol) -> Client {
        Client::new(ClientConfig {
            realm_id: RealmId::from(Uuid::new_v4()),
            name: "webapp".to_string(),
            client_id: "webapp".to_string(),
            secret: None,
            enabled: true,
            protocol,
            public_client: true,
            service_account_enabled: false,
            client_type: ClientType::Public,
            direct_access_grants_enabled: None,
            oauth_device_code_grant_enabled: None,
            token_exchange_enabled: None,
            access_token_lifetime: None,
            refresh_token_lifetime: None,
            id_token_lifetime: None,
            temporary_token_lifetime: None,
        })
    }

    #[test]
    fn a_new_client_does_not_allow_token_exchange_by_default() {
        assert!(!client_speaking(AuthProtocol::OpenIdConnect).token_exchange_enabled);
    }

    #[test]
    fn a_saml_client_accepts_saml_settings() {
        assert!(
            client_speaking(AuthProtocol::Saml)
                .ensure_speaks_saml()
                .is_ok()
        );
    }

    #[test]
    fn an_oidc_client_refuses_saml_settings() {
        assert_eq!(
            client_speaking(AuthProtocol::OpenIdConnect).ensure_speaks_saml(),
            Err(InvalidSamlConfig::ClientIsNotSaml(
                "openid-connect".to_string()
            ))
        );
    }

    #[test]
    fn registration_source_round_trips_through_its_db_string() {
        for source in [
            ClientRegistrationSource::Admin,
            ClientRegistrationSource::Dynamic,
            ClientRegistrationSource::MetadataDocument,
        ] {
            assert_eq!(
                ClientRegistrationSource::try_from(source.as_str()),
                Ok(source)
            );
            assert_eq!(String::from(source), source.to_string());
        }
        assert!(ClientRegistrationSource::try_from("other").is_err());
        assert_eq!(
            ClientRegistrationSource::default(),
            ClientRegistrationSource::Admin
        );
    }

    #[test]
    fn registration_source_serializes_as_snake_case() {
        assert_eq!(
            serde_json::to_string(&ClientRegistrationSource::MetadataDocument).ok(),
            Some("\"metadata_document\"".to_string())
        );
    }

    #[test]
    fn consent_is_required_when_the_flag_is_set_or_the_client_registered_itself() {
        let mut client = client_speaking(AuthProtocol::OpenIdConnect);
        assert!(!client.consent_is_required());

        client.consent_required = true;
        assert!(client.consent_is_required());

        client.consent_required = false;
        client.registration_source = ClientRegistrationSource::Dynamic;
        assert!(client.consent_is_required());
    }
}
