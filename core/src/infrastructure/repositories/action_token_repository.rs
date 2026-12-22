use chrono::{DateTime, Utc};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, DatabaseBackend,
    DatabaseConnection, EntityTrait, QueryFilter, Statement, sea_query::Expr,
};
use tracing::error;
use uuid::Uuid;

use crate::{
    domain::{
        authentication::entities::WebAuthnChallenge,
        common::entities::app_errors::CoreError,
        trident::{entities::ActionToken, ports::ActionTokenRepository},
        user::entities::RequiredAction,
    },
    entity::action_tokens::{
        ActiveModel as ActionTokenActiveModel, Column as ActionTokenColumn,
        Entity as ActionTokenEntity, Model as ActionTokenModel,
    },
};

#[derive(Debug, Clone)]
pub struct PostgresActionTokenRepository {
    pub db: DatabaseConnection,
}

impl PostgresActionTokenRepository {
    pub fn new(db: DatabaseConnection) -> Self {
        Self { db }
    }
}

impl TryFrom<ActionTokenModel> for ActionToken {
    type Error = CoreError;

    fn try_from(model: ActionTokenModel) -> Result<Self, Self::Error> {
        let actions: Vec<RequiredAction> = serde_json::from_value(model.actions).map_err(|e| {
            error!("Failed to deserialize action_tokens.actions: {}", e);
            CoreError::InternalServerError
        })?;
        let remaining_actions: Vec<RequiredAction> =
            serde_json::from_value(model.remaining_actions).map_err(|e| {
                error!(
                    "Failed to deserialize action_tokens.remaining_actions: {}",
                    e
                );
                CoreError::InternalServerError
            })?;
        let webauthn_challenge: Option<WebAuthnChallenge> = model
            .webauthn_challenge
            .map(serde_json::from_value)
            .transpose()
            .map_err(|e| {
                error!(
                    "Failed to deserialize action_tokens.webauthn_challenge: {}",
                    e
                );
                CoreError::InternalServerError
            })?;

        Ok(ActionToken {
            id: model.id,
            user_id: model.user_id,
            realm_id: model.realm_id,
            email: model.email,
            token_id: model.token_id,
            token_hash: model.token_hash,
            actions,
            remaining_actions,
            client_id: model.client_id,
            redirect_uri: model.redirect_uri,
            execution_token_hash: model.execution_token_hash,
            webauthn_challenge,
            webauthn_challenge_issued_at: model.webauthn_challenge_issued_at.map(Into::into),
            created_at: model.created_at.into(),
            expires_at: model.expires_at.into(),
            consumed_at: model.consumed_at.map(Into::into),
            completed_at: model.completed_at.map(Into::into),
        })
    }
}

impl ActionTokenRepository for PostgresActionTokenRepository {
    async fn create(&self, token: &ActionToken) -> Result<(), CoreError> {
        let actions = serde_json::to_value(&token.actions).map_err(|e| {
            error!("Failed to serialize action_tokens.actions: {}", e);
            CoreError::InternalServerError
        })?;
        let remaining_actions = serde_json::to_value(&token.remaining_actions).map_err(|e| {
            error!("Failed to serialize action_tokens.remaining_actions: {}", e);
            CoreError::InternalServerError
        })?;
        let webauthn_challenge = token
            .webauthn_challenge
            .as_ref()
            .map(serde_json::to_value)
            .transpose()
            .map_err(|e| {
                error!(
                    "Failed to serialize action_tokens.webauthn_challenge: {}",
                    e
                );
                CoreError::InternalServerError
            })?;

        let active_model = ActionTokenActiveModel {
            id: Set(token.id),
            user_id: Set(token.user_id),
            realm_id: Set(token.realm_id),
            email: Set(token.email.clone()),
            token_id: Set(token.token_id),
            token_hash: Set(token.token_hash.clone()),
            actions: Set(actions),
            remaining_actions: Set(remaining_actions),
            client_id: Set(token.client_id),
            redirect_uri: Set(token.redirect_uri.clone()),
            execution_token_hash: Set(token.execution_token_hash.clone()),
            webauthn_challenge: Set(webauthn_challenge),
            webauthn_challenge_issued_at: Set(token
                .webauthn_challenge_issued_at
                .map(|dt| dt.fixed_offset())),
            created_at: Set(token.created_at.fixed_offset()),
            expires_at: Set(token.expires_at.fixed_offset()),
            consumed_at: Set(token.consumed_at.map(|dt| dt.fixed_offset())),
            completed_at: Set(token.completed_at.map(|dt| dt.fixed_offset())),
        };

        active_model.insert(&self.db).await.map_err(|e| {
            error!("Failed to create action token: {}", e);
            CoreError::InternalServerError
        })?;

        Ok(())
    }

