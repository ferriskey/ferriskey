use uuid::Uuid;

use crate::auth::Identity;
use crate::common::app_errors::CoreError;
use crate::common::pagination::{Page, PageRequest};
use crate::realm::Realm;
use crate::realm::scope::{RealmScope, Scoped, Unscoped};
use crate::role::{
    commands::{CreateRoleInput, UpdateRoleInput},
    entities::{Role, RoleFilter, RoleSortField},
    value_objects::{CreateRoleRequest, UpdateRolePermissionsRequest, UpdateRoleRequest},
};

pub trait RoleService: Send + Sync {
    fn create_role(
        &self,
        identity: Identity,
        input: CreateRoleInput,
    ) -> impl Future<Output = Result<Role, CoreError>> + Send;
    fn delete_role(
        &self,
        identity: Identity,
        realm_name: String,
        role_id: Uuid,
    ) -> impl Future<Output = Result<(), CoreError>> + Send;
    fn get_role(
        &self,
        identity: Identity,
        realm_name: String,
        role_id: Uuid,
    ) -> impl Future<Output = Result<Role, CoreError>> + Send;
    fn list_roles(
        &self,
        identity: Identity,
        realm_name: String,
        request: PageRequest<RoleFilter, RoleSortField>,
    ) -> impl Future<Output = Result<Page<Role>, CoreError>> + Send;
    fn update_role_permissions(
        &self,
        identity: Identity,
        realm_name: String,
        role_id: Uuid,
        permissions: Vec<String>,
    ) -> impl Future<Output = Result<Role, CoreError>> + Send;
    fn update_role(
        &self,
        identity: Identity,
        input: UpdateRoleInput,
    ) -> impl Future<Output = Result<Role, CoreError>> + Send;
}

pub trait RolePolicy: Send + Sync {
    fn can_create_role(
        &self,
        identity: &Identity,
        target_realm: &Realm,
    ) -> impl Future<Output = Result<bool, CoreError>> + Send;
    fn can_view_role(
        &self,
        identity: &Identity,
        target_realm: &Realm,
    ) -> impl Future<Output = Result<bool, CoreError>> + Send;
    fn can_update_role(
        &self,
        identity: &Identity,
        target_realm: &Realm,
    ) -> impl Future<Output = Result<bool, CoreError>> + Send;
    fn can_delete_role(
        &self,
        identity: &Identity,
        target_realm: &Realm,
    ) -> impl Future<Output = Result<bool, CoreError>> + Send;
    /// Whether the subject may put `permissions` on a role in `target_realm`.
    ///
    /// Separate from `can_create_role` / `can_update_role`: those decide
    /// whether roles may be edited at all, this one bounds *what* they may
    /// grant. Without it, `ManageRoles` alone escalates to `ManageRealm` by
    /// granting it to a role the subject already holds.
    fn can_grant_permissions(
        &self,
        identity: &Identity,
        target_realm: &Realm,
        permissions: &[String],
    ) -> impl Future<Output = Result<bool, CoreError>> + Send;
    /// Whether the subject may change or hand out a role of `client_id`.
    ///
    /// A role on the management client of a realm grants its permissions over
    /// that realm, while `can_grant_permissions` only knows what the subject
    /// holds on `target_realm`.
    fn can_change_client_role(
        &self,
        identity: &Identity,
        target_realm: &Realm,
        client_id: Option<Uuid>,
    ) -> impl Future<Output = Result<bool, CoreError>> + Send;
}

#[cfg_attr(any(test, feature = "mock"), mockall::automock)]
pub trait RoleRepository: Send + Sync {
    fn create(
        &self,
        payload: CreateRoleRequest,
    ) -> impl Future<Output = Result<Role, CoreError>> + Send;
    fn get_by_client_id(
        &self,
        client_id: Uuid,
    ) -> impl Future<Output = Result<Vec<Role>, CoreError>> + Send;
    fn get_by_id(
        &self,
        id: Uuid,
    ) -> impl Future<Output = Result<Option<Unscoped<Role>>, CoreError>> + Send;
    fn delete_by_id(
        &self,
        role: &Scoped<Role>,
    ) -> impl Future<Output = Result<(), CoreError>> + Send;

    fn list(
        &self,
        scope: &RealmScope,
        request: &PageRequest<RoleFilter, RoleSortField>,
    ) -> impl Future<Output = Result<Page<Role>, CoreError>> + Send;
    fn find_by_name(
        &self,
        name: String,
        realm_id: Uuid,
    ) -> impl Future<Output = Result<Option<Unscoped<Role>>, CoreError>> + Send;

    fn update_by_id(
        &self,
        role: &Scoped<Role>,
        payload: UpdateRoleRequest,
    ) -> impl Future<Output = Result<Role, CoreError>> + Send;

    fn update_permissions_by_id(
        &self,
        role: &Scoped<Role>,
        payload: UpdateRolePermissionsRequest,
    ) -> impl Future<Output = Result<Role, CoreError>> + Send;
}
