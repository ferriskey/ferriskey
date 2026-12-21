use chrono::{DateTime, Utc};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter,
    prelude::Expr, sea_query::Func,
};
use tracing::error;

use crate::domain::device_session::{
    entities::{DeviceSession, DeviceSessionError},
    ports::DeviceSessionRepository,
};
use crate::domain::realm::entities::{Scoped, Unscoped};
use crate::entity::device_sessions;

impl From<device_sessions::Model> for DeviceSession {
    fn from(model: device_sessions::Model) -> Self {
        DeviceSession {
            id: model.id,
            realm_id: model.realm_id,
            device_token_hash: model.device_token_hash,
            created_at: model.created_at.with_timezone(&Utc),
            last_seen_at: model.last_seen_at.with_timezone(&Utc),
            expires_at: model.expires_at.with_timezone(&Utc),
        }
    }
}

#[derive(Clone, Debug)]
pub struct PostgresDeviceSessionRepository {
    pub db: DatabaseConnection,
}

impl PostgresDeviceSessionRepository {
    pub fn new(db: DatabaseConnection) -> Self {
        Self { db }
    }
}

impl DeviceSessionRepository for PostgresDeviceSessionRepository {
    async fn create(&self, device: &DeviceSession) -> Result<(), DeviceSessionError> {
        device_sessions::ActiveModel {
            id: Set(device.id),
            realm_id: Set(device.realm_id),
            device_token_hash: Set(device.device_token_hash.clone()),
            created_at: Set(device.created_at.fixed_offset()),
            last_seen_at: Set(device.last_seen_at.fixed_offset()),
            expires_at: Set(device.expires_at.fixed_offset()),
        }
        .insert(&self.db)
        .await
        .map_err(|e| {
            error!("Error creating device session: {:?}", e);
            DeviceSessionError::CreateError
        })?;

        Ok(())
    }

    async fn find_by_token_hash(
        &self,
        token_hash: &str,
    ) -> Result<Option<Unscoped<DeviceSession>>, DeviceSessionError> {
        let device = device_sessions::Entity::find()
            .filter(device_sessions::Column::DeviceTokenHash.eq(token_hash))
            .one(&self.db)
            .await
            .map_err(|e| {
                error!("Error finding device session by token hash: {:?}", e);
                DeviceSessionError::NotFound
            })?;

        Ok(device.map(|model| Unscoped::new(DeviceSession::from(model))))
    }

    async fn rotate_token(
        &self,
        device: &Scoped<DeviceSession>,
        token_hash: &str,
        expires_at: DateTime<Utc>,
    ) -> Result<(), DeviceSessionError> {
        let result = device_sessions::Entity::update_many()
            .col_expr(
                device_sessions::Column::DeviceTokenHash,
                Expr::value(token_hash),
            )
            .col_expr(
                device_sessions::Column::LastSeenAt,
                Expr::value(Utc::now().fixed_offset()),
            )
            .col_expr(
                device_sessions::Column::ExpiresAt,
                sea_orm::sea_query::SimpleExpr::from(
                    Func::cust("GREATEST")
                        .arg(Expr::col(device_sessions::Column::ExpiresAt))
                        .arg(Expr::value(expires_at.fixed_offset())),
                ),
            )
            .filter(device_sessions::Column::Id.eq(device.get().id))
            .filter(device_sessions::Column::RealmId.eq(device.get().realm_id))
            .filter(
                device_sessions::Column::DeviceTokenHash
                    .eq(device.get().device_token_hash.as_str()),
            )
            .exec(&self.db)
            .await
            .map_err(|e| {
                error!("Error rotating the token of a device session: {:?}", e);
                DeviceSessionError::UpdateError
            })?;

        if result.rows_affected == 0 {
            return Err(DeviceSessionError::NotFound);
        }

        Ok(())
    }

    async fn delete_expired(
        &self,
        before: DateTime<Utc>,
        limit: u64,
    ) -> Result<u64, DeviceSessionError> {
        let oldest = sea_orm::sea_query::Query::select()
            .column(device_sessions::Column::Id)
            .from(device_sessions::Entity)
            .and_where(device_sessions::Column::ExpiresAt.lt(before.fixed_offset()))
            .limit(limit)
            .to_owned();
        let result = device_sessions::Entity::delete_many()
            .filter(device_sessions::Column::Id.in_subquery(oldest))
            .exec(&self.db)
            .await
            .map_err(|e| {
                error!("Error deleting expired device sessions: {:?}", e);
                DeviceSessionError::DeleteError
            })?;

        Ok(result.rows_affected)
    }
}