    async fn get_by_token_id(&self, token_id: Uuid) -> Result<Option<ActionToken>, CoreError> {
        let result = ActionTokenEntity::find()
            .filter(ActionTokenColumn::TokenId.eq(token_id))
            .one(&self.db)
            .await
            .map_err(|e| {
                error!("Failed to get action token by token_id: {}", e);
                CoreError::InternalServerError
            })?;

        result.map(ActionToken::try_from).transpose()
    }

    async fn delete_by_token_id(&self, token_id: Uuid) -> Result<(), CoreError> {
        ActionTokenEntity::delete_many()
            .filter(ActionTokenColumn::TokenId.eq(token_id))
            .exec(&self.db)
            .await
            .map_err(|e| {
                error!("Failed to delete action token by token_id: {}", e);
                CoreError::InternalServerError
            })?;

        Ok(())
    }

    async fn delete_all_by_user_id(&self, user_id: Uuid) -> Result<(), CoreError> {
        ActionTokenEntity::delete_many()
            .filter(ActionTokenColumn::UserId.eq(user_id))
            .exec(&self.db)
            .await
            .map_err(|e| {
                error!("Failed to delete action tokens by user_id: {}", e);
                CoreError::InternalServerError
            })?;

        Ok(())
    }

    async fn consume_link(
        &self,
        token_id: Uuid,
        consumed_at: DateTime<Utc>,
        remaining_actions: &[RequiredAction],
        execution_token_hash: Option<String>,
    ) -> Result<bool, CoreError> {
        let remaining_json = serde_json::to_value(remaining_actions).map_err(|e| {
            error!("Failed to serialize remaining_actions: {}", e);
            CoreError::InternalServerError
        })?;

        let result = ActionTokenEntity::update_many()
            .col_expr(
                ActionTokenColumn::ConsumedAt,
                Expr::value(Some(consumed_at.fixed_offset())),
            )
            .col_expr(
                ActionTokenColumn::RemainingActions,
                Expr::value(remaining_json),
            )
            .col_expr(
                ActionTokenColumn::ExecutionTokenHash,
                Expr::value(execution_token_hash),
            )
            .filter(ActionTokenColumn::TokenId.eq(token_id))
            .filter(ActionTokenColumn::ConsumedAt.is_null())
            .filter(ActionTokenColumn::ExpiresAt.gt(consumed_at.fixed_offset()))
            .exec(&self.db)
            .await
            .map_err(|e| {
                error!("Failed to consume action token: {}", e);
                CoreError::InternalServerError
            })?;

        Ok(result.rows_affected == 1)
    }

