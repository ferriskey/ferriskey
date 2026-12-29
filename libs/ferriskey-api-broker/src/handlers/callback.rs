use axum::{
    extract::{Path, Query, State},
    http::{
        HeaderMap, HeaderValue, StatusCode,
        header::{LOCATION, SET_COOKIE},
    },
    response::IntoResponse,
};
use axum_cookie::CookieManager;

use ferriskey_core::domain::abyss::identity_provider::broker::{
    BrokerCallbackInput, BrokerService,
};
use ferriskey_core::domain::common::entities::app_errors::CoreError;

use ferriskey_api_core::device_cookie::{attach_login, device_token};
use ferriskey_api_core::login_step::login_action_cookie;
use ferriskey_api_core::request_context::RequestContext;
use ferriskey_api_core::sso_cookie;
use ferriskey_api_core::url::{RequestOrigin, WebappUrl};
use ferriskey_api_core::{
    api_entities::api_error::{ApiError, ApiErrorResponse},
    app_state::AppState,
};

use super::super::validators::BrokerCallbackQuery;
use crate::browser_binding;

/// Handles the callback from the external identity provider
///
/// This endpoint validates the state parameter, exchanges the authorization code
/// for tokens, finds or creates the user, and redirects back to the client
/// with an authorization code.
#[utoipa::path(
    post,
    path = "/broker/{alias}/endpoint",
    tag = "broker",
    summary = "Handle SSO callback from identity provider",
    description = "Processes the IdP callback, exchanges code for tokens, and redirects to client",
    params(
        ("realm_name" = String, Path, description = "Realm name"),
        ("alias" = String, Path, description = "Identity provider alias"),
        BrokerCallbackQuery
    ),
    responses(
        (status = 302, description = "Redirect to client with authorization code"),
        (status = 400, description = "Bad request - invalid state or expired session", body = ApiErrorResponse),
        (status = 401, description = "Authentication failed at identity provider", body = ApiErrorResponse),
        (status = 502, description = "Error communicating with identity provider", body = ApiErrorResponse),
    )
)]
pub async fn broker_callback(
    Path((realm_name, alias)): Path<(String, String)>,
    State(state): State<AppState>,
    RequestOrigin(base_url): RequestOrigin,
    WebappUrl(webapp_url): WebappUrl,
    context: RequestContext,
    cookie: CookieManager,
    Query(params): Query<BrokerCallbackQuery>,
) -> Result<impl IntoResponse, ApiError> {
    let root_scoped_base_url = format!("{base_url}{}", state.args.server.root_path);
    let result = match state
        .service
        .handle_callback(BrokerCallbackInput {
            realm_name: realm_name.clone(),
            alias,
            code: params.code,
            state: params.state,
            error: params.error,
            error_description: params.error_description,
            base_url: root_scoped_base_url.clone(),
            webapp_base_url: webapp_url.clone(),
            ip_address: context.ip_address,
            user_agent: context.user_agent,
            trace_id: context.trace_id,
            initiated_session_id: browser_binding::initiated_session(&cookie),
        })
        .await
    {
        Ok(result) => result,
        Err(CoreError::UserDisabled) => {
            let frontend_origin = if state.args.webapp_url_from_request {
                webapp_url
            } else {
                state
                    .args
                    .server
                    .allowed_origins
                    .first()
                    .map(|s| s.trim_end_matches('/').to_string())
                    .unwrap_or_else(|| base_url.clone())
            };

            let login_url = format!(
                "{frontend_origin}/realms/{realm_name}/authentication/login?login_error=User+account+is+disabled"
            );
            return Ok((StatusCode::FOUND, [(LOCATION, login_url)]).into_response());
        }
        Err(e) => return Err(e.into()),
    };

    let is_secure = base_url.starts_with("https://");
    let mut headers = HeaderMap::new();

    if let Some(session) = result.sso_session {
        attach_login(
            &state,
            &realm_name,
            device_token(&cookie),
            &session.cookie,
            is_secure,
            &mut headers,
        )
        .await;
        headers.append(
            SET_COOKIE,
            sso_cookie::set(session.cookie, session.max_age_secs, is_secure)?,
        );
    }

    if let Some(token) = result.login_action_token {
        headers.append(
            SET_COOKIE,
            login_action_cookie(token, &state.args.server.root_path, &realm_name, is_secure)?,
        );
    }

    if let Some(session_id) = result.browser_session_id {
        let secure = if is_secure { "; Secure" } else { "" };
        let cookie =
            format!("FERRISKEY_SESSION={session_id}; Path=/; HttpOnly; SameSite=Lax{secure}");
        if let Ok(value) = HeaderValue::from_str(&cookie) {
            headers.append(SET_COOKIE, value);
        }
    }

    Ok((
        StatusCode::FOUND,
        headers,
        [(LOCATION, result.redirect_url)],
    )
        .into_response())
}
