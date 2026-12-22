use std::future::Future;
use std::time::Duration;

use chrono::{DateTime, Utc};
use ferriskey_mail::email_verification::ports::EmailVerificationTokenRepository;
use ferriskey_security::jwt::ports::{AccessTokenRepository, RefreshTokenRepository};

use crate::domain::abyss::identity_provider::broker::BrokerAuthSessionRepository;
use crate::domain::authentication::ports::AuthSessionRepository;
use crate::domain::common::maintenance::MaintenanceLane;
use crate::domain::device_session::ports::DeviceSessionRepository;
use crate::domain::session::ports::UserSessionRepository;
use crate::domain::trident::ports::{
    ActionTokenRepository, MagicLinkRepository, PasswordResetTokenRepository,
};

pub const EXPIRED_ROW_RETENTION_DAYS: i64 = 7;

pub const SWEEP_INTERVAL: Duration = Duration::from_secs(60 * 60);

pub const RETENTION_BATCH_SIZE: u64 = 1_000;

const MAX_BATCHES_PER_SWEEP: u64 = 1_000;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Swept {
    pub access_tokens: u64,
    pub refresh_tokens: u64,
    pub user_sessions: u64,
    pub auth_sessions: u64,
    pub email_verification_tokens: u64,
    pub broker_auth_sessions: u64,
    pub device_sessions: u64,
    pub magic_links: u64,
    pub password_reset_tokens: u64,
    pub action_tokens: u64,
}

pub struct ExpiringRows<A, R, S, L, V, B, D, M, P, T> {
    pub access_tokens: A,
    pub refresh_tokens: R,
    pub user_sessions: S,
    pub auth_sessions: L,
    pub email_verification_tokens: V,
    pub broker_auth_sessions: B,
    pub device_sessions: D,
    pub magic_links: M,
    pub password_reset_tokens: P,
    pub action_tokens: T,
}

pub(crate) async fn purge_in_batches<F, Fut, E>(table: &str, batch: u64, mut delete_batch: F) -> u64
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<u64, E>>,
    E: std::fmt::Debug,
{
    let mut purged = 0;
    for _ in 0..MAX_BATCHES_PER_SWEEP {
        match delete_batch().await {
            Ok(deleted) => {
                purged += deleted;
                if deleted < batch {
                    return purged;
                }
            }
            Err(e) => {
                tracing::error!(error = ?e, table, "Retention: failed to purge expired rows");
                return purged;
            }
        }
        tokio::task::yield_now().await;
    }

    tracing::warn!(
        table,
        purged,
        "Retention: stopped after the maximum number of batches, the rest waits for the next sweep"
    );
    purged
}

pub async fn sweep_expired_rows<A, R, S, L, V, B, D, M, P, T>(
    rows: &ExpiringRows<A, R, S, L, V, B, D, M, P, T>,
    before: DateTime<Utc>,
    batch: u64,
) -> Swept
where
    A: AccessTokenRepository,
    R: RefreshTokenRepository,
    S: UserSessionRepository,
    L: AuthSessionRepository,
    V: EmailVerificationTokenRepository,
    B: BrokerAuthSessionRepository,
    D: DeviceSessionRepository,
    M: MagicLinkRepository,
    P: PasswordResetTokenRepository,
    T: ActionTokenRepository,
{
    Swept {
        access_tokens: purge_in_batches("access_tokens", batch, || {
            rows.access_tokens.delete_expired(before, batch)
        })
        .await,
        refresh_tokens: purge_in_batches("refresh_tokens", batch, || {
            rows.refresh_tokens.delete_expired(before, batch)
        })
        .await,
        user_sessions: purge_in_batches("user_sessions", batch, || {
            rows.user_sessions.delete_expired(before, batch)
        })
        .await,
        broker_auth_sessions: purge_in_batches("broker_auth_sessions", batch, || {
            rows.broker_auth_sessions.delete_expired(before, batch)
        })
        .await,
        auth_sessions: purge_in_batches("auth_sessions", batch, || {
            rows.auth_sessions.delete_expired(before, batch)
        })
        .await,
        email_verification_tokens: purge_in_batches("email_verification_tokens", batch, || {
            rows.email_verification_tokens.delete_expired(before, batch)
        })
        .await,
        device_sessions: purge_in_batches("device_sessions", batch, || {
            rows.device_sessions.delete_expired(before, batch)
        })
        .await,
        magic_links: purge_in_batches("magic_links", batch, || {
            rows.magic_links.delete_expired(before, batch)
        })
        .await,
        password_reset_tokens: purge_in_batches("password_reset_tokens", batch, || {
            rows.password_reset_tokens.delete_expired(before, batch)
        })
        .await,
        action_tokens: purge_in_batches("action_tokens", batch, || {
            rows.action_tokens.delete_expired(before, batch)
        })
        .await,
    }
}

