use axum::{
    extract::{Path, Query, State},
    http::{
        StatusCode,
        header::{LOCATION, SET_COOKIE},
    },
    response::IntoResponse,
};

use axum_cookie::CookieManager;
use uuid::Uuid;

use ferriskey_core::domain::abyss::identity_provider::broker::{BrokerLoginInput, BrokerService};

use ferriskey_api_core::url::RequestOrigin;
use ferriskey_api_core::{
    api_entities::api_error::{ApiError, ApiErrorResponse},
    app_state::AppState,
};

use super::super::validators::BrokerLoginRequest;
use crate::browser_binding;

/// Initiates SSO login via an external identity provider
///
/// This endpoint validates the request, looks up the identity provider,
/// creates a broker session, and redirects the user to the IdP's authorization URL.
#[utoipa::path(
    get,
    path = "/broker/{alias}/login",
    tag = "broker",
    summary = "Initiate SSO login via identity provider",
    description = "Redirects the user to the external identity provider for authentication",
    params(
        ("realm_name" = String, Path, description = "Realm name"),
        ("alias" = String, Path, description = "Identity provider alias"),
        BrokerLoginRequest
    ),
    responses(
        (status = 302, description = "Redirect to identity provider authorization URL"),
        (status = 400, description = "Bad request - invalid parameters", body = ApiErrorResponse),
        (status = 404, description = "Identity provider not found", body = ApiErrorResponse),
        (status = 500, description = "Internal server error", body = ApiErrorResponse),
    )
)]
pub async fn broker_login(
    Path((realm_name, alias)): Path<(String, String)>,
    State(state): State<AppState>,
    RequestOrigin(base_url): RequestOrigin,
    cookie: CookieManager,
    Query(params): Query<BrokerLoginRequest>,
) -> Result<impl IntoResponse, ApiError> {
    let cookie_session_id = cookie
        .get("FERRISKEY_SESSION")
        .and_then(|cookie| Uuid::parse_str(cookie.value()).ok());
    let is_secure = base_url.starts_with("https://");
    let root_path = &state.args.server.root_path;
    let base_url = format!("{base_url}{root_path}");
    let result = state
        .service
        .initiate_login(BrokerLoginInput {
            realm_name: realm_name.clone(),
            alias,
            client_id: params.client_id,
            redirect_uri: params.redirect_uri,
            response_type: params.response_type,
            scope: params.scope,
            state: params.state,
            nonce: params.nonce,
            code_challenge: params.code_challenge,
            code_challenge_method: params.code_challenge_method,
            cookie_session_id,
            base_url,
        })
        .await?;

    let binding =
        browser_binding::set(result.broker_session_id, root_path, &realm_name, is_secure)?;

    Ok((
        StatusCode::FOUND,
        [(SET_COOKIE, binding)],
        [(LOCATION, result.authorization_url)],
    ))
}
