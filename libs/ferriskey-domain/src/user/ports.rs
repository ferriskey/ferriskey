use std::collections::HashMap;

use chrono::DateTime;
use chrono::Utc;
use uuid::Uuid;

use crate::auth::Identity;
use crate::common::app_errors::CoreError;
use crate::common::pagination::{Page, PageRequest};
use crate::realm::scope::{RealmScope, Scoped, Unscoped};
use crate::realm::{Realm, RealmId};
use crate::role::commands::GetUserRolesInput;
use crate::role::entities::Role;
use crate::role::permission::Permissions;
use crate::user::commands::{
    AssignRoleInput, BulkDeleteUsersInput, CreateUserInput, DeleteUserAttributeInput,
    GetOwnProfileInput, GetUserAttributesInput, GetUserInput, GetUserPermissionsInput,
    ImportPasswordCredentialInput, ResetPasswordInput, SetUserAttributesInput, UnassignRoleInput,
    UpdateOwnLocaleInput, UpdateOwnProfileInput, UpdateUserInput,
};
use crate::user::entities::{
    RequiredAction, RequiredActionError, User, UserAttribute, UserFilter, UserSortField,
};
use crate::user::value_objects::{CreateUserRequest, EmailReconciliation, UpdateUserRequest};

pub trait UserService: Send + Sync {
    fn delete_user(
        &self,
        identity: Identity,
        realm_name: String,
        user_id: Uuid,
    ) -> impl Future<Output = Result<u64, CoreError>> + Send;

    fn update_user(
        &self,
        identity: Identity,
        input: UpdateUserInput,
    ) -> impl Future<Output = Result<User, CoreError>> + Send;
    fn reset_password(
        &self,
        identity: Identity,
        input: ResetPasswordInput,
    ) -> impl Future<Output = Result<(), CoreError>> + Send;
    fn import_password_credential(
        &self,
        identity: Identity,
        input: ImportPasswordCredentialInput,
    ) -> impl Future<Output = Result<(), CoreError>> + Send;
    fn list_users(
        &self,
        identity: Identity,
        realm_name: String,
        request: PageRequest<UserFilter, UserSortField>,
    ) -> impl Future<Output = Result<Page<User>, CoreError>> + Send;
    fn assign_role(
        &self,
        identity: Identity,
        input: AssignRoleInput,
    ) -> impl Future<Output = Result<(), CoreError>> + Send;
    fn bulk_delete_users(
        &self,
        identity: Identity,
        input: BulkDeleteUsersInput,
    ) -> impl Future<Output = Result<u64, CoreError>> + Send;
    fn create_user(
        &self,
        identity: Identity,
        input: CreateUserInput,
    ) -> impl Future<Output = Result<User, CoreError>> + Send;
    fn get_user(
        &self,
        identity: Identity,
        input: GetUserInput,
    ) -> impl Future<Output = Result<User, CoreError>> + Send;

    /// The caller's own profile. `identity` is the only source of the target
    /// user id — there is no user id parameter to spoof.
    fn get_own_profile(
        &self,
        identity: Identity,
        input: GetOwnProfileInput,
    ) -> impl Future<Output = Result<User, CoreError>> + Send;

    /// Edit the caller's own profile. Same identity guarantee as
    /// `get_own_profile`. Renaming (`username`) additionally requires the
    /// realm to have `edit_username_enabled` set.
    fn update_own_profile(
        &self,
        identity: Identity,
        input: UpdateOwnProfileInput,
    ) -> impl Future<Output = Result<User, CoreError>> + Send;

    fn update_own_locale(
        &self,
        identity: Identity,
        input: UpdateOwnLocaleInput,
    ) -> impl Future<Output = Result<User, CoreError>> + Send;
    fn unassign_role(
        &self,
        identity: Identity,
        input: UnassignRoleInput,
    ) -> impl Future<Output = Result<(), CoreError>> + Send;
    fn get_user_permissions(
        &self,
        identity: Identity,
        input: GetUserPermissionsInput,
    ) -> impl Future<Output = Result<Vec<Permissions>, CoreError>> + Send;

    fn get_user_roles(
        &self,
        identity: Identity,
        input: GetUserRolesInput,
    ) -> impl Future<Output = Result<Vec<Role>, CoreError>> + Send;

