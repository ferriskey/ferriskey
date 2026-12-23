use std::collections::HashMap;

use ferriskey_domain::realm::RealmId;
use ferriskey_domain::realm::scope::RealmScope;
use ferriskey_security::crypto::secret_cipher::SecretCipher;
use ferriskey_webhook::signing::generate_secret;
use serde::Serialize;
use serde_json::to_value;
use uuid::Uuid;

use crate::domain::common::pagination::{Page, PageRequest};
use crate::domain::{
    common::entities::app_errors::CoreError,
    webhook::{
        entities::{
            webhook::{Webhook, WebhookFilter, WebhookSortField},
            webhook_payload::WebhookPayload,
            webhook_trigger::WebhookTrigger,
        },
        ports::WebhookRepository,
    },
};
use crate::infrastructure::pagination::{SortColumn, contains, paginate, within_naive};

use chrono::Utc;
use sea_orm::ActiveValue::Set;
use sea_orm::{
    ColumnTrait, Condition, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder, QuerySelect,
    QueryTrait, RelationTrait, Select,
};
use tokio::sync::mpsc;
use tracing::{error, warn};

use crate::domain::common::generate_timestamp;
use crate::domain::webhook::entities::retry_policy::{RetryPolicy, RetryPolicyOverride};
use crate::domain::webhook::entities::webhook_delivery::WebhookDelivery;
use crate::domain::webhook::entities::webhook_subscriber::WebhookSubscriber;
use crate::domain::webhook::ports::WebhookDeliveryRepository;
use crate::entity::webhook_subscribers::{
    ActiveModel as WebhookSubscriberActiveModel, Column as WebhookSubscriberColumn,
    Entity as WebhookSubscriberEntity,
};
use crate::entity::webhooks::{
    ActiveModel as WebhookActiveModel, Column as WebhookColumn, Entity as WebhookEntity,
    Model as WebhookModel, Relation as WebhookRelation,
};
use crate::infrastructure::seawatch::repositories::security_event_postgres_repository::PostgresSecurityEventRepository;
use crate::infrastructure::webhook::repositories::webhook_delivery_repository::PostgresWebhookDeliveryRepository;
use ferriskey_webhook::endpoint::PrivateEndpoints;

use crate::entity::webhook_subscribers::Model as WebhookSubscriberModel;
use crate::infrastructure::webhook::delivery::{self, DeliveryJob};

fn as_column(value: Option<u32>) -> Option<i32> {
    value.and_then(|value| i32::try_from(value).ok())
}

fn column_update(
    policy: Option<RetryPolicyOverride>,
    field: impl Fn(RetryPolicyOverride) -> Option<u32>,
) -> sea_orm::ActiveValue<Option<i32>> {
    match policy {
        Some(policy) => Set(as_column(field(policy))),
        None => sea_orm::ActiveValue::NotSet,
    }
}

pub const WEBHOOK_SECRET_PURPOSE: &str = "webhooks.secret";

#[derive(Debug, Clone)]
pub struct PostgresWebhookRepository {
    pub db: DatabaseConnection,
    deliveries: PostgresWebhookDeliveryRepository,
    delivery_sender: mpsc::Sender<DeliveryJob>,
    private_endpoints: PrivateEndpoints,
    cipher: SecretCipher,
}

impl PostgresWebhookRepository {
    pub fn new(db: DatabaseConnection, private_endpoints: PrivateEndpoints) -> Self {
        Self::with_cipher(db, private_endpoints, SecretCipher::disabled())
    }

    pub fn with_cipher(
        db: DatabaseConnection,
        private_endpoints: PrivateEndpoints,
        cipher: SecretCipher,
    ) -> Self {
        let security_events =
            PostgresSecurityEventRepository::with_cipher(db.clone(), cipher.clone());
        Self::with_cipher_and_security_events(db, private_endpoints, cipher, security_events)
    }

    pub fn with_cipher_and_security_events(
        db: DatabaseConnection,
        private_endpoints: PrivateEndpoints,
        cipher: SecretCipher,
        security_events: PostgresSecurityEventRepository,
    ) -> Self {
        let deliveries = PostgresWebhookDeliveryRepository::new(db.clone());
        let delivery_sender = delivery::spawn_dispatcher(deliveries.clone(), security_events);

        Self {
            db,
            deliveries,
            delivery_sender,
            private_endpoints,
            cipher,
        }
    }

    fn seal_secret(&self, id: Uuid, secret: &str) -> Result<String, CoreError> {
        self.cipher
            .seal(WEBHOOK_SECRET_PURPOSE, &id.to_string(), secret)
            .map_err(|error| CoreError::Configuration(error.to_string()))
    }

    fn webhook_of(&self, mut model: WebhookModel) -> Result<Webhook, CoreError> {
        model.secret = self
            .cipher
            .open(WEBHOOK_SECRET_PURPOSE, &model.id.to_string(), &model.secret)
            .map_err(|error| CoreError::Configuration(error.to_string()))?;

        Ok(Webhook::from(model))
    }

