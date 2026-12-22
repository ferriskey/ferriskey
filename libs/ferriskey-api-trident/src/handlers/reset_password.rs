use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::IntoResponse,
};
use axum_cookie::CookieManager;
use ferriskey_core::domain::{
    authentication::{
        entities::JwtToken, ports::AuthService, value_objects::GenerateTokensForUserInput,
    },
    common::entities::app_errors::CoreError,
    trident::ports::{CompletePasswordResetInput, TridentService, VerifyResetTokenInput},
};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;
use validator::Validate;

use ferriskey_api_core::{
    api_entities::{
        api_error::{ApiError, ApiErrorResponse, ValidateJson},
        response::Response,
    },
    app_state::AppState,
    device_cookie::{attach_login, device_token},
    sso_cookie,
    url::{FullUrl, WebappUrl},
};

#[derive(Debug, Deserialize, Validate, ToSchema)]
pub struct ResetPasswordRequest {
    pub token_id: Uuid,
    pub token: String,
    pub new_password: String,
}

#[derive(Debug, Deserialize, Validate, ToSchema)]
pub struct VerifyResetTokenRequest {
    pub token_id: Uuid,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct VerifyResetTokenResponse {
    pub valid: bool,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct CompletePasswordResetResponse {
    #[serde(flatten)]
    pub token: JwtToken,
    /// Present when the password reset happened inside an OAuth flow.
    /// The frontend should perform a full-page redirect to this URL to
    /// complete the original authorization flow and reach the client's
    /// `redirect_uri`.
    pub login_url: Option<String>,
}

#[utoipa::path(
    post,
    path = "/login-actions/verify-reset-token",
    tag = "auth",
    summary = "Verify a password reset token",
    description = "Checks if a password reset token exists and has not expired, without consuming it.",
    params(
        ("realm_name" = String, Path, description = "The realm name"),
    ),
    request_body = VerifyResetTokenRequest,
    responses(
        (status = 200, description = "Token is valid", body = VerifyResetTokenResponse),
        (status = 401, description = "Token is invalid or expired", body = ApiErrorResponse),
        (status = 404, description = "Token not found", body = ApiErrorResponse),
    )
)]
pub async fn verify_reset_token(
    Path(_realm_name): Path<String>,
    State(state): State<AppState>,
    ValidateJson(payload): ValidateJson<VerifyResetTokenRequest>,
) -> Result<Response<VerifyResetTokenResponse>, ApiError> {
    state
        .service
        .verify_reset_token(VerifyResetTokenInput {
            token_id: payload.token_id,
        })
        .await?;

    Ok(Response::OK(VerifyResetTokenResponse { valid: true }))
}

fn reset_password_error(error: CoreError) -> ApiError {
    match error {
        CoreError::AccountLocked => ApiError::from(CoreError::InvalidToken),
        other => ApiError::from(other),
    }
}

#[utoipa::path(
    post,
    path = "/login-actions/reset-password",
    tag = "auth",
    summary = "Reset password with token",
    description = "Completes the password reset flow by verifying the token and setting a new password. Returns authentication tokens to log the user in directly.",
    params(
        ("realm_name" = String, Path, description = "The realm name"),
    ),
    request_body = ResetPasswordRequest,
    responses(
        (status = 200, description = "Password reset successfully, returns auth tokens (and a login_url when initiated mid-OAuth)", body = CompletePasswordResetResponse),
        (status = 400, description = "Invalid or expired token", body = ApiErrorResponse),
        (status = 500, description = "Internal Server Error", body = ApiErrorResponse),
    )
)]
pub async fn reset_password_with_token(
    Path(realm_name): Path<String>,
    State(state): State<AppState>,
    FullUrl(_, base_url): FullUrl,
    WebappUrl(webapp_url): WebappUrl,
    cookie: CookieManager,
    ValidateJson(payload): ValidateJson<ResetPasswordRequest>,
) -> Result<impl IntoResponse, ApiError> {
    state
        .service
        .validate_password_policy(realm_name.clone(), &payload.new_password)
        .await?;

    let result = state
        .service
        .complete_password_reset(CompletePasswordResetInput {
            token_id: payload.token_id,
            token: payload.token,
            new_password: payload.new_password,
            webapp_base_url: webapp_url,
            browser_session: cookie
                .get("FERRISKEY_SESSION")
                .and_then(|cookie| Uuid::parse_str(cookie.value()).ok()),
        })
        .await
        .map_err(reset_password_error)?;

    let is_secure = base_url.starts_with("https://");

    let token = state
        .service
        .generate_tokens_for_user(GenerateTokensForUserInput {
            confirmation: None,
            user_id: result.user_id,
            realm_id: result.realm_id,
            base_url,
            client_id: None,
            scope: None,
            browser_login_completed: false,
        })
        .await
        .map_err(reset_password_error)?;

    // A reset completed inside an OAuth flow opened an SSO session with the
    // code it minted; hand it to this browser.
    let mut headers = sso_cookie::headers(result.sso_session.clone(), is_secure)?;
    if let Some(session) = &result.sso_session {
        attach_login(
            &state,
            &realm_name,
            device_token(&cookie),
            &session.cookie,
            is_secure,
            &mut headers,
        )
        .await;
    }

    Ok((
        StatusCode::OK,
        headers,
        axum::Json(CompletePasswordResetResponse {
            token,
            login_url: result.login_url,
        }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locked_account_matches_invalid_token() {
        assert_eq!(
            reset_password_error(CoreError::AccountLocked),
            reset_password_error(CoreError::InvalidToken)
        );
    }
}
