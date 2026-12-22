/// Integration tests for account lockout / anti-brute-force (issue #1095).
///
/// These tests require a running PostgreSQL instance. They are marked `#[ignore]`
/// so they do not block regular `cargo test` runs. Run them explicitly with:
///
///   cargo test -p ferriskey-api --test account_lockout_test -- --ignored
///
/// Environment variables (defaults shown):
///   DATABASE_HOST     = localhost
///   DATABASE_PORT     = 5432
///   DATABASE_NAME     = ferriskey
///   DATABASE_USER     = ferriskey
///   DATABASE_PASSWORD = ferriskey
///
/// These tests verify:
///   1. N-1 failed attempts do NOT lock the account.
///   2. Nth failed attempt locks the account (subsequent login returns the same
///      400 `invalid_grant` as a wrong password, even with correct credentials).
///   3. Admin unlock endpoint clears the lockout → login succeeds.
///   4. Auto-recovery: locked_until in the past allows login again.
///
/// The shared-runtime / single-`router()` harness mirrors `device_flow_test.rs`
/// (see #1086 for why a process-wide runtime and one `router()` call are used).
#[cfg(test)]
mod tests {
    use ferriskey_core::domain::common::PasswordHashingCost;
    use std::{env, sync::Arc};

    use axum::Router;
    use axum::http::HeaderValue;
    use axum_test::{TestResponse, TestServer};
    use ferriskey_api::{
        application::http::server::{app_state::AppState, http_server::router},
        args::Args,
    };
    use ferriskey_core::{
        application::create_service,
        domain::common::{
            DatabaseConfig, FerriskeyConfig, entities::StartupConfig, ports::CoreService,
        },
    };
    use serde_json::{Value, json};
    use sqlx::Executor;
    use uuid::Uuid;

    /// Lockout threshold configured on the shared test realm. Kept low so a
    /// handful of failed attempts trips the lock.
    const LOCKOUT_THRESHOLD: i32 = 3;
    const LOCKOUT_DURATION_SECONDS: i32 = 900;

    fn env_or(key: &str, default: &str) -> String {
        env::var(key).unwrap_or_else(|_| default.to_string())
    }

    fn env_u16_or(key: &str, default: u16) -> u16 {
        env::var(key)
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(default)
    }

    struct SharedContext {
        /// `!Sync` router guarded by a `Mutex` so it can live in a `OnceLock`.
        app: std::sync::Mutex<Router>,
        realm_name: String,
        /// Schema-scoped pool for direct SQL (setting lockout config, forcing
        /// auto-recovery by rewinding `locked_until`).
        pool: sqlx::PgPool,
    }

    static RUNTIME: std::sync::OnceLock<tokio::runtime::Runtime> = std::sync::OnceLock::new();
    static CTX: std::sync::OnceLock<SharedContext> = std::sync::OnceLock::new();

