use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use ferriskey_security::crypto::secret_cipher::SecretCipher;
use futures::TryStreamExt;
use serde_json::{Map, Value};
use sqlx::{PgConnection, PgPool, Row};
use uuid::Uuid;

use super::tables::{SEALED_COLUMNS, SealedColumn, TABLES, TableSpec, spec_of};
use crate::domain::certificate::{RevocationSettings, parse_ca_certificate_der};
use crate::domain::common::entities::app_errors::CoreError;
use crate::domain::realm::entities::RealmId;
use crate::domain::realm_transfer::bundle::{BundleHeader, BundleRow};
use crate::domain::realm_transfer::ports::{RealmArchiveRepository, RowSink, RowSource};
use crate::domain::realm_transfer::value_objects::{ImportMode, ImportReport};
use crate::infrastructure::token_state::{Change, TokenState};

use super::caches::ConfigCaches;

const BATCH_ROWS: usize = 500;
// Far below the 1 GiB PostgreSQL allows for the one JSONB parameter a batch
// is sent as, with room for a last row at the bundle's line limit.
const BATCH_BYTES: usize = 64 * 1024 * 1024;

const TRUST_ANCHORS: &str = "realm_trust_anchors";

const ACTIVE_KEYS_SQL: &str = "SELECT COUNT(*) FROM jwt_keys \
     WHERE realm_id = $1 AND rotated_at IS NULL AND revoked_at IS NULL";

// The head follows the newest event kept, so a reimport over a target that
// already chained its own events after the bundle's does not rewind it.
const CHAIN_HEAD_SQL: &str = r#"
INSERT INTO security_event_chain_heads (realm_id, event_hash, prev_hash)
SELECT $1, latest.event_hash, latest.prev_hash
FROM (SELECT 1) AS one
LEFT JOIN LATERAL (
    SELECT event_hash, prev_hash FROM security_events
    WHERE realm_id = $1 ORDER BY created_at DESC, id DESC LIMIT 1
) AS latest ON true
ON CONFLICT (realm_id) DO UPDATE
SET event_hash = EXCLUDED.event_hash, prev_hash = EXCLUDED.prev_hash, updated_at = NOW()
"#;

#[derive(Debug, Default)]
struct TableShape {
    columns: BTreeSet<String>,
    primary_key: Vec<String>,
}

type Shapes = HashMap<String, TableShape>;

#[derive(Clone)]
pub struct PostgresRealmArchiveRepository {
    pool: PgPool,
    cipher: SecretCipher,
    changes: Option<Arc<TokenState>>,
    caches: Option<ConfigCaches>,
}

impl std::fmt::Debug for PostgresRealmArchiveRepository {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PostgresRealmArchiveRepository")
            .finish_non_exhaustive()
    }
}

fn database(error: sqlx::Error) -> CoreError {
    CoreError::Database(error.to_string())
}

fn quote(identifier: &str) -> String {
    format!("\"{}\"", identifier.replace('"', "\"\""))
}

async fn active_keys(connection: &mut PgConnection, realm_id: Uuid) -> Result<i64, CoreError> {
    sqlx::query_scalar(ACTIVE_KEYS_SQL)
        .bind(realm_id)
        .fetch_one(connection)
        .await
        .map_err(database)
}

fn json_size(value: &Value) -> usize {
    match value {
        Value::String(text) => text.len() + 2,
        Value::Array(items) => items.iter().map(json_size).sum::<usize>() + items.len() + 2,
        Value::Object(fields) => object_size(fields),
        _ => 8,
    }
}

fn object_size(fields: &Map<String, Value>) -> usize {
    fields
        .iter()
        .map(|(key, value)| key.len() + 4 + json_size(value))
        .sum::<usize>()
        + 2
}

fn row_id(row: &Map<String, Value>) -> Option<String> {
    row.get("id").and_then(Value::as_str).map(str::to_owned)
}

fn sealed_slot<'a>(
    row: &'a mut Map<String, Value>,
    sealed: &SealedColumn,
) -> Option<&'a mut String> {
    let mut slot = row.get_mut(sealed.column)?;
    for key in sealed.path {
        slot = slot.as_object_mut()?.get_mut(*key)?;
    }
    match slot {
        Value::String(text) => Some(text),
        _ => None,
    }
}