    /// Every field but the signing secret, which is left empty and never opened. For
    /// listing and management reads, so a secret this replica cannot open does not
    /// hide or lock the webhook. Only `webhook_of` feeds a delivery.
    fn metadata_of(mut model: WebhookModel) -> Webhook {
        model.secret = String::new();
        Webhook::from(model)
    }

    async fn find_in_realm(
        &self,
        webhook_id: Uuid,
        realm_id: RealmId,
    ) -> Result<Option<WebhookModel>, CoreError> {
        WebhookEntity::find()
            .filter(WebhookColumn::RealmId.eq::<Uuid>(realm_id.into()))
            .filter(WebhookColumn::Id.eq(webhook_id))
            .one(&self.db)
            .await
            .map_err(|_| CoreError::InternalServerError)
    }

    async fn subscribed_models(
        &self,
        realm_id: RealmId,
        subscriber: WebhookTrigger,
    ) -> Result<Vec<WebhookModel>, CoreError> {
        WebhookEntity::find()
            .join(
                sea_orm::JoinType::InnerJoin,
                WebhookRelation::WebhookSubscribers.def(),
            )
            .filter(WebhookColumn::RealmId.eq::<Uuid>(realm_id.into()))
            .filter(WebhookSubscriberColumn::Name.eq(subscriber.to_string()))
            .all(&self.db)
            .await
            .map_err(|e| {
                error!("Failed to fetch webhooks by subscriber: {}", e);
                CoreError::InternalServerError
            })
    }
}

impl SortColumn<WebhookEntity> for WebhookSortField {
    fn column(&self) -> WebhookColumn {
        match self {
            WebhookSortField::Name => WebhookColumn::Name,
            WebhookSortField::Endpoint => WebhookColumn::Endpoint,
            WebhookSortField::TriggeredAt => WebhookColumn::TriggeredAt,
            WebhookSortField::CreatedAt => WebhookColumn::CreatedAt,
            WebhookSortField::UpdatedAt => WebhookColumn::UpdatedAt,
        }
    }
}

const SECURE_ENDPOINT_PATTERN: &str = "https://%";

fn search(value: &str) -> Condition {
    Condition::any()
        .add(contains(WebhookColumn::Name, value))
        .add(contains(WebhookColumn::Endpoint, value))
}

fn listing_select(realm_id: Uuid, filter: &WebhookFilter) -> Select<WebhookEntity> {
    WebhookEntity::find()
        .filter(WebhookColumn::RealmId.eq(realm_id))
        .filter(within_naive(WebhookColumn::CreatedAt, &filter.created))
        .apply_if(filter.search.as_deref(), |select, value| {
            select.filter(search(value))
        })
        .apply_if(filter.name.as_deref(), |select, value| {
            select.filter(contains(WebhookColumn::Name, value))
        })
        .apply_if(filter.endpoint.as_deref(), |select, value| {
            select.filter(contains(WebhookColumn::Endpoint, value))
        })
        .apply_if(filter.triggered, |select, triggered| {
            select.filter(if triggered {
                WebhookColumn::TriggeredAt.is_not_null()
            } else {
                WebhookColumn::TriggeredAt.is_null()
            })
        })
        .apply_if(filter.has_subscribers, |select, present| {
            let subscribed = WebhookSubscriberEntity::find()
                .select_only()
                .column(WebhookSubscriberColumn::WebhookId)
                .into_query();
            select.filter(if present {
                WebhookColumn::Id.in_subquery(subscribed)
            } else {
                WebhookColumn::Id.not_in_subquery(subscribed)
            })
        })
        .apply_if(filter.secure_endpoint, |select, secure| {
            select.filter(if secure {
                WebhookColumn::Endpoint.like(SECURE_ENDPOINT_PATTERN)
            } else {
                WebhookColumn::Endpoint.not_like(SECURE_ENDPOINT_PATTERN)
            })
        })
}

impl WebhookRepository for PostgresWebhookRepository {
    async fn list(
        &self,
        scope: &RealmScope,
        request: &PageRequest<WebhookFilter, WebhookSortField>,
    ) -> Result<Page<Webhook>, CoreError> {
        let select = listing_select(scope.id().into(), &request.filter);
        let (models, total) = paginate(&self.db, select, request).await.map_err(|e| {
            error!("error listing webhooks: {:?}", e);
            CoreError::InternalServerError
        })?;

        let webhook_ids: Vec<Uuid> = models.iter().map(|model| model.id).collect();
        let mut subscribers: HashMap<Uuid, Vec<WebhookSubscriber>> = HashMap::new();
        if !webhook_ids.is_empty() {
            let rows = WebhookSubscriberEntity::find()
                .filter(WebhookSubscriberColumn::WebhookId.is_in(webhook_ids))
                .order_by_asc(WebhookSubscriberColumn::Id)
                .all(&self.db)
                .await
                .map_err(|e| {
                    error!("error loading subscribers of listed webhooks: {:?}", e);
                    CoreError::InternalServerError
                })?;
            for row in rows {
                let subscriber = WebhookSubscriber::try_from(row).map_err(|e| {
                    error!("invalid subscriber of a listed webhook: {:?}", e);
                    CoreError::InternalServerError
                })?;
                subscribers
                    .entry(subscriber.webhook_id)
                    .or_default()
                    .push(subscriber);
            }
        }

        let webhooks = models
            .into_iter()
            .map(|model| {
                let id = model.id;
                let mut webhook = Self::metadata_of(model);
                webhook.subscribers = subscribers.remove(&id).unwrap_or_default();
                webhook
            })
            .collect();

        Ok(Page::new(webhooks, total, request.page, request.limit))
    }

