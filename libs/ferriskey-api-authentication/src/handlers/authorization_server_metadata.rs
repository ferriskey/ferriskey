use super::pushed_authorization::PUSHED_AUTHORIZATION_REQUEST_PATH;
use axum::extract::{Path, State};
use ferriskey_api_core::api_entities::api_error::{ApiError, ApiErrorResponse};
use ferriskey_api_core::api_entities::response::Response;
use ferriskey_api_core::app_state::AppState;
use ferriskey_api_core::args::ServerArgs;
use ferriskey_api_core::url::{FullUrl, root_scoped_base_url};
use ferriskey_core::domain::authentication::client_assertion::entities::assertion_signing_algorithms;
use ferriskey_core::domain::authentication::ports::AuthService;
use ferriskey_core::domain::client::entities::auth_method::TokenEndpointAuthMethod;
use ferriskey_core::domain::realm::ports::RealmService;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

pub fn realm_issuer(base_url: &str, root_path: &str, realm_name: &str) -> String {
    format!(
        "{}/realms/{realm_name}",
        root_scoped_base_url(base_url, root_path)
    )
}

pub fn supported_grant_types() -> Vec<String> {
    [
        "authorization_code",
        "refresh_token",
        "client_credentials",
        "password",
        "urn:ietf:params:oauth:grant-type:device_code",
        "urn:ietf:params:oauth:grant-type:token-exchange",
    ]
    .map(String::from)
    .to_vec()
}

pub fn supported_token_endpoint_auth_methods(server: &ServerArgs) -> Vec<String> {
    TokenEndpointAuthMethod::ALL
        .into_iter()
        .filter(|method| !method.requires_certificate() || server.client_certificates_enabled())
        .map(|method| method.as_str().to_string())
        .collect()
}

#[derive(Debug, Deserialize, Serialize, ToSchema, PartialEq, Eq)]
pub struct MtlsEndpointAliases {
    pub token_endpoint: String,
    pub revocation_endpoint: String,
    pub introspection_endpoint: String,
    pub device_authorization_endpoint: String,
    pub pushed_authorization_request_endpoint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub userinfo_endpoint: Option<String>,
}

impl MtlsEndpointAliases {
    pub fn under(mtls_issuer: &str) -> Self {
        Self {
            token_endpoint: format!("{mtls_issuer}/protocol/openid-connect/token"),
            revocation_endpoint: format!("{mtls_issuer}/protocol/openid-connect/revoke"),
            introspection_endpoint: format!(
                "{mtls_issuer}/protocol/openid-connect/token/introspect"
            ),
            device_authorization_endpoint: format!(
                "{mtls_issuer}/protocol/openid-connect/auth/device"
            ),
            pushed_authorization_request_endpoint: format!(
                "{mtls_issuer}{PUSHED_AUTHORIZATION_REQUEST_PATH}"
            ),
            userinfo_endpoint: None,
        }
    }
}

pub fn mtls_issuer(server: &ServerArgs, realm_name: &str) -> Option<String> {
    if !server.client_certificates_enabled() {
        return None;
    }

    let mtls_public_url = server
        .mtls_public_url
        .as_deref()?
        .trim()
        .trim_end_matches('/');

    Some(realm_issuer(mtls_public_url, &server.root_path, realm_name))
}

#[derive(Debug, Deserialize, Serialize, ToSchema, PartialEq, Eq)]
pub struct AuthorizationServerMetadata {
    pub issuer: String,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub jwks_uri: String,
    pub revocation_endpoint: String,
    pub introspection_endpoint: String,
    pub scopes_supported: Vec<String>,
    pub response_types_supported: Vec<String>,
    pub grant_types_supported: Vec<String>,
    pub code_challenge_methods_supported: Vec<String>,
    pub token_endpoint_auth_methods_supported: Vec<String>,
    pub token_endpoint_auth_signing_alg_values_supported: Vec<String>,
    /// The algorithms of the keys the realm publishes.
    pub id_token_signing_alg_values_supported: Vec<String>,
    pub authorization_response_iss_parameter_supported: bool,
    /// RFC 9470: the `acr` values a client may request.
    pub acr_values_supported: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registration_endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id_metadata_document_supported: Option<bool>,
    /// RFC 9126 §5.
    pub pushed_authorization_request_endpoint: String,
    pub require_pushed_authorization_requests: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mtls_endpoint_aliases: Option<MtlsEndpointAliases>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls_client_certificate_bound_access_tokens: Option<bool>,
}