fn applies(row: &Map<String, Value>, only_when: Option<(&str, &str)>) -> bool {
    only_when.is_none_or(|(column, value)| row.get(column).and_then(Value::as_str) == Some(value))
}

fn find_sealed(value: &Value, cipher: &SecretCipher) -> bool {
    match value {
        Value::String(text) => cipher.sealed_by_this_ring(text),
        Value::Array(items) => items.iter().any(|item| find_sealed(item, cipher)),
        Value::Object(fields) => fields.values().any(|field| find_sealed(field, cipher)),
        _ => false,
    }
}

fn import_error(table: &str, error: sqlx::Error) -> CoreError {
    let sqlx::Error::Database(failure) = &error else {
        return database(error);
    };
    let constraint = failure.constraint().unwrap_or("unnamed").to_owned();

    match failure.code().as_deref() {
        Some("23505") => CoreError::RealmBundleConflict(format!(
            "{table}: a row clashes with an existing row on {constraint}"
        )),
        Some("23503") => CoreError::InvalidRealmBundle(format!(
            "{table}: a row points at a row the bundle does not hold ({constraint})"
        )),
        Some(code) if code.starts_with("22") || code.starts_with("23") => {
            CoreError::InvalidRealmBundle(format!("{table}: {}", failure.message()))
        }
        _ => database(error),
    }
}

/// An authority is what its certificate says, whatever the bundle says beside it.
fn read_from_its_certificate(row: &mut Map<String, Value>) -> Result<(), CoreError> {
    let refused =
        |reason: String| CoreError::InvalidRealmBundle(format!("{TRUST_ANCHORS}: {reason}"));
    let text = |column: &str| row.get(column).and_then(Value::as_str);

    let der = text("certificate_der")
        .and_then(|stored| stored.strip_prefix(r"\x"))
        .and_then(|stored| hex::decode(stored).ok())
        .ok_or_else(|| refused("certificate_der is not a certificate".to_owned()))?;
    let certificate = parse_ca_certificate_der(&der).map_err(|error| refused(error.to_string()))?;
    let address = |column: &str| match row.get(column) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(url)) => Ok(Some(url.clone())),
        Some(_) => Err(refused(format!("{column} is not a string"))),
    };
    RevocationSettings {
        crl_url: address("crl_url")?,
        ocsp_url: address("ocsp_url")?,
        ..RevocationSettings::default()
    }
    .validate()
    .map_err(|error| refused(error.to_string()))?;

    for (column, value) in [
        ("thumbprint", certificate.thumbprint.as_str().to_owned()),
        ("subject", certificate.subject),
        ("not_before", certificate.not_before.to_rfc3339()),
        ("not_after", certificate.not_after.to_rfc3339()),
    ] {
        row.insert(column.to_owned(), Value::String(value));
    }
    Ok(())
}

impl PostgresRealmArchiveRepository {
    pub fn new(pool: PgPool, cipher: SecretCipher) -> Self {
        Self {
            pool,
            cipher,
            changes: None,
            caches: None,
        }
    }

    pub fn announcing_changes(mut self, changes: Arc<TokenState>) -> Self {
        self.changes = Some(changes);
        self
    }

    pub fn clearing(mut self, caches: ConfigCaches) -> Self {
        self.caches = Some(caches);
        self
    }

    async fn forget_cached_state(&self) {
        if let Some(caches) = &self.caches {
            caches.clear();
        }
        if let Some(changes) = &self.changes {
            changes.changed(Change::Everything).await;
        }
    }