    async fn fetch_webhooks_by_subscriber(
        &self,
        realm_id: RealmId,
        subscriber: WebhookTrigger,
    ) -> Result<Vec<Webhook>, CoreError> {
        Ok(self
            .subscribed_models(realm_id, subscriber)
            .await?
            .into_iter()
            .map(Self::metadata_of)
            .collect())
    }

    async fn get_webhook_by_id(
        &self,
        webhook_id: Uuid,
        realm_id: RealmId,
    ) -> Result<Option<Webhook>, CoreError> {
        let mut webhook = self
            .find_in_realm(webhook_id, realm_id)
            .await?
            .map(Self::metadata_of);

        if let Some(ref mut webhook) = webhook {
            let subscribers = WebhookSubscriberEntity::find()
                .filter(WebhookSubscriberColumn::WebhookId.eq(webhook_id))
                .all(&self.db)
                .await
                .map_err(|_| CoreError::InternalServerError)?
                .into_iter()
                .map(|s| s.try_into())
                .collect::<Result<Vec<_>, _>>()
                .map_err(|_| CoreError::InternalServerError)?;

            webhook.subscribers = subscribers;
        }

        Ok(webhook)
    }

    async fn get_deliverable_webhook(
        &self,
        webhook_id: Uuid,
        realm_id: RealmId,
    ) -> Result<Option<Webhook>, CoreError> {
        self.find_in_realm(webhook_id, realm_id)
            .await?
            .map(|model| self.webhook_of(model))
            .transpose()
    }

    async fn create_webhook(
        &self,
        realm_id: RealmId,
        name: Option<String>,
        description: Option<String>,
        endpoint: String,
        headers: HashMap<String, String>,
        subscribers: Vec<WebhookTrigger>,
        retry_policy: RetryPolicyOverride,
    ) -> Result<Webhook, CoreError> {
        let (_, timestamp) = generate_timestamp();
        let subscription_id = Uuid::new_v7(timestamp);
        let headers_json = to_value(headers).unwrap_or_default();

        let mut webhook = WebhookEntity::insert(WebhookActiveModel {
            id: Set(subscription_id),
            endpoint: Set(endpoint),
            headers: Set(headers_json),
            secret: Set(self.seal_secret(subscription_id, &generate_secret())?),
            name: Set(name),
            description: Set(description),
            realm_id: Set(realm_id.into()),
            triggered_at: Set(None),
            last_delivery_status: Set(None),
            last_delivery_error: Set(None),
            created_at: Set(Utc::now().naive_utc()),
            updated_at: Set(Utc::now().naive_utc()),
            retry_max_attempts: Set(as_column(retry_policy.max_attempts)),
            retry_base_delay_ms: Set(as_column(retry_policy.base_delay_ms)),
            retry_max_delay_ms: Set(as_column(retry_policy.max_delay_ms)),
            retry_max_total_delay_ms: Set(as_column(retry_policy.max_total_delay_ms)),
        })
        .exec_with_returning(&self.db)
        .await
        .map_err(|e| {
            error!("Failed to create webhook: {}", e);
            CoreError::InternalServerError
        })
        .and_then(|model| self.webhook_of(model))?;

        let subscribers: Vec<WebhookSubscriber> = if subscribers.is_empty() {
            Vec::new()
        } else {
            let subscribers_model: Vec<WebhookSubscriberModel> =
                WebhookSubscriberEntity::insert_many(subscribers.iter().map(|value| {
                    WebhookSubscriberActiveModel {
                        id: Set(Uuid::new_v7(timestamp)),
                        name: Set(value.to_string()),
                        webhook_id: Set(subscription_id),
                    }
                }))
                .exec_with_returning(&self.db)
                .await
                .map_err(|_| CoreError::InternalServerError)?;

            subscribers_model
                .iter()
                .map(|value| value.clone().try_into())
                .collect::<Result<Vec<_>, _>>()
                .map_err(|_| CoreError::InternalServerError)?
        };

        webhook.subscribers = subscribers;
        Ok(webhook)
    }

