use std::collections::HashMap;
use std::sync::Arc;

use tracing::{instrument, warn};
use uuid::Uuid;

use crate::domain::authentication::value_objects::Identity;
use crate::domain::common::entities::app_errors::CoreError;
use crate::domain::common::pagination::{Page, PageRequest};
use crate::domain::common::policies::ensure_policy;
use crate::domain::realm::entities::{RealmScope, Scoped, Unscoped};
use crate::domain::realm::ports::{RealmPolicy, RealmRepository};
use crate::domain::seawatch::{
    EventStatus, SecurityEvent, SecurityEventRepository, SecurityEventType,
};
use crate::domain::user::entities::User;
use crate::domain::user::ports::{UserPolicy, UserRepository};

use crate::domain::abyss::identity_provider::broker::{
    IdentityProviderLink, IdentityProviderLinkRepository,
};
use crate::domain::abyss::identity_provider::value_objects::{
    CreateIdentityProviderRequest, UpdateIdentityProviderRequest, normalize_provider_config,
    validate_email_verified_claim,
};
use crate::domain::abyss::identity_provider::{
    CreateIdentityProviderInput, DeleteIdentityProviderInput, DeleteIdentityProviderLinkInput,
    GetIdentityProviderInput, IdentityProvider, IdentityProviderFilter, IdentityProviderLinkView,
    IdentityProviderSortField, ListIdentityProviderLinksInput, ListIdentityProvidersInput,
    UpdateIdentityProviderInput,
};
use crate::domain::abyss::identity_provider::{
    IdentityProviderPolicy, IdentityProviderRepository, IdentityProviderService,
};

/// Implementation of the IdentityProviderService trait
///
/// Provides business logic for managing identity providers,
/// including authorization checks and validation.
#[derive(Clone, Debug)]
pub struct IdentityProviderServiceImpl<R, P, RR, U, L, SE>
where
    R: IdentityProviderRepository,
    P: IdentityProviderPolicy + UserPolicy + RealmPolicy,
    RR: RealmRepository,
    U: UserRepository,
    L: IdentityProviderLinkRepository,
    SE: SecurityEventRepository,
{
    identity_provider_repository: Arc<R>,
    identity_provider_policy: Arc<P>,
    realm_repository: Arc<RR>,
    user_repository: Arc<U>,
    identity_provider_link_repository: Arc<L>,
    security_event_repository: Arc<SE>,
}

impl<R, P, RR, U, L, SE> IdentityProviderServiceImpl<R, P, RR, U, L, SE>
where
    R: IdentityProviderRepository,
    P: IdentityProviderPolicy + UserPolicy + RealmPolicy,
    RR: RealmRepository,
    U: UserRepository,
    L: IdentityProviderLinkRepository,
    SE: SecurityEventRepository,
{
    /// Creates a new IdentityProviderServiceImpl
    ///
    /// # Arguments
    /// * `identity_provider_repository` - The identity provider repository for data access
    /// * `identity_provider_policy` - The authorization policy for access control
    /// * `realm_repository` - The realm repository to resolve realm names
    pub fn new(
        identity_provider_repository: Arc<R>,
        identity_provider_policy: Arc<P>,
        realm_repository: Arc<RR>,
        user_repository: Arc<U>,
        identity_provider_link_repository: Arc<L>,
        security_event_repository: Arc<SE>,
    ) -> Self {
        Self {
            identity_provider_repository,
            identity_provider_policy,
            realm_repository,
            user_repository,
            identity_provider_link_repository,
            security_event_repository,
        }
    }

    async fn resolve_user_for_link_management(
        &self,
        identity: &Identity,
        realm_name: &str,
        user_id: Uuid,
    ) -> Result<(RealmScope, Scoped<User>), CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), realm_name).await?;

        ensure_policy(
            self.identity_provider_policy
                .can_update_user(identity, scope.realm())
                .await,
            "insufficient permissions to manage identity provider links",
        )?;

        let user = self
            .user_repository
            .get_by_id(user_id)
            .await?
            .in_realm(&scope)?;

        Ok((scope, user))
    }

    async fn ensure_may_change_upstream_trust(
        &self,
        identity: &Identity,
        scope: &RealmScope,
    ) -> Result<(), CoreError> {
        ensure_policy(
            self.identity_provider_policy
                .can_update_realm(identity, scope.realm())
                .await,
            "manage_realm is required to trust the emails of a provider or to change its endpoints",
        )
    }

    async fn load_links_in_realm(
        &self,
        scope: &RealmScope,
        user: &Scoped<User>,
    ) -> Result<Vec<(IdentityProviderLink, String)>, CoreError> {
        let aliases = self
            .identity_provider_repository
            .list_identity_providers_by_realm(scope.id(), None)
            .await?
            .into_iter()
            .map(|provider| (provider.id.as_uuid(), provider.alias))
            .collect::<HashMap<_, _>>();

        let links = self
            .identity_provider_link_repository
            .get_by_user_id(user)
            .await?
            .into_iter()
            .filter_map(|link| {
                aliases
                    .get(&link.identity_provider_id.as_uuid())
                    .cloned()
                    .map(|alias| (link, alias))
            })
            .collect();

        Ok(links)
    }

    async fn ensure_password_login_retains_identity_provider(
        &self,
        scope: &RealmScope,
        provider: &IdentityProvider,
    ) -> Result<(), CoreError> {
        if !provider.enabled {
            return Ok(());
        }

        let settings = match scope.settings() {
            Some(settings) => Some(settings.clone()),
            None => self.realm_repository.get_realm_settings(scope.id()).await?,
        };

        if settings.as_ref().is_some_and(|s| !s.password_login_enabled) {
            let enabled_providers = self
                .identity_provider_repository
                .list_identity_providers_by_realm(scope.id(), Some(true))
                .await?;
            let another_usable = enabled_providers.iter().any(|p| {
                p.id != provider.id
                    && !p.link_only
                    && crate::domain::abyss::identity_provider::broker::OAuthProviderConfig::try_from(
                        p.config.clone(),
                    )
                    .is_ok_and(|cfg| cfg.is_usable())
            });
            if !another_usable {
                return Err(CoreError::LastIdentityProviderRequiredForPasswordLogin);
            }
        }

        Ok(())
    }
}

