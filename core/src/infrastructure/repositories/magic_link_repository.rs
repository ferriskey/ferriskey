use chrono::{DateTime, TimeZone, Utc};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, DatabaseConnection, EntityTrait,
    PaginatorTrait, QueryFilter, sea_query::Expr,
};
use tracing::error;
use uuid::Uuid;

use crate::{
    domain::{
        common::{entities::app_errors::CoreError, generate_uuid_v7},
        crypto::HashResult,
        trident::{entities::MagicLink, ports::MagicLinkRepository},
    },
    entity::magic_links::{
        ActiveModel as MagicLinkActiveModel, Column as MagicLinkColumn, Entity as MagicLinkEntity,
        Model as MagicLinkModel,
    },
};

#[derive(Debug, Clone)]
pub struct PostgresMagicLinkRepository {
    pub db: DatabaseConnection,
}

impl PostgresMagicLinkRepository {
    pub fn new(db: DatabaseConnection) -> Self {
        Self { db }
    }
}

impl From<MagicLinkModel> for MagicLink {
    fn from(model: MagicLinkModel) -> Self {
        let created_at = Utc.from_utc_datetime(&model.created_at);
        let expires_at = Utc.from_utc_datetime(&model.expires_at);

        MagicLink {
            id: model.id,
            user_id: model.user_id,
            realm_id: model.realm_id,
            magic_token_id: model.token_id,
            magic_token_hash: model.token,
            created_at,
            expires_at,
            auth_session_code: model.auth_session_code,
        }
    }
}

impl MagicLinkRepository for PostgresMagicLinkRepository {
    async fn create_magic_link(
        &self,
        user_id: Uuid,
        realm_id: Uuid,
        token_id: Uuid,
        magic_token_hash: &HashResult,
        expires_at: DateTime<Utc>,
        auth_session_code: Option<Uuid>,
    ) -> Result<(), CoreError> {
        // Extract token
        let magic_token_hash = &magic_token_hash.hash;
        if magic_token_hash.is_empty() {
            return Err(CoreError::InvalidMagicLink);
        }

        let active_model: MagicLinkActiveModel = MagicLinkActiveModel {
            id: Set(generate_uuid_v7()),
            user_id: Set(user_id),
            realm_id: Set(realm_id),
            token_id: Set(token_id),
            token: Set(magic_token_hash.to_string()),
            created_at: Set(Utc::now().naive_utc()),
            expires_at: Set(expires_at.naive_utc()),
            auth_session_code: Set(auth_session_code),
        };

        active_model.insert(&self.db).await.map_err(|e| {
            error!("Failed to create magic link: {}", e);
            CoreError::InternalServerError
        })?;

        Ok(())
    }

    async fn get_by_token_id(&self, token_id: Uuid) -> Result<Option<MagicLink>, CoreError> {
        if token_id.is_nil() {
            return Err(CoreError::InvalidMagicLink);
        }

        let magic_link = MagicLinkEntity::find()
            .filter(MagicLinkColumn::TokenId.eq(token_id))
            .one(&self.db)
            .await
            .map_err(|e| {
                error!("Failed to get magic link by token_id: {}", e);
                CoreError::InternalServerError
            })?;

        Ok(magic_link.map(|ml| ml.into()))
    }

    async fn delete_by_token_id(&self, token_id: Uuid) -> Result<(), CoreError> {
        if token_id.is_nil() {
            return Err(CoreError::InvalidMagicLink);
        }

        MagicLinkEntity::delete_many()
            .filter(MagicLinkColumn::TokenId.eq(token_id))
            .exec(&self.db)
            .await
            .map_err(|e| {
                error!("Failed to delete magic link by token_id: {}", e);
                CoreError::InternalServerError
            })?;

        Ok(())
    }

    async fn replace_token_hash(
        &self,
        token_id: Uuid,
        user_id: Uuid,
        realm_id: Uuid,
        magic_token_hash: &HashResult,
    ) -> Result<bool, CoreError> {
        if magic_token_hash.hash.is_empty() {
            return Err(CoreError::InvalidMagicLink);
        }

        let result = MagicLinkEntity::update_many()
            .col_expr(
                MagicLinkColumn::Token,
                Expr::value(magic_token_hash.hash.as_str()),
            )
            .filter(MagicLinkColumn::TokenId.eq(token_id))
            .filter(MagicLinkColumn::UserId.eq(user_id))
            .filter(MagicLinkColumn::RealmId.eq(realm_id))
            .exec(&self.db)
            .await
            .map_err(|e| {
                error!("Failed to replace the hash of a magic link: {}", e);
                CoreError::InternalServerError
            })?;

        Ok(result.rows_affected > 0)
    }

