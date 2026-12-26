//! `SeaORM` Entity, hand-maintained (SeaORM 2 compact_model transitional format)

use sea_orm::entity::prelude::*;

#[sea_orm::compact_model]
#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "realms")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    #[sea_orm(column_type = "String(StringLen::N(255))", unique)]
    pub name: String,
    pub created_at: DateTime,
    pub updated_at: DateTime,
    #[sea_orm(column_type = "String(StringLen::N(255))")]
    pub display_name: Option<String>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(has_many = "super::access_tokens::Entity")]
    AccessTokens,
    #[sea_orm(has_many = "super::auth_sessions::Entity")]
    AuthSessions,
    #[sea_orm(has_many = "super::broker_auth_sessions::Entity")]
    BrokerAuthSessions,
    #[sea_orm(has_many = "super::client_scopes::Entity")]
    ClientScopes,
    #[sea_orm(has_many = "super::clients::Entity")]
    Clients,
    #[sea_orm(has_many = "super::compass_flows::Entity")]
    CompassFlows,
    #[sea_orm(has_many = "super::device_auth_sessions::Entity")]
    DeviceAuthSessions,
    #[sea_orm(has_many = "super::email_templates::Entity")]
    EmailTemplates,
    #[sea_orm(has_many = "super::email_verification_tokens::Entity")]
    EmailVerificationTokens,
    #[sea_orm(has_many = "super::identity_providers::Entity")]
    IdentityProviders,
    #[sea_orm(has_many = "super::client_saml_configs::Entity")]
    ClientSamlConfigs,
    #[sea_orm(has_many = "super::jwt_keys::Entity")]
    JwtKeys,
    #[sea_orm(has_many = "super::jwt_keys_superseded::Entity")]
    JwtKeysSuperseded,
    #[sea_orm(has_many = "super::magic_links::Entity")]
    MagicLinks,
    #[sea_orm(has_many = "super::organizations::Entity")]
    Organizations,
    #[sea_orm(has_one = "super::password_policy::Entity")]
    PasswordPolicy,
    #[sea_orm(has_many = "super::password_reset_tokens::Entity")]
    PasswordResetTokens,
    #[sea_orm(has_one = "super::portal_layouts::Entity")]
    PortalLayouts,
    #[sea_orm(has_many = "super::portal_themes::Entity")]
    PortalThemes,
    #[sea_orm(has_many = "super::realm_maintenance_whitelist::Entity")]
    RealmMaintenanceWhitelist,
    #[sea_orm(has_many = "super::realm_settings::Entity")]
    RealmSettings,
    #[sea_orm(has_many = "super::roles::Entity")]
    Roles,
    #[sea_orm(has_many = "super::security_events::Entity")]
    SecurityEvents,
    #[sea_orm(has_one = "super::smtp_configs::Entity")]
    SmtpConfigs,
    #[sea_orm(has_many = "super::user_attributes::Entity")]
    UserAttributes,
    #[sea_orm(has_many = "super::user_federation_providers::Entity")]
    UserFederationProviders,
    #[sea_orm(has_many = "super::user_sessions::Entity")]
    UserSessions,
    #[sea_orm(has_many = "super::users::Entity")]
    Users,
    #[sea_orm(has_many = "super::webhooks::Entity")]
    Webhooks,
}

impl Related<super::access_tokens::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::AccessTokens.def()
    }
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

impl Related<super::client_scopes::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::ClientScopes.def()
    }
}

impl Related<super::clients::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Clients.def()
    }
}

impl Related<super::compass_flows::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::CompassFlows.def()
    }
}

impl Related<super::device_auth_sessions::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::DeviceAuthSessions.def()
    }
}

impl Related<super::email_templates::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::EmailTemplates.def()
    }
}

impl Related<super::email_verification_tokens::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::EmailVerificationTokens.def()
    }
}

impl Related<super::identity_providers::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::IdentityProviders.def()
    }
}

impl Related<super::client_saml_configs::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::ClientSamlConfigs.def()
    }
}

impl Related<super::jwt_keys_superseded::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::JwtKeysSuperseded.def()
    }
}

impl Related<super::jwt_keys::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::JwtKeys.def()
    }
}

impl Related<super::magic_links::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::MagicLinks.def()
    }
}

impl Related<super::organizations::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Organizations.def()
    }
}

impl Related<super::password_policy::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::PasswordPolicy.def()
    }
}

impl Related<super::password_reset_tokens::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::PasswordResetTokens.def()
    }
}

impl Related<super::portal_layouts::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::PortalLayouts.def()
    }
}

impl Related<super::portal_themes::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::PortalThemes.def()
    }
}

impl Related<super::realm_maintenance_whitelist::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::RealmMaintenanceWhitelist.def()
    }
}

impl Related<super::realm_settings::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::RealmSettings.def()
    }
}

impl Related<super::roles::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Roles.def()
    }
}

impl Related<super::security_events::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::SecurityEvents.def()
    }
}

impl Related<super::smtp_configs::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::SmtpConfigs.def()
    }
}

impl Related<super::user_attributes::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::UserAttributes.def()
    }
}

impl Related<super::user_federation_providers::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::UserFederationProviders.def()
    }
}

impl Related<super::user_sessions::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::UserSessions.def()
    }
}

impl Related<super::users::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Users.def()
    }
}

impl Related<super::webhooks::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Webhooks.def()
    }
}

impl ActiveModelBehavior for ActiveModel {}