    async fn update_remaining_actions(
        &self,
        token_id: Uuid,
        expected_remaining: &[RequiredAction],
        remaining_actions: &[RequiredAction],
    ) -> Result<bool, CoreError> {
        let expected_json = serde_json::to_value(expected_remaining).map_err(|e| {
            error!("Failed to serialize expected remaining_actions: {}", e);
            CoreError::InternalServerError
        })?;
        let remaining_json = serde_json::to_value(remaining_actions).map_err(|e| {
            error!("Failed to serialize remaining_actions: {}", e);
            CoreError::InternalServerError
        })?;

        let result = ActionTokenEntity::update_many()
            .col_expr(
                ActionTokenColumn::RemainingActions,
                Expr::value(remaining_json),
            )
            .col_expr(
                ActionTokenColumn::WebauthnChallenge,
                Expr::value(Option::<serde_json::Value>::None),
            )
            .col_expr(
                ActionTokenColumn::WebauthnChallengeIssuedAt,
                Expr::value(Option::<chrono::DateTime<chrono::FixedOffset>>::None),
            )
            .filter(ActionTokenColumn::TokenId.eq(token_id))
            .filter(ActionTokenColumn::CompletedAt.is_null())
            .filter(ActionTokenColumn::RemainingActions.eq(expected_json))
            .exec(&self.db)
            .await
            .map_err(|e| {
                error!("Failed to update remaining_actions: {}", e);
                CoreError::InternalServerError
            })?;

        Ok(result.rows_affected == 1)
    }

    async fn set_webauthn_challenge(
        &self,
        token_id: Uuid,
        challenge: Option<WebAuthnChallenge>,
        issued_at: Option<DateTime<Utc>>,
    ) -> Result<(), CoreError> {
        let challenge_json = challenge
            .as_ref()
            .map(serde_json::to_value)
            .transpose()
            .map_err(|e| {
                error!("Failed to serialize webauthn_challenge: {}", e);
                CoreError::InternalServerError
            })?;

        ActionTokenEntity::update_many()
            .col_expr(
                ActionTokenColumn::WebauthnChallenge,
                Expr::value(challenge_json),
            )
            .col_expr(
                ActionTokenColumn::WebauthnChallengeIssuedAt,
                Expr::value(issued_at.map(|dt| dt.fixed_offset())),
            )
            .filter(ActionTokenColumn::TokenId.eq(token_id))
            .filter(ActionTokenColumn::CompletedAt.is_null())
            .exec(&self.db)
            .await
            .map_err(|e| {
                error!("Failed to store webauthn challenge on action token: {}", e);
                CoreError::InternalServerError
            })?;

        Ok(())
    }

    async fn consume_webauthn_challenge(
        &self,
        token_id: Uuid,
    ) -> Result<Option<(WebAuthnChallenge, DateTime<Utc>)>, CoreError> {
        const CONSUME_CHALLENGE_SQL: &str = r#"
            WITH previous AS (
                SELECT id, webauthn_challenge, webauthn_challenge_issued_at
                FROM action_tokens
                WHERE token_id = $1
                  AND webauthn_challenge IS NOT NULL
                  AND webauthn_challenge_issued_at IS NOT NULL
                  AND completed_at IS NULL
                FOR UPDATE
            )
            UPDATE action_tokens AS target
            SET webauthn_challenge = NULL,
                webauthn_challenge_issued_at = NULL
            FROM previous
            WHERE target.id = previous.id
            RETURNING previous.webauthn_challenge, previous.webauthn_challenge_issued_at
        "#;

        let row = self
            .db
            .query_one_raw(Statement::from_sql_and_values(
                DatabaseBackend::Postgres,
                CONSUME_CHALLENGE_SQL,
                [token_id.into()],
            ))
            .await
            .map_err(|e| {
                error!("Failed to consume webauthn challenge on action token: {e}");
                CoreError::InternalServerError
            })?;

        let Some(row) = row else {
            return Ok(None);
        };

        let challenge_json: serde_json::Value =
            row.try_get("", "webauthn_challenge").map_err(|e| {
                error!("Failed to read consumed webauthn_challenge: {e}");
                CoreError::InternalServerError
            })?;
        let issued_at: chrono::DateTime<chrono::FixedOffset> = row
            .try_get("", "webauthn_challenge_issued_at")
            .map_err(|e| {
                error!("Failed to read consumed webauthn_challenge_issued_at: {e}");
                CoreError::InternalServerError
            })?;

        let challenge: WebAuthnChallenge = serde_json::from_value(challenge_json).map_err(|e| {
            error!("Failed to deserialize consumed webauthn_challenge: {e}");
            CoreError::InternalServerError
        })?;

        Ok(Some((challenge, issued_at.into())))
    }