    async fn shapes(connection: &mut PgConnection) -> Result<Shapes, CoreError> {
        let mut shapes = Shapes::new();

        let columns = sqlx::query(
            "SELECT table_name::text, column_name::text FROM information_schema.columns \
             WHERE table_schema = current_schema()",
        )
        .fetch_all(&mut *connection)
        .await
        .map_err(database)?;
        for row in columns {
            let table: String = row.get(0);
            shapes.entry(table).or_default().columns.insert(row.get(1));
        }

        let keys = sqlx::query(
            "SELECT c.relname::text, a.attname::text FROM pg_index i \
             JOIN pg_class c ON c.oid = i.indrelid \
             JOIN pg_namespace n ON n.oid = c.relnamespace \
             JOIN LATERAL unnest(i.indkey) WITH ORDINALITY AS k(attnum, position) ON true \
             JOIN pg_attribute a ON a.attrelid = c.oid AND a.attnum = k.attnum \
             WHERE i.indisprimary AND n.nspname = current_schema() \
             ORDER BY c.relname, k.position",
        )
        .fetch_all(&mut *connection)
        .await
        .map_err(database)?;
        for row in keys {
            let table: String = row.get(0);
            shapes
                .entry(table)
                .or_default()
                .primary_key
                .push(row.get(1));
        }

        Ok(shapes)
    }

    fn select_sql(spec: &TableSpec, shape: &TableShape) -> String {
        let scope = spec.scope_on("t", "$1");
        let child_scope = spec.scope_on("c", "$1");
        let order = shape
            .primary_key
            .iter()
            .map(|column| format!("t.{}", quote(column)))
            .collect::<Vec<_>>()
            .join(", ");

        match spec.tree_parent {
            None => format!(
                "SELECT row_to_json(t)::text FROM {table} t WHERE {scope} ORDER BY {order}",
                table = spec.name,
            ),
            Some(parent) => format!(
                "WITH RECURSIVE tree AS ( \
                   SELECT t.id, 0 AS depth FROM {table} t WHERE {scope} AND t.{parent} IS NULL \
                   UNION ALL \
                   SELECT c.id, tree.depth + 1 FROM {table} c JOIN tree ON c.{parent} = tree.id AND {child_scope} \
                 ) \
                 SELECT row_to_json(t)::text FROM {table} t JOIN tree ON tree.id = t.id \
                 ORDER BY tree.depth, {order}",
                table = spec.name,
                parent = quote(parent),
            ),
        }
    }

    fn open_secrets(&self, table: &str, row: &mut Map<String, Value>) -> Result<(), CoreError> {
        for sealed in SEALED_COLUMNS.iter().filter(|sealed| sealed.table == table) {
            if !applies(row, sealed.only_when) {
                continue;
            }
            let Some(id) = row_id(row) else {
                continue;
            };
            let Some(stored) = sealed_slot(row, sealed) else {
                continue;
            };
            *stored = self
                .cipher
                .open(sealed.purpose, &id, stored)
                .map_err(|error| {
                    CoreError::InvalidRealmBundle(format!(
                        "{table}.{} could not be opened: {error}",
                        sealed.label()
                    ))
                })?;
        }

        if let Some((column, _)) = row
            .iter()
            .find(|(_, value)| find_sealed(value, &self.cipher))
        {
            return Err(CoreError::InvalidRealmBundle(format!(
                "{table}.{column} holds a sealed value the export does not know how to open"
            )));
        }
        Ok(())
    }

    fn seal_secrets(&self, table: &str, row: &mut Map<String, Value>) -> Result<(), CoreError> {
        for sealed in SEALED_COLUMNS.iter().filter(|sealed| sealed.table == table) {
            if !applies(row, sealed.only_when) {
                continue;
            }
            let Some(id) = row_id(row) else {
                continue;
            };
            let Some(plain) = sealed_slot(row, sealed) else {
                continue;
            };
            let id = Uuid::parse_str(&id)
                .map_err(|error| {
                    CoreError::InvalidRealmBundle(format!("{table}.id is not a UUID: {error}"))
                })?
                .to_string();
            *plain = self
                .cipher
                .seal(sealed.purpose, &id, plain)
                .map_err(|error| CoreError::Database(error.to_string()))?;
        }
        Ok(())
    }
}

struct Import<'a> {
    archive: &'a PostgresRealmArchiveRepository,
    realm_id: Uuid,
    shapes: Shapes,
    table: Option<&'static TableSpec>,
    batch: Vec<Map<String, Value>>,
    batch_bytes: usize,
    rows: BTreeMap<String, u64>,
    ignored: BTreeSet<String>,
}