    fn rt() -> &'static tokio::runtime::Runtime {
        RUNTIME.get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .expect("build shared runtime")
        })
    }

    /// Returns the shared context, initialising it on first call.
    ///
    /// Must be called from a synchronous context (not inside `rt().block_on()`)
    /// because init itself calls `rt().block_on(init_shared_ctx())`.
    fn shared_ctx() -> &'static SharedContext {
        CTX.get_or_init(|| rt().block_on(init_shared_ctx()))
    }

    async fn init_shared_ctx() -> SharedContext {
        let db_host = env_or("DATABASE_HOST", "localhost");
        let db_port = env_u16_or("DATABASE_PORT", 5432);
        let db_name = env_or("DATABASE_NAME", "ferriskey");
        let db_user = env_or("DATABASE_USER", "ferriskey");
        let db_password = env_or("DATABASE_PASSWORD", "ferriskey");

        let schema = format!("account_lockout_test_{}", Uuid::new_v4().simple());

        let admin_url = format!(
            "postgres://{}:{}@{}:{}/{}",
            db_user, db_password, db_host, db_port, db_name
        );
        let admin_pool = sqlx::PgPool::connect(&admin_url)
            .await
            .expect("connect admin pool");
        admin_pool
            .execute(sqlx::query(sqlx::AssertSqlSafe(format!(
                "CREATE SCHEMA IF NOT EXISTS \"{}\"",
                schema
            ))))
            .await
            .expect("create schema");

        let schema_url = format!(
            "postgres://{}:{}@{}:{}/{}?options=-c search_path={}",
            db_user,
            db_password,
            db_host,
            db_port,
            db_name,
            urlencoding::encode(&schema)
        );
        let pool = sqlx::PgPool::connect(&schema_url)
            .await
            .expect("connect schema pool");

        sqlx::migrate!("../core/migrations")
            .run(&pool)
            .await
            .expect("run migrations");

        let service = create_service(FerriskeyConfig {
            webhook_allow_private_endpoints: false,
            client_metadata_allow_private_endpoints: false,
            revocation_allow_private_endpoints: false,
            config_cache_ttl_seconds: 0,
            password_hashing: PasswordHashingCost::default(),
            refresh_token_format: Default::default(),
            refresh_token_commit: Default::default(),
            webapp_url: "http://localhost:5555".to_string(),
            database: DatabaseConfig {
                host: db_host,
                port: db_port,
                username: db_user,
                password: db_password,
                name: db_name,
                schema: schema.clone(),
                max_connections: 100,
                min_connections: 5,
                statement_timeout: None,
            },
        })
        .await
        .expect("create service");

        let realm_name = "master".to_string();

        // Non-"admin-cli" default_client_id so the dedicated admin-cli seeding
        // path is not short-circuited (see #1086 and device_flow_test.rs).
        service
            .initialize_application(StartupConfig {
                webapp_url: "http://localhost:5555".to_string(),
                master_realm_name: realm_name.clone(),
                admin_username: "admin".to_string(),
                admin_password: "admin".to_string(),
                admin_email: "admin@test.local".to_string(),
                default_client_id: "ferriskey-admin".to_string(),
            })
            .await
            .expect("initialize application");

        // Lower the lockout threshold for the whole realm so a few failed
        // attempts trip the lock. Constants (not user input) → safe to inline.
        pool.execute(sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE realm_settings SET lockout_threshold = {}, lockout_duration_seconds = {}",
            LOCKOUT_THRESHOLD, LOCKOUT_DURATION_SECONDS
        ))))
        .await
        .expect("configure lockout threshold");

        let args = Arc::new(Args::default());
        let state = AppState::new(args, service);
        let app = router(state).expect("build router");

        SharedContext {
            app: std::sync::Mutex::new(app),
            realm_name,
            pool,
        }
    }

    fn make_server() -> TestServer {
        let ctx = shared_ctx();
        let app = ctx.app.lock().expect("router mutex poisoned").clone();
        TestServer::new(app).expect("create test server")
    }

    fn realm() -> &'static str {
        shared_ctx().realm_name.as_str()
    }

    fn auth_header(token: &str) -> HeaderValue {
        format!("Bearer {}", token)
            .parse()
            .expect("valid header value")
    }

    async fn get_admin_token(server: &TestServer) -> String {
        let response = server
            .post(&format!(
                "/realms/{}/protocol/openid-connect/token",
                realm()
            ))
            .form(&[
                ("grant_type", "password"),
                ("client_id", "admin-cli"),
                ("username", "admin"),
                ("password", "admin"),
            ])
            .await;

        assert_eq!(
            response.status_code(),
            200,
            "admin token request failed: {}",
            response.text()
        );
        let body: Value = response.json();
        body["access_token"]
            .as_str()
            .expect("access_token in response")
            .to_string()
    }

    /// Create a fresh victim user with a known password. Returns `(user_id,
    /// username, password)`. Each test uses its own user so the per-user
    /// `failed_login_attempts` counter never bleeds across parallel tests.
    async fn create_victim(server: &TestServer, admin_token: &str) -> (String, String, String) {
        let suffix = Uuid::new_v4().simple().to_string();
        let username = format!("victim-{}", suffix);
        let password = "S3cret-Password!".to_string();

        let create_resp = server
            .post(&format!("/realms/{}/users", realm()))
            .add_header("Authorization", auth_header(admin_token))
            .json(&json!({
                "username": username,
                "firstname": "Victim",
                "lastname": "User",
                "email": format!("{}@test.local", username),
                "email_verified": true,
            }))
            .await;
        assert_eq!(
            create_resp.status_code(),
            200,
            "create user failed: {}",
            create_resp.text()
        );
        let created: Value = create_resp.json();
        let user_id = created["data"]["id"]
            .as_str()
            .expect("created user id")
            .to_string();

        let pw_resp = server
            .put(&format!(
                "/realms/{}/users/{}/reset-password",
                realm(),
                user_id
            ))
            .add_header("Authorization", auth_header(admin_token))
            .json(&json!({
                "value": password,
                "temporary": false,
                "credential_type": "password",
            }))
            .await;
        assert_eq!(
            pw_resp.status_code(),
            200,
            "reset password failed: {}",
            pw_resp.text()
        );

        (user_id, username, password)
    }

    /// Attempt a direct-grant login for `username`/`password`. Returns the raw
    /// response so callers can assert status and body.
    async fn login_attempt(server: &TestServer, username: &str, password: &str) -> TestResponse {
        server
            .post(&format!(
                "/realms/{}/protocol/openid-connect/token",
                realm()
            ))
            .form(&[
                ("grant_type", "password"),
                ("client_id", "admin-cli"),
                ("username", username),
                ("password", password),
            ])
            .await
    }

    /// A locked account answers like a wrong password, so the lock shows only
    /// through the right password being refused.
    fn is_refused(resp: &TestResponse) -> bool {
        if resp.status_code() != 400 {
            return false;
        }
        let body: Value = resp.json();
        body["error"] == "invalid_grant" && body["error_description"] == "Invalid user credentials."
    }

    // -------------------------------------------------------------------------
    // Tests
    // -------------------------------------------------------------------------

    /// N-1 wrong-password attempts do not lock the account: the correct
    /// password still authenticates.
    #[test]
    #[ignore = "requires PostgreSQL — run: cargo test -p ferriskey-api --test account_lockout_test -- --ignored"]
    fn below_threshold_does_not_lock() {
        let server = make_server();
        rt().block_on(async {
            let admin_token = get_admin_token(&server).await;
            let (_id, username, password) = create_victim(&server, &admin_token).await;

            // threshold - 1 failures must not lock the account.
            for i in 0..(LOCKOUT_THRESHOLD - 1) {
                let resp = login_attempt(&server, &username, "wrong-password").await;
                assert!(
                    is_refused(&resp),
                    "attempt {} should be refused as a wrong password: {}",
                    i + 1,
                    resp.text()
                );
            }

            let ok = login_attempt(&server, &username, &password).await;
            assert_eq!(
                ok.status_code(),
                200,
                "correct password below threshold must succeed: {}",
                ok.text()
            );
            let body: Value = ok.json();
            assert!(
                body["access_token"].as_str().is_some(),
                "expected an access_token in the success response: {body}"
            );
        });
    }

    /// The Nth wrong-password attempt locks the account: the correct password
    /// is then refused like a wrong one, without naming the lock.
    #[test]
    #[ignore = "requires PostgreSQL — run: cargo test -p ferriskey-api --test account_lockout_test -- --ignored"]
    fn at_threshold_locks_account() {
        let server = make_server();
        rt().block_on(async {
            let admin_token = get_admin_token(&server).await;
            let (_id, username, password) = create_victim(&server, &admin_token).await;

            for _ in 0..LOCKOUT_THRESHOLD {
                let _ = login_attempt(&server, &username, "wrong-password").await;
            }

            let locked = login_attempt(&server, &username, &password).await;
            assert!(
                is_refused(&locked),
                "correct password after {} failures must be refused, got {}: {}",
                LOCKOUT_THRESHOLD,
                locked.status_code(),
                locked.text()
            );
        });
    }

    /// The admin unlock endpoint clears the lock and restores access.
    #[test]
    #[ignore = "requires PostgreSQL — run: cargo test -p ferriskey-api --test account_lockout_test -- --ignored"]
    fn admin_unlock_restores_access() {
        let server = make_server();
        rt().block_on(async {
            let admin_token = get_admin_token(&server).await;
            let (user_id, username, password) = create_victim(&server, &admin_token).await;

            for _ in 0..LOCKOUT_THRESHOLD {
                let _ = login_attempt(&server, &username, "wrong-password").await;
            }
            assert!(
                is_refused(&login_attempt(&server, &username, &password).await),
                "account should be locked before unlock"
            );

            let unlock = server
                .post(&format!("/realms/{}/users/{}/unlock", realm(), user_id))
                .add_header("Authorization", auth_header(&admin_token))
                .await;
            assert_eq!(
                unlock.status_code(),
                204,
                "unlock should return 204: {}",
                unlock.text()
            );

            let after = login_attempt(&server, &username, &password).await;
            assert_eq!(
                after.status_code(),
                200,
                "login after admin unlock must succeed: {}",
                after.text()
            );
        });
    }

    /// Once `locked_until` lapses, the account auto-recovers without an admin
    /// action. We simulate the elapsed window by rewinding `locked_until`.
    #[test]
    #[ignore = "requires PostgreSQL — run: cargo test -p ferriskey-api --test account_lockout_test -- --ignored"]
    fn auto_recovery_after_window_elapses() {
        let server = make_server();
        rt().block_on(async {
            let admin_token = get_admin_token(&server).await;
            let (user_id, username, password) = create_victim(&server, &admin_token).await;

            for _ in 0..LOCKOUT_THRESHOLD {
                let _ = login_attempt(&server, &username, "wrong-password").await;
            }
            assert!(
                is_refused(&login_attempt(&server, &username, &password).await),
                "account should be locked before the window elapses"
            );

            // Rewind the lock into the past to simulate an elapsed window.
            let uid = Uuid::parse_str(&user_id).expect("victim id is a uuid");
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "UPDATE users SET locked_until = now() - interval '1 minute' WHERE id = '{}'",
                uid
            )))
            .execute(&shared_ctx().pool)
            .await
            .expect("rewind locked_until");

            let after = login_attempt(&server, &username, &password).await;
            assert_eq!(
                after.status_code(),
                200,
                "login after the lockout window elapses must succeed: {}",
                after.text()
            );
        });
    }

    async fn create_isolated_realm(server: &TestServer, admin_token: &str) -> String {
        let name = format!("lockout-{}", Uuid::new_v4().simple());
        let resp = server
            .post("/realms")
            .add_header("Authorization", auth_header(admin_token))
            .json(&json!({ "name": name }))
            .await;
        assert_eq!(
            resp.status_code(),
            201,
            "create realm failed: {}",
            resp.text()
        );
        name
    }

    async fn create_victim_in_realm(
        server: &TestServer,
        admin_token: &str,
        realm_name: &str,
    ) -> (String, String, String) {
        let suffix = Uuid::new_v4().simple().to_string();
        let username = format!("victim-{}", suffix);
        let password = "S3cret-Password!".to_string();

        let create_resp = server
            .post(&format!("/realms/{}/users", realm_name))
            .add_header("Authorization", auth_header(admin_token))
            .json(&json!({
                "username": username,
                "firstname": "Victim",
                "lastname": "User",
                "email": format!("{}@test.local", username),
                "email_verified": true,
            }))
            .await;
        assert_eq!(
            create_resp.status_code(),
            200,
            "create user failed: {}",
            create_resp.text()
        );
        let created: Value = create_resp.json();
        let user_id = created["data"]["id"]
            .as_str()
            .expect("created user id")
            .to_string();

        let pw_resp = server
            .put(&format!(
                "/realms/{}/users/{}/reset-password",
                realm_name, user_id
            ))
            .add_header("Authorization", auth_header(admin_token))
            .json(&json!({
                "value": password,
                "temporary": false,
                "credential_type": "password",
            }))
            .await;
        assert_eq!(
            pw_resp.status_code(),
            200,
            "reset password failed: {}",
            pw_resp.text()
        );

        (user_id, username, password)
    }

    async fn login_attempt_in_realm(
        server: &TestServer,
        realm_name: &str,
        username: &str,
        password: &str,
    ) -> TestResponse {
        server
            .post(&format!(
                "/realms/{}/protocol/openid-connect/token",
                realm_name
            ))
            .form(&[
                ("grant_type", "password"),
                ("client_id", "admin-cli"),
                ("username", username),
                ("password", password),
            ])
            .await
    }

    /// A newly created realm keeps the existing default lockout settings.
    #[test]
    #[ignore = "requires PostgreSQL — run: cargo test -p ferriskey-api --test account_lockout_test -- --ignored"]
    fn default_realm_settings_preserve_existing_lockout_behaviour() {
        let server = make_server();
        rt().block_on(async {
            let admin_token = get_admin_token(&server).await;
            let realm_name = create_isolated_realm(&server, &admin_token).await;

            let resp = server
                .get(&format!("/realms/{}/users/@me/realms/settings", realm_name))
                .add_header("Authorization", auth_header(&admin_token))
                .await;
            assert_eq!(
                resp.status_code(),
                200,
                "get settings failed: {}",
                resp.text()
            );
            let settings: Value = resp.json();

            assert_eq!(settings["lockout_threshold"], 10);
            assert_eq!(settings["lockout_duration_seconds"], 900);
            assert_eq!(settings["lockout_wait_increment_seconds"], 0);
            assert!(settings["lockout_max_wait_seconds"].is_null());
            assert!(settings["failure_window_seconds"].is_null());
            assert_eq!(settings["permanent_lockout_after"], 0);
            assert!(settings["lock_window_seconds"].is_null());
        });
    }

    /// Realm settings validation enforces lockout_max_wait_seconds >=
    /// lockout_duration_seconds (including across partial updates) and rejects
    /// invalid negative / zero values.
    #[test]
    #[ignore = "requires PostgreSQL — run: cargo test -p ferriskey-api --test account_lockout_test -- --ignored"]
    fn realm_settings_validates_lockout_ceiling_and_partial_updates() {
        let server = make_server();
        rt().block_on(async {
            let admin_token = get_admin_token(&server).await;
            let realm_name = create_isolated_realm(&server, &admin_token).await;

            // Default duration is 900s: setting max_wait = 300s must fail with 400.
            let bad_ceiling = server
                .put(&format!("/realms/{}/settings", realm_name))
                .add_header("Authorization", auth_header(&admin_token))
                .json(&json!({ "lockout_max_wait_seconds": 300 }))
                .await;
            assert_eq!(
                bad_ceiling.status_code(),
                400,
                "max_wait < existing duration must be rejected: {}",
                bad_ceiling.text()
            );

            // Setting duration=60, increment=60, max_wait=180 succeeds.
            let ok = server
                .put(&format!("/realms/{}/settings", realm_name))
                .add_header("Authorization", auth_header(&admin_token))
                .json(&json!({
                    "lockout_duration_seconds": 60,
                    "lockout_wait_increment_seconds": 60,
                    "lockout_max_wait_seconds": 180,
                    "failure_window_seconds": 600,
                    "permanent_lockout_after": 3,
                    "lock_window_seconds": 3600
                }))
                .await;
            assert_eq!(
                ok.status_code(),
                200,
                "valid policy update failed: {}",
                ok.text()
            );

            // Partial update raising duration above stored max_wait (180) must fail.
            let bad_partial = server
                .put(&format!("/realms/{}/settings", realm_name))
                .add_header("Authorization", auth_header(&admin_token))
                .json(&json!({ "lockout_duration_seconds": 300 }))
                .await;
            assert_eq!(
                bad_partial.status_code(),
                400,
                "raising duration above stored max_wait must be rejected: {}",
                bad_partial.text()
            );

            // Zero failure_window_seconds must fail.
            let bad_window = server
                .put(&format!("/realms/{}/settings", realm_name))
                .add_header("Authorization", auth_header(&admin_token))
                .json(&json!({ "failure_window_seconds": 0 }))
                .await;
            assert_eq!(
                bad_window.status_code(),
                400,
                "zero failure_window must fail"
            );

            // Clearing nullable fields with explicit null succeeds.
            let cleared = server
                .put(&format!("/realms/{}/settings", realm_name))
                .add_header("Authorization", auth_header(&admin_token))
                .json(&json!({
                    "lockout_max_wait_seconds": null,
                    "failure_window_seconds": null,
                    "lock_window_seconds": null
                }))
                .await;
            assert_eq!(
                cleared.status_code(),
                200,
                "clearing nullable fields failed: {}",
                cleared.text()
            );

            let settings: Value = server
                .get(&format!("/realms/{}/users/@me/realms/settings", realm_name))
                .add_header("Authorization", auth_header(&admin_token))
                .await
                .json();
            assert!(settings["lockout_max_wait_seconds"].is_null());
            assert!(settings["failure_window_seconds"].is_null());
            assert!(settings["lock_window_seconds"].is_null());
        });
    }

    /// Full end-to-end progressive backoff + permanent lockout flow:
    /// - Wait grows linearly and clamps at `lockout_max_wait_seconds`.
    /// - After `permanent_lockout_after` temporary locks, the next lock is permanent.
    /// - External login error is identical to a temporary lock.
    /// - Existing sessions (refresh tokens) stay intact on permanent lock.
    /// - `account_lock_started`, `account_lock_permanent`, `account_unlocked`
    ///   security events and `user.locked` / `user.unlocked` webhooks fire.
    /// - Admin `POST .../users/{id}/unlock` clears permanent lock & all counters.
    #[test]
    #[ignore = "requires PostgreSQL — run: cargo test -p ferriskey-api --test account_lockout_test -- --ignored"]
    fn progressive_backoff_permanent_lockout_events_webhooks_sessions_and_unlock() {
        let server = make_server();
        rt().block_on(async {
            let admin_token = get_admin_token(&server).await;
            let realm_name = create_isolated_realm(&server, &admin_token).await;

            // Configure progressive backoff + permanent lock after 3 temporary locks.
            let update_resp = server
                .put(&format!("/realms/{}/settings", realm_name))
                .add_header("Authorization", auth_header(&admin_token))
                .json(&json!({
                    "lockout_threshold": 2,
                    "lockout_duration_seconds": 60,
                    "lockout_wait_increment_seconds": 60,
                    "lockout_max_wait_seconds": 150,
                    "failure_window_seconds": 600,
                    "permanent_lockout_after": 3,
                    "lock_window_seconds": 3600
                }))
                .await;
            assert_eq!(
                update_resp.status_code(),
                200,
                "configure progressive lockout failed: {}",
                update_resp.text()
            );

            // Subscribe a webhook to user.locked and user.unlocked.
            let webhook_resp = server
                .post(&format!("/realms/{}/webhooks", realm_name))
                .add_header("Authorization", auth_header(&admin_token))
                .json(&json!({
                    "name": "lockout-alerts",
                    "endpoint": "https://hooks.example.com/lockout",
                    "subscribers": ["user.locked", "user.unlocked"]
                }))
                .await;
            assert_eq!(
                webhook_resp.status_code(),
                200,
                "create webhook failed: {}",
                webhook_resp.text()
            );
            let webhook_body: Value = webhook_resp.json();
            let webhook_id = webhook_body["data"]["id"]
                .as_str()
                .expect("webhook id")
                .to_string();

            let (user_id, username, password) =
                create_victim_in_realm(&server, &admin_token, &realm_name).await;
            let uid = Uuid::parse_str(&user_id).expect("victim uuid");

            // Sign in once before locking to obtain a live refresh token (existing session).
            let initial_login =
                login_attempt_in_realm(&server, &realm_name, &username, &password).await;
            assert_eq!(initial_login.status_code(), 200);
            let initial_tokens: Value = initial_login.json();
            let refresh_token = initial_tokens["refresh_token"]
                .as_str()
                .expect("refresh_token present")
                .to_string();

            // Helper to fetch user JSON from admin API.
            let fetch_user = || async {
                let r = server
                    .get(&format!("/realms/{}/users/{}", realm_name, user_id))
                    .add_header("Authorization", auth_header(&admin_token))
                    .await;
                assert_eq!(r.status_code(), 200);
                let body: Value = r.json();
                body["data"].clone()
            };

            // Lock #1: 60s
            for _ in 0..2 {
                let _ = login_attempt_in_realm(&server, &realm_name, &username, "bad").await;
            }
            let u1 = fetch_user().await;
            assert_eq!(u1["consecutive_lockouts"], 1);
            assert_eq!(u1["permanently_locked"], false);
            let locked_until_1: chrono::DateTime<chrono::Utc> = u1["locked_until"]
                .as_str()
                .expect("locked_until set")
                .parse()
                .expect("valid timestamp");
            let remaining_1 = (locked_until_1 - chrono::Utc::now()).num_seconds();
            assert!(
                (45..=65).contains(&remaining_1),
                "expected ~60s wait on 1st lock, got {remaining_1}s"
            );

            // Capture temporary lock external response for exact comparison.
            let temp_locked_resp =
                login_attempt_in_realm(&server, &realm_name, &username, &password).await;
            assert!(is_refused(&temp_locked_resp));
            let temp_locked_status = temp_locked_resp.status_code();
            let temp_locked_body: Value = temp_locked_resp.json();

            // Expire lock #1 and trip lock #2: 120s
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "UPDATE users SET locked_until = now() - interval '1 second' WHERE id = '{}'",
                uid
            )))
            .execute(&shared_ctx().pool)
            .await
            .expect("expire lock 1");
            for _ in 0..2 {
                let _ = login_attempt_in_realm(&server, &realm_name, &username, "bad").await;
            }
            let u2 = fetch_user().await;
            assert_eq!(u2["consecutive_lockouts"], 2);
            assert_eq!(u2["permanently_locked"], false);
            let locked_until_2: chrono::DateTime<chrono::Utc> = u2["locked_until"]
                .as_str()
                .expect("locked_until set")
                .parse()
                .expect("valid timestamp");
            let remaining_2 = (locked_until_2 - chrono::Utc::now()).num_seconds();
            assert!(
                (105..=125).contains(&remaining_2),
                "expected ~120s wait on 2nd lock, got {remaining_2}s"
            );

            // Expire lock #2 and trip lock #3: capped at 150s (max_wait_seconds)
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "UPDATE users SET locked_until = now() - interval '1 second' WHERE id = '{}'",
                uid
            )))
            .execute(&shared_ctx().pool)
            .await
            .expect("expire lock 2");
            for _ in 0..2 {
                let _ = login_attempt_in_realm(&server, &realm_name, &username, "bad").await;
            }
            let u3 = fetch_user().await;
            assert_eq!(u3["consecutive_lockouts"], 3);
            assert_eq!(u3["permanently_locked"], false);
            let locked_until_3: chrono::DateTime<chrono::Utc> = u3["locked_until"]
                .as_str()
                .expect("locked_until set")
                .parse()
                .expect("valid timestamp");
            let remaining_3 = (locked_until_3 - chrono::Utc::now()).num_seconds();
            assert!(
                (135..=155).contains(&remaining_3),
                "expected ~150s capped wait on 3rd lock, got {remaining_3}s"
            );

            // Expire lock #3 and trip lock #4: PERMANENT LOCK!
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "UPDATE users SET locked_until = now() - interval '1 second' WHERE id = '{}'",
                uid
            )))
            .execute(&shared_ctx().pool)
            .await
            .expect("expire lock 3");
            for _ in 0..2 {
                let _ = login_attempt_in_realm(&server, &realm_name, &username, "bad").await;
            }
            let u4 = fetch_user().await;
            assert_eq!(u4["permanently_locked"], true);
            assert!(u4["permanently_locked_at"].as_str().is_some());
            assert!(
                u4["locked_until"].is_null(),
                "permanent lock must use dedicated state, not far-future locked_until"
            );

            // Permanent lock external response MUST be identical to temporary lock!
            let perm_locked_resp =
                login_attempt_in_realm(&server, &realm_name, &username, &password).await;
            assert_eq!(perm_locked_resp.status_code(), temp_locked_status);
            assert_eq!(perm_locked_resp.json::<Value>(), temp_locked_body);

            // Existing session / refresh token MUST stay intact on permanent lock!
            let refresh_resp = server
                .post(&format!(
                    "/realms/{}/protocol/openid-connect/token",
                    realm_name
                ))
                .form(&[
                    ("grant_type", "refresh_token"),
                    ("client_id", "admin-cli"),
                    ("refresh_token", &refresh_token),
                ])
                .await;
            assert_eq!(
                refresh_resp.status_code(),
                200,
                "existing refresh token must remain valid on permanent lock: {}",
                refresh_resp.text()
            );

            // Admin unlock clears permanent lock and all counters/windows.
            let unlock_resp = server
                .post(&format!("/realms/{}/users/{}/unlock", realm_name, user_id))
                .add_header("Authorization", auth_header(&admin_token))
                .await;
            assert_eq!(unlock_resp.status_code(), 204);

            // A second idempotent unlock on the already-unlocked user must still return 204
            // without emitting duplicate account_unlocked events or user.unlocked webhooks.
            let second_unlock = server
                .post(&format!("/realms/{}/users/{}/unlock", realm_name, user_id))
                .add_header("Authorization", auth_header(&admin_token))
                .await;
            assert_eq!(second_unlock.status_code(), 204);

            let unlocked = fetch_user().await;
            assert_eq!(unlocked["permanently_locked"], false);
            assert!(unlocked["permanently_locked_at"].is_null());
            assert!(unlocked["locked_until"].is_null());
            assert_eq!(unlocked["failed_login_attempts"], 0);
            assert!(unlocked["first_failed_login_at"].is_null());
            assert_eq!(unlocked["consecutive_lockouts"], 0);
            assert!(unlocked["first_lockout_at"].is_null());

            // Login succeeds after unlock.
            let after_unlock =
                login_attempt_in_realm(&server, &realm_name, &username, &password).await;
            assert_eq!(
                after_unlock.status_code(),
                200,
                "login must succeed after admin unlock: {}",
                after_unlock.text()
            );

            // Verify SeaWatch security events: account_lock_started, account_lock_permanent, account_unlocked.
            let events_resp = server
                .get(&format!(
                    "/realms/{}/seawatch/v1/security-events?limit=100",
                    realm_name
                ))
                .add_header("Authorization", auth_header(&admin_token))
                .await;
            assert_eq!(events_resp.status_code(), 200);
            let events_body: Value = events_resp.json();
            let events = events_body["data"].as_array().expect("events array");
            let lock_started_count = events
                .iter()
                .filter(|e| e["event_type"] == "account_lock_started")
                .count();
            let lock_permanent_count = events
                .iter()
                .filter(|e| e["event_type"] == "account_lock_permanent")
                .count();
            let unlocked_count = events
                .iter()
                .filter(|e| e["event_type"] == "account_unlocked")
                .count();
            assert_eq!(
                lock_started_count, 3,
                "expected 3 account_lock_started events"
            );
            assert_eq!(
                lock_permanent_count, 1,
                "expected 1 account_lock_permanent event"
            );
            assert_eq!(unlocked_count, 1, "expected 1 account_unlocked event");

            // Check account_lock_started details carry locked_until and duration_seconds.
            let started = events
                .iter()
                .find(|e| e["event_type"] == "account_lock_started")
                .expect("account_lock_started event");
            assert!(started["details"]["locked_until"].as_str().is_some());
            assert!(started["details"]["duration_seconds"].as_i64().is_some());

            // Verify webhook deliveries were enqueued for user.locked and user.unlocked.
            let deliveries_resp = server
                .get(&format!(
                    "/realms/{}/webhooks/{}/deliveries?limit=50",
                    realm_name, webhook_id
                ))
                .add_header("Authorization", auth_header(&admin_token))
                .await;
            assert_eq!(deliveries_resp.status_code(), 200);
            let deliveries_body: Value = deliveries_resp.json();
            let deliveries = deliveries_body["data"]
                .as_array()
                .expect("deliveries array");
            let locked_deliveries = deliveries
                .iter()
                .filter(|d| d["event"] == "user.locked")
                .count();
            let unlocked_deliveries = deliveries
                .iter()
                .filter(|d| d["event"] == "user.unlocked")
                .count();
            assert_eq!(
                locked_deliveries, 4,
                "expected 4 user.locked webhook deliveries (3 temporary + 1 permanent)"
            );
            assert_eq!(
                unlocked_deliveries, 1,
                "expected 1 user.unlocked webhook delivery"
            );
        });
    }

    /// Realm export and import round-trips all 5 new lockout settings verbatim.
    #[test]
    #[ignore = "requires PostgreSQL — run: cargo test -p ferriskey-api --test account_lockout_test -- --ignored"]
    fn realm_export_and_import_preserves_progressive_lockout_settings() {
        let server = make_server();
        rt().block_on(async {
            let admin_token = get_admin_token(&server).await;
            let realm_name = create_isolated_realm(&server, &admin_token).await;

            let update = server
                .put(&format!("/realms/{}/settings", realm_name))
                .add_header("Authorization", auth_header(&admin_token))
                .json(&json!({
                    "lockout_threshold": 4,
                    "lockout_duration_seconds": 120,
                    "lockout_wait_increment_seconds": 90,
                    "lockout_max_wait_seconds": 1800,
                    "failure_window_seconds": 900,
                    "permanent_lockout_after": 5,
                    "lock_window_seconds": 7200
                }))
                .await;
            assert_eq!(update.status_code(), 200);

            let export = server
                .post(&format!("/realms/{}/export", realm_name))
                .add_header("Authorization", auth_header(&admin_token))
                .add_header(
                    "X-Ferriskey-Bundle-Passphrase",
                    HeaderValue::from_static("correct-horse-battery-staple-2218"),
                )
                .await;
            assert_eq!(
                export.status_code(),
                200,
                "export failed: {}",
                export.text()
            );
            let bundle_bytes = export.into_bytes();

            let delete = server
                .delete(&format!("/realms/{}", realm_name))
                .add_header("Authorization", auth_header(&admin_token))
                .await;
            assert!(
                delete.status_code().is_success(),
                "delete realm failed: {}",
                delete.text()
            );

            let import = server
                .post("/realms/import")
                .add_header("Authorization", auth_header(&admin_token))
                .add_header(
                    "X-Ferriskey-Bundle-Passphrase",
                    HeaderValue::from_static("correct-horse-battery-staple-2218"),
                )
                .bytes(bundle_bytes)
                .await;
            assert!(
                import.status_code().is_success(),
                "import failed ({}): {}",
                import.status_code(),
                import.text()
            );

            let restored: Value = server
                .get(&format!("/realms/{}/users/@me/realms/settings", realm_name))
                .add_header("Authorization", auth_header(&admin_token))
                .await
                .json();
            assert_eq!(restored["lockout_threshold"], 4);
            assert_eq!(restored["lockout_duration_seconds"], 120);
            assert_eq!(restored["lockout_wait_increment_seconds"], 90);
            assert_eq!(restored["lockout_max_wait_seconds"], 1800);
            assert_eq!(restored["failure_window_seconds"], 900);
            assert_eq!(restored["permanent_lockout_after"], 5);
            assert_eq!(restored["lock_window_seconds"], 7200);
        });
    }

    /// Concurrent partial settings updates must never leave
    /// `lockout_max_wait_seconds < lockout_duration_seconds` in the database.
    #[test]
    #[ignore = "requires PostgreSQL — run: cargo test -p ferriskey-api --test account_lockout_test -- --ignored"]
    fn concurrent_partial_lockout_setting_updates_never_break_cross_field_invariant() {
        let server = make_server();
        rt().block_on(async {
            let admin_token = get_admin_token(&server).await;
            let realm_name = create_isolated_realm(&server, &admin_token).await;

            // Seed a valid baseline: duration = 60, max_wait = 600.
            let seed = server
                .put(&format!("/realms/{}/settings", realm_name))
                .add_header("Authorization", auth_header(&admin_token))
                .json(&json!({
                    "lockout_duration_seconds": 60,
                    "lockout_max_wait_seconds": 600
                }))
                .await;
            assert_eq!(seed.status_code(), 200);

            // Race raising duration to 500 against lowering max_wait to 300.
            // Whichever commits first succeeds; the second must observe the committed row
            // under lock and be rejected with 400 InvalidLockoutPolicy.
            let raise_duration = server
                .put(&format!("/realms/{}/settings", realm_name))
                .add_header("Authorization", auth_header(&admin_token))
                .json(&json!({ "lockout_duration_seconds": 500 }));
            let lower_max_wait = server
                .put(&format!("/realms/{}/settings", realm_name))
                .add_header("Authorization", auth_header(&admin_token))
                .json(&json!({ "lockout_max_wait_seconds": 300 }));

            let (r1, r2) = tokio::join!(raise_duration, lower_max_wait);
            let statuses = [r1.status_code().as_u16(), r2.status_code().as_u16()];
            assert!(
                statuses.contains(&200) && statuses.contains(&400),
                "one racing partial update must succeed (200) and the conflicting one must fail (400), got {statuses:?}"
            );

            let final_settings: Value = server
                .get(&format!("/realms/{}/users/@me/realms/settings", realm_name))
                .add_header("Authorization", auth_header(&admin_token))
                .await
                .json();
            let duration = final_settings["lockout_duration_seconds"]
                .as_i64()
                .expect("duration");
            let max_wait = final_settings["lockout_max_wait_seconds"]
                .as_i64()
                .expect("max_wait");
            assert!(
                max_wait >= duration,
                "stored settings must always satisfy max_wait ({max_wait}) >= duration ({duration})"
            );
        });
    }
}
