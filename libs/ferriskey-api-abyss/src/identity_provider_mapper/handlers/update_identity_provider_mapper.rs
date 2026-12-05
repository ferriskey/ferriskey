use crate::identity_provider_mapper::dto::{
    IdentityProviderMapperResponse, IdentityProviderMapperValidator,
};
use axum::{
    Extension,
    extract::{Path, State},
};
use ferriskey_api_core::api_entities::{
    api_error::{ApiError, ApiErrorResponse, ValidateJson},
    response::Response,
};
use ferriskey_api_core::app_state::AppState;
use ferriskey_core::domain::abyss::identity_provider::mapper::{
    IdentityProviderMapperService, IdpMapperConfig, UpdateIdentityProviderMapperInput,
};
use ferriskey_core::domain::authentication::value_objects::Identity;
use ferriskey_core::domain::common::entities::app_errors::CoreError;
use uuid::Uuid;

#[utoipa::path(
    put,
    path = "/identity-providers/{alias}/mappers/{mapper_id}",
    summary = "Replace an identity provider mapper",
    description = "Replaces the name, sync mode and config of a mapper. The type may change. Grants the mapper already made are kept.",
    responses(
        (status = 200, body = IdentityProviderMapperResponse, description = "Mapper updated"),
        (status = 400, description = "Invalid config, unknown type, target outside the realm or duplicate name", body = ApiErrorResponse),
        (status = 401, description = "Unauthorized", body = ApiErrorResponse),
        (status = 403, description = "Forbidden", body = ApiErrorResponse),
        (status = 404, description = "Mapper, identity provider or realm not found", body = ApiErrorResponse),
    ),
    params(
        ("realm_name" = String, Path, description = "The name of the realm"),
        ("alias" = String, Path, description = "The alias of the identity provider"),
        ("mapper_id" = Uuid, Path, description = "The id of the mapper"),
    ),
    tag = "identity_provider",
    request_body = IdentityProviderMapperValidator,
)]
pub async fn update_identity_provider_mapper(
    Path((realm_name, alias, mapper_id)): Path<(String, String, Uuid)>,
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    ValidateJson(payload): ValidateJson<IdentityProviderMapperValidator>,
) -> Result<Response<IdentityProviderMapperResponse>, ApiError> {
    let config = IdpMapperConfig::from_wire(&payload.mapper_type, &payload.config)
        .map_err(|error| ApiError::from(CoreError::from(error)))?;

    let mapper = state
        .service
        .update_mapper(
            identity,
            UpdateIdentityProviderMapperInput {
                realm_name,
                alias,
                mapper_id,
                name: payload.name,
                sync_mode: payload.sync_mode.unwrap_or_default().into(),
                config,
            },
        )
        .await?;

    Ok(Response::Updated(mapper.into()))
}
