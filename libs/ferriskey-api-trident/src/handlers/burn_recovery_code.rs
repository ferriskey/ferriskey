use axum::{
    Extension,
    extract::{Path, State},
    response::IntoResponse,
};
use axum_cookie::CookieManager;
use ferriskey_core::domain::{
    authentication::value_objects::Identity,
    common::entities::app_errors::CoreError,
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

fn burn_recovery_error(error: CoreError) -> ApiError {
    match error {
        CoreError::AccountLocked => ApiError::from(CoreError::RecoveryCodeBurnError(
            "The provided code is invalid or has already been used".to_string(),
        )),
        other => ApiError::from(other),
    }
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
        (status = 500, description = "Internal server error", body = ApiErrorResponse),
    )
)]
pub async fn burn_recovery_code(
    Path(realm_name): Path<String>,
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    FullUrl(_, base_url): FullUrl,
    WebappUrl(webapp_url): WebappUrl,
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
            },
        )
        .await
        .map_err(burn_recovery_error)?;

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locked_account_matches_invalid_recovery_code() {
        let locked = burn_recovery_error(CoreError::AccountLocked);
        let invalid = burn_recovery_error(CoreError::RecoveryCodeBurnError(
            "The provided code is invalid or has already been used".to_string(),
        ));

        assert_eq!(locked, invalid);
    }
}