pub async fn expired_rows_retention_task<A, R, S, L, V, B, D, M, P, T>(
    rows: ExpiringRows<A, R, S, L, V, B, D, M, P, T>,
    lane: MaintenanceLane,
) where
    A: AccessTokenRepository,
    R: RefreshTokenRepository,
    S: UserSessionRepository,
    L: AuthSessionRepository,
    V: EmailVerificationTokenRepository,
    B: BrokerAuthSessionRepository,
    D: DeviceSessionRepository,
    M: MagicLinkRepository,
    P: PasswordResetTokenRepository,
    T: ActionTokenRepository,
{
    let mut ticker = tokio::time::interval(SWEEP_INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        ticker.tick().await;
        let _turn = lane.turn().await;

        let before = Utc::now() - chrono::Duration::days(EXPIRED_ROW_RETENTION_DAYS);
        let swept = sweep_expired_rows(&rows, before, RETENTION_BATCH_SIZE).await;

        if swept != Swept::default() {
            tracing::info!(
                access_tokens = swept.access_tokens,
                refresh_tokens = swept.refresh_tokens,
                user_sessions = swept.user_sessions,
                auth_sessions = swept.auth_sessions,
                email_verification_tokens = swept.email_verification_tokens,
                broker_auth_sessions = swept.broker_auth_sessions,
                device_sessions = swept.device_sessions,
                magic_links = swept.magic_links,
                password_reset_tokens = swept.password_reset_tokens,
                action_tokens = swept.action_tokens,
                retention_days = EXPIRED_ROW_RETENTION_DAYS,
                "Retention: purged rows expired past the retention window"
            );
        }
    }
}

#[cfg(test)]
mod db_tests {
    use chrono::{Duration, Utc};
    use ferriskey_security::jwt::ports::{AccessTokenRepository, RefreshTokenRepository};
    use sea_orm::Database as SeaOrmDatabase;
    use sqlx::Executor as _;
    use uuid::Uuid;

    use ferriskey_mail::email_verification::ports::{
        CreateEmailVerificationTokenInput, EmailVerificationTokenRepository,
    };

    use crate::domain::abyss::identity_provider::broker::{
        BrokerAuthSessionRepository, CreateBrokerAuthSessionRequest,
    };
    use crate::infrastructure::identity_provider::repositories::broker_auth_session_repository::PostgresBrokerAuthSessionRepository;

