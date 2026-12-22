use std::sync::Arc;

use chrono::{DateTime, Utc};
use ferriskey_domain::client::commands::{ExpiredClientSecret, SecretRotation};
use ferriskey_domain::client::entities::{
    Client, ClientFilter, ClientRegistrationSource, ClientSortField,
};
use ferriskey_domain::client::ports::ClientRepository;
use ferriskey_domain::client::value_objects::{CreateClientRequest, UpdateClientRequest};
use ferriskey_domain::common::app_errors::CoreError;
use ferriskey_domain::common::pagination::{Page, PageRequest};
use ferriskey_domain::realm::RealmId;
use ferriskey_domain::realm::scope::{RealmScope, Scoped, Unscoped};
use ferriskey_domain::role::entities::{Role, RoleFilter, RoleSortField};
use ferriskey_domain::role::ports::RoleRepository;
use ferriskey_domain::role::value_objects::{
    CreateRoleRequest, UpdateRolePermissionsRequest, UpdateRoleRequest,
};
use ferriskey_domain::user::value_objects::CreateUserRequest;
use uuid::Uuid;

use super::change::Change;
use super::state::TokenState;
use crate::infrastructure::realm::cache::RealmCaches;

#[derive(Debug, Clone)]
pub struct InvalidatingRoleRepository<R> {
    inner: Arc<R>,
    state: Arc<TokenState>,
    realm_caches: Option<RealmCaches>,
}

impl<R> InvalidatingRoleRepository<R> {
    pub fn new(inner: Arc<R>, state: Arc<TokenState>) -> Self {
        Self {
            inner,
            state,
            realm_caches: None,
        }
    }

    pub fn with_realm_caches(mut self, realm_caches: RealmCaches) -> Self {
        self.realm_caches = Some(realm_caches);
        self
    }
}

impl<R: RoleRepository> RoleRepository for InvalidatingRoleRepository<R> {
    async fn create(&self, payload: CreateRoleRequest) -> Result<Role, CoreError> {
        self.inner.create(payload).await
    }

    async fn get_by_client_id(&self, client_id: Uuid) -> Result<Vec<Role>, CoreError> {
        self.inner.get_by_client_id(client_id).await
    }

    async fn get_by_id(&self, id: Uuid) -> Result<Option<Unscoped<Role>>, CoreError> {
        self.inner.get_by_id(id).await
    }

    async fn delete_by_id(&self, role: &Scoped<Role>) -> Result<(), CoreError> {
        let deleted = self.inner.delete_by_id(role).await;
        // Deleting a role can clear `realm_settings.password_login_exempt_role_id`
        // via `ON DELETE SET NULL`, so invalidate realm caches alongside subjects.
        if let Some(caches) = &self.realm_caches {
            caches.clear();
        }
        self.state.changed(Change::Everything).await;
        deleted
    }

    async fn list(
        &self,
        scope: &RealmScope,
        request: &PageRequest<RoleFilter, RoleSortField>,
    ) -> Result<Page<Role>, CoreError> {
        self.inner.list(scope, request).await
    }

    async fn find_by_name(
        &self,
        name: String,
        realm_id: Uuid,
    ) -> Result<Option<Unscoped<Role>>, CoreError> {
        self.inner.find_by_name(name, realm_id).await
    }

    async fn update_by_id(
        &self,
        role: &Scoped<Role>,
        payload: UpdateRoleRequest,
    ) -> Result<Role, CoreError> {
        let updated = self.inner.update_by_id(role, payload).await;
        self.state.changed(Change::Subjects).await;
        updated
    }

    async fn update_permissions_by_id(
        &self,
        role: &Scoped<Role>,
        payload: UpdateRolePermissionsRequest,
    ) -> Result<Role, CoreError> {
        let updated = self.inner.update_permissions_by_id(role, payload).await;
        self.state.changed(Change::Subjects).await;
        updated
    }
}

#[derive(Debug, Clone)]
pub struct InvalidatingClientRepository<R> {
    inner: R,
    state: Arc<TokenState>,
    realm_caches: Option<RealmCaches>,
}

impl<R> InvalidatingClientRepository<R> {
    pub fn new(inner: R, state: Arc<TokenState>) -> Self {
        Self {
            inner,
            state,
            realm_caches: None,
        }
    }

    pub fn with_realm_caches(mut self, realm_caches: RealmCaches) -> Self {
        self.realm_caches = Some(realm_caches);
        self
    }
}

impl<R: ClientRepository> ClientRepository for InvalidatingClientRepository<R> {
    async fn create_client(&self, data: CreateClientRequest) -> Result<Client, CoreError> {
        self.inner.create_client(data).await
    }

    async fn create_client_with_service_account(
        &self,
        data: CreateClientRequest,
        service_account: CreateUserRequest,
    ) -> Result<Client, CoreError> {
        self.inner
            .create_client_with_service_account(data, service_account)
            .await
    }

    async fn get_by_client_id(
        &self,
        client_id: String,
        realm_id: RealmId,
    ) -> Result<Unscoped<Client>, CoreError> {
        self.inner.get_by_client_id(client_id, realm_id).await
    }

