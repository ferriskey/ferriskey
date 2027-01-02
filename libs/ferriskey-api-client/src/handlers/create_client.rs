use crate::validators::CreateClientValidator;
use axum::{
    Extension,
    extract::{Path, State},
};
use ferriskey_api_core::api_entities::{
    api_error::{ApiError, ApiErrorResponse, ValidateJson},
    response::Response,
};
use ferriskey_api_core::app_state::AppState;
use ferriskey_api_core::client_certificate::{
    check_certificate_bound_tokens, check_certificate_method,
};
use ferriskey_core::domain::authentication::value_objects::Identity;
use ferriskey_core::domain::client::entities::Client;
use ferriskey_core::domain::client::{entities::CreateClientInput, ports::ClientService};
use serde::Serialize;
use utoipa::ToSchema;

#[derive(Serialize, ToSchema)]
pub struct CreatedClientResponse {
    #[serde(flatten)]
    pub client: Client,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
}

impl std::fmt::Debug for CreatedClientResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CreatedClientResponse")
            .field("client", &self.client)
            .field(
                "client_secret",
                &self.client_secret.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

#[utoipa::path(
    post,
    path = "",
    summary = "Create a new client in a realm",
    description = "Creates a new client within the specified realm. This endpoint allows you to register a new client application that can interact with the realm's resources.",
    responses(
        (status = 201, body = CreatedClientResponse, description = "Client created successfully"),
        (status = 400, description = "Bad request", body = ApiErrorResponse),
        (status = 401, description = "Unauthorized", body = ApiErrorResponse),
        (status = 403, description = "Forbidden", body = ApiErrorResponse),
        (status = 409, description = "Conflict — a client or service account user with the supplied identifier already exists", body = ApiErrorResponse),
    ),
    params(
        ("realm_name" = String, Path, description = "Realm name"),
    ),
    tag = "client",
    request_body = CreateClientValidator,
)]
pub async fn create_client(
    Path(realm_name): Path<String>,
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    ValidateJson(payload): ValidateJson<CreateClientValidator>,
) -> Result<Response<CreatedClientResponse>, ApiError> {
    check_certificate_method(&state.args.server, payload.token_endpoint_auth_method)?;
    check_certificate_bound_tokens(
        &state.args.server,
        Some(payload.tls_client_certificate_bound_access_tokens),
    )?;

    let client = state
        .service
        .create_client(
            identity,
            CreateClientInput {
                id: payload.id,
                client_id: payload.client_id,
                client_type: payload.client_type,
                public_client: payload.public_client,
                secret: payload.secret,
                realm_name,
                enabled: payload.enabled,
                name: payload.name,
                protocol: payload.protocol,
                service_account_enabled: payload.service_account_enabled,
                service_account_user_id: payload.service_account_user_id,
                direct_access_grants_enabled: payload.direct_access_grants_enabled,
                oauth_device_code_grant_enabled: payload.oauth_device_code_grant_enabled,
                token_exchange_enabled: payload.token_exchange_enabled,
                consent_required: payload.consent_required,
                require_pkce: payload.require_pkce,
                require_introspection_audience: payload.require_introspection_audience,
                token_endpoint_auth_method: payload.token_endpoint_auth_method,
                jwks: payload.jwks,
                jwks_uri: payload.jwks_uri,
                certificate_subject: payload.certificate_subject,
                tls_client_certificate_bound_access_tokens: payload
                    .tls_client_certificate_bound_access_tokens,
            },
        )
        .await?;

    let client_secret = client.secret_str().map(str::to_string);

    Ok(Response::Created(CreatedClientResponse {
        client,
        client_secret,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferriskey_core::domain::realm::entities::RealmId;
    use uuid::Uuid;

    #[test]
    fn debug_redacts_client_secret() {
        let response = CreatedClientResponse {
            client: Client::from_realm_and_client_id(
                RealmId::from(Uuid::nil()),
                "demo".to_string(),
            ),
            client_secret: Some("super-secret-value-1234567890".to_string()),
        };

        let formatted = format!("{response:?}");
        assert!(!formatted.contains("super-secret-value-1234567890"));
        assert!(formatted.contains("<redacted>"));
    }
}
