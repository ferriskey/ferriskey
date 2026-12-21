use crate::identity_provider_mapper::dto::{MapperTypesResponse, mapper_types_catalog};
use axum::{
    Extension,
    extract::{Path, State},
};
use ferriskey_api_core::api_entities::{
    api_error::{ApiError, ApiErrorResponse},
    response::Response,
};
use ferriskey_api_core::app_state::AppState;
use ferriskey_core::domain::abyss::identity_provider::{
    IdentityProviderFilter, IdentityProviderService, entities::ListIdentityProvidersInput,
};
use ferriskey_core::domain::authentication::value_objects::Identity;
use ferriskey_core::domain::common::pagination::PageRequest;

#[utoipa::path(
    get,
    path = "/identity-provider-mapper-types",
    summary = "Describe the identity provider mapper types",
    description = "Returns, for each mapper type, its display name and config fields, plus the allowed match kinds, sync modes and user properties. Requires the right to view identity providers.",
    responses(
        (status = 200, body = MapperTypesResponse, description = "The mapper catalog"),
        (status = 401, description = "Unauthorized", body = ApiErrorResponse),
        (status = 403, description = "Forbidden", body = ApiErrorResponse),
        (status = 404, description = "Realm not found", body = ApiErrorResponse),
    ),
    params(
        ("realm_name" = String, Path, description = "The name of the realm"),
    ),
    tag = "identity_provider",
)]
pub async fn list_identity_provider_mapper_types(
    Path(realm_name): Path<String>,
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
) -> Result<Response<MapperTypesResponse>, ApiError> {
    let request: PageRequest<IdentityProviderFilter, _> = PageRequest::default();
    let _ = state
        .service
        .list_identity_providers(identity, ListIdentityProvidersInput { realm_name }, request)
        .await?;

    Ok(Response::OK(mapper_types_catalog()))
}
