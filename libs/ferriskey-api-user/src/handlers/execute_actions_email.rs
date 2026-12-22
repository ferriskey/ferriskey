use axum::{
    Extension,
    extract::{Path, State},
    http::StatusCode,
};
use ferriskey_api_core::api_entities::api_error::{ApiError, ApiErrorResponse, ValidateJson};
use ferriskey_api_core::app_state::AppState;
use ferriskey_api_core::request_context::RequestContext;
use ferriskey_api_core::url::WebappUrl;
use ferriskey_core::domain::authentication::value_objects::Identity;
use ferriskey_core::domain::trident::execute_actions::{
    ExecuteActionsService, SendExecuteActionsEmailInput,
};
use ferriskey_core::domain::user::entities::RequiredAction;
use serde::{Deserialize, Serialize};
use tracing::error;
use utoipa::ToSchema;
use uuid::Uuid;
use validator::Validate;

#[derive(Debug, Serialize, Deserialize, Validate, ToSchema)]
pub struct ExecuteActionsEmailRequest {
    #[validate(length(min = 1, message = "actions must contain at least one action"))]
    pub actions: Vec<RequiredAction>,
    pub client_id: Option<String>,
    pub redirect_uri: Option<String>,
    #[validate(range(min = 60, message = "lifespan_seconds must be at least 60 seconds"))]
    pub lifespan_seconds: Option<u32>,
}

#[utoipa::path(
    put,
    path = "/{user_id}/execute-actions-email",
    tag = "user",
    summary = "Send execute-actions email",
    description = "Queues a single-use account setup or required-actions email for a user. Works even when forgot_password_enabled is off. Invalidates any previously active action link for the user.",
    params(
        ("realm_name" = String, Path, description = "Realm name"),
        ("user_id" = Uuid, Path, description = "User ID"),
    ),
    request_body(
        content = ExecuteActionsEmailRequest,
        description = "Required actions to execute, optional return client/redirect URI, and optional lifespan",
        content_type = "application/json",
    ),
    responses(
        (status = 204, description = "Execute-actions email queued"),
        (status = 400, description = "Invalid actions, client/redirect URI, or lifespan", body = ApiErrorResponse),
        (status = 401, description = "Unauthorized", body = ApiErrorResponse),
        (status = 403, description = "Insufficient permissions", body = ApiErrorResponse),
        (status = 404, description = "Realm or user not found", body = ApiErrorResponse),
        (status = 409, description = "User is disabled or has no email address", body = ApiErrorResponse),
        (status = 500, description = "Internal server error", body = ApiErrorResponse),
    )
)]
pub async fn execute_actions_email(
    Path((realm_name, user_id)): Path<(String, Uuid)>,
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    WebappUrl(base_url): WebappUrl,
    context: RequestContext,
    ValidateJson(payload): ValidateJson<ExecuteActionsEmailRequest>,
) -> Result<StatusCode, ApiError> {
    state
        .service
        .send_execute_actions_email(
            identity,
            SendExecuteActionsEmailInput {
                realm_name: realm_name.clone(),
                user_id,
                actions: payload.actions,
                client_id: payload.client_id,
                redirect_uri: payload.redirect_uri,
                lifespan_seconds: payload.lifespan_seconds,
                base_url,
                user_agent: context.user_agent,
            },
        )
        .await
        .map_err(|e| {
            error!("failed to queue execute-actions email for user {user_id} in realm {realm_name}: {e:?}");
            ApiError::from(e)
        })?;

    Ok(StatusCode::NO_CONTENT)
}