    async fn count_active_by_user_id(&self, user_id: Uuid) -> Result<i64, CoreError> {
        let count = MagicLinkEntity::find()
            .filter(MagicLinkColumn::UserId.eq(user_id))
            .filter(MagicLinkColumn::ExpiresAt.gt(Utc::now().naive_utc()))
            .count(&self.db)
            .await
            .map_err(|e| {
                error!("Failed to count active magic links: {}", e);
                CoreError::InternalServerError
            })?;

        i64::try_from(count).map_err(|_| CoreError::InternalServerError)
    }

    async fn delete_expired(&self, before: DateTime<Utc>, limit: u64) -> Result<u64, CoreError> {
        let oldest = sea_orm::sea_query::Query::select()
            .column(MagicLinkColumn::Id)
            .from(MagicLinkEntity)
            .and_where(MagicLinkColumn::ExpiresAt.lt(before.naive_utc()))
            .limit(limit)
            .to_owned();
        let result = MagicLinkEntity::delete_many()
            .filter(MagicLinkColumn::Id.in_subquery(oldest))
            .exec(&self.db)
            .await
            .map_err(|e| {
                error!("Failed to delete expired magic links: {}", e);
                CoreError::InternalServerError
            })?;

        Ok(result.rows_affected)
    }
}

#[cfg(test)]
mod tests {
    use chrono::Duration;
    use sea_orm::Database as SeaOrmDatabase;
    use sqlx::Executor as _;

    use super::*;

