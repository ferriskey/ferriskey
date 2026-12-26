use chrono::{DateTime, Utc};
use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, Statement};

use crate::domain::authentication::client_assertion::entities::AssertionIssuer;
use crate::domain::authentication::client_assertion::ports::ClientAssertionReplayStore;
use crate::domain::common::entities::app_errors::CoreError;
use crate::domain::common::maintenance::MaintenanceLane;
use crate::infrastructure::retention::{RETENTION_BATCH_SIZE, SWEEP_INTERVAL, purge_in_batches};

const RECORD_LOCAL_CLIENT: &str = "INSERT INTO client_assertion_jtis (client_id, jti, expires_at)
     VALUES ($1, $2, $3)
     ON CONFLICT (client_id, jti) DO UPDATE
        SET expires_at = EXCLUDED.expires_at
        WHERE client_assertion_jtis.expires_at < $4";

const RECORD_EXTERNAL: &str = "INSERT INTO external_assertion_jtis (issuer, jti, expires_at)
     VALUES ($1, $2, $3)
     ON CONFLICT (issuer, jti) DO UPDATE
        SET expires_at = EXCLUDED.expires_at
        WHERE external_assertion_jtis.expires_at < $4";

const PURGE_LOCAL_CLIENTS: &str = "DELETE FROM client_assertion_jtis
     WHERE ctid IN (
        SELECT ctid FROM client_assertion_jtis WHERE expires_at < $1 LIMIT $2
     )";

const PURGE_EXTERNAL: &str = "DELETE FROM external_assertion_jtis
     WHERE ctid IN (
        SELECT ctid FROM external_assertion_jtis WHERE expires_at < $1 LIMIT $2
     )";

/// Keeps assertion `jti`s in Postgres so every replica sees the same set. Local
/// clients and external issuers have a table each, so they cannot collide.
#[derive(Debug, Clone)]
pub struct PostgresClientAssertionReplayStore {
    db: DatabaseConnection,
}

impl PostgresClientAssertionReplayStore {
    pub fn new(db: DatabaseConnection) -> Self {
        Self { db }
    }

    async fn purge(&self, sql: &str, before: DateTime<Utc>, limit: u64) -> Result<u64, CoreError> {
        let result = self
            .db
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                sql,
                [before.into(), (limit as i64).into()],
            ))
            .await
            .map_err(|error| {
                tracing::error!(%error, "could not purge expired assertion jtis");
                CoreError::InternalServerError
            })?;

        Ok(result.rows_affected())
    }
}

impl ClientAssertionReplayStore for PostgresClientAssertionReplayStore {
    async fn record(
        &self,
        issuer: &AssertionIssuer,
        jti: &str,
        expires_at: DateTime<Utc>,
    ) -> Result<bool, CoreError> {
        let (sql, issuer) = match issuer {
            AssertionIssuer::LocalClient(id) => (RECORD_LOCAL_CLIENT, (*id).into()),
            AssertionIssuer::External(issuer) => (RECORD_EXTERNAL, issuer.as_str().into()),
        };

        let result = self
            .db
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                sql,
                [issuer, jti.into(), expires_at.into(), Utc::now().into()],
            ))
            .await
            .map_err(|error| {
                tracing::error!(%error, "could not record an assertion jti");
                CoreError::InternalServerError
            })?;

        Ok(result.rows_affected() == 1)
    }

    /// Deletes at most `limit` rows over both tables, so fewer than `limit`
    /// means neither has an expired row left.
    async fn delete_expired(&self, before: DateTime<Utc>, limit: u64) -> Result<u64, CoreError> {
        let local = self.purge(PURGE_LOCAL_CLIENTS, before, limit).await?;
        let external = self
            .purge(PURGE_EXTERNAL, before, limit.saturating_sub(local))
            .await?;

        Ok(local + external)
    }
}

pub async fn client_assertion_jti_retention_task<S: ClientAssertionReplayStore>(
    store: S,
    lane: MaintenanceLane,
) {
    let mut ticker = tokio::time::interval(SWEEP_INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        ticker.tick().await;
        let _turn = lane.turn().await;

        let purged = purge_in_batches("assertion_jtis", RETENTION_BATCH_SIZE, || {
            store.delete_expired(Utc::now(), RETENTION_BATCH_SIZE)
        })
        .await;

        if purged > 0 {
            tracing::info!(purged, "Retention: purged expired assertion jtis");
        }
    }
}

#[cfg(test)]
mod db_tests {
    use chrono::{Duration, Utc};
    use sea_orm::Database as SeaOrmDatabase;
    use sqlx::Executor as _;
    use uuid::Uuid;

    use super::PostgresClientAssertionReplayStore;
    use crate::domain::authentication::client_assertion::entities::{
        AssertionIssuer, remembered_until,
    };
    use crate::domain::authentication::client_assertion::ports::ClientAssertionReplayStore;
    use crate::infrastructure::retention::purge_in_batches;

    async fn setup() -> (PostgresClientAssertionReplayStore, sqlx::PgPool) {
        let base_url = std::env::var("DATABASE_URL").unwrap_or_else(|_| {
            "postgres://ferriskey:ferriskey@localhost:5432/ferriskey".to_string()
        });
        let schema = format!("assertion_jti_test_{}", Uuid::new_v4().simple());

        let admin_pool = sqlx::PgPool::connect(&base_url)
            .await
            .expect("connect admin pool");
        admin_pool
            .execute(sqlx::query(sqlx::AssertSqlSafe(format!(
                r#"CREATE SCHEMA "{schema}""#
            ))))
            .await
            .expect("create test schema");

        let separator = if base_url.contains('?') { '&' } else { '?' };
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
        (PostgresClientAssertionReplayStore::new(db), pool)
    }

