use std::collections::HashSet;
use std::sync::Arc;

use ferriskey_domain::auth::Identity;
use ferriskey_domain::client::ports::{ClientPolicy, ClientRepository};
use ferriskey_domain::common::app_errors::CoreError;
use ferriskey_domain::common::policies::Policy;
use ferriskey_domain::realm::Realm;
use ferriskey_domain::realm::ports::RealmPolicy;
use ferriskey_domain::realm::scope::RealmScope;
use ferriskey_domain::role::permission::Permissions;
use ferriskey_domain::role::ports::RolePolicy;
use ferriskey_domain::user::entities::User;
use ferriskey_domain::user::ports::{UserPolicy, UserRepository, UserRoleRepository};
use uuid::Uuid;

/// The RBAC engine FerrisKey ships today.
///
/// Resolves a principal to a set of [`Permissions`] and answers each
/// `can_*` question by testing that set against a fixed slice. The
/// per-domain `XxxPolicy` traits are implemented on this type from their own
/// crates — a local trait on a foreign type, so the orphan rule allows it.
#[derive(Clone, Debug)]
pub struct FerriskeyPolicy<U, C, UR>
where
    U: UserRepository,
    C: ClientRepository,
    UR: UserRoleRepository,
{
    user_repository: Arc<U>,
    client_repository: Arc<C>,
    user_role_repository: Arc<UR>,
}

impl<U, C, UR> FerriskeyPolicy<U, C, UR>
where
    U: UserRepository,
    C: ClientRepository,
    UR: UserRoleRepository,
{
    pub fn new(
        user_repository: Arc<U>,
        client_repository: Arc<C>,
        user_role_repository: Arc<UR>,
    ) -> Self {
        Self {
            user_repository,
            client_repository,
            user_role_repository,
        }
    }
}

impl<U, C, UR> Policy for FerriskeyPolicy<U, C, UR>
where
    U: UserRepository,
    C: ClientRepository,
    UR: UserRoleRepository,
{
    async fn get_user_from_identity(&self, identity: &Identity) -> Result<User, CoreError> {
        match identity {
            Identity::User(user) => Ok(user.clone()),
            Identity::Client(client) => {
                let service_account = self
                    .user_repository
                    .get_by_client_id(client.id)
                    .await
                    .map_err(|error| match error {
                        // A client without a service account holds no authority:
                        // that is a denial. Anything else is a failure to decide
                        // and propagates, per `ensure_policy`.
                        CoreError::NotFound => {
                            CoreError::Forbidden("client has no service account".to_string())
                        }
                        other => other,
                    })?;

                Ok(service_account.across_realms())
            }
        }
    }

    async fn get_permission_for_target_realm(
        &self,
        user: &User,
        target_realm: &Realm,
    ) -> Result<HashSet<Permissions>, CoreError> {
        let user_realm = user
            .realm
            .as_ref()
            .ok_or(CoreError::Forbidden("user has no realm".to_string()))?;

        if !self.can_access_realm(user_realm, target_realm) {
            return Err(CoreError::NotFound);
        }

        let mut permissions: HashSet<Permissions> = HashSet::new();

        if user_realm.name == "master" {
            let mirror_client_id = format!("{}-realm", target_realm.name);

            let user_scope = RealmScope::from_realm(user_realm.clone());

            let mirror_client = match self
                .client_repository
                .get_by_client_id(mirror_client_id, user_realm.id)
                .await
            {
                Ok(client) => Some(client.in_realm(&user_scope)?),
                Err(CoreError::NotFound) => None,
                Err(error) => return Err(error),
            };

            let targets_own_realm = user_realm.name == target_realm.name;

            let roles = self.user_role_repository.get_user_roles(user.id).await?;

            for role in roles {
                let role_grants_on_target = match role.client_id {
                    None => targets_own_realm,
                    Some(role_client_id) => mirror_client
                        .as_ref()
                        .is_some_and(|client| client.get().id == role_client_id),
                };

                if role_grants_on_target {
                    let role_permissions: HashSet<Permissions> = role
                        .permissions
                        .iter()
                        .filter_map(|p| Permissions::from_name(p))
                        .collect();

                    let permissions_as_vec: Vec<Permissions> =
                        role_permissions.into_iter().collect();
                    let permissions_bits = Permissions::to_bitfield(&permissions_as_vec);
                    let validated_permissions = Permissions::from_bitfield(permissions_bits);

                    permissions.extend(validated_permissions);
                }
            }
        } else {
            let user_permissions = self.get_user_permissions(user).await?;
            permissions.extend(user_permissions);
        }

        Ok(permissions)
    }

    async fn get_user_permissions(&self, user: &User) -> Result<HashSet<Permissions>, CoreError> {
        let roles = self.user_role_repository.get_user_roles(user.id).await?;

        let mut permissions: HashSet<Permissions> = HashSet::new();

        for role in roles {
            let role_permissions: HashSet<Permissions> = role
                .permissions
                .iter()
                .filter_map(|p| Permissions::from_name(p))
                .collect();

            let permissions_as_vec: Vec<Permissions> = role_permissions.into_iter().collect();
            let permissions_bits = Permissions::to_bitfield(&permissions_as_vec);
            let validated_permissions = Permissions::from_bitfield(permissions_bits);

            permissions.extend(validated_permissions);
        }

        Ok(permissions)
    }

    fn can_access_realm(&self, user_realm: &Realm, target_realm: &Realm) -> bool {
        user_realm.name == target_realm.name || user_realm.name == "master"
    }
}