    use super::{ExpiringRows, Swept, sweep_expired_rows};
    use crate::domain::authentication::entities::{AuthProtocol, AuthSession, AuthSessionParams};
    use crate::domain::authentication::ports::AuthSessionRepository;
    use crate::domain::device_session::entities::DeviceSession;
    use crate::domain::device_session::ports::DeviceSessionRepository;
    use crate::domain::realm::entities::RealmId;
    use crate::domain::session::entities::UserSession;
    use crate::domain::session::ports::UserSessionRepository;
    use crate::domain::trident::entities::{ActionToken, PasswordResetToken};
    use crate::domain::trident::ports::{
        ActionTokenRepository, MagicLinkRepository, PasswordResetTokenRepository,
    };
    use crate::domain::user::entities::RequiredAction;
    use crate::infrastructure::repositories::access_token_repository::PostgresAccessTokenRepository;
    use crate::infrastructure::repositories::action_token_repository::PostgresActionTokenRepository;
    use crate::infrastructure::repositories::auth_session_repository::PostgresAuthSessionRepository;
    use crate::infrastructure::repositories::device_session_repository::PostgresDeviceSessionRepository;
    use crate::infrastructure::repositories::email_verification_token_repository::PostgresEmailVerificationTokenRepository;
    use crate::infrastructure::repositories::magic_link_repository::PostgresMagicLinkRepository;
    use crate::infrastructure::repositories::password_reset_token_repository::PostgresPasswordResetTokenRepository;
    use crate::infrastructure::repositories::refresh_token_repository::PostgresRefreshTokenRepository;
    use crate::infrastructure::repositories::user_session_repository::PostgresUserSessionRepository;

    struct Fixture {
        rows: ExpiringRows<
            PostgresAccessTokenRepository,
            PostgresRefreshTokenRepository,
            PostgresUserSessionRepository,
            PostgresAuthSessionRepository,
            PostgresEmailVerificationTokenRepository,
            PostgresBrokerAuthSessionRepository,
            PostgresDeviceSessionRepository,
            PostgresMagicLinkRepository,
            PostgresPasswordResetTokenRepository,
            PostgresActionTokenRepository,
        >,
        pool: sqlx::PgPool,
        realm_id: Uuid,
        user_id: Uuid,
        client_id: Uuid,
        identity_provider_id: Uuid,
    }

