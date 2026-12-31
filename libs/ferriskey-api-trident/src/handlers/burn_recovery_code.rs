use axum::{
    Extension,
    extract::{Path, State},
    response::IntoResponse,
};
use axum_cookie::CookieManager;
use ferriskey_core::domain::{
    authentication::value_objects::Identity,
    trident::ports::{BurnRecoveryCodeInput, TridentService},
    user::entities::RequiredAction,
};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use validator::Validate;

use ferriskey_api_core::{
    api_entities::{
        api_error::{ApiError, ApiErrorResponse, ValidateJson},
        response::Response,
    },
    app_state::AppState,
    device_cookie::device_token,
    login_step::LoginStepReply,
    request_context::RequestContext,
    url::{FullUrl, WebappUrl},
};

#[derive(Debug, Serialize, Deserialize, ToSchema, Validate)]
pub struct BurnRecoveryCodeRequest {
    recovery_code: String,
    recovery_code_format: String,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct BurnRecoveryCodeResponse {
    #[serde(skip_serializing_if = "Option::is_none")]
    login_url: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    required_actions: Vec<RequiredAction>,
}

#[utoipa::path(
    post,
    path = "/login-actions/burn-recovery-code",
    tag = "auth",
    summary = "Burn a recovery code to authenticate",
    description = "Using a recovery code allows a user to bypass a MFA challenge",
    request_body = BurnRecoveryCodeRequest,
    params(
        ("realm_name" = String, Path, description = "Name of the realm"),
    ),
    responses(
        (status = 200, description = "Successfully burned recovery code", body = BurnRecoveryCodeResponse),
        (status = 400, description = "Invalid request payload", body = ApiErrorResponse),
        (status = 400, description = "Invalid recovery code", body = ApiErrorResponse),
        (status = 401, description = "Missing or invalid session cookie", body = ApiErrorResponse),
        (status = 401, description = "TOTP verification failed", body = ApiErrorResponse),
        (status = 403, description = "Identity not authorized", body = ApiErrorResponse),
        (status = 404, description = "Session not found", body = ApiErrorResponse),
        (status = 429, description = "Too many failed verification attempts from this address; retry after the `Retry-After` delay", body = ApiErrorResponse),
        (status = 500, description = "Internal server error", body = ApiErrorResponse),
    )
)]
#[allow(clippy::too_many_arguments)]
pub async fn burn_recovery_code(
    Path(realm_name): Path<String>,
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    FullUrl(_, base_url): FullUrl,
    WebappUrl(webapp_url): WebappUrl,
    context: RequestContext,
    cookie: CookieManager,
    ValidateJson(payload): ValidateJson<BurnRecoveryCodeRequest>,
) -> Result<impl IntoResponse, ApiError> {
    let session_code = cookie
        .get("FERRISKEY_SESSION")
        .ok_or_else(|| ApiError::Unauthorized("Missing session cookie".into()))? // Ou un type d'erreur 401/403
        .value()
        .to_string();

    let result = state
        .service
        .burn_recovery_code(
            identity,
            BurnRecoveryCodeInput {
                realm_name: realm_name.clone(),
                session_code,
                webapp_base_url: webapp_url,
                format: payload.recovery_code_format,
                code: payload.recovery_code,
                ip_address: context.ip_address,
            },
        )
        .await
        .map_err(ApiError::from)?;

    let mut reply = LoginStepReply::new(result.progress, base_url.starts_with("https"))?;
    reply
        .attach_device(
            &state,
            &realm_name,
            device_token(&cookie),
            base_url.starts_with("https"),
        )
        .await;

    Ok((
        reply.headers,
        reply.continues,
        Response::OK(BurnRecoveryCodeResponse {
            login_url: reply.url,
            required_actions: reply.required_actions,
        }),
    ))
}
