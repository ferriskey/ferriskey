use std::sync::Arc;

use crate::entities::{PortalTheme, PortalThemeConfig, PortalThemeFilter, PortalThemeSortField};
use crate::ports::{
    CreateThemeInput, GetThemeByIdInput, GetThemeInput, ListThemesInput, PortalThemePolicy,
    PortalThemeRepository, PortalThemeService, UpdateThemeInput, UpdateThemeMetadataInput,
    UpdateThemePageInput,
};
use crate::validation::{validate_pages, validate_tree};
use ferriskey_authz::FerriskeyPolicy;
use ferriskey_domain::auth::Identity;
use ferriskey_domain::client::ports::ClientRepository;
use ferriskey_domain::common::app_errors::CoreError;
use ferriskey_domain::common::brand_panel::ensure_brand_panels_valid;
use ferriskey_domain::common::builder_tree::ensure_stylesheet_safe;
use ferriskey_domain::common::pagination::{Page, PageRequest};
use ferriskey_domain::common::policies::ensure_policy;
use ferriskey_domain::realm::ports::RealmRepository;
use ferriskey_domain::realm::scope::{RealmScope, Scoped, UnscopedOption};
use ferriskey_domain::user::ports::{UserRepository, UserRoleRepository};

#[derive(Clone, Debug)]
pub struct PortalThemeServiceImpl<R, U, C, UR, PT>
where
    R: RealmRepository,
    U: UserRepository,
    C: ClientRepository,
    UR: UserRoleRepository,
    PT: PortalThemeRepository,
{
    pub(crate) realm_repository: Arc<R>,
    pub(crate) portal_theme_repository: Arc<PT>,
    pub(crate) policy: Arc<FerriskeyPolicy<U, C, UR>>,
}

impl<R, U, C, UR, PT> PortalThemeServiceImpl<R, U, C, UR, PT>
where
    R: RealmRepository,
    U: UserRepository,
    C: ClientRepository,
    UR: UserRoleRepository,
    PT: PortalThemeRepository,
{
    pub fn new(
        realm_repository: Arc<R>,
        portal_theme_repository: Arc<PT>,
        policy: Arc<FerriskeyPolicy<U, C, UR>>,
    ) -> Self {
        Self {
            realm_repository,
            portal_theme_repository,
            policy,
        }
    }
}

