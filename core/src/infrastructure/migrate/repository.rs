use sea_orm::{ActiveModelTrait, ActiveValue::Set, DatabaseConnection, EntityTrait};
use sqlx::{Connection, Executor, PgConnection};
use tracing::warn;

use ferriskey_migrate::{
    entities::MigrationRecord, error::MigrationError, ports::MigrationRepository,
};

use crate::entity::data_migrations;

/// Opens the transaction that holds the lock. It waits for another instance and then
/// sits idle while the migrations run, so no server timeout may end it.
const BEGIN_LOCK: &str = "BEGIN; \
     SET LOCAL statement_timeout = 0; \
     SET LOCAL lock_timeout = 0; \
     SET LOCAL idle_in_transaction_session_timeout = 0";

/// Keyed by the table, so instances on other schemas of the database do not wait.
const TAKE_LOCK: &str =
    "SELECT pg_advisory_xact_lock(hashtextextended('data_migrations'::regclass::oid::text, 1606))";

#[derive(Clone, Debug)]
pub struct PostgresMigrationRepository {
    db: DatabaseConnection,
}

impl PostgresMigrationRepository {
    pub fn new(db: DatabaseConnection) -> Self {
        Self { db }
    }
}

impl MigrationRepository for PostgresMigrationRepository {
    /// Its own connection, not one of the pool: the migrations need the pool while the
    /// lock is held, and a pool of one connection would wait for itself.
    type Lock = PgConnection;

    async fn acquire_lock(&self) -> Result<Self::Lock, MigrationError> {
        let lock_failed = |e: sqlx::Error| MigrationError::LockFailed(e.to_string());
        let options = self.db.get_postgres_connection_pool().connect_options();

        let mut connection = PgConnection::connect_with(&options)
            .await
            .map_err(lock_failed)?;
        connection.execute(BEGIN_LOCK).await.map_err(lock_failed)?;
        connection.execute(TAKE_LOCK).await.map_err(lock_failed)?;

        Ok(connection)
    }

    async fn release_lock(&self, mut lock: Self::Lock) {
        // Closing the connection frees the lock too, so a failure here is harmless.
        if let Err(e) = lock.execute("COMMIT").await {
            warn!("failed to release the migration lock: {e}");
        }
        let _ = lock.close().await;
    }

    async fn find_applied_versions(&self) -> Result<Vec<u64>, MigrationError> {
        let rows = data_migrations::Entity::find()
            .all(&self.db)
            .await
            .map_err(|e| MigrationError::LoadFailed(e.to_string()))?;

        Ok(rows.into_iter().map(|r| r.version as u64).collect())
    }

    async fn record_applied(&self, record: MigrationRecord) -> Result<(), MigrationError> {
        let model = data_migrations::ActiveModel {
            version: Set(record.version as i64),
            name: Set(record.name),
            applied_at: Set(record.applied_at.into()),
        };

        model
            .insert(&self.db)
            .await
            .map_err(|e| MigrationError::RecordFailed {
                version: record.version,
                reason: e.to_string(),
            })?;

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::{
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
        time::Duration,
    };

    use ferriskey_migrate::{
        ports::{Migration, MigrationFuture},
        runner::MigrationRunner,
    };
    use sea_orm::{ConnectOptions, ConnectionTrait, Database};
    use uuid::Uuid;

    use super::*;

    const REPLICAS: usize = 4;
    const MIGRATION_DURATION: Duration = Duration::from_millis(300);

    /// Stays in `up` long enough for the other replicas to reach the runner.
    struct SlowMigration {
        runs: Arc<AtomicUsize>,
    }

    impl Migration<DatabaseConnection> for SlowMigration {
        fn version(&self) -> u64 {
            1
        }

        fn name(&self) -> &str {
            "slow_migration"
        }

        fn up<'a>(&'a self, db: &'a DatabaseConnection) -> MigrationFuture<'a> {
            Box::pin(async move {
                self.runs.fetch_add(1, Ordering::SeqCst);
                db.execute_unprepared("SELECT 1").await?;
                tokio::time::sleep(MIGRATION_DURATION).await;
                Ok(())
            })
        }
    }

    struct FailingMigration;

    impl Migration<DatabaseConnection> for FailingMigration {
        fn version(&self) -> u64 {
            1
        }

        fn name(&self) -> &str {
            "failing_migration"
        }

        fn up<'a>(&'a self, _db: &'a DatabaseConnection) -> MigrationFuture<'a> {
            Box::pin(async { Err("something went wrong".into()) })
        }
    }

    /// Creates a schema with the `data_migrations` table and returns its URL.
    async fn schema_url() -> String {
        let base_url = std::env::var("DATABASE_URL").unwrap_or_else(|_| {
            "postgres://ferriskey:ferriskey@localhost:5432/ferriskey".to_string()
        });
        let schema = format!("migrate_test_{}", Uuid::new_v4().simple());
        let separator = if base_url.contains('?') { '&' } else { '?' };
        let schema_url = format!("{base_url}{separator}options=-c search_path={schema}");

        let pool = sqlx::PgPool::connect(&schema_url)
            .await
            .expect("connect schema pool");
        pool.execute(sqlx::query(sqlx::AssertSqlSafe(format!(
            r#"CREATE SCHEMA "{schema}""#
        ))))
        .await
        .expect("create test schema");
        pool.execute(include_str!(
            "../../../migrations/20260311000000_create_data_migrations.up.sql"
        ))
        .await
        .expect("create data_migrations");

        schema_url
    }

    /// Connects like one replica: its own pool, here of a single connection,
    /// with a statement timeout shorter than the migration.
    async fn replica(schema_url: &str) -> DatabaseConnection {
        let mut options = ConnectOptions::new(schema_url);
        options
            .max_connections(1)
            .acquire_timeout(Duration::from_secs(5))
            .map_sqlx_postgres_opts(|options| options.options([("statement_timeout", "100")]));

        Database::connect(options).await.expect("sea-orm connect")
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn replicas_starting_together_run_each_migration_once() {
        let url = schema_url().await;
        let runs = Arc::new(AtomicUsize::new(0));

        let mut replicas = Vec::new();
        for _ in 0..REPLICAS {
            let db = replica(&url).await;
            let runs = runs.clone();
            replicas.push(tokio::spawn(async move {
                MigrationRunner::new(PostgresMigrationRepository::new(db.clone()))
                    .register(SlowMigration { runs })
                    .run(&db)
                    .await
            }));
        }

        let mut applied = 0;
        for replica in replicas {
            let report = replica
                .await
                .expect("replica should not panic")
                .expect("every replica should start");
            applied += report.applied.len();
        }

        assert_eq!(runs.load(Ordering::SeqCst), 1);
        assert_eq!(applied, 1);
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_failed_migration_lets_the_next_replica_run() {
        let url = schema_url().await;
        let failing = replica(&url).await;
        let next = replica(&url).await;

        let failed = MigrationRunner::new(PostgresMigrationRepository::new(failing.clone()))
            .register(FailingMigration)
            .run(&failing)
            .await;
        assert!(matches!(
            failed,
            Err(MigrationError::ExecutionFailed { version: 1, .. })
        ));

        let report = tokio::time::timeout(
            Duration::from_secs(5),
            MigrationRunner::new(PostgresMigrationRepository::new(next.clone()))
                .register(SlowMigration {
                    runs: Arc::new(AtomicUsize::new(0)),
                })
                .run(&next),
        )
        .await
        .expect("the lock should be free")
        .expect("runner should succeed");

        assert_eq!(report.applied.len(), 1);
    }
}
