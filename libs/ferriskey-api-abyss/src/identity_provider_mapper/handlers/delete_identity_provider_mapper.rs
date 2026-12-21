use crate::identity_provider_mapper::dto::DeleteIdentityProviderMapperResponse;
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
    DeleteIdentityProviderMapperInput, IdentityProviderMapperService,
};
use ferriskey_core::domain::authentication::value_objects::Identity;
use uuid::Uuid;

#[utoipa::path(
    delete,
    path = "/identity-providers/{alias}/mappers/{mapper_id}",
    summary = "Delete an identity provider mapper",
    description = "Deletes a mapper. Roles, groups and attributes it already granted stay on the users.",
    responses(
        (status = 200, body = DeleteIdentityProviderMapperResponse, description = "Mapper deleted"),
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
pub async fn delete_identity_provider_mapper(
    Path((realm_name, alias, mapper_id)): Path<(String, String, Uuid)>,
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
) -> Result<Response<DeleteIdentityProviderMapperResponse>, ApiError> {
    state
        .service
        .delete_mapper(
            identity,
            DeleteIdentityProviderMapperInput {
                realm_name,
                alias,
                mapper_id,
            },
        )
        .await?;

    Ok(Response::OK(DeleteIdentityProviderMapperResponse {
        count: 1,
    }))
}
