use axum::{
    Extension,
    extract::{Path, State},
    response::IntoResponse,
};
use axum_cookie::CookieManager;
use ferriskey_core::domain::{
    authentication::value_objects::Identity,
    common::entities::app_errors::CoreError,
    trident::ports::{PublicKeyCredential, TridentService, WebAuthnPublicKeyAuthenticateInput},
};
use serde::{Deserialize, Serialize};
use utoipa::{
    PartialSchema, ToSchema,
    openapi::{ObjectBuilder, RefOr, Schema},
};

use crate::validators::webauthn_rp_info_from_webapp_url;
use ferriskey_api_core::url::WebappUrl;
use ferriskey_api_core::{
    api_entities::{
        api_error::{ApiError, ApiErrorResponse, ValidateJson},
        response::Response,
    },
    app_state::AppState,
    device_cookie::{attach_login, device_token},
    sso_cookie,
    url::FullUrl,
};
use validator::Validate;

#[derive(Debug, Deserialize)]
#[serde(transparent, rename_all = "camelCase")]
pub struct AuthenticationAttemptRequest(PublicKeyCredential);

impl Validate for AuthenticationAttemptRequest {
    fn validate(&self) -> Result<(), validator::ValidationErrors> {
        Ok(())
    }
}

impl ToSchema for AuthenticationAttemptRequest {
    fn name() -> std::borrow::Cow<'static, str> {
        std::borrow::Cow::Borrowed("PublicKeyCredential")
    }
}
impl PartialSchema for AuthenticationAttemptRequest {
    fn schema() -> RefOr<Schema> {
        RefOr::T(Schema::Object(
            ObjectBuilder::new()
                .description(Some("Incomplete schema. See https://w3c.github.io/webauthn/#dictdef-publickeycredentialjson"))
                .build()
        ))
    }
}

#[derive(Debug, Serialize, ToSchema, PartialEq, Eq)]
pub struct AuthenticationAttemptResponse {
    login_url: String,
}

fn webauthn_auth_error(error: CoreError) -> ApiError {
    match error {
        CoreError::AccountLocked => ApiError::from(CoreError::WebAuthnChallengeFailed),
        other => ApiError::from(other),
    }
}

#[utoipa::path(
    post,
    path = "/login-actions/webauthn-public-key-authenticate",
    tag = "auth",
    summary = "Authenticate using webauthn",
    description = "Attempt authentication using a WebAuthnAssertionResponse payload for webauthn authentication. See https://w3c.github.io/webauthn/#dictdef-authenticationresponsejson and https://w3c.github.io/webauthn/#authenticatorassertionresponse",
    request_body = AuthenticationAttemptRequest,
    params(
        ("realm_name" = String, Path, description = "Name of the realm"),
    ),
    responses(
        (status = 200, description = "Authentication attempt successful", body = AuthenticationAttemptResponse),
        (status = 400, description = "Invalid request payload", body = ApiErrorResponse),
        (status = 401, description = "Missing or invalid session cookie", body = ApiErrorResponse),
        (status = 403, description = "Identity not authorized", body = ApiErrorResponse),
        (status = 500, description = "Internal server error", body = ApiErrorResponse),
    )
)]
pub async fn webauthn_public_key_authenticate(
    State(state): State<AppState>,
    WebappUrl(webapp_url): WebappUrl,
    Path(realm_name): Path<String>,
    Extension(identity): Extension<Identity>,
    FullUrl(_, base_url): FullUrl,
    cookie: CookieManager,
    ValidateJson(payload): ValidateJson<AuthenticationAttemptRequest>,
) -> Result<impl IntoResponse, ApiError> {
    let session_code = cookie
        .get("FERRISKEY_SESSION")
        .ok_or_else(|| ApiError::Unauthorized("Missing session cookie".into()))? // Ou un type d'erreur 401/403
        .value()
        .to_string();

    let rp_info = webauthn_rp_info_from_webapp_url(&webapp_url);

    let output = state
        .service
        .webauthn_public_key_authenticate(
            identity,
            WebAuthnPublicKeyAuthenticateInput {
                realm_name: realm_name.clone(),
                session_code,
                webapp_base_url: webapp_url.clone(),
                rp_info,
                credential: payload.0,
            },
        )
        .await
        .map_err(webauthn_auth_error)?;

    let is_secure = base_url.starts_with("https");
    let mut headers = sso_cookie::headers(output.sso_session.clone(), is_secure)?;
    if let Some(session) = &output.sso_session {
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
        headers,
        Response::OK(AuthenticationAttemptResponse {
            login_url: output.login_url,
        }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locked_account_matches_webauthn_challenge_failed() {
        assert_eq!(
            webauthn_auth_error(CoreError::AccountLocked),
            webauthn_auth_error(CoreError::WebAuthnChallengeFailed)
        );
    }
}