    async fn update_webhook(
        &self,
        realm_id: RealmId,
        id: Uuid,
        name: Option<String>,
        description: Option<String>,
        endpoint: String,
        headers: Option<HashMap<String, String>>,
        subscribers: Vec<WebhookTrigger>,
        retry_policy: Option<RetryPolicyOverride>,
    ) -> Result<Webhook, CoreError> {
        let update_result = WebhookEntity::update_many()
            .set(WebhookActiveModel {
                name: Set(name),
                description: Set(description),
                endpoint: Set(endpoint),
                // `NotSet` leaves the column alone — the caller said nothing
                // about headers, so the stored ones stay.
                headers: match headers {
                    Some(headers) => Set(to_value(headers).unwrap_or_default()),
                    None => sea_orm::ActiveValue::NotSet,
                },
                updated_at: Set(Utc::now().naive_utc()),
                retry_max_attempts: column_update(retry_policy, |p| p.max_attempts),
                retry_base_delay_ms: column_update(retry_policy, |p| p.base_delay_ms),
                retry_max_delay_ms: column_update(retry_policy, |p| p.max_delay_ms),
                retry_max_total_delay_ms: column_update(retry_policy, |p| p.max_total_delay_ms),
                ..Default::default()
            })
            .filter(WebhookColumn::Id.eq(id))
            .filter(WebhookColumn::RealmId.eq::<Uuid>(realm_id.into()))
            .exec(&self.db)
            .await
            .map_err(|_| CoreError::InternalServerError)?;

        if update_result.rows_affected == 0 {
            return Err(CoreError::WebhookNotFound);
        }

        WebhookSubscriberEntity::delete_many()
            .filter(WebhookSubscriberColumn::WebhookId.eq(id))
            .exec(&self.db)
            .await
            .map_err(|_| CoreError::InternalServerError)?;

        let mut derived_subscribers = Vec::new();
        for subscriber in subscribers {
            let (_, timestamp) = generate_timestamp();

            let subscription_id = Uuid::new_v7(timestamp);
            let subscriber = WebhookSubscriberActiveModel {
                id: Set(subscription_id),
                name: Set(subscriber.to_string()),
                webhook_id: Set(id),
            };

            derived_subscribers.push(subscriber);
        }

        let subscribers = if derived_subscribers.is_empty() {
            Vec::new()
        } else {
            WebhookSubscriberEntity::insert_many(derived_subscribers)
                .exec_with_returning(&self.db)
                .await
                .map_err(|_| CoreError::InternalServerError)?
                .iter()
                .map(|value| value.clone().try_into())
                .collect::<Result<Vec<_>, _>>()
                .map_err(|_| CoreError::InternalServerError)?
        };

        let mut webhook = WebhookEntity::find()
            .filter(WebhookColumn::Id.eq(id))
            .filter(WebhookColumn::RealmId.eq::<Uuid>(realm_id.into()))
            .one(&self.db)
            .await
            .map_err(|_| CoreError::InternalServerError)?
            .ok_or(CoreError::WebhookNotFound)
            .map(Self::metadata_of)?;

        webhook.subscribers = subscribers;

        Ok(webhook)
    }

    async fn delete_webhook(&self, realm_id: RealmId, id: Uuid) -> Result<(), CoreError> {
        let delete_result = WebhookEntity::delete_many()
            .filter(WebhookColumn::Id.eq(id))
            .filter(WebhookColumn::RealmId.eq::<Uuid>(realm_id.into()))
            .exec(&self.db)
            .await
            .map_err(|_| CoreError::InternalServerError)?;

        if delete_result.rows_affected == 0 {
            return Err(CoreError::WebhookNotFound);
        }

        Ok(())
    }

    async fn rotate_secret(&self, realm_id: RealmId, id: Uuid) -> Result<String, CoreError> {
        let secret = generate_secret();

        let result = WebhookEntity::update_many()
            .set(WebhookActiveModel {
                secret: Set(self.seal_secret(id, &secret)?),
                updated_at: Set(Utc::now().naive_utc()),
                ..Default::default()
            })
            .filter(WebhookColumn::Id.eq(id))
            .filter(WebhookColumn::RealmId.eq::<Uuid>(realm_id.into()))
            .exec(&self.db)
            .await
            .map_err(|e| {
                error!("Failed to rotate webhook secret: {}", e);
                CoreError::InternalServerError
            })?;

        if result.rows_affected == 0 {
            return Err(CoreError::WebhookNotFound);
        }

        Ok(secret)
    }

