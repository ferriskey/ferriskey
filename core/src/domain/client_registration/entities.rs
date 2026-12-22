use serde::{Deserialize, Deserializer, Serialize, de::IgnoredAny};
use thiserror::Error;
use utoipa::ToSchema;

use crate::domain::certificate::CertificateSubject;
use crate::domain::client::entities::auth_method::{
    ClientAuthSettings, ClientJwks, TokenEndpointAuthMethod,
};

pub const MAX_REDIRECT_URIS: usize = 10;
pub const MAX_REDIRECT_URI_BYTES: usize = 2048;
pub const MAX_DYNAMIC_CLIENTS_PER_REALM: u64 = 1000;
pub const MAX_CLIENT_NAME_CHARS: usize = 128;
pub const DEFAULT_CLIENT_NAME: &str = "Dynamic client";
pub const GRANT_AUTHORIZATION_CODE: &str = "authorization_code";
pub const GRANT_REFRESH_TOKEN: &str = "refresh_token";
pub const RESPONSE_TYPE_CODE: &str = "code";

fn mark_present<'de, D: Deserializer<'de>>(deserializer: D) -> Result<bool, D::Error> {
    IgnoredAny::deserialize(deserializer)?;
    Ok(true)
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, ToSchema)]
pub struct ClientRegistrationRequest {
    #[serde(default)]
    pub redirect_uris: Vec<String>,
    #[serde(default)]
    pub client_name: Option<String>,
    #[serde(default)]
    pub token_endpoint_auth_method: Option<String>,
    #[serde(default)]
    pub grant_types: Option<Vec<String>>,
    #[serde(default)]
    pub response_types: Option<Vec<String>>,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub jwks: Option<ClientJwks>,
    #[serde(default)]
    pub jwks_uri: Option<String>,
    #[serde(flatten)]
    pub tls_client_auth: TlsClientAuthSubject,
    #[serde(default)]
    pub tls_client_certificate_bound_access_tokens: Option<bool>,
    #[serde(default, rename = "id", deserialize_with = "mark_present")]
    #[schema(ignore)]
    pub(crate) supplied_id: bool,
    #[serde(
        default,
        rename = "service_account_user_id",
        deserialize_with = "mark_present"
    )]
    #[schema(ignore)]
    pub(crate) supplied_service_account_user_id: bool,
    #[serde(default, rename = "secret", deserialize_with = "mark_present")]
    #[schema(ignore)]
    pub(crate) supplied_secret: bool,
    #[serde(default, rename = "client_secret", deserialize_with = "mark_present")]
    #[schema(ignore)]
    pub(crate) supplied_client_secret: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct TlsClientAuthSubject {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls_client_auth_subject_dn: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls_client_auth_san_dns: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls_client_auth_san_uri: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls_client_auth_san_ip: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls_client_auth_san_email: Option<String>,
}

impl TlsClientAuthSubject {
    fn fields(&self) -> [(&'static str, Option<&str>); 5] {
        [
            ("subject_dn", self.tls_client_auth_subject_dn.as_deref()),
            ("san_dns", self.tls_client_auth_san_dns.as_deref()),
            ("san_uri", self.tls_client_auth_san_uri.as_deref()),
            ("san_ip", self.tls_client_auth_san_ip.as_deref()),
            ("san_email", self.tls_client_auth_san_email.as_deref()),
        ]
    }

    pub fn certificate_subject(&self) -> Result<Option<CertificateSubject>, RegistrationError> {
        let mut given = self
            .fields()
            .into_iter()
            .filter_map(|(kind, value)| value.map(|value| (kind, value)));

        let Some((kind, value)) = given.next() else {
            return Ok(None);
        };
        if given.next().is_some() {
            return Err(RegistrationError::InvalidClientMetadata(
                "only one tls_client_auth subject may be set",
            ));
        }

        CertificateSubject::from_kind_and_value(kind, value)
            .map(Some)
            .map_err(|_| {
                RegistrationError::InvalidClientMetadata("the tls_client_auth subject is not valid")
            })
    }

    pub fn of(subject: Option<&CertificateSubject>) -> Self {
        let value = |kind: &str| {
            subject
                .filter(|subject| subject.kind() == kind)
                .map(CertificateSubject::value)
        };

        Self {
            tls_client_auth_subject_dn: value("subject_dn"),
            tls_client_auth_san_dns: value("san_dns"),
            tls_client_auth_san_uri: value("san_uri"),
            tls_client_auth_san_ip: value("san_ip"),
            tls_client_auth_san_email: value("san_email"),
        }
    }
}

impl ClientRegistrationRequest {
    pub fn asks_for_a_certificate(&self) -> bool {
        let names_a_certificate_method = self
            .token_endpoint_auth_method
            .as_deref()
            .and_then(|method| method.parse::<TokenEndpointAuthMethod>().ok())
            .is_some_and(TokenEndpointAuthMethod::requires_certificate);

        names_a_certificate_method || self.tls_client_certificate_bound_access_tokens == Some(true)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CertificateHandling {
    On,
    Off,
}

impl CertificateHandling {
    pub fn admits(self, request: &ClientRegistrationRequest) -> bool {
        self == Self::On || !request.asks_for_a_certificate()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ClientRegistrationResponse {
    pub client_id: String,
    pub client_id_issued_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_secret_expires_at: Option<i64>,
    pub client_name: String,
    pub redirect_uris: Vec<String>,
    pub token_endpoint_auth_method: String,
    pub grant_types: Vec<String>,
    pub response_types: Vec<String>,
    pub scope: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub jwks: Option<ClientJwks>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub jwks_uri: Option<String>,
    #[serde(flatten)]
    pub tls_client_auth: TlsClientAuthSubject,
    pub tls_client_certificate_bound_access_tokens: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedRegistration {
    pub client_name: String,
    pub redirect_uris: Vec<String>,
    pub auth: ClientAuthSettings,
    pub public_client: bool,
    pub grant_types: Vec<String>,
    pub response_types: Vec<String>,
    pub scopes: Option<Vec<String>>,
    pub certificate_bound_access_tokens: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum RegistrationError {
    #[error("dynamic client registration is not available")]
    Disabled,

    #[error("too many registration requests")]
    RateLimited,

    #[error("invalid_redirect_uri: {0}")]
    InvalidRedirectUri(&'static str),

    #[error("invalid_client_metadata: {0}")]
    InvalidClientMetadata(&'static str),

    #[error("the client could not be registered")]
    Internal,
}