impl<U, C, UR> UserPolicy for FerriskeyPolicy<U, C, UR>
where
    U: UserRepository,
    C: ClientRepository,
    UR: UserRoleRepository,
{
    async fn can_create_user(
        &self,
        identity: &Identity,
        target_realm: &Realm,
    ) -> Result<bool, CoreError> {
        let user = self.get_user_from_identity(identity).await?;

        let permissions = self
            .get_permission_for_target_realm(&user, target_realm)
            .await?;

        let has_permission = Permissions::has_one_of_permissions(
            &permissions,
            &[Permissions::ManageRealm, Permissions::ManageUsers],
        );

        Ok(has_permission)
    }

    async fn can_delete_user(
        &self,
        identity: &Identity,
        target_realm: &Realm,
    ) -> Result<bool, CoreError> {
        let user = self.get_user_from_identity(identity).await?;

        let permissions = self
            .get_permission_for_target_realm(&user, target_realm)
            .await?;

        let has_permission = Permissions::has_one_of_permissions(
            &permissions,
            &[
                Permissions::ManageRealm,
                Permissions::ManageUsers,
                Permissions::DeleteUsers,
            ],
        );

        Ok(has_permission)
    }

    async fn can_update_user(
        &self,
        identity: &Identity,
        target_realm: &Realm,
    ) -> Result<bool, CoreError> {
        let user = self.get_user_from_identity(identity).await?;

        let permissions = self
            .get_permission_for_target_realm(&user, target_realm)
            .await?;

        let has_permission = Permissions::has_one_of_permissions(
            &permissions,
            &[Permissions::ManageRealm, Permissions::ManageUsers],
        );

        Ok(has_permission)
    }

    async fn can_view_user(
        &self,
        identity: &Identity,
        target_realm: &Realm,
    ) -> Result<bool, CoreError> {
        let user = self.get_user_from_identity(identity).await?;

        let permissions = self
            .get_permission_for_target_realm(&user, target_realm)
            .await?;

        let has_permission = Permissions::has_one_of_permissions(
            &permissions,
            &[
                Permissions::ManageRealm,
                Permissions::ManageUsers,
                Permissions::ViewUsers,
            ],
        );

        Ok(has_permission)
    }

    async fn can_view_user_permissions(
        &self,
        identity: &Identity,
        target_realm: &Realm,
        target_user_id: uuid::Uuid,
    ) -> Result<bool, CoreError> {
        let user = self.get_user_from_identity(identity).await?;

        if user.id == target_user_id {
            return Ok(true);
        }

        let permissions = self
            .get_permission_for_target_realm(&user, target_realm)
            .await?;

        let has_permission = Permissions::has_one_of_permissions(
            &permissions,
            &[
                Permissions::ManageRealm,
                Permissions::ManageUsers,
                Permissions::ViewUsers,
            ],
        );

        Ok(has_permission)
    }

    async fn can_manage_user(
        &self,
        identity: &Identity,
        target_realm: &Realm,
        target: &User,
    ) -> Result<bool, CoreError> {
        let user = self.get_user_from_identity(identity).await?;

        let held = self
            .get_permission_for_target_realm(&user, target_realm)
            .await?;

        // Every role counts, mirror-client ones included: a master account
        // may hold authority over other realms through them.
        let target_permissions = self.get_user_permissions(target).await?;

        Ok(Permissions::covers(&held, &target_permissions))
    }
}

