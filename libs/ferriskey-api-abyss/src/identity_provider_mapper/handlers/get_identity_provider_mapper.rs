use crate::identity_provider_mapper::dto::IdentityProviderMapperResponse;
use axum::{
    Extension,
    extract::{Path, State},
};
use ferriskey_api_core::api_entities::{
    api_error::{ApiError, ApiErrorResponse},
    response::Response,
};
use ferriskey_api_core::app_state::AppState;
use ferriskey_core::domain::abyss::identity_provider::mapper::{
    GetIdentityProviderMapperInput, IdentityProviderMapperService,
};
use ferriskey_core::domain::authentication::value_objects::Identity;
use uuid::Uuid;

#[utoipa::path(
    get,
    path = "/identity-providers/{alias}/mappers/{mapper_id}",
    summary = "Get an identity provider mapper",
    responses(
        (status = 200, body = IdentityProviderMapperResponse, description = "Mapper details"),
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
)]
pub async fn get_identity_provider_mapper(
    Path((realm_name, alias, mapper_id)): Path<(String, String, Uuid)>,
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
) -> Result<Response<IdentityProviderMapperResponse>, ApiError> {
    let mapper = state
        .service
        .get_mapper(
            identity,
            GetIdentityProviderMapperInput {
                realm_name,
                alias,
                mapper_id,
            },
        )
        .await?;

    Ok(Response::OK(mapper.into()))
}
