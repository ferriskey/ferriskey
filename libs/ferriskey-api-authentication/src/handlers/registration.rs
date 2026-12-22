use axum::extract::{Path, State};
use axum::http::{HeaderMap, header::SET_COOKIE};
use axum_cookie::CookieManager;
use ferriskey_core::domain::{
    authentication::{
        entities::JwtToken,
        ports::AuthService,
        services::{normalize_login_email, resolve_registration_username},
        value_objects::{RegisterUserInput, RegisterUserOutput, RegisterUserUrlContext},
    },
    common::entities::app_errors::CoreError,
    realm::ports::RealmService,
};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;
use validator::Validate;

use super::auth::root_scoped_base_url;
use ferriskey_api_core::device_cookie::{attach_login, device_token};
use ferriskey_api_core::request_context::RequestContext;
use ferriskey_api_core::url::{FullUrl, WebappUrl};
use ferriskey_api_core::{
    api_entities::{
        api_error::{ApiError, ApiErrorResponse, ValidateJson},
        response::Response,
    },
    app_state::AppState,
};

#[derive(Debug, Serialize, Deserialize, Validate, ToSchema)]
pub struct RegistrationRequest {
    #[validate(length(max = 255, message = "username is too long"))]
    pub username: Option<String>,
    #[validate(
        email(message = "email must be a valid address"),
        length(max = 255, message = "email is too long")
    )]
    pub email: String,
    #[validate(length(min = 1, message = "password is required"))]
    pub password: String,

    #[validate(length(max = 255, message = "first_name is too long"))]
    pub first_name: Option<String>,
    #[validate(length(max = 255, message = "last_name is too long"))]
    pub last_name: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct PendingActionResponse {
    pub message: String,
    pub user_id: Uuid,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct RedirectRegistrationResponse {
    pub url: String,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
#[serde(tag = "status", content = "data", rename_all = "snake_case")]
pub enum RegistrationResponse {
    Authenticated(JwtToken),
    Redirect(RedirectRegistrationResponse),
    PendingAction(PendingActionResponse),
}

fn registration_verification_base_url(webapp_url: &str) -> String {
    webapp_url.trim_end_matches('/').to_string()
}

fn registration_url_context(
    webapp_url: &str,
    request_base_url: &str,
    root_path: &str,
) -> RegisterUserUrlContext {
    RegisterUserUrlContext {
        issuer_base_url: root_scoped_base_url(request_base_url, root_path),
        verification_base_url: registration_verification_base_url(webapp_url),
    }
}

fn ensure_registration_settings_allow_signup(
    user_registration_enabled: bool,
    password_login_enabled: bool,
) -> Result<(), ApiError> {
    if !user_registration_enabled {
        return Err(ApiError::Forbidden("registration disabled".into()));
    }

    if !password_login_enabled {
        return Err(CoreError::PasswordLoginDisabled.into());
    }

    Ok(())
}

#[utoipa::path(
    post,
    path = "/protocol/openid-connect/registrations",
    tag = "auth",
    summary = "Register a new user",
    description = "Register a new user in the specified realm. Returns JWT tokens if email verification is disabled, or a pending verification message if enabled.",
    request_body = RegistrationRequest,
    responses(
        (status = 201, body = RegistrationResponse),
        (status = 400, description = "Email already exists", body = ApiErrorResponse),
        (status = 401, description = "Realm not found", body = ApiErrorResponse),
        (status = 403, description = "User registration or password login is disabled for this realm", body = ApiErrorResponse),
        (status = 500, description = "Internal Server Error", body = ApiErrorResponse),
    ),
    params(
        ("realm_name" = String, Path, description = "The realm name" )
    ),
)]
pub async fn registration_handler(
    Path(realm_name): Path<String>,
    State(state): State<AppState>,
    FullUrl(_, base_url): FullUrl,
    WebappUrl(webapp_url): WebappUrl,
    request_context: RequestContext,
    cookie: CookieManager,
    ValidateJson(req): ValidateJson<RegistrationRequest>,
) -> Result<(HeaderMap, Response<RegistrationResponse>), ApiError> {
    let settings = state.service.get_login_settings(realm_name.clone()).await?;

    ensure_registration_settings_allow_signup(
        settings.user_registration_enabled,
        settings.password_login_enabled,
    )?;

    let session_code = cookie
        .get("FERRISKEY_SESSION")
        .and_then(|c| Uuid::parse_str(c.value()).ok());

    let username =
        resolve_registration_username(req.username.as_deref(), &normalize_login_email(&req.email));

    state
        .service
        .validate_password_policy_for_identity(
            realm_name.clone(),
            &req.password,
            Some(&username),
            Some(req.email.trim()),
        )
        .await?;

    let url_context =
        registration_url_context(&webapp_url, &base_url, &state.args.server.root_path);
    let output = state
        .service
        .register_user(
            url_context,
            RegisterUserInput {
                email: req.email,
                first_name: req.first_name,
                last_name: req.last_name,
                password: req.password,
                realm_name: realm_name.clone(),
                username: req.username,
                session_code,
                user_agent: request_context.user_agent,
            },
        )
        .await?;

    let device = device_token(&cookie);

    match output {
        RegisterUserOutput::Authenticated(token) => Ok((
            HeaderMap::new(),
            Response::Created(RegistrationResponse::Authenticated(token)),
        )),
        RegisterUserOutput::Redirect { url, sso_cookie } => {
            let mut headers = HeaderMap::new();

            if let Some(cookie) = sso_cookie {
                let is_secure = base_url.starts_with("https");
                attach_login(
                    &state,
                    &realm_name,
                    device,
                    &cookie.secret,
                    is_secure,
                    &mut headers,
                )
                .await;
                headers.append(
                    SET_COOKIE,
                    crate::sso_cookie::set(cookie.secret, cookie.max_age_secs, is_secure)?,
                );
            }

            Ok((
                headers,
                Response::Created(RegistrationResponse::Redirect(
                    RedirectRegistrationResponse { url },
                )),
            ))
        }
        RegisterUserOutput::PendingAction { message, user_id } => Ok((
            HeaderMap::new(),
            Response::Created(RegistrationResponse::PendingAction(PendingActionResponse {
                message,
                user_id,
            })),
        )),
    }
}

