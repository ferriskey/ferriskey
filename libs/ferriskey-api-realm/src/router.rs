use super::handlers::create_realm::{__path_create_realm, create_realm};
use super::handlers::delete_realm::{__path_delete_realm, delete_realm};
use super::handlers::delete_smtp_config::{__path_delete_smtp_config, delete_smtp_config};
use super::handlers::get_login_realm_settings::{
    __path_get_login_realm_settings_handler, get_login_realm_settings_handler,
};
use super::handlers::get_password_policy::{__path_get_password_policy, get_password_policy};
use super::handlers::get_public_password_policy::{
    __path_get_public_password_policy, get_public_password_policy,
};
use super::handlers::get_realm::{__path_get_realm, get_realm};
use super::handlers::get_smtp_config::{__path_get_smtp_config, get_smtp_config};
use super::handlers::get_user_realm_settings::get_user_realm_settings;
use super::handlers::get_user_realms::{__path_get_user_realms, get_user_realms};
use super::handlers::realm_transfer::{
    __path_export_realm, __path_import_realm, export_realm, import_realm,
};
use super::handlers::resource_owners::{
    __path_get_resource_owners, __path_replace_resource_owners, get_resource_owners,
    replace_resource_owners,
};
use super::handlers::signing_keys::{
    __path_list_signing_keys, __path_revoke_signing_key, __path_rotate_signing_key,
    list_signing_keys, revoke_signing_key, rotate_signing_key,
};
use super::handlers::trust_anchors::{
    __path_create_trust_anchor, __path_delete_trust_anchor, __path_get_trust_anchor,
    __path_list_trust_anchors, __path_update_trust_anchor, create_trust_anchor,
    delete_trust_anchor, get_trust_anchor, list_trust_anchors, update_trust_anchor,
};
use super::handlers::update_password_policy::{
    __path_update_password_policy, update_password_policy,
};
use super::handlers::update_realm::{__path_update_realm, update_realm};
use super::handlers::update_realm_setting::{__path_update_realm_setting, update_realm_setting};
use super::handlers::upsert_smtp_config::{__path_upsert_smtp_config, upsert_smtp_config};
use axum::extract::Path;
use axum::routing::{delete, get, post, put};
use axum::{Router, middleware};
use ferriskey_api_core::app_state::AppState;
use ferriskey_api_core::auth::auth;
use utoipa::OpenApi;

const IMPORT_SEGMENT: &str = "import";

fn realm_named_import() -> Path<String> {
    Path(IMPORT_SEGMENT.to_owned())
}

#[derive(OpenApi)]
#[openapi(paths(
    get_realm,
    create_realm,
    update_realm,
    delete_realm,
    update_realm_setting,
    get_resource_owners,
    replace_resource_owners,
    get_user_realms,
    get_login_realm_settings_handler,
    get_smtp_config,
    upsert_smtp_config,
    delete_smtp_config,
    get_password_policy,
    update_password_policy,
    get_public_password_policy,
    list_signing_keys,
    rotate_signing_key,
    revoke_signing_key,
    list_trust_anchors,
    create_trust_anchor,
    get_trust_anchor,
    delete_trust_anchor,
    update_trust_anchor,
    export_realm,
    import_realm,
))]
pub struct RealmApiDoc;

pub fn realm_routes(state: AppState) -> Router<AppState> {
    Router::new()
        .route(
            &format!(
                "{}/realms/{{realm_name}}/users/@me/realms",
                state.args.server.root_path
            ),
            get(get_user_realms),
        )
        .route(
            &format!(
                "{}/realms/{{realm_name}}/users/@me/realms/settings",
                state.args.server.root_path
            ),
            get(get_user_realm_settings),
        )
        .route(
            &format!("{}/realms/{{realm_name}}", state.args.server.root_path),
            get(get_realm),
        )
        .route(
            &format!("{}/realms", state.args.server.root_path),
            post(create_realm),
        )
        .route(
            &format!("{}/realms/{{realm_name}}", state.args.server.root_path),
            put(update_realm),
        )
        .route(
            &format!("{}/realms/{{realm_name}}", state.args.server.root_path),
            delete(delete_realm),
        )
        .route(
            &format!(
                "{}/realms/{{realm_name}}/settings",
                state.args.server.root_path
            ),
            put(update_realm_setting),
        )
        .route(
            &format!(
                "{}/realms/{{realm_name}}/resource-owners",
                state.args.server.root_path
            ),
            get(get_resource_owners).put(replace_resource_owners),
        )
        .route(
            &format!(
                "{}/realms/{{realm_name}}/smtp-config",
                state.args.server.root_path
            ),
            get(get_smtp_config)
                .put(upsert_smtp_config)
                .delete(delete_smtp_config),
        )
        .route(
            &format!(
                "{}/realms/{{realm_name}}/password-policy",
                state.args.server.root_path
            ),
            get(get_password_policy).put(update_password_policy),
        )
        .route(
            &format!("{}/realms/{{realm_name}}/keys", state.args.server.root_path),
            get(list_signing_keys),
        )
        .route(
            &format!(
                "{}/realms/{{realm_name}}/keys/rotate",
                state.args.server.root_path
            ),
            post(rotate_signing_key),
        )
        .route(
            &format!(
                "{}/realms/{{realm_name}}/keys/{{kid}}/revoke",
                state.args.server.root_path
            ),
            post(revoke_signing_key),
        )
        .route(
            &format!(
                "{}/realms/{{realm_name}}/trust-anchors",
                state.args.server.root_path
            ),
            get(list_trust_anchors).post(create_trust_anchor),
        )
        .route(
            &format!(
                "{}/realms/{{realm_name}}/trust-anchors/{{id}}",
                state.args.server.root_path
            ),
            get(get_trust_anchor)
                .put(update_trust_anchor)
                .delete(delete_trust_anchor),
        )
        .route(
            &format!(
                "{}/realms/{{realm_name}}/export",
                state.args.server.root_path
            ),
            post(export_realm),
        )
        .route(
            &format!("{}/realms/{IMPORT_SEGMENT}", state.args.server.root_path),
            post(import_realm)
                .get(|state, identity| get_realm(realm_named_import(), state, identity))
                .put(|state, identity, payload| {
                    update_realm(realm_named_import(), state, identity, payload)
                })
                .delete(|state, identity| delete_realm(realm_named_import(), state, identity)),
        )
        .layer(middleware::from_fn_with_state(state.clone(), auth))
        .route(
            &format!(
                "{}/realms/{{realm_name}}/login-settings",
                state.args.server.root_path
            ),
            get(get_login_realm_settings_handler),
        )
        .route(
            &format!(
                "{}/realms/{{realm_name}}/password-policy/public",
                state.args.server.root_path
            ),
            get(get_public_password_policy),
        )
}
