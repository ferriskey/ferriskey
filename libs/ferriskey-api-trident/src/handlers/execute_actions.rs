use axum::{
    extract::{Path, State},
    http::{HeaderMap, HeaderValue, StatusCode, header::SET_COOKIE},
    response::IntoResponse,
};
use axum_cookie::CookieManager;
use axum_extra::extract::cookie::{Cookie, SameSite};
use chrono::{DateTime, Utc};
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
use ferriskey_core::domain::{
    trident::execute_actions::{
        ExecuteActionSetupOtpInput, ExecuteActionUpdatePasswordInput, ExecuteActionVerifyOtpInput,
        ExecuteActionWebAuthnCreateInput, ExecuteActionWebAuthnOptionsInput,
        ExecuteActionsProgress, ExecuteActionsService, ExecuteActionsStatusInput,
        StartExecuteActionsInput,
    },
    user::entities::RequiredAction,
};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;
use validator::Validate;

use crate::handlers::{
    setup_otp::SetupOtpResponse, update_password::UpdatePasswordRequest,
    webauthn_public_key_create::ValidatePublicKeyRequest,
    webauthn_public_key_create_options::CreatePublicKeyResponse,
};
use crate::validators::{OtpVerifyRequest, webauthn_rp_info_from_webapp_url};

pub const ACTION_EXECUTION_COOKIE: &str = "FERRISKEY_ACTION_EXECUTION";