    async fn setup() -> Fixture {
        let base_url = std::env::var("DATABASE_URL").unwrap_or_else(|_| {
            "postgres://ferriskey:ferriskey@localhost:5432/ferriskey".to_string()
        });
        let schema = format!("retention_test_{}", Uuid::new_v4().simple());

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
            "INSERT INTO users (id, realm_id, username, email_verified, enabled, created_at, updated_at) \
             VALUES ($1, $2, $3, TRUE, TRUE, NOW(), NOW())",
        )
        .bind(user_id)
        .bind(realm_id)
        .bind(format!("user-{}", user_id.simple()))
        .execute(&pool)
        .await
        .expect("insert user");
        let client_id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO clients (id, realm_id, name, client_id, enabled, protocol, \
             public_client, service_account_enabled, client_type, created_at, updated_at) \
             VALUES ($1, $2, 'test-client', 'test-client', TRUE, 'openid-connect', \
             TRUE, FALSE, 'public', NOW(), NOW())",
        )
        .bind(client_id)
        .bind(realm_id)
        .execute(&pool)
        .await
        .expect("insert client");

        let identity_provider_id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO identity_providers (id, realm_id, alias, provider_id) \
             VALUES ($1, $2, 'test-idp', 'oidc')",
        )
        .bind(identity_provider_id)
        .bind(realm_id)
        .execute(&pool)
        .await
        .expect("insert identity provider");

        let db = SeaOrmDatabase::connect(&schema_url)
            .await
            .expect("sea-orm connect");

        Fixture {
            rows: ExpiringRows {
                access_tokens: PostgresAccessTokenRepository::new(db.clone()),
                refresh_tokens: PostgresRefreshTokenRepository::new(db.clone()),
                user_sessions: PostgresUserSessionRepository::new(db.clone()),
                auth_sessions: PostgresAuthSessionRepository::new(db.clone()),
                email_verification_tokens: PostgresEmailVerificationTokenRepository::new(
                    db.clone(),
                ),
                broker_auth_sessions: PostgresBrokerAuthSessionRepository::new(db.clone()),
                device_sessions: PostgresDeviceSessionRepository::new(db.clone()),
                magic_links: PostgresMagicLinkRepository::new(db.clone()),
                password_reset_tokens: PostgresPasswordResetTokenRepository::new(db.clone()),
                action_tokens: PostgresActionTokenRepository::new(db),
            },
            pool,
            realm_id,
            user_id,
            client_id,
            identity_provider_id,
        }
    }

    async fn access_token(fixture: &Fixture, expires_at: chrono::DateTime<Utc>) -> String {
        let hash = format!("hash-{}", Uuid::new_v4().simple());
        fixture
            .rows
            .access_tokens
            .revoke_by_token_hash(
                hash.clone(),
                Some(Uuid::new_v4()),
                fixture.user_id,
                RealmId::from(fixture.realm_id),
                Some(expires_at),
                serde_json::json!({}),
            )
            .await
            .expect("store access token");
        hash
    }

    async fn refresh_token(fixture: &Fixture, expires_at: chrono::DateTime<Utc>) -> Uuid {
        let jti = Uuid::new_v4();
        fixture
            .rows
            .refresh_tokens
            .create(
                jti,
                fixture.user_id,
                Some(expires_at),
                None,
                None,
                None,
                None,
                None,
                None,
            )
            .await
            .expect("create refresh token");
        jti
    }

    async fn user_session(fixture: &Fixture, lifetime: Duration) -> Uuid {
        let session = UserSession::new(
            fixture.user_id,
            fixture.realm_id,
            None,
            None,
            lifetime,
            None,
        );
        fixture
            .rows
            .user_sessions
            .create(&session)
            .await
            .expect("create user session");
        session.id
    }

    async fn auth_session(fixture: &Fixture, expires_at: chrono::DateTime<Utc>) -> Uuid {
        let mut session = AuthSession::new(AuthSessionParams {
            realm_id: RealmId::new(fixture.realm_id),
            client_id: fixture.client_id,
            protocol: AuthProtocol::OpenIdConnect,
            redirect_uri: "http://localhost/callback".into(),
            response_type: Some("code".into()),
            scope: Some("openid".into()),
            state: None,
            nonce: None,
            user_id: None,
            code: None,
            authenticated: false,
            webauthn_challenge: None,
            webauthn_challenge_issued_at: None,
            code_challenge: None,
            code_challenge_method: None,
            compass_flow_id: None,
            prompt_consent: false,
            issuer: None,
            resource: None,
            max_age: None,
            acr_values: None,
            acr_essential: false,
        });
        session.expires_at = expires_at;
        fixture
            .rows
            .auth_sessions
            .create(&session)
            .await
            .expect("create auth session");
        session.id
    }

    async fn email_verification_token(
        fixture: &Fixture,
        expires_at: chrono::DateTime<Utc>,
    ) -> String {
        let token_hash = format!("hash-{}", Uuid::new_v4().simple());
        fixture
            .rows
            .email_verification_tokens
            .create(CreateEmailVerificationTokenInput {
                user_id: fixture.user_id,
                realm_id: fixture.realm_id,
                token_hash: token_hash.clone(),
                email: "retention@example.com".to_string(),
                expires_at,
            })
            .await
            .expect("create email verification token");
        token_hash
    }

    async fn broker_session(
        fixture: &Fixture,
        expires_at: chrono::DateTime<Utc>,
        auth_session_id: Option<Uuid>,
    ) -> Uuid {
        fixture
            .rows
            .broker_auth_sessions
            .create(CreateBrokerAuthSessionRequest {
                realm_id: fixture.realm_id,
                identity_provider_id: fixture.identity_provider_id,
                client_id: fixture.client_id,
                redirect_uri: "http://localhost/callback".into(),
                response_type: "code".into(),
                scope: "openid".into(),
                state: None,
                nonce: None,
                broker_state: format!("state-{}", Uuid::new_v4().simple()),
                code_verifier: None,
                code_challenge: None,
                code_challenge_method: None,
                auth_session_id,
                expires_at,
            })
            .await
            .expect("create broker session")
            .id
    }

    async fn find_broker_session(
        fixture: &Fixture,
        id: Uuid,
    ) -> Option<crate::domain::abyss::identity_provider::broker::BrokerAuthSession> {
        fixture
            .rows
            .broker_auth_sessions
            .get_by_id(id)
            .await
            .expect("read")
            .map(|session| session.across_realms())
    }

    async fn has_auth_session(fixture: &Fixture, id: Uuid) -> bool {
        fixture
            .rows
            .auth_sessions
            .get_by_session_code(id)
            .await
            .is_ok()
    }

    async fn has_email_verification_token(fixture: &Fixture, token_hash: &str) -> bool {
        fixture
            .rows
            .email_verification_tokens
            .find_by_hash(token_hash, fixture.realm_id)
            .await
            .expect("read")
            .is_some()
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn spec_2030_a_sweep_removes_auth_sessions_and_verification_tokens_past_the_cutoff() {
        let fixture = setup().await;
        let now = Utc::now();

        let abandoned_login = auth_session(&fixture, now - Duration::days(10)).await;
        let recent_login = auth_session(&fixture, now - Duration::hours(1)).await;
        let live_login = auth_session(&fixture, now + Duration::minutes(10)).await;
        let stale_token = email_verification_token(&fixture, now - Duration::days(10)).await;
        let recent_token = email_verification_token(&fixture, now - Duration::hours(1)).await;
        let live_token = email_verification_token(&fixture, now + Duration::days(1)).await;

        let swept = sweep_expired_rows(&fixture.rows, now - Duration::days(7), 1).await;

        assert_eq!(swept.auth_sessions, 1);
        assert_eq!(swept.email_verification_tokens, 1);
        assert!(!has_auth_session(&fixture, abandoned_login).await);
        assert!(has_auth_session(&fixture, recent_login).await);
        assert!(has_auth_session(&fixture, live_login).await);
        assert!(!has_email_verification_token(&fixture, &stale_token).await);
        assert!(has_email_verification_token(&fixture, &recent_token).await);
        assert!(has_email_verification_token(&fixture, &live_token).await);
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn spec_2030_the_broker_reference_to_an_auth_session_is_indexed() {
        let fixture = setup().await;

        let definitions: Vec<String> = sqlx::query_scalar(
            "SELECT indexdef FROM pg_indexes \
             WHERE schemaname = current_schema() AND tablename = 'broker_auth_sessions'",
        )
        .fetch_all(&fixture.pool)
        .await
        .expect("read indexes");

        assert!(
            definitions
                .iter()
                .any(|definition| definition.ends_with("(auth_session_id)")),
            "{definitions:?}"
        );
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn spec_2030_a_sweep_removes_broker_sessions_past_the_cutoff() {
        let fixture = setup().await;
        let now = Utc::now();

        let abandoned = broker_session(&fixture, now - Duration::days(10), None).await;
        let recent = broker_session(&fixture, now - Duration::hours(1), None).await;
        let live = broker_session(&fixture, now + Duration::minutes(10), None).await;

        let swept = sweep_expired_rows(&fixture.rows, now - Duration::days(7), 1).await;

        assert_eq!(swept.broker_auth_sessions, 1);
        assert!(find_broker_session(&fixture, abandoned).await.is_none());
        assert!(find_broker_session(&fixture, recent).await.is_some());
        assert!(find_broker_session(&fixture, live).await.is_some());
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn spec_2030_an_auth_session_named_by_a_broker_session_is_still_purged() {
        let fixture = setup().await;
        let now = Utc::now();

        let auth = auth_session(&fixture, now - Duration::days(10)).await;
        let broker = broker_session(&fixture, now + Duration::minutes(10), Some(auth)).await;

        let swept = sweep_expired_rows(&fixture.rows, now - Duration::days(7), 1).await;

        assert_eq!(swept.auth_sessions, 1);
        assert!(!has_auth_session(&fixture, auth).await);
        let kept = find_broker_session(&fixture, broker).await.expect("kept");
        assert_eq!(kept.auth_session_id, None);
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_sweep_removes_only_the_rows_expired_before_the_cutoff() {
        let fixture = setup().await;
        let now = Utc::now();
        let long_expired = now - Duration::days(10);
        let just_expired = now - Duration::hours(1);

        let gone_access = access_token(&fixture, long_expired).await;
        let also_gone_access = access_token(&fixture, long_expired).await;
        let kept_access = access_token(&fixture, just_expired).await;
        let live_access = access_token(&fixture, now + Duration::hours(1)).await;
        let gone_refresh = refresh_token(&fixture, long_expired).await;
        let kept_refresh = refresh_token(&fixture, now + Duration::days(30)).await;
        let gone_session = user_session(&fixture, Duration::days(-10)).await;
        let kept_session = user_session(&fixture, Duration::hours(8)).await;

        let swept = sweep_expired_rows(&fixture.rows, now - Duration::days(7), 1).await;

        assert_eq!(
            swept,
            Swept {
                access_tokens: 2,
                refresh_tokens: 1,
                user_sessions: 1,
                ..Swept::default()
            }
        );
        for hash in [gone_access, also_gone_access] {
            assert!(
                fixture
                    .rows
                    .access_tokens
                    .get_by_token_hash(hash)
                    .await
                    .expect("read")
                    .is_none()
            );
        }
        for hash in [kept_access, live_access] {
            assert!(
                fixture
                    .rows
                    .access_tokens
                    .get_by_token_hash(hash)
                    .await
                    .expect("read")
                    .is_some()
            );
        }
        assert!(
            fixture
                .rows
                .refresh_tokens
                .get_by_jti(gone_refresh)
                .await
                .is_err()
        );
        assert!(
            fixture
                .rows
                .refresh_tokens
                .get_by_jti(kept_refresh)
                .await
                .is_ok()
        );
        assert!(
            fixture
                .rows
                .user_sessions
                .find_by_id(gone_session)
                .await
                .expect("read")
                .is_none()
        );
        assert!(
            fixture
                .rows
                .user_sessions
                .find_by_id(kept_session)
                .await
                .expect("read")
                .is_some()
        );
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_sweep_removes_devices_expired_before_the_cutoff_and_keeps_recent_ones() {
        let fixture = setup().await;
        let now = Utc::now();
        let stale = device(&fixture, "stale", now - Duration::days(10));
        let recent = device(&fixture, "recent", now - Duration::hours(1));
        let live = device(&fixture, "live", now + Duration::hours(1));
        for device in [&stale, &recent, &live] {
            fixture
                .rows
                .device_sessions
                .create(device)
                .await
                .expect("create device");
        }

        let swept = sweep_expired_rows(&fixture.rows, now - Duration::days(7), 1).await;

        assert_eq!(
            swept,
            Swept {
                device_sessions: 1,
                ..Swept::default()
            }
        );
        for (hash, present) in [("stale", false), ("recent", true), ("live", true)] {
            let found = fixture
                .rows
                .device_sessions
                .find_by_token_hash(hash)
                .await
                .expect("read");
            assert_eq!(found.is_some(), present, "{hash}");
        }
    }

    fn device(fixture: &Fixture, hash: &str, expires_at: chrono::DateTime<Utc>) -> DeviceSession {
        let now = Utc::now();
        DeviceSession {
            id: Uuid::new_v4(),
            realm_id: fixture.realm_id,
            device_token_hash: hash.to_owned(),
            created_at: now,
            last_seen_at: now,
            expires_at,
        }
    }

    async fn magic_link(fixture: &Fixture, expires_at: chrono::DateTime<Utc>) -> Uuid {
        let token_id = Uuid::new_v4();
        let hash = format!("hash-{}", Uuid::new_v4().simple());
        fixture
            .rows
            .magic_links
            .create_magic_link(
                fixture.user_id,
                fixture.realm_id,
                token_id,
                &hash,
                expires_at,
                None,
            )
            .await
            .expect("create magic link");
        token_id
    }

    async fn reset_token(fixture: &Fixture, expires_at: chrono::DateTime<Utc>) -> Uuid {
        let token_id = Uuid::new_v4();
        fixture
            .rows
            .password_reset_tokens
            .create(&PasswordResetToken {
                id: Uuid::new_v4(),
                user_id: fixture.user_id,
                realm_id: fixture.realm_id,
                token_id,
                token_hash: "hash".to_string(),
                created_at: Utc::now(),
                expires_at,
                auth_session_code: None,
            })
            .await
            .expect("create reset token");
        token_id
    }

    async fn action_token(fixture: &Fixture, expires_at: chrono::DateTime<Utc>) -> Uuid {
        let token_id = Uuid::new_v4();
        fixture
            .rows
            .action_tokens
            .create(&ActionToken {
                id: Uuid::new_v4(),
                user_id: fixture.user_id,
                realm_id: fixture.realm_id,
                email: "user@example.com".to_string(),
                token_id,
                token_hash: "hash".to_string(),
                actions: vec![RequiredAction::UpdatePassword],
                remaining_actions: vec![RequiredAction::UpdatePassword],
                client_id: None,
                redirect_uri: None,
                execution_token_hash: None,
                webauthn_challenge: None,
                webauthn_challenge_issued_at: None,
                created_at: Utc::now(),
                expires_at,
                consumed_at: None,
                completed_at: None,
            })
            .await
            .expect("create action token");
        token_id
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_sweep_removes_login_tokens_expired_before_the_cutoff_and_keeps_recent_ones() {
        let fixture = setup().await;
        let now = Utc::now();
        let stale_link = magic_link(&fixture, now - Duration::days(10)).await;
        let recent_link = magic_link(&fixture, now - Duration::hours(1)).await;
        let stale_reset = reset_token(&fixture, now - Duration::days(10)).await;
        let recent_reset = reset_token(&fixture, now - Duration::hours(1)).await;
        let stale_action = action_token(&fixture, now - Duration::days(10)).await;
        let recent_action = action_token(&fixture, now - Duration::hours(1)).await;

        let swept = sweep_expired_rows(&fixture.rows, now - Duration::days(7), 1).await;

        assert_eq!(
            swept,
            Swept {
                magic_links: 1,
                password_reset_tokens: 1,
                action_tokens: 1,
                ..Swept::default()
            }
        );
        let links = &fixture.rows.magic_links;
        assert!(
            links
                .get_by_token_id(stale_link)
                .await
                .expect("read")
                .is_none()
        );
        assert!(
            links
                .get_by_token_id(recent_link)
                .await
                .expect("read")
                .is_some()
        );
        let resets = &fixture.rows.password_reset_tokens;
        assert!(
            resets
                .get_by_token_id(stale_reset)
                .await
                .expect("read")
                .is_none()
        );
        assert!(
            resets
                .get_by_token_id(recent_reset)
                .await
                .expect("read")
                .is_some()
        );
        let actions = &fixture.rows.action_tokens;
        assert!(
            actions
                .get_by_token_id(stale_action)
                .await
                .expect("read")
                .is_none()
        );
        assert!(
            actions
                .get_by_token_id(recent_action)
                .await
                .expect("read")
                .is_some()
        );
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn the_login_token_expiry_columns_are_indexed() {
        let fixture = setup().await;

        for table in ["magic_links", "password_reset_tokens", "action_tokens"] {
            let definitions: Vec<String> = sqlx::query_scalar(
                "SELECT indexdef FROM pg_indexes \
                 WHERE schemaname = current_schema() AND tablename = $1",
            )
            .bind(table)
            .fetch_all(&fixture.pool)
            .await
            .expect("read indexes");

            assert!(
                definitions
                    .iter()
                    .any(|definition| definition.ends_with("(expires_at)")),
                "{table}: {definitions:?}"
            );
        }
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_sweep_over_an_empty_realm_removes_nothing() {
        let fixture = setup().await;

        let swept =
            sweep_expired_rows(&fixture.rows, Utc::now(), super::RETENTION_BATCH_SIZE).await;

        assert_eq!(swept, Swept::default());
    }
}
