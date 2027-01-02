use std::fmt::{Debug, Display};

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema, Ord, PartialOrd)]
#[serde(rename_all = "snake_case")]
pub enum WebhookTrigger {
    #[serde(rename = "user.created")]
    UserCreated,
    #[serde(rename = "user.email_verified")]
    UserEmailVerified,
    #[serde(rename = "user.updated")]
    UserUpdated,
    #[serde(rename = "user.deleted")]
    UserDeleted,
    #[serde(rename = "user.role.assigned")]
    UserRoleAssigned,
    #[serde(rename = "user.role.unassigned")]
    UserRoleUnassigned,
    #[serde(rename = "user.bulk_deleted")]
    UserBulkDeleted,
    #[serde(rename = "user.credentials.deleted")]
    UserDeleteCredentials,
    #[serde(rename = "user.locked")]
    UserLocked,
    #[serde(rename = "user.unlocked")]
    UserUnlocked,
    #[serde(rename = "auth.reset_password")]
    AuthResetPassword,
    #[serde(rename = "auth.device_flow.initiated")]
    AuthDeviceFlowInitiated,
    #[serde(rename = "auth.device_flow.denied")]
    AuthDeviceFlowDenied,
    #[serde(rename = "auth.device_flow.expired")]
    AuthDeviceFlowExpired,
    #[serde(rename = "client.created")]
    ClientCreated,
    #[serde(rename = "client.updated")]
    ClientUpdated,
    #[serde(rename = "client.deleted")]
    ClientDeleted,
    #[serde(rename = "client.role.created")]
    ClientRoleCreated,
    #[serde(rename = "client.role.updated")]
    ClientRoleUpdated,
    #[serde(rename = "redirect_uri.created")]
    RedirectUriCreated,
    #[serde(rename = "redirect_uri.updated")]
    RedirectUriUpdated,
    #[serde(rename = "redirect_uri.deleted")]
    RedirectUriDeleted,
    #[serde(rename = "web_origin.created")]
    WebOriginCreated,
    #[serde(rename = "web_origin.deleted")]
    WebOriginDeleted,
    #[serde(rename = "client.saml_config.updated")]
    ClientSamlConfigUpdated,
    #[serde(rename = "client.saml_attribute_mapper.created")]
    SamlAttributeMapperCreated,
    #[serde(rename = "client.saml_attribute_mapper.deleted")]
    SamlAttributeMapperDeleted,
    #[serde(rename = "role.created")]
    RoleCreated,
    #[serde(rename = "role.updated")]
    RoleUpdated,
    #[serde(rename = "role.deleted")]
    RoleDeleted,
    #[serde(rename = "role.permission.updated")]
    RolePermissionUpdated,
    #[serde(rename = "realm.created")]
    RealmCreated,
    #[serde(rename = "realm.updated")]
    RealmUpdated,
    #[serde(rename = "realm.deleted")]
    RealmDeleted,
    #[serde(rename = "realm.settings.updated")]
    RealmSettingsUpdated,
    #[serde(rename = "webhook.created")]
    WebhookCreated,
    #[serde(rename = "webhook.updated")]
    WebhookUpdated,
    #[serde(rename = "webhook.deleted")]
    WebhookDeleted,
    #[serde(rename = "client.maintenance.enabled")]
    ClientMaintenanceEnabled,
    #[serde(rename = "client.maintenance.disabled")]
    ClientMaintenanceDisabled,
}

impl Display for WebhookTrigger {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WebhookTrigger::UserCreated => write!(f, "user.created"),
            WebhookTrigger::UserEmailVerified => write!(f, "user.email_verified"),
            WebhookTrigger::UserUpdated => write!(f, "user.updated"),
            WebhookTrigger::UserDeleted => write!(f, "user.deleted"),
            WebhookTrigger::UserBulkDeleted => write!(f, "user.bulk_deleted"),
            WebhookTrigger::UserDeleteCredentials => write!(f, "user.credentials.deleted"),
            WebhookTrigger::UserLocked => write!(f, "user.locked"),
            WebhookTrigger::UserUnlocked => write!(f, "user.unlocked"),
            WebhookTrigger::UserRoleAssigned => write!(f, "user.role.assigned"),
            WebhookTrigger::UserRoleUnassigned => write!(f, "user.role.unassigned"),
            WebhookTrigger::AuthResetPassword => write!(f, "auth.reset_password"),
            WebhookTrigger::AuthDeviceFlowInitiated => write!(f, "auth.device_flow.initiated"),
            WebhookTrigger::AuthDeviceFlowDenied => write!(f, "auth.device_flow.denied"),
            WebhookTrigger::AuthDeviceFlowExpired => write!(f, "auth.device_flow.expired"),
            WebhookTrigger::ClientCreated => write!(f, "client.created"),
            WebhookTrigger::ClientUpdated => write!(f, "client.updated"),
            WebhookTrigger::ClientDeleted => write!(f, "client.deleted"),
            WebhookTrigger::ClientRoleCreated => write!(f, "client.role.created"),
            WebhookTrigger::ClientRoleUpdated => write!(f, "client.role.updated"),
            WebhookTrigger::RedirectUriCreated => write!(f, "redirect_uri.created"),
            WebhookTrigger::RedirectUriUpdated => write!(f, "redirect_uri.updated"),
            WebhookTrigger::RedirectUriDeleted => write!(f, "redirect_uri.deleted"),
            WebhookTrigger::WebOriginCreated => write!(f, "web_origin.created"),
            WebhookTrigger::WebOriginDeleted => write!(f, "web_origin.deleted"),
            WebhookTrigger::ClientSamlConfigUpdated => write!(f, "client.saml_config.updated"),
            WebhookTrigger::SamlAttributeMapperCreated => {
                write!(f, "client.saml_attribute_mapper.created")
            }
            WebhookTrigger::SamlAttributeMapperDeleted => {
                write!(f, "client.saml_attribute_mapper.deleted")
            }
            WebhookTrigger::RoleCreated => write!(f, "role.created"),
            WebhookTrigger::RoleUpdated => write!(f, "role.updated"),
            WebhookTrigger::RolePermissionUpdated => write!(f, "role.permission.updated"),
            WebhookTrigger::RoleDeleted => write!(f, "role.deleted"),
            WebhookTrigger::RealmCreated => write!(f, "realm.created"),
            WebhookTrigger::RealmUpdated => write!(f, "realm.updated"),
            WebhookTrigger::RealmDeleted => write!(f, "realm.deleted"),
            WebhookTrigger::RealmSettingsUpdated => write!(f, "realm.settings.updated"),
            WebhookTrigger::WebhookCreated => write!(f, "webhook.created"),
            WebhookTrigger::WebhookUpdated => write!(f, "webhook.updated"),
            WebhookTrigger::WebhookDeleted => write!(f, "webhook.deleted"),
            WebhookTrigger::ClientMaintenanceEnabled => {
                write!(f, "client.maintenance.enabled")
            }
            WebhookTrigger::ClientMaintenanceDisabled => {
                write!(f, "client.maintenance.disabled")
            }
        }
    }
}