#[cfg(test)]
mod tests {
    use serde_json;

    use super::*;

    #[test]
    fn test_registration_request_deserialization() {
        let json = r#"{
            "username": "testuser",
            "email": "test@example.com",
            "password": "password123",
            "first_name": "John",
            "last_name": "Doe"
        }"#;

        let request: RegistrationRequest = serde_json::from_str(json).unwrap();
        assert_eq!(request.username.as_deref(), Some("testuser"));
        assert_eq!(request.email, "test@example.com");
        assert_eq!(request.password, "password123");
        assert_eq!(request.first_name, Some("John".to_string()));
        assert_eq!(request.last_name, Some("Doe".to_string()));
    }

    #[test]
    fn an_empty_body_is_rejected_rather_than_defaulted() {
        let parsed = serde_json::from_str::<RegistrationRequest>(r#"{}"#);

        assert!(
            parsed.is_err(),
            "email and password are required: a bare body must not deserialize into empty strings"
        );
    }

    #[test]
    fn a_body_without_username_is_valid_and_leaves_the_choice_to_the_server() {
        let request: RegistrationRequest =
            serde_json::from_str(r#"{"email": "contact@a.fr", "password": "password123"}"#)
                .expect("a username is optional");

        assert_eq!(request.username, None);
        assert!(request.validate().is_ok());
    }

    #[test]
    fn a_blank_username_is_valid_and_left_to_the_server_to_fill_from_the_email() {
        let request: RegistrationRequest = serde_json::from_str(
            r#"{"username": "", "email": "contact@a.fr", "password": "password123"}"#,
        )
        .expect("a blank username is accepted");

        assert!(request.validate().is_ok());
    }

    #[test]
    fn a_malformed_email_or_an_oversized_username_is_refused() {
        let oversized = "u".repeat(256);
        let body =
            format!(r#"{{"username": "{oversized}", "email": "not-an-address", "password": "x"}}"#);
        let request: RegistrationRequest =
            serde_json::from_str(&body).expect("the shape is valid, the values are not");

        let errors = request.validate().expect_err("validation must reject this");
        let fields = errors.field_errors();

        assert!(fields.contains_key("username"), "errors: {fields:?}");
        assert!(fields.contains_key("email"), "errors: {fields:?}");
    }

    #[test]
    fn test_pending_verification_response_serialization() {
        let user_id = Uuid::new_v4();
        let response = PendingActionResponse {
            message: "Please check your email".to_string(),
            user_id,
        };

        let json = serde_json::to_string(&response).unwrap();
        assert!(json.contains("Please check your email"));
        assert!(json.contains(&user_id.to_string()));
    }

    #[test]
    fn test_registration_response_pending_action_serialization() {
        let user_id = Uuid::new_v4();
        let response = RegistrationResponse::PendingAction(PendingActionResponse {
            message: "Please verify your email".to_string(),
            user_id,
        });

        let json = serde_json::to_value(&response).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "status": "pending_action",
                "data": {
                    "message": "Please verify your email",
                    "user_id": user_id,
                }
            })
        );
    }

    #[test]
    fn test_registration_response_redirect_serialization() {
        let response = RegistrationResponse::Redirect(RedirectRegistrationResponse {
            url: "https://client.example/callback".to_string(),
        });

        let json = serde_json::to_value(&response).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "status": "redirect",
                "data": {
                    "url": "https://client.example/callback",
                }
            })
        );
    }

    #[test]
    fn test_registration_response_authenticated_serialization() {
        let response = RegistrationResponse::Authenticated(JwtToken::new(
            "access-token".to_string(),
            "Bearer".to_string(),
            "refresh-token".to_string(),
            300,
            600,
            None,
            None,
        ));

        let json = serde_json::to_value(&response).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "status": "authenticated",
                "data": {
                    "access_token": "access-token",
                    "token_type": "Bearer",
                    "refresh_token": "refresh-token",
                    "expires_in": 300,
                    "refresh_expires_in": 600,
                }
            })
        );
    }

    #[test]
    fn registration_verification_base_url_uses_webapp_url() {
        let base_url = registration_verification_base_url("http://localhost:3000/");

        assert_eq!(base_url, "http://localhost:3000");
    }

    #[test]
    fn registration_url_context_separates_issuer_and_verification_bases() {
        let context = registration_url_context(
            "https://account.longcipher.com/",
            "https://ferriskey-api.longcipher.com",
            "/auth",
        );

        assert_eq!(
            context.issuer_base_url,
            "https://ferriskey-api.longcipher.com/auth"
        );
        assert_eq!(
            context.verification_base_url,
            "https://account.longcipher.com"
        );
    }

    #[tokio::test]
    async fn registration_is_forbidden_when_password_login_is_disabled() {
        use axum::body::to_bytes;
        use axum::http::StatusCode;
        use axum::response::IntoResponse;

        assert!(ensure_registration_settings_allow_signup(true, true).is_ok());

        let disabled_reg = ensure_registration_settings_allow_signup(false, true)
            .expect_err("disabled registration must fail");
        assert!(matches!(disabled_reg, ApiError::Forbidden(_)));

        let disabled_pw = ensure_registration_settings_allow_signup(true, false)
            .expect_err("disabled password login must reject registration");
        let response = disabled_pw.into_response();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["reason"], serde_json::json!("password_login_disabled"));
    }
}