impl<U, C, UR> RealmPolicy for FerriskeyPolicy<U, C, UR>
where
    U: UserRepository,
    C: ClientRepository,
    UR: UserRoleRepository,
{
    async fn can_view_realm(
        &self,
        identity: &Identity,
        target_realm: &Realm,
    ) -> Result<bool, CoreError> {
        let user = self.get_user_from_identity(identity).await?;

        let permissions = self
            .get_permission_for_target_realm(&user, target_realm)
            .await?;

        let has_permission = Permissions::has_one_of_permissions(
            &permissions,
            &[
                Permissions::ManageRealm,
                Permissions::ManageRealm,
                Permissions::ViewRealm,
            ],
        );

        Ok(has_permission)
    }

    async fn can_create_realm(
        &self,
        identity: &Identity,
        target_realm: &Realm,
    ) -> Result<bool, CoreError> {
        let user = self.get_user_from_identity(identity).await?;

        let permissions = self
            .get_permission_for_target_realm(&user, target_realm)
            .await?;

        let has_permission =
            Permissions::has_one_of_permissions(&permissions, &[Permissions::ManageRealm]);

        Ok(has_permission)
    }

    async fn can_update_realm(
        &self,
        identity: &Identity,
        target_realm: &Realm,
    ) -> Result<bool, CoreError> {
        let user = self.get_user_from_identity(identity).await?;

        let permissions = self
            .get_permission_for_target_realm(&user, target_realm)
            .await?;

        let has_permission =
            Permissions::has_one_of_permissions(&permissions, &[Permissions::ManageRealm]);

        Ok(has_permission)
    }

    async fn can_delete_realm(
        &self,
        identity: &Identity,
        target_realm: &Realm,
    ) -> Result<bool, CoreError> {
        let user = self.get_user_from_identity(identity).await?;

        let permissions = self
            .get_permission_for_target_realm(&user, target_realm)
            .await?;

        let has_permission =
            Permissions::has_one_of_permissions(&permissions, &[Permissions::ManageRealm]);

        Ok(has_permission)
    }
}