#[cfg(test)]
mod tests {
    use chrono::Duration;
    use sea_orm::Database;
    use sqlx::Executor as _;
    use uuid::Uuid;

    use super::*;
    use crate::domain::realm::entities::{RealmId, RealmScope};
    use crate::domain::session::{entities::UserSession, ports::UserSessionRepository};
    use crate::infrastructure::repositories::user_session_repository::PostgresUserSessionRepository;

    struct Fixture {
        devices: PostgresDeviceSessionRepository,
        sessions: PostgresUserSessionRepository,
        scope: RealmScope,
        user_id: Uuid,
        pool: sqlx::PgPool,
    }

    async fn setup() -> Fixture {
        let base_url = std::env::var("DATABASE_URL").unwrap_or_else(|_| {
            "postgres://ferriskey:ferriskey@localhost:5432/ferriskey".to_string()
        });
        let schema = format!("device_session_repository_test_{}", Uuid::new_v4().simple());

        let admin_pool = sqlx::PgPool::connect(&base_url)
            .await
            .expect("connect admin pool");
        admin_pool
            .execute(sqlx::query(sqlx::AssertSqlSafe(format!(
                r#"CREATE SCHEMA "{schema}""#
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

        let realm_id = Uuid::new_v4();
        let user_id = Uuid::new_v4();
        sqlx::query("INSERT INTO realms (id, name) VALUES ($1, $2)")
            .bind(realm_id)
            .bind(format!("realm-{realm_id}"))
            .execute(&pool)
            .await
            .expect("insert realm");
        sqlx::query("INSERT INTO users (id, realm_id, username) VALUES ($1, $2, 'alice')")
            .bind(user_id)
            .bind(realm_id)
            .execute(&pool)
            .await
            .expect("insert user");

        let db = Database::connect(&schema_url)
            .await
            .expect("sea-orm connect");

        let mut realm = crate::domain::realm::entities::Realm::new("test".to_owned());
        realm.id = RealmId::new(realm_id);

        Fixture {
            devices: PostgresDeviceSessionRepository::new(db.clone()),
            sessions: PostgresUserSessionRepository::new(db),
            scope: RealmScope::from_realm(realm),
            user_id,
            pool,
        }
    }

    fn device(fixture: &Fixture, hash: &str, expires_in: Duration) -> DeviceSession {
        let now = Utc::now();
        DeviceSession {
            id: Uuid::new_v4(),
            realm_id: Uuid::from(fixture.scope.id()),
            device_token_hash: hash.to_owned(),
            created_at: now,
            last_seen_at: now,
            expires_at: now + expires_in,
        }
    }

    async fn session(fixture: &Fixture) -> Scoped<UserSession> {
        let session = UserSession::new(
            fixture.user_id,
            Uuid::from(fixture.scope.id()),
            None,
            None,
            Duration::hours(1),
            None,
        );
        fixture
            .sessions
            .create(&session)
            .await
            .expect("create session");
        Unscoped::new(session)
            .in_realm(&fixture.scope)
            .expect("same realm")
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_device_is_found_by_its_token_hash_and_its_token_rotates() {
        let fixture = setup().await;
        let created = device(&fixture, "hash-a", Duration::hours(1));
        fixture.devices.create(&created).await.expect("create");

        let found = fixture
            .devices
            .find_by_token_hash("hash-a")
            .await
            .expect("find")
            .expect("present")
            .in_realm(&fixture.scope)
            .expect("same realm");
        assert_eq!(found.get().id, created.id);
        assert!(
            fixture
                .devices
                .find_by_token_hash("other")
                .await
                .expect("find")
                .is_none()
        );

        let later = Utc::now() + Duration::days(2);
        fixture
            .devices
            .rotate_token(&found, "hash-b", later)
            .await
            .expect("rotate");
        assert!(
            fixture
                .devices
                .find_by_token_hash("hash-a")
                .await
                .expect("find")
                .is_none(),
            "the previous token no longer resolves"
        );
        let rotated = fixture
            .devices
            .find_by_token_hash("hash-b")
            .await
            .expect("find")
            .expect("present")
            .in_realm(&fixture.scope)
            .expect("same realm");
        assert_eq!(rotated.get().id, created.id);
        assert!((rotated.get().expires_at - later).num_milliseconds().abs() < 5);

        assert!(matches!(
            fixture.devices.rotate_token(&found, "hash-c", later).await,
            Err(DeviceSessionError::NotFound)
        ));

        fixture
            .devices
            .rotate_token(&rotated, "hash-d", Utc::now() + Duration::hours(2))
            .await
            .expect("rotate with an earlier expiry");
        let kept = fixture
            .devices
            .find_by_token_hash("hash-d")
            .await
            .expect("find")
            .expect("present")
            .across_realms();
        assert!((kept.expires_at - later).num_milliseconds().abs() < 5);
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn expired_devices_are_purged_and_detach_their_sessions() {
        let fixture = setup().await;
        let live = device(&fixture, "live", Duration::hours(1));
        let stale = device(&fixture, "stale", -Duration::hours(1));
        fixture.devices.create(&live).await.expect("create live");
        fixture.devices.create(&stale).await.expect("create stale");

        let attached = session(&fixture).await;
        fixture
            .sessions
            .attach_device(&attached, stale.id)
            .await
            .expect("attach");

        let before_the_cutoff = fixture
            .devices
            .delete_expired(Utc::now() - Duration::days(1), 10)
            .await
            .expect("purge before the cutoff");
        assert_eq!(before_the_cutoff, 0);

        let purged = fixture
            .devices
            .delete_expired(Utc::now(), 10)
            .await
            .expect("purge");
        assert_eq!(purged, 1);
        assert!(
            fixture
                .devices
                .find_by_token_hash("live")
                .await
                .expect("find")
                .is_some()
        );

        let orphan = fixture
            .sessions
            .find_by_id(attached.get().id)
            .await
            .expect("find")
            .expect("the session row outlives its device")
            .across_realms();
        assert_eq!(orphan.device_session_id, None);
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn sessions_attach_to_and_detach_from_a_device() {
        let fixture = setup().await;
        let device = device(&fixture, "hash-b", Duration::hours(1));
        fixture.devices.create(&device).await.expect("create");

        let first = session(&fixture).await;
        let second = session(&fixture).await;
        let realm_id = Uuid::from(fixture.scope.id());

        fixture
            .sessions
            .attach_device(&first, device.id)
            .await
            .expect("attach");

        let on_device = fixture
            .sessions
            .find_resumable_by_device(device.id, realm_id, None, 10)
            .await
            .expect("list");
        assert!(on_device.is_empty());

        sqlx::query("UPDATE user_sessions SET sso_token_hash = 'live' WHERE id = $1")
            .bind(first.get().id)
            .execute(&fixture.pool)
            .await
            .expect("hash");
        let on_device = fixture
            .sessions
            .find_resumable_by_device(device.id, realm_id, None, 10)
            .await
            .expect("list");
        assert_eq!(
            on_device.iter().map(|s| s.id).collect::<Vec<_>>(),
            vec![first.get().id]
        );
        assert!(
            fixture
                .sessions
                .find_resumable_by_device(device.id, Uuid::new_v4(), None, 10)
                .await
                .expect("list")
                .is_empty()
        );

        fixture
            .sessions
            .detach_device(&first)
            .await
            .expect("detach");
        assert!(
            fixture
                .sessions
                .find_resumable_by_device(device.id, realm_id, None, 10)
                .await
                .expect("list")
                .is_empty()
        );
        assert_eq!(second.get().device_session_id, None);

        let vanished = UserSession::new(
            fixture.user_id,
            realm_id,
            None,
            None,
            Duration::hours(1),
            None,
        );
        let vanished = Unscoped::new(vanished)
            .in_realm(&fixture.scope)
            .expect("same realm");
        assert!(
            fixture
                .sessions
                .attach_device(&vanished, device.id)
                .await
                .is_err()
        );
        fixture.pool.close().await;
    }

    async fn user_in_realm(fixture: &Fixture, name: &str) -> Uuid {
        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO users (id, realm_id, username) VALUES ($1, $2, $3)")
            .bind(id)
            .bind(Uuid::from(fixture.scope.id()))
            .bind(name)
            .execute(&fixture.pool)
            .await
            .expect("insert user");
        id
    }

    async fn attached_session(
        fixture: &Fixture,
        device_id: Uuid,
        user_id: Uuid,
        hash: Option<&str>,
        seen_minutes_ago: Option<i64>,
        expires_in: Duration,
    ) -> Uuid {
        let session = UserSession::new(
            user_id,
            Uuid::from(fixture.scope.id()),
            None,
            None,
            expires_in,
            None,
        );
        fixture
            .sessions
            .create(&session)
            .await
            .expect("create session");
        sqlx::query(
            "UPDATE user_sessions SET device_session_id = $2, sso_token_hash = $3, \
             last_seen_at = NOW() - make_interval(mins => $4::int) WHERE id = $1",
        )
        .bind(session.id)
        .bind(device_id)
        .bind(hash)
        .bind(seen_minutes_ago.map(|m| m as i32))
        .execute(&fixture.pool)
        .await
        .expect("attach");
        if seen_minutes_ago.is_none() {
            sqlx::query("UPDATE user_sessions SET last_seen_at = NULL WHERE id = $1")
                .bind(session.id)
                .execute(&fixture.pool)
                .await
                .expect("clear last seen");
        }
        session.id
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn the_resumable_listing_keeps_one_live_session_per_user_most_recent_first() {
        let fixture = setup().await;
        let realm_id = Uuid::from(fixture.scope.id());
        let device = device(&fixture, "listing", Duration::hours(1));
        fixture.devices.create(&device).await.expect("create");
        let bob = user_in_realm(&fixture, "bob").await;
        let carol = user_in_realm(&fixture, "carol").await;
        let hour = Duration::hours(1);

        let alice_old = attached_session(
            &fixture,
            device.id,
            fixture.user_id,
            Some("a-old"),
            Some(30),
            hour,
        )
        .await;
        let alice_new = attached_session(
            &fixture,
            device.id,
            fixture.user_id,
            Some("a-new"),
            Some(2),
            hour,
        )
        .await;
        attached_session(
            &fixture,
            device.id,
            fixture.user_id,
            Some("a-never"),
            None,
            hour,
        )
        .await;
        let bob_only = attached_session(&fixture, device.id, bob, Some("b"), Some(10), hour).await;
        attached_session(&fixture, device.id, carol, None, Some(1), hour).await;
        attached_session(
            &fixture,
            device.id,
            carol,
            Some("c-expired"),
            Some(1),
            -hour,
        )
        .await;

        let listed = fixture
            .sessions
            .find_resumable_by_device(device.id, realm_id, None, 10)
            .await
            .expect("list");
        assert_eq!(
            listed.iter().map(|s| s.id).collect::<Vec<_>>(),
            vec![alice_new, bob_only]
        );

        let active = fixture
            .sessions
            .find_resumable_by_device(device.id, realm_id, Some("a-old"), 10)
            .await
            .expect("list");
        assert_eq!(
            active.iter().map(|s| s.id).collect::<Vec<_>>(),
            vec![alice_old, bob_only]
        );

        let capped = fixture
            .sessions
            .find_resumable_by_device(device.id, realm_id, None, 1)
            .await
            .expect("list");
        assert_eq!(
            capped.iter().map(|s| s.id).collect::<Vec<_>>(),
            vec![alice_new]
        );

        assert!(
            fixture
                .sessions
                .find_resumable_by_device(device.id, Uuid::new_v4(), None, 10)
                .await
                .expect("list")
                .is_empty()
        );
        fixture.pool.close().await;
    }

    async fn ids(
        fixture: &Fixture,
        device_id: Uuid,
        active: Option<&str>,
        limit: u64,
    ) -> Vec<Uuid> {
        fixture
            .sessions
            .find_resumable_by_device(device_id, Uuid::from(fixture.scope.id()), active, limit)
            .await
            .expect("list")
            .iter()
            .map(|session| session.id)
            .collect()
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn the_cap_of_the_resumable_listing_keeps_the_active_session() {
        let fixture = setup().await;
        let device = device(&fixture, "active-and-cap", Duration::hours(1));
        fixture.devices.create(&device).await.expect("create");
        let bob = user_in_realm(&fixture, "bob").await;
        let carol = user_in_realm(&fixture, "carol").await;
        let hour = Duration::hours(1);

        let alice = attached_session(
            &fixture,
            device.id,
            fixture.user_id,
            Some("a"),
            Some(1),
            hour,
        )
        .await;
        attached_session(&fixture, device.id, bob, Some("b"), Some(2), hour).await;
        let signed_in = attached_session(&fixture, device.id, carol, Some("c"), None, hour).await;

        assert_eq!(
            ids(&fixture, device.id, Some("c"), 2).await,
            vec![signed_in, alice]
        );
        fixture.pool.close().await;
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn sessions_never_seen_again_are_listed_newest_first() {
        let fixture = setup().await;
        let device = device(&fixture, "never-seen", Duration::hours(1));
        fixture.devices.create(&device).await.expect("create");
        let bob = user_in_realm(&fixture, "bob").await;
        let carol = user_in_realm(&fixture, "carol").await;
        let hour = Duration::hours(1);

        let oldest =
            attached_session(&fixture, device.id, fixture.user_id, Some("a"), None, hour).await;
        let middle = attached_session(&fixture, device.id, bob, Some("b"), None, hour).await;
        let newest = attached_session(&fixture, device.id, carol, Some("c"), None, hour).await;
        for (id, minutes_ago) in [(oldest, 30), (middle, 20), (newest, 10)] {
            sqlx::query(
                "UPDATE user_sessions SET created_at = NOW() - make_interval(mins => $2::int) WHERE id = $1",
            )
            .bind(id)
            .bind(minutes_ago)
            .execute(&fixture.pool)
            .await
            .expect("date the session");
        }

        assert_eq!(
            ids(&fixture, device.id, None, 10).await,
            vec![newest, middle, oldest]
        );
        assert_eq!(
            ids(&fixture, device.id, None, 2).await,
            vec![newest, middle]
        );
        fixture.pool.close().await;
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_disabled_account_takes_no_place_under_the_cap() {
        let fixture = setup().await;
        let device = device(&fixture, "disabled", Duration::hours(1));
        fixture.devices.create(&device).await.expect("create");
        let bob = user_in_realm(&fixture, "bob").await;
        let hour = Duration::hours(1);

        let alice = attached_session(
            &fixture,
            device.id,
            fixture.user_id,
            Some("a"),
            Some(30),
            hour,
        )
        .await;
        attached_session(&fixture, device.id, bob, Some("b"), Some(1), hour).await;
        sqlx::query("UPDATE users SET enabled = FALSE WHERE id = $1")
            .bind(bob)
            .execute(&fixture.pool)
            .await
            .expect("disable bob");

        assert_eq!(ids(&fixture, device.id, None, 1).await, vec![alice]);
        fixture.pool.close().await;
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_purge_deletes_at_most_the_limit_of_devices_expired_before_the_cutoff() {
        let fixture = setup().await;
        for hash in ["s1", "s2", "s3"] {
            fixture
                .devices
                .create(&device(&fixture, hash, -Duration::hours(2)))
                .await
                .expect("create stale");
        }
        fixture
            .devices
            .create(&device(&fixture, "live", Duration::hours(1)))
            .await
            .expect("create live");

        let first = fixture
            .devices
            .delete_expired(Utc::now(), 2)
            .await
            .expect("purge");
        let second = fixture
            .devices
            .delete_expired(Utc::now(), 2)
            .await
            .expect("purge");

        assert_eq!((first, second), (2, 1));
        assert!(
            fixture
                .devices
                .find_by_token_hash("live")
                .await
                .expect("find")
                .is_some()
        );
        fixture.pool.close().await;
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn rotation_and_detach_apply_only_while_the_session_is_unchanged() {
        let fixture = setup().await;
        let device = device(&fixture, "hash-c", Duration::hours(1));
        fixture.devices.create(&device).await.expect("create");

        let mut hashed = UserSession::new(
            fixture.user_id,
            Uuid::from(fixture.scope.id()),
            None,
            None,
            Duration::hours(1),
            None,
        );
        hashed.sso_token_hash = Some("old".to_owned());
        fixture.sessions.create(&hashed).await.expect("create");
        let scoped = Unscoped::new(hashed.clone())
            .in_realm(&fixture.scope)
            .expect("same realm");
        fixture
            .sessions
            .attach_device(&scoped, device.id)
            .await
            .expect("attach");

        assert!(
            fixture
                .sessions
                .rotate_sso_token_hash(&scoped, "stale", device.id, "new")
                .await
                .is_err()
        );
        assert!(
            fixture
                .sessions
                .rotate_sso_token_hash(&scoped, "old", Uuid::new_v4(), "new")
                .await
                .is_err()
        );
        fixture
            .sessions
            .rotate_sso_token_hash(&scoped, "old", device.id, "new")
            .await
            .expect("rotate");

        let stored = fixture
            .sessions
            .find_by_id(hashed.id)
            .await
            .expect("find")
            .expect("present")
            .across_realms();
        assert_eq!(stored.sso_token_hash.as_deref(), Some("new"));
        assert_eq!(stored.expires_at.timestamp(), hashed.expires_at.timestamp());
        assert_eq!(
            stored.authenticated_at.timestamp(),
            hashed.authenticated_at.timestamp()
        );

        assert!(
            fixture
                .sessions
                .detach_from_device(&scoped, Uuid::new_v4())
                .await
                .is_err()
        );
        fixture
            .sessions
            .detach_from_device(&scoped, device.id)
            .await
            .expect("detach");
        let detached = fixture
            .sessions
            .find_by_id(hashed.id)
            .await
            .expect("find")
            .expect("the row is kept")
            .across_realms();
        assert_eq!(detached.sso_token_hash, None);
        assert_eq!(detached.device_session_id, None);
        assert!(
            fixture
                .sessions
                .detach_from_device(&scoped, device.id)
                .await
                .is_err()
        );
    }
}
