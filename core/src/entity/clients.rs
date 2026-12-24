//! `SeaORM` Entity, hand-maintained (SeaORM 2 compact_model transitional format)

use sea_orm::entity::prelude::*;

#[sea_orm::compact_model]
#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "clients")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    #[sea_orm(unique_key = "unique_client_id_per_realm_id")]
    pub realm_id: Uuid,
    #[sea_orm(column_type = "String(StringLen::N(255))")]
    pub name: String,
    #[sea_orm(
        column_type = "String(StringLen::N(255))",
        unique_key = "unique_client_id_per_realm_id"
    )]
    pub client_id: String,
    #[sea_orm(column_type = "String(StringLen::N(255))")]
    pub secret: Option<String>,
    pub enabled: bool,
    #[sea_orm(column_type = "String(StringLen::N(255))")]
    pub protocol: String,
    pub public_client: bool,
    pub service_account_enabled: bool,
    #[sea_orm(column_type = "String(StringLen::N(255))")]
    pub client_type: String,
    pub created_at: DateTime,
    pub updated_at: DateTime,
    pub direct_access_grants_enabled: Option<bool>,
    pub access_token_lifetime_secs: Option<i32>,
    pub refresh_token_lifetime_secs: Option<i32>,
    pub id_token_lifetime_secs: Option<i32>,
    pub temporary_token_lifetime_secs: Option<i32>,
    pub maintenance_enabled: Option<bool>,
    #[sea_orm(column_type = "Text", nullable)]
    pub maintenance_reason: Option<String>,
    #[sea_orm(column_type = "String(StringLen::N(50))")]
    pub maintenance_session_strategy: Option<String>,
    pub oauth_device_code_grant_enabled: Option<bool>,
    pub require_pkce: Option<bool>,
    pub token_exchange_enabled: bool,
    #[sea_orm(column_type = "Text", nullable)]
    pub backchannel_logout_uri: Option<String>,
    pub backchannel_logout_session_required: bool,
    pub consent_required: bool,
    #[sea_orm(column_type = "String(StringLen::N(32))")]
    pub registration_source: String,
    #[sea_orm(column_type = "Text")]
    pub token_endpoint_auth_method: String,
    #[sea_orm(column_type = "JsonBinary", nullable)]
    pub jwks: Option<Json>,
    #[sea_orm(column_type = "Text", nullable)]
    pub jwks_uri: Option<String>,
    pub require_pushed_authorization_requests: bool,
    #[sea_orm(column_type = "Text", nullable)]
    pub previous_secret: Option<String>,
    pub previous_secret_expires_at: Option<DateTime>,
    #[sea_orm(column_type = "Text", nullable)]
    pub certificate_subject_kind: Option<String>,
    #[sea_orm(column_type = "Text", nullable)]
    pub certificate_subject_value: Option<String>,
    pub tls_client_certificate_bound_access_tokens: bool,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(has_many = "super::auth_sessions::Entity")]
    AuthSessions,
    #[sea_orm(has_many = "super::broker_auth_sessions::Entity")]
    BrokerAuthSessions,
    #[sea_orm(has_many = "super::client_maintenance_whitelist::Entity")]
    ClientMaintenanceWhitelist,
    #[sea_orm(has_many = "super::client_scope_mappings::Entity")]
    ClientScopeMappings,
    #[sea_orm(has_many = "super::client_saml_attribute_mappers::Entity")]
    ClientSamlAttributeMappers,
    #[sea_orm(has_one = "super::client_saml_configs::Entity")]
    ClientSamlConfigs,
    #[sea_orm(has_many = "super::client_web_origins::Entity")]
    ClientWebOrigins,
    #[sea_orm(has_many = "super::device_auth_sessions::Entity")]
    DeviceAuthSessions,
    #[sea_orm(has_many = "super::post_logout_redirect_uris::Entity")]
    PostLogoutRedirectUris,
    #[sea_orm(
        belongs_to = "super::realms::Entity",
        from = "Column::RealmId",
        to = "super::realms::Column::Id"
    )]
    Realms,
    #[sea_orm(has_many = "super::redirect_uris::Entity")]
    RedirectUris,
    #[sea_orm(has_many = "super::roles::Entity")]
    Roles,
    #[sea_orm(has_one = "super::users::Entity")]
    Users,
}

impl Related<super::auth_sessions::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::AuthSessions.def()
    }
}

impl Related<super::broker_auth_sessions::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::BrokerAuthSessions.def()
    }
}

impl Related<super::client_maintenance_whitelist::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::ClientMaintenanceWhitelist.def()
    }
}

impl Related<super::client_scope_mappings::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::ClientScopeMappings.def()
    }
}

impl Related<super::client_saml_attribute_mappers::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::ClientSamlAttributeMappers.def()
    }
}

impl Related<super::client_saml_configs::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::ClientSamlConfigs.def()
    }
}

impl Related<super::client_web_origins::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::ClientWebOrigins.def()
    }
}

impl Related<super::device_auth_sessions::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::DeviceAuthSessions.def()
    }
}

impl Related<super::post_logout_redirect_uris::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::PostLogoutRedirectUris.def()
    }
}

impl Related<super::realms::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Realms.def()
    }
}

impl Related<super::redirect_uris::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::RedirectUris.def()
    }
}

impl Related<super::roles::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Roles.def()
    }
}

impl Related<super::users::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Users.def()
    }
}

impl Related<super::client_scopes::Entity> for Entity {
    fn to() -> RelationDef {
        super::client_scope_mappings::Relation::ClientScopes.def()
    }
    fn via() -> Option<RelationDef> {
        Some(super::client_scope_mappings::Relation::Clients.def().rev())
    }
}

impl ActiveModelBehavior for ActiveModel {}