impl<R, P, RR, U, L, SE> IdentityProviderService for IdentityProviderServiceImpl<R, P, RR, U, L, SE>
where
    R: IdentityProviderRepository,
    P: IdentityProviderPolicy + UserPolicy + RealmPolicy,
    RR: RealmRepository,
    U: UserRepository,
    L: IdentityProviderLinkRepository,
    SE: SecurityEventRepository,
{
    #[instrument(
        skip(self, identity, input),
        fields(
            identity.id = %identity.id(),
            identity.kind = %identity.kind(),
            realm.name = %input.realm_name,
            provider.alias = %input.alias,
        )
    )]
    async fn create_identity_provider(
        &self,
        identity: Identity,
        mut input: CreateIdentityProviderInput,
    ) -> Result<IdentityProvider, CoreError> {
        // Resolve realm by name
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;

        // Check authorization
        ensure_policy(
            self.identity_provider_policy
                .can_create_identity_provider(&identity, scope.realm())
                .await,
            "insufficient permissions to create identity provider",
        )?;

        if input.trust_email {
            self.ensure_may_change_upstream_trust(&identity, &scope)
                .await?;
        }

        normalize_provider_config(&mut input.config)?;

        // Check if alias already exists in realm
        let exists = self
            .identity_provider_repository
            .exists_identity_provider_by_realm_and_alias(scope.id(), &input.alias)
            .await?;

        if exists {
            return Err(CoreError::ProviderNameAlreadyExists);
        }

        // Create the identity provider
        let request = CreateIdentityProviderRequest {
            realm_id: scope.id(),
            alias: input.alias,
            provider_id: input.provider_id,
            enabled: input.enabled,
            display_name: input.display_name,
            first_broker_login_flow_alias: input.first_broker_login_flow_alias,
            post_broker_login_flow_alias: input.post_broker_login_flow_alias,
            store_token: input.store_token,
            add_read_token_role_on_create: input.add_read_token_role_on_create,
            trust_email: input.trust_email,
            link_only: input.link_only,
            config: input.config,
        };

        self.identity_provider_repository
            .create_identity_provider(request)
            .await
    }

    #[instrument(
        skip(self, identity, input),
        fields(
            identity.id = %identity.id(),
            identity.kind = %identity.kind(),
            realm.name = %input.realm_name,
            provider.alias = %input.alias,
        )
    )]
    async fn get_identity_provider(
        &self,
        identity: Identity,
        input: GetIdentityProviderInput,
    ) -> Result<IdentityProvider, CoreError> {
        // Resolve realm by name
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;

        // Get the identity provider
        let provider = self
            .identity_provider_repository
            .get_identity_provider_by_realm_and_alias(scope.id(), &input.alias)
            .await?
            .ok_or(CoreError::ProviderNotFound)?;

        // Check authorization
        ensure_policy(
            self.identity_provider_policy
                .can_view_identity_provider(&identity, scope.realm())
                .await,
            "insufficient permissions to view identity provider",
        )?;

        Ok(provider)
    }

    #[instrument(
        skip(self, identity, input),
        fields(
            identity.id = %identity.id(),
            identity.kind = %identity.kind(),
            realm.name = %input.realm_name,
        )
    )]
    async fn list_identity_providers(
        &self,
        identity: Identity,
        input: ListIdentityProvidersInput,
        request: PageRequest<IdentityProviderFilter, IdentityProviderSortField>,
    ) -> Result<Page<IdentityProvider>, CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;

        ensure_policy(
            self.identity_provider_policy
                .can_view_identity_provider(&identity, scope.realm())
                .await,
            "insufficient permissions to view identity providers",
        )?;

        self.identity_provider_repository
            .list(&scope, &request)
            .await
    }

    #[instrument(
        skip(self, identity, input),
        fields(
            identity.id = %identity.id(),
            identity.kind = %identity.kind(),
            realm.name = %input.realm_name,
            provider.alias = %input.alias,
        )
    )]
    async fn update_identity_provider(
        &self,
        identity: Identity,
        mut input: UpdateIdentityProviderInput,
    ) -> Result<IdentityProvider, CoreError> {
        // Resolve realm by name
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;

        // Get the identity provider
        let provider = self
            .identity_provider_repository
            .get_identity_provider_by_realm_and_alias(scope.id(), &input.alias)
            .await?
            .map(Unscoped::new)
            .ok_or(CoreError::ProviderNotFound)?
            .in_realm(&scope)?;

        // Check authorization
        ensure_policy(
            self.identity_provider_policy
                .can_update_identity_provider(&identity, scope.realm())
                .await,
            "insufficient permissions to update identity provider",
        )?;

        if let Some(config) = input.config.as_mut() {
            normalize_provider_config(config)?;
        }
        if let Some(Some(claim)) = input.patch.email_verified_claim.as_ref()
            && !claim.trim().is_empty()
        {
            validate_email_verified_claim(claim)?;
        }

        // Update the identity provider
        let request = UpdateIdentityProviderRequest {
            enabled: input.enabled,
            display_name: input.display_name,
            first_broker_login_flow_alias: input.first_broker_login_flow_alias,
            post_broker_login_flow_alias: input.post_broker_login_flow_alias,
            store_token: input.store_token,
            add_read_token_role_on_create: input.add_read_token_role_on_create,
            trust_email: input.trust_email,
            link_only: input.link_only,
            config: input.config,
            patch: input.patch,
        };

        if request.changes_upstream_trust(provider.get())? {
            self.ensure_may_change_upstream_trust(&identity, &scope)
                .await?;
        }

        let stored_config = provider.get().config.to_raw_json();
        let was_usable = provider.get().enabled
            && !provider.get().link_only
            && crate::domain::abyss::identity_provider::broker::OAuthProviderConfig::is_raw_config_usable(
                &stored_config,
            );
        let next_enabled = request.enabled.unwrap_or(provider.get().enabled);
        let next_link_only = request.link_only.unwrap_or(provider.get().link_only);
        let resolved_config = request.resolve_config(&stored_config)?;
        let effective_config = resolved_config.as_ref().unwrap_or(&stored_config);
        let next_usable = next_enabled
            && !next_link_only
            && crate::domain::abyss::identity_provider::broker::OAuthProviderConfig::is_raw_config_usable(
                effective_config,
            );
        if was_usable && !next_usable {
            self.ensure_password_login_retains_identity_provider(&scope, provider.get())
                .await?;
        }

        self.identity_provider_repository
            .update_identity_provider(&provider, request)
            .await
    }

    #[instrument(
        skip(self, identity, input),
        fields(
            identity.id = %identity.id(),
            identity.kind = %identity.kind(),
            realm.name = %input.realm_name,
            provider.alias = %input.alias,
        )
    )]
    async fn delete_identity_provider(
        &self,
        identity: Identity,
        input: DeleteIdentityProviderInput,
    ) -> Result<(), CoreError> {
        // Resolve realm by name
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;

        // Get the identity provider
        let provider = self
            .identity_provider_repository
            .get_identity_provider_by_realm_and_alias(scope.id(), &input.alias)
            .await?
            .map(Unscoped::new)
            .ok_or(CoreError::ProviderNotFound)?
            .in_realm(&scope)?;

        // Check authorization
        ensure_policy(
            self.identity_provider_policy
                .can_delete_identity_provider(&identity, scope.realm())
                .await,
            "insufficient permissions to delete identity provider",
        )?;

        self.ensure_password_login_retains_identity_provider(&scope, provider.get())
            .await?;

        self.identity_provider_repository
            .delete_identity_provider(&provider)
            .await
    }

    #[instrument(
        skip(self, identity, input),
        fields(
            identity.id = %identity.id(),
            identity.kind = %identity.kind(),
            realm.name = %input.realm_name,
            user.id = %input.user_id,
        )
    )]
    async fn list_identity_provider_links(
        &self,
        identity: Identity,
        input: ListIdentityProviderLinksInput,
    ) -> Result<Vec<IdentityProviderLinkView>, CoreError> {
        let (scope, user) = self
            .resolve_user_for_link_management(&identity, &input.realm_name, input.user_id)
            .await?;

        let links = self.load_links_in_realm(&scope, &user).await?;

        Ok(links
            .into_iter()
            .map(|(link, alias)| IdentityProviderLinkView {
                id: link.id,
                identity_provider_id: link.identity_provider_id,
                identity_provider_alias: alias,
                identity_provider_user_id: link.identity_provider_user_id,
                created_at: link.created_at,
                updated_at: link.updated_at,
            })
            .collect())
    }

    #[instrument(
        skip(self, identity, input),
        fields(
            identity.id = %identity.id(),
            identity.kind = %identity.kind(),
            realm.name = %input.realm_name,
            user.id = %input.user_id,
            link.id = %input.link_id,
        )
    )]
    async fn delete_identity_provider_link(
        &self,
        identity: Identity,
        input: DeleteIdentityProviderLinkInput,
    ) -> Result<(), CoreError> {
        let (scope, user) = self
            .resolve_user_for_link_management(&identity, &input.realm_name, input.user_id)
            .await?;

        // Removing a link takes away a way to sign in to the account, so the
        // same bound applies as for resetting its password.
        if !self
            .identity_provider_policy
            .can_manage_user(&identity, scope.realm(), user.get())
            .await?
        {
            warn!(
                user_id = %user.get().id,
                "Refused to delete a link of a user holding permissions the subject does not hold"
            );
            return Err(CoreError::Forbidden(
                "cannot change a user holding permissions you do not hold".to_string(),
            ));
        }

        let (link, alias) = self
            .load_links_in_realm(&scope, &user)
            .await?
            .into_iter()
            .find(|(link, _)| link.id == input.link_id)
            .ok_or(CoreError::NotFound)?;

        self.security_event_repository
            .store_event(
                SecurityEvent::new(
                    scope.id(),
                    SecurityEventType::IdentityProviderLinkRemoved,
                    EventStatus::Success,
                    identity.id(),
                )
                .with_target("identity_provider_link".to_string(), link.id, Some(alias))
                .with_details(serde_json::json!({
                    "user_id": user.get().id,
                    "identity_provider_id": link.identity_provider_id.as_uuid(),
                })),
            )
            .await?;

        self.identity_provider_link_repository
            .delete(&user, link.id)
            .await?;

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::abyss::identity_provider::broker::ports::MockIdentityProviderLinkRepository;
    use crate::domain::abyss::identity_provider::ports::MockIdentityProviderRepository;
    use crate::domain::client::ports::MockClientRepository;
    use crate::domain::common::policies::FerriskeyPolicy;
    use crate::domain::common::services::tests::{
        create_test_realm_with_name, create_test_user_identity_with_realm,
    };
    use crate::domain::realm::entities::Realm;
    use crate::domain::realm::ports::MockRealmRepository;
    use crate::domain::role::entities::Role;
    use crate::domain::role::entities::permission::Permissions;
    use crate::domain::seawatch::ports::MockSecurityEventRepository;
    use crate::domain::user::ports::{MockUserRepository, MockUserRoleRepository};

    type TestService = IdentityProviderServiceImpl<
        MockIdentityProviderRepository,
        FerriskeyPolicy<MockUserRepository, MockClientRepository, MockUserRoleRepository>,
        MockRealmRepository,
        MockUserRepository,
        MockIdentityProviderLinkRepository,
        MockSecurityEventRepository,
    >;

    fn role_with(realm: &Realm, permissions: Vec<String>) -> Role {
        Role {
            id: Uuid::new_v4(),
            name: "caller".to_string(),
            description: None,
            permissions,
            realm_id: realm.id,
            client_id: None,
            client: None,
            require_mfa: false,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        }
    }

    fn service(
        realm: Realm,
        caller_id: Uuid,
        roles: Vec<Role>,
        repository: MockIdentityProviderRepository,
    ) -> TestService {
        let mut realm_repository = MockRealmRepository::new();
        realm_repository
            .expect_get_by_name()
            .with(mockall::predicate::eq("test-realm".to_string()))
            .times(1)
            .return_once(move |_| Box::pin(async move { Ok(Some(realm)) }));
        let mut user_role_repository = MockUserRoleRepository::new();
        user_role_repository
            .expect_get_user_roles()
            .with(mockall::predicate::eq(caller_id))
            .returning(move |_| {
                let roles = roles.clone();
                Box::pin(async move { Ok(roles) })
            });
        let user_repository = Arc::new(MockUserRepository::new());
        let policy = FerriskeyPolicy::new(
            user_repository.clone(),
            Arc::new(MockClientRepository::new()),
            Arc::new(user_role_repository),
        );

        IdentityProviderServiceImpl::new(
            Arc::new(repository),
            Arc::new(policy),
            Arc::new(realm_repository),
            user_repository,
            Arc::new(MockIdentityProviderLinkRepository::new()),
            Arc::new(MockSecurityEventRepository::new()),
        )
    }

    fn list_request() -> PageRequest<IdentityProviderFilter, IdentityProviderSortField> {
        PageRequest {
            filter: IdentityProviderFilter {
                alias: Some("git".to_string()),
                ..IdentityProviderFilter::default()
            },
            ..PageRequest::default()
        }
    }

    fn caller_of(identity: &Identity) -> Uuid {
        match identity {
            Identity::User(user) => user.id,
            _ => panic!("Expected user identity"),
        }
    }

    fn input() -> ListIdentityProvidersInput {
        ListIdentityProvidersInput {
            realm_name: "test-realm".to_string(),
        }
    }

    #[tokio::test]
    async fn list_identity_providers_refuses_a_caller_without_view_rights_before_listing() {
        let realm = create_test_realm_with_name("test-realm");
        let identity = create_test_user_identity_with_realm(&realm);
        let caller_id = caller_of(&identity);
        let mut repository = MockIdentityProviderRepository::new();
        repository.expect_list().never();
        let service = service(realm, caller_id, vec![], repository);

        let result = service
            .list_identity_providers(identity, input(), list_request())
            .await;

        assert!(
            matches!(result, Err(CoreError::Forbidden(_))),
            "got {result:?}"
        );
    }

    #[tokio::test]
    async fn list_identity_providers_pages_the_resolved_realm_with_the_request() {
        let realm = create_test_realm_with_name("test-realm");
        let identity = create_test_user_identity_with_realm(&realm);
        let caller_id = caller_of(&identity);
        let viewer = role_with(&realm, vec![Permissions::ViewIdentityProviders.name()]);
        let realm_id = realm.id;
        let mut repository = MockIdentityProviderRepository::new();
        repository
            .expect_list()
            .withf(move |scope, request| scope.id() == realm_id && *request == list_request())
            .times(1)
            .return_once(move |_, request| {
                let page = Page::new(vec![], 7, request.page, request.limit);
                Box::pin(async move { Ok(page) })
            });
        let service = service(realm, caller_id, vec![viewer], repository);

        let page = service
            .list_identity_providers(identity, input(), list_request())
            .await
            .expect("listing succeeds");

        assert_eq!(page.metadata().total, 7);
    }

    mod delete_identity_provider_link {
        use super::*;
        use crate::domain::common::services::tests::create_test_user_with_realm;
        use crate::domain::realm::entities::Unscoped;

        struct Fixture {
            service: TestService,
            identity: Identity,
            input: DeleteIdentityProviderLinkInput,
        }

        fn fixture(target_permissions: Vec<String>) -> Fixture {
            let realm = create_test_realm_with_name("test-realm");
            let identity = create_test_user_identity_with_realm(&realm);
            let caller_id = caller_of(&identity);
            let target = create_test_user_with_realm(&realm);
            let target_id = target.id;

            let mut realm_repository = MockRealmRepository::new();
            let found = realm.clone();
            realm_repository.expect_get_by_name().returning(move |_| {
                let found = found.clone();
                Box::pin(async move { Ok(Some(found)) })
            });

            let caller_roles = vec![role_with(&realm, vec![Permissions::ManageUsers.name()])];
            let target_roles = vec![role_with(&realm, target_permissions)];
            let mut user_role_repository = MockUserRoleRepository::new();
            user_role_repository
                .expect_get_user_roles()
                .withf(move |id| *id == caller_id)
                .returning(move |_| {
                    let roles = caller_roles.clone();
                    Box::pin(async move { Ok(roles) })
                });
            user_role_repository
                .expect_get_user_roles()
                .withf(move |id| *id == target_id)
                .returning(move |_| {
                    let roles = target_roles.clone();
                    Box::pin(async move { Ok(roles) })
                });

            let mut user_repository = MockUserRepository::new();
            user_repository.expect_get_by_id().returning(move |_| {
                let target = target.clone();
                Box::pin(async move { Ok(Unscoped::new(target)) })
            });
            let user_repository = Arc::new(user_repository);

            let mut provider_repository = MockIdentityProviderRepository::new();
            provider_repository
                .expect_list_identity_providers_by_realm()
                .returning(|_, _| Box::pin(async { Ok(vec![]) }));
            let mut link_repository = MockIdentityProviderLinkRepository::new();
            link_repository
                .expect_get_by_user_id()
                .returning(|_| Box::pin(async { Ok(vec![]) }));
            link_repository.expect_delete().never();

            let policy = FerriskeyPolicy::new(
                user_repository.clone(),
                Arc::new(MockClientRepository::new()),
                Arc::new(user_role_repository),
            );
            let service = IdentityProviderServiceImpl::new(
                Arc::new(provider_repository),
                Arc::new(policy),
                Arc::new(realm_repository),
                user_repository,
                Arc::new(link_repository),
                Arc::new(MockSecurityEventRepository::new()),
            );

            Fixture {
                service,
                identity,
                input: DeleteIdentityProviderLinkInput {
                    realm_name: "test-realm".to_string(),
                    user_id: target_id,
                    link_id: Uuid::new_v4(),
                },
            }
        }

        #[tokio::test]
        async fn refuses_a_user_holding_more_than_the_caller() {
            let Fixture {
                service,
                identity,
                input,
            } = fixture(vec![Permissions::ManageRealm.name()]);

            let result = service.delete_identity_provider_link(identity, input).await;

            assert!(
                matches!(result, Err(CoreError::Forbidden(_))),
                "got {result:?}"
            );
        }

        #[tokio::test]
        async fn goes_on_for_a_user_the_caller_covers() {
            let Fixture {
                service,
                identity,
                input,
            } = fixture(vec![Permissions::ManageUsers.name()]);

            let result = service.delete_identity_provider_link(identity, input).await;

            assert!(matches!(result, Err(CoreError::NotFound)), "got {result:?}");
        }
    }

    mod email_verified_claim_validation {
        use serde_json::json;

        use super::*;
        use crate::domain::abyss::identity_provider::{
            IdentityProviderConfig, IdentityProviderConfigPatch, IdentityProviderCreationConfig,
        };

        fn manager_service(
            realm: Realm,
            caller_id: Uuid,
            repository: MockIdentityProviderRepository,
        ) -> TestService {
            let role = role_with(&realm, vec![Permissions::ManageRealm.name()]);
            service(realm, caller_id, vec![role], repository)
        }

        #[tokio::test]
        async fn create_rejects_invalid_email_verified_claim_before_persisting() {
            let realm = create_test_realm_with_name("test-realm");
            let identity = create_test_user_identity_with_realm(&realm);
            let caller_id = caller_of(&identity);
            let mut repository = MockIdentityProviderRepository::new();
            repository.expect_create_identity_provider().never();
            let service = manager_service(realm, caller_id, repository);

            let result = service
                .create_identity_provider(
                    identity,
                    CreateIdentityProviderInput {
                        realm_name: "test-realm".to_string(),
                        alias: "entra".to_string(),
                        provider_id: "oidc".to_string(),
                        enabled: true,
                        display_name: None,
                        first_broker_login_flow_alias: None,
                        post_broker_login_flow_alias: None,
                        store_token: false,
                        add_read_token_role_on_create: false,
                        trust_email: true,
                        link_only: false,
                        config: json!({
                            "client_id": "client",
                            "email_verified_claim": "bad claim"
                        }),
                    },
                )
                .await;

            assert!(
                matches!(result, Err(CoreError::InvalidProviderConfiguration(_))),
                "got {result:?}"
            );
        }

        #[tokio::test]
        async fn create_drops_empty_email_verified_claim_before_persisting() {
            let realm = create_test_realm_with_name("test-realm");
            let realm_id = realm.id;
            let identity = create_test_user_identity_with_realm(&realm);
            let caller_id = caller_of(&identity);
            let mut repository = MockIdentityProviderRepository::new();
            repository
                .expect_exists_identity_provider_by_realm_and_alias()
                .times(1)
                .return_once(|_, _| Box::pin(async { Ok(false) }));
            repository
                .expect_create_identity_provider()
                .withf(|req| req.config.get("email_verified_claim").is_none())
                .times(1)
                .return_once(move |req| {
                    let provider = IdentityProvider::new(IdentityProviderCreationConfig {
                        realm_id,
                        alias: req.alias,
                        provider_id: req.provider_id,
                        enabled: req.enabled,
                        display_name: req.display_name,
                        first_broker_login_flow_alias: req.first_broker_login_flow_alias,
                        post_broker_login_flow_alias: req.post_broker_login_flow_alias,
                        store_token: req.store_token,
                        add_read_token_role_on_create: req.add_read_token_role_on_create,
                        trust_email: req.trust_email,
                        link_only: req.link_only,
                        config: IdentityProviderConfig {
                            client_id: Some("client".to_string()),
                            client_secret: None,
                            extra: json!({}),
                        },
                    });
                    Box::pin(async move { Ok(provider) })
                });
            let service = manager_service(realm, caller_id, repository);

            let created = service
                .create_identity_provider(
                    identity,
                    CreateIdentityProviderInput {
                        realm_name: "test-realm".to_string(),
                        alias: "entra".to_string(),
                        provider_id: "oidc".to_string(),
                        enabled: true,
                        display_name: None,
                        first_broker_login_flow_alias: None,
                        post_broker_login_flow_alias: None,
                        store_token: false,
                        add_read_token_role_on_create: false,
                        trust_email: true,
                        link_only: false,
                        config: json!({
                            "client_id": "client",
                            "email_verified_claim": ""
                        }),
                    },
                )
                .await;

            assert!(created.is_ok(), "got {created:?}");
        }

        #[tokio::test]
        async fn update_rejects_invalid_email_verified_claim_in_patch() {
            let realm = create_test_realm_with_name("test-realm");
            let realm_id = realm.id;
            let identity = create_test_user_identity_with_realm(&realm);
            let caller_id = caller_of(&identity);
            let existing = IdentityProvider::new(IdentityProviderCreationConfig {
                realm_id,
                alias: "entra".to_string(),
                provider_id: "oidc".to_string(),
                enabled: true,
                display_name: None,
                first_broker_login_flow_alias: None,
                post_broker_login_flow_alias: None,
                store_token: false,
                add_read_token_role_on_create: false,
                trust_email: true,
                link_only: false,
                config: IdentityProviderConfig {
                    client_id: Some("client".to_string()),
                    client_secret: None,
                    extra: json!({}),
                },
            });
            let mut repository = MockIdentityProviderRepository::new();
            repository
                .expect_get_identity_provider_by_realm_and_alias()
                .times(1)
                .return_once(move |_, _| Box::pin(async move { Ok(Some(existing)) }));
            repository.expect_update_identity_provider().never();
            let service = manager_service(realm, caller_id, repository);

            let result = service
                .update_identity_provider(
                    identity,
                    UpdateIdentityProviderInput {
                        realm_name: "test-realm".to_string(),
                        alias: "entra".to_string(),
                        enabled: None,
                        display_name: None,
                        first_broker_login_flow_alias: None,
                        post_broker_login_flow_alias: None,
                        store_token: None,
                        add_read_token_role_on_create: None,
                        trust_email: None,
                        link_only: None,
                        config: None,
                        patch: IdentityProviderConfigPatch {
                            email_verified_claim: Some(Some("bad claim".to_string())),
                            ..Default::default()
                        },
                    },
                )
                .await;

            assert!(
                matches!(result, Err(CoreError::InvalidProviderConfiguration(_))),
                "got {result:?}"
            );
        }

        #[tokio::test]
        async fn update_forwards_explicit_null_email_verified_claim_to_reset_to_default() {
            let realm = create_test_realm_with_name("test-realm");
            let realm_id = realm.id;
            let identity = create_test_user_identity_with_realm(&realm);
            let caller_id = caller_of(&identity);
            let existing = IdentityProvider::new(IdentityProviderCreationConfig {
                realm_id,
                alias: "entra".to_string(),
                provider_id: "oidc".to_string(),
                enabled: true,
                display_name: None,
                first_broker_login_flow_alias: None,
                post_broker_login_flow_alias: None,
                store_token: false,
                add_read_token_role_on_create: false,
                trust_email: true,
                link_only: false,
                config: IdentityProviderConfig {
                    client_id: Some("client".to_string()),
                    client_secret: None,
                    extra: json!({"email_verified_claim": "xms_edov"}),
                },
            });
            let returned = existing.clone();
            let mut repository = MockIdentityProviderRepository::new();
            repository
                .expect_get_identity_provider_by_realm_and_alias()
                .times(1)
                .return_once(move |_, _| Box::pin(async move { Ok(Some(existing)) }));
            repository
                .expect_update_identity_provider()
                .withf(|_, req| req.patch.email_verified_claim == Some(None))
                .times(1)
                .return_once(move |_, _| Box::pin(async move { Ok(returned) }));
            let service = manager_service(realm, caller_id, repository);

            let updated = service
                .update_identity_provider(
                    identity,
                    UpdateIdentityProviderInput {
                        realm_name: "test-realm".to_string(),
                        alias: "entra".to_string(),
                        enabled: None,
                        display_name: None,
                        first_broker_login_flow_alias: None,
                        post_broker_login_flow_alias: None,
                        store_token: None,
                        add_read_token_role_on_create: None,
                        trust_email: None,
                        link_only: None,
                        config: None,
                        patch: IdentityProviderConfigPatch {
                            email_verified_claim: Some(None),
                            ..Default::default()
                        },
                    },
                )
                .await;

            assert!(updated.is_ok(), "got {updated:?}");
        }
    }

    mod ghsa_9m22_3q7g_6m4r_upstream_trust {
        use serde_json::{Value, json};

        use super::*;
        use crate::domain::abyss::identity_provider::{
            IdentityProviderConfig, IdentityProviderConfigPatch, IdentityProviderCreationConfig,
        };

        fn stored(realm: &Realm, trust_email: bool) -> IdentityProvider {
            IdentityProvider::new(IdentityProviderCreationConfig {
                realm_id: realm.id,
                alias: "corporate".to_string(),
                provider_id: "oidc".to_string(),
                enabled: true,
                display_name: None,
                first_broker_login_flow_alias: None,
                post_broker_login_flow_alias: None,
                store_token: false,
                add_read_token_role_on_create: false,
                trust_email,
                link_only: false,
                config: IdentityProviderConfig {
                    client_id: Some("client".to_string()),
                    client_secret: None,
                    extra: json!({
                        "authorization_url": "https://idp.example/authorize",
                        "token_url": "https://idp.example/token",
                        "userinfo_url": "https://idp.example/userinfo",
                        "jwks_url": "https://idp.example/jwks",
                        "issuer": "https://idp.example",
                        "scopes": "openid email",
                    }),
                },
            })
        }

        fn stored_config() -> Value {
            json!({
                "client_id": "client",
                "client_secret": "secret",
                "authorization_url": "https://idp.example/authorize",
                "token_url": "https://idp.example/token",
                "userinfo_url": "https://idp.example/userinfo",
                "jwks_url": "https://idp.example/jwks",
                "issuer": "https://idp.example",
                "scopes": "openid email",
            })
        }

        fn stored_config_with(key: &str, value: Value) -> Value {
            let mut config = stored_config();
            config[key] = value;
            config
        }

        fn no_change() -> UpdateIdentityProviderInput {
            UpdateIdentityProviderInput {
                realm_name: "test-realm".to_string(),
                alias: "corporate".to_string(),
                enabled: None,
                display_name: None,
                first_broker_login_flow_alias: None,
                post_broker_login_flow_alias: None,
                store_token: None,
                add_read_token_role_on_create: None,
                trust_email: None,
                link_only: None,
                config: None,
                patch: IdentityProviderConfigPatch::default(),
            }
        }

        fn with_patch(patch: IdentityProviderConfigPatch) -> UpdateIdentityProviderInput {
            UpdateIdentityProviderInput {
                patch,
                ..no_change()
            }
        }

        fn with_config(config: Value) -> UpdateIdentityProviderInput {
            UpdateIdentityProviderInput {
                config: Some(config),
                ..no_change()
            }
        }

        async fn update(
            permission: Permissions,
            trusted: bool,
            input: UpdateIdentityProviderInput,
        ) -> Result<IdentityProvider, CoreError> {
            let realm = create_test_realm_with_name("test-realm");
            let identity = create_test_user_identity_with_realm(&realm);
            let caller_id = caller_of(&identity);
            let existing = stored(&realm, trusted);
            let returned = existing.clone();
            let mut repository = MockIdentityProviderRepository::new();
            repository
                .expect_get_identity_provider_by_realm_and_alias()
                .return_once(move |_, _| Box::pin(async move { Ok(Some(existing)) }));
            repository
                .expect_update_identity_provider()
                .return_once(move |_, _| Box::pin(async move { Ok(returned) }));
            let role = role_with(&realm, vec![permission.name()]);

            service(realm, caller_id, vec![role], repository)
                .update_identity_provider(identity, input)
                .await
        }

        async fn create(
            permission: Permissions,
            trust_email: bool,
        ) -> Result<IdentityProvider, CoreError> {
            let realm = create_test_realm_with_name("test-realm");
            let identity = create_test_user_identity_with_realm(&realm);
            let caller_id = caller_of(&identity);
            let returned = stored(&realm, trust_email);
            let mut repository = MockIdentityProviderRepository::new();
            repository
                .expect_exists_identity_provider_by_realm_and_alias()
                .return_once(|_, _| Box::pin(async { Ok(false) }));
            repository
                .expect_create_identity_provider()
                .return_once(move |_| Box::pin(async move { Ok(returned) }));
            let role = role_with(&realm, vec![permission.name()]);

            service(realm, caller_id, vec![role], repository)
                .create_identity_provider(
                    identity,
                    CreateIdentityProviderInput {
                        realm_name: "test-realm".to_string(),
                        alias: "corporate".to_string(),
                        provider_id: "oidc".to_string(),
                        enabled: true,
                        display_name: None,
                        first_broker_login_flow_alias: None,
                        post_broker_login_flow_alias: None,
                        store_token: false,
                        add_read_token_role_on_create: false,
                        trust_email,
                        link_only: false,
                        config: stored_config(),
                    },
                )
                .await
        }

        fn trust_changes() -> Vec<UpdateIdentityProviderInput> {
            let evil = || Some("https://evil.example".to_string());
            let mut without_issuer = stored_config();
            without_issuer
                .as_object_mut()
                .expect("config is an object")
                .remove("issuer");
            vec![
                UpdateIdentityProviderInput {
                    trust_email: Some(true),
                    ..no_change()
                },
                with_patch(IdentityProviderConfigPatch {
                    authorization_url: evil(),
                    ..Default::default()
                }),
                with_patch(IdentityProviderConfigPatch {
                    token_url: evil(),
                    ..Default::default()
                }),
                with_patch(IdentityProviderConfigPatch {
                    userinfo_url: evil(),
                    ..Default::default()
                }),
                with_patch(IdentityProviderConfigPatch {
                    userinfo_url: Some(String::new()),
                    ..Default::default()
                }),
                with_patch(IdentityProviderConfigPatch {
                    client_id: Some("other".to_string()),
                    ..Default::default()
                }),
                with_patch(IdentityProviderConfigPatch {
                    email_verified_claim: Some(Some("sub".to_string())),
                    ..Default::default()
                }),
                with_config(stored_config_with(
                    "jwks_url",
                    json!("https://evil.example"),
                )),
                with_config(stored_config_with("issuer", json!("https://evil.example"))),
                with_config(stored_config_with(
                    "token_url",
                    json!("https://evil.example"),
                )),
                with_config(stored_config_with("unknown_key", json!("value"))),
                with_config(without_issuer),
                with_config(Value::Null),
            ]
        }

        #[tokio::test]
        async fn a_provider_manager_cannot_create_a_trusted_provider() {
            let result = create(Permissions::ManageIdentityProviders, true).await;

            assert!(
                matches!(result, Err(CoreError::Forbidden(_))),
                "got {result:?}"
            );
        }

        #[tokio::test]
        async fn a_provider_manager_creates_an_untrusted_provider() {
            let result = create(Permissions::ManageIdentityProviders, false).await;

            assert!(result.is_ok(), "got {result:?}");
        }

        #[tokio::test]
        async fn a_realm_manager_creates_a_trusted_provider() {
            let result = create(Permissions::ManageRealm, true).await;

            assert!(result.is_ok(), "got {result:?}");
        }

        #[tokio::test]
        async fn a_provider_manager_cannot_change_who_the_realm_trusts() {
            for (case, input) in trust_changes().into_iter().enumerate() {
                let result = update(Permissions::ManageIdentityProviders, false, input).await;

                assert!(
                    matches!(result, Err(CoreError::Forbidden(_))),
                    "case {case} got {result:?}"
                );
            }
        }

        #[tokio::test]
        async fn a_realm_manager_changes_who_the_realm_trusts() {
            for (case, input) in trust_changes().into_iter().enumerate() {
                let result = update(Permissions::ManageRealm, false, input).await;

                assert!(result.is_ok(), "case {case} got {result:?}");
            }
        }

        #[tokio::test]
        async fn a_provider_manager_keeps_the_settings_that_move_no_trust() {
            let cases = [
                UpdateIdentityProviderInput {
                    enabled: Some(false),
                    display_name: Some("Corporate".to_string()),
                    link_only: Some(true),
                    ..no_change()
                },
                UpdateIdentityProviderInput {
                    trust_email: Some(true),
                    ..no_change()
                },
                UpdateIdentityProviderInput {
                    trust_email: Some(false),
                    ..no_change()
                },
                with_patch(IdentityProviderConfigPatch {
                    client_secret: Some("rotated".to_string()),
                    scopes: Some("openid".to_string()),
                    use_pkce: Some(true),
                    ..Default::default()
                }),
                with_patch(IdentityProviderConfigPatch {
                    client_id: Some("client".to_string()),
                    token_url: Some("https://idp.example/token".to_string()),
                    email_verified_claim: Some(None),
                    ..Default::default()
                }),
                with_config(stored_config_with("client_secret", json!("rotated"))),
            ];
            for (case, input) in cases.into_iter().enumerate() {
                let result = update(Permissions::ManageIdentityProviders, true, input).await;

                assert!(result.is_ok(), "case {case} got {result:?}");
            }
        }
    }

    mod password_login_identity_provider_guard {
        use super::*;
        use crate::domain::abyss::identity_provider::{
            IdentityProviderConfigPatch, IdentityProviderCreationConfig,
        };
        use crate::domain::realm::entities::RealmSetting;

        fn realm_with_password_login(password_login_enabled: bool) -> Realm {
            let mut realm = create_test_realm_with_name("test-realm");
            let mut settings = RealmSetting::new(realm.id, None);
            settings.password_login_enabled = password_login_enabled;
            realm.settings = Some(settings);
            realm
        }

        fn test_provider(realm: &Realm, alias: &str, enabled: bool) -> IdentityProvider {
            IdentityProvider::new(IdentityProviderCreationConfig {
                realm_id: realm.id,
                alias: alias.to_string(),
                provider_id: "oidc".to_string(),
                enabled,
                display_name: Some(alias.to_string()),
                first_broker_login_flow_alias: None,
                post_broker_login_flow_alias: None,
                store_token: false,
                add_read_token_role_on_create: false,
                trust_email: false,
                link_only: false,
                config: serde_json::from_value(serde_json::json!({
                    "client_id": "client",
                    "client_secret": "secret",
                    "authorization_url": "https://idp.example.com/authorize",
                    "token_url": "https://idp.example.com/token",
                    "scopes": ["openid", "email"],
                }))
                .expect("valid test provider config"),
            })
        }

        fn disable_input(alias: &str) -> UpdateIdentityProviderInput {
            UpdateIdentityProviderInput {
                realm_name: "test-realm".to_string(),
                alias: alias.to_string(),
                enabled: Some(false),
                display_name: None,
                first_broker_login_flow_alias: None,
                post_broker_login_flow_alias: None,
                store_token: None,
                add_read_token_role_on_create: None,
                trust_email: None,
                link_only: None,
                config: None,
                patch: IdentityProviderConfigPatch::default(),
            }
        }

        #[tokio::test]
        async fn update_refuses_disabling_last_enabled_provider_when_password_login_disabled() {
            let realm = realm_with_password_login(false);
            let identity = create_test_user_identity_with_realm(&realm);
            let caller_id = caller_of(&identity);
            let admin = role_with(&realm, vec![Permissions::ManageIdentityProviders.name()]);
            let okta = test_provider(&realm, "okta", true);
            let okta_for_get = okta.clone();
            let okta_for_list = okta.clone();

            let mut repository = MockIdentityProviderRepository::new();
            repository
                .expect_get_identity_provider_by_realm_and_alias()
                .times(1)
                .return_once(move |_, _| Box::pin(async move { Ok(Some(okta_for_get)) }));
            repository
                .expect_list_identity_providers_by_realm()
                .withf(|_, enabled| *enabled == Some(true))
                .times(1)
                .return_once(move |_, _| Box::pin(async move { Ok(vec![okta_for_list]) }));
            repository.expect_update_identity_provider().never();

            let service = service(realm, caller_id, vec![admin], repository);
            let err = service
                .update_identity_provider(identity, disable_input("okta"))
                .await
                .expect_err("disabling last enabled IdP must be refused");

            assert!(matches!(
                err,
                CoreError::LastIdentityProviderRequiredForPasswordLogin
            ));
        }

        #[tokio::test]
        async fn update_allows_disabling_provider_when_another_enabled_provider_remains() {
            let realm = realm_with_password_login(false);
            let identity = create_test_user_identity_with_realm(&realm);
            let caller_id = caller_of(&identity);
            let admin = role_with(&realm, vec![Permissions::ManageIdentityProviders.name()]);
            let okta = test_provider(&realm, "okta", true);
            let google = test_provider(&realm, "google", true);
            let okta_for_get = okta.clone();
            let mut updated = okta.clone();
            updated.enabled = false;

            let mut repository = MockIdentityProviderRepository::new();
            repository
                .expect_get_identity_provider_by_realm_and_alias()
                .times(1)
                .return_once(move |_, _| Box::pin(async move { Ok(Some(okta_for_get)) }));
            repository
                .expect_list_identity_providers_by_realm()
                .withf(|_, enabled| *enabled == Some(true))
                .times(1)
                .return_once(move |_, _| Box::pin(async move { Ok(vec![okta, google]) }));
            repository
                .expect_update_identity_provider()
                .times(1)
                .return_once(move |_, _| Box::pin(async move { Ok(updated) }));

            let service = service(realm, caller_id, vec![admin], repository);
            let result = service
                .update_identity_provider(identity, disable_input("okta"))
                .await
                .expect("disabling one of two enabled IdPs should succeed");

            assert!(!result.enabled);
        }

        #[tokio::test]
        async fn update_allows_disabling_last_provider_when_password_login_enabled() {
            let realm = realm_with_password_login(true);
            let identity = create_test_user_identity_with_realm(&realm);
            let caller_id = caller_of(&identity);
            let admin = role_with(&realm, vec![Permissions::ManageIdentityProviders.name()]);
            let okta = test_provider(&realm, "okta", true);
            let okta_for_get = okta.clone();
            let mut updated = okta.clone();
            updated.enabled = false;

            let mut repository = MockIdentityProviderRepository::new();
            repository
                .expect_get_identity_provider_by_realm_and_alias()
                .times(1)
                .return_once(move |_, _| Box::pin(async move { Ok(Some(okta_for_get)) }));
            repository.expect_list_identity_providers_by_realm().never();
            repository
                .expect_update_identity_provider()
                .times(1)
                .return_once(move |_, _| Box::pin(async move { Ok(updated) }));

            let service = service(realm, caller_id, vec![admin], repository);
            let result = service
                .update_identity_provider(identity, disable_input("okta"))
                .await
                .expect("disabling IdP when password login is enabled should succeed");

            assert!(!result.enabled);
        }

        #[tokio::test]
        async fn delete_refuses_last_enabled_provider_when_password_login_disabled() {
            let realm = realm_with_password_login(false);
            let identity = create_test_user_identity_with_realm(&realm);
            let caller_id = caller_of(&identity);
            let admin = role_with(&realm, vec![Permissions::ManageIdentityProviders.name()]);
            let okta = test_provider(&realm, "okta", true);
            let okta_for_get = okta.clone();

            let mut repository = MockIdentityProviderRepository::new();
            repository
                .expect_get_identity_provider_by_realm_and_alias()
                .times(1)
                .return_once(move |_, _| Box::pin(async move { Ok(Some(okta_for_get)) }));
            repository
                .expect_list_identity_providers_by_realm()
                .withf(|_, enabled| *enabled == Some(true))
                .times(1)
                .return_once(move |_, _| Box::pin(async move { Ok(vec![okta]) }));
            repository.expect_delete_identity_provider().never();

            let service = service(realm, caller_id, vec![admin], repository);
            let err = service
                .delete_identity_provider(
                    identity,
                    DeleteIdentityProviderInput {
                        realm_name: "test-realm".to_string(),
                        alias: "okta".to_string(),
                    },
                )
                .await
                .expect_err("deleting last enabled IdP must be refused");

            assert!(matches!(
                err,
                CoreError::LastIdentityProviderRequiredForPasswordLogin
            ));
        }

        #[tokio::test]
        async fn delete_allows_disabled_provider_when_password_login_disabled() {
            let realm = realm_with_password_login(false);
            let identity = create_test_user_identity_with_realm(&realm);
            let caller_id = caller_of(&identity);
            let admin = role_with(&realm, vec![Permissions::ManageIdentityProviders.name()]);
            let disabled_idp = test_provider(&realm, "legacy", false);

            let mut repository = MockIdentityProviderRepository::new();
            repository
                .expect_get_identity_provider_by_realm_and_alias()
                .times(1)
                .return_once(move |_, _| Box::pin(async move { Ok(Some(disabled_idp)) }));
            repository.expect_list_identity_providers_by_realm().never();
            repository
                .expect_delete_identity_provider()
                .times(1)
                .return_once(|_| Box::pin(async { Ok(()) }));

            let service = service(realm, caller_id, vec![admin], repository);
            service
                .delete_identity_provider(
                    identity,
                    DeleteIdentityProviderInput {
                        realm_name: "test-realm".to_string(),
                        alias: "legacy".to_string(),
                    },
                )
                .await
                .expect("deleting an already-disabled IdP should succeed");
        }
    }
}