impl<U, C, UR> RolePolicy for FerriskeyPolicy<U, C, UR>
where
    U: UserRepository,
    C: ClientRepository,
    UR: UserRoleRepository,
{
    async fn can_create_role(
        &self,
        identity: &Identity,
        target_realm: &Realm,
    ) -> Result<bool, CoreError> {
        let user = self.get_user_from_identity(identity).await?;

        let permissions = self
            .get_permission_for_target_realm(&user, target_realm)
            .await?;

        let has_permission = Permissions::has_one_of_permissions(
            &permissions,
            &[Permissions::ManageRealm, Permissions::ManageRoles],
        );

        Ok(has_permission)
    }

    async fn can_delete_role(
        &self,
        identity: &Identity,
        target_realm: &Realm,
    ) -> Result<bool, CoreError> {
        let user = self.get_user_from_identity(identity).await?;

        let permissions = self
            .get_permission_for_target_realm(&user, target_realm)
            .await?;

        let has_permission = Permissions::has_one_of_permissions(
            &permissions,
            &[Permissions::ManageRealm, Permissions::ManageRoles],
        );

        Ok(has_permission)
    }

    async fn can_update_role(
        &self,
        identity: &Identity,
        target_realm: &Realm,
    ) -> Result<bool, CoreError> {
        let user = self.get_user_from_identity(identity).await?;

        let permissions = self
            .get_permission_for_target_realm(&user, target_realm)
            .await?;

        let has_permission = Permissions::has_one_of_permissions(
            &permissions,
            &[Permissions::ManageRealm, Permissions::ManageRoles],
        );

        Ok(has_permission)
    }

    async fn can_view_role(
        &self,
        identity: &Identity,
        target_realm: &Realm,
    ) -> Result<bool, CoreError> {
        let user = self.get_user_from_identity(identity).await?;

        let permissions = self
            .get_permission_for_target_realm(&user, target_realm)
            .await?;

        let has_permission = Permissions::has_one_of_permissions(
            &permissions,
            // User administrators read roles to assign them, without being
            // allowed to change what a role grants.
            &[
                Permissions::ManageRealm,
                Permissions::ManageRoles,
                Permissions::ManageUsers,
                Permissions::ViewRoles,
            ],
        );

        Ok(has_permission)
    }

    async fn can_grant_permissions(
        &self,
        identity: &Identity,
        target_realm: &Realm,
        permissions: &[String],
    ) -> Result<bool, CoreError> {
        let user = self.get_user_from_identity(identity).await?;

        let held = self
            .get_permission_for_target_realm(&user, target_realm)
            .await?;

        Ok(Permissions::can_grant(&held, permissions))
    }

    async fn can_change_client_role(
        &self,
        identity: &Identity,
        target_realm: &Realm,
        client_id: Option<Uuid>,
    ) -> Result<bool, CoreError> {
        let Some(client_id) = client_id else {
            return Ok(true);
        };
        if target_realm.name != "master" {
            return Ok(true);
        }

        let scope = RealmScope::from_realm(target_realm.clone());
        let client = self
            .client_repository
            .get_by_id(target_realm.id, client_id)
            .await?
            .in_realm(&scope)?;
        let manages_another_realm = client.get().is_realm_management_client()
            && client.get().client_id != format!("{}-realm", target_realm.name);
        if !manages_another_realm {
            return Ok(true);
        }

        self.can_update_realm(identity, target_realm).await
    }
}