    fn get_user_attributes(
        &self,
        identity: Identity,
        input: GetUserAttributesInput,
    ) -> impl Future<Output = Result<Vec<UserAttribute>, CoreError>> + Send;

    fn set_user_attributes(
        &self,
        identity: Identity,
        input: SetUserAttributesInput,
    ) -> impl Future<Output = Result<Vec<UserAttribute>, CoreError>> + Send;

    fn delete_user_attribute(
        &self,
        identity: Identity,
        input: DeleteUserAttributeInput,
    ) -> impl Future<Output = Result<(), CoreError>> + Send;

    fn unlock_user(
        &self,
        identity: Identity,
        realm_name: String,
        user_id: Uuid,
    ) -> impl Future<Output = Result<(), CoreError>> + Send;
}

/// Canonical source-IP attribution for per-user lockout increments.
///
/// Tracks per-source contributions in persistent storage so a single IP cannot
/// lock out a legitimate account owner across IP-throttle windows, restarts, or
/// replicas, regardless of the realm's `lockout_threshold`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailedLoginSource {
    /// Hex-encoded SHA-256 of the canonical source IP bucket (IPv4 or IPv6 `/64`).
    pub ip_hash: String,
    /// Maximum lockout increments this source may contribute in a single lockout
    /// cycle. Always strictly less than the realm's `lockout_threshold` (`0`
    /// when `lockout_threshold <= 1`, requiring at least two distinct sources).
    pub max_attempts_per_source: i32,
}

#[cfg_attr(any(test, feature = "mock"), mockall::automock)]
pub trait UserRepository: Send + Sync {
    fn create_user(
        &self,
        dto: CreateUserRequest,
    ) -> impl Future<Output = Result<User, CoreError>> + Send;

    fn find_by_username(
        &self,
        username: String,
        realm_id: RealmId,
    ) -> impl Future<Output = Result<Option<User>, CoreError>> + Send;

    fn get_by_username(
        &self,
        username: String,
        realm_id: RealmId,
    ) -> impl Future<Output = Result<User, CoreError>> + Send;

    fn get_by_client_id(
        &self,
        client_id: Uuid,
    ) -> impl Future<Output = Result<Unscoped<User>, CoreError>> + Send;

    fn get_by_id(
        &self,
        user_id: Uuid,
    ) -> impl Future<Output = Result<Unscoped<User>, CoreError>> + Send;

    fn get_by_id_without_relations(
        &self,
        user_id: Uuid,
    ) -> impl Future<Output = Result<Unscoped<User>, CoreError>> + Send;

    fn list(
        &self,
        scope: &RealmScope,
        request: &PageRequest<UserFilter, UserSortField>,
    ) -> impl Future<Output = Result<Page<User>, CoreError>> + Send;

    fn get_by_email(
        &self,
        email: &str,
        realm_id: RealmId,
    ) -> impl Future<Output = Result<Option<User>, CoreError>> + Send;

    fn bulk_delete_user(
        &self,
        realm_id: RealmId,
        ids: Vec<Uuid>,
    ) -> impl Future<Output = Result<u64, CoreError>> + Send;

    fn delete_user(
        &self,
        user: &Scoped<User>,
    ) -> impl Future<Output = Result<u64, CoreError>> + Send;

    fn update_user(
        &self,
        user: &Scoped<User>,
        dto: UpdateUserRequest,
    ) -> impl Future<Output = Result<User, CoreError>> + Send;

    fn update_locale(
        &self,
        user: &Scoped<User>,
        locale: Option<String>,
    ) -> impl Future<Output = Result<User, CoreError>> + Send;

    fn reconcile_email(
        &self,
        user: &Scoped<User>,
        reconciliation: EmailReconciliation,
    ) -> impl Future<Output = Result<User, CoreError>> + Send;

    fn increment_failed_login_attempts(
        &self,
        user_id: Uuid,
        threshold: i32,
        locked_until: DateTime<Utc>,
        source: Option<FailedLoginSource>,
    ) -> impl Future<Output = Result<(), CoreError>> + Send;

    fn reset_failed_login_attempts(
        &self,
        user_id: Uuid,
    ) -> impl Future<Output = Result<(), CoreError>> + Send;

    fn unlock_user(
        &self,
        user: &Scoped<User>,
    ) -> impl Future<Output = Result<(), CoreError>> + Send;
}