    async fn notify<T: Send + Sync + Serialize + Clone + 'static>(
        &self,
        realm_id: RealmId,
        payload: WebhookPayload<T>,
    ) -> Result<(), CoreError> {
        let webhooks = match self
            .subscribed_models(realm_id, payload.event.clone())
            .await
        {
            Ok(webhooks) => webhooks,
            Err(err) => {
                error!("Failed to fetch webhooks: {:?}", err);
                return Ok(());
            }
        };

        if webhooks.is_empty() {
            return Ok(());
        }

        let document = match to_value(&payload) {
            Ok(document) => document,
            Err(err) => {
                error!("Failed to serialize webhook payload: {:?}", err);
                return Ok(());
            }
        };

        let body = match serde_json::to_vec(&document) {
            Ok(body) => std::sync::Arc::new(body),
            Err(err) => {
                error!("Failed to serialize webhook payload: {:?}", err);
                return Ok(());
            }
        };

        for model in webhooks {
            let webhook_id = model.id;
            let delivery = WebhookDelivery::pending(
                realm_id,
                webhook_id,
                payload.event.clone(),
                payload.resource_id,
                document.clone(),
                Utc::now(),
            );
            let delivery_id = delivery.id;
            let attempt_count = delivery.attempt_count;
            let created_at = delivery.created_at;

            if let Err(err) = self.deliveries.enqueue(delivery).await {
                error!(
                    %webhook_id,
                    error = ?err,
                    "failed to record a webhook delivery; the event is lost"
                );
                continue;
            }

            // The delivery is recorded first: a secret this replica cannot open only
            // skips the immediate send, and the outbox worker settles the attempt.
            let webhook = match self.webhook_of(model) {
                Ok(webhook) => webhook,
                Err(err) => {
                    error!(
                        %webhook_id,
                        %delivery_id,
                        error = ?err,
                        "cannot open the webhook signing secret; leaving the delivery to the outbox worker"
                    );
                    continue;
                }
            };

            let policy = match self
                .deliveries
                .resolve_retry_policy(realm_id, webhook.id)
                .await
            {
                Ok(policy) => policy,
                Err(_) => RetryPolicy::SYSTEM_DEFAULT,
            };

            let job = DeliveryJob {
                delivery_id,
                realm_id,
                webhook_id: webhook.id,
                event: payload.event.clone(),
                endpoint: webhook.endpoint,
                headers: webhook.headers,
                secret: webhook.secret,
                body: body.clone(),
                attempt_count,
                created_at,
                policy,
                private_endpoints: self.private_endpoints,
            };

            if let Err(err) = self.delivery_sender.try_send(job) {
                let reason = match err {
                    mpsc::error::TrySendError::Full(_) => "queue is full",
                    mpsc::error::TrySendError::Closed(_) => "dispatcher is not running",
                };
                warn!(
                    webhook_id = %webhook.id,
                    delivery_id = %delivery_id,
                    reason,
                    "deferring the first webhook delivery attempt to the outbox worker"
                );
            }
        }

        Ok(())
    }
}

/// Integration tests for `PostgresWebhookRepository`'s realm isolation on the write paths
/// (FK-015b). These require a running PostgreSQL instance and are skipped during regular
/// `cargo test` runs. Execute them explicitly with:
///
/// ```text
/// cargo test -p ferriskey-core -- --ignored
/// ```
///
/// Environment variables (defaults shown):
/// ```text
/// DATABASE_URL = postgres://ferriskey:ferriskey@localhost:5432/ferriskey
/// ```
#[cfg(test)]
mod tests {
    use super::*;
    use sea_orm::Database as SeaOrmDatabase;
    use sqlx::Executor as _;

    async fn setup() -> (PostgresWebhookRepository, RealmId, RealmId) {
        let base_url = std::env::var("DATABASE_URL").unwrap_or_else(|_| {
            "postgres://ferriskey:ferriskey@localhost:5432/ferriskey".to_string()
        });

        let schema = format!("webhook_repository_test_{}", Uuid::new_v4().simple());

        let admin_pool = sqlx::PgPool::connect(&base_url)
            .await
            .expect("connect admin pool");
        admin_pool
            .execute(sqlx::query(sqlx::AssertSqlSafe(format!(
                r#"CREATE SCHEMA "{}""#,
                schema
            ))))
            .await
            .expect("create test schema");

        let separator = if str::contains(base_url.as_str(), '?') {
            '&'
        } else {
            '?'
        };
        let schema_url = format!("{base_url}{separator}options=-c search_path={schema}");
        let schema_pool = sqlx::PgPool::connect(&schema_url)
            .await
            .expect("connect schema pool");
        sqlx::migrate!("./migrations")
            .run(&schema_pool)
            .await
            .expect("run migrations");

        let realm_a = Uuid::new_v4();
        let realm_b = Uuid::new_v4();

        for (id, label) in [(realm_a, "tenant-a"), (realm_b, "tenant-b")] {
            sqlx::query(
                "INSERT INTO realms (id, name, created_at, updated_at) VALUES ($1, $2, NOW(), NOW())",
            )
            .bind(id)
            .bind(format!("{label}-{id}"))
            .execute(&schema_pool)
            .await
            .expect("insert test realm");
        }

        let db = SeaOrmDatabase::connect(&schema_url)
            .await
            .expect("sea-orm connect");

        (
            PostgresWebhookRepository::new(db, PrivateEndpoints::Forbidden),
            RealmId::from(realm_a),
            RealmId::from(realm_b),
        )
    }

    async fn create_test_webhook(
        repo: &PostgresWebhookRepository,
        realm_id: RealmId,
        endpoint: &str,
    ) -> Webhook {
        repo.create_webhook(
            realm_id,
            Some("original-name".to_string()),
            None,
            endpoint.to_string(),
            HashMap::new(),
            vec![WebhookTrigger::UserCreated],
            RetryPolicyOverride::default(),
        )
        .await
        .expect("create webhook")
    }

