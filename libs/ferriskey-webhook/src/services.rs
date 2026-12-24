use std::sync::Arc;

use ferriskey_authz::FerriskeyPolicy;
use ferriskey_domain::auth::Identity;
use ferriskey_domain::client::ports::ClientRepository;
use ferriskey_domain::common::app_errors::CoreError;
use ferriskey_domain::common::pagination::{Page, PageRequest};
use ferriskey_domain::common::policies::ensure_policy;
use ferriskey_domain::realm::ports::RealmRepository;
use ferriskey_domain::realm::scope::RealmScope;
use ferriskey_domain::user::ports::{UserRepository, UserRoleRepository};
use uuid::Uuid;

use crate::endpoint::{PrivateEndpoints, reject_reserved_headers, validate_endpoint};
use crate::entities::retry_policy::RetryPolicy;
use crate::entities::webhook_delivery::{
    WebhookDelivery, WebhookDeliveryFilter, WebhookDeliverySortField,
};
use crate::entities::{
    webhook::{Webhook, WebhookFilter, WebhookSortField},
    webhook_payload::WebhookPayload,
    webhook_trigger::WebhookTrigger,
};
use crate::ports::{
    CreateWebhookInput, DeleteWebhookInput, GetWebhookDeliveryInput, GetWebhookInput,
    GetWebhookSubscribersInput, RetryWebhookDeliveryInput, RotateWebhookSecretInput,
    UpdateWebhookInput, WebhookDeliveryRepository, WebhookPolicy, WebhookRepository,
    WebhookService,
};

#[derive(Clone, Debug)]
pub struct WebhookServiceImpl<R, U, C, UR, W, D>
where
    R: RealmRepository,
    U: UserRepository,
    C: ClientRepository,
    UR: UserRoleRepository,
    W: WebhookRepository,
    D: WebhookDeliveryRepository,
{
    pub(crate) realm_repository: Arc<R>,
    pub(crate) webhook_repository: Arc<W>,
    pub(crate) webhook_delivery_repository: Arc<D>,
    pub(crate) private_endpoints: PrivateEndpoints,

    pub(crate) policy: Arc<FerriskeyPolicy<U, C, UR>>,
}

impl<R, U, C, UR, W, D> WebhookServiceImpl<R, U, C, UR, W, D>
where
    R: RealmRepository,
    U: UserRepository,
    C: ClientRepository,
    UR: UserRoleRepository,
    W: WebhookRepository,
    D: WebhookDeliveryRepository,
{
    pub fn new(
        realm_repository: Arc<R>,
        webhook_repository: Arc<W>,
        webhook_delivery_repository: Arc<D>,
        policy: Arc<FerriskeyPolicy<U, C, UR>>,
        private_endpoints: PrivateEndpoints,
    ) -> Self {
        Self {
            realm_repository,
            webhook_repository,
            webhook_delivery_repository,
            policy,
            private_endpoints,
        }
    }
}