    async fn complete_execution(
        &self,
        token_id: Uuid,
        completed_at: DateTime<Utc>,
    ) -> Result<bool, CoreError> {
        let empty_actions = serde_json::json!([]);
        let result = ActionTokenEntity::update_many()
            .col_expr(
                ActionTokenColumn::CompletedAt,
                Expr::value(Some(completed_at.fixed_offset())),
            )
            .col_expr(
                ActionTokenColumn::RemainingActions,
                Expr::value(empty_actions),
            )
            .col_expr(
                ActionTokenColumn::ExecutionTokenHash,
                Expr::value(Option::<String>::None),
            )
            .col_expr(
                ActionTokenColumn::WebauthnChallenge,
                Expr::value(Option::<serde_json::Value>::None),
            )
            .col_expr(
                ActionTokenColumn::WebauthnChallengeIssuedAt,
                Expr::value(Option::<chrono::DateTime<chrono::FixedOffset>>::None),
            )
            .filter(ActionTokenColumn::TokenId.eq(token_id))
            .filter(ActionTokenColumn::CompletedAt.is_null())
            .exec(&self.db)
            .await
            .map_err(|e| {
                error!("Failed to complete action token execution: {}", e);
                CoreError::InternalServerError
            })?;

        Ok(result.rows_affected == 1)
    }

    async fn delete_expired(&self, before: DateTime<Utc>, limit: u64) -> Result<u64, CoreError> {
        let oldest = sea_orm::sea_query::Query::select()
            .column(ActionTokenColumn::Id)
            .from(ActionTokenEntity)
            .and_where(ActionTokenColumn::ExpiresAt.lt(before.fixed_offset()))
            .limit(limit)
            .to_owned();
        let result = ActionTokenEntity::delete_many()
            .filter(ActionTokenColumn::Id.in_subquery(oldest))
            .exec(&self.db)
            .await
            .map_err(|e| {
                error!("Failed to delete expired action tokens: {}", e);
                CoreError::InternalServerError
            })?;

        Ok(result.rows_affected)
    }
}

#[cfg(test)]
mod db_tests {
    use chrono::{Duration, Utc};
    use sea_orm::Database as SeaOrmDatabase;
    use sqlx::Executor as _;
    use uuid::Uuid;

    use super::PostgresActionTokenRepository;
    use crate::domain::{
        authentication::entities::WebAuthnChallenge,
        trident::{
            entities::ActionToken,
            ports::{ActionTokenRepository, WebAuthnRpInfo},
            services::build_webauthn_client,
        },
        user::entities::RequiredAction,
    };

    struct Fixture {
        repo: PostgresActionTokenRepository,
        pool: sqlx::PgPool,
        realm_id: Uuid,
        user_id: Uuid,
    }

    async fn setup() -> Fixture {
        let base_url = std::env::var("DATABASE_URL").unwrap_or_else(|_| {
            "postgres://ferriskey:ferriskey@localhost:5432/ferriskey".to_string()
        });
        let schema = format!("action_token_test_{}", Uuid::new_v4().simple());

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

        let realm_id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO realms (id, name, created_at, updated_at) VALUES ($1, $2, NOW(), NOW())",
        )
        .bind(realm_id)
        .bind(format!("realm-{}", realm_id.simple()))
        .execute(&pool)
        .await
        .expect("insert realm");