#[derive(Debug, Deserialize, Validate, ToSchema)]
pub struct StartExecuteActionsRequest {
    pub token_id: Uuid,
    #[validate(length(min = 1, message = "token is required"))]
    pub token: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ExecuteActionsFlowStatus {
    ActionsPending,
    Completed,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct ExecuteActionsResponse {
    pub status: ExecuteActionsFlowStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_action: Option<RequiredAction>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remaining_actions: Vec<RequiredAction>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub completed_actions: Vec<RequiredAction>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub redirect_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<DateTime<Utc>>,
}

fn cookie_path(root_path: &str, realm_name: &str) -> String {
    format!("{root_path}/realms/{realm_name}/login-actions/execute-actions")
}

fn set_execution_cookie(
    root_path: &str,
    realm_name: &str,
    token_id: Uuid,
    execution_token: &str,
    is_secure: bool,
) -> Result<HeaderValue, ApiError> {
    let mut cookie = Cookie::build((
        ACTION_EXECUTION_COOKIE,
        format!("{token_id}:{execution_token}"),
    ))
    .path(cookie_path(root_path, realm_name))
    .http_only(true)
    .same_site(SameSite::Lax);

    if is_secure {
        cookie = cookie.secure(true);
    }

    HeaderValue::from_str(&cookie.to_string())
        .map_err(|_| ApiError::InternalServerError("Invalid cookie header".into()))
}

fn clear_execution_cookie(
    root_path: &str,
    realm_name: &str,
    is_secure: bool,
) -> Result<HeaderValue, ApiError> {
    let mut cookie = Cookie::build((ACTION_EXECUTION_COOKIE, ""))
        .path(cookie_path(root_path, realm_name))
        .http_only(true)
        .same_site(SameSite::Lax)
        .removal();

    if is_secure {
        cookie = cookie.secure(true);
    }

    HeaderValue::from_str(&cookie.to_string())
        .map_err(|_| ApiError::InternalServerError("Invalid cookie header".into()))
}

fn parse_execution_cookie(cookie: &CookieManager) -> Result<(Uuid, String), ApiError> {
    let raw = cookie
        .get(ACTION_EXECUTION_COOKIE)
        .ok_or_else(|| ApiError::Unauthorized("Missing action execution cookie".into()))?;
    let (id_str, secret) = raw
        .value()
        .split_once(':')
        .ok_or_else(|| ApiError::Unauthorized("Invalid action execution cookie".into()))?;
    let token_id = Uuid::parse_str(id_str)
        .map_err(|_| ApiError::Unauthorized("Invalid action execution cookie".into()))?;
    if secret.is_empty() {
        return Err(ApiError::Unauthorized(
            "Invalid action execution cookie".into(),
        ));
    }
    Ok((token_id, secret.to_string()))
}

async fn progress_response(
    state: &AppState,
    realm_name: &str,
    cookie: &CookieManager,
    is_secure: bool,
    progress: ExecuteActionsProgress,
) -> Result<(StatusCode, HeaderMap, Response<ExecuteActionsResponse>), ApiError> {
    let root_path = &state.args.server.root_path;

    match progress {
        ExecuteActionsProgress::Pending {
            token_id,
            execution_token,
            email,
            current_action,
            remaining_actions,
            completed_actions,
            expires_at,
        } => {
            let mut headers = HeaderMap::new();
            if let Some(exec_tok) = execution_token {
                headers.append(
                    SET_COOKIE,
                    set_execution_cookie(root_path, realm_name, token_id, &exec_tok, is_secure)?,
                );
            }
            Ok((
                StatusCode::OK,
                headers,
                Response::OK(ExecuteActionsResponse {
                    status: ExecuteActionsFlowStatus::ActionsPending,
                    email: Some(email),
                    current_action: Some(current_action),
                    remaining_actions,
                    completed_actions,
                    redirect_url: None,
                    expires_at: Some(expires_at),
                }),
            ))
        }
        ExecuteActionsProgress::Completed {
            redirect_url,
            completed_actions,
            sso_session,
        } => {
            let mut headers = sso_cookie::headers(Some(sso_session.clone()), is_secure)?;
            headers.append(
                SET_COOKIE,
                clear_execution_cookie(root_path, realm_name, is_secure)?,
            );
            attach_login(
                state,
                realm_name,
                device_token(cookie),
                &sso_session.cookie,
                is_secure,
                &mut headers,
            )
            .await;

            Ok((
                StatusCode::OK,
                headers,
                Response::OK(ExecuteActionsResponse {
                    status: ExecuteActionsFlowStatus::Completed,
                    email: None,
                    current_action: None,
                    remaining_actions: Vec::new(),
                    completed_actions,
                    redirect_url: Some(redirect_url),
                    expires_at: None,
                }),
            ))
        }
    }
}

#[utoipa::path(
    post,
    path = "/login-actions/execute-actions/start",
    tag = "auth",
    summary = "Redeem an execute-actions email link",
    description = "Validates and consumes a single-use execute-actions email link, skips already-satisfied actions, and either starts the ordered action execution flow or completes immediately with a low-assurance SSO session.",
    params(
        ("realm_name" = String, Path, description = "Realm name"),
    ),
    request_body = StartExecuteActionsRequest,
    responses(
        (status = 200, description = "Action flow started or completed", body = ExecuteActionsResponse),
        (status = 400, description = "Action link invalid or expired", body = ApiErrorResponse),
        (status = 404, description = "Realm not found", body = ApiErrorResponse),
        (status = 500, description = "Internal server error", body = ApiErrorResponse),
    )
)]
pub async fn start_execute_actions(
    Path(realm_name): Path<String>,
    State(state): State<AppState>,
    FullUrl(_, base_url): FullUrl,
    WebappUrl(webapp_url): WebappUrl,
    cookie: CookieManager,
    ValidateJson(payload): ValidateJson<StartExecuteActionsRequest>,
) -> Result<impl IntoResponse, ApiError> {
    let progress = state
        .service
        .start_execute_actions(StartExecuteActionsInput {
            realm_name: realm_name.clone(),
            token_id: payload.token_id,
            token: payload.token,
            webapp_base_url: webapp_url,
        })
        .await
        .map_err(ApiError::from)?;

    let is_secure = base_url.starts_with("https");
    progress_response(&state, &realm_name, &cookie, is_secure, progress).await
}