    /// FK-015b: `tenant-b` must not be able to overwrite a webhook that belongs to `tenant-a`,
    /// and the attempt must leave the victim row exactly as it was.
    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn update_webhook_refuses_a_target_from_another_realm() {
        let (repo, realm_a, realm_b) = setup().await;
        let webhook = create_test_webhook(&repo, realm_a, "https://example.com/original").await;

        let result = repo
            .update_webhook(
                realm_b,
                webhook.id,
                Some("hijacked".to_string()),
                None,
                "https://attacker.example/hook".to_string(),
                Some(HashMap::new()),
                Vec::new(),
                None,
            )
            .await;

        assert!(
            matches!(result, Err(CoreError::WebhookNotFound)),
            "expected WebhookNotFound, got {result:?}"
        );

        let unchanged = repo
            .get_webhook_by_id(webhook.id, realm_a)
            .await
            .expect("get webhook")
            .expect("webhook still exists in its own realm");

        assert_eq!(unchanged.endpoint, "https://example.com/original");
        assert_eq!(unchanged.name, Some("original-name".to_string()));
    }

    /// FK-015b: `tenant-b` must not be able to delete a webhook that belongs to `tenant-a`.
    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn delete_webhook_refuses_a_target_from_another_realm() {
        let (repo, realm_a, realm_b) = setup().await;
        let webhook = create_test_webhook(&repo, realm_a, "https://example.com/original").await;

        let result = repo.delete_webhook(realm_b, webhook.id).await;

        assert!(
            matches!(result, Err(CoreError::WebhookNotFound)),
            "expected WebhookNotFound, got {result:?}"
        );

        let still_there = repo
            .get_webhook_by_id(webhook.id, realm_a)
            .await
            .expect("get webhook");

        assert!(
            still_there.is_some(),
            "webhook must survive a delete attempted from another realm"
        );
    }

    /// Non-regression: without this, a fix that denied every cross-realm write by accident could
    /// look like a success above. `tenant-a` must retain full read/write control of its own
    /// webhook, and a read afterwards must reflect the update.
    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn update_webhook_succeeds_for_the_owning_realm_and_a_read_reflects_it() {
        let (repo, realm_a, _realm_b) = setup().await;
        let webhook = create_test_webhook(&repo, realm_a, "https://example.com/original").await;

        let updated = repo
            .update_webhook(
                realm_a,
                webhook.id,
                Some("renamed".to_string()),
                None,
                "https://example.com/updated".to_string(),
                Some(HashMap::new()),
                vec![WebhookTrigger::UserDeleted],
                None,
            )
            .await
            .expect("update webhook in its own realm");

        assert_eq!(updated.endpoint, "https://example.com/updated");
        assert_eq!(updated.name, Some("renamed".to_string()));

        let read_back = repo
            .get_webhook_by_id(webhook.id, realm_a)
            .await
            .expect("get webhook")
            .expect("webhook exists");

        assert_eq!(read_back.endpoint, "https://example.com/updated");
        assert_eq!(
            read_back
                .subscribers
                .iter()
                .map(|s| s.name.clone())
                .collect::<Vec<_>>(),
            vec![WebhookTrigger::UserDeleted]
        );
    }
}

#[cfg(test)]
mod listing_tests {
    use chrono::{TimeZone, Utc};
    use sea_orm::{DbBackend, QueryTrait};
    use uuid::Uuid;

    use super::listing_select;
    use crate::domain::common::pagination::DateRange;
    use crate::domain::webhook::entities::webhook::WebhookFilter;

    fn sql(filter: &WebhookFilter) -> String {
        listing_select(Uuid::nil(), filter)
            .build(DbBackend::Postgres)
            .to_string()
    }

    #[test]
    fn listing_is_always_bound_to_the_realm() {
        let sql = sql(&WebhookFilter::default());
        assert!(
            str::contains(
                &sql,
                r#""webhooks"."realm_id" = '00000000-0000-0000-0000-000000000000'"#
            ),
            "{sql}"
        );
    }

    #[test]
    fn search_matches_the_name_or_the_endpoint() {
        let sql = sql(&WebhookFilter {
            search: Some("a%".to_string()),
            ..WebhookFilter::default()
        });
        assert!(
            str::contains(
                &sql,
                r#"(("webhooks"."name" ILIKE E'%a\\%%') OR ("webhooks"."endpoint" ILIKE E'%a\\%%'))"#
            ),
            "{sql}"
        );
    }

