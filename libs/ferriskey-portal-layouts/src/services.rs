use std::sync::Arc;

use crate::entities::{
    PortalLayout, PortalLayoutFilter, PortalLayoutListItem, PortalLayoutSortField, validate_tree,
};
use crate::ports::{
    CreateLayoutInput, GetLayoutInput, ImportLayoutInput, ListLayoutsInput, PortalLayoutsPolicy,
    PortalLayoutsRepository, PortalLayoutsService, UpdateLayoutInput,
};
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
pub struct PortalLayoutsServiceImpl<R, U, C, UR, PL>
where
    R: RealmRepository,
    U: UserRepository,
    C: ClientRepository,
    UR: UserRoleRepository,
    PL: PortalLayoutsRepository,
{
    pub(crate) realm_repository: Arc<R>,
    pub(crate) layouts_repository: Arc<PL>,
    pub(crate) policy: Arc<FerriskeyPolicy<U, C, UR>>,
}

impl<R, U, C, UR, PL> PortalLayoutsServiceImpl<R, U, C, UR, PL>
where
    R: RealmRepository,
    U: UserRepository,
    C: ClientRepository,
    UR: UserRoleRepository,
    PL: PortalLayoutsRepository,
{
    pub fn new(
        realm_repository: Arc<R>,
        layouts_repository: Arc<PL>,
        policy: Arc<FerriskeyPolicy<U, C, UR>>,
    ) -> Self {
        Self {
            realm_repository,
            layouts_repository,
            policy,
        }
    }
}

