use axum::{
    Extension,
    extract::{Path, State},
    response::IntoResponse,
};
use axum_cookie::CookieManager;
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
use ferriskey_core::domain::authentication::value_objects::Identity;
use ferriskey_core::domain::common::entities::app_errors::CoreError;
use ferriskey_core::domain::trident::ports::{ChallengeOtpInput, TridentService};
use ferriskey_core::domain::user::entities::RequiredAction;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use validator::Validate;

#[derive(Debug, Serialize, Deserialize, Validate, ToSchema)]
pub struct ChallengeOtpRequest {
    #[validate(length(min = 6, max = 6, message = "OTP code must be exactly 6 digits"))]
    #[serde(default)]
    pub code: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ChallengeOtpResponse {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub required_actions: Vec<RequiredAction>,
}

fn challenge_error(error: CoreError) -> ApiError {
    match error {
        CoreError::TotpVerificationFailed(_) => ApiError::BadRequest("Invalid OTP code".into()),
        other => ApiError::from(other),
    }
}

#[utoipa::path(
    post,
    path = "/login-actions/challenge-otp",
    tag = "auth",
    summary = "Challenge OTP for user authentication",
    description = "Challenges the user to provide a One-Time Password (OTP) for authentication. This is typically used in multi-factor authentication scenarios.",
    request_body = ChallengeOtpRequest,
    params(
        ("realm_name" = String, Path, description = "Name of the realm"),
    ),
    responses(
        (status = 200, description = "Successfully challenged OTP", body = ChallengeOtpResponse),
        (status = 400, description = "Invalid request payload", body = ApiErrorResponse),
        (status = 401, description = "Missing or invalid session cookie, or account locked", body = ApiErrorResponse),
        (status = 429, description = "Too many failed verification attempts from this address; retry after the `Retry-After` delay", body = ApiErrorResponse),
        (status = 500, description = "Internal server error", body = ApiErrorResponse),
    )
)]
#[allow(clippy::too_many_arguments)]
pub async fn challenge_otp(
    Path(realm_name): Path<String>,
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    FullUrl(_, base_url): FullUrl,
    WebappUrl(webapp_url): WebappUrl,
    context: RequestContext,
    cookie: CookieManager,
    ValidateJson(payload): ValidateJson<ChallengeOtpRequest>,
) -> Result<impl IntoResponse, ApiError> {
    let session_code = cookie
        .get("FERRISKEY_SESSION")
        .ok_or_else(|| ApiError::Unauthorized("Missing session cookie".into()))? // Ou un type d'erreur 401/403
        .value()
        .to_string();

    let result = state
        .service
        .challenge_otp(
            identity,
            ChallengeOtpInput {
                code: payload.code,
                session_code,
                webapp_base_url: webapp_url,
                ip_address: context.ip_address,
            },
        )
        .await
        .map_err(challenge_error)?;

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
        Response::OK(ChallengeOtpResponse {
            url: reply.url,
            required_actions: reply.required_actions,
        }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::StatusCode;

    fn status_of(error: CoreError) -> StatusCode {
        challenge_error(error).into_response().status()
    }

    #[test]
    fn a_wrong_code_is_a_bad_request() {
        let status = status_of(CoreError::TotpVerificationFailed(
            "failed to verify OTP".into(),
        ));

        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[test]
    fn a_locked_account_is_a_client_error() {
        assert_eq!(
            status_of(CoreError::AccountLocked),
            StatusCode::UNAUTHORIZED
        );
    }

    #[test]
    fn a_throttled_address_is_too_many_requests_with_retry_after() {
        let response = challenge_error(CoreError::TooManyRequests {
            retry_after_seconds: 8,
        })
        .into_response();

        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(
            response
                .headers()
                .get(axum::http::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok()),
            Some("8")
        );
    }

    #[test]
    fn an_unexpected_failure_stays_a_server_error() {
        assert_eq!(
            status_of(CoreError::InternalServerError),
            StatusCode::INTERNAL_SERVER_ERROR
        );
    }
}
