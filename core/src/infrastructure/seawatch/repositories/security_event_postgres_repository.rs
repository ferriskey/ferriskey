use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ferriskey_domain::common::pagination::{Page, PageRequest};
use ferriskey_domain::realm::scope::RealmScope;
use sea_orm::{
    ColumnTrait, Condition, ConnectionTrait, DatabaseConnection, DbBackend, DbErr, EntityTrait,
    QueryFilter, QueryOrder, QuerySelect, QueryTrait, Select, Statement, Value,
};
use tracing::error;
use uuid::Uuid;

use crate::domain::common::entities::app_errors::CoreError;
use crate::domain::realm::entities::{RealmId, Unscoped};
use crate::domain::seawatch::{
    entities::SecurityEvent,
    hashing::{GENESIS_PREV_HASH, canonical_preimage},
    pii::{AuditPiiMode, PiiConfig, apply_to_event},
    ports::SecurityEventRepository,
    value_objects::{ChainCursor, ChainPage, SecurityEventFilter, SecurityEventSortField},
};
use crate::entity::security_events;
use crate::infrastructure::pagination::{SortColumn, contains, paginate};

const PII_CONFIG_TTL: Duration = Duration::from_secs(30);
const CHAIN_ATTEMPTS: usize = 2;

const ENSURE_HEAD_SQL: &str = r#"
INSERT INTO security_event_chain_heads (realm_id, event_hash, prev_hash)
SELECT $1,
       (SELECT event_hash FROM security_events WHERE realm_id = $1 ORDER BY created_at DESC, id DESC LIMIT 1),
       (SELECT prev_hash FROM security_events WHERE realm_id = $1 ORDER BY created_at DESC, id DESC LIMIT 1)
ON CONFLICT (realm_id) DO NOTHING
"#;

const CHAINED_INSERT_SQL: &str = r#"
WITH head AS (
    UPDATE security_event_chain_heads
    SET prev_hash = event_hash,
        event_hash = encode(sha256($16 || COALESCE(decode(event_hash, 'hex'), $17)), 'hex'),
        updated_at = NOW()
    WHERE realm_id = $2
    RETURNING event_hash, prev_hash
)
INSERT INTO security_events
    (id, realm_id, actor_id, actor_type, event_type, status, target_type, target_id, client_id,
     resource, "timestamp", trace_id, ip_address, user_agent, details, event_hash, prev_hash, created_at)
SELECT $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15,
       head.event_hash, COALESCE(head.prev_hash, encode($17, 'hex')), clock_timestamp()
FROM head
RETURNING id
"#;

fn chained_insert(event: &SecurityEvent, preimage: Vec<u8>) -> Statement {
    Statement::from_sql_and_values(
        DbBackend::Postgres,
        CHAINED_INSERT_SQL,
        [
            event.id.0.into(),
            Uuid::from(event.realm_id).into(),
            event.actor_id.into(),
            event.actor_type.as_ref().map(ToString::to_string).into(),
            event.event_type.to_string().into(),
            event.status.to_string().into(),
            event.target_type.clone().into(),
            event.target_id.into(),
            event.client_id.into(),
            event.resource.clone().into(),
            event.timestamp.naive_utc().into(),
            event.trace_id.clone().into(),
            event.ip_address.clone().into(),
            event.user_agent.clone().into(),
            Value::Json(event.details.clone().map(Box::new)),
            preimage.into(),
            GENESIS_PREV_HASH.to_vec().into(),
        ],
    )
}

const EVENT_COLUMNS: &str = r#"(id, realm_id, actor_id, actor_type, event_type, status, target_type, target_id, client_id,
     resource, "timestamp", trace_id, ip_address, user_agent, details, event_hash, prev_hash, created_at)"#;

fn chain_expression(links: usize, base: &str, preimage_param: impl Fn(usize) -> usize) -> String {
    (1..=links).fold(base.to_string(), |previous, link| {
        format!("sha256(${} || {previous})", preimage_param(link))
    })
}

fn chained_batch_insert(
    realm_id: Uuid,
    events: &[SecurityEvent],
    preimages: &[Vec<u8>],
) -> Statement {
    let per_event = 16;
    let preimage_param = |link: usize| 3 + per_event * (link - 1) + 15;
    let count = events.len();

    let rows: Vec<String> = (0..count)
        .map(|index| {
            let base = 3 + per_event * index;
            let columns: Vec<String> = (0..15)
                .map(|offset| format!("${}", base + offset))
                .collect();
            format!(
                "SELECT {}, encode({}, 'hex'), encode({}, 'hex'), head.stamped_at + {index} * interval '1 microsecond' FROM head",
                columns.join(", "),
                chain_expression(index + 1, "head.before", preimage_param),
                chain_expression(index, "head.before", preimage_param),
            )
        })
        .collect();

    let sql = format!(
        "WITH locked AS (
    SELECT COALESCE(decode(event_hash, 'hex'), $2) AS before
    FROM security_event_chain_heads
    WHERE realm_id = $1
    FOR UPDATE
),
head AS (
    UPDATE security_event_chain_heads h
    SET prev_hash = encode({prev}, 'hex'),
        event_hash = encode({last}, 'hex'),
        updated_at = NOW()
    FROM locked
    WHERE h.realm_id = $1
    RETURNING locked.before AS before, clock_timestamp() AS stamped_at
)
INSERT INTO security_events
    {EVENT_COLUMNS}
{rows}
RETURNING id",
        prev = chain_expression(count - 1, "locked.before", preimage_param),
        last = chain_expression(count, "locked.before", preimage_param),
        rows = rows.join("\nUNION ALL\n"),
    );

    let mut values: Vec<Value> = vec![realm_id.into(), GENESIS_PREV_HASH.to_vec().into()];
    for (event, preimage) in events.iter().zip(preimages) {
        values.extend([
            event.id.0.into(),
            Uuid::from(event.realm_id).into(),
            event.actor_id.into(),
            event.actor_type.as_ref().map(ToString::to_string).into(),
            event.event_type.to_string().into(),
            event.status.to_string().into(),
            event.target_type.clone().into(),
            event.target_id.into(),
            event.client_id.into(),
            event.resource.clone().into(),
            event.timestamp.naive_utc().into(),
            event.trace_id.clone().into(),
            event.ip_address.clone().into(),
            event.user_agent.clone().into(),
            Value::Json(event.details.clone().map(Box::new)),
            preimage.clone().into(),
        ]);
    }

    Statement::from_sql_and_values(DbBackend::Postgres, sql, values)
}