    async fn get_by_id(&self, realm_id: RealmId, id: Uuid) -> Result<Unscoped<Client>, CoreError> {
        self.inner.get_by_id(realm_id, id).await
    }

    async fn get_by_realm_id(&self, realm_id: RealmId) -> Result<Vec<Client>, CoreError> {
        self.inner.get_by_realm_id(realm_id).await
    }

    async fn list(
        &self,
        scope: &RealmScope,
        request: &PageRequest<ClientFilter, ClientSortField>,
    ) -> Result<Page<Client>, CoreError> {
        self.inner.list(scope, request).await
    }

    async fn update_client(
        &self,
        client: &Scoped<Client>,
        data: UpdateClientRequest,
    ) -> Result<Client, CoreError> {
        let updated = self.inner.update_client(client, data).await;
        self.state.changed(Change::Subjects).await;
        updated
    }

    async fn delete_by_id(&self, client: &Scoped<Client>) -> Result<(), CoreError> {
        let deleted = self.inner.delete_by_id(client).await;
        // Deleting a client cascades to its roles, which can clear
        // `realm_settings.password_login_exempt_role_id` via `ON DELETE SET NULL`.
        if let Some(caches) = &self.realm_caches {
            caches.clear();
        }
        self.state.changed(Change::Everything).await;
        deleted
    }

    async fn count_by_source(
        &self,
        realm_id: RealmId,
        source: ClientRegistrationSource,
    ) -> Result<u64, CoreError> {
        self.inner.count_by_source(realm_id, source).await
    }

    async fn rotate_secret(
        &self,
        client: &Scoped<Client>,
        new_secret: String,
        grace_period: Option<chrono::Duration>,
    ) -> Result<SecretRotation, CoreError> {
        self.inner
            .rotate_secret(client, new_secret, grace_period)
            .await
    }

    async fn revoke_previous_secret(&self, client: &Scoped<Client>) -> Result<bool, CoreError> {
        self.inner.revoke_previous_secret(client).await
    }

