use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ferriskey_domain::common::pagination::{Page, PageRequest};
use ferriskey_domain::realm::scope::RealmScope;
use ferriskey_security::crypto::secret_cipher::SecretCipher;
use rand::RngExt;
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
    pii::{AuditPiiMode, PiiConfig, apply_to_event, hash_unknown_identifier},
    ports::SecurityEventRepository,
    value_objects::{ChainCursor, ChainPage, SecurityEventFilter, SecurityEventSortField},
};
use crate::entity::security_events;
use crate::infrastructure::pagination::{SortColumn, contains, paginate};

pub(crate) const AUDIT_KEY_PURPOSE: &str = "seawatch_audit_key";
const PII_CONFIG_TTL: Duration = Duration::from_secs(30);
const CHAIN_ATTEMPTS: usize = 2;

const ENSURE_AUDIT_KEY_SQL: &str = r#"
INSERT INTO security_event_audit_keys (realm_id, audit_key)
VALUES ($1, $2)
ON CONFLICT (realm_id) DO NOTHING
"#;

const SELECT_AUDIT_KEY_SQL: &str = r#"
SELECT audit_key
FROM security_event_audit_keys
WHERE realm_id = $1
"#;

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

struct PiiCacheState {
    global_generation: u64,
    realm_generations: HashMap<Uuid, u64>,
    entries: HashMap<Uuid, (PiiConfig, Instant)>,
    audit_keys: HashMap<Uuid, (String, Instant)>,
}

impl PiiCacheState {
    fn generation_for(&self, realm_id: Uuid) -> (u64, u64) {
        (
            self.global_generation,
            self.realm_generations.get(&realm_id).copied().unwrap_or(0),
        )
    }
}

#[derive(Clone)]
pub struct SecurityEventPiiCache {
    state: Arc<Mutex<PiiCacheState>>,
}

impl fmt::Debug for SecurityEventPiiCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (cached_realms, cached_audit_keys) = self
            .state
            .lock()
            .map(|s| (s.entries.len(), s.audit_keys.len()))
            .unwrap_or((0, 0));
        f.debug_struct("SecurityEventPiiCache")
            .field("cached_realms", &cached_realms)
            .field("cached_audit_keys", &cached_audit_keys)
            .field("keys", &"<redacted>")
            .finish()
    }
}

impl SecurityEventPiiCache {
    pub(crate) fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(PiiCacheState {
                global_generation: 0,
                realm_generations: HashMap::new(),
                entries: HashMap::new(),
                audit_keys: HashMap::new(),
            })),
        }
    }

    pub fn invalidate(&self, realm_id: Uuid) {
        if let Ok(mut state) = self.state.lock() {
            let generation = state.realm_generations.entry(realm_id).or_insert(0);
            *generation = generation.wrapping_add(1);
            state.entries.remove(&realm_id);
            state.audit_keys.remove(&realm_id);
        }
    }

    pub fn clear(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.global_generation = state.global_generation.wrapping_add(1);
            state.realm_generations.clear();
            state.entries.clear();
            state.audit_keys.clear();
        }
    }
}

#[derive(Clone)]
pub struct PostgresSecurityEventRepository {
    pub db: DatabaseConnection,
    pii_configs: SecurityEventPiiCache,
    cipher: SecretCipher,
    pii_config_ttl: Duration,
}

impl fmt::Debug for PostgresSecurityEventRepository {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PostgresSecurityEventRepository")
            .field("pii_configs", &self.pii_configs)
            .field("cipher", &self.cipher)
            .field("pii_config_ttl", &self.pii_config_ttl)
            .finish_non_exhaustive()
    }
}

impl PostgresSecurityEventRepository {
    pub fn new(db: DatabaseConnection) -> Self {
        Self::with_cipher_and_ttl(db, SecretCipher::disabled(), PII_CONFIG_TTL)
    }

    pub fn with_cipher(db: DatabaseConnection, cipher: SecretCipher) -> Self {
        Self::with_cipher_and_ttl(db, cipher, PII_CONFIG_TTL)
    }