impl<R, U, C, UR, PL> PortalLayoutsService for PortalLayoutsServiceImpl<R, U, C, UR, PL>
where
    R: RealmRepository,
    U: UserRepository,
    C: ClientRepository,
    UR: UserRoleRepository,
    PL: PortalLayoutsRepository,
{
    async fn list_layouts(
        &self,
        identity: Identity,
        realm_name: String,
        request: PageRequest<PortalLayoutFilter, PortalLayoutSortField>,
    ) -> Result<Page<PortalLayoutListItem>, CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &realm_name).await?;

        ensure_policy(
            self.policy
                .can_manage_layouts(&identity, scope.realm())
                .await,
            "insufficient permissions",
        )?;

        self.layouts_repository.list(&scope, &request).await
    }

    async fn get_layout(
        &self,
        identity: Identity,
        input: GetLayoutInput,
    ) -> Result<PortalLayout, CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;

        ensure_policy(
            self.policy
                .can_manage_layouts(&identity, scope.realm())
                .await,
            "insufficient permissions",
        )?;

        self.layouts_repository
            .get_by_id(scope.id().into(), input.layout_id)
            .await?
            .in_realm(&scope)?
            .map(Scoped::into_inner)
            .ok_or(CoreError::NotFound)
    }

    async fn create_layout(
        &self,
        identity: Identity,
        input: CreateLayoutInput,
    ) -> Result<PortalLayout, CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;

        ensure_policy(
            self.policy
                .can_manage_layouts(&identity, scope.realm())
                .await,
            "insufficient permissions",
        )?;

        ensure_stylesheet_safe(&input.tree)?;
        ensure_brand_panels_valid(&input.tree)?;

        let realm_uuid: uuid::Uuid = scope.id().into();
        let existing_default = self.layouts_repository.get_default(realm_uuid).await?;
        let make_default = existing_default.is_none();

        self.layouts_repository
            .create(realm_uuid, input.name, input.tree, make_default)
            .await
    }

    async fn update_layout(
        &self,
        identity: Identity,
        input: UpdateLayoutInput,
    ) -> Result<PortalLayout, CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;

        ensure_policy(
            self.policy
                .can_manage_layouts(&identity, scope.realm())
                .await,
            "insufficient permissions",
        )?;

        ensure_stylesheet_safe(&input.tree)?;
        ensure_brand_panels_valid(&input.tree)?;

        let layout = self
            .layouts_repository
            .get_by_id(scope.id().into(), input.layout_id)
            .await?
            .in_realm(&scope)?
            .ok_or(CoreError::NotFound)?;

        self.layouts_repository
            .update(&layout, input.name, input.tree)
            .await
    }

    async fn set_default_layout(
        &self,
        identity: Identity,
        input: GetLayoutInput,
    ) -> Result<PortalLayout, CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;

        ensure_policy(
            self.policy
                .can_manage_layouts(&identity, scope.realm())
                .await,
            "insufficient permissions",
        )?;

        let layout = self
            .layouts_repository
            .get_by_id(scope.id().into(), input.layout_id)
            .await?
            .in_realm(&scope)?
            .ok_or(CoreError::NotFound)?;

        self.layouts_repository.set_default(&layout).await
    }

    async fn delete_layout(
        &self,
        identity: Identity,
        input: GetLayoutInput,
    ) -> Result<(), CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;

        ensure_policy(
            self.policy
                .can_manage_layouts(&identity, scope.realm())
                .await,
            "insufficient permissions",
        )?;

        let layout = self
            .layouts_repository
            .get_by_id(scope.id().into(), input.layout_id)
            .await?
            .in_realm(&scope)?
            .ok_or(CoreError::NotFound)?;

        if layout.get().is_default {
            return Err(CoreError::PortalLayoutDefault);
        }

        if self.layouts_repository.is_used_by_themes(&layout).await? {
            return Err(CoreError::PortalLayoutInUse);
        }

        self.layouts_repository.delete(&layout).await
    }

    async fn get_public_default_layout(
        &self,
        input: ListLayoutsInput,
    ) -> Result<Option<PortalLayout>, CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;

        self.layouts_repository.get_default(scope.id().into()).await
    }

    async fn get_public_layout(
        &self,
        input: GetLayoutInput,
    ) -> Result<Option<PortalLayout>, CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;

        let Some(layout) = self
            .layouts_repository
            .get_by_id(scope.id().into(), input.layout_id)
            .await?
            .in_realm(&scope)?
        else {
            return Ok(None);
        };

        if !layout.get().is_default
            && !self
                .layouts_repository
                .is_active_theme_layout(&layout)
                .await?
        {
            return Ok(None);
        }

        Ok(Some(layout.into_inner()))
    }

    async fn import_layout(
        &self,
        identity: Identity,
        input: ImportLayoutInput,
    ) -> Result<PortalLayout, CoreError> {
        // Unlike `create_layout`, the tree here comes from a file rather than
        // from the builder, so it is validated before it reaches the database.
        validate_tree(&input.tree)?;

        self.create_layout(
            identity,
            CreateLayoutInput {
                realm_name: input.realm_name,
                name: input.name,
                tree: input.tree,
            },
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ports::MockPortalLayoutsRepository;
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

    fn stored_layout(realm: &Realm, name: &str, is_default: bool) -> PortalLayout {
        PortalLayout {
            id: Uuid::new_v4(),
            realm_id: realm.id,
            name: name.to_string(),
            tree: serde_json::json!([]),
            is_default,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    type ServiceUnderTest = PortalLayoutsServiceImpl<
        MockRealmRepository,
        MockUserRepository,
        MockClientRepository,
        MockUserRoleRepository,
        MockPortalLayoutsRepository,
    >;

    fn build_service(
        realm_repo: MockRealmRepository,
        user_repo: MockUserRepository,
        user_role_repo: MockUserRoleRepository,
        layouts_repo: MockPortalLayoutsRepository,
    ) -> ServiceUnderTest {
        let client_repo = MockClientRepository::new();
        let policy = Arc::new(FerriskeyPolicy::new(
            Arc::new(user_repo),
            Arc::new(client_repo),
            Arc::new(user_role_repo),
        ));
        PortalLayoutsServiceImpl::new(Arc::new(realm_repo), Arc::new(layouts_repo), policy)
    }

    fn realm_repo_returning(realm: Realm) -> MockRealmRepository {
        let mut repo = MockRealmRepository::new();
        repo.expect_get_by_name().returning(move |_| {
            let r = realm.clone();
            Box::pin(async move { Ok(Some(r)) })
        });
        repo
    }

    fn user_repo_returning(user: User) -> MockUserRepository {
        let mut repo = MockUserRepository::new();
        repo.expect_get_by_id().returning(move |_| {
            let u = user.clone();
            Box::pin(async move { Ok(Unscoped::new(u)) })
        });
        repo
    }

    fn user_role_repo_returning(roles: Vec<Role>) -> MockUserRoleRepository {
        let mut repo = MockUserRoleRepository::new();
        repo.expect_get_user_roles().returning(move |_| {
            let r = roles.clone();
            Box::pin(async move { Ok(r) })
        });
        repo
    }

    fn list_request() -> PageRequest<PortalLayoutFilter, PortalLayoutSortField> {
        PageRequest {
            filter: PortalLayoutFilter {
                name: Some("shell".to_string()),
                is_default: Some(false),
                in_use: Some(true),
                ids: Some(vec![Uuid::nil()]),
                ..PortalLayoutFilter::default()
            },
            ..PageRequest::default()
        }
    }

    #[tokio::test]
    async fn list_layouts_refuses_a_caller_without_rights_before_listing() {
        let realm = test_realm();
        let user = test_user(&realm);
        let mut layouts_repo = MockPortalLayoutsRepository::new();
        layouts_repo.expect_list().never();

        let service = build_service(
            realm_repo_returning(realm.clone()),
            user_repo_returning(user.clone()),
            user_role_repo_returning(vec![empty_role(&realm)]),
            layouts_repo,
        );

        let result = service
            .list_layouts(Identity::User(user), realm.name.clone(), list_request())
            .await;

        assert!(
            matches!(result, Err(CoreError::Forbidden(_))),
            "got {result:?}"
        );
    }

    #[tokio::test]
    async fn list_layouts_pages_the_resolved_realm_with_the_request() {
        let realm = test_realm();
        let realm_id = realm.id;
        let user = test_user(&realm);
        let listed = PortalLayoutListItem {
            layout: stored_layout(&realm, "Layout A", true),
            theme_count: 3,
        };
        let expected = listed.clone();
        let mut layouts_repo = MockPortalLayoutsRepository::new();
        layouts_repo
            .expect_list()
            .withf(move |scope, request| scope.id() == realm_id && *request == list_request())
            .times(1)
            .return_once(move |_, request| {
                let page = Page::new(vec![listed], 4, request.page, request.limit);
                Box::pin(async move { Ok(page) })
            });

        let service = build_service(
            realm_repo_returning(realm.clone()),
            user_repo_returning(user.clone()),
            user_role_repo_returning(vec![admin_role(&realm)]),
            layouts_repo,
        );

        let page = service
            .list_layouts(Identity::User(user), realm.name.clone(), list_request())
            .await
            .expect("listing succeeds");

        assert_eq!(page.metadata().total, 4);
        assert_eq!(page.data(), [expected]);
    }

    #[tokio::test]
    async fn get_layout_returns_not_found_when_repo_returns_none() {
        let realm = test_realm();
        let user = test_user(&realm);

        let mut layouts_repo = MockPortalLayoutsRepository::new();
        layouts_repo
            .expect_get_by_id()
            .returning(|_, _| Box::pin(async { Ok(None) }));

        let service = build_service(
            realm_repo_returning(realm.clone()),
            user_repo_returning(user.clone()),
            user_role_repo_returning(vec![admin_role(&realm)]),
            layouts_repo,
        );

        let result = service
            .get_layout(
                Identity::User(user),
                GetLayoutInput {
                    realm_name: realm.name.clone(),
                    layout_id: Uuid::new_v4(),
                },
            )
            .await;

        assert!(matches!(result, Err(CoreError::NotFound)));
    }

    #[tokio::test]
    async fn create_layout_marks_first_layout_as_default() {
        let realm = test_realm();
        let user = test_user(&realm);

        let mut layouts_repo = MockPortalLayoutsRepository::new();
        layouts_repo
            .expect_get_default()
            .returning(|_| Box::pin(async { Ok(None) }));
        let realm_for_repo = realm.clone();
        layouts_repo
            .expect_create()
            .withf(|_realm_id, _name, _tree, is_default| *is_default)
            .returning(move |_realm_id, name, tree, is_default| {
                let layout = PortalLayout {
                    id: Uuid::new_v4(),
                    realm_id: realm_for_repo.id,
                    name,
                    tree,
                    is_default,
                    created_at: Utc::now(),
                    updated_at: Utc::now(),
                };
                Box::pin(async move { Ok(layout) })
            });

        let service = build_service(
            realm_repo_returning(realm.clone()),
            user_repo_returning(user.clone()),
            user_role_repo_returning(vec![admin_role(&realm)]),
            layouts_repo,
        );

        let result = service
            .create_layout(
                Identity::User(user),
                CreateLayoutInput {
                    realm_name: realm.name.clone(),
                    name: "First".to_string(),
                    tree: serde_json::json!([]),
                },
            )
            .await
            .expect("create should succeed");

        assert!(result.is_default);
    }

    #[tokio::test]
    async fn create_layout_does_not_default_when_one_exists() {
        let realm = test_realm();
        let user = test_user(&realm);
        let existing = stored_layout(&realm, "Existing", true);

        let mut layouts_repo = MockPortalLayoutsRepository::new();
        let existing_clone = existing.clone();
        layouts_repo.expect_get_default().returning(move |_| {
            let l = existing_clone.clone();
            Box::pin(async move { Ok(Some(l)) })
        });
        let realm_for_repo = realm.clone();
        layouts_repo
            .expect_create()
            .withf(|_realm_id, _name, _tree, is_default| !(*is_default))
            .returning(move |_realm_id, name, tree, is_default| {
                let layout = PortalLayout {
                    id: Uuid::new_v4(),
                    realm_id: realm_for_repo.id,
                    name,
                    tree,
                    is_default,
                    created_at: Utc::now(),
                    updated_at: Utc::now(),
                };
                Box::pin(async move { Ok(layout) })
            });

        let service = build_service(
            realm_repo_returning(realm.clone()),
            user_repo_returning(user.clone()),
            user_role_repo_returning(vec![admin_role(&realm)]),
            layouts_repo,
        );

        let result = service
            .create_layout(
                Identity::User(user),
                CreateLayoutInput {
                    realm_name: realm.name.clone(),
                    name: "Second".to_string(),
                    tree: serde_json::json!([]),
                },
            )
            .await
            .expect("create should succeed");

        assert!(!result.is_default);
    }

    fn unsafe_tree() -> serde_json::Value {
        serde_json::json!([{
            "id": "t1",
            "type": "text",
            "breakpoints": { "md": { "color": "red } button { color: red" } },
            "children": []
        }])
    }

    #[tokio::test]
    async fn ghsa_6764_7226_gjxj_create_layout_refuses_an_unsafe_tree_before_any_write() {
        let realm = test_realm();
        let user = test_user(&realm);
        let service = build_service(
            realm_repo_returning(realm.clone()),
            user_repo_returning(user.clone()),
            user_role_repo_returning(vec![admin_role(&realm)]),
            MockPortalLayoutsRepository::new(),
        );

        let result = service
            .create_layout(
                Identity::User(user),
                CreateLayoutInput {
                    realm_name: realm.name.clone(),
                    name: "Imported".to_string(),
                    tree: unsafe_tree(),
                },
            )
            .await;

        assert!(matches!(result, Err(CoreError::PortalTreeUnsafeStyle(_))));
    }

    #[tokio::test]
    async fn create_layout_refuses_an_invalid_brand_panel_before_any_write() {
        let realm = test_realm();
        let user = test_user(&realm);
        let service = build_service(
            realm_repo_returning(realm.clone()),
            user_repo_returning(user.clone()),
            user_role_repo_returning(vec![admin_role(&realm)]),
            MockPortalLayoutsRepository::new(),
        );

        let result = service
            .create_layout(
                Identity::User(user),
                CreateLayoutInput {
                    realm_name: realm.name.clone(),
                    name: "Imported".to_string(),
                    tree: serde_json::json!([{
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
    async fn ghsa_6764_7226_gjxj_import_layout_refuses_an_unsafe_tree_before_any_write() {
        let realm = test_realm();
        let user = test_user(&realm);
        let service = build_service(
            realm_repo_returning(realm.clone()),
            user_repo_returning(user.clone()),
            user_role_repo_returning(vec![admin_role(&realm)]),
            MockPortalLayoutsRepository::new(),
        );

        let result = service
            .import_layout(
                Identity::User(user),
                ImportLayoutInput {
                    realm_name: realm.name.clone(),
                    name: "Imported".to_string(),
                    tree: unsafe_tree(),
                },
            )
            .await;

        assert!(matches!(result, Err(CoreError::PortalTreeUnsafeStyle(_))));
    }

    #[tokio::test]
    async fn ghsa_6764_7226_gjxj_update_layout_refuses_an_unsafe_tree_before_any_write() {
        let realm = test_realm();
        let user = test_user(&realm);
        let service = build_service(
            realm_repo_returning(realm.clone()),
            user_repo_returning(user.clone()),
            user_role_repo_returning(vec![admin_role(&realm)]),
            MockPortalLayoutsRepository::new(),
        );

        let result = service
            .update_layout(
                Identity::User(user),
                UpdateLayoutInput {
                    realm_name: realm.name.clone(),
                    layout_id: Uuid::new_v4(),
                    name: "Renamed".to_string(),
                    tree: unsafe_tree(),
                },
            )
            .await;

        assert!(matches!(result, Err(CoreError::PortalTreeUnsafeStyle(_))));
    }

    #[tokio::test]
    async fn update_layout_forwards_to_repo() {
        let realm = test_realm();
        let user = test_user(&realm);
        let layout_id = Uuid::new_v4();

        let mut layouts_repo = MockPortalLayoutsRepository::new();
        let realm_for_repo = realm.clone();
        let realm_for_lookup = realm.clone();
        layouts_repo.expect_get_by_id().returning(move |_, id| {
            let stored = PortalLayout {
                id,
                realm_id: realm_for_lookup.id,
                name: "Before".to_string(),
                tree: serde_json::json!([]),
                is_default: false,
                created_at: Utc::now(),
                updated_at: Utc::now(),
            };
            Box::pin(async move { Ok(Some(Unscoped::new(stored))) })
        });
        layouts_repo
            .expect_update()
            .returning(move |layout, name, tree| {
                let layout = PortalLayout {
                    id: layout.get().id,
                    realm_id: realm_for_repo.id,
                    name,
                    tree,
                    is_default: false,
                    created_at: Utc::now(),
                    updated_at: Utc::now(),
                };
                Box::pin(async move { Ok(layout) })
            });

        let service = build_service(
            realm_repo_returning(realm.clone()),
            user_repo_returning(user.clone()),
            user_role_repo_returning(vec![admin_role(&realm)]),
            layouts_repo,
        );

        let result = service
            .update_layout(
                Identity::User(user),
                UpdateLayoutInput {
                    realm_name: realm.name.clone(),
                    layout_id,
                    name: "Renamed".to_string(),
                    tree: serde_json::json!([{ "id": "x" }]),
                },
            )
            .await
            .expect("update should succeed");

        assert_eq!(result.id, layout_id);
        assert_eq!(result.name, "Renamed");
    }

    #[tokio::test]
    async fn delete_layout_refuses_when_layout_is_default() {
        let realm = test_realm();
        let user = test_user(&realm);
        let layout = stored_layout(&realm, "Default", true);

        let mut layouts_repo = MockPortalLayoutsRepository::new();
        let layout_clone = layout.clone();
        layouts_repo.expect_get_by_id().returning(move |_, _| {
            let l = layout_clone.clone();
            Box::pin(async move { Ok(Some(Unscoped::new(l))) })
        });

        let service = build_service(
            realm_repo_returning(realm.clone()),
            user_repo_returning(user.clone()),
            user_role_repo_returning(vec![admin_role(&realm)]),
            layouts_repo,
        );

        let result = service
            .delete_layout(
                Identity::User(user),
                GetLayoutInput {
                    realm_name: realm.name.clone(),
                    layout_id: layout.id,
                },
            )
            .await;

        assert!(matches!(result, Err(CoreError::PortalLayoutDefault)));
    }

    #[tokio::test]
    async fn delete_layout_refuses_when_referenced_by_themes() {
        let realm = test_realm();
        let user = test_user(&realm);
        let layout = stored_layout(&realm, "Shared", false);

        let mut layouts_repo = MockPortalLayoutsRepository::new();
        let layout_clone = layout.clone();
        layouts_repo.expect_get_by_id().returning(move |_, _| {
            let l = layout_clone.clone();
            Box::pin(async move { Ok(Some(Unscoped::new(l))) })
        });
        layouts_repo
            .expect_is_used_by_themes()
            .returning(|_| Box::pin(async { Ok(true) }));

        let service = build_service(
            realm_repo_returning(realm.clone()),
            user_repo_returning(user.clone()),
            user_role_repo_returning(vec![admin_role(&realm)]),
            layouts_repo,
        );

        let result = service
            .delete_layout(
                Identity::User(user),
                GetLayoutInput {
                    realm_name: realm.name.clone(),
                    layout_id: layout.id,
                },
            )
            .await;

        assert!(matches!(result, Err(CoreError::PortalLayoutInUse)));
    }

    #[tokio::test]
    async fn delete_layout_succeeds_when_not_default_and_unused() {
        let realm = test_realm();
        let user = test_user(&realm);
        let layout = stored_layout(&realm, "Spare", false);

        let mut layouts_repo = MockPortalLayoutsRepository::new();
        let layout_clone = layout.clone();
        layouts_repo.expect_get_by_id().returning(move |_, _| {
            let l = layout_clone.clone();
            Box::pin(async move { Ok(Some(Unscoped::new(l))) })
        });
        layouts_repo
            .expect_is_used_by_themes()
            .returning(|_| Box::pin(async { Ok(false) }));
        layouts_repo
            .expect_delete()
            .returning(|_| Box::pin(async { Ok(()) }));

        let service = build_service(
            realm_repo_returning(realm.clone()),
            user_repo_returning(user.clone()),
            user_role_repo_returning(vec![admin_role(&realm)]),
            layouts_repo,
        );

        let result = service
            .delete_layout(
                Identity::User(user),
                GetLayoutInput {
                    realm_name: realm.name.clone(),
                    layout_id: layout.id,
                },
            )
            .await;

        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn delete_layout_forbidden_for_non_admin() {
        let realm = test_realm();
        let user = test_user(&realm);

        let service = build_service(
            realm_repo_returning(realm.clone()),
            user_repo_returning(user.clone()),
            user_role_repo_returning(vec![empty_role(&realm)]),
            MockPortalLayoutsRepository::new(),
        );

        let result = service
            .delete_layout(
                Identity::User(user),
                GetLayoutInput {
                    realm_name: realm.name.clone(),
                    layout_id: Uuid::new_v4(),
                },
            )
            .await;

        assert!(matches!(result, Err(CoreError::Forbidden(_))));
    }

    #[tokio::test]
    async fn set_default_forwards_to_repo() {
        let realm = test_realm();
        let user = test_user(&realm);
        let layout_id = Uuid::new_v4();

        let mut layouts_repo = MockPortalLayoutsRepository::new();
        let realm_for_repo = realm.clone();
        let realm_for_lookup = realm.clone();
        layouts_repo.expect_get_by_id().returning(move |_, id| {
            let stored = PortalLayout {
                id,
                realm_id: realm_for_lookup.id,
                name: "L".to_string(),
                tree: serde_json::json!([]),
                is_default: false,
                created_at: Utc::now(),
                updated_at: Utc::now(),
            };
            Box::pin(async move { Ok(Some(Unscoped::new(stored))) })
        });
        layouts_repo.expect_set_default().returning(move |layout| {
            let id = layout.get().id;
            let layout = PortalLayout {
                id,
                realm_id: realm_for_repo.id,
                name: "L".to_string(),
                tree: serde_json::json!([]),
                is_default: true,
                created_at: Utc::now(),
                updated_at: Utc::now(),
            };
            Box::pin(async move { Ok(layout) })
        });

        let service = build_service(
            realm_repo_returning(realm.clone()),
            user_repo_returning(user.clone()),
            user_role_repo_returning(vec![admin_role(&realm)]),
            layouts_repo,
        );

        let result = service
            .set_default_layout(
                Identity::User(user),
                GetLayoutInput {
                    realm_name: realm.name.clone(),
                    layout_id,
                },
            )
            .await
            .expect("set_default should succeed");

        assert!(result.is_default);
        assert_eq!(result.id, layout_id);
    }

    #[tokio::test]
    async fn get_public_default_layout_skips_policy() {
        let realm = test_realm();
        let stored = stored_layout(&realm, "Public", true);

        let mut layouts_repo = MockPortalLayoutsRepository::new();
        let stored_clone = stored.clone();
        layouts_repo.expect_get_default().returning(move |_| {
            let l = stored_clone.clone();
            Box::pin(async move { Ok(Some(l)) })
        });

        let service = build_service(
            realm_repo_returning(realm.clone()),
            MockUserRepository::new(),
            MockUserRoleRepository::new(),
            layouts_repo,
        );

        let result = service
            .get_public_default_layout(ListLayoutsInput {
                realm_name: realm.name.clone(),
            })
            .await
            .expect("public default fetch should succeed");

        assert!(result.is_some());
        assert_eq!(result.unwrap().name, "Public");
    }

    #[tokio::test]
    async fn get_public_layout_serves_the_layout_the_active_theme_names() {
        let realm = test_realm();
        let stored = stored_layout(&realm, "Live", false);
        let layout_id = stored.id;

        let mut layouts_repo = MockPortalLayoutsRepository::new();
        layouts_repo.expect_get_by_id().returning(move |_, _| {
            let l = stored.clone();
            Box::pin(async move { Ok(Some(Unscoped::new(l))) })
        });
        layouts_repo
            .expect_is_active_theme_layout()
            .returning(|_| Box::pin(async move { Ok(true) }));

        let service = build_service(
            realm_repo_returning(realm.clone()),
            MockUserRepository::new(),
            MockUserRoleRepository::new(),
            layouts_repo,
        );

        let result = service
            .get_public_layout(GetLayoutInput {
                realm_name: realm.name.clone(),
                layout_id,
            })
            .await
            .expect("public fetch should succeed");

        assert_eq!(
            result.expect("the active theme layout must be served").name,
            "Live"
        );
    }

    #[tokio::test]
    async fn get_public_layout_hides_a_layout_no_active_theme_names() {
        let realm = test_realm();
        let stored = stored_layout(&realm, "Draft", false);
        let layout_id = stored.id;

        let mut layouts_repo = MockPortalLayoutsRepository::new();
        layouts_repo.expect_get_by_id().returning(move |_, _| {
            let l = stored.clone();
            Box::pin(async move { Ok(Some(Unscoped::new(l))) })
        });
        layouts_repo
            .expect_is_active_theme_layout()
            .returning(|_| Box::pin(async move { Ok(false) }));

        let service = build_service(
            realm_repo_returning(realm.clone()),
            MockUserRepository::new(),
            MockUserRoleRepository::new(),
            layouts_repo,
        );

        let result = service
            .get_public_layout(GetLayoutInput {
                realm_name: realm.name.clone(),
                layout_id,
            })
            .await
            .expect("public fetch should succeed");

        assert!(
            result.is_none(),
            "an unreferenced layout must not be readable by an anonymous caller"
        );
    }

    #[tokio::test]
    async fn get_public_layout_still_serves_the_realm_default() {
        let realm = test_realm();
        let stored = stored_layout(&realm, "Default", true);
        let layout_id = stored.id;

        let mut layouts_repo = MockPortalLayoutsRepository::new();
        layouts_repo.expect_get_by_id().returning(move |_, _| {
            let l = stored.clone();
            Box::pin(async move { Ok(Some(Unscoped::new(l))) })
        });
        layouts_repo.expect_is_active_theme_layout().never();

        let service = build_service(
            realm_repo_returning(realm.clone()),
            MockUserRepository::new(),
            MockUserRoleRepository::new(),
            layouts_repo,
        );

        let result = service
            .get_public_layout(GetLayoutInput {
                realm_name: realm.name.clone(),
                layout_id,
            })
            .await
            .expect("public fetch should succeed");

        assert_eq!(
            result.expect("the default layout is already public").name,
            "Default"
        );
    }

    #[tokio::test]
    async fn get_public_layout_returns_none_for_an_unknown_layout() {
        let realm = test_realm();

        let mut layouts_repo = MockPortalLayoutsRepository::new();
        layouts_repo
            .expect_get_by_id()
            .returning(|_, _| Box::pin(async move { Ok(None) }));
        layouts_repo.expect_is_active_theme_layout().never();

        let service = build_service(
            realm_repo_returning(realm.clone()),
            MockUserRepository::new(),
            MockUserRoleRepository::new(),
            layouts_repo,
        );

        let result = service
            .get_public_layout(GetLayoutInput {
                realm_name: realm.name.clone(),
                layout_id: Uuid::new_v4(),
            })
            .await
            .expect("public fetch should succeed");

        assert!(result.is_none());
    }
}