impl Import<'_> {
    fn spec_for(&self, row: &BundleRow) -> Result<&'static TableSpec, CoreError> {
        spec_of(&row.table).ok_or_else(|| {
            CoreError::InvalidRealmBundle(format!("table {:?} cannot be imported", row.table))
        })
    }

    fn parent_is_staged(&self, spec: &TableSpec, row: &BundleRow) -> bool {
        let Some(parent) = spec.tree_parent.and_then(|column| row.row.get(column)) else {
            return false;
        };
        !parent.is_null()
            && self
                .batch
                .iter()
                .any(|staged| staged.get("id") == Some(parent))
    }

    fn stage(&mut self, spec: &'static TableSpec, row: BundleRow) -> Result<(), CoreError> {
        let shape = self.shapes.get(spec.name).ok_or_else(|| {
            CoreError::InvalidRealmBundle(format!("table {} does not exist here", spec.name))
        })?;

        let mut values = row.row;
        values.retain(|column, _| {
            if spec.dropped.contains(&column.as_str()) {
                return false;
            }
            let known = shape.columns.contains(column);
            if !known {
                self.ignored.insert(format!("{}.{column}", spec.name));
            }
            known
        });
        self.archive.seal_secrets(spec.name, &mut values)?;
        if spec.name == TRUST_ANCHORS {
            read_from_its_certificate(&mut values)?;
        }

        self.table = Some(spec);
        self.batch_bytes += object_size(&values);
        self.batch.push(values);
        Ok(())
    }

    async fn flush_batch(&mut self, connection: &mut PgConnection) -> Result<(), CoreError> {
        let Some(spec) = self.table else {
            return Ok(());
        };
        let rows = std::mem::replace(&mut self.batch, Vec::with_capacity(BATCH_ROWS));
        self.batch_bytes = 0;
        self.flush(spec, rows, connection).await
    }

    async fn flush(
        &mut self,
        spec: &TableSpec,
        rows: Vec<Map<String, Value>>,
        connection: &mut PgConnection,
    ) -> Result<(), CoreError> {
        if rows.is_empty() {
            return Ok(());
        }
        let shape = &self.shapes[spec.name];
        let columns: BTreeSet<&str> = rows
            .iter()
            .flat_map(|row| row.keys().map(String::as_str))
            .collect();
        let conflict: Vec<&str> = match spec.conflict {
            Some(columns) => columns.to_vec(),
            None => shape.primary_key.iter().map(String::as_str).collect(),
        };
        let listed = columns
            .iter()
            .map(|column| quote(column))
            .collect::<Vec<_>>()
            .join(", ");
        let mut updates: Vec<String> = columns
            .iter()
            .filter(|column| !conflict.contains(column) && !spec.kept.contains(column))
            .map(
                |column| match spec.merged.iter().find(|(merged, _)| merged == column) {
                    Some((_, expression)) => format!("{} = {expression}", quote(column)),
                    None => format!("{0} = EXCLUDED.{0}", quote(column)),
                },
            )
            .collect();
        if updates.is_empty() {
            updates.push(format!("{0} = EXCLUDED.{0}", quote(conflict[0])));
        }

        let sql = format!(
            "INSERT INTO {table} AS t ({listed}) \
             SELECT {listed} FROM jsonb_populate_recordset(NULL::{table}, $1::jsonb) AS r \
             WHERE {incoming} \
             ON CONFLICT ({target}) DO UPDATE SET {updates} \
             WHERE {existing} \
             RETURNING 1",
            table = spec.name,
            incoming = spec.scope_on("r", "$2"),
            target = conflict
                .iter()
                .map(|c| quote(c))
                .collect::<Vec<_>>()
                .join(", "),
            updates = updates.join(", "),
            existing = spec.scope_on("t", "$2"),
        );

        let expected = rows.len();
        let written = sqlx::query(sqlx::AssertSqlSafe(sql.as_str()))
            .bind(sqlx::types::Json(rows))
            .bind(self.realm_id)
            .fetch_all(&mut *connection)
            .await
            .map_err(|error| import_error(spec.name, error))?
            .len();
        if written != expected {
            return Err(CoreError::RealmBundleConflict(format!(
                "{}: {} rows belong to another realm or point outside this one",
                spec.name,
                expected - written
            )));
        }

        *self.rows.entry(spec.name.to_owned()).or_default() += expected as u64;
        Ok(())
    }
}