    async fn expire_previous_secrets(
        &self,
        now: DateTime<Utc>,
    ) -> Result<Vec<ExpiredClientSecret>, CoreError> {
        self.inner.expire_previous_secrets(now).await
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use ferriskey_domain::authentication::entities::AuthProtocol;
    use ferriskey_domain::client::entities::{ClientConfig, ClientType};
    use ferriskey_domain::client::ports::MockClientRepository;
    use ferriskey_domain::role::ports::MockRoleRepository;

    use super::*;
    use crate::infrastructure::common::Retention;
    use crate::infrastructure::token_state::state::CachedSession;
    use crate::infrastructure::token_state::test_support::{role, scoped, synced_state};

    fn client() -> Client {
        Client::new(ClientConfig {
            realm_id: RealmId::default(),
            name: "console".to_string(),
            client_id: "console".to_string(),
            secret: None,
            enabled: true,
            protocol: AuthProtocol::OpenIdConnect,
            public_client: true,
            service_account_enabled: false,
            client_type: ClientType::Public,
            direct_access_grants_enabled: None,
            oauth_device_code_grant_enabled: None,
            token_exchange_enabled: None,
            access_token_lifetime: None,
            refresh_token_lifetime: None,
            id_token_lifetime: None,
            temporary_token_lifetime: None,
        })
    }

    fn rename_client() -> UpdateClientRequest {
        UpdateClientRequest {
            name: None,
            client_id: Some("renamed".to_string()),
            enabled: None,
            direct_access_grants_enabled: None,
            oauth_device_code_grant_enabled: None,
            token_exchange_enabled: None,
            require_pkce: None,
            require_pushed_authorization_requests: None,
            backchannel_logout_uri: None,
            backchannel_logout_session_required: None,
            access_token_lifetime: None,
            refresh_token_lifetime: None,
            id_token_lifetime: None,
            temporary_token_lifetime: None,
            maintenance_enabled: None,
            maintenance_reason: None,
            maintenance_session_strategy: None,
            consent_required: None,
            token_endpoint_auth_method: None,
            jwks: None,
            jwks_uri: None,
            certificate_subject: None,
            tls_client_certificate_bound_access_tokens: None,
        }
    }

    #[tokio::test]
    async fn every_role_write_announces_a_change() {
        let state = synced_state();
        let stored = role();
        let mut inner = MockRoleRepository::new();
        let returned = stored.clone();
        inner
            .expect_delete_by_id()
            .returning(|_| Box::pin(async { Ok(()) }));
        inner.expect_update_by_id().returning(move |_, _| {
            let role = returned.clone();
            Box::pin(async move { Ok(role) })
        });
        let returned = stored.clone();
        inner
            .expect_update_permissions_by_id()
            .returning(move |_, _| {
                let role = returned.clone();
                Box::pin(async move { Ok(role) })
            });
        let repository = InvalidatingRoleRepository::new(Arc::new(inner), state.clone());
        let target = scoped(stored);

        repository
            .update_by_id(
                &target,
                UpdateRoleRequest {
                    name: Some("renamed".to_string()),
                    description: None,
                    require_mfa: None,
                },
            )
            .await
            .expect("rename");
        assert_eq!(state.generation(), 1);
        repository
            .update_permissions_by_id(
                &target,
                UpdateRolePermissionsRequest {
                    permissions: Vec::new(),
                },
            )
            .await
            .expect("permissions");
        assert_eq!(state.generation(), 2);
        repository.delete_by_id(&target).await.expect("delete");
        assert_eq!(state.generation(), 3);
    }

    #[tokio::test]
    async fn a_role_read_does_not_announce_a_change() {
        let state = synced_state();
        let mut inner = MockRoleRepository::new();
        inner
            .expect_get_by_id()
            .returning(|_| Box::pin(async { Ok(None) }));
        let repository = InvalidatingRoleRepository::new(Arc::new(inner), state.clone());

        repository.get_by_id(Uuid::new_v4()).await.expect("read");

        assert_eq!(state.generation(), 0);
    }

    #[tokio::test]
    async fn every_client_write_announces_a_change() {
        let state = synced_state();
        let stored = client();
        let mut inner = MockClientRepository::new();
        let returned = stored.clone();
        inner.expect_update_client().returning(move |_, _| {
            let client = returned.clone();
            Box::pin(async move { Ok(client) })
        });
        inner
            .expect_delete_by_id()
            .returning(|_| Box::pin(async { Ok(()) }));
        let repository = InvalidatingClientRepository::new(inner, state.clone());
        let target = scoped(stored);

        repository
            .update_client(&target, rename_client())
            .await
            .expect("update");
        assert_eq!(state.generation(), 1);
        repository.delete_by_id(&target).await.expect("delete");
        assert_eq!(state.generation(), 2);
    }

    #[tokio::test]
    async fn deleting_a_client_empties_the_session_cache() {
        let state = synced_state();
        let mut inner = MockClientRepository::new();
        inner
            .expect_delete_by_id()
            .returning(|_| Box::pin(async { Ok(()) }));
        let repository = InvalidatingClientRepository::new(inner, state.clone());
        let session_id = Uuid::new_v4();
        let loads = AtomicUsize::new(0);
        let find_session = || async {
            state
                .sessions()
                .load(&session_id, || async {
                    loads.fetch_add(1, Ordering::SeqCst);
                    Ok::<_, String>((CachedSession::new(None), Retention::Keep))
                })
                .await
                .expect("load");
        };
        find_session().await;

        repository
            .delete_by_id(&scoped(client()))
            .await
            .expect("delete");
        find_session().await;

        assert_eq!(loads.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn a_failed_client_write_still_announces_a_change() {
        let state = synced_state();
        let mut inner = MockClientRepository::new();
        inner
            .expect_delete_by_id()
            .returning(|_| Box::pin(async { Err(CoreError::InternalServerError) }));
        let repository = InvalidatingClientRepository::new(inner, state.clone());

        let deleted = repository.delete_by_id(&scoped(client())).await;

        assert!(deleted.is_err());
        assert_eq!(state.generation(), 1);
    }

    #[tokio::test]
    async fn deleting_a_role_or_client_clears_realm_caches() {
        use std::time::Duration;

        use ferriskey_domain::realm::Realm;
        use ferriskey_domain::realm::ports::{MockRealmRepository, RealmRepository};

        use crate::infrastructure::realm::cache::CachedRealmRepository;

        let realm_loads = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&realm_loads);
        let mut realm_inner = MockRealmRepository::new();
        realm_inner.expect_get_by_name().returning(move |name| {
            counter.fetch_add(1, Ordering::SeqCst);
            let name = name.to_string();
            Box::pin(async move { Ok(Some(Realm::new(name))) })
        });
        let cached_realms = CachedRealmRepository::new(realm_inner, Duration::from_secs(60));
        let realm_caches = cached_realms.caches();

        let _ = cached_realms.get_by_name("acme").await.expect("first load");
        assert_eq!(realm_loads.load(Ordering::SeqCst), 1);

        let state = synced_state();
        let mut role_inner = MockRoleRepository::new();
        role_inner
            .expect_delete_by_id()
            .returning(|_| Box::pin(async { Ok(()) }));
        let role_repo = InvalidatingRoleRepository::new(Arc::new(role_inner), state.clone())
            .with_realm_caches(realm_caches.clone());
        role_repo
            .delete_by_id(&scoped(role()))
            .await
            .expect("delete role");

        let _ = cached_realms
            .get_by_name("acme")
            .await
            .expect("reloaded after role delete");
        assert_eq!(realm_loads.load(Ordering::SeqCst), 2);

        let mut client_inner = MockClientRepository::new();
        client_inner
            .expect_delete_by_id()
            .returning(|_| Box::pin(async { Ok(()) }));
        let client_repo =
            InvalidatingClientRepository::new(client_inner, state).with_realm_caches(realm_caches);
        client_repo
            .delete_by_id(&scoped(client()))
            .await
            .expect("delete client");

        let _ = cached_realms
            .get_by_name("acme")
            .await
            .expect("reloaded after client delete");
        assert_eq!(realm_loads.load(Ordering::SeqCst), 3);
    }
}
