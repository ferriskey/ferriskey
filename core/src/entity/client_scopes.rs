//! `SeaORM` Entity, hand-maintained (SeaORM 2 compact_model transitional format)

use sea_orm::entity::prelude::*;

#[sea_orm::compact_model]
#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "client_scopes")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    #[sea_orm(unique_key = "unique_client_scope_name_per_realm")]
    pub realm_id: Uuid,
    #[sea_orm(
        column_type = "String(StringLen::N(255))",
        unique_key = "unique_client_scope_name_per_realm"
    )]
    pub name: String,
    #[sea_orm(column_type = "Text", nullable)]
    pub description: Option<String>,
    #[sea_orm(column_type = "String(StringLen::N(255))")]
    pub protocol: String,
    pub created_at: DateTime,
    pub updated_at: DateTime,
    #[sea_orm(column_type = "String(StringLen::N(255))")]
    pub default_scope_type: String,
    pub dynamic_registration_allowed: bool,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(has_many = "super::client_scope_attributes::Entity")]
    ClientScopeAttributes,
    #[sea_orm(has_many = "super::client_scope_mappings::Entity")]
    ClientScopeMappings,
    #[sea_orm(has_many = "super::client_scope_protocol_mappers::Entity")]
    ClientScopeProtocolMappers,
    #[sea_orm(
        belongs_to = "super::realms::Entity",
        from = "Column::RealmId",
        to = "super::realms::Column::Id"
    )]
    Realms,
}

impl Related<super::client_scope_attributes::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::ClientScopeAttributes.def()
    }
}

impl Related<super::client_scope_mappings::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::ClientScopeMappings.def()
    }
}

impl Related<super::client_scope_protocol_mappers::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::ClientScopeProtocolMappers.def()
    }
}

impl Related<super::realms::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Realms.def()
    }
}

impl Related<super::clients::Entity> for Entity {
    fn to() -> RelationDef {
        super::client_scope_mappings::Relation::Clients.def()
    }
    fn via() -> Option<RelationDef> {
        Some(
            super::client_scope_mappings::Relation::ClientScopes
                .def()
                .rev(),
        )
    }
}

impl ActiveModelBehavior for ActiveModel {}