impl<R, U, C, UR, W, D> WebhookService for WebhookServiceImpl<R, U, C, UR, W, D>
where
    R: RealmRepository,
    U: UserRepository,
    C: ClientRepository,
    UR: UserRoleRepository,
    W: WebhookRepository,
    D: WebhookDeliveryRepository,
{
    async fn list_webhooks(
        &self,
        identity: Identity,
        realm_name: String,
        request: PageRequest<WebhookFilter, WebhookSortField>,
    ) -> Result<Page<Webhook>, CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &realm_name).await?;

        ensure_policy(
            self.policy.can_view_webhook(&identity, scope.realm()).await,
            "insufficient permissions",
        )?;

        self.webhook_repository.list(&scope, &request).await
    }

    async fn get_webhooks_by_subscribers(
        &self,
        identity: Identity,
        input: GetWebhookSubscribersInput,
    ) -> Result<Vec<Webhook>, CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;

        let realm_id = scope.id();
        ensure_policy(
            self.policy.can_view_webhook(&identity, scope.realm()).await,
            "insufficient permissions",
        )?;

        let webhooks = self
            .webhook_repository
            .fetch_webhooks_by_subscriber(realm_id, input.subscriber)
            .await?;

        Ok(webhooks)
    }

    async fn get_webhook(
        &self,
        identity: Identity,
        input: GetWebhookInput,
    ) -> Result<Option<Webhook>, CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;

        let realm_id = scope.id();
        ensure_policy(
            self.policy.can_view_webhook(&identity, scope.realm()).await,
            "insufficient permissions",
        )?;

        let webhook = self
            .webhook_repository
            .get_webhook_by_id(input.webhook_id, realm_id)
            .await?;

        let webhook = match webhook {
            Some(mut webhook) => {
                let resolved = self
                    .webhook_delivery_repository
                    .resolve_retry_policy(realm_id, webhook.id)
                    .await?;
                webhook.effective_retry_policy = Some(resolved.as_override());
                Some(webhook)
            }
            None => None,
        };

        Ok(webhook)
    }

    async fn create_webhook(
        &self,
        identity: Identity,
        input: CreateWebhookInput,
    ) -> Result<Webhook, CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;

        let realm_id = scope.id();

        ensure_policy(
            self.policy
                .can_create_webhook(&identity, scope.realm())
                .await,
            "insufficient permissions",
        )?;

        let endpoint = validate_endpoint(&input.endpoint, self.private_endpoints)?;
        reject_reserved_headers(&input.headers)?;

        if !input.retry_policy.is_empty() {
            RetryPolicy::try_from(input.retry_policy)
                .map_err(|error| CoreError::InvalidWebhookRetryPolicy(error.to_string()))?;
        }

        let webhook = self
            .webhook_repository
            .create_webhook(
                realm_id,
                input.name,
                input.description,
                endpoint.to_string(),
                input.headers,
                input.subscribers,
                input.retry_policy,
            )
            .await?;

        self.webhook_repository
            .notify(
                realm_id,
                WebhookPayload::new(
                    WebhookTrigger::WebhookCreated,
                    realm_id.into(),
                    Some(webhook.clone()),
                ),
            )
            .await?;

        Ok(webhook)
    }

    async fn update_webhook(
        &self,
        identity: Identity,
        input: UpdateWebhookInput,
    ) -> Result<Webhook, CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;

        let realm_id = scope.id();

        ensure_policy(
            self.policy
                .can_update_webhook(&identity, scope.realm())
                .await,
            "insufficient permissions",
        )?;

        self.webhook_repository
            .get_webhook_by_id(input.webhook_id, realm_id)
            .await?
            .ok_or(CoreError::WebhookNotFound)?;

        let endpoint = validate_endpoint(&input.endpoint, self.private_endpoints)?;
        if let Some(headers) = input.headers.as_ref() {
            reject_reserved_headers(headers)?;
        }

        if let Some(policy) = input.retry_policy
            && !policy.is_empty()
        {
            RetryPolicy::try_from(policy)
                .map_err(|error| CoreError::InvalidWebhookRetryPolicy(error.to_string()))?;
        }

        let webhook = self
            .webhook_repository
            .update_webhook(
                realm_id,
                input.webhook_id,
                input.name,
                input.description,
                endpoint.to_string(),
                input.headers,
                input.subscribers,
                input.retry_policy,
            )
            .await?;

        self.webhook_repository
            .notify(
                realm_id,
                WebhookPayload::new(
                    WebhookTrigger::WebhookUpdated,
                    realm_id.into(),
                    Some(webhook.clone()),
                ),
            )
            .await?;

        Ok(webhook)
    }

    async fn delete_webhook(
        &self,
        identity: Identity,
        input: DeleteWebhookInput,
    ) -> Result<(), CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;

        let realm_id = scope.id();

        ensure_policy(
            self.policy
                .can_delete_webhook(&identity, scope.realm())
                .await,
            "insufficient permissions",
        )?;

        let webhook = self
            .webhook_repository
            .get_webhook_by_id(input.webhook_id, realm_id)
            .await?
            .ok_or(CoreError::WebhookNotFound)?;

        self.webhook_repository
            .delete_webhook(realm_id, input.webhook_id)
            .await?;

        self.webhook_repository
            .notify(
                realm_id,
                WebhookPayload::new(
                    WebhookTrigger::WebhookDeleted,
                    realm_id.into(),
                    Some(webhook),
                ),
            )
            .await?;

        Ok(())
    }

    async fn list_webhook_deliveries(
        &self,
        identity: Identity,
        realm_name: String,
        webhook_id: Uuid,
        request: PageRequest<WebhookDeliveryFilter, WebhookDeliverySortField>,
    ) -> Result<Page<WebhookDelivery>, CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &realm_name).await?;

        ensure_policy(
            self.policy.can_view_webhook(&identity, scope.realm()).await,
            "insufficient permissions",
        )?;

        let webhook = self
            .webhook_repository
            .get_webhook_by_id(webhook_id, scope.id())
            .await?
            .ok_or(CoreError::WebhookNotFound)?;

        self.webhook_delivery_repository
            .list(&scope, &webhook, &request)
            .await
    }

    async fn get_webhook_delivery(
        &self,
        identity: Identity,
        input: GetWebhookDeliveryInput,
    ) -> Result<WebhookDelivery, CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;

        ensure_policy(
            self.policy.can_view_webhook(&identity, scope.realm()).await,
            "insufficient permissions",
        )?;

        let delivery = self
            .webhook_delivery_repository
            .get(scope.id(), input.delivery_id)
            .await?
            .in_realm(&scope)?
            .into_inner();

        if delivery.webhook_id != input.webhook_id {
            return Err(CoreError::WebhookDeliveryNotFound);
        }

        Ok(delivery)
    }

    async fn retry_webhook_delivery(
        &self,
        identity: Identity,
        input: RetryWebhookDeliveryInput,
    ) -> Result<(), CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;

        ensure_policy(
            self.policy
                .can_update_webhook(&identity, scope.realm())
                .await,
            "insufficient permissions",
        )?;

        let delivery = self
            .webhook_delivery_repository
            .get(scope.id(), input.delivery_id)
            .await?
            .in_realm(&scope)?;

        if delivery.get().webhook_id != input.webhook_id {
            return Err(CoreError::WebhookDeliveryNotFound);
        }

        self.webhook_delivery_repository
            .requeue(scope.id(), delivery.get().id)
            .await
    }

    async fn rotate_webhook_secret(
        &self,
        identity: Identity,
        input: RotateWebhookSecretInput,
    ) -> Result<String, CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;

        ensure_policy(
            self.policy
                .can_update_webhook(&identity, scope.realm())
                .await,
            "insufficient permissions",
        )?;

        self.webhook_repository
            .rotate_secret(scope.id(), input.webhook_id)
            .await
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use chrono::Utc;
    use ferriskey_domain::client::ports::MockClientRepository;
    use ferriskey_domain::realm::{Realm, ports::MockRealmRepository};
    use ferriskey_domain::role::entities::Role;
    use ferriskey_domain::user::{
        entities::User,
        ports::{MockUserRepository, MockUserRoleRepository},
    };
    use uuid::Uuid;

    use super::*;
    use crate::entities::retry_policy::RetryPolicyOverride;
    use crate::entities::webhook_delivery::{
        DeliveryStatus, WebhookDeliveryFilter, WebhookDeliverySortField,
    };
    use crate::ports::{MockWebhookDeliveryRepository, MockWebhookRepository};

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
            permissions: vec!["manage_webhooks".to_string()],
            realm_id: realm.id,
            client_id: None,
            client: None,
            require_mfa: false,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    fn owned_webhook(id: Uuid) -> Webhook {
        Webhook {
            id,
            endpoint: "https://93.184.216.34/hook".to_string(),
            headers: HashMap::new(),
            secret: "existing-secret".to_string(),
            name: Some("existing".to_string()),
            description: None,
            subscribers: Vec::new(),
            retry_policy: RetryPolicyOverride::default(),
            effective_retry_policy: None,
            triggered_at: None,
            updated_at: Utc::now(),
            created_at: Utc::now(),
        }
    }

    fn update_input(realm_name: &str, webhook_id: Uuid) -> UpdateWebhookInput {
        UpdateWebhookInput {
            realm_name: realm_name.to_string(),
            webhook_id,
            name: Some("renamed".to_string()),
            description: None,
            endpoint: "https://93.184.216.34/hook".to_string(),
            headers: Some(HashMap::new()),
            subscribers: Vec::new(),
            retry_policy: None,
        }
    }

    fn delete_input(realm_name: &str, webhook_id: Uuid) -> DeleteWebhookInput {
        DeleteWebhookInput {
            realm_name: realm_name.to_string(),
            webhook_id,
        }
    }

    fn build_service(
        realm_repo: MockRealmRepository,
        user_repo: MockUserRepository,
        user_role_repo: MockUserRoleRepository,
        webhook_repo: MockWebhookRepository,
    ) -> WebhookServiceImpl<
        MockRealmRepository,
        MockUserRepository,
        MockClientRepository,
        MockUserRoleRepository,
        MockWebhookRepository,
        MockWebhookDeliveryRepository,
    > {
        build_service_with_deliveries(
            realm_repo,
            user_repo,
            user_role_repo,
            webhook_repo,
            MockWebhookDeliveryRepository::new(),
        )
    }

    fn build_service_with_deliveries(
        realm_repo: MockRealmRepository,
        user_repo: MockUserRepository,
        user_role_repo: MockUserRoleRepository,
        webhook_repo: MockWebhookRepository,
        delivery_repo: MockWebhookDeliveryRepository,
    ) -> WebhookServiceImpl<
        MockRealmRepository,
        MockUserRepository,
        MockClientRepository,
        MockUserRoleRepository,
        MockWebhookRepository,
        MockWebhookDeliveryRepository,
    > {
        let client_repo = MockClientRepository::new();
        let policy = Arc::new(FerriskeyPolicy::new(
            Arc::new(user_repo),
            Arc::new(client_repo),
            Arc::new(user_role_repo),
        ));
        WebhookServiceImpl::new(
            Arc::new(realm_repo),
            Arc::new(webhook_repo),
            Arc::new(delivery_repo),
            policy,
            PrivateEndpoints::Forbidden,
        )
    }

    fn allowing_realm_and_role_mocks(
        realm: &Realm,
    ) -> (MockRealmRepository, MockUserRoleRepository) {
        let mut realm_repo = MockRealmRepository::new();
        let realm_clone = realm.clone();
        realm_repo.expect_get_by_name().returning(move |_| {
            let r = realm_clone.clone();
            Box::pin(async move { Ok(Some(r)) })
        });

        let mut user_role_repo = MockUserRoleRepository::new();
        let realm_for_roles = realm.clone();
        user_role_repo.expect_get_user_roles().returning(move |_| {
            let r = realm_for_roles.clone();
            Box::pin(async move { Ok(vec![admin_role(&r)]) })
        });

        (realm_repo, user_role_repo)
    }

    /// The repository's `get_webhook_by_id` is scoped by realm, so it returns `None` both when
    /// the id belongs to a different realm and when it never existed at all — the service must
    /// not be able to act on either case, nor tell a caller which one it hit.
    #[tokio::test]
    async fn update_webhook_not_found_is_indistinguishable_for_cross_realm_and_missing_ids() {
        let realm = test_realm();
        let user = test_user(&realm);
        let (realm_repo, user_role_repo) = allowing_realm_and_role_mocks(&realm);

        let mut webhook_repo = MockWebhookRepository::new();
        webhook_repo
            .expect_get_webhook_by_id()
            .returning(|_, _| Box::pin(async { Ok(None) }));
        webhook_repo.expect_update_webhook().never();

        let service = build_service(
            realm_repo,
            MockUserRepository::new(),
            user_role_repo,
            webhook_repo,
        );

        let cross_realm_webhook_id = Uuid::new_v4();
        let cross_realm_result = service
            .update_webhook(
                Identity::User(user.clone()),
                update_input(&realm.name, cross_realm_webhook_id),
            )
            .await;

        let missing_webhook_id = Uuid::new_v4();
        let missing_result = service
            .update_webhook(
                Identity::User(user),
                update_input(&realm.name, missing_webhook_id),
            )
            .await;

        assert!(matches!(
            cross_realm_result,
            Err(CoreError::WebhookNotFound)
        ));
        assert!(matches!(missing_result, Err(CoreError::WebhookNotFound)));
        assert_eq!(
            cross_realm_result.unwrap_err().to_string(),
            missing_result.unwrap_err().to_string()
        );
    }

    #[tokio::test]
    async fn update_webhook_writes_and_notifies_when_webhook_exists_and_policy_allows() {
        let realm = test_realm();
        let user = test_user(&realm);
        let (realm_repo, user_role_repo) = allowing_realm_and_role_mocks(&realm);

        let realm_id = realm.id;
        let existing_id = Uuid::new_v4();
        let existing = owned_webhook(existing_id);

        let mut webhook_repo = MockWebhookRepository::new();
        let existing_for_lookup = existing.clone();
        webhook_repo
            .expect_get_webhook_by_id()
            .returning(move |id, rid| {
                let result =
                    (id == existing_id && rid == realm_id).then(|| existing_for_lookup.clone());
                Box::pin(async move { Ok(result) })
            });

        let updated = existing.clone();
        webhook_repo
            .expect_update_webhook()
            .times(1)
            .returning(move |_, _, _, _, _, _, _, _| {
                let webhook = updated.clone();
                Box::pin(async move { Ok(webhook) })
            });

        webhook_repo
            .expect_notify::<Webhook>()
            .times(1)
            .returning(|_, _| Box::pin(async { Ok(()) }));

        let service = build_service(
            realm_repo,
            MockUserRepository::new(),
            user_role_repo,
            webhook_repo,
        );

        let result = service
            .update_webhook(Identity::User(user), update_input(&realm.name, existing_id))
            .await;

        assert!(result.is_ok());
    }

    /// Mirrors `update_webhook_not_found_is_indistinguishable_for_cross_realm_and_missing_ids`:
    /// `delete_webhook` must fail closed on the same realm-scoped precondition, not merely fetch
    /// it and delete anyway — that gap is exactly what shipped in the finding.
    #[tokio::test]
    async fn delete_webhook_not_found_is_indistinguishable_for_cross_realm_and_missing_ids() {
        let realm = test_realm();
        let user = test_user(&realm);
        let (realm_repo, user_role_repo) = allowing_realm_and_role_mocks(&realm);

        let mut webhook_repo = MockWebhookRepository::new();
        webhook_repo
            .expect_get_webhook_by_id()
            .returning(|_, _| Box::pin(async { Ok(None) }));
        webhook_repo.expect_delete_webhook().never();

        let service = build_service(
            realm_repo,
            MockUserRepository::new(),
            user_role_repo,
            webhook_repo,
        );

        let cross_realm_webhook_id = Uuid::new_v4();
        let cross_realm_result = service
            .delete_webhook(
                Identity::User(user.clone()),
                delete_input(&realm.name, cross_realm_webhook_id),
            )
            .await;

        let missing_webhook_id = Uuid::new_v4();
        let missing_result = service
            .delete_webhook(
                Identity::User(user),
                delete_input(&realm.name, missing_webhook_id),
            )
            .await;

        assert!(matches!(
            cross_realm_result,
            Err(CoreError::WebhookNotFound)
        ));
        assert!(matches!(missing_result, Err(CoreError::WebhookNotFound)));
        assert_eq!(
            cross_realm_result.unwrap_err().to_string(),
            missing_result.unwrap_err().to_string()
        );
    }

    #[tokio::test]
    async fn delete_webhook_deletes_and_notifies_when_webhook_exists_and_policy_allows() {
        let realm = test_realm();
        let user = test_user(&realm);
        let (realm_repo, user_role_repo) = allowing_realm_and_role_mocks(&realm);

        let realm_id = realm.id;
        let existing_id = Uuid::new_v4();
        let existing = owned_webhook(existing_id);

        let mut webhook_repo = MockWebhookRepository::new();
        let existing_for_lookup = existing.clone();
        webhook_repo
            .expect_get_webhook_by_id()
            .returning(move |id, rid| {
                let result =
                    (id == existing_id && rid == realm_id).then(|| existing_for_lookup.clone());
                Box::pin(async move { Ok(result) })
            });

        webhook_repo
            .expect_delete_webhook()
            .times(1)
            .returning(|_, _| Box::pin(async { Ok(()) }));

        webhook_repo
            .expect_notify::<Webhook>()
            .times(1)
            .returning(|_, _| Box::pin(async { Ok(()) }));

        let service = build_service(
            realm_repo,
            MockUserRepository::new(),
            user_role_repo,
            webhook_repo,
        );

        let result = service
            .delete_webhook(Identity::User(user), delete_input(&realm.name, existing_id))
            .await;

        assert!(result.is_ok());
    }

    fn list_request() -> PageRequest<WebhookFilter, WebhookSortField> {
        PageRequest {
            filter: WebhookFilter {
                name: Some("hook".to_string()),
                has_subscribers: Some(false),
                secure_endpoint: Some(true),
                ..WebhookFilter::default()
            },
            ..PageRequest::default()
        }
    }

    #[tokio::test]
    async fn list_webhooks_refuses_a_caller_without_view_rights_before_listing() {
        let realm = test_realm();
        let user = test_user(&realm);
        let (realm_repo, _) = allowing_realm_and_role_mocks(&realm);
        let mut user_role_repo = MockUserRoleRepository::new();
        user_role_repo
            .expect_get_user_roles()
            .returning(|_| Box::pin(async { Ok(vec![]) }));

        let mut webhook_repo = MockWebhookRepository::new();
        webhook_repo.expect_list().never();

        let service = build_service(
            realm_repo,
            MockUserRepository::new(),
            user_role_repo,
            webhook_repo,
        );

        let result = service
            .list_webhooks(Identity::User(user), realm.name.clone(), list_request())
            .await;

        assert!(
            matches!(result, Err(CoreError::Forbidden(_))),
            "got {result:?}"
        );
    }

    #[tokio::test]
    async fn list_webhooks_pages_the_resolved_realm_with_the_request() {
        let realm = test_realm();
        let realm_id = realm.id;
        let user = test_user(&realm);
        let (realm_repo, user_role_repo) = allowing_realm_and_role_mocks(&realm);
        let listed = owned_webhook(Uuid::new_v4());
        let expected_id = listed.id;

        let mut webhook_repo = MockWebhookRepository::new();
        webhook_repo
            .expect_list()
            .withf(move |scope, request| scope.id() == realm_id && *request == list_request())
            .times(1)
            .return_once(move |_, request| {
                let page = Page::new(vec![listed], 1, request.page, request.limit);
                Box::pin(async move { Ok(page) })
            });

        let service = build_service(
            realm_repo,
            MockUserRepository::new(),
            user_role_repo,
            webhook_repo,
        );

        let page = service
            .list_webhooks(Identity::User(user), realm.name.clone(), list_request())
            .await
            .expect("listing succeeds");

        assert_eq!(page.metadata().total, 1);
        assert_eq!(page.data()[0].id, expected_id);
    }

    fn deliveries_request() -> PageRequest<WebhookDeliveryFilter, WebhookDeliverySortField> {
        PageRequest {
            filter: WebhookDeliveryFilter {
                event: Some(WebhookTrigger::UserCreated),
                status: Some(DeliveryStatus::Failed),
                resource_id: Some(Uuid::nil()),
                ..WebhookDeliveryFilter::default()
            },
            ..PageRequest::default()
        }
    }

    #[tokio::test]
    async fn list_webhook_deliveries_refuses_a_caller_without_view_rights_before_listing() {
        let realm = test_realm();
        let user = test_user(&realm);
        let (realm_repo, _) = allowing_realm_and_role_mocks(&realm);
        let mut user_role_repo = MockUserRoleRepository::new();
        user_role_repo
            .expect_get_user_roles()
            .returning(|_| Box::pin(async { Ok(vec![]) }));

        let mut webhook_repo = MockWebhookRepository::new();
        webhook_repo.expect_get_webhook_by_id().never();
        let mut delivery_repo = MockWebhookDeliveryRepository::new();
        delivery_repo.expect_list().never();

        let service = build_service_with_deliveries(
            realm_repo,
            MockUserRepository::new(),
            user_role_repo,
            webhook_repo,
            delivery_repo,
        );

        let result = service
            .list_webhook_deliveries(
                Identity::User(user),
                realm.name.clone(),
                Uuid::new_v4(),
                deliveries_request(),
            )
            .await;

        assert!(
            matches!(result, Err(CoreError::Forbidden(_))),
            "got {result:?}"
        );
    }

    #[tokio::test]
    async fn list_webhook_deliveries_of_a_webhook_outside_the_realm_is_not_found() {
        let realm = test_realm();
        let user = test_user(&realm);
        let (realm_repo, user_role_repo) = allowing_realm_and_role_mocks(&realm);

        let mut webhook_repo = MockWebhookRepository::new();
        webhook_repo
            .expect_get_webhook_by_id()
            .times(1)
            .returning(|_, _| Box::pin(async { Ok(None) }));
        let mut delivery_repo = MockWebhookDeliveryRepository::new();
        delivery_repo.expect_list().never();

        let service = build_service_with_deliveries(
            realm_repo,
            MockUserRepository::new(),
            user_role_repo,
            webhook_repo,
            delivery_repo,
        );

        let result = service
            .list_webhook_deliveries(
                Identity::User(user),
                realm.name.clone(),
                Uuid::new_v4(),
                deliveries_request(),
            )
            .await;

        assert!(
            matches!(result, Err(CoreError::WebhookNotFound)),
            "got {result:?}"
        );
    }

    #[tokio::test]
    async fn list_webhook_deliveries_pages_the_proven_webhook_with_the_request() {
        let realm = test_realm();
        let realm_id = realm.id;
        let user = test_user(&realm);
        let (realm_repo, user_role_repo) = allowing_realm_and_role_mocks(&realm);
        let webhook_id = Uuid::new_v4();
        let webhook = owned_webhook(webhook_id);

        let mut webhook_repo = MockWebhookRepository::new();
        webhook_repo
            .expect_get_webhook_by_id()
            .withf(move |id, rid| *id == webhook_id && *rid == realm_id)
            .times(1)
            .return_once(move |_, _| Box::pin(async move { Ok(Some(webhook)) }));

        let listed = WebhookDelivery::pending(
            realm_id,
            webhook_id,
            WebhookTrigger::UserCreated,
            Uuid::nil(),
            serde_json::json!({}),
            Utc::now(),
        );
        let expected_id = listed.id;
        let mut delivery_repo = MockWebhookDeliveryRepository::new();
        delivery_repo
            .expect_list()
            .withf(move |scope, webhook, request| {
                scope.id() == realm_id
                    && webhook.id == webhook_id
                    && *request == deliveries_request()
            })
            .times(1)
            .return_once(move |_, _, request| {
                let page = Page::new(vec![listed], 1, request.page, request.limit);
                Box::pin(async move { Ok(page) })
            });

        let service = build_service_with_deliveries(
            realm_repo,
            MockUserRepository::new(),
            user_role_repo,
            webhook_repo,
            delivery_repo,
        );

        let page = service
            .list_webhook_deliveries(
                Identity::User(user),
                realm.name.clone(),
                webhook_id,
                deliveries_request(),
            )
            .await
            .expect("listing succeeds");

        assert_eq!(page.metadata().total, 1);
        assert_eq!(page.data()[0].id, expected_id);
    }
}