#[utoipa::path(
    get,
    path = "/login-actions/execute-actions/status",
    tag = "auth",
    summary = "Get current execute-actions flow status",
    description = "Returns the current and remaining required actions for an active execute-actions flow.",
    params(
        ("realm_name" = String, Path, description = "Realm name"),
    ),
    responses(
        (status = 200, description = "Active action flow status", body = ExecuteActionsResponse),
        (status = 400, description = "Action flow expired", body = ApiErrorResponse),
        (status = 401, description = "Missing or invalid execution cookie", body = ApiErrorResponse),
    )
)]
pub async fn get_execute_actions_status(
    Path(realm_name): Path<String>,
    State(state): State<AppState>,
    cookie: CookieManager,
) -> Result<Response<ExecuteActionsResponse>, ApiError> {
    let (token_id, execution_token) = parse_execution_cookie(&cookie)?;

    let status = state
        .service
        .get_execute_actions_status(ExecuteActionsStatusInput {
            realm_name,
            token_id,
            execution_token,
        })
        .await
        .map_err(ApiError::from)?;

    Ok(Response::OK(ExecuteActionsResponse {
        status: ExecuteActionsFlowStatus::ActionsPending,
        email: Some(status.email),
        current_action: Some(status.current_action),
        remaining_actions: status.remaining_actions,
        completed_actions: status.completed_actions,
        redirect_url: None,
        expires_at: Some(status.expires_at),
    }))
}

#[utoipa::path(
    post,
    path = "/login-actions/execute-actions/update-password",
    tag = "auth",
    summary = "Complete update_password during execute-actions flow",
    params(
        ("realm_name" = String, Path, description = "Realm name"),
    ),
    request_body = UpdatePasswordRequest,
    responses(
        (status = 200, description = "Password updated and flow advanced", body = ExecuteActionsResponse),
        (status = 400, description = "Invalid password or action order", body = ApiErrorResponse),
        (status = 401, description = "Missing or invalid execution cookie", body = ApiErrorResponse),
    )
)]
pub async fn execute_action_update_password(
    Path(realm_name): Path<String>,
    State(state): State<AppState>,
    FullUrl(_, base_url): FullUrl,
    WebappUrl(webapp_url): WebappUrl,
    cookie: CookieManager,
    ValidateJson(payload): ValidateJson<UpdatePasswordRequest>,
) -> Result<impl IntoResponse, ApiError> {
    let (token_id, execution_token) = parse_execution_cookie(&cookie)?;

    let progress = state
        .service
        .execute_action_update_password(ExecuteActionUpdatePasswordInput {
            realm_name: realm_name.clone(),
            token_id,
            execution_token,
            new_password: payload.value,
            webapp_base_url: webapp_url,
        })
        .await
        .map_err(ApiError::from)?;

    let is_secure = base_url.starts_with("https");
    progress_response(&state, &realm_name, &cookie, is_secure, progress).await
}

#[utoipa::path(
    get,
    path = "/login-actions/execute-actions/setup-otp",
    tag = "auth",
    summary = "Generate OTP enrollment secret during execute-actions flow",
    params(
        ("realm_name" = String, Path, description = "Realm name"),
    ),
    responses(
        (status = 200, description = "OTP enrollment details", body = SetupOtpResponse),
        (status = 400, description = "Action flow expired or configure_otp not active", body = ApiErrorResponse),
        (status = 401, description = "Missing or invalid execution cookie", body = ApiErrorResponse),
    )
)]
pub async fn execute_action_setup_otp(
    Path(realm_name): Path<String>,
    State(state): State<AppState>,
    FullUrl(_, base_url): FullUrl,
    cookie: CookieManager,
) -> Result<impl IntoResponse, ApiError> {
    let (token_id, execution_token) = parse_execution_cookie(&cookie)?;
    let issuer = format!("{base_url}/realms/{realm_name}");

    let output = state
        .service
        .execute_action_setup_otp(ExecuteActionSetupOtpInput {
            realm_name,
            token_id,
            execution_token,
            issuer: issuer.clone(),
        })
        .await
        .map_err(ApiError::from)?;

    let mut response = Response::OK(SetupOtpResponse {
        issuer,
        otpauth_url: output.otpauth_uri,
        secret: output.secret,
    })
    .into_response();
    response.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );

    Ok(response)
}