/// The algorithms of the keys in the JWKS of the realm, RS256 first.
pub(crate) async fn published_signing_algorithms(
    state: &AppState,
    realm_name: String,
) -> Result<Vec<String>, ApiError> {
    let mut algorithms = Vec::new();
    for key in state.service.get_certs(realm_name).await? {
        if !algorithms.iter().any(|known| known == key.alg()) {
            algorithms.push(key.alg().to_string());
        }
    }

    Ok(algorithms)
}

#[utoipa::path(
    get,
    path = "/.well-known/oauth-authorization-server/realms/{realm_name}",
    tag = "auth",
    summary = "Get OAuth 2.0 authorization server metadata",
    description = "RFC 8414 authorization server metadata of a realm, in the path-insertion form. `registration_endpoint` is present only when dynamic client registration is enabled on the realm, `client_id_metadata_document_supported` only when client ID metadata documents are enabled. `scopes_supported` lists the realm's client scopes.",
    params(
        ("realm_name" = String, Path, description = "Realm name"),
    ),
    responses(
        (status = 200, body = AuthorizationServerMetadata),
        (status = 401, description = "Realm not found", body = ApiErrorResponse),
    )
)]
pub async fn get_authorization_server_metadata(
    Path(realm_name): Path<String>,
    State(state): State<AppState>,
    FullUrl(_, base_url): FullUrl,
) -> Result<Response<AuthorizationServerMetadata>, ApiError> {
    let settings = state
        .service
        .get_authorization_server_settings(realm_name.clone())
        .await?;
    let id_token_signing_alg_values_supported =
        published_signing_algorithms(&state, realm_name.clone()).await?;

    let issuer = realm_issuer(&base_url, &state.args.server.root_path, &realm_name);

    Ok(Response::OK(AuthorizationServerMetadata {
        authorization_endpoint: format!("{issuer}/protocol/openid-connect/auth"),
        token_endpoint: format!("{issuer}/protocol/openid-connect/token"),
        jwks_uri: format!("{issuer}/protocol/openid-connect/jwks.json"),
        revocation_endpoint: format!("{issuer}/protocol/openid-connect/revoke"),
        introspection_endpoint: format!("{issuer}/protocol/openid-connect/token/introspect"),
        scopes_supported: settings.scopes_supported,
        response_types_supported: vec!["code".to_string()],
        grant_types_supported: supported_grant_types(),
        code_challenge_methods_supported: vec!["S256".to_string()],
        token_endpoint_auth_methods_supported: supported_token_endpoint_auth_methods(
            &state.args.server,
        ),
        token_endpoint_auth_signing_alg_values_supported: assertion_signing_algorithms(),
        id_token_signing_alg_values_supported,
        authorization_response_iss_parameter_supported: true,
        acr_values_supported: settings.acr_values_supported,
        registration_endpoint: settings
            .dcr_enabled
            .then(|| format!("{issuer}/clients/register")),
        client_id_metadata_document_supported: settings.cimd_enabled.then_some(true),
        pushed_authorization_request_endpoint: format!(
            "{issuer}{PUSHED_AUTHORIZATION_REQUEST_PATH}"
        ),
        require_pushed_authorization_requests: settings.require_pushed_authorization_requests,
        mtls_endpoint_aliases: mtls_issuer(&state.args.server, &realm_name)
            .map(|mtls_issuer| MtlsEndpointAliases::under(&mtls_issuer)),
        tls_client_certificate_bound_access_tokens: state
            .args
            .server
            .client_certificates_enabled()
            .then_some(true),
        issuer,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderName;
    use ferriskey_api_core::args::ClientCertificateArgs;

    fn server_publishing(mtls_public_url: &str) -> ServerArgs {
        ServerArgs {
            mtls_public_url: Some(mtls_public_url.to_string()),
            client_certificate: Some(ClientCertificateArgs {
                header: HeaderName::from_static("client-cert"),
                trusted_proxies: Vec::new(),
                port: 3334,
            }),
            ..ServerArgs::default()
        }
    }

    #[test]
    fn spaces_around_the_mtls_host_are_not_published() {
        let server = server_publishing(" https://mtls.auth.example/ ");

        assert_eq!(
            mtls_issuer(&server, "acme"),
            Some(realm_issuer(
                "https://mtls.auth.example",
                &server.root_path,
                "acme"
            ))
        );
    }
}