#[derive(Clone)]
pub struct SecurityEventPiiCache {
    entries: Arc<Mutex<HashMap<Uuid, (PiiConfig, Instant)>>>,
}

impl fmt::Debug for SecurityEventPiiCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let cached_realms = self.entries.lock().map(|m| m.len()).unwrap_or(0);
        f.debug_struct("SecurityEventPiiCache")
            .field("cached_realms", &cached_realms)
            .field("keys", &"<redacted>")
            .finish()
    }
}

impl SecurityEventPiiCache {
    pub(crate) fn new() -> Self {
        Self {
            entries: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn invalidate(&self, realm_id: Uuid) {
        if let Ok(mut configs) = self.entries.lock() {
            configs.remove(&realm_id);
        }
    }

    pub fn clear(&self) {
        if let Ok(mut configs) = self.entries.lock() {
            configs.clear();
        }
    }
}

#[derive(Clone)]
pub struct PostgresSecurityEventRepository {
    pub db: DatabaseConnection,
    pii_configs: SecurityEventPiiCache,
    pii_config_ttl: Duration,
}

impl fmt::Debug for PostgresSecurityEventRepository {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PostgresSecurityEventRepository")
            .field("pii_configs", &self.pii_configs)
            .field("pii_config_ttl", &self.pii_config_ttl)
            .finish_non_exhaustive()
    }
}

impl PostgresSecurityEventRepository {
    pub fn new(db: DatabaseConnection) -> Self {
        Self::with_ttl(db, PII_CONFIG_TTL)
    }

    pub fn with_ttl(db: DatabaseConnection, pii_config_ttl: Duration) -> Self {
        Self {
            db,
            pii_configs: SecurityEventPiiCache::new(),
            pii_config_ttl,
        }
    }

    pub fn pii_cache(&self) -> SecurityEventPiiCache {
        self.pii_configs.clone()
    }

    pub fn invalidate_pii_config(&self, realm_id: Uuid) {
        self.pii_configs.invalidate(realm_id);
    }

    async fn resolve_pii_config_with<F, Fut>(
        &self,
        realm_id: Uuid,
        loader: F,
    ) -> Result<PiiConfig, DbErr>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<Option<PiiConfig>, DbErr>>,
    {
        if !self.pii_config_ttl.is_zero() {
            let cached = self
                .pii_configs
                .entries
                .lock()
                .ok()
                .and_then(|configs| configs.get(&realm_id).cloned());
            if let Some((config, loaded_at)) = cached
                && loaded_at.elapsed() < self.pii_config_ttl
            {
                return Ok(config);
            }
        }

        // Distinguish a missing `realm_settings` row (`Ok(None)` -> default `Off`)
        // from a database failure (`Err` -> fail closed and never cache).
        let config = loader().await?.unwrap_or_default();
        if !self.pii_config_ttl.is_zero()
            && let Ok(mut configs) = self.pii_configs.entries.lock()
        {
            configs.insert(realm_id, (config.clone(), Instant::now()));
        }
        Ok(config)
    }

    async fn pii_config(&self, realm_id: Uuid) -> Result<PiiConfig, CoreError> {
        self.resolve_pii_config_with(realm_id, || self.load_pii_config(realm_id))
            .await
            .map_err(|e| {
                error!(
                    %realm_id,
                    error = %e,
                    "Failed to load realm PII configuration; failing closed to avoid storing raw IP/User-Agent"
                );
                CoreError::InternalServerError
            })
    }

    async fn ensure_head(&self, realm_id: Uuid) -> Result<(), CoreError> {
        self.db
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                ENSURE_HEAD_SQL,
                [realm_id.into()],
            ))
            .await
            .map_err(|e| {
                error!("Failed to initialise the audit chain head: {}", e);
                CoreError::InternalServerError
            })?;

        Ok(())
    }

    async fn load_pii_config(&self, realm_id: Uuid) -> Result<Option<PiiConfig>, DbErr> {
        let model = crate::entity::realm_settings::Entity::find()
            .filter(crate::entity::realm_settings::Column::RealmId.eq(realm_id))
            .one(&self.db)
            .await?;

        Ok(model.map(|model| {
            let mode = model
                .seawatch_pii_mode
                .parse::<AuditPiiMode>()
                .unwrap_or_default();
            PiiConfig {
                mode,
                pseudo_key: model.seawatch_pseudo_key,
            }
        }))
    }
}

impl SortColumn<security_events::Entity> for SecurityEventSortField {
    fn column(&self) -> security_events::Column {
        match self {
            SecurityEventSortField::EventType => security_events::Column::EventType,
            SecurityEventSortField::Status => security_events::Column::Status,
            SecurityEventSortField::Timestamp => security_events::Column::Timestamp,
            SecurityEventSortField::CreatedAt => security_events::Column::CreatedAt,
        }
    }
}

