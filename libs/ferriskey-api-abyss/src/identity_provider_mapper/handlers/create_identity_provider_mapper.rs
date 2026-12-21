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
    CreateIdentityProviderMapperInput, IdentityProviderMapperService, IdpMapperConfig,
};
use ferriskey_core::domain::authentication::value_objects::Identity;
use ferriskey_core::domain::common::entities::app_errors::CoreError;

#[utoipa::path(
    post,
    path = "/identity-providers/{alias}/mappers",
    summary = "Create an identity provider mapper",
    description = "Creates a mapper on an identity provider. The config shape depends on the type; GET /identity-provider-mapper-types describes it. Targets (roles, organizations, groups) must belong to the realm. The mapper name is unique per provider.",
    responses(
        (status = 201, body = IdentityProviderMapperResponse, description = "Mapper created"),
        (status = 400, description = "Invalid config, unknown type, target outside the realm or duplicate name", body = ApiErrorResponse),
        (status = 401, description = "Unauthorized", body = ApiErrorResponse),
        (status = 403, description = "Forbidden", body = ApiErrorResponse),
        (status = 404, description = "Identity provider or realm not found", body = ApiErrorResponse),
    ),
    params(
        ("realm_name" = String, Path, description = "The name of the realm"),
        ("alias" = String, Path, description = "The alias of the identity provider"),
    ),
    tag = "identity_provider",
    request_body = IdentityProviderMapperValidator,
)]
pub async fn create_identity_provider_mapper(
    Path((realm_name, alias)): Path<(String, String)>,
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    ValidateJson(payload): ValidateJson<IdentityProviderMapperValidator>,
) -> Result<Response<IdentityProviderMapperResponse>, ApiError> {
    let config = IdpMapperConfig::from_wire(&payload.mapper_type, &payload.config)
        .map_err(|error| ApiError::from(CoreError::from(error)))?;

    let mapper = state
        .service
        .create_mapper(
            identity,
            CreateIdentityProviderMapperInput {
                realm_name,
                alias,
                name: payload.name,
                sync_mode: payload.sync_mode.unwrap_or_default().into(),
                config,
            },
        )
        .await?;

    Ok(Response::Created(mapper.into()))
}
