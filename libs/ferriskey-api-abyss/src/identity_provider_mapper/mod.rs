use axum::{
    Router,
    routing::{get, post},
};

use crate::identity_provider_mapper::handlers::{
    create_identity_provider_mapper::create_identity_provider_mapper,
    delete_identity_provider_mapper::delete_identity_provider_mapper,
    get_identity_provider_mapper::get_identity_provider_mapper,
    list_identity_provider_mapper_types::list_identity_provider_mapper_types,
    list_identity_provider_mappers::list_identity_provider_mappers,
    update_identity_provider_mapper::update_identity_provider_mapper,
};
use ferriskey_api_core::app_state::AppState;

pub mod dto;
pub mod handlers;

pub fn identity_provider_mapper_routes(state: AppState) -> Router<AppState> {
    let root_path = format!(
        "{}/realms/{{realm_name}}/identity-providers",
        state.args.server.root_path
    );
    let collection = format!("{root_path}/{{id}}/mappers");

    Router::new()
        .route(
            &format!(
                "{}/realms/{{realm_name}}/identity-provider-mapper-types",
                state.args.server.root_path
            ),
            get(list_identity_provider_mapper_types),
        )
        .route(
            &collection,
            post(create_identity_provider_mapper).get(list_identity_provider_mappers),
        )
        .route(
            &format!("{collection}/{{mapper_id}}"),
            get(get_identity_provider_mapper)
                .put(update_identity_provider_mapper)
                .delete(delete_identity_provider_mapper),
        )
}
