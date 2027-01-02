use std::fmt::Display;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use ferriskey_domain::generate_uuid_v7;
use ferriskey_domain::realm::RealmId;
use ferriskey_domain::realm::scope::RealmOwned;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub enum SecurityEventType {
    #[serde(rename = "login_success")]
    LoginSuccess,

    #[serde(rename = "login_failure")]
    LoginFailure,

    #[serde(rename = "password_reset")]
    PasswordReset,

    #[serde(rename = "password_reset_requested")]
    PasswordResetRequested,

    #[serde(rename = "password_reset_completed")]
    PasswordResetCompleted,

    #[serde(rename = "password_imported")]
    PasswordImported,

    #[serde(rename = "user_created")]
    UserCreated,

    #[serde(rename = "user_email_verified")]
    UserEmailVerified,

    #[serde(rename = "user_deleted")]
    UserDeleted,

    #[serde(rename = "role_assigned")]
    RoleAssigned,

    #[serde(rename = "role_unassigned")]
    RoleUnassigned,

    #[serde(rename = "role_created")]
    RoleCreated,

    #[serde(rename = "role_removed")]
    RoleRemoved,

    #[serde(rename = "role_updated")]
    RoleUpdated,

    #[serde(rename = "role_permission_updated")]
    RolePermissionUpdated,

    #[serde(rename = "client_created")]
    ClientCreated,

    #[serde(rename = "client_deleted")]
    ClientDeleted,

    #[serde(rename = "client_secret_rotated")]
    ClientSecretRotated,

    #[serde(rename = "client_secret_viewed")]
    ClientSecretViewed,

    /// The previous secret of a client was cut short by an administrator.
    #[serde(rename = "client_secret_revoked")]
    ClientSecretRevoked,

    /// The grace period of a client's previous secret ran out.
    #[serde(rename = "client_secret_expired")]
    ClientSecretExpired,

    #[serde(rename = "realm_config_changed")]
    RealmConfigChanged,

    #[serde(rename = "email_not_sent")]
    EmailNotSent,

    #[serde(rename = "email_sent")]
    EmailSent,

    #[serde(rename = "client_maintenance_enabled")]
    ClientMaintenanceEnabled,

    #[serde(rename = "client_maintenance_disabled")]
    ClientMaintenanceDisabled,

    #[serde(rename = "session_created")]
    SessionCreated,

    #[serde(rename = "session_revoked")]
    SessionRevoked,

    #[serde(rename = "identity_provider_link_removed")]
    IdentityProviderLinkRemoved,

    #[serde(rename = "webhook_delivery_exhausted")]
    WebhookDeliveryExhausted,

    /// A client swapped a subject token for a new access token (RFC 8693).
    #[serde(rename = "token_exchanged")]
    TokenExchanged,

    #[serde(rename = "account_selected")]
    AccountSelected,

    #[serde(rename = "account_selection_denied")]
    AccountSelectionDenied,

    #[serde(rename = "account_lock_started")]
    AccountLockStarted,

    #[serde(rename = "account_lock_permanent")]
    AccountLockPermanent,

    #[serde(rename = "account_unlocked")]
    AccountUnlocked,

    #[serde(rename = "device_session_created")]
    DeviceSessionCreated,

    #[serde(rename = "signing_key_rotated")]
    SigningKeyRotated,

    #[serde(rename = "signing_key_revoked")]
    SigningKeyRevoked,

    #[serde(rename = "trust_anchor_created")]
    TrustAnchorCreated,

    #[serde(rename = "trust_anchor_updated")]
    TrustAnchorUpdated,

    #[serde(rename = "trust_anchor_deleted")]
    TrustAnchorDeleted,

    #[serde(rename = "realm_exported")]
    RealmExported,

    #[serde(rename = "realm_imported")]
    RealmImported,

    #[serde(rename = "identity_provider_mapper_applied")]
    IdentityProviderMapperApplied,

    #[serde(rename = "identity_provider_mapper_failed")]
    IdentityProviderMapperFailed,

    #[serde(rename = "identity_provider_mapper_created")]
    IdentityProviderMapperCreated,

    #[serde(rename = "identity_provider_mapper_updated")]
    IdentityProviderMapperUpdated,

    #[serde(rename = "identity_provider_mapper_deleted")]
    IdentityProviderMapperDeleted,

    /// A row whose persisted `event_type` does not match any known variant —
    /// a typo, a variant removed in a refactor, or a row written by a newer
    /// version. Never constructed by write-path code; the read path falls
    /// back to this instead of guessing a variant, so a corrupt or unknown
    /// row can never be misread as a successful login. See `parse` below.
    #[serde(rename = "unknown")]
    Unknown,
}