fn chain_page_select(
    realm_id: Uuid,
    after: Option<ChainCursor>,
    limit: u64,
) -> Select<security_events::Entity> {
    use security_events::Column;

    let mut select = security_events::Entity::find().filter(Column::RealmId.eq(realm_id));

    if let Some(cursor) = after {
        let created_at = cursor.created_at.naive_utc();
        select = select.filter(Column::CreatedAt.gte(created_at)).filter(
            Condition::any().add(Column::CreatedAt.gt(created_at)).add(
                Condition::all()
                    .add(Column::CreatedAt.eq(created_at))
                    .add(Column::Id.gt(cursor.id)),
            ),
        );
    }

    select
        .order_by_asc(Column::CreatedAt)
        .order_by_asc(Column::Id)
        .limit(limit)
}

fn listing_select(realm_id: Uuid, filter: &SecurityEventFilter) -> Select<security_events::Entity> {
    use security_events::Column;

    security_events::Entity::find()
        .filter(Column::RealmId.eq(realm_id))
        .apply_if(filter.actor_id, |select, value| {
            select.filter(Column::ActorId.eq(value))
        })
        .apply_if(filter.client_id, |select, value| {
            // Match both the dedicated `client_id` column (populated on login events)
            // and `target_id` (populated on client-management events).
            select.filter(
                Condition::any()
                    .add(Column::ClientId.eq(value))
                    .add(Column::TargetId.eq(value)),
            )
        })
        .apply_if(filter.event_types.as_deref(), |select, values| {
            select.filter(Column::EventType.is_in(values.iter().map(ToString::to_string)))
        })
        .apply_if(filter.status.as_ref(), |select, value| {
            select.filter(Column::Status.eq(value.to_string()))
        })
        .apply_if(filter.target_type.as_deref(), |select, value| {
            select.filter(Column::TargetType.eq(value))
        })
        .apply_if(filter.search.as_deref(), |select, value| {
            select.filter(contains(Column::IpAddress, value))
        })
        .apply_if(filter.ip_address.as_deref(), |select, value| {
            select.filter(contains(Column::IpAddress, value))
        })
        .apply_if(filter.from_timestamp, |select, value| {
            select.filter(Column::Timestamp.gte(value.naive_utc()))
        })
        .apply_if(filter.to_timestamp, |select, value| {
            select.filter(Column::Timestamp.lte(value.naive_utc()))
        })
}

impl SecurityEventRepository for PostgresSecurityEventRepository {
    /// Advances the realm's head row and inserts the event in one statement:
    /// the row lock serialises writers and Postgres computes
    /// `event_hash = SHA-256(preimage || prev_hash)` from the head it just
    /// locked, so concurrent writers chain linearly instead of forking.
    async fn store_event(&self, event: SecurityEvent) -> Result<(), CoreError> {
        let realm_id: Uuid = event.realm_id.into();
        let pii_cfg = self.pii_config(realm_id).await?;
        let event = apply_to_event(event, &pii_cfg);
        let preimage = canonical_preimage(&event).into_bytes();

        for _ in 0..CHAIN_ATTEMPTS {
            let inserted = self
                .db
                .query_one_raw(chained_insert(&event, preimage.clone()))
                .await
                .map_err(|e| {
                    error!("Failed to store chained security event: {}", e);
                    CoreError::InternalServerError
                })?;

            if inserted.is_some() {
                return Ok(());
            }

            self.ensure_head(realm_id).await?;
        }

        error!(%realm_id, "The audit chain head could not be initialised");
        Err(CoreError::InternalServerError)
    }

    async fn store_events(&self, events: Vec<SecurityEvent>) -> Result<(), CoreError> {
        let Some(first) = events.first() else {
            return Ok(());
        };
        let realm_id: Uuid = first.realm_id.into();
        if events.len() == 1 || !events.iter().all(|event| event.realm_id == first.realm_id) {
            for event in events {
                self.store_event(event).await?;
            }
            return Ok(());
        }

        let pii_cfg = self.pii_config(realm_id).await?;
        let events: Vec<SecurityEvent> = events
            .into_iter()
            .map(|event| apply_to_event(event, &pii_cfg))
            .collect();
        let preimages: Vec<Vec<u8>> = events
            .iter()
            .map(|event| canonical_preimage(event).into_bytes())
            .collect();

        for _ in 0..CHAIN_ATTEMPTS {
            let inserted = self
                .db
                .query_all_raw(chained_batch_insert(realm_id, &events, &preimages))
                .await
                .map_err(|e| {
                    error!("Failed to store a batch of chained security events: {}", e);
                    CoreError::InternalServerError
                })?;

            if inserted.len() == events.len() {
                return Ok(());
            }

            self.ensure_head(realm_id).await?;
        }

        error!(%realm_id, "The audit chain head could not be initialised");
        Err(CoreError::InternalServerError)
    }

    async fn list(
        &self,
        scope: &RealmScope,
        request: &PageRequest<SecurityEventFilter, SecurityEventSortField>,
    ) -> Result<Page<SecurityEvent>, CoreError> {
        let select = listing_select(scope.id().into(), &request.filter);
        let (models, total) = paginate(&self.db, select, request).await.map_err(|e| {
            tracing::error!("Failed to list security events: {}", e);
            CoreError::InternalServerError
        })?;

        Ok(Page::new(
            models.into_iter().map(Into::into).collect(),
            total,
            request.page,
            request.limit,
        ))
    }

