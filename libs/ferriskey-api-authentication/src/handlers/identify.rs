use axum::extract::{Path, State};
use axum_cookie::CookieManager;
use ferriskey_api_core::api_entities::{
    api_error::{ApiError, ApiErrorResponse, ValidateJson},
    response::Response,
};
use ferriskey_api_core::app_state::AppState;
use ferriskey_core::domain::authentication::entities::{IdentifyLoginInput, IdentifyNextStep};
use ferriskey_core::domain::authentication::ports::AuthService;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;
use validator::Validate;

#[derive(Debug, Serialize, Deserialize, Validate, ToSchema)]
pub struct IdentifyRequest {
    #[validate(length(min = 1, message = "username is required"))]
    pub username: String,
}

#[derive(Debug, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum IdentifyNextStepDto {
    Password,
}

impl From<IdentifyNextStep> for IdentifyNextStepDto {
    fn from(value: IdentifyNextStep) -> Self {
        match value {
            IdentifyNextStep::Password => Self::Password,
        }
    }
}

#[derive(Debug, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
pub struct IdentifyResponse {
    pub next_step: IdentifyNextStepDto,
}

#[utoipa::path(
    post,
    path = "/login-actions/identify",
    tag = "auth",
    summary = "Identify a user for identifier-first login",
    request_body = IdentifyRequest,
    params(
        ("realm_name" = String, Path, description = "Realm name"),
    ),
    responses(
        (status = 200, description = "User may proceed to password entry", body = IdentifyResponse),
        (status = 400, description = "Invalid input", body = ApiErrorResponse),
        (status = 401, description = "Missing or expired session", body = ApiErrorResponse),
        (status = 403, description = "Password login is disabled for this account", body = ApiErrorResponse),
        (status = 404, description = "Authentication session not found", body = ApiErrorResponse),
        (status = 500, description = "Internal server error", body = ApiErrorResponse)
    )
)]
pub async fn identify(
    Path(realm_name): Path<String>,
    State(state): State<AppState>,
    cookie: CookieManager,
    ValidateJson(payload): ValidateJson<IdentifyRequest>,
) -> Result<Response<IdentifyResponse>, ApiError> {
    let session_code = match cookie.get("FERRISKEY_SESSION") {
        Some(cookie) => cookie.value().to_string(),
        None => return Err(ApiError::Unauthorized("Missing session cookie".into())),
    };

    let session_code = Uuid::parse_str(&session_code)
        .map_err(|_| ApiError::BadRequest("Invalid session code in cookie".into()))?;

    let result = state
        .service
        .identify_login(IdentifyLoginInput {
            realm_name,
            session_code,
            username: payload.username,
        })
        .await?;

    Ok(Response::OK(IdentifyResponse {
        next_step: result.next_step.into(),
    }))
}
