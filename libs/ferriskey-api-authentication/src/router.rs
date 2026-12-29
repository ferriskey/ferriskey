use axum::{
    Router, middleware,
    routing::{delete, get, post},
};

use utoipa::OpenApi;

use ferriskey_api_consent::handlers::get_consent::{__path_get_consent, get_consent};
use ferriskey_api_consent::handlers::post_consent::{__path_post_consent, post_consent};

use super::handlers::{
    accounts::{
        __path_list_accounts, __path_remove_account, __path_select_account, list_accounts,
        remove_account, select_account,
    },
    auth::{__path_auth_handler, auth_handler},
    authentificate::{__path_authenticate, authenticate},
    authorization_server_metadata::{
        __path_get_authorization_server_metadata, get_authorization_server_metadata,
    },
    device_authorization::{__path_device_authorization, device_authorization},
    device_verify::{
        __path_device_preview, __path_device_verification_page, __path_device_verify,
        device_preview, device_verification_page, device_verify,
    },
    get_certs::{__path_get_certs, __path_get_jwks_json, get_certs, get_jwks_json},
    identify::{__path_identify, identify},
    introspect::{__path_introspect_token, introspect_token},
    logout::{__path_logout_get, __path_logout_post, logout_get, logout_post},
    openid_configuration::{__path_get_openid_configuration, get_openid_configuration},
    pushed_authorization::{
        __path_push_authorization_request, PUSHED_AUTHORIZATION_REQUEST_PATH,
        push_authorization_request,
    },
    registration::{__path_registration_handler, registration_handler},
    resend_verification_email::{
        __path_resend_verification_email_handler, resend_verification_email_handler,
    },
    revoke::{__path_revoke_token, revoke_token},
    token::{__path_exchange_token, exchange_token},
    userinfo::{__path_get_userinfo, get_userinfo},
    verify_email::{__path_verify_email_handler, verify_email_handler},
};
use ferriskey_core::domain::authentication::value_objects::CodeChallengeMethod;

use ferriskey_api_core::{app_state::AppState, auth::auth_any_client};

#[derive(OpenApi)]
#[openapi(
    paths(
        exchange_token,
        introspect_token,
        authenticate,
        identify,
        device_authorization,
        device_preview,
        device_verification_page,
        device_verify,
        get_certs,
        get_jwks_json,
        auth_handler,
        list_accounts,
        select_account,
        remove_account,
        push_authorization_request,
        get_consent,
        post_consent,
        logout_get,
        logout_post,
        revoke_token,
        get_openid_configuration,
        get_authorization_server_metadata,
        registration_handler,
        verify_email_handler,
        resend_verification_email_handler,
        get_userinfo,
    ),
    // `CodeChallengeMethod` is only reached through the `AuthRequest` query-params
    // struct (`IntoParams`), which utoipa does not walk for component schemas — so the
    // generated `$ref` would otherwise dangle and break OpenAPI clients. Register it
    // explicitly here.
    components(schemas(CodeChallengeMethod))
)]
pub struct AuthenticationApiDoc;

pub fn authentication_routes(state: AppState, root_path: &str) -> Router<AppState> {
    Router::new()
        .route(
            &format!("{root_path}/realms/{{realm_name}}/protocol/openid-connect/userinfo"),
            get(get_userinfo),
        )
        .route(
            &format!("{root_path}/realms/{{realm_name}}/protocol/openid-connect/userinfo"),
            post(get_userinfo),
        )
        .layer(middleware::from_fn_with_state(
            state.clone(),
            auth_any_client,
        ))
        .route(
            &format!("{root_path}/realms/{{realm_name}}/protocol/openid-connect/token"),
            post(exchange_token),
        )
        .route(
            &format!("{root_path}/realms/{{realm_name}}/protocol/openid-connect/auth/device"),
            post(device_authorization),
        )
        .route(
            &format!("{root_path}/realms/{{realm_name}}/device"),
            get(device_verification_page),
        )
        .route(
            &format!("{root_path}/realms/{{realm_name}}/device/preview"),
            get(device_preview),
        )
        .route(
            &format!("{root_path}/realms/{{realm_name}}/device/verify"),
            post(device_verify),
        )
        .route(
            &format!("{root_path}/realms/{{realm_name}}/protocol/openid-connect/token/introspect"),
            post(introspect_token),
        )
        .route(
            &format!("{root_path}/realms/{{realm_name}}/protocol/openid-connect/revoke"),
            post(revoke_token),
        )
        .route(
            &format!("{root_path}/realms/{{realm_name}}/protocol/openid-connect/logout"),
            get(logout_get),
        )
        .route(
            &format!("{root_path}/realms/{{realm_name}}/protocol/openid-connect/logout"),
            post(logout_post),
        )
        .route(
            &format!("{root_path}/realms/{{realm_name}}/protocol/openid-connect/auth"),
            get(auth_handler),
        )
        .route(
            &format!("{root_path}/realms/{{realm_name}}{PUSHED_AUTHORIZATION_REQUEST_PATH}"),
            post(push_authorization_request),
        )
        .route(
            &format!("{root_path}/realms/{{realm_name}}/auth/consent"),
            get(get_consent).post(post_consent),
        )
        .route(
            &format!("{root_path}/realms/{{realm_name}}/protocol/openid-connect/registrations"),
            post(registration_handler),
        )
        .route(
            &format!("{root_path}/realms/{{realm_name}}/login-actions/authenticate"),
            post(authenticate),
        )
        .route(
            &format!("{root_path}/realms/{{realm_name}}/login-actions/identify"),
            post(identify),
        )
        .route(
            &format!("{root_path}/realms/{{realm_name}}/login-actions/accounts"),
            get(list_accounts),
        )
        .route(
            &format!("{root_path}/realms/{{realm_name}}/login-actions/accounts/select"),
            post(select_account),
        )
        .route(
            &format!("{root_path}/realms/{{realm_name}}/login-actions/accounts/{{session_id}}"),
            delete(remove_account),
        )
        .route(
            &format!("{root_path}/realms/{{realm_name}}/login-actions/verify-email"),
            post(verify_email_handler),
        )
        .route(
            &format!("{root_path}/realms/{{realm_name}}/login-actions/resend-verification-email"),
            post(resend_verification_email_handler),
        )
        .route(
            &format!("{root_path}/realms/{{realm_name}}/protocol/openid-connect/certs"),
            get(get_certs),
        )
        .route(
            &format!("{root_path}/realms/{{realm_name}}/protocol/openid-connect/jwks.json"),
            get(get_jwks_json),
        )
        .route(
            &format!("{root_path}/realms/{{realm_name}}/protocol/openid-connect/jwks"),
            get(get_jwks_json),
        )
        .route(
            &format!("{root_path}/realms/{{realm_name}}/.well-known/openid-configuration"),
            get(get_openid_configuration),
        )
        .route(
            &format!("{root_path}/.well-known/oauth-authorization-server/realms/{{realm_name}}"),
            get(get_authorization_server_metadata),
        )
        .merge(strict_metadata_route(root_path))
}

fn strict_metadata_route(root_path: &str) -> Router<AppState> {
    if root_path.is_empty() || root_path == "/" {
        return Router::new();
    }

    Router::new().route(
        &format!("/.well-known/oauth-authorization-server{root_path}/realms/{{realm_name}}"),
        get(get_authorization_server_metadata),
    )
}
