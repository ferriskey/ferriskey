use utoipa::OpenApi;

pub mod federation;
pub mod identity_provider;
pub mod identity_provider_link;
pub mod identity_provider_mapper;
pub mod routes;

#[derive(OpenApi)]
#[openapi(
    paths(
        federation::handlers::create_provider::create_provider,
        federation::handlers::list_providers::list_providers,
        federation::handlers::get_provider::get_provider,
        federation::handlers::update_provider::update_provider,
        federation::handlers::delete_provider::delete_provider,
        federation::handlers::test_connection::test_connection,
        federation::handlers::sync_users::sync_users,

        identity_provider::handlers::create_identity_provider::create_identity_provider,
        identity_provider::handlers::list_identity_providers::list_identity_providers,
        identity_provider::handlers::get_identity_provider::get_identity_provider,
        identity_provider::handlers::update_identity_provider::update_identity_provider,
        identity_provider::handlers::delete_identity_provider::delete_identity_provider,

        identity_provider_mapper::handlers::create_identity_provider_mapper::create_identity_provider_mapper,
        identity_provider_mapper::handlers::list_identity_provider_mappers::list_identity_provider_mappers,
        identity_provider_mapper::handlers::list_identity_provider_mapper_types::list_identity_provider_mapper_types,
        identity_provider_mapper::handlers::get_identity_provider_mapper::get_identity_provider_mapper,
        identity_provider_mapper::handlers::update_identity_provider_mapper::update_identity_provider_mapper,
        identity_provider_mapper::handlers::delete_identity_provider_mapper::delete_identity_provider_mapper,

        identity_provider_link::handlers::list_identity_provider_links::list_identity_provider_links,
        identity_provider_link::handlers::delete_identity_provider_link::delete_identity_provider_link,
    ),
    components(
        schemas(
            federation::dto::CreateProviderRequest,
            federation::dto::UpdateProviderRequest,
            federation::dto::ProviderResponse,
            identity_provider_mapper::dto::IdentityProviderMapperValidator,
            identity_provider_mapper::dto::IdentityProviderMapperResponse,
            identity_provider_mapper::dto::IdentityProviderMappersResponse,
            identity_provider_mapper::dto::DeleteIdentityProviderMapperResponse,
            identity_provider_mapper::dto::MapperTypesResponse,
            identity_provider_mapper::dto::MapperTypeDescriptor,
            identity_provider_mapper::dto::MapperFieldDescriptor,
            identity_provider_mapper::dto::MapperFieldKind,
            identity_provider_mapper::dto::MapperSyncMode,
            identity_provider_link::dto::IdentityProviderLinkResponse,
            identity_provider_link::dto::IdentityProviderLinksResponse,
            identity_provider_link::dto::DeleteIdentityProviderLinkResponse,
        )
    ),
    tags(
        (name = "federation", description = "User Federation management (LDAP, Kerberos, etc.)")
    )
)]
pub struct AbyssApiDoc;
