use axum::{
    Extension,
    extract::{Path, State},
    http::StatusCode,
};
use ferriskey_core::domain::{
    authentication::value_objects::Identity,
    portal_theme::ports::{ListThemesInput, PortalThemeService},
};

use ferriskey_api_core::{
    api_entities::api_error::{ApiError, ApiErrorResponse},
    app_state::AppState,
};

#[utoipa::path(
    post,
    path = "/portal/themes/deactivate",
    tag = "portal-theme",
    summary = "Deactivate the active portal theme",
    description = "Clears the realm's active theme, so the portal renders the built-in pages again. The themes themselves are kept. Answers 204 when the realm has no active theme too.",
    params(
        ("realm_name" = String, Path, description = "Name of the realm"),
    ),
    responses(
        (status = 204, description = "The realm has no active theme"),
        (status = 401, description = "Unauthorized", body = ApiErrorResponse),
        (status = 403, description = "Insufficient permissions", body = ApiErrorResponse),
        (status = 500, description = "Internal server error", body = ApiErrorResponse),
    ),
)]
pub async fn deactivate_theme(
    Path(realm_name): Path<String>,
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
) -> Result<StatusCode, ApiError> {
    state
        .service
        .deactivate_theme(identity, ListThemesInput { realm_name })
        .await
        .map_err(ApiError::from)?;

    Ok(StatusCode::NO_CONTENT)
}