impl SecurityEventType {
    /// Parse the wire form written by `Display`. Infallible: a value that
    /// matches no known variant becomes `Unknown` rather than being guessed
    /// as some other variant or panicking.
    pub fn parse(raw: &str) -> Self {
        match raw {
            "login_success" => Self::LoginSuccess,
            "login_failure" => Self::LoginFailure,
            "password_reset" => Self::PasswordReset,
            "password_reset_requested" => Self::PasswordResetRequested,
            "password_reset_completed" => Self::PasswordResetCompleted,
            "password_imported" => Self::PasswordImported,
            "user_created" => Self::UserCreated,
            "user_email_verified" => Self::UserEmailVerified,
            "user_deleted" => Self::UserDeleted,
            "role_assigned" => Self::RoleAssigned,
            "role_unassigned" => Self::RoleUnassigned,
            "role_created" => Self::RoleCreated,
            "role_removed" => Self::RoleRemoved,
            "role_updated" => Self::RoleUpdated,
            "role_permission_updated" => Self::RolePermissionUpdated,
            "client_created" => Self::ClientCreated,
            "client_deleted" => Self::ClientDeleted,
            "client_secret_rotated" => Self::ClientSecretRotated,
            "client_secret_viewed" => Self::ClientSecretViewed,
            "client_secret_revoked" => Self::ClientSecretRevoked,
            "client_secret_expired" => Self::ClientSecretExpired,
            "realm_config_changed" => Self::RealmConfigChanged,
            "email_not_sent" => Self::EmailNotSent,
            "email_sent" => Self::EmailSent,
            "client_maintenance_enabled" => Self::ClientMaintenanceEnabled,
            "client_maintenance_disabled" => Self::ClientMaintenanceDisabled,
            "session_created" => Self::SessionCreated,
            "session_revoked" => Self::SessionRevoked,
            "identity_provider_link_removed" => Self::IdentityProviderLinkRemoved,
            "webhook_delivery_exhausted" => Self::WebhookDeliveryExhausted,
            "token_exchanged" => Self::TokenExchanged,
            "account_selected" => Self::AccountSelected,
            "account_selection_denied" => Self::AccountSelectionDenied,
            "account_lock_started" => Self::AccountLockStarted,
            "account_lock_permanent" => Self::AccountLockPermanent,
            "account_unlocked" => Self::AccountUnlocked,
            "device_session_created" => Self::DeviceSessionCreated,
            "signing_key_rotated" => Self::SigningKeyRotated,
            "signing_key_revoked" => Self::SigningKeyRevoked,
            "trust_anchor_created" => Self::TrustAnchorCreated,
            "trust_anchor_updated" => Self::TrustAnchorUpdated,
            "trust_anchor_deleted" => Self::TrustAnchorDeleted,
            "realm_exported" => Self::RealmExported,
            "realm_imported" => Self::RealmImported,
            "identity_provider_mapper_applied" => Self::IdentityProviderMapperApplied,
            "identity_provider_mapper_failed" => Self::IdentityProviderMapperFailed,
            "identity_provider_mapper_created" => Self::IdentityProviderMapperCreated,
            "identity_provider_mapper_updated" => Self::IdentityProviderMapperUpdated,
            "identity_provider_mapper_deleted" => Self::IdentityProviderMapperDeleted,
            _ => Self::Unknown,
        }
    }
}