impl<R, U, C, UR, PT> PortalThemeService for PortalThemeServiceImpl<R, U, C, UR, PT>
where
    R: RealmRepository,
    U: UserRepository,
    C: ClientRepository,
    UR: UserRoleRepository,
    PT: PortalThemeRepository,
{
    async fn get_theme(
        &self,
        identity: Identity,
        input: GetThemeInput,
    ) -> Result<PortalThemeConfig, CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;

        ensure_policy(
            self.policy.can_view_theme(&identity, scope.realm()).await,
            "insufficient permissions",
        )?;

        let stored = self
            .portal_theme_repository
            .get_by_realm(scope.id().into())
            .await?;

        Ok(stored.map(|b| b.config).unwrap_or_default())
    }

    async fn update_theme(
        &self,
        identity: Identity,
        input: UpdateThemeInput,
    ) -> Result<PortalTheme, CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;

        ensure_policy(
            self.policy.can_manage_theme(&identity, scope.realm()).await,
            "insufficient permissions",
        )?;

        self.portal_theme_repository
            .upsert(scope.id().into(), input.config)
            .await
    }

    async fn get_public_theme(&self, input: GetThemeInput) -> Result<PortalThemeConfig, CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;

        let stored = self
            .portal_theme_repository
            .get_by_realm(scope.id().into())
            .await?;

        Ok(stored.map(|b| b.config).unwrap_or_default())
    }

    async fn list_themes(
        &self,
        identity: Identity,
        realm_name: String,
        request: PageRequest<PortalThemeFilter, PortalThemeSortField>,
    ) -> Result<Page<PortalTheme>, CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &realm_name).await?;

        ensure_policy(
            self.policy.can_view_theme(&identity, scope.realm()).await,
            "insufficient permissions",
        )?;

        self.portal_theme_repository.list(&scope, &request).await
    }

    async fn get_theme_by_id(
        &self,
        identity: Identity,
        input: GetThemeByIdInput,
    ) -> Result<PortalTheme, CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;

        ensure_policy(
            self.policy.can_view_theme(&identity, scope.realm()).await,
            "insufficient permissions",
        )?;

        self.portal_theme_repository
            .get_by_id(scope.id().into(), input.theme_id)
            .await?
            .in_realm(&scope)?
            .map(Scoped::into_inner)
            .ok_or(CoreError::NotFound)
    }

    async fn create_theme(
        &self,
        identity: Identity,
        input: CreateThemeInput,
    ) -> Result<PortalTheme, CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;

        ensure_policy(
            self.policy.can_manage_theme(&identity, scope.realm()).await,
            "insufficient permissions",
        )?;

        self.portal_theme_repository
            .create(scope.id().into(), input.name, input.layout_id, input.config)
            .await
    }

    async fn update_theme_metadata(
        &self,
        identity: Identity,
        input: UpdateThemeMetadataInput,
    ) -> Result<PortalTheme, CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;

        ensure_policy(
            self.policy.can_manage_theme(&identity, scope.realm()).await,
            "insufficient permissions",
        )?;

        let theme = self
            .portal_theme_repository
            .get_by_id(scope.id().into(), input.theme_id)
            .await?
            .in_realm(&scope)?
            .ok_or(CoreError::NotFound)?;

        self.portal_theme_repository
            .update_metadata(&theme, input.name, input.layout_id, input.config)
            .await
    }

    async fn update_theme_page(
        &self,
        identity: Identity,
        input: UpdateThemePageInput,
    ) -> Result<PortalTheme, CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;

        ensure_policy(
            self.policy.can_manage_theme(&identity, scope.realm()).await,
            "insufficient permissions",
        )?;

        ensure_stylesheet_safe(&input.tree)?;
        ensure_brand_panels_valid(&input.tree)?;

        // Required-block validation only applies to the currently active
        // theme: a draft can be saved with any tree (validation runs at
        // activation), but the live theme must always satisfy requirements
        // because the public portal already renders it.
        let active_theme = self
            .portal_theme_repository
            .get_active(scope.id().into())
            .await?;
        if active_theme
            .as_ref()
            .map(|t| t.id == input.theme_id)
            .unwrap_or(false)
        {
            validate_tree(input.page_type, &input.tree).map_err(|missing| {
                CoreError::PortalThemePageInvalid(
                    serde_json::to_string(&missing).unwrap_or_else(|_| "{}".to_string()),
                )
            })?;
        }

        let theme = self
            .portal_theme_repository
            .get_by_id(scope.id().into(), input.theme_id)
            .await?
            .in_realm(&scope)?
            .ok_or(CoreError::NotFound)?;

        self.portal_theme_repository
            .update_page(&theme, input.page_type, input.tree)
            .await
    }

    async fn activate_theme(
        &self,
        identity: Identity,
        input: GetThemeByIdInput,
    ) -> Result<(), CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;

        ensure_policy(
            self.policy.can_manage_theme(&identity, scope.realm()).await,
            "insufficient permissions",
        )?;

        // Validate every page tree before flipping the active flag: once a
        // theme goes live the public portal renders it immediately, so a
        // missing required block would break authentication.
        let theme = self
            .portal_theme_repository
            .get_by_id(scope.id().into(), input.theme_id)
            .await?
            .in_realm(&scope)?
            .ok_or(CoreError::NotFound)?;

        validate_pages(|pt| theme.get().pages.get(pt).clone()).map_err(|missing| {
            CoreError::PortalThemeInvalidForActivation(
                serde_json::to_string(&missing).unwrap_or_else(|_| "[]".to_string()),
            )
        })?;

        self.portal_theme_repository.activate(&theme).await
    }

    async fn deactivate_theme(
        &self,
        identity: Identity,
        input: ListThemesInput,
    ) -> Result<(), CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;

        ensure_policy(
            self.policy.can_manage_theme(&identity, scope.realm()).await,
            "insufficient permissions",
        )?;

        self.portal_theme_repository.deactivate(&scope).await
    }

    async fn delete_theme(
        &self,
        identity: Identity,
        input: GetThemeByIdInput,
    ) -> Result<(), CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;

        ensure_policy(
            self.policy.can_manage_theme(&identity, scope.realm()).await,
            "insufficient permissions",
        )?;

        if let Some(active) = self
            .portal_theme_repository
            .get_active(scope.id().into())
            .await?
            && active.id == input.theme_id
        {
            return Err(CoreError::PortalThemeActive);
        }

        let theme = self
            .portal_theme_repository
            .get_by_id(scope.id().into(), input.theme_id)
            .await?
            .in_realm(&scope)?
            .ok_or(CoreError::NotFound)?;

        self.portal_theme_repository.delete(&theme).await
    }

    async fn get_active_theme(
        &self,
        input: ListThemesInput,
    ) -> Result<Option<PortalTheme>, CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;

        self.portal_theme_repository
            .get_active(scope.id().into())
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ports::MockPortalThemeRepository;
    use chrono::Utc;
    use ferriskey_domain::client::ports::MockClientRepository;
    use ferriskey_domain::realm::scope::Unscoped;
    use ferriskey_domain::realm::{Realm, ports::MockRealmRepository};
    use ferriskey_domain::role::entities::Role;
    use ferriskey_domain::user::{
        entities::User,
        ports::{MockUserRepository, MockUserRoleRepository},
    };
    use uuid::Uuid;

    fn test_realm() -> Realm {
        Realm {
            id: Uuid::new_v4().into(),
            name: "test-realm".to_string(),
            display_name: None,
            settings: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    fn test_user(realm: &Realm) -> User {
        User {
            id: Uuid::new_v4(),
            realm_id: realm.id,
            username: "admin".to_string(),
            firstname: Some("Admin".to_string()),
            lastname: Some("User".to_string()),
            email: Some("admin@test.com".to_string()),
            email_verified: true,
            enabled: true,
            roles: None,
            realm: Some(realm.clone()),
            client_id: None,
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

    fn admin_role(realm: &Realm) -> Role {
        Role {
            id: Uuid::new_v4(),
            name: "admin".to_string(),
            description: None,
            permissions: vec!["manage_realm".to_string()],
            realm_id: realm.id,
            client_id: None,
            client: None,
            require_mfa: false,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    fn empty_role(realm: &Realm) -> Role {
        Role {
            id: Uuid::new_v4(),
            name: "viewer".to_string(),
            description: None,
            permissions: vec![],
            realm_id: realm.id,
            client_id: None,
            client: None,
            require_mfa: false,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    fn stored_theme(realm: &Realm, config: PortalThemeConfig) -> PortalTheme {
        PortalTheme {
            id: Uuid::new_v4(),
            realm_id: realm.id,
            name: "Default".to_string(),
            layout_id: None,
            config,
            pages: Default::default(),
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    fn build_service(
        realm_repo: MockRealmRepository,
        user_repo: MockUserRepository,
        user_role_repo: MockUserRoleRepository,
        theme_repo: MockPortalThemeRepository,
    ) -> PortalThemeServiceImpl<
        MockRealmRepository,
        MockUserRepository,
        MockClientRepository,
        MockUserRoleRepository,
        MockPortalThemeRepository,
    > {
        let client_repo = MockClientRepository::new();
        let policy = Arc::new(FerriskeyPolicy::new(
            Arc::new(user_repo),
            Arc::new(client_repo),
            Arc::new(user_role_repo),
        ));
        PortalThemeServiceImpl::new(Arc::new(realm_repo), Arc::new(theme_repo), policy)
    }

    #[tokio::test]
    async fn update_theme_forbidden_when_policy_denies() {
        let realm = test_realm();
        let user = test_user(&realm);

        let mut realm_repo = MockRealmRepository::new();
        let realm_clone = realm.clone();
        realm_repo.expect_get_by_name().returning(move |_| {
            let r = realm_clone.clone();
            Box::pin(async move { Ok(Some(r)) })
        });

        let mut user_repo = MockUserRepository::new();
        let user_clone = user.clone();
        user_repo.expect_get_by_id().returning(move |_| {
            let u = user_clone.clone();
            Box::pin(async move { Ok(Unscoped::new(u)) })
        });

        let mut user_role_repo = MockUserRoleRepository::new();
        let realm_for_roles = realm.clone();
        user_role_repo.expect_get_user_roles().returning(move |_| {
            let r = realm_for_roles.clone();
            Box::pin(async move { Ok(vec![empty_role(&r)]) })
        });

        let theme_repo = MockPortalThemeRepository::new();

        let service = build_service(realm_repo, user_repo, user_role_repo, theme_repo);

        let result = service
            .update_theme(
                Identity::User(user),
                UpdateThemeInput {
                    realm_name: realm.name.clone(),
                    config: PortalThemeConfig::default(),
                },
            )
            .await;

        assert!(matches!(result, Err(CoreError::Forbidden(_))));
    }

    #[tokio::test]
    async fn update_theme_upserts_when_allowed() {
        let realm = test_realm();
        let user = test_user(&realm);
        let mut new_config = PortalThemeConfig::default();
        new_config.colors.primary_button = "#ff00aa".to_string();

        let mut realm_repo = MockRealmRepository::new();
        let realm_clone = realm.clone();
        realm_repo.expect_get_by_name().returning(move |_| {
            let r = realm_clone.clone();
            Box::pin(async move { Ok(Some(r)) })
        });

        let mut user_repo = MockUserRepository::new();
        let user_clone = user.clone();
        user_repo.expect_get_by_id().returning(move |_| {
            let u = user_clone.clone();
            Box::pin(async move { Ok(Unscoped::new(u)) })
        });

        let mut user_role_repo = MockUserRoleRepository::new();
        let realm_for_roles = realm.clone();
        user_role_repo.expect_get_user_roles().returning(move |_| {
            let r = realm_for_roles.clone();
            Box::pin(async move { Ok(vec![admin_role(&r)]) })
        });

        let mut theme_repo = MockPortalThemeRepository::new();
        let realm_for_repo = realm.clone();
        theme_repo
            .expect_upsert()
            .returning(move |_realm_id, config| {
                let stored = stored_theme(&realm_for_repo, config);
                Box::pin(async move { Ok(stored) })
            });

        let service = build_service(realm_repo, user_repo, user_role_repo, theme_repo);

        let result = service
            .update_theme(
                Identity::User(user),
                UpdateThemeInput {
                    realm_name: realm.name.clone(),
                    config: new_config.clone(),
                },
            )
            .await
            .expect("upsert should succeed");

        assert_eq!(result.config, new_config);
    }

    #[tokio::test]
    async fn get_theme_returns_default_when_repo_empty() {
        let realm = test_realm();
        let user = test_user(&realm);

        let mut realm_repo = MockRealmRepository::new();
        let realm_clone = realm.clone();
        realm_repo.expect_get_by_name().returning(move |_| {
            let r = realm_clone.clone();
            Box::pin(async move { Ok(Some(r)) })
        });

        let mut user_repo = MockUserRepository::new();
        let user_clone = user.clone();
        user_repo.expect_get_by_id().returning(move |_| {
            let u = user_clone.clone();
            Box::pin(async move { Ok(Unscoped::new(u)) })
        });

        let mut user_role_repo = MockUserRoleRepository::new();
        let realm_for_roles = realm.clone();
        user_role_repo.expect_get_user_roles().returning(move |_| {
            let r = realm_for_roles.clone();
            Box::pin(async move { Ok(vec![admin_role(&r)]) })
        });

        let mut theme_repo = MockPortalThemeRepository::new();
        theme_repo
            .expect_get_by_realm()
            .returning(|_| Box::pin(async { Ok(None) }));

        let service = build_service(realm_repo, user_repo, user_role_repo, theme_repo);

        let result = service
            .get_theme(
                Identity::User(user),
                GetThemeInput {
                    realm_name: realm.name.clone(),
                },
            )
            .await
            .expect("get should succeed");

        assert_eq!(result, PortalThemeConfig::default());
    }

    #[tokio::test]
    async fn get_theme_returns_stored_config() {
        let realm = test_realm();
        let user = test_user(&realm);
        let mut stored_config = PortalThemeConfig::default();
        stored_config.borders.button_radius = 12;

        let mut realm_repo = MockRealmRepository::new();
        let realm_clone = realm.clone();
        realm_repo.expect_get_by_name().returning(move |_| {
            let r = realm_clone.clone();
            Box::pin(async move { Ok(Some(r)) })
        });

        let mut user_repo = MockUserRepository::new();
        let user_clone = user.clone();
        user_repo.expect_get_by_id().returning(move |_| {
            let u = user_clone.clone();
            Box::pin(async move { Ok(Unscoped::new(u)) })
        });

        let mut user_role_repo = MockUserRoleRepository::new();
        let realm_for_roles = realm.clone();
        user_role_repo.expect_get_user_roles().returning(move |_| {
            let r = realm_for_roles.clone();
            Box::pin(async move { Ok(vec![admin_role(&r)]) })
        });

        let mut theme_repo = MockPortalThemeRepository::new();
        let realm_for_repo = realm.clone();
        let stored_clone = stored_config.clone();
        theme_repo.expect_get_by_realm().returning(move |_| {
            let stored = stored_theme(&realm_for_repo, stored_clone.clone());
            Box::pin(async move { Ok(Some(stored)) })
        });

        let service = build_service(realm_repo, user_repo, user_role_repo, theme_repo);

        let result = service
            .get_theme(
                Identity::User(user),
                GetThemeInput {
                    realm_name: realm.name.clone(),
                },
            )
            .await
            .expect("get should succeed");

        assert_eq!(result, stored_config);
    }

    #[tokio::test]
    async fn get_public_theme_skips_policy_and_returns_default_when_empty() {
        let realm = test_realm();

        let mut realm_repo = MockRealmRepository::new();
        let realm_clone = realm.clone();
        realm_repo.expect_get_by_name().returning(move |_| {
            let r = realm_clone.clone();
            Box::pin(async move { Ok(Some(r)) })
        });

        let user_repo = MockUserRepository::new();
        let user_role_repo = MockUserRoleRepository::new();

        let mut theme_repo = MockPortalThemeRepository::new();
        theme_repo
            .expect_get_by_realm()
            .returning(|_| Box::pin(async { Ok(None) }));

        let service = build_service(realm_repo, user_repo, user_role_repo, theme_repo);

        let result = service
            .get_public_theme(GetThemeInput {
                realm_name: realm.name.clone(),
            })
            .await
            .expect("public get should succeed");

        assert_eq!(result, PortalThemeConfig::default());
    }

    #[tokio::test]
    async fn get_public_theme_returns_stored_config_without_auth() {
        let realm = test_realm();
        let mut stored_config = PortalThemeConfig::default();
        stored_config.colors.primary_button = "#abcdef".to_string();

        let mut realm_repo = MockRealmRepository::new();
        let realm_clone = realm.clone();
        realm_repo.expect_get_by_name().returning(move |_| {
            let r = realm_clone.clone();
            Box::pin(async move { Ok(Some(r)) })
        });

        let user_repo = MockUserRepository::new();
        let user_role_repo = MockUserRoleRepository::new();

        let mut theme_repo = MockPortalThemeRepository::new();
        let realm_for_repo = realm.clone();
        let stored_clone = stored_config.clone();
        theme_repo.expect_get_by_realm().returning(move |_| {
            let stored = stored_theme(&realm_for_repo, stored_clone.clone());
            Box::pin(async move { Ok(Some(stored)) })
        });

        let service = build_service(realm_repo, user_repo, user_role_repo, theme_repo);

        let result = service
            .get_public_theme(GetThemeInput {
                realm_name: realm.name.clone(),
            })
            .await
            .expect("public get should succeed");

        assert_eq!(result, stored_config);
    }

    fn build_active_theme_repo(realm: &Realm, active_theme_id: Uuid) -> MockPortalThemeRepository {
        use crate::entities::PortalThemePages;

        let mut theme_repo = MockPortalThemeRepository::new();
        let realm_for_active = realm.clone();
        theme_repo.expect_get_active().returning(move |_| {
            let theme = PortalTheme {
                id: active_theme_id,
                realm_id: realm_for_active.id,
                name: "Active".to_string(),
                layout_id: None,
                config: PortalThemeConfig::default(),
                pages: PortalThemePages::default(),
                created_at: Utc::now(),
                updated_at: Utc::now(),
            };
            Box::pin(async move { Ok(Some(theme)) })
        });
        theme_repo
    }

    #[tokio::test]
    async fn update_theme_page_accepts_invalid_tree_for_inactive_theme() {
        use crate::entities::{PortalPageType, PortalThemePages};
        use serde_json::json;

        let realm = test_realm();
        let user = test_user(&realm);

        let mut realm_repo = MockRealmRepository::new();
        let realm_clone = realm.clone();
        realm_repo.expect_get_by_name().returning(move |_| {
            let r = realm_clone.clone();
            Box::pin(async move { Ok(Some(r)) })
        });

        let mut user_repo = MockUserRepository::new();
        let user_clone = user.clone();
        user_repo.expect_get_by_id().returning(move |_| {
            let u = user_clone.clone();
            Box::pin(async move { Ok(Unscoped::new(u)) })
        });

        let mut user_role_repo = MockUserRoleRepository::new();
        let realm_for_roles = realm.clone();
        user_role_repo.expect_get_user_roles().returning(move |_| {
            let r = realm_for_roles.clone();
            Box::pin(async move { Ok(vec![admin_role(&r)]) })
        });

        // Draft theme — the active theme has a *different* id, so validation
        // is skipped and the invalid tree gets persisted.
        let mut theme_repo = MockPortalThemeRepository::new();
        theme_repo
            .expect_get_active()
            .returning(|_| Box::pin(async { Ok(None) }));
        let realm_for_lookup = realm.clone();
        theme_repo.expect_get_by_id().returning(move |_, id| {
            let stored = PortalTheme {
                id,
                realm_id: realm_for_lookup.id,
                name: "Draft".to_string(),
                layout_id: None,
                config: PortalThemeConfig::default(),
                pages: PortalThemePages::default(),
                created_at: Utc::now(),
                updated_at: Utc::now(),
            };
            Box::pin(async move { Ok(Some(Unscoped::new(stored))) })
        });
        let realm_for_update = realm.clone();
        theme_repo
            .expect_update_page()
            .returning(move |theme, _, tree| {
                let theme_id = theme.get().id;
                let theme = PortalTheme {
                    id: theme_id,
                    realm_id: realm_for_update.id,
                    name: "Draft".to_string(),
                    layout_id: None,
                    config: PortalThemeConfig::default(),
                    pages: PortalThemePages {
                        login: tree,
                        ..Default::default()
                    },
                    created_at: Utc::now(),
                    updated_at: Utc::now(),
                };
                Box::pin(async move { Ok(theme) })
            });

        let service = build_service(realm_repo, user_repo, user_role_repo, theme_repo);

        let result = service
            .update_theme_page(
                Identity::User(user),
                UpdateThemePageInput {
                    realm_name: realm.name.clone(),
                    theme_id: Uuid::new_v4(),
                    page_type: PortalPageType::Login,
                    tree: json!([{ "type": "email_input" }]),
                },
            )
            .await;

        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn ghsa_6764_7226_gjxj_update_theme_page_refuses_an_unsafe_tree_before_any_write() {
        use crate::entities::PortalPageType;
        use serde_json::json;

        let realm = test_realm();
        let user = test_user(&realm);

        let mut realm_repo = MockRealmRepository::new();
        let realm_clone = realm.clone();
        realm_repo.expect_get_by_name().returning(move |_| {
            let r = realm_clone.clone();
            Box::pin(async move { Ok(Some(r)) })
        });

        let mut user_repo = MockUserRepository::new();
        let user_clone = user.clone();
        user_repo.expect_get_by_id().returning(move |_| {
            let u = user_clone.clone();
            Box::pin(async move { Ok(Unscoped::new(u)) })
        });

        let mut user_role_repo = MockUserRoleRepository::new();
        let realm_for_roles = realm.clone();
        user_role_repo.expect_get_user_roles().returning(move |_| {
            let r = realm_for_roles.clone();
            Box::pin(async move { Ok(vec![admin_role(&r)]) })
        });

        let service = build_service(
            realm_repo,
            user_repo,
            user_role_repo,
            MockPortalThemeRepository::new(),
        );

        let result = service
            .update_theme_page(
                Identity::User(user),
                UpdateThemePageInput {
                    realm_name: realm.name.clone(),
                    theme_id: Uuid::new_v4(),
                    page_type: PortalPageType::Login,
                    tree: json!([{
                        "id": "t1",
                        "type": "text",
                        "breakpoints": { "md": { "color": "red } button { color: red" } },
                        "children": []
                    }]),
                },
            )
            .await;

        assert!(matches!(result, Err(CoreError::PortalTreeUnsafeStyle(_))));
    }

    #[tokio::test]
    async fn update_theme_page_refuses_an_invalid_brand_panel_before_any_write() {
        use crate::entities::PortalPageType;
        use serde_json::json;

        let realm = test_realm();
        let user = test_user(&realm);

        let mut realm_repo = MockRealmRepository::new();
        let realm_clone = realm.clone();
        realm_repo.expect_get_by_name().returning(move |_| {
            let r = realm_clone.clone();
            Box::pin(async move { Ok(Some(r)) })
        });

        let mut user_repo = MockUserRepository::new();
        let user_clone = user.clone();
        user_repo.expect_get_by_id().returning(move |_| {
            let u = user_clone.clone();
            Box::pin(async move { Ok(Unscoped::new(u)) })
        });

        let mut user_role_repo = MockUserRoleRepository::new();
        let realm_for_roles = realm.clone();
        user_role_repo.expect_get_user_roles().returning(move |_| {
            let r = realm_for_roles.clone();
            Box::pin(async move { Ok(vec![admin_role(&r)]) })
        });

        let service = build_service(
            realm_repo,
            user_repo,
            user_role_repo,
            MockPortalThemeRepository::new(),
        );

        let result = service
            .update_theme_page(
                Identity::User(user),
                UpdateThemePageInput {
                    realm_name: realm.name.clone(),
                    theme_id: Uuid::new_v4(),
                    page_type: PortalPageType::Login,
                    tree: json!([{
                        "id": "p1",
                        "type": "brand_panel",
                        "props": { "placement": "left" },
                        "children": []
                    }]),
                },
            )
            .await;

        assert!(matches!(result, Err(CoreError::PortalTreeInvalidBlock(_))));
    }

    #[tokio::test]
    async fn update_theme_page_rejects_invalid_tree_when_theme_is_active() {
        use crate::entities::PortalPageType;
        use serde_json::json;

        let realm = test_realm();
        let user = test_user(&realm);
        let active_theme_id = Uuid::new_v4();

        let mut realm_repo = MockRealmRepository::new();
        let realm_clone = realm.clone();
        realm_repo.expect_get_by_name().returning(move |_| {
            let r = realm_clone.clone();
            Box::pin(async move { Ok(Some(r)) })
        });

        let mut user_repo = MockUserRepository::new();
        let user_clone = user.clone();
        user_repo.expect_get_by_id().returning(move |_| {
            let u = user_clone.clone();
            Box::pin(async move { Ok(Unscoped::new(u)) })
        });

        let mut user_role_repo = MockUserRoleRepository::new();
        let realm_for_roles = realm.clone();
        user_role_repo.expect_get_user_roles().returning(move |_| {
            let r = realm_for_roles.clone();
            Box::pin(async move { Ok(vec![admin_role(&r)]) })
        });

        let theme_repo = build_active_theme_repo(&realm, active_theme_id);
        let service = build_service(realm_repo, user_repo, user_role_repo, theme_repo);

        let result = service
            .update_theme_page(
                Identity::User(user),
                UpdateThemePageInput {
                    realm_name: realm.name.clone(),
                    theme_id: active_theme_id,
                    page_type: PortalPageType::Login,
                    tree: json!([{ "type": "email_input" }]),
                },
            )
            .await;

        assert!(matches!(result, Err(CoreError::PortalThemePageInvalid(_))));
    }

    #[tokio::test]
    async fn activate_theme_rejects_when_any_page_is_missing_required_blocks() {
        let realm = test_realm();
        let user = test_user(&realm);
        let theme_id = Uuid::new_v4();

        let mut realm_repo = MockRealmRepository::new();
        let realm_clone = realm.clone();
        realm_repo.expect_get_by_name().returning(move |_| {
            let r = realm_clone.clone();
            Box::pin(async move { Ok(Some(r)) })
        });

        let mut user_repo = MockUserRepository::new();
        let user_clone = user.clone();
        user_repo.expect_get_by_id().returning(move |_| {
            let u = user_clone.clone();
            Box::pin(async move { Ok(Unscoped::new(u)) })
        });

        let mut user_role_repo = MockUserRoleRepository::new();
        let realm_for_roles = realm.clone();
        user_role_repo.expect_get_user_roles().returning(move |_| {
            let r = realm_for_roles.clone();
            Box::pin(async move { Ok(vec![admin_role(&r)]) })
        });

        // Theme has default (empty) pages: every required block is missing.
        let mut theme_repo = MockPortalThemeRepository::new();
        let realm_for_get = realm.clone();
        theme_repo.expect_get_by_id().returning(move |_, id| {
            let theme = PortalTheme {
                id,
                realm_id: realm_for_get.id,
                name: "Draft".to_string(),
                layout_id: None,
                config: PortalThemeConfig::default(),
                pages: Default::default(),
                created_at: Utc::now(),
                updated_at: Utc::now(),
            };
            Box::pin(async move { Ok(Some(Unscoped::new(theme))) })
        });

        let service = build_service(realm_repo, user_repo, user_role_repo, theme_repo);

        let result = service
            .activate_theme(
                Identity::User(user),
                GetThemeByIdInput {
                    realm_name: realm.name.clone(),
                    theme_id,
                },
            )
            .await;

        assert!(matches!(
            result,
            Err(CoreError::PortalThemeInvalidForActivation(_))
        ));
    }

    fn listing_mocks(
        realm: &Realm,
        user: &User,
        role: Role,
    ) -> (
        MockRealmRepository,
        MockUserRepository,
        MockUserRoleRepository,
    ) {
        let mut realm_repo = MockRealmRepository::new();
        let realm_clone = realm.clone();
        realm_repo.expect_get_by_name().returning(move |_| {
            let r = realm_clone.clone();
            Box::pin(async move { Ok(Some(r)) })
        });

        let mut user_repo = MockUserRepository::new();
        let user_clone = user.clone();
        user_repo.expect_get_by_id().returning(move |_| {
            let u = user_clone.clone();
            Box::pin(async move { Ok(Unscoped::new(u)) })
        });

        let mut user_role_repo = MockUserRoleRepository::new();
        user_role_repo.expect_get_user_roles().returning(move |_| {
            let roles = vec![role.clone()];
            Box::pin(async move { Ok(roles) })
        });

        (realm_repo, user_repo, user_role_repo)
    }

    fn list_request() -> PageRequest<PortalThemeFilter, PortalThemeSortField> {
        PageRequest {
            filter: PortalThemeFilter {
                name: Some("brand".to_string()),
                layout_id: Some(Uuid::nil()),
                activatable: Some(true),
                ..PortalThemeFilter::default()
            },
            ..PageRequest::default()
        }
    }

    #[tokio::test]
    async fn list_themes_refuses_a_caller_without_rights_before_listing() {
        let realm = test_realm();
        let user = test_user(&realm);
        let (realm_repo, user_repo, user_role_repo) =
            listing_mocks(&realm, &user, empty_role(&realm));
        let mut theme_repo = MockPortalThemeRepository::new();
        theme_repo.expect_list().never();

        let service = build_service(realm_repo, user_repo, user_role_repo, theme_repo);

        let result = service
            .list_themes(Identity::User(user), realm.name.clone(), list_request())
            .await;

        assert!(
            matches!(result, Err(CoreError::Forbidden(_))),
            "got {result:?}"
        );
    }

    #[tokio::test]
    async fn list_themes_pages_the_resolved_realm_with_the_request() {
        let realm = test_realm();
        let realm_id = realm.id;
        let user = test_user(&realm);
        let (realm_repo, user_repo, user_role_repo) =
            listing_mocks(&realm, &user, admin_role(&realm));
        let listed = stored_theme(&realm, PortalThemeConfig::default());
        let expected_id = listed.id;
        let mut theme_repo = MockPortalThemeRepository::new();
        theme_repo
            .expect_list()
            .withf(move |scope, request| scope.id() == realm_id && *request == list_request())
            .times(1)
            .return_once(move |_, request| {
                let page = Page::new(vec![listed], 4, request.page, request.limit);
                Box::pin(async move { Ok(page) })
            });

        let service = build_service(realm_repo, user_repo, user_role_repo, theme_repo);

        let page = service
            .list_themes(Identity::User(user), realm.name.clone(), list_request())
            .await
            .expect("listing succeeds");

        assert_eq!(page.metadata().total, 4);
        assert_eq!(page.data()[0].id, expected_id);
    }

    #[tokio::test]
    async fn deactivate_theme_clears_the_active_theme_of_the_realm() {
        let realm = test_realm();
        let user = test_user(&realm);
        let (realm_repo, user_repo, user_role_repo) =
            listing_mocks(&realm, &user, admin_role(&realm));
        let mut theme_repo = MockPortalThemeRepository::new();
        let realm_id = realm.id;
        theme_repo
            .expect_deactivate()
            .withf(move |scope| scope.id() == realm_id)
            .times(1)
            .returning(|_| Box::pin(async { Ok(()) }));
        theme_repo.expect_get_active().never();
        theme_repo.expect_delete().never();

        let service = build_service(realm_repo, user_repo, user_role_repo, theme_repo);

        let result = service
            .deactivate_theme(
                Identity::User(user),
                ListThemesInput {
                    realm_name: realm.name.clone(),
                },
            )
            .await;

        assert!(result.is_ok(), "got {result:?}");
    }

    #[tokio::test]
    async fn deactivate_theme_refuses_a_caller_without_rights_before_clearing() {
        let realm = test_realm();
        let user = test_user(&realm);
        let (realm_repo, user_repo, user_role_repo) =
            listing_mocks(&realm, &user, empty_role(&realm));
        let mut theme_repo = MockPortalThemeRepository::new();
        theme_repo.expect_deactivate().never();

        let service = build_service(realm_repo, user_repo, user_role_repo, theme_repo);

        let result = service
            .deactivate_theme(
                Identity::User(user),
                ListThemesInput {
                    realm_name: realm.name.clone(),
                },
            )
            .await;

        assert!(
            matches!(result, Err(CoreError::Forbidden(_))),
            "got {result:?}"
        );
    }
}