        let user_id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO users (id, realm_id, username, email, email_verified, enabled, created_at, updated_at) \
             VALUES ($1, $2, $3, 'alice@example.com', TRUE, TRUE, NOW(), NOW())",
        )
        .bind(user_id)
        .bind(realm_id)
        .bind(format!("user-{}", user_id.simple()))
        .execute(&pool)
        .await
        .expect("insert user");

        let db = SeaOrmDatabase::connect(&schema_url)
            .await
            .expect("sea-orm connect");

        Fixture {
            repo: PostgresActionTokenRepository::new(db),
            pool,
            realm_id,
            user_id,
        }
    }

    fn sample_token(
        fixture: &Fixture,
        actions: Vec<RequiredAction>,
        expires_at: chrono::DateTime<Utc>,
    ) -> ActionToken {
        ActionToken {
            id: Uuid::new_v4(),
            user_id: fixture.user_id,
            realm_id: fixture.realm_id,
            email: "alice@example.com".to_string(),
            token_id: Uuid::new_v4(),
            token_hash: "hashed-link-token".to_string(),
            actions: actions.clone(),
            remaining_actions: actions,
            client_id: None,
            redirect_uri: Some("https://app.example.com/callback".to_string()),
            execution_token_hash: None,
            webauthn_challenge: None,
            webauthn_challenge_issued_at: None,
            created_at: Utc::now(),
            expires_at,
            consumed_at: None,
            completed_at: None,
        }
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn create_consume_link_is_single_use_and_rejects_expired_tokens() {
        let fixture = setup().await;
        let now = Utc::now();
        let active = sample_token(
            &fixture,
            vec![RequiredAction::UpdatePassword, RequiredAction::ConfigureOtp],
            now + Duration::hours(1),
        );
        fixture.repo.create(&active).await.expect("create active");

        let loaded = fixture
            .repo
            .get_by_token_id(active.token_id)
            .await
            .expect("load")
            .expect("exists");
        assert_eq!(loaded.token_id, active.token_id);
        assert_eq!(loaded.actions, active.actions);

        let first = fixture
            .repo
            .consume_link(
                active.token_id,
                now,
                &[RequiredAction::UpdatePassword, RequiredAction::ConfigureOtp],
                Some("exec-hash".to_string()),
            )
            .await
            .expect("first consume");
        assert!(first);

        let replay = fixture
            .repo
            .consume_link(
                active.token_id,
                now,
                &[RequiredAction::UpdatePassword],
                Some("exec-hash-2".to_string()),
            )
            .await
            .expect("replay consume");
        assert!(!replay);

        let expired = sample_token(
            &fixture,
            vec![RequiredAction::UpdatePassword],
            now - Duration::minutes(1),
        );
        fixture.repo.create(&expired).await.expect("create expired");

        let expired_claim = fixture
            .repo
            .consume_link(
                expired.token_id,
                now,
                &[RequiredAction::UpdatePassword],
                None,
            )
            .await
            .expect("expired consume");
        assert!(!expired_claim);
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn update_remaining_actions_enforces_cas_and_blocks_completed_tokens() {
        let fixture = setup().await;
        let now = Utc::now();
        let token = sample_token(
            &fixture,
            vec![RequiredAction::UpdatePassword, RequiredAction::ConfigureOtp],
            now + Duration::hours(1),
        );
        fixture.repo.create(&token).await.expect("create");

        let wrong_expected = fixture
            .repo
            .update_remaining_actions(token.token_id, &[RequiredAction::ConfigureOtp], &[])
            .await
            .expect("cas mismatch");
        assert!(!wrong_expected);

        let advanced = fixture
            .repo
            .update_remaining_actions(
                token.token_id,
                &[RequiredAction::UpdatePassword, RequiredAction::ConfigureOtp],
                &[RequiredAction::ConfigureOtp],
            )
            .await
            .expect("cas advance");
        assert!(advanced);

        let duplicate_advance = fixture
            .repo
            .update_remaining_actions(
                token.token_id,
                &[RequiredAction::UpdatePassword, RequiredAction::ConfigureOtp],
                &[RequiredAction::ConfigureOtp],
            )
            .await
            .expect("duplicate advance");
        assert!(!duplicate_advance);

        assert!(
            fixture
                .repo
                .complete_execution(token.token_id, now)
                .await
                .expect("complete")
        );
        assert!(
            !fixture
                .repo
                .complete_execution(token.token_id, now)
                .await
                .expect("complete replay")
        );

        let after_complete = fixture
            .repo
            .update_remaining_actions(token.token_id, &[], &[RequiredAction::ConfigureOtp])
            .await
            .expect("update after complete");
        assert!(!after_complete);
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn webauthn_challenge_is_consumed_atomically_once() {
        let fixture = setup().await;
        let now = Utc::now();
        let token = sample_token(
            &fixture,
            vec![RequiredAction::ConfigurePasskey],
            now + Duration::hours(1),
        );
        fixture.repo.create(&token).await.expect("create");

        let webauthn = build_webauthn_client(WebAuthnRpInfo {
            rp_id: "localhost".to_string(),
            allowed_origin: "http://localhost:5555".to_string(),
        })
        .expect("build webauthn");
        let (_ccr, pr) = webauthn
            .start_passkey_registration(fixture.user_id, "alice@example.com", "alice", None)
            .expect("start passkey registration");

        fixture
            .repo
            .set_webauthn_challenge(
                token.token_id,
                Some(WebAuthnChallenge::Registration(pr)),
                Some(now),
            )
            .await
            .expect("set challenge");

        let first = fixture
            .repo
            .consume_webauthn_challenge(token.token_id)
            .await
            .expect("consume first");
        assert!(matches!(
            first,
            Some((WebAuthnChallenge::Registration(_), _))
        ));

        let second = fixture
            .repo
            .consume_webauthn_challenge(token.token_id)
            .await
            .expect("consume second");
        assert!(second.is_none());
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn delete_all_by_user_id_and_delete_expired_remove_only_matching_rows() {
        let fixture = setup().await;
        let now = Utc::now();

        let other_user = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO users (id, realm_id, username, email, email_verified, enabled, created_at, updated_at) \
             VALUES ($1, $2, $3, 'bob@example.com', TRUE, TRUE, NOW(), NOW())",
        )
        .bind(other_user)
        .bind(fixture.realm_id)
        .bind(format!("user-{}", other_user.simple()))
        .execute(&fixture.pool)
        .await
        .expect("insert other user");

        let t1 = sample_token(
            &fixture,
            vec![RequiredAction::UpdatePassword],
            now + Duration::hours(1),
        );
        let t2 = sample_token(
            &fixture,
            vec![RequiredAction::ConfigureOtp],
            now + Duration::hours(2),
        );
        let mut other_expired = sample_token(
            &fixture,
            vec![RequiredAction::UpdatePassword],
            now - Duration::hours(2),
        );
        other_expired.user_id = other_user;
        other_expired.email = "bob@example.com".to_string();

        let mut other_fresh = sample_token(
            &fixture,
            vec![RequiredAction::UpdatePassword],
            now + Duration::hours(2),
        );
        other_fresh.user_id = other_user;
        other_fresh.email = "bob@example.com".to_string();

        for tok in [&t1, &t2, &other_expired, &other_fresh] {
            fixture.repo.create(tok).await.expect("create");
        }

        fixture
            .repo
            .delete_all_by_user_id(fixture.user_id)
            .await
            .expect("delete_all_by_user_id");

        assert!(
            fixture
                .repo
                .get_by_token_id(t1.token_id)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            fixture
                .repo
                .get_by_token_id(t2.token_id)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            fixture
                .repo
                .get_by_token_id(other_expired.token_id)
                .await
                .unwrap()
                .is_some()
        );

        let purged = fixture
            .repo
            .delete_expired(now, 10)
            .await
            .expect("delete_expired");
        assert_eq!(purged, 1);
        assert!(
            fixture
                .repo
                .get_by_token_id(other_expired.token_id)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            fixture
                .repo
                .get_by_token_id(other_fresh.token_id)
                .await
                .unwrap()
                .is_some()
        );
    }
}