    #[test]
    fn an_unbounded_created_range_adds_no_predicate() {
        let sql = sql(&WebhookFilter::default());
        assert!(
            !str::contains(&sql, r#""webhooks"."created_at" >"#),
            "{sql}"
        );
        assert!(
            !str::contains(&sql, r#""webhooks"."created_at" <"#),
            "{sql}"
        );
    }

    #[test]
    fn created_range_bounds_the_creation_date() {
        let sql = sql(&WebhookFilter {
            created: DateRange::new(
                Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).single(),
                Utc.with_ymd_and_hms(2026, 2, 1, 0, 0, 0).single(),
            ),
            ..WebhookFilter::default()
        });
        assert!(
            str::contains(
                &sql,
                r#""webhooks"."created_at" >= '2026-01-01 00:00:00.000000'"#
            ),
            "{sql}"
        );
        assert!(
            str::contains(
                &sql,
                r#""webhooks"."created_at" < '2026-02-01 00:00:00.000000'"#
            ),
            "{sql}"
        );
    }

    #[test]
    fn text_filters_are_escaped_contains_matches() {
        let sql = sql(&WebhookFilter {
            name: Some("a%".to_string()),
            endpoint: Some("b".to_string()),
            ..WebhookFilter::default()
        });
        assert!(
            str::contains(&sql, r#""webhooks"."name" ILIKE E'%a\\%%'"#),
            "{sql}"
        );
        assert!(
            str::contains(&sql, r#""webhooks"."endpoint" ILIKE '%b%'"#),
            "{sql}"
        );
    }

    #[test]
    fn triggered_tests_the_trigger_timestamp_for_null() {
        let yes = sql(&WebhookFilter {
            triggered: Some(true),
            ..WebhookFilter::default()
        });
        assert!(
            yes.contains(r#""webhooks"."triggered_at" IS NOT NULL"#),
            "{yes}"
        );
        let no = sql(&WebhookFilter {
            triggered: Some(false),
            ..WebhookFilter::default()
        });
        assert!(no.contains(r#""webhooks"."triggered_at" IS NULL"#), "{no}");
    }

    #[test]
    fn subscriber_presence_is_a_subquery_on_webhook_subscribers() {
        let with = sql(&WebhookFilter {
            has_subscribers: Some(true),
            ..WebhookFilter::default()
        });
        assert!(
            with.contains(
                r#""webhooks"."id" IN (SELECT "webhook_subscribers"."webhook_id" FROM "webhook_subscribers")"#
            ),
            "{with}"
        );
        let without = sql(&WebhookFilter {
            has_subscribers: Some(false),
            ..WebhookFilter::default()
        });
        assert!(
            without.contains(
                r#""webhooks"."id" NOT IN (SELECT "webhook_subscribers"."webhook_id" FROM "webhook_subscribers")"#
            ),
            "{without}"
        );
    }

    #[test]
    fn secure_endpoint_is_a_case_sensitive_https_prefix() {
        let secure = sql(&WebhookFilter {
            secure_endpoint: Some(true),
            ..WebhookFilter::default()
        });
        assert!(
            secure.contains(r#""webhooks"."endpoint" LIKE 'https://%'"#),
            "{secure}"
        );
        let insecure = sql(&WebhookFilter {
            secure_endpoint: Some(false),
            ..WebhookFilter::default()
        });
        assert!(
            insecure.contains(r#""webhooks"."endpoint" NOT LIKE 'https://%'"#),
            "{insecure}"
        );
    }
}

#[cfg(test)]
mod sealed_secret_tests {
    use super::*;
    use crate::infrastructure::sealed_secrets_testing::{
        TestSchema, migrated_schema, sealing_cipher, stored,
    };
    use crate::infrastructure::webhook::worker::settle_unreadable_secret;

    async fn create(repository: &PostgresWebhookRepository, realm_id: RealmId) -> Webhook {
        repository
            .create_webhook(
                realm_id,
                None,
                None,
                "https://example.com/hook".to_string(),
                HashMap::new(),
                vec![WebhookTrigger::UserCreated],
                RetryPolicyOverride::default(),
            )
            .await
            .expect("create the webhook")
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn the_signing_secret_is_sealed_at_rest_on_create_and_on_rotation() {
        let schema = migrated_schema("webhook_secret_test").await;
        let realm_id = schema.realm.id();
        let repository = PostgresWebhookRepository::with_cipher(
            schema.db,
            PrivateEndpoints::Forbidden,
            sealing_cipher(),
        );

        let created = create(&repository, realm_id).await;
        let at_rest = stored(&schema.pool, "webhooks", "secret", created.id)
            .await
            .expect("a stored secret");
        assert!(at_rest.starts_with("fk1:kid-a:"), "{at_rest}");
        assert!(!at_rest.contains(&created.secret));

        let rotated = repository
            .rotate_secret(realm_id, created.id)
            .await
            .expect("rotate the secret");
        let at_rest = stored(&schema.pool, "webhooks", "secret", created.id)
            .await
            .expect("a stored secret");
        assert!(at_rest.starts_with("fk1:kid-a:"), "{at_rest}");
        assert!(!at_rest.contains(&rotated));

        let deliverable = repository
            .get_deliverable_webhook(created.id, realm_id)
            .await
            .expect("read the webhook")
            .expect("a webhook");
        assert_eq!(deliverable.secret, rotated);

        let managed = repository
            .get_webhook_by_id(created.id, realm_id)
            .await
            .expect("read the webhook")
            .expect("a webhook");
        let subscribed = repository
            .fetch_webhooks_by_subscriber(realm_id, WebhookTrigger::UserCreated)
            .await
            .expect("read the subscribed webhooks");
        assert_eq!(managed.secret, "");
        assert_eq!(subscribed[0].secret, "");
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_clear_signing_secret_is_still_read_when_a_cipher_is_configured() {
        let schema = migrated_schema("webhook_secret_test").await;
        let realm_id = schema.realm.id();
        let legacy = create(
            &PostgresWebhookRepository::new(schema.db.clone(), PrivateEndpoints::Forbidden),
            realm_id,
        )
        .await;

        let read = PostgresWebhookRepository::with_cipher(
            schema.db,
            PrivateEndpoints::Forbidden,
            sealing_cipher(),
        )
        .get_deliverable_webhook(legacy.id, realm_id)
        .await
        .expect("read the webhook")
        .expect("a webhook");

        assert_eq!(read.secret, legacy.secret);
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_sealed_signing_secret_is_refused_by_an_instance_without_the_key() {
        let schema = migrated_schema("webhook_secret_test").await;
        let realm_id = schema.realm.id();
        let sealed = create(
            &PostgresWebhookRepository::with_cipher(
                schema.db.clone(),
                PrivateEndpoints::Forbidden,
                sealing_cipher(),
            ),
            realm_id,
        )
        .await;

        let result = PostgresWebhookRepository::new(schema.db, PrivateEndpoints::Forbidden)
            .get_deliverable_webhook(sealed.id, realm_id)
            .await;

        assert!(
            matches!(result, Err(CoreError::Configuration(_))),
            "{result:?}"
        );
    }

    async fn unreadable_webhook(schema: &TestSchema) -> (PostgresWebhookRepository, Webhook) {
        let sealed = create(
            &PostgresWebhookRepository::with_cipher(
                schema.db.clone(),
                PrivateEndpoints::Forbidden,
                sealing_cipher(),
            ),
            schema.realm.id(),
        )
        .await;

        (
            PostgresWebhookRepository::new(schema.db.clone(), PrivateEndpoints::Forbidden),
            sealed,
        )
    }

    async fn delivery_row(pool: &sqlx::PgPool, webhook_id: Uuid) -> (String, i32, Option<String>) {
        sqlx::query_as(
            "SELECT status, attempt_count, last_error_code FROM webhook_deliveries WHERE webhook_id = $1",
        )
        .bind(webhook_id)
        .fetch_one(pool)
        .await
        .expect("one recorded delivery")
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_webhook_whose_secret_cannot_be_opened_is_still_listed_edited_and_deleted() {
        let schema = migrated_schema("webhook_secret_test").await;
        let realm_id = schema.realm.id();
        let (without_key, sealed) = unreadable_webhook(&schema).await;

        let page = without_key
            .list(&schema.realm, &PageRequest::default())
            .await
            .expect("list the webhooks");
        assert_eq!(
            page.data()
                .iter()
                .map(|webhook| webhook.id)
                .collect::<Vec<_>>(),
            vec![sealed.id]
        );
        assert_eq!(page.data()[0].secret, "");

        let read = without_key
            .get_webhook_by_id(sealed.id, realm_id)
            .await
            .expect("read the webhook")
            .expect("a webhook");
        assert_eq!(read.subscribers.len(), 1);

        let edited = without_key
            .update_webhook(
                realm_id,
                sealed.id,
                Some("renamed".to_string()),
                None,
                "https://example.com/other".to_string(),
                None,
                vec![WebhookTrigger::UserCreated],
                None,
            )
            .await
            .expect("the edit reports success");
        assert_eq!(edited.name.as_deref(), Some("renamed"));

        without_key
            .delete_webhook(realm_id, sealed.id)
            .await
            .expect("delete the webhook");
        assert!(
            without_key
                .get_webhook_by_id(sealed.id, realm_id)
                .await
                .expect("read after delete")
                .is_none()
        );
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_delivery_to_a_webhook_whose_secret_cannot_be_opened_is_recorded_then_counted() {
        let schema = migrated_schema("webhook_secret_test").await;
        let realm_id = schema.realm.id();
        let (without_key, sealed) = unreadable_webhook(&schema).await;
        let readable = create(&without_key, realm_id).await;

        without_key
            .notify(
                realm_id,
                WebhookPayload::<()>::new(WebhookTrigger::UserCreated, realm_id.into(), None),
            )
            .await
            .expect("notify");

        let (status, attempts, _) = delivery_row(&schema.pool, sealed.id).await;
        assert_eq!((status.as_str(), attempts), ("pending", 0));
        delivery_row(&schema.pool, readable.id).await;

        sqlx::query("DELETE FROM webhook_deliveries WHERE webhook_id = $1")
            .bind(readable.id)
            .execute(&schema.pool)
            .await
            .expect("drop the readable delivery");
        let claimed = without_key
            .deliveries
            .claim_due(8, std::time::Duration::from_secs(600))
            .await
            .expect("claim the delivery");
        assert_eq!(claimed.len(), 1);

        settle_unreadable_secret(
            &claimed[0],
            &without_key.deliveries,
            &PostgresSecurityEventRepository::new(schema.db.clone()),
        )
        .await;

        let (status, attempts, error) = delivery_row(&schema.pool, sealed.id).await;
        assert_eq!(status, "pending");
        assert_eq!(attempts, 1);
        assert_eq!(error.as_deref(), Some("secret_unavailable"));
    }
}