    pub fn with_ttl(db: DatabaseConnection, pii_config_ttl: Duration) -> Self {
        Self::with_cipher_and_ttl(db, SecretCipher::disabled(), pii_config_ttl)
    }

    pub fn with_cipher_and_ttl(
        db: DatabaseConnection,
        cipher: SecretCipher,
        pii_config_ttl: Duration,
    ) -> Self {
        Self {
            db,
            pii_configs: SecurityEventPiiCache::new(),
            cipher,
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
        mut loader: F,
    ) -> Result<PiiConfig, DbErr>
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = Result<Option<PiiConfig>, DbErr>>,
    {
        const MAX_INVALIDATION_RETRIES: usize = 4;
        for _ in 0..MAX_INVALIDATION_RETRIES {
            let read_generation = if let Ok(state) = self.pii_configs.state.lock() {
                if !self.pii_config_ttl.is_zero()
                    && let Some((config, loaded_at)) = state.entries.get(&realm_id)
                    && loaded_at.elapsed() < self.pii_config_ttl
                {
                    return Ok(config.clone());
                }
                Some(state.generation_for(realm_id))
            } else {
                None
            };

            // Distinguish a missing `realm_settings` row (`Ok(None)` -> default `Off`)
            // from a database failure (`Err` -> fail closed and never cache).
            let config = loader().await?.unwrap_or_default();
            let Some(read_generation) = read_generation else {
                return Err(DbErr::Custom(
                    "PII configuration cache lock poisoned; failing closed".to_string(),
                ));
            };
            if let Ok(mut state) = self.pii_configs.state.lock() {
                if state.generation_for(realm_id) == read_generation {
                    if !self.pii_config_ttl.is_zero() {
                        state
                            .entries
                            .insert(realm_id, (config.clone(), Instant::now()));
                    }
                    return Ok(config);
                }
                // An invalidation raced with our in-flight load: do not cache or
                // return the stale policy (e.g. `Off` after switching to `Mask`),
                // immediately re-read the current policy.
            } else {
                return Err(DbErr::Custom(
                    "PII configuration cache lock poisoned; failing closed".to_string(),
                ));
            }
        }

        Err(DbErr::Custom(
            "PII configuration invalidated concurrently; failing closed".to_string(),
        ))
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

    async fn effective_pii_config(&self, realm_id: Uuid) -> Result<PiiConfig, CoreError> {
        let mut pii_cfg = self.pii_config(realm_id).await?;
        if pii_cfg.mode == AuditPiiMode::Pseudonymise
            && pii_cfg
                .pseudo_key
                .as_deref()
                .map(str::trim)
                .is_none_or(str::is_empty)
        {
            pii_cfg.pseudo_key = Some(self.realm_audit_key(realm_id).await?);
        }
        Ok(pii_cfg)
    }

    /// Load or lazily create the per-realm HMAC key used for unknown-account
    /// login failure hashes under `off` and `mask` PII modes, and as the
    /// fallback key when `pseudonymise` mode has no custom `seawatch_pseudo_key`.
    ///
    /// Consistent with every other realm secret (`jwt_keys`, `clients`,
    /// `webhooks`, `smtp_configs`), `SecretCipher` seals the key at rest when
    /// `SECRETS_ENCRYPTION_KEYS` is configured and passes it through unsealed
    /// when disabled; enabling encryption or rotating the key ring re-seals
    /// all rows via `secrets_backfill::seal_existing_secrets` using
    /// `AUDIT_KEY_PURPOSE` and `realm_id` as AAD context.
    async fn realm_audit_key(&self, realm_id: Uuid) -> Result<String, CoreError> {
        let read_generation = if let Ok(state) = self.pii_configs.state.lock() {
            if !self.pii_config_ttl.is_zero()
                && let Some((cached, loaded_at)) = state.audit_keys.get(&realm_id)
                && loaded_at.elapsed() < self.pii_config_ttl
            {
                return Ok(cached.clone());
            }
            Some(state.generation_for(realm_id))
        } else {
            None
        };

        let context = realm_id.to_string();
        let existing = self
            .db
            .query_one_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                SELECT_AUDIT_KEY_SQL,
                [realm_id.into()],
            ))
            .await
            .map_err(|e| {
                error!("Failed to load realm audit key: {}", e);
                CoreError::InternalServerError
            })?;

        let stored = match existing {
            Some(row) => row.try_get::<String>("", "audit_key").map_err(|e| {
                error!("Failed to decode realm audit key: {}", e);
                CoreError::InternalServerError
            })?,
            None => {
                let mut raw = [0u8; 32];
                rand::rng().fill(&mut raw[..]);
                let raw_hex = hex::encode(raw);
                let sealed = self
                    .cipher
                    .seal(AUDIT_KEY_PURPOSE, &context, &raw_hex)
                    .map_err(|e| {
                        error!("Failed to seal realm audit key: {}", e);
                        CoreError::InternalServerError
                    })?;

                self.db
                    .execute_raw(Statement::from_sql_and_values(
                        DbBackend::Postgres,
                        ENSURE_AUDIT_KEY_SQL,
                        [realm_id.into(), sealed.into()],
                    ))
                    .await
                    .map_err(|e| {
                        error!("Failed to persist realm audit key: {}", e);
                        CoreError::InternalServerError
                    })?;

                let row = self
                    .db
                    .query_one_raw(Statement::from_sql_and_values(
                        DbBackend::Postgres,
                        SELECT_AUDIT_KEY_SQL,
                        [realm_id.into()],
                    ))
                    .await
                    .map_err(|e| {
                        error!("Failed to reload realm audit key: {}", e);
                        CoreError::InternalServerError
                    })?
                    .ok_or(CoreError::InternalServerError)?;

                row.try_get::<String>("", "audit_key").map_err(|e| {
                    error!("Failed to decode realm audit key: {}", e);
                    CoreError::InternalServerError
                })?
            }
        };

        let plain = self
            .cipher
            .open(AUDIT_KEY_PURPOSE, &context, &stored)
            .map_err(|e| {
                error!("Failed to open realm audit key: {}", e);
                CoreError::InternalServerError
            })?;

        if let Some(read_generation) = read_generation
            && !self.pii_config_ttl.is_zero()
            && let Ok(mut state) = self.pii_configs.state.lock()
            && state.generation_for(realm_id) == read_generation
        {
            state
                .audit_keys
                .insert(realm_id, (plain.clone(), Instant::now()));
        }

        Ok(plain)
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

        model
            .map(|model| {
                let mode = model
                    .seawatch_pii_mode
                    .parse::<AuditPiiMode>()
                    .map_err(|_| {
                        DbErr::Custom(format!(
                            "Invalid seawatch_pii_mode '{}' for realm {}",
                            model.seawatch_pii_mode, realm_id
                        ))
                    })?;
                Ok(PiiConfig {
                    mode,
                    pseudo_key: model.seawatch_pseudo_key,
                })
            })
            .transpose()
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
        let pii_cfg = self.effective_pii_config(realm_id).await?;
        let event = apply_to_event(event, &pii_cfg).map_err(|err| {
            error!(%realm_id, error = err, "Failed to apply PII policy to security event");
            CoreError::InternalServerError
        })?;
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

        let pii_cfg = self.effective_pii_config(realm_id).await?;
        let events: Vec<SecurityEvent> = events
            .into_iter()
            .map(|event| {
                apply_to_event(event, &pii_cfg).map_err(|err| {
                    error!(%realm_id, error = err, "Failed to apply PII policy to security event");
                    CoreError::InternalServerError
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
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

    async fn hash_unknown_identifier(
        &self,
        realm_id: RealmId,
        identifier: String,
    ) -> Result<String, CoreError> {
        let realm_uuid: Uuid = realm_id.into();
        let pii = self.effective_pii_config(realm_uuid).await?;
        let key = match pii.mode {
            AuditPiiMode::Pseudonymise => pii
                .pseudo_key
                .filter(|k| !k.trim().is_empty())
                .ok_or(CoreError::InternalServerError)?,
            AuditPiiMode::Off | AuditPiiMode::Mask => self.realm_audit_key(realm_uuid).await?,
        };

        Ok(hash_unknown_identifier(&identifier, &key))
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
            repo.pii_configs.state.lock().unwrap().entries.is_empty(),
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

        // Populate cached audit key and verify manual Debug redacts both caches.
        repo.pii_configs.state.lock().unwrap().audit_keys.insert(
            realm_id,
            (
                "super-secret-audit-key".to_string(),
                std::time::Instant::now(),
            ),
        );
        let repo_debug = format!("{repo:?}");
        assert!(
            !repo_debug.contains("super-secret-pseudo-key"),
            "Debug output leaked cached pseudo key: {repo_debug}"
        );
        assert!(
            !repo_debug.contains("super-secret-audit-key"),
            "Debug output leaked cached audit key: {repo_debug}"
        );
        assert!(
            repo_debug.contains("<redacted>"),
            "Debug output should indicate redaction: {repo_debug}"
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
                .state
                .lock()
                .unwrap()
                .entries
                .contains_key(&other_realm),
            "disconnected DB error must not cache an Off entry"
        );
    }

    #[tokio::test]
    async fn invalidation_during_inflight_load_does_not_cache_stale_pii_config() {
        use std::time::Duration;

        use sea_orm::SqlxPostgresConnector;
        use sqlx::postgres::PgPoolOptions;

        use super::PostgresSecurityEventRepository;
        use crate::domain::seawatch::pii::{AuditPiiMode, PiiConfig};

        let unreached_pool = PgPoolOptions::new()
            .acquire_timeout(Duration::from_millis(50))
            .connect_lazy("postgres://127.0.0.1:1/unreached")
            .expect("lazy pool");
        let repo = PostgresSecurityEventRepository::with_ttl(
            SqlxPostgresConnector::from_sqlx_postgres_pool(unreached_pool),
            Duration::from_secs(60),
        );
        let realm_id = Uuid::new_v4();

        // 1. `invalidate(realm_id)` during an in-flight load of `Off` must both
        //    prevent caching the stale result AND re-read so the in-flight write
        //    itself observes the updated `Mask` policy.
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (finish_tx, finish_rx) = tokio::sync::oneshot::channel();
        let started_tx = std::sync::Arc::new(std::sync::Mutex::new(Some(started_tx)));
        let finish_rx = std::sync::Arc::new(tokio::sync::Mutex::new(Some(finish_rx)));
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let inflight_repo = repo.clone();
        let calls_ref = calls.clone();
        let handle = tokio::spawn(async move {
            inflight_repo
                .resolve_pii_config_with(realm_id, move || {
                    let started_tx = started_tx.clone();
                    let finish_rx = finish_rx.clone();
                    let attempt = calls_ref.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    async move {
                        if attempt == 0 {
                            if let Some(tx) = started_tx.lock().unwrap().take() {
                                let _ = tx.send(());
                            }
                            if let Some(rx) = finish_rx.lock().await.take() {
                                let _ = rx.await;
                            }
                            Ok(Some(PiiConfig {
                                mode: AuditPiiMode::Off,
                                pseudo_key: None,
                            }))
                        } else {
                            Ok(Some(PiiConfig {
                                mode: AuditPiiMode::Mask,
                                pseudo_key: None,
                            }))
                        }
                    }
                })
                .await
        });

        started_rx.await.expect("loader started");
        repo.invalidate_pii_config(realm_id);
        let _ = finish_tx.send(());

        let resolved = handle.await.expect("join").expect("inflight resolve");
        assert_eq!(
            resolved.mode,
            AuditPiiMode::Mask,
            "in-flight resolve must re-fetch after concurrent invalidate()"
        );
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
        assert_eq!(
            repo.pii_configs
                .state
                .lock()
                .unwrap()
                .entries
                .get(&realm_id)
                .map(|(cfg, _)| cfg.mode.clone()),
            Some(AuditPiiMode::Mask),
            "re-fetched Mask config should populate the cache"
        );

        // 2. `clear()` during an in-flight load must also re-fetch instead of
        //    returning or caching the stale `Off` policy.
        let other_realm = Uuid::new_v4();
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (finish_tx, finish_rx) = tokio::sync::oneshot::channel();
        let started_tx = std::sync::Arc::new(std::sync::Mutex::new(Some(started_tx)));
        let finish_rx = std::sync::Arc::new(tokio::sync::Mutex::new(Some(finish_rx)));
        let calls2 = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let inflight_repo = repo.clone();
        let calls2_ref = calls2.clone();
        let handle = tokio::spawn(async move {
            inflight_repo
                .resolve_pii_config_with(other_realm, move || {
                    let started_tx = started_tx.clone();
                    let finish_rx = finish_rx.clone();
                    let attempt = calls2_ref.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    async move {
                        if attempt == 0 {
                            if let Some(tx) = started_tx.lock().unwrap().take() {
                                let _ = tx.send(());
                            }
                            if let Some(rx) = finish_rx.lock().await.take() {
                                let _ = rx.await;
                            }
                            Ok(Some(PiiConfig {
                                mode: AuditPiiMode::Off,
                                pseudo_key: None,
                            }))
                        } else {
                            Ok(Some(PiiConfig {
                                mode: AuditPiiMode::Mask,
                                pseudo_key: None,
                            }))
                        }
                    }
                })
                .await
        });

        started_rx.await.expect("second loader started");
        repo.pii_cache().clear();
        let _ = finish_tx.send(());

        let resolved2 = handle
            .await
            .expect("join")
            .expect("second inflight resolve");
        assert_eq!(resolved2.mode, AuditPiiMode::Mask);
        assert_eq!(calls2.load(std::sync::atomic::Ordering::SeqCst), 2);
        assert_eq!(
            repo.pii_configs
                .state
                .lock()
                .unwrap()
                .entries
                .get(&other_realm)
                .map(|(cfg, _)| cfg.mode.clone()),
            Some(AuditPiiMode::Mask),
            "re-fetched Mask config should populate the cache after clear()"
        );
    }

    #[tokio::test]
    async fn resolve_pii_config_fails_closed_when_invalidation_exhausts_retries() {
        use std::time::Duration;

        use sea_orm::SqlxPostgresConnector;
        use sqlx::postgres::PgPoolOptions;

        use super::PostgresSecurityEventRepository;
        use crate::domain::seawatch::pii::{AuditPiiMode, PiiConfig};

        let unreached_pool = PgPoolOptions::new()
            .acquire_timeout(Duration::from_millis(50))
            .connect_lazy("postgres://127.0.0.1:1/unreached")
            .expect("lazy pool");
        let repo = PostgresSecurityEventRepository::with_ttl(
            SqlxPostgresConnector::from_sqlx_postgres_pool(unreached_pool),
            Duration::from_secs(60),
        );
        let realm_id = Uuid::new_v4();
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls_ref = calls.clone();
        let cache = repo.pii_cache();

        let err = repo
            .resolve_pii_config_with(realm_id, move || {
                calls_ref.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let cache = cache.clone();
                async move {
                    // Simulate an invalidation racing with every attempt so no
                    // stale `Off` policy can ever be returned or cached.
                    cache.invalidate(realm_id);
                    Ok(Some(PiiConfig {
                        mode: AuditPiiMode::Off,
                        pseudo_key: None,
                    }))
                }
            })
            .await
            .expect_err("exhausted invalidation retries must fail closed");

        assert!(
            err.to_string().contains("invalidated concurrently"),
            "unexpected error: {err}"
        );
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 4);
        assert!(
            !repo
                .pii_configs
                .state
                .lock()
                .unwrap()
                .entries
                .contains_key(&realm_id),
            "failed resolution must not cache stale Off config"
        );
    }

    #[tokio::test]
    async fn resolve_pii_config_ignores_unrelated_realm_invalidations() {
        use std::time::Duration;

        use sea_orm::SqlxPostgresConnector;
        use sqlx::postgres::PgPoolOptions;

        use super::PostgresSecurityEventRepository;
        use crate::domain::seawatch::pii::{AuditPiiMode, PiiConfig};

        let unreached_pool = PgPoolOptions::new()
            .acquire_timeout(Duration::from_millis(50))
            .connect_lazy("postgres://127.0.0.1:1/unreached")
            .expect("lazy pool");
        let repo = PostgresSecurityEventRepository::with_ttl(
            SqlxPostgresConnector::from_sqlx_postgres_pool(unreached_pool),
            Duration::from_secs(60),
        );
        let realm_a = Uuid::new_v4();
        let realm_b = Uuid::new_v4();
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls_ref = calls.clone();
        let cache = repo.pii_cache();

        let resolved = repo
            .resolve_pii_config_with(realm_b, move || {
                calls_ref.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let cache = cache.clone();
                async move {
                    // Repeated invalidations for realm A must not abort or retry
                    // realm B's in-flight policy lookup.
                    for _ in 0..8 {
                        cache.invalidate(realm_a);
                    }
                    Ok(Some(PiiConfig {
                        mode: AuditPiiMode::Mask,
                        pseudo_key: None,
                    }))
                }
            })
            .await
            .expect("unrelated realm invalidations must not abort realm B");

        assert_eq!(resolved.mode, AuditPiiMode::Mask);
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(
            repo.pii_configs
                .state
                .lock()
                .unwrap()
                .entries
                .get(&realm_b)
                .map(|(cfg, _)| cfg.mode.clone()),
            Some(AuditPiiMode::Mask),
            "realm B config should be cached despite realm A invalidations"
        );
    }

    #[test]
    fn pii_cache_invalidate_and_clear_also_evict_audit_keys() {
        use super::SecurityEventPiiCache;

        let cache = SecurityEventPiiCache::new();
        let realm_a = Uuid::new_v4();
        let realm_b = Uuid::new_v4();

        {
            let mut state = cache.state.lock().unwrap();
            let now = std::time::Instant::now();
            state.audit_keys.insert(realm_a, ("key-a".to_string(), now));
            state.audit_keys.insert(realm_b, ("key-b".to_string(), now));
        }

        cache.invalidate(realm_a);
        {
            let state = cache.state.lock().unwrap();
            assert!(!state.audit_keys.contains_key(&realm_a));
            assert_eq!(
                state.audit_keys.get(&realm_b).map(|(k, _)| k.as_str()),
                Some("key-b")
            );
        }

        cache.clear();
        assert!(cache.state.lock().unwrap().audit_keys.is_empty());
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

        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
        async fn unknown_identifier_hash_is_deterministic_across_instances_and_concurrent_first_calls()
         {
            let fixture = setup().await;
            let realm_a = insert_realm(&fixture.pool).await;
            let realm_b = insert_realm(&fixture.pool).await;
            let sibling = PostgresSecurityEventRepository::new(fixture.db.clone());

            let mut tasks = tokio::task::JoinSet::new();
            for i in 0..8 {
                let repo = if i % 2 == 0 {
                    fixture.repository.clone()
                } else {
                    sibling.clone()
                };
                let variant = if i % 2 == 0 {
                    "  Alice@Example.COM ".to_string()
                } else {
                    "alice@example.com".to_string()
                };
                tasks.spawn(async move { repo.hash_unknown_identifier(realm_a, variant).await });
            }

            let mut hashes = Vec::new();
            while let Some(res) = tasks.join_next().await {
                hashes.push(res.expect("join").expect("hash_unknown_identifier"));
            }

            let expected = hashes[0].clone();
            assert_eq!(expected.len(), 64);
            assert!(
                hashes.iter().all(|h| h == &expected),
                "concurrent first calls across instances diverged: {hashes:?}"
            );

            // A brand-new repository instance (simulating restart) must match.
            let restarted = PostgresSecurityEventRepository::new(fixture.db.clone());
            assert_eq!(
                restarted
                    .hash_unknown_identifier(realm_a, "ALICE@EXAMPLE.COM".to_string())
                    .await
                    .expect("restarted hash"),
                expected
            );

            // Different identifier and different realm must both differ.
            assert_ne!(
                restarted
                    .hash_unknown_identifier(realm_a, "bob@example.com".to_string())
                    .await
                    .expect("bob hash"),
                expected
            );
            assert_ne!(
                restarted
                    .hash_unknown_identifier(realm_b, "alice@example.com".to_string())
                    .await
                    .expect("realm_b hash"),
                expected
            );
        }

        #[tokio::test]
        #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
        async fn unknown_identifier_hash_uses_realm_pseudo_key_under_pseudonymise_and_audit_key_under_off_and_mask()
         {
            use crate::domain::seawatch::pii::hash_unknown_identifier;
            use ferriskey_security::crypto::secret_cipher::SecretCipher;
            use std::time::Duration;

            let fixture = setup().await;
            let realm_id = insert_realm(&fixture.pool).await;
            let realm_uuid = Uuid::from(realm_id);
            sqlx::query(
                "INSERT INTO realm_settings (id, realm_id, seawatch_pii_mode, seawatch_pseudo_key, updated_at) \
                 VALUES ($1, $2, 'off', 'realm-pseudo-secret', NOW())",
            )
            .bind(Uuid::new_v4())
            .bind(realm_uuid)
            .execute(&fixture.pool)
            .await
            .expect("insert realm_settings");

            let cipher =
                SecretCipher::from_config("kid-a:AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=")
                    .expect("valid cipher");
            let repo = PostgresSecurityEventRepository::with_cipher_and_ttl(
                fixture.db.clone(),
                cipher,
                Duration::ZERO,
            );

            let off_hash = repo
                .hash_unknown_identifier(realm_id, "  Alice@Example.COM ".to_string())
                .await
                .expect("off hash");

            // Confirm the persisted audit key row was sealed at rest.
            let stored_key: String = sqlx::query_scalar(
                "SELECT audit_key FROM security_event_audit_keys WHERE realm_id = $1",
            )
            .bind(realm_uuid)
            .fetch_one(&fixture.pool)
            .await
            .expect("select stored audit key");
            assert!(
                stored_key.starts_with("fk1:kid-a:"),
                "audit key was not sealed at rest: {stored_key}"
            );

            // Mask mode uses the same dedicated audit key (not seawatch_pseudo_key).
            sqlx::query("UPDATE realm_settings SET seawatch_pii_mode = 'mask' WHERE realm_id = $1")
                .bind(realm_uuid)
                .execute(&fixture.pool)
                .await
                .expect("switch to mask");
            let mask_hash = repo
                .hash_unknown_identifier(realm_id, "alice@example.com".to_string())
                .await
                .expect("mask hash");
            assert_eq!(mask_hash, off_hash);

            // Pseudonymise mode switches to the realm's seawatch_pseudo_key.
            sqlx::query(
                "UPDATE realm_settings SET seawatch_pii_mode = 'pseudonymise' WHERE realm_id = $1",
            )
            .bind(realm_uuid)
            .execute(&fixture.pool)
            .await
            .expect("switch to pseudonymise");
            let pseudo_hash = repo
                .hash_unknown_identifier(realm_id, "ALICE@EXAMPLE.COM".to_string())
                .await
                .expect("pseudonymise hash");
            assert_eq!(
                pseudo_hash,
                hash_unknown_identifier("alice@example.com", "realm-pseudo-secret")
            );
            assert_ne!(pseudo_hash, off_hash);

            // Pseudonymise mode without a configured pseudo key falls back to the
            // persistent realm audit key rather than an empty/hardcoded key.
            sqlx::query("UPDATE realm_settings SET seawatch_pseudo_key = NULL WHERE realm_id = $1")
                .bind(realm_uuid)
                .execute(&fixture.pool)
                .await
                .expect("clear pseudo key");
            let fallback_hash = repo
                .hash_unknown_identifier(realm_id, "alice@example.com".to_string())
                .await
                .expect("fallback hash");
            assert_eq!(fallback_hash, off_hash);
        }
    }
}