    fn get_by_id(
        &self,
        id: Uuid,
    ) -> impl Future<Output = Result<Unscoped<SecurityEvent>, CoreError>> + Send {
        let db = self.db.clone();
        async move {
            let model = security_events::Entity::find_by_id(id)
                .one(&db)
                .await
                .map_err(|e| {
                    tracing::error!("Failed to get security event by id: {}", e);
                    CoreError::InternalServerError
                })?
                .ok_or(CoreError::NotFound)?;

            Ok(Unscoped::new(model.into()))
        }
    }

    async fn chain_page(
        &self,
        realm_id: RealmId,
        after: Option<ChainCursor>,
        limit: u64,
    ) -> Result<ChainPage, CoreError> {
        let models = chain_page_select(realm_id.into(), after, limit)
            .all(&self.db)
            .await
            .map_err(|e| {
                tracing::error!("Failed to fetch events for chain verification: {}", e);
                CoreError::InternalServerError
            })?;

        let next = if models.len() as u64 == limit {
            models.last().map(|m| ChainCursor {
                created_at: m.created_at.and_utc(),
                id: m.id,
            })
        } else {
            None
        };

        Ok(ChainPage {
            events: models.into_iter().map(Into::into).collect(),
            next,
        })
    }
}

#[cfg(test)]
mod tests {
    use chrono::{TimeZone, Utc};
    use sea_orm::{DbBackend, QueryTrait};
    use uuid::Uuid;

    use super::{chain_page_select, listing_select};
    use crate::domain::seawatch::{
        entities::{EventStatus, SecurityEventType},
        value_objects::{ChainCursor, SecurityEventFilter},
    };

    fn sql(filter: &SecurityEventFilter) -> String {
        listing_select(Uuid::nil(), filter)
            .build(DbBackend::Postgres)
            .to_string()
    }

    fn chain_page_sql(after: Option<ChainCursor>) -> String {
        chain_page_select(Uuid::nil(), after, 1_000)
            .build(DbBackend::Postgres)
            .to_string()
    }