#[cfg_attr(any(test, feature = "mock"), mockall::automock)]
pub trait UserRequiredActionRepository: Send + Sync {
    fn add_required_action(
        &self,
        user_id: Uuid,
        action: RequiredAction,
    ) -> impl Future<Output = Result<(), RequiredActionError>> + Send;

    fn remove_required_action(
        &self,
        user_id: Uuid,
        action: RequiredAction,
    ) -> impl Future<Output = Result<(), RequiredActionError>> + Send;

    fn get_required_actions(
        &self,
        user_id: Uuid,
    ) -> impl Future<Output = Result<Vec<RequiredAction>, RequiredActionError>> + Send;

    fn clear_required_actions(
        &self,
        user_id: Uuid,
    ) -> impl Future<Output = Result<u64, RequiredActionError>> + Send;
}

pub trait UserPolicy: Send + Sync {
    fn can_create_user(
        &self,
        identity: &Identity,
        target_realm: &Realm,
    ) -> impl Future<Output = Result<bool, CoreError>> + Send;
    fn can_view_user(
        &self,
        identity: &Identity,
        target_realm: &Realm,
    ) -> impl Future<Output = Result<bool, CoreError>> + Send;
    fn can_update_user(
        &self,
        identity: &Identity,
        target_realm: &Realm,
    ) -> impl Future<Output = Result<bool, CoreError>> + Send;
    fn can_delete_user(
        &self,
        identity: &Identity,
        target_realm: &Realm,
    ) -> impl Future<Output = Result<bool, CoreError>> + Send;
    fn can_view_user_permissions(
        &self,
        identity: &Identity,
        target_realm: &Realm,
        target_user_id: Uuid,
    ) -> impl Future<Output = Result<bool, CoreError>> + Send;
    /// Whether the subject may change `target`'s account in `target_realm`.
    ///
    /// Separate from `can_update_user` / `can_delete_user`: those decide
    /// whether accounts may be changed at all, this one bounds *which*.
    /// Without it, `ManageUsers` alone escalates to `ManageRealm` by
    /// resetting the password of an account that holds it.
    fn can_manage_user(
        &self,
        identity: &Identity,
        target_realm: &Realm,
        target: &User,
    ) -> impl Future<Output = Result<bool, CoreError>> + Send;
}

#[cfg_attr(any(test, feature = "mock"), mockall::automock)]
pub trait UserRoleRepository: Send + Sync {
    fn assign_role(
        &self,
        user_id: Uuid,
        role_id: Uuid,
    ) -> impl Future<Output = Result<(), CoreError>> + Send;
    fn revoke_role(
        &self,
        user_id: Uuid,
        role_id: Uuid,
    ) -> impl Future<Output = Result<(), CoreError>> + Send;
    fn get_user_roles(
        &self,
        user_id: Uuid,
    ) -> impl Future<Output = Result<Vec<Role>, CoreError>> + Send;
    fn get_service_account_roles(
        &self,
        client_id: Uuid,
    ) -> impl Future<Output = Result<Vec<Role>, CoreError>> + Send;
    /// Resolve a set of role ids to full `Role`s (with client populated). Used to turn
    /// group-inherited role ids into roles during token issuance.
    fn get_roles_by_ids(
        &self,
        role_ids: Vec<Uuid>,
    ) -> impl Future<Output = Result<Vec<Role>, CoreError>> + Send;
    fn has_role(
        &self,
        user_id: Uuid,
        role_id: Uuid,
    ) -> impl Future<Output = Result<bool, CoreError>> + Send;
}

#[cfg_attr(any(test, feature = "mock"), mockall::automock)]
pub trait UserAttributeRepository: Send + Sync {
    fn list_by_user_id(
        &self,
        user_id: Uuid,
    ) -> impl Future<Output = Result<Vec<UserAttribute>, CoreError>> + Send;

    fn upsert_many(
        &self,
        user_id: Uuid,
        realm_id: RealmId,
        attributes: HashMap<String, String>,
    ) -> impl Future<Output = Result<Vec<UserAttribute>, CoreError>> + Send;

    fn delete_by_key(
        &self,
        user_id: Uuid,
        key: String,
    ) -> impl Future<Output = Result<(), CoreError>> + Send;
}
