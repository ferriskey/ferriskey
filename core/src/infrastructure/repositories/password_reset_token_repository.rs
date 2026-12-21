use chrono::{DateTime, Utc};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter,
};
use tracing::error;
use uuid::Uuid;

use crate::{
    domain::{
        common::entities::app_errors::CoreError,
        trident::{entities::PasswordResetToken, ports::PasswordResetTokenRepository},
    },
    entity::password_reset_tokens::{
        ActiveModel as PrtActiveModel, Column as PrtColumn, Entity as PrtEntity, Model as PrtModel,
    },
};

#[derive(Debug, Clone)]
pub struct PostgresPasswordResetTokenRepository {
    pub db: DatabaseConnection,
}

impl PostgresPasswordResetTokenRepository {
    pub fn new(db: DatabaseConnection) -> Self {
        Self { db }
    }
}

impl From<PrtModel> for PasswordResetToken {
    fn from(model: PrtModel) -> Self {
        let created_at: DateTime<Utc> = model.created_at.into();
        let expires_at: DateTime<Utc> = model.expires_at.into();

        PasswordResetToken {
            id: model.id,
            user_id: model.user_id,
            realm_id: model.realm_id,
            token_id: model.token_id,
            token_hash: model.token_hash,
            created_at,
            expires_at,
            auth_session_code: model.auth_session_code,
        }
    }
}

impl PasswordResetTokenRepository for PostgresPasswordResetTokenRepository {
    async fn create(&self, token: &PasswordResetToken) -> Result<(), CoreError> {
        let active_model = PrtActiveModel {
            id: Set(token.id),
            user_id: Set(token.user_id),
            realm_id: Set(token.realm_id),
            token_id: Set(token.token_id),
            token_hash: Set(token.token_hash.clone()),
            created_at: Set(token.created_at.fixed_offset()),
            expires_at: Set(token.expires_at.fixed_offset()),
            auth_session_code: Set(token.auth_session_code),
        };

        active_model.insert(&self.db).await.map_err(|e| {
            error!("Failed to create password reset token: {}", e);
            CoreError::InternalServerError
        })?;

        Ok(())
    }

    async fn get_by_token_id(
        &self,
        token_id: Uuid,
    ) -> Result<Option<PasswordResetToken>, CoreError> {
        let result = PrtEntity::find()
            .filter(PrtColumn::TokenId.eq(token_id))
            .one(&self.db)
            .await
            .map_err(|e| {
                error!("Failed to get password reset token by token_id: {}", e);
                CoreError::InternalServerError
            })?;

        Ok(result.map(PasswordResetToken::from))
    }

    async fn delete_by_token_id(&self, token_id: Uuid) -> Result<(), CoreError> {
        PrtEntity::delete_many()
            .filter(PrtColumn::TokenId.eq(token_id))
            .exec(&self.db)
            .await
            .map_err(|e| {
                error!("Failed to delete password reset token by token_id: {}", e);
                CoreError::InternalServerError
            })?;

        Ok(())
    }

    async fn delete_all_by_user_id(&self, user_id: Uuid) -> Result<(), CoreError> {
        PrtEntity::delete_many()
            .filter(PrtColumn::UserId.eq(user_id))
            .exec(&self.db)
            .await
            .map_err(|e| {
                error!("Failed to delete password reset tokens by user_id: {}", e);
                CoreError::InternalServerError
            })?;

        Ok(())
    }

    async fn count_active_by_user_id(&self, user_id: Uuid) -> Result<i64, CoreError> {
        use sea_orm::PaginatorTrait;

        let now = Utc::now().fixed_offset();
        let count = PrtEntity::find()
            .filter(PrtColumn::UserId.eq(user_id))
            .filter(PrtColumn::ExpiresAt.gt(now))
            .count(&self.db)
            .await
            .map_err(|e| {
                error!("Failed to count active password reset tokens: {}", e);
                CoreError::InternalServerError
            })?;

        Ok(count as i64)
    }

    async fn delete_expired(&self, before: DateTime<Utc>, limit: u64) -> Result<u64, CoreError> {
        let oldest = sea_orm::sea_query::Query::select()
            .column(PrtColumn::Id)
            .from(PrtEntity)
            .and_where(PrtColumn::ExpiresAt.lt(before.fixed_offset()))
            .limit(limit)
            .to_owned();
        let result = PrtEntity::delete_many()
            .filter(PrtColumn::Id.in_subquery(oldest))
            .exec(&self.db)
            .await
            .map_err(|e| {
                error!("Failed to delete expired password reset tokens: {}", e);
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
        let schema = format!("password_reset_test_{}", Uuid::new_v4().simple());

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
        repository: &PostgresPasswordResetTokenRepository,
        realm_id: Uuid,
        user_id: Uuid,
        expires_at: DateTime<Utc>,
    ) -> Uuid {
        let token_id = Uuid::new_v4();
        repository
            .create(&PasswordResetToken {
                id: Uuid::new_v4(),
                user_id,
                realm_id,
                token_id,
                token_hash: "hash".to_string(),
                created_at: Utc::now(),
                expires_at,
                auth_session_code: None,
            })
            .await
            .expect("create token");
        token_id
    }

    async fn present(repository: &PostgresPasswordResetTokenRepository, token_id: Uuid) -> bool {
        repository
            .get_by_token_id(token_id)
            .await
            .expect("read")
            .is_some()
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn delete_expired_removes_only_the_tokens_expired_before_the_cutoff() {
        let (db, pool) = setup().await;
        let (realm_id, user_id) = insert_user(&pool).await;
        let repository = PostgresPasswordResetTokenRepository::new(db);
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
    async fn delete_expired_deletes_at_most_the_limit() {
        let (db, pool) = setup().await;
        let (realm_id, user_id) = insert_user(&pool).await;
        let repository = PostgresPasswordResetTokenRepository::new(db);
        let now = Utc::now();
        for days in 8..11 {
            store(&repository, realm_id, user_id, now - Duration::days(days)).await;
        }

        let deleted = repository
            .delete_expired(now - Duration::days(7), 2)
            .await
            .expect("delete");

        assert_eq!(deleted, 2);
        let remaining: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM password_reset_tokens")
            .fetch_one(&pool)
            .await
            .expect("count");
        assert_eq!(remaining, 1);
    }
}
