//! `SeaORM` Entity, hand-maintained (SeaORM 2 compact_model transitional format)

use sea_orm::entity::prelude::*;

#[sea_orm::compact_model]
#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "users")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub realm_id: Uuid,
    #[sea_orm(unique)]
    pub client_id: Option<Uuid>,
    #[sea_orm(column_type = "String(StringLen::N(255))")]
    pub username: String,
    #[sea_orm(column_type = "String(StringLen::N(255))")]
    pub firstname: Option<String>,
    #[sea_orm(column_type = "String(StringLen::N(255))")]
    pub lastname: Option<String>,
    #[sea_orm(column_type = "String(StringLen::N(255))")]
    pub email: Option<String>,
    pub email_verified: bool,
    pub enabled: bool,
    pub created_at: DateTime,
    pub updated_at: DateTime,
    pub failed_login_attempts: i32,
    pub locked_until: Option<DateTimeWithTimeZone>,
    #[sea_orm(column_type = "Text", nullable)]
    pub locale: Option<String>,
    pub federation_provider_id: Option<Uuid>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(has_many = "super::access_tokens::Entity")]
    AccessTokens,
    #[sea_orm(has_many = "super::account_elevations::Entity")]
    AccountElevations,
    #[sea_orm(has_many = "super::auth_sessions::Entity")]
    AuthSessions,
    #[sea_orm(has_many = "super::client_maintenance_whitelist::Entity")]
    ClientMaintenanceWhitelist,
    #[sea_orm(
        belongs_to = "super::clients::Entity",
        from = "Column::ClientId",
        to = "super::clients::Column::Id"
    )]
    Clients,
    #[sea_orm(has_many = "super::compass_flows::Entity")]
    CompassFlows,
    #[sea_orm(has_many = "super::consent_sessions::Entity")]
    ConsentSessions,
    #[sea_orm(has_many = "super::credentials::Entity")]
    Credentials,
    #[sea_orm(has_many = "super::device_auth_sessions::Entity")]
    DeviceAuthSessions,
    #[sea_orm(has_many = "super::email_verification_tokens::Entity")]
    EmailVerificationTokens,
    #[sea_orm(has_many = "super::identity_provider_links::Entity")]
    IdentityProviderLinks,
    #[sea_orm(has_many = "super::login_action_tokens::Entity")]
    LoginActionTokens,
    #[sea_orm(has_many = "super::magic_links::Entity")]
    MagicLinks,
    #[sea_orm(has_many = "super::organization_group_members::Entity")]
    OrganizationGroupMembers,
    #[sea_orm(has_many = "super::organization_members::Entity")]
    OrganizationMembers,
    #[sea_orm(has_many = "super::otp_enrollments::Entity")]
    OtpEnrollments,
    #[sea_orm(has_many = "super::passkey_registrations::Entity")]
    PasskeyRegistrations,
    #[sea_orm(has_many = "super::password_reset_tokens::Entity")]
    PasswordResetTokens,
    #[sea_orm(has_many = "super::realm_maintenance_whitelist::Entity")]
    RealmMaintenanceWhitelist,
    #[sea_orm(
        belongs_to = "super::realms::Entity",
        from = "Column::RealmId",
        to = "super::realms::Column::Id"
    )]
    Realms,
    #[sea_orm(has_many = "super::refresh_tokens::Entity")]
    RefreshTokens,
    #[sea_orm(has_many = "super::user_attributes::Entity")]
    UserAttributes,
    #[sea_orm(has_many = "super::user_federation_mappings::Entity")]
    UserFederationMappings,
    #[sea_orm(
        belongs_to = "super::user_federation_providers::Entity",
        from = "Column::FederationProviderId",
        to = "super::user_federation_providers::Column::Id"
    )]
    UserFederationProviders,
    #[sea_orm(has_many = "super::user_required_actions::Entity")]
    UserRequiredActions,
    #[sea_orm(has_many = "super::user_role::Entity")]
    UserRole,
    #[sea_orm(has_many = "super::user_sessions::Entity")]
    UserSessions,
}

impl Related<super::access_tokens::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::AccessTokens.def()
    }
}

impl Related<super::account_elevations::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::AccountElevations.def()
    }
}

impl Related<super::auth_sessions::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::AuthSessions.def()
    }
}

impl Related<super::client_maintenance_whitelist::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::ClientMaintenanceWhitelist.def()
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

impl Related<super::consent_sessions::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::ConsentSessions.def()
    }
}

impl Related<super::credentials::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Credentials.def()
    }
}

impl Related<super::device_auth_sessions::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::DeviceAuthSessions.def()
    }
}

impl Related<super::email_verification_tokens::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::EmailVerificationTokens.def()
    }
}

impl Related<super::identity_provider_links::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::IdentityProviderLinks.def()
    }
}

impl Related<super::login_action_tokens::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::LoginActionTokens.def()
    }
}

impl Related<super::magic_links::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::MagicLinks.def()
    }
}

impl Related<super::organization_group_members::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::OrganizationGroupMembers.def()
    }
}

impl Related<super::organization_members::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::OrganizationMembers.def()
    }
}

impl Related<super::otp_enrollments::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::OtpEnrollments.def()
    }
}

impl Related<super::passkey_registrations::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::PasskeyRegistrations.def()
    }
}

impl Related<super::password_reset_tokens::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::PasswordResetTokens.def()
    }
}

impl Related<super::realm_maintenance_whitelist::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::RealmMaintenanceWhitelist.def()
    }
}

impl Related<super::realms::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Realms.def()
    }
}

impl Related<super::refresh_tokens::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::RefreshTokens.def()
    }
}

impl Related<super::user_attributes::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::UserAttributes.def()
    }
}

impl Related<super::user_federation_mappings::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::UserFederationMappings.def()
    }
}

impl Related<super::user_federation_providers::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::UserFederationProviders.def()
    }
}

impl Related<super::user_required_actions::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::UserRequiredActions.def()
    }
}

impl Related<super::user_role::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::UserRole.def()
    }
}

impl Related<super::user_sessions::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::UserSessions.def()
    }
}

impl ActiveModelBehavior for ActiveModel {}