    /// A client named `app` in a realm of its own.
    async fn local_client(pool: &sqlx::PgPool) -> AssertionIssuer {
        let realm_id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO realms (id, name, created_at, updated_at) VALUES ($1, $2, NOW(), NOW())",
        )
        .bind(realm_id)
        .bind(format!("realm-{}", realm_id.simple()))
        .execute(pool)
        .await
        .expect("insert realm");
        let client_id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO clients (id, realm_id, name, client_id, enabled, protocol, public_client, \
             service_account_enabled, client_type, created_at, updated_at, \
             token_endpoint_auth_method) \
             VALUES ($1, $2, 'app', 'app', TRUE, 'openid-connect', FALSE, FALSE, 'confidential', \
             NOW(), NOW(), 'private_key_jwt')",
        )
        .bind(client_id)
        .bind(realm_id)
        .execute(pool)
        .await
        .expect("insert client");
        AssertionIssuer::LocalClient(client_id)
    }

    fn external(issuer: &str) -> AssertionIssuer {
        AssertionIssuer::External(issuer.to_string())
    }

    async fn record(
        store: &PostgresClientAssertionReplayStore,
        issuer: &AssertionIssuer,
        jti: &str,
        expires_in: Duration,
    ) -> bool {
        store
            .record(issuer, jti, Utc::now() + expires_in)
            .await
            .expect("record")
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_jti_is_accepted_once_until_it_expires() {
        let (store, pool) = setup().await;
        let live = Duration::minutes(5);

        for issuer in [local_client(&pool).await, external("https://idp.example")] {
            assert!(record(&store, &issuer, "jti-1", live).await, "{issuer:?}");
            assert!(!record(&store, &issuer, "jti-1", live).await, "{issuer:?}");
            assert!(record(&store, &issuer, "jti-2", live).await, "{issuer:?}");
        }
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn an_expired_jti_can_be_used_again() {
        let (store, pool) = setup().await;
        let live = Duration::minutes(5);

        for issuer in [local_client(&pool).await, external("https://idp.example")] {
            let expired = Duration::seconds(-1);
            assert!(record(&store, &issuer, "jti", expired).await, "{issuer:?}");
            assert!(record(&store, &issuer, "jti", live).await, "{issuer:?}");
            assert!(!record(&store, &issuer, "jti", live).await, "{issuer:?}");
        }
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn issuers_do_not_share_their_jtis() {
        let (store, pool) = setup().await;
        let client = local_client(&pool).await;
        let AssertionIssuer::LocalClient(client_id) = client else {
            panic!("{client:?} is not a local client");
        };
        let issuers = [
            client,
            local_client(&pool).await,
            external("https://idp.example"),
            external("https://idp.example/"),
            external(&client_id.to_string()),
        ];

        for issuer in &issuers {
            assert!(
                record(&store, issuer, "jti", Duration::minutes(5)).await,
                "{issuer:?}"
            );
        }
        for issuer in &issuers {
            assert!(
                !record(&store, issuer, "jti", Duration::minutes(5)).await,
                "{issuer:?}"
            );
        }
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn only_one_of_several_concurrent_redemptions_is_accepted() {
        let (store, _) = setup().await;
        let issuer = external("https://idp.example");

        let outcomes = futures::future::join_all(
            (0..8).map(|_| record(&store, &issuer, "jti", Duration::minutes(5))),
        )
        .await;

        assert_eq!(outcomes.into_iter().filter(|first| *first).count(), 1);
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn an_external_jti_outlives_the_cap_on_client_assertions() {
        let (store, _) = setup().await;
        let issuer = external("https://idp.example");
        let expires_at =
            remembered_until((Utc::now() + Duration::days(30)).timestamp()).expect("in range");

        assert!(
            store
                .record(&issuer, "jti", expires_at)
                .await
                .expect("record")
        );
        assert_eq!(
            store
                .delete_expired(expires_at, 100)
                .await
                .expect("purge before it expires"),
            0
        );
        assert!(
            !store
                .record(&issuer, "jti", expires_at)
                .await
                .expect("record")
        );
        assert_eq!(
            store
                .delete_expired(expires_at + Duration::milliseconds(1), 100)
                .await
                .expect("purge once it expired"),
            1
        );
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn expired_jtis_of_every_issuer_are_purged_in_batches() {
        let (store, pool) = setup().await;
        let issuers = [local_client(&pool).await, external("https://idp.example")];
        for issuer in &issuers {
            for jti in ["old-1", "old-2", "old-3"] {
                record(&store, issuer, jti, Duration::minutes(-1)).await;
            }
            record(&store, issuer, "live", Duration::minutes(5)).await;
        }

        assert_eq!(store.delete_expired(Utc::now(), 2).await.expect("purge"), 2);
        let purged =
            purge_in_batches("assertion_jtis", 2, || store.delete_expired(Utc::now(), 2)).await;

        assert_eq!(purged, 4);
        for issuer in &issuers {
            assert!(
                !record(&store, issuer, "live", Duration::minutes(5)).await,
                "{issuer:?}"
            );
        }
    }
}