impl<U, C, UR> ClientPolicy for FerriskeyPolicy<U, C, UR>
where
    U: UserRepository,
    C: ClientRepository,
    UR: UserRoleRepository,
{
    async fn can_create_client(
        &self,
        identity: &Identity,
        target_realm: &Realm,
    ) -> Result<bool, CoreError> {
        let user = self.get_user_from_identity(identity).await?;

        let permissions = self
            .get_permission_for_target_realm(&user, target_realm)
            .await?;

        let has_permission = Permissions::has_one_of_permissions(
            &permissions,
            &[Permissions::ManageRealm, Permissions::ManageClients],
        );

        Ok(has_permission)
    }

    async fn can_delete_client(
        &self,
        identity: &Identity,
        target_realm: &Realm,
    ) -> Result<bool, CoreError> {
        let user = self.get_user_from_identity(identity).await?;

        let permissions = self
            .get_permission_for_target_realm(&user, target_realm)
            .await?;

        let has_permission = Permissions::has_one_of_permissions(
            &permissions,
            &[Permissions::ManageRealm, Permissions::ManageClients],
        );

        Ok(has_permission)
    }

    async fn can_update_client(
        &self,
        identity: &Identity,
        target_realm: &Realm,
    ) -> Result<bool, CoreError> {
        let user = self.get_user_from_identity(identity).await?;

        let permissions = self
            .get_permission_for_target_realm(&user, target_realm)
            .await?;

        let has_permission = Permissions::has_one_of_permissions(
            &permissions,
            &[Permissions::ManageRealm, Permissions::ManageClients],
        );

        Ok(has_permission)
    }

    async fn can_view_client(
        &self,
        identity: &Identity,
        target_realm: &Realm,
    ) -> Result<bool, CoreError> {
        let user = self.get_user_from_identity(identity).await?;

        let permissions = self
            .get_permission_for_target_realm(&user, target_realm)
            .await?;

        let has_permission = Permissions::has_one_of_permissions(
            &permissions,
            &[
                Permissions::ManageRealm,
                Permissions::ManageClients,
                Permissions::ViewClients,
            ],
        );

        Ok(has_permission)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use ferriskey_domain::client::entities::{Client, ClientType};
    use ferriskey_domain::client::ports::MockClientRepository;
    use ferriskey_domain::realm::RealmId;
    use ferriskey_domain::realm::scope::Unscoped;
    use ferriskey_domain::role::entities::Role;
    use ferriskey_domain::user::ports::{MockUserRepository, MockUserRoleRepository};
    use uuid::Uuid;

    fn make_realm(name: &str) -> Realm {
        Realm {
            id: RealmId::new(Uuid::new_v4()),
            name: name.to_string(),
            display_name: None,
            settings: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    fn make_user(realm: &Realm) -> User {
        User {
            id: Uuid::new_v4(),
            realm_id: realm.id,
            client_id: None,
            username: "caller".to_string(),
            firstname: None,
            lastname: None,
            email: None,
            email_verified: true,
            enabled: true,
            roles: None,
            realm: Some(realm.clone()),
            required_actions: vec![],
            created_at: Utc::now(),
            updated_at: Utc::now(),
            failed_login_attempts: 0,
            locked_until: None,
            first_failed_login_at: None,
            consecutive_lockouts: 0,
            first_lockout_at: None,
            permanently_locked: false,
            permanently_locked_at: None,
            locale: None,
            federation_provider_id: None,
        }
    }

    fn make_role(realm_id: RealmId, client_id: Option<Uuid>, permissions: Vec<String>) -> Role {
        Role {
            id: Uuid::new_v4(),
            name: "role".to_string(),
            description: None,
            permissions,
            realm_id,
            client_id,
            client: None,
            require_mfa: false,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    fn build_policy(
        user_role_repo: MockUserRoleRepository,
        client_repo: MockClientRepository,
    ) -> FerriskeyPolicy<MockUserRepository, MockClientRepository, MockUserRoleRepository> {
        FerriskeyPolicy::new(
            Arc::new(MockUserRepository::new()),
            Arc::new(client_repo),
            Arc::new(user_role_repo),
        )
    }

    #[tokio::test]
    async fn a_failing_role_lookup_propagates_instead_of_denying() {
        let realm = make_realm("tenant-a");
        let user = make_user(&realm);

        let mut user_role_repo = MockUserRoleRepository::new();
        user_role_repo
            .expect_get_user_roles()
            .times(1)
            .returning(|_| Box::pin(async { Err(CoreError::InternalServerError) }));

        let policy = build_policy(user_role_repo, MockClientRepository::new());

        let result = policy.get_permission_for_target_realm(&user, &realm).await;

        assert!(
            matches!(result, Err(CoreError::InternalServerError)),
            "a repository failure must propagate unchanged, got {result:?}"
        );
    }

    #[tokio::test]
    async fn master_user_with_only_a_foreign_tenant_mirror_role_gets_no_permission_on_master() {
        let master = make_realm("master");
        let tenant_mirror =
            Client::from_realm_and_client_id(master.id, "tenant-a-realm".to_string());
        let master_mirror = Client::from_realm_and_client_id(master.id, "master-realm".to_string());
        let user = make_user(&master);

        let malicious_role = make_role(
            master.id,
            Some(tenant_mirror.id),
            vec![Permissions::ManageRealm.name()],
        );

        let mut user_role_repo = MockUserRoleRepository::new();
        user_role_repo
            .expect_get_user_roles()
            .times(1)
            .returning(move |_| {
                let role = malicious_role.clone();
                Box::pin(async move { Ok(vec![role]) })
            });

        let mut client_repo = MockClientRepository::new();
        client_repo
            .expect_get_by_client_id()
            .times(0..=1)
            .returning(move |_, _| {
                let client = master_mirror.clone();
                Box::pin(async move { Ok(Unscoped::new(client)) })
            });

        let policy = build_policy(user_role_repo, client_repo);

        let permissions = policy
            .get_permission_for_target_realm(&user, &master)
            .await
            .expect("policy lookup should succeed");

        assert!(
            permissions.is_empty(),
            "a master user holding only a foreign tenant mirror role must gain no permission on master, got {permissions:?}"
        );
    }

    #[tokio::test]
    async fn master_user_with_a_tenant_mirror_role_can_manage_that_tenant() {
        let master = make_realm("master");
        let tenant = make_realm("tenant-a");
        let tenant_mirror =
            Client::from_realm_and_client_id(master.id, "tenant-a-realm".to_string());
        let user = make_user(&master);

        let delegated_role = make_role(
            master.id,
            Some(tenant_mirror.id),
            vec![Permissions::ManageRealm.name()],
        );

        let mut user_role_repo = MockUserRoleRepository::new();
        user_role_repo
            .expect_get_user_roles()
            .times(1)
            .returning(move |_| {
                let role = delegated_role.clone();
                Box::pin(async move { Ok(vec![role]) })
            });

        let mut client_repo = MockClientRepository::new();
        client_repo
            .expect_get_by_client_id()
            .times(0..=1)
            .returning(move |_, _| {
                let client = tenant_mirror.clone();
                Box::pin(async move { Ok(Unscoped::new(client)) })
            });

        let policy = build_policy(user_role_repo, client_repo);

        let permissions = policy
            .get_permission_for_target_realm(&user, &tenant)
            .await
            .expect("policy lookup should succeed");

        assert!(
            permissions.contains(&Permissions::ManageRealm),
            "a master user holding the tenant-a mirror role must manage tenant-a, got {permissions:?}"
        );
    }

    #[tokio::test]
    async fn only_a_master_administrator_changes_roles_of_another_realms_management_client() {
        for (realm_name, client_id, held, allowed) in [
            ("master", "tenant-a-realm", Permissions::ManageRoles, false),
            ("master", "tenant-a-realm", Permissions::ManageRealm, true),
            ("master", "master-realm", Permissions::ManageRoles, true),
            ("master", "billing", Permissions::ManageRoles, true),
            ("tenant-a", "billing-realm", Permissions::ManageRoles, true),
        ] {
            let realm = make_realm(realm_name);
            let user = make_user(&realm);
            let mut client = Client::from_realm_and_client_id(realm.id, client_id.to_string());
            client.client_type = ClientType::Confidential;
            let target = client.id;
            let caller_role = make_role(realm.id, None, vec![held.name()]);
            let mut user_role_repo = MockUserRoleRepository::new();
            user_role_repo.expect_get_user_roles().returning(move |_| {
                let role = caller_role.clone();
                Box::pin(async move { Ok(vec![role]) })
            });
            let mut client_repo = MockClientRepository::new();
            client_repo
                .expect_get_by_client_id()
                .returning(|_, _| Box::pin(async { Err(CoreError::NotFound) }));
            client_repo.expect_get_by_id().returning(move |_, _| {
                let client = client.clone();
                Box::pin(async move { Ok(Unscoped::new(client)) })
            });
            let policy = build_policy(user_role_repo, client_repo);

            let decision = policy
                .can_change_client_role(&Identity::User(user), &realm, Some(target))
                .await
                .expect("a decision");

            assert_eq!(decision, allowed, "{client_id} in {realm_name}, {held:?}");
        }
    }

    #[tokio::test]
    async fn bootstrap_master_admin_keeps_manage_realm_on_master() {
        let master = make_realm("master");
        let master_mirror = Client::from_realm_and_client_id(master.id, "master-realm".to_string());
        let user = make_user(&master);

        let admin_role = make_role(
            master.id,
            Some(master_mirror.id),
            vec![Permissions::ManageRealm.name()],
        );

        let mut user_role_repo = MockUserRoleRepository::new();
        user_role_repo
            .expect_get_user_roles()
            .times(1)
            .returning(move |_| {
                let role = admin_role.clone();
                Box::pin(async move { Ok(vec![role]) })
            });

        let mut client_repo = MockClientRepository::new();
        client_repo
            .expect_get_by_client_id()
            .times(0..=1)
            .returning(move |_, _| {
                let client = master_mirror.clone();
                Box::pin(async move { Ok(Unscoped::new(client)) })
            });

        let policy = build_policy(user_role_repo, client_repo);

        let permissions = policy
            .get_permission_for_target_realm(&user, &master)
            .await
            .expect("policy lookup should succeed");

        assert!(
            permissions.contains(&Permissions::ManageRealm),
            "the bootstrap admin (role on the master-realm client) must keep ManageRealm on master, got {permissions:?}"
        );
    }
}