impl RealmArchiveRepository for PostgresRealmArchiveRepository {
    async fn schema_version(&self) -> Result<i64, CoreError> {
        sqlx::query_scalar("SELECT COALESCE(MAX(version), 0) FROM _sqlx_migrations WHERE success")
            .fetch_one(&self.pool)
            .await
            .map_err(database)
    }

    async fn ensure_exportable(&self, realm_id: RealmId) -> Result<(), CoreError> {
        let mut connection = self.pool.acquire().await.map_err(database)?;
        match active_keys(&mut connection, realm_id.into()).await? {
            1 => Ok(()),
            _ => Err(CoreError::RealmBundleWithoutKeys),
        }
    }

    async fn export_rows<K: RowSink>(
        &self,
        realm_id: RealmId,
        sink: &mut K,
    ) -> Result<(), CoreError> {
        let realm_id = Uuid::from(realm_id);
        let mut tx = self.pool.begin().await.map_err(database)?;
        for setting in [
            "SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY",
            "SET LOCAL bytea_output = 'hex'",
        ] {
            sqlx::query(setting)
                .execute(&mut *tx)
                .await
                .map_err(database)?;
        }
        if active_keys(&mut tx, realm_id).await? != 1 {
            return Err(CoreError::RealmBundleWithoutKeys);
        }
        let shapes = Self::shapes(&mut tx).await?;

        for spec in TABLES {
            let shape = shapes.get(spec.name).ok_or_else(|| {
                CoreError::Database(format!("table {} is missing from the schema", spec.name))
            })?;
            let sql = Self::select_sql(spec, shape);
            let mut rows = sqlx::query_scalar::<_, String>(sqlx::AssertSqlSafe(sql.as_str()))
                .bind(realm_id)
                .fetch(&mut *tx);

            while let Some(text) = rows.try_next().await.map_err(database)? {
                let mut row: Map<String, Value> = serde_json::from_str(&text)
                    .map_err(|error| CoreError::Database(error.to_string()))?;
                for dropped in spec.dropped {
                    row.remove(*dropped);
                }
                self.open_secrets(spec.name, &mut row)?;
                sink.accept(BundleRow {
                    table: spec.name.to_owned(),
                    row,
                })
                .await?;
            }
        }

        tx.commit().await.map_err(database)
    }