impl TryFrom<String> for WebhookTrigger {
    type Error = String;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        match value.as_str() {
            "user.created" => Ok(WebhookTrigger::UserCreated),
            "user.email_verified" => Ok(WebhookTrigger::UserEmailVerified),
            "user.updated" => Ok(WebhookTrigger::UserUpdated),
            "user.deleted" => Ok(WebhookTrigger::UserDeleted),
            "user.bulk_deleted" => Ok(WebhookTrigger::UserBulkDeleted),
            "user.credentials.deleted" => Ok(WebhookTrigger::UserDeleteCredentials),
            "user.locked" => Ok(WebhookTrigger::UserLocked),
            "user.unlocked" => Ok(WebhookTrigger::UserUnlocked),
            "user.role.assigned" => Ok(WebhookTrigger::UserRoleAssigned),
            "user.role.unassigned" => Ok(WebhookTrigger::UserRoleUnassigned),
            "auth.reset_password" => Ok(WebhookTrigger::AuthResetPassword),
            "auth.device_flow.initiated" => Ok(WebhookTrigger::AuthDeviceFlowInitiated),
            "auth.device_flow.denied" => Ok(WebhookTrigger::AuthDeviceFlowDenied),
            "auth.device_flow.expired" => Ok(WebhookTrigger::AuthDeviceFlowExpired),
            "client.created" => Ok(WebhookTrigger::ClientCreated),
            "client.updated" => Ok(WebhookTrigger::ClientUpdated),
            "client.deleted" => Ok(WebhookTrigger::ClientDeleted),
            "client.role.created" => Ok(WebhookTrigger::ClientRoleCreated),
            "client.role.updated" => Ok(WebhookTrigger::ClientRoleUpdated),
            "redirect_uri.created" => Ok(WebhookTrigger::RedirectUriCreated),
            "redirect_uri.updated" => Ok(WebhookTrigger::RedirectUriUpdated),
            "redirect_uri.deleted" => Ok(WebhookTrigger::RedirectUriDeleted),
            "web_origin.created" => Ok(WebhookTrigger::WebOriginCreated),
            "web_origin.deleted" => Ok(WebhookTrigger::WebOriginDeleted),
            "client.saml_config.updated" => Ok(WebhookTrigger::ClientSamlConfigUpdated),
            "client.saml_attribute_mapper.created" => {
                Ok(WebhookTrigger::SamlAttributeMapperCreated)
            }
            "client.saml_attribute_mapper.deleted" => {
                Ok(WebhookTrigger::SamlAttributeMapperDeleted)
            }
            "role.created" => Ok(WebhookTrigger::RoleCreated),
            "role.updated" => Ok(WebhookTrigger::RoleUpdated),
            "role.permission.updated" => Ok(WebhookTrigger::RolePermissionUpdated),
            "role.deleted" => Ok(WebhookTrigger::RoleDeleted),
            "realm.created" => Ok(WebhookTrigger::RealmCreated),
            "realm.updated" => Ok(WebhookTrigger::RealmUpdated),
            "realm.deleted" => Ok(WebhookTrigger::RealmDeleted),
            "realm.settings.updated" => Ok(WebhookTrigger::RealmSettingsUpdated),
            "webhook.created" => Ok(WebhookTrigger::WebhookCreated),
            "webhook.updated" => Ok(WebhookTrigger::WebhookUpdated),
            "webhook.deleted" => Ok(WebhookTrigger::WebhookDeleted),
            "client.maintenance.enabled" => Ok(WebhookTrigger::ClientMaintenanceEnabled),
            "client.maintenance.disabled" => Ok(WebhookTrigger::ClientMaintenanceDisabled),
            _ => Err("Invalid webhook trigger".to_string()),
        }
    }
}