    #[test]
    fn a_chain_page_after_a_cursor_bounds_the_index_scan_at_the_cursor() {
        let cursor = ChainCursor {
            created_at: Utc.with_ymd_and_hms(2026, 1, 5, 1, 13, 20).unwrap(),
            id: Uuid::from_u128(7),
        };

        let sql = chain_page_sql(Some(cursor));

        assert!(
            sql.contains(r#""security_events"."created_at" >= '2026-01-05 01:13:20"#),
            "{sql}"
        );
        assert!(
            sql.contains(r#""security_events"."id" > '00000000-0000-0000-0000-000000000007'"#),
            "{sql}"
        );
        assert!(
            sql.ends_with(
                r#"ORDER BY "security_events"."created_at" ASC, "security_events"."id" ASC LIMIT 1000"#
            ),
            "{sql}"
        );
    }

    #[test]
    fn the_first_chain_page_has_no_cursor_predicate() {
        let sql = chain_page_sql(None);

        assert!(!sql.contains(r#""created_at" >"#), "{sql}");
        assert!(sql.ends_with("LIMIT 1000"), "{sql}");
    }

    #[test]
    fn listing_is_always_bound_to_the_realm() {
        let sql = sql(&SecurityEventFilter::default());
        assert!(
            str::ends_with(
                &sql,
                r#"WHERE "security_events"."realm_id" = '00000000-0000-0000-0000-000000000000'"#
            ),
            "{sql}"
        );
    }

    #[test]
    fn search_is_an_escaped_contains_match_on_the_ip_address() {
        let sql = sql(&SecurityEventFilter {
            search: Some("a%_\\".to_string()),
            ..SecurityEventFilter::default()
        });
        assert!(
            str::contains(
                &sql,
                r#""security_events"."ip_address" ILIKE E'%a\\%\\_\\\\%'"#
            ),
            "{sql}"
        );
        assert!(!str::contains(&sql, r#""user_agent" ILIKE"#), "{sql}");
    }

    #[test]
    fn ip_address_is_an_escaped_contains_match() {
        let sql = sql(&SecurityEventFilter {
            ip_address: Some("10.%_".to_string()),
            ..SecurityEventFilter::default()
        });
        assert!(
            str::contains(
                &sql,
                r#""security_events"."ip_address" ILIKE E'%10.\\%\\_%'"#
            ),
            "{sql}"
        );
    }

    #[test]
    fn identifiers_status_and_target_type_are_exact_matches() {
        let sql = sql(&SecurityEventFilter {
            actor_id: Some(Uuid::max()),
            client_id: Some(Uuid::nil()),
            status: Some(EventStatus::Failure),
            target_type: Some("client".to_string()),
            ..SecurityEventFilter::default()
        });
        assert!(
            str::contains(
                &sql,
                r#""security_events"."actor_id" = 'ffffffff-ffff-ffff-ffff-ffffffffffff'"#
            ),
            "{sql}"
        );
        assert!(
            str::contains(
                &sql,
                r#"("security_events"."client_id" = '00000000-0000-0000-0000-000000000000' OR "security_events"."target_id" = '00000000-0000-0000-0000-000000000000')"#
            ),
            "{sql}"
        );
        assert!(
            str::contains(&sql, r#""security_events"."status" = 'failure'"#),
            "{sql}"
        );
        assert!(
            str::contains(&sql, r#""security_events"."target_type" = 'client'"#),
            "{sql}"
        );
        assert!(!str::contains(&sql, "ILIKE"), "{sql}");
    }

    #[test]
    fn event_types_are_an_in_list_of_wire_values() {
        let sql = sql(&SecurityEventFilter {
            event_types: Some(vec![
                SecurityEventType::LoginFailure,
                SecurityEventType::SessionRevoked,
            ]),
            ..SecurityEventFilter::default()
        });
        assert!(
            str::contains(
                &sql,
                r#""security_events"."event_type" IN ('login_failure', 'session_revoked')"#
            ),
            "{sql}"
        );
    }

    #[test]
    fn the_time_range_is_inclusive_on_timestamp() {
        let sql = sql(&SecurityEventFilter {
            from_timestamp: Utc.with_ymd_and_hms(2026, 1, 1, 0, 5, 0).single(),
            to_timestamp: Utc.with_ymd_and_hms(2026, 1, 2, 0, 0, 0).single(),
            ..SecurityEventFilter::default()
        });
        assert!(
            str::contains(
                &sql,
                r#""security_events"."timestamp" >= '2026-01-01 00:05:00.000000'"#
            ),
            "{sql}"
        );
        assert!(
            str::contains(
                &sql,
                r#""security_events"."timestamp" <= '2026-01-02 00:00:00.000000'"#
            ),
            "{sql}"
        );
    }

    #[tokio::test]
    async fn pii_config_db_error_fails_closed_and_is_never_cached() {
        use std::time::Duration;

        use sea_orm::{DbErr, SqlxPostgresConnector};
        use sqlx::postgres::PgPoolOptions;

        use super::PostgresSecurityEventRepository;
        use crate::domain::realm::entities::RealmId;
        use crate::domain::seawatch::{
            entities::{EventStatus, SecurityEvent, SecurityEventType},
            pii::{AuditPiiMode, PiiConfig},
            ports::SecurityEventRepository,
        };

        let unreached_pool = PgPoolOptions::new()
            .acquire_timeout(Duration::from_millis(50))
            .connect_lazy("postgres://127.0.0.1:1/unreached")
            .expect("lazy pool");
        let repo = PostgresSecurityEventRepository::with_ttl(
            SqlxPostgresConnector::from_sqlx_postgres_pool(unreached_pool),
            Duration::from_secs(60),
        );
        let realm_id = Uuid::new_v4();

        // A database error during PII config lookup must return Err and must NOT
        // populate the cache with a permissive Off fallback.
        let err = repo
            .resolve_pii_config_with(realm_id, || async {
                Err(DbErr::Custom("transient db failure".to_string()))
            })
            .await;
        assert!(err.is_err());
        assert!(
            repo.pii_configs.entries.lock().unwrap().is_empty(),
            "a database failure must never poison the PII config cache"
        );

        // Next call after recovery must actually query the loader and observe
        // the real realm policy (Pseudonymise).
        let recovered = repo
            .resolve_pii_config_with(realm_id, || async {
                Ok(Some(PiiConfig {
                    mode: AuditPiiMode::Pseudonymise,
                    pseudo_key: Some("super-secret-pseudo-key".to_string()),
                }))
            })
            .await
            .expect("recovered pii config");
        assert_eq!(recovered.mode, AuditPiiMode::Pseudonymise);

        // Manual Debug must redact cached keys.
        let repo_debug = format!("{repo:?}");
        assert!(
            !repo_debug.contains("super-secret-pseudo-key"),
            "Debug output leaked cached pseudo key: {repo_debug}"
        );
        let cfg_debug = format!("{recovered:?}");
        assert!(
            !cfg_debug.contains("super-secret-pseudo-key"),
            "PiiConfig Debug leaked pseudo key: {cfg_debug}"
        );

        // Explicit invalidation evicts the cached entry immediately.
        repo.invalidate_pii_config(realm_id);
        let missing_row = repo
            .resolve_pii_config_with(realm_id, || async { Ok(None) })
            .await
            .expect("missing realm_settings row defaults to Off");
        assert_eq!(missing_row.mode, AuditPiiMode::Off);

        // Calling store_event against a disconnected DB must fail closed before
        // attempting to persist any raw IP/User-Agent.
        let other_realm = Uuid::new_v4();
        let event = SecurityEvent::without_actor(
            RealmId::from(other_realm),
            SecurityEventType::LoginFailure,
            EventStatus::Failure,
        )
        .with_context(
            Some("198.51.100.42".to_string()),
            Some("RawAgent/1.0".to_string()),
            None,
        );
        assert!(repo.store_event(event).await.is_err());
        assert!(
            !repo
                .pii_configs
                .entries
                .lock()
                .unwrap()
                .contains_key(&other_realm),
            "disconnected DB error must not cache an Off entry"
        );
    }

    mod postgres {
        use chrono::Timelike;
        use sea_orm::Database as SeaOrmDatabase;
        use sqlx::Executor as _;
        use uuid::Uuid;

        use crate::domain::realm::entities::RealmId;
        use crate::domain::seawatch::entities::{EventStatus, SecurityEvent, SecurityEventType};
        use crate::domain::seawatch::hashing::{GENESIS_PREV_HASH, VerifyResult, verify_chain};
        use crate::domain::seawatch::ports::SecurityEventRepository;
        use crate::domain::seawatch::value_objects::ChainCursor;
        use crate::infrastructure::seawatch::repositories::security_event_postgres_repository::PostgresSecurityEventRepository;

        struct Fixture {
            repository: PostgresSecurityEventRepository,
            db: sea_orm::DatabaseConnection,
            pool: sqlx::PgPool,
        }

        async fn setup() -> Fixture {
            let base_url = std::env::var("DATABASE_URL").unwrap_or_else(|_| {
                "postgres://ferriskey:ferriskey@localhost:5432/ferriskey".to_string()
            });

            let schema = format!("security_event_repository_test_{}", Uuid::new_v4().simple());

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
            let pool = sqlx::PgPool::connect(&schema_url)
                .await
                .expect("connect schema pool");
            sqlx::migrate!("./migrations")
                .run(&pool)
                .await
                .expect("run migrations");

            let db = SeaOrmDatabase::connect(&schema_url)
                .await
                .expect("sea-orm connect");

            Fixture {
                repository: PostgresSecurityEventRepository::new(db.clone()),
                db,
                pool,
            }
        }

        async fn insert_realm(pool: &sqlx::PgPool) -> RealmId {
            let realm_id = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO realms (id, name, created_at, updated_at) VALUES ($1, $2, NOW(), NOW())",
            )
            .bind(realm_id)
            .bind(format!("realm-{}", realm_id.simple()))
            .execute(pool)
            .await
            .expect("insert realm");

            RealmId::from(realm_id)
        }

        fn login_event(realm_id: RealmId, index: usize) -> SecurityEvent {
            let mut event = SecurityEvent::new(
                realm_id,
                SecurityEventType::LoginSuccess,
                EventStatus::Success,
                Uuid::new_v4(),
            )
            .with_details(serde_json::json!({ "index": index }));
            event.timestamp = event
                .timestamp
                .with_nanosecond(123_456_789)
                .unwrap_or(event.timestamp);
            event
        }

        const TEST_PAGE_LIMIT: u64 = 7;

        async fn all_events(
            repository: &PostgresSecurityEventRepository,
            realm_id: RealmId,
        ) -> Vec<SecurityEvent> {
            let mut events = Vec::new();
            let mut after: Option<ChainCursor> = None;
            loop {
                let page = repository
                    .chain_page(realm_id, after, TEST_PAGE_LIMIT)
                    .await
                    .expect("chain page");
                events.extend(page.events);
                match page.next {
                    Some(cursor) => after = Some(cursor),
                    None => return events,
                }
            }
        }

        async fn stored_head(pool: &sqlx::PgPool, realm_id: RealmId) -> Option<String> {
            sqlx::query_scalar::<_, Option<String>>(
                "SELECT event_hash FROM security_event_chain_heads WHERE realm_id = $1",
            )
            .bind(Uuid::from(realm_id))
            .fetch_one(pool)
            .await
            .expect("read the chain head")
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
        async fn concurrent_events_form_one_linear_chain() {
            let fixture = setup().await;
            let realm_id = insert_realm(&fixture.pool).await;
            let separate_cache = PostgresSecurityEventRepository::new(fixture.db.clone());

            let mut tasks = tokio::task::JoinSet::new();
            for index in 0..40 {
                let repository = if index % 3 == 0 {
                    separate_cache.clone()
                } else {
                    fixture.repository.clone()
                };
                tasks.spawn(
                    async move { repository.store_event(login_event(realm_id, index)).await },
                );
            }
            while let Some(result) = tasks.join_next().await {
                result.expect("task").expect("store_event");
            }

            let events = all_events(&fixture.repository, realm_id).await;
            assert_eq!(events.len(), 40);
            assert_eq!(verify_chain(&events), VerifyResult::Ok);

            let last_hash = events
                .last()
                .and_then(|event| event.event_hash)
                .map(hex::encode);
            assert_eq!(stored_head(&fixture.pool, realm_id).await, last_hash);
        }

        #[tokio::test]
        #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
        async fn the_first_event_of_a_realm_chains_on_genesis() {
            let fixture = setup().await;
            let realm_id = insert_realm(&fixture.pool).await;

            fixture
                .repository
                .store_event(login_event(realm_id, 0))
                .await
                .expect("store_event");

            let events = all_events(&fixture.repository, realm_id).await;
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].prev_hash, Some(GENESIS_PREV_HASH));
            assert_eq!(
                stored_head(&fixture.pool, realm_id).await,
                events[0].event_hash.map(hex::encode)
            );
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
        async fn concurrent_pairs_and_single_events_form_one_linear_chain() {
            let fixture = setup().await;
            let realm_id = insert_realm(&fixture.pool).await;
            let other = PostgresSecurityEventRepository::new(fixture.db.clone());

            let mut tasks = tokio::task::JoinSet::new();
            for index in 0..30 {
                let repository = if index % 2 == 0 {
                    other.clone()
                } else {
                    fixture.repository.clone()
                };
                if index % 3 == 0 {
                    tasks.spawn(async move {
                        repository.store_event(login_event(realm_id, index)).await
                    });
                } else {
                    tasks.spawn(async move {
                        repository
                            .store_events(vec![
                                login_event(realm_id, index),
                                login_event(realm_id, index + 100),
                            ])
                            .await
                    });
                }
            }
            while let Some(result) = tasks.join_next().await {
                result.expect("task").expect("store");
            }

            let events = all_events(&fixture.repository, realm_id).await;
            assert_eq!(events.len(), 50);
            assert_eq!(verify_chain(&events), VerifyResult::Ok);
            for pair in events.windows(2) {
                assert_eq!(pair[1].prev_hash, pair[0].event_hash);
            }
            assert_eq!(
                stored_head(&fixture.pool, realm_id).await,
                events[49].event_hash.map(hex::encode)
            );
        }

        #[tokio::test]
        #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
        async fn a_batch_stored_together_chains_in_order_after_and_before_single_events() {
            let fixture = setup().await;
            let realm_id = insert_realm(&fixture.pool).await;

            fixture
                .repository
                .store_event(login_event(realm_id, 0))
                .await
                .expect("first event");
            fixture
                .repository
                .store_events(vec![login_event(realm_id, 1), login_event(realm_id, 2)])
                .await
                .expect("the pair");
            fixture
                .repository
                .store_event(login_event(realm_id, 3))
                .await
                .expect("last event");

            let events = all_events(&fixture.repository, realm_id).await;
            assert_eq!(events.len(), 4);
            assert_eq!(verify_chain(&events), VerifyResult::Ok);
            for pair in events.windows(2) {
                assert_eq!(pair[1].prev_hash, pair[0].event_hash);
            }
            assert_eq!(
                stored_head(&fixture.pool, realm_id).await,
                events[3].event_hash.map(hex::encode)
            );
        }

        #[tokio::test]
        #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
        async fn a_batch_on_a_fresh_realm_chains_on_genesis() {
            let fixture = setup().await;
            let realm_id = insert_realm(&fixture.pool).await;

            fixture
                .repository
                .store_events(vec![
                    login_event(realm_id, 0),
                    login_event(realm_id, 1),
                    login_event(realm_id, 2),
                ])
                .await
                .expect("the batch");

            let events = all_events(&fixture.repository, realm_id).await;
            assert_eq!(events.len(), 3);
            assert_eq!(events[0].prev_hash, Some(GENESIS_PREV_HASH));
            assert_eq!(verify_chain(&events), VerifyResult::Ok);
            assert_eq!(
                stored_head(&fixture.pool, realm_id).await,
                events[2].event_hash.map(hex::encode)
            );
        }

        #[tokio::test]
        #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
        async fn two_repository_instances_interleave_on_one_linear_chain() {
            let fixture = setup().await;
            let realm_id = insert_realm(&fixture.pool).await;
            let other = PostgresSecurityEventRepository::new(fixture.db.clone());

            fixture
                .repository
                .store_event(login_event(realm_id, 0))
                .await
                .expect("first event");
            other
                .store_event(login_event(realm_id, 1))
                .await
                .expect("second event from another process");
            fixture
                .repository
                .store_event(login_event(realm_id, 2))
                .await
                .expect("third event with a stale cached head");

            let events = all_events(&fixture.repository, realm_id).await;
            assert_eq!(events.len(), 3);
            assert_eq!(verify_chain(&events), VerifyResult::Ok);
        }

        #[tokio::test]
        #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
        async fn a_realm_whose_last_event_predates_the_chain_restarts_at_genesis() {
            let fixture = setup().await;
            let realm_id = insert_realm(&fixture.pool).await;
            sqlx::query(
                "INSERT INTO security_events (id, realm_id, event_type, status, timestamp) \
                 VALUES ($1, $2, 'login_success', 'success', NOW() - INTERVAL '1 day')",
            )
            .bind(Uuid::new_v4())
            .bind(Uuid::from(realm_id))
            .execute(&fixture.pool)
            .await
            .expect("insert a legacy event without hashes");

            fixture
                .repository
                .store_event(login_event(realm_id, 0))
                .await
                .expect("store_event");

            let events = all_events(&fixture.repository, realm_id).await;
            assert_eq!(events.len(), 2);
            assert_eq!(events[1].prev_hash, Some(GENESIS_PREV_HASH));
            assert_eq!(
                stored_head(&fixture.pool, realm_id).await,
                events[1].event_hash.map(hex::encode)
            );
        }

        #[tokio::test]
        #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
        async fn chain_pages_split_events_sharing_a_timestamp_by_id() {
            let fixture = setup().await;
            let realm_id = insert_realm(&fixture.pool).await;

            for index in 0..16 {
                fixture
                    .repository
                    .store_event(login_event(realm_id, index))
                    .await
                    .expect("store_event");
            }
            sqlx::query("UPDATE security_events SET created_at = $1 WHERE realm_id = $2")
                .bind(chrono::Utc::now().naive_utc())
                .bind(Uuid::from(realm_id))
                .execute(&fixture.pool)
                .await
                .expect("give every event the same timestamp");

            let mut after = None;
            let mut sizes = Vec::new();
            let mut ids = Vec::new();
            loop {
                let page = fixture
                    .repository
                    .chain_page(realm_id, after, TEST_PAGE_LIMIT)
                    .await
                    .expect("chain page");
                sizes.push(page.events.len());
                ids.extend(page.events.iter().map(|event| event.id.0));
                match page.next {
                    Some(cursor) => after = Some(cursor),
                    None => break,
                }
            }

            let mut expected = ids.clone();
            expected.sort();
            expected.dedup();
            assert_eq!(sizes, vec![7, 7, 2]);
            assert_eq!(expected.len(), 16);
            assert_eq!(ids, expected);
        }

        #[tokio::test]
        #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
        async fn chain_pages_come_back_in_order_without_overlap_or_gap() {
            let fixture = setup().await;
            let realm_id = insert_realm(&fixture.pool).await;
            let other_realm = insert_realm(&fixture.pool).await;

            for index in 0..16 {
                fixture
                    .repository
                    .store_event(login_event(realm_id, index))
                    .await
                    .expect("store_event");
                fixture
                    .repository
                    .store_event(login_event(other_realm, index))
                    .await
                    .expect("store_event in another realm");
            }

            let mut after = None;
            let mut sizes = Vec::new();
            let mut nexts = Vec::new();
            let mut events = Vec::new();
            loop {
                let page = fixture
                    .repository
                    .chain_page(realm_id, after, TEST_PAGE_LIMIT)
                    .await
                    .expect("chain page");
                sizes.push(page.events.len());
                nexts.push(page.next.is_some());
                events.extend(page.events);
                match page.next {
                    Some(cursor) => after = Some(cursor),
                    None => break,
                }
            }

            assert_eq!(sizes, vec![7, 7, 2]);
            assert_eq!(nexts, vec![true, true, false]);
            assert_eq!(events.len(), 16);
            assert!(events.iter().all(|event| event.realm_id == realm_id));
            let ids: std::collections::HashSet<_> = events.iter().map(|e| e.id.0).collect();
            assert_eq!(ids.len(), 16);
            for pair in events.windows(2) {
                assert_eq!(pair[1].prev_hash, pair[0].event_hash);
            }
            assert_eq!(events[0].prev_hash, Some(GENESIS_PREV_HASH));
            assert_eq!(verify_chain(&events), VerifyResult::Ok);
        }

        #[tokio::test]
        #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
        async fn client_id_persists_and_verifies_in_chain_for_single_and_batch_inserts() {
            let fixture = setup().await;
            let realm_id = insert_realm(&fixture.pool).await;
            let client_id = Uuid::new_v4();

            let failure = SecurityEvent::without_actor(
                realm_id,
                SecurityEventType::LoginFailure,
                EventStatus::Failure,
            )
            .with_client(client_id)
            .with_context(
                Some("203.0.113.5".to_string()),
                Some("FerrisAgent/1.0".to_string()),
                Some("trace-single-1".to_string()),
            );

            fixture
                .repository
                .store_event(failure)
                .await
                .expect("store single failure");

            let batch_login = login_event(realm_id, 1)
                .with_client(client_id)
                .with_context(
                    Some("198.51.100.8".to_string()),
                    Some("FerrisAgent/2.0".to_string()),
                    Some("trace-batch-1".to_string()),
                );
            let batch_session = SecurityEvent::new(
                realm_id,
                SecurityEventType::SessionCreated,
                EventStatus::Success,
                Uuid::new_v4(),
            )
            .with_context(
                Some("198.51.100.8".to_string()),
                Some("FerrisAgent/2.0".to_string()),
                Some("trace-batch-1".to_string()),
            );
            fixture
                .repository
                .store_events(vec![batch_login, batch_session])
                .await
                .expect("store batch");

            let events = all_events(&fixture.repository, realm_id).await;
            assert_eq!(events.len(), 3);
            assert_eq!(events[0].client_id, Some(client_id));
            assert_eq!(events[0].ip_address.as_deref(), Some("203.0.113.5"));
            assert_eq!(events[0].user_agent.as_deref(), Some("FerrisAgent/1.0"));
            assert_eq!(events[0].trace_id.as_deref(), Some("trace-single-1"));
            assert_eq!(events[1].client_id, Some(client_id));
            assert_eq!(events[2].client_id, None);
            assert_eq!(verify_chain(&events), VerifyResult::Ok);

            // Tampering with client_id in Postgres must break hash chain verification.
            sqlx::query("UPDATE security_events SET client_id = $1 WHERE id = $2")
                .bind(Uuid::new_v4())
                .bind(events[0].id.0)
                .execute(&fixture.pool)
                .await
                .expect("tamper client_id");

            let tampered = all_events(&fixture.repository, realm_id).await;
            assert_ne!(verify_chain(&tampered), VerifyResult::Ok);
        }

        #[tokio::test]
        #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
        async fn client_id_filter_matches_login_client_id_and_management_target_id() {
            use ferriskey_domain::common::pagination::PageRequest;
            use ferriskey_domain::realm::Realm;
            use ferriskey_domain::realm::scope::RealmScope;

            use crate::domain::seawatch::value_objects::{
                SecurityEventFilter, SecurityEventSortField,
            };

            let fixture = setup().await;
            let realm_id = insert_realm(&fixture.pool).await;
            let mut realm = Realm::new("filter-test".to_string());
            realm.id = realm_id;
            let scope = RealmScope::from_realm(realm);

            let client_a = Uuid::new_v4();
            let client_b = Uuid::new_v4();
            let user_id = Uuid::new_v4();

            let login_a = login_event(realm_id, 0).with_client(client_a);
            let login_a_id = login_a.id.0;
            let login_b = login_event(realm_id, 1).with_client(client_b);
            let client_mgmt_a = SecurityEvent::new(
                realm_id,
                SecurityEventType::ClientCreated,
                EventStatus::Success,
                user_id,
            )
            .with_target("client".to_string(), client_a, None);
            let client_mgmt_a_id = client_mgmt_a.id.0;
            let unrelated_user = SecurityEvent::new(
                realm_id,
                SecurityEventType::UserCreated,
                EventStatus::Success,
                user_id,
            )
            .with_target("user".to_string(), user_id, None);

            fixture
                .repository
                .store_events(vec![login_a, login_b, client_mgmt_a, unrelated_user])
                .await
                .expect("store events");

            let filter = SecurityEventFilter {
                client_id: Some(client_a),
                ..SecurityEventFilter::default()
            };
            let request: PageRequest<SecurityEventFilter, SecurityEventSortField> = PageRequest {
                filter,
                ..PageRequest::default()
            };
            let page = fixture
                .repository
                .list(&scope, &request)
                .await
                .expect("list security events");
            let matched_ids: std::collections::HashSet<_> =
                page.data().iter().map(|e| e.id.0).collect();
            assert_eq!(page.metadata().total, 2);
            assert!(matched_ids.contains(&login_a_id));
            assert!(matched_ids.contains(&client_mgmt_a_id));
        }

        #[tokio::test]
        #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
        async fn pre_migration_null_client_id_rows_verify_alongside_client_id_rows() {
            let fixture = setup().await;
            let realm_id = insert_realm(&fixture.pool).await;
            let client_id = Uuid::new_v4();

            fixture
                .repository
                .store_event(login_event(realm_id, 0))
                .await
                .expect("legacy-shaped event with null client_id");
            fixture
                .repository
                .store_event(login_event(realm_id, 1).with_client(client_id))
                .await
                .expect("new event with client_id");

            let events = all_events(&fixture.repository, realm_id).await;
            assert_eq!(events.len(), 2);
            assert_eq!(events[0].client_id, None);
            assert_eq!(events[1].client_id, Some(client_id));
            assert_eq!(verify_chain(&events), VerifyResult::Ok);
        }
    }
}