impl Display for SecurityEventType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SecurityEventType::LoginSuccess => write!(f, "login_success"),
            SecurityEventType::LoginFailure => write!(f, "login_failure"),
            SecurityEventType::PasswordReset => write!(f, "password_reset"),
            SecurityEventType::PasswordResetRequested => write!(f, "password_reset_requested"),
            SecurityEventType::PasswordResetCompleted => write!(f, "password_reset_completed"),
            SecurityEventType::PasswordImported => write!(f, "password_imported"),
            SecurityEventType::UserCreated => write!(f, "user_created"),
            SecurityEventType::UserEmailVerified => write!(f, "user_email_verified"),
            SecurityEventType::UserDeleted => write!(f, "user_deleted"),
            SecurityEventType::RoleAssigned => write!(f, "role_assigned"),
            SecurityEventType::RoleUnassigned => write!(f, "role_unassigned"),
            SecurityEventType::RoleCreated => write!(f, "role_created"),
            SecurityEventType::RoleRemoved => write!(f, "role_removed"),
            SecurityEventType::RoleUpdated => write!(f, "role_updated"),
            SecurityEventType::RolePermissionUpdated => write!(f, "role_permission_updated"),
            SecurityEventType::ClientCreated => write!(f, "client_created"),
            SecurityEventType::ClientDeleted => write!(f, "client_deleted"),
            SecurityEventType::ClientSecretRotated => write!(f, "client_secret_rotated"),
            SecurityEventType::ClientSecretViewed => write!(f, "client_secret_viewed"),
            SecurityEventType::ClientSecretRevoked => write!(f, "client_secret_revoked"),
            SecurityEventType::ClientSecretExpired => write!(f, "client_secret_expired"),
            SecurityEventType::RealmConfigChanged => write!(f, "realm_config_changed"),
            SecurityEventType::EmailNotSent => write!(f, "email_not_sent"),
            SecurityEventType::EmailSent => write!(f, "email_sent"),
            SecurityEventType::ClientMaintenanceEnabled => {
                write!(f, "client_maintenance_enabled")
            }
            SecurityEventType::ClientMaintenanceDisabled => {
                write!(f, "client_maintenance_disabled")
            }
            SecurityEventType::SessionCreated => write!(f, "session_created"),
            SecurityEventType::SessionRevoked => write!(f, "session_revoked"),
            SecurityEventType::IdentityProviderLinkRemoved => {
                write!(f, "identity_provider_link_removed")
            }
            SecurityEventType::WebhookDeliveryExhausted => {
                write!(f, "webhook_delivery_exhausted")
            }
            SecurityEventType::TokenExchanged => write!(f, "token_exchanged"),
            SecurityEventType::AccountSelected => write!(f, "account_selected"),
            SecurityEventType::AccountSelectionDenied => write!(f, "account_selection_denied"),
            SecurityEventType::AccountLockStarted => write!(f, "account_lock_started"),
            SecurityEventType::AccountLockPermanent => write!(f, "account_lock_permanent"),
            SecurityEventType::AccountUnlocked => write!(f, "account_unlocked"),
            SecurityEventType::DeviceSessionCreated => write!(f, "device_session_created"),
            SecurityEventType::SigningKeyRotated => write!(f, "signing_key_rotated"),
            SecurityEventType::SigningKeyRevoked => write!(f, "signing_key_revoked"),
            SecurityEventType::TrustAnchorCreated => write!(f, "trust_anchor_created"),
            SecurityEventType::TrustAnchorUpdated => write!(f, "trust_anchor_updated"),
            SecurityEventType::TrustAnchorDeleted => write!(f, "trust_anchor_deleted"),
            SecurityEventType::RealmExported => write!(f, "realm_exported"),
            SecurityEventType::RealmImported => write!(f, "realm_imported"),
            SecurityEventType::IdentityProviderMapperApplied => {
                write!(f, "identity_provider_mapper_applied")
            }
            SecurityEventType::IdentityProviderMapperFailed => {
                write!(f, "identity_provider_mapper_failed")
            }
            SecurityEventType::IdentityProviderMapperCreated => {
                write!(f, "identity_provider_mapper_created")
            }
            SecurityEventType::IdentityProviderMapperUpdated => {
                write!(f, "identity_provider_mapper_updated")
            }
            SecurityEventType::IdentityProviderMapperDeleted => {
                write!(f, "identity_provider_mapper_deleted")
            }
            SecurityEventType::Unknown => write!(f, "unknown"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub enum ActorType {
    #[serde(rename = "user")]
    User,

    #[serde(rename = "service_account")]
    ServiceAccount,

    #[serde(rename = "admin")]
    Admin,

    #[serde(rename = "system")]
    System,
}

impl Display for ActorType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ActorType::User => write!(f, "user"),
            ActorType::ServiceAccount => write!(f, "service_account"),
            ActorType::Admin => write!(f, "admin"),
            ActorType::System => write!(f, "system"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub enum EventStatus {
    #[serde(rename = "success")]
    Success,

    #[serde(rename = "failure")]
    Failure,
}

impl Display for EventStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EventStatus::Success => write!(f, "success"),
            EventStatus::Failure => write!(f, "failure"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SecurityEventId(pub Uuid);

impl SecurityEventId {
    pub fn new() -> Self {
        SecurityEventId(generate_uuid_v7())
    }
}

impl Default for SecurityEventId {
    fn default() -> Self {
        Self::new()
    }
}

impl From<Uuid> for SecurityEventId {
    fn from(value: Uuid) -> Self {
        SecurityEventId(value)
    }
}

impl From<SecurityEventId> for Uuid {
    fn from(value: SecurityEventId) -> Self {
        value.0
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq)]
pub struct SecurityEvent {
    pub id: SecurityEventId,
    pub realm_id: RealmId,
    pub actor_id: Option<Uuid>,
    pub actor_type: Option<ActorType>,
    pub event_type: SecurityEventType,
    pub status: EventStatus,
    pub target_type: Option<String>,
    pub target_id: Option<Uuid>,
    pub resource: Option<String>,
    pub timestamp: DateTime<Utc>,
    pub trace_id: Option<String>,
    pub ip_address: Option<String>,
    pub user_agent: Option<String>,
    pub details: Option<serde_json::Value>,
    /// SHA-256 of the canonical preimage (hex). `None` for legacy rows without hashes.
    pub event_hash: Option<[u8; 32]>,
    /// Previous event's `event_hash` in the realm chain (hex-decoded). Genesis = `[0u8; 32]`.
    pub prev_hash: Option<[u8; 32]>,
}

impl SecurityEvent {
    pub fn new(
        realm_id: RealmId,
        event_type: SecurityEventType,
        status: EventStatus,
        actor_id: Uuid,
    ) -> Self {
        Self {
            actor_id: Some(actor_id),
            ..Self::without_actor(realm_id, event_type, status)
        }
    }

    pub fn without_actor(
        realm_id: RealmId,
        event_type: SecurityEventType,
        status: EventStatus,
    ) -> Self {
        Self {
            id: SecurityEventId::new(),
            realm_id,
            actor_id: None,
            actor_type: None,
            event_type,
            status,
            target_type: None,
            target_id: None,
            resource: None,
            timestamp: Utc::now(),
            trace_id: None,
            ip_address: None,
            user_agent: None,
            details: None,
            event_hash: None,
            prev_hash: None,
        }
    }

    pub fn with_actor(mut self, actor_id: Uuid, actor_type: ActorType) -> Self {
        self.actor_id = Some(actor_id);
        self.actor_type = Some(actor_type);
        self
    }

    pub fn with_target(
        mut self,
        target_type: String,
        target_id: Uuid,
        resource: Option<String>,
    ) -> Self {
        self.target_type = Some(target_type);
        self.target_id = Some(target_id);
        self.resource = resource;
        self
    }

    pub fn with_context(
        mut self,
        ip_address: Option<String>,
        user_agent: Option<String>,
        trace_id: Option<String>,
    ) -> Self {
        self.ip_address = ip_address;
        self.user_agent = user_agent;
        self.trace_id = trace_id;
        self
    }

    pub fn with_details(mut self, details: serde_json::Value) -> Self {
        self.details = Some(details);
        self
    }
}

impl RealmOwned for SecurityEvent {
    fn realm_id(&self) -> RealmId {
        self.realm_id
    }
}
