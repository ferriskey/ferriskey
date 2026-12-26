use crate::validators::UpdateClientValidator;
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
use ferriskey_core::domain::client::entities::Client;
use ferriskey_core::domain::client::ports::ClientService;
use ferriskey_core::domain::client::value_objects::UpdateClientRequest;
use ferriskey_core::domain::token_lifetime::SessionLifetimesUpdate;
use ferriskey_core::domain::webhook::endpoint::{PrivateEndpoints, validate_endpoint};
use ferriskey_core::domain::{
    authentication::value_objects::Identity, client::entities::UpdateClientInput,
};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Debug, Serialize, Deserialize, ToSchema, PartialEq)]
pub struct UpdateClientResponse {
    pub data: Client,
}

#[utoipa::path(
    patch,
    path = "/{client_id}",
    summary = "Update a client",
    description = "Updates an existing client in the specified realm. This endpoint allows you to modify client details such as name, client ID, and enabled status.",
    params(
        ("realm_name" = String, Path, description = "Realm name"),
        ("client_id" = Uuid, Path, description = "Client ID"),
    ),
    tag = "client",
    request_body = UpdateClientValidator,
    responses(
        (status = 200, description = "Client updated successfully", body = UpdateClientResponse),
        (status = 400, description = "Bad request", body = ApiErrorResponse),
        (status = 401, description = "Realm not found", body = ApiErrorResponse),
        (status = 403, description = "Insufficient permissions", body = ApiErrorResponse),
        (status = 404, description = "Client not found", body = ApiErrorResponse),
        (status = 500, description = "Internal server error", body = ApiErrorResponse),
    ),
)]
pub async fn update_client(
    Path((realm_name, client_id)): Path<(String, Uuid)>,
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    ValidateJson(payload): ValidateJson<UpdateClientValidator>,
) -> Result<Response<UpdateClientResponse>, ApiError> {
    payload.reject_immutable_fields()?;

    check_certificate_method(&state.args.server, payload.token_endpoint_auth_method)?;
    check_certificate_bound_tokens(
        &state.args.server,
        payload.tls_client_certificate_bound_access_tokens,
    )?;

    // Structure only: whether the host may be private is decided when a
    // logout token is sent, against the address it resolves to then.
    if let Some(Some(uri)) = &payload.backchannel_logout_uri {
        validate_endpoint(uri, PrivateEndpoints::Allowed).map_err(|error| {
            ApiError::validation_error("backchannel_logout_uri", "invalid_uri", error.to_string())
        })?;
    }

    let client = state
        .service
        .update_client(
            identity,
            UpdateClientInput {
                client_id,
                realm_name,
                payload: UpdateClientRequest {
                    name: payload.name,
                    client_id: payload.client_id,
                    enabled: payload.enabled,
                    direct_access_grants_enabled: payload.direct_access_grants_enabled,
                    oauth_device_code_grant_enabled: payload.oauth_device_code_grant_enabled,
                    token_exchange_enabled: payload.token_exchange_enabled,
                    require_pkce: payload.require_pkce,
                    require_pushed_authorization_requests: payload
                        .require_pushed_authorization_requests,
                    access_token_lifetime: payload.access_token_lifetime,
                    refresh_token_lifetime: payload.refresh_token_lifetime,
                    id_token_lifetime: payload.id_token_lifetime,
                    temporary_token_lifetime: payload.temporary_token_lifetime,
                    session_lifetimes: SessionLifetimesUpdate {
                        sso_session_idle_timeout: payload.sso_session_idle_timeout,
                        sso_session_max_lifespan: payload.sso_session_max_lifespan,
                        offline_session_idle_timeout: payload.offline_session_idle_timeout,
                        offline_session_max_lifespan: payload.offline_session_max_lifespan,
                    },
                    backchannel_logout_uri: payload.backchannel_logout_uri,
                    backchannel_logout_session_required: payload
                        .backchannel_logout_session_required,
                    maintenance_enabled: None,
                    maintenance_reason: None,
                    maintenance_session_strategy: None,
                    consent_required: payload.consent_required,
                    token_endpoint_auth_method: payload.token_endpoint_auth_method,
                    jwks: payload.jwks,
                    jwks_uri: payload.jwks_uri,
                    certificate_subject: payload.certificate_subject,
                    tls_client_certificate_bound_access_tokens: payload
                        .tls_client_certificate_bound_access_tokens,
                },
            },
        )
        .await
        .map_err(ApiError::from)?;

    Ok(Response::Updated(UpdateClientResponse { data: client }))
}