    async fn import_rows<S: RowSource>(
        &self,
        header: &BundleHeader,
        mode: ImportMode,
        source: &mut S,
    ) -> Result<ImportReport, CoreError> {
        let realm_id = header.realm.id;
        let mut tx = self.pool.begin().await.map_err(database)?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1::text, 1609))")
            .bind(realm_id)
            .execute(&mut *tx)
            .await
            .map_err(database)?;
        let existed: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM realms WHERE id = $1)")
                .bind(realm_id)
                .fetch_one(&mut *tx)
                .await
                .map_err(database)?;
        if existed && mode == ImportMode::Create {
            return Err(CoreError::RealmBundleConflict(
                "the realm was created by another import while this one ran; import again to update it".to_owned(),
            ));
        }

        // Acquire the realm_settings row lock up front so concurrent admin
        // updates (which lock realm_settings before identity_providers) follow
        // the same lock ordering and cannot deadlock against a re-import.
        let _ = sqlx::query_scalar::<_, Uuid>(
            "SELECT id FROM realm_settings WHERE realm_id = $1 FOR UPDATE",
        )
        .bind(realm_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(database)?;

        let mut import = Import {
            archive: self,
            realm_id,
            shapes: Self::shapes(&mut tx).await?,
            table: None,
            batch: Vec::with_capacity(BATCH_ROWS),
            batch_bytes: 0,
            rows: BTreeMap::new(),
            ignored: BTreeSet::new(),
        };

        while let Some(row) = source.next_row().await? {
            let spec = import.spec_for(&row)?;
            let switching = import
                .table
                .is_some_and(|current| current.name != spec.name);
            let full = import.batch.len() == BATCH_ROWS
                || import.batch_bytes + object_size(&row.row) > BATCH_BYTES;
            if switching || full || import.parent_is_staged(spec, &row) {
                import.flush_batch(&mut tx).await?;
            }
            import.stage(spec, row)?;
        }
        import.flush_batch(&mut tx).await?;

        sqlx::query(CHAIN_HEAD_SQL)
            .bind(realm_id)
            .execute(&mut *tx)
            .await
            .map_err(database)?;

        if active_keys(&mut tx, realm_id).await? != 1 {
            return Err(CoreError::RealmBundleWithoutKeys);
        }

        let password_login_disabled = sqlx::query_scalar::<_, bool>(
            "SELECT NOT password_login_enabled FROM realm_settings WHERE realm_id = $1 FOR UPDATE",
        )
        .bind(realm_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(database)?
        .unwrap_or(false);

        if password_login_disabled {
            let enabled_idps: Vec<(Uuid, serde_json::Value)> = sqlx::query_as(
                "SELECT id, config FROM identity_providers WHERE realm_id = $1 AND enabled = true AND link_only = false",
            )
            .bind(realm_id)
            .fetch_all(&mut *tx)
            .await
            .map_err(database)?;

            let mut has_usable_idp = false;
            for (idp_id, config) in enabled_idps {
                let opened = crate::infrastructure::identity_provider::repositories::identity_provider_postgres_repository::open_identity_provider_config(
                    &self.cipher,
                    idp_id,
                    config,
                )?;
                if crate::domain::abyss::identity_provider::broker::OAuthProviderConfig::is_raw_config_usable(
                    &opened,
                ) {
                    has_usable_idp = true;
                    break;
                }
            }

            if !has_usable_idp {
                return Err(CoreError::PasswordLoginRequiresIdentityProvider);
            }
        }

        tx.commit().await.map_err(database)?;
        self.forget_cached_state().await;

        Ok(ImportReport {
            realm_id,
            realm_name: header.realm.name.clone(),
            created: !existed,
            rows: import.rows,
            ignored_columns: import.ignored.into_iter().collect(),
            unfinished_steps: Vec::new(),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use ferriskey_domain::client::ports::MockClientRepository;
    use ferriskey_security::crypto::secret_cipher::SecretCipher;
    use serde_json::json;
    use sqlx::PgPool;

    use super::{PostgresRealmArchiveRepository, object_size};
    use crate::domain::realm::entities::Realm;
    use crate::domain::realm::ports::{MockRealmRepository, RealmRepository};
    use crate::infrastructure::aegis::cache::AegisConfigCache;
    use crate::infrastructure::client::cache::CachedClientRepository;
    use crate::infrastructure::realm::cache::CachedRealmRepository;
    use crate::infrastructure::realm_transfer::caches::ConfigCaches;
    use crate::infrastructure::token_state::TokenState;
    use crate::infrastructure::token_state::test_support::abandoned_after_one_poll;

    const TTL: Duration = Duration::from_secs(60);

    #[tokio::test]
    async fn an_import_empties_the_config_caches_after_its_caller_gives_up() {
        let loads = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&loads);
        let mut inner = MockRealmRepository::new();
        inner.expect_get_by_name().returning(move |_| {
            counted.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(Some(Realm::new("imported".to_string()))) })
        });
        let realms = CachedRealmRepository::new(inner, TTL);
        let unreached = PgPool::connect_lazy("postgres://localhost/unreached").expect("a pool");
        let archive = PostgresRealmArchiveRepository::new(unreached, SecretCipher::disabled())
            .announcing_changes(TokenState::new(TTL).0)
            .clearing(ConfigCaches {
                realm: realms.caches(),
                client: CachedClientRepository::new(MockClientRepository::new(), TTL).caches(),
                aegis: Arc::new(AegisConfigCache::new(TTL)),
            });
        realms.get_by_name("imported").await.expect("first read");

        abandoned_after_one_poll(archive.forget_cached_state()).await;
        realms.get_by_name("imported").await.expect("second read");

        assert_eq!(loads.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn a_row_size_estimate_is_never_below_its_serialized_size() {
        let row = json!({
            "id": "0190f7a1-0000-7000-8000-000000000000",
            "enabled": true,
            "count": 1234567,
            "nothing": null,
            "tags": ["a", "bb", "ccc"],
            "nested": { "deep": { "text": "x".repeat(4096) } },
        });
        let row = row.as_object().expect("an object");

        assert!(object_size(row) >= serde_json::to_string(row).expect("json").len());
    }
}