    async fn setup() -> (sea_orm::DatabaseConnection, sqlx::PgPool) {
        let base_url = std::env::var("DATABASE_URL").unwrap_or_else(|_| {
            "postgres://ferriskey:ferriskey@localhost:5432/ferriskey".to_string()
        });
        let schema = format!("magic_link_test_{}", Uuid::new_v4().simple());

        let admin_pool = sqlx::PgPool::connect(&base_url)
            .await
            .expect("connect admin pool");
        admin_pool
            .execute(sqlx::query(&format!(r#"CREATE SCHEMA "{}""#, schema)))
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

        (db, pool)
    }

    async fn insert_user(pool: &sqlx::PgPool) -> (Uuid, Uuid) {
        let realm_id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO realms (id, name, created_at, updated_at) VALUES ($1, $2, NOW(), NOW())",
        )
        .bind(realm_id)
        .bind(format!("realm-{}", realm_id.simple()))
        .execute(pool)
        .await
        .expect("insert realm");
        let user_id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO users (id, realm_id, username, email_verified, enabled, created_at, updated_at) \
             VALUES ($1, $2, $3, TRUE, TRUE, NOW(), NOW())",
        )
        .bind(user_id)
        .bind(realm_id)
        .bind(format!("user-{}", user_id.simple()))
        .execute(pool)
        .await
        .expect("insert user");
        (realm_id, user_id)
    }

    async fn store(
        repository: &PostgresMagicLinkRepository,
        realm_id: Uuid,
        user_id: Uuid,
        expires_at: DateTime<Utc>,
    ) -> Uuid {
        let token_id = Uuid::new_v4();
        let hash = HashResult::new(
            format!("hash-{}", Uuid::new_v4().simple()),
            "salt".to_string(),
            1,
            "argon2".to_string(),
        );
        repository
            .create_magic_link(user_id, realm_id, token_id, &hash, expires_at, None)
            .await
            .expect("create magic link");
        token_id
    }

    async fn present(repository: &PostgresMagicLinkRepository, token_id: Uuid) -> bool {
        repository
            .get_by_token_id(token_id)
            .await
            .expect("read")
            .is_some()
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn delete_expired_removes_only_the_links_expired_before_the_cutoff() {
        let (db, pool) = setup().await;
        let (realm_id, user_id) = insert_user(&pool).await;
        let repository = PostgresMagicLinkRepository::new(db);
        let now = Utc::now();
        let stale = store(&repository, realm_id, user_id, now - Duration::days(10)).await;
        let also_stale = store(&repository, realm_id, user_id, now - Duration::days(9)).await;
        let recent = store(&repository, realm_id, user_id, now - Duration::hours(1)).await;
        let live = store(&repository, realm_id, user_id, now + Duration::hours(1)).await;

        let deleted = repository
            .delete_expired(now - Duration::days(7), 10)
            .await
            .expect("delete");

        assert_eq!(deleted, 2);
        assert!(!present(&repository, stale).await);
        assert!(!present(&repository, also_stale).await);
        assert!(present(&repository, recent).await);
        assert!(present(&repository, live).await);
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn count_active_counts_the_unexpired_links_of_that_user_only() {
        let (db, pool) = setup().await;
        let (realm_id, user_id) = insert_user(&pool).await;
        let (other_realm, other_user) = insert_user(&pool).await;
        let repository = PostgresMagicLinkRepository::new(db);
        let now = Utc::now();
        store(&repository, realm_id, user_id, now + Duration::minutes(5)).await;
        store(&repository, realm_id, user_id, now + Duration::minutes(10)).await;
        store(&repository, realm_id, user_id, now - Duration::minutes(1)).await;
        store(
            &repository,
            other_realm,
            other_user,
            now + Duration::minutes(5),
        )
        .await;

        let active = repository
            .count_active_by_user_id(user_id)
            .await
            .expect("count");

        assert_eq!(active, 2);
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn delete_expired_deletes_at_most_the_limit() {
        let (db, pool) = setup().await;
        let (realm_id, user_id) = insert_user(&pool).await;
        let repository = PostgresMagicLinkRepository::new(db);
        let now = Utc::now();
        for days in 8..11 {
            store(&repository, realm_id, user_id, now - Duration::days(days)).await;
        }

        let deleted = repository
            .delete_expired(now - Duration::days(7), 2)
            .await
            .expect("delete");

        assert_eq!(deleted, 2);
        let remaining: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM magic_links")
            .fetch_one(&pool)
            .await
            .expect("count");
        assert_eq!(remaining, 1);
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn replace_token_hash_replaces_the_hash_of_that_token_only() {
        let (db, pool) = setup().await;
        let (realm_id, user_id) = insert_user(&pool).await;
        let repository = PostgresMagicLinkRepository::new(db);
        let expires_at = Utc::now() + Duration::hours(1);
        let target = store(&repository, realm_id, user_id, expires_at).await;
        let other = store(&repository, realm_id, user_id, expires_at).await;
        let untouched = repository
            .get_by_token_id(other)
            .await
            .expect("read")
            .expect("other link")
            .magic_token_hash;
        let fresh = HashResult::new(
            "fresh-hash".to_string(),
            "salt".to_string(),
            1,
            "argon2".to_string(),
        );

        let replaced = repository
            .replace_token_hash(target, user_id, realm_id, &fresh)
            .await
            .expect("replace");

        assert!(replaced);
        let after = repository
            .get_by_token_id(target)
            .await
            .expect("read")
            .expect("target link");
        assert_eq!(after.magic_token_hash, "fresh-hash");
        assert_eq!(after.user_id, user_id);
        assert_eq!(after.magic_token_id, target);
        let other_after = repository
            .get_by_token_id(other)
            .await
            .expect("read")
            .expect("other link");
        assert_eq!(other_after.magic_token_hash, untouched);
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn replace_token_hash_reports_an_unknown_token() {
        let (db, _pool) = setup().await;
        let repository = PostgresMagicLinkRepository::new(db);
        let fresh = HashResult::new(
            "fresh-hash".to_string(),
            "salt".to_string(),
            1,
            "argon2".to_string(),
        );

        let replaced = repository
            .replace_token_hash(Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4(), &fresh)
            .await
            .expect("replace");

        assert!(!replaced);
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn replace_token_hash_refuses_another_owner() {
        let (db, pool) = setup().await;
        let (realm_id, user_id) = insert_user(&pool).await;
        let (other_realm_id, other_user_id) = insert_user(&pool).await;
        let repository = PostgresMagicLinkRepository::new(db);
        let target = store(
            &repository,
            realm_id,
            user_id,
            Utc::now() + Duration::hours(1),
        )
        .await;
        let before = repository
            .get_by_token_id(target)
            .await
            .expect("read")
            .expect("link")
            .magic_token_hash;
        let fresh = HashResult::new(
            "fresh-hash".to_string(),
            "salt".to_string(),
            1,
            "argon2".to_string(),
        );

        for (owner, realm) in [(other_user_id, realm_id), (user_id, other_realm_id)] {
            let replaced = repository
                .replace_token_hash(target, owner, realm, &fresh)
                .await
                .expect("replace");

            assert!(!replaced);
        }
        let after = repository
            .get_by_token_id(target)
            .await
            .expect("read")
            .expect("link")
            .magic_token_hash;
        assert_eq!(after, before);
    }
}