#[utoipa::path(
    post,
    path = "/login-actions/execute-actions/verify-otp",
    tag = "auth",
    summary = "Verify and save OTP credential during execute-actions flow",
    params(
        ("realm_name" = String, Path, description = "Realm name"),
    ),
    request_body = OtpVerifyRequest,
    responses(
        (status = 200, description = "OTP verified and flow advanced", body = ExecuteActionsResponse),
        (status = 400, description = "Invalid OTP code or action order", body = ApiErrorResponse),
        (status = 401, description = "Missing or invalid execution cookie", body = ApiErrorResponse),
    )
)]
pub async fn execute_action_verify_otp(
    Path(realm_name): Path<String>,
    State(state): State<AppState>,
    FullUrl(_, base_url): FullUrl,
    WebappUrl(webapp_url): WebappUrl,
    cookie: CookieManager,
    ValidateJson(payload): ValidateJson<OtpVerifyRequest>,
) -> Result<impl IntoResponse, ApiError> {
    let (token_id, execution_token) = parse_execution_cookie(&cookie)?;

    let progress = state
        .service
        .execute_action_verify_otp(ExecuteActionVerifyOtpInput {
            realm_name: realm_name.clone(),
            token_id,
            execution_token,
            code: payload.code,
            label: payload.label,
            webapp_base_url: webapp_url,
        })
        .await
        .map_err(ApiError::from)?;

    let is_secure = base_url.starts_with("https");
    progress_response(&state, &realm_name, &cookie, is_secure, progress).await
}

#[utoipa::path(
    post,
    path = "/login-actions/execute-actions/webauthn-create-options",
    tag = "auth",
    summary = "Generate passkey registration options during execute-actions flow",
    params(
        ("realm_name" = String, Path, description = "Realm name"),
    ),
    responses(
        (status = 200, description = "Passkey registration options", body = CreatePublicKeyResponse),
        (status = 400, description = "Action flow expired or configure_passkey not active", body = ApiErrorResponse),
        (status = 401, description = "Missing or invalid execution cookie", body = ApiErrorResponse),
    )
)]
pub async fn execute_action_webauthn_create_options(
    Path(realm_name): Path<String>,
    State(state): State<AppState>,
    WebappUrl(webapp_url): WebappUrl,
    cookie: CookieManager,
) -> Result<Response<CreatePublicKeyResponse>, ApiError> {
    let (token_id, execution_token) = parse_execution_cookie(&cookie)?;
    let rp_info = webauthn_rp_info_from_webapp_url(&webapp_url);

    let output = state
        .service
        .execute_action_webauthn_create_options(ExecuteActionWebAuthnOptionsInput {
            realm_name,
            token_id,
            execution_token,
            rp_info,
        })
        .await
        .map_err(ApiError::from)?;

    Ok(Response::OK(CreatePublicKeyResponse(output.0)))
}

#[utoipa::path(
    post,
    path = "/login-actions/execute-actions/webauthn-create",
    tag = "auth",
    summary = "Finish passkey registration during execute-actions flow",
    params(
        ("realm_name" = String, Path, description = "Realm name"),
    ),
    request_body = ValidatePublicKeyRequest,
    responses(
        (status = 200, description = "Passkey registered and flow advanced", body = ExecuteActionsResponse),
        (status = 400, description = "Invalid passkey credential or action order", body = ApiErrorResponse),
        (status = 401, description = "Missing or invalid execution cookie", body = ApiErrorResponse),
    )
)]
pub async fn execute_action_webauthn_create(
    Path(realm_name): Path<String>,
    State(state): State<AppState>,
    FullUrl(_, base_url): FullUrl,
    WebappUrl(webapp_url): WebappUrl,
    cookie: CookieManager,
    ValidateJson(payload): ValidateJson<ValidatePublicKeyRequest>,
) -> Result<impl IntoResponse, ApiError> {
    let (token_id, execution_token) = parse_execution_cookie(&cookie)?;
    let rp_info = webauthn_rp_info_from_webapp_url(&webapp_url);

    let progress = state
        .service
        .execute_action_webauthn_create(ExecuteActionWebAuthnCreateInput {
            realm_name: realm_name.clone(),
            token_id,
            execution_token,
            rp_info,
            credential: payload.0,
            webapp_base_url: webapp_url,
        })
        .await
        .map_err(ApiError::from)?;

    let is_secure = base_url.starts_with("https");
    progress_response(&state, &realm_name, &cookie, is_secure, progress).await
}
