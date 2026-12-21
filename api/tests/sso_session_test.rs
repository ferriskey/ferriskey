#[cfg(test)]
mod tests {
    use ferriskey_core::domain::common::PasswordHashingCost;
    use std::{env, sync::Arc};

    use axum::Router;
    use axum_test::TestServer;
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
    use serde_json::json;
    use sqlx::{Executor, PgPool};
    use uuid::Uuid;

    const WEBAPP_URL: &str = "http://localhost:5555";
    const SEEDED_CLIENT_ID: &str = "ferriskey-admin";
    const SURVEY_CLIENT_ID: &str = "survey-app";
    const SURVEY_REDIRECT_URI: &str = "https://survey.example.com/oidc/callback";
    const S256_CHALLENGE: &str = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
    const OTP_USERNAME: &str = "otp-user";
    const OTP_SECRET: &str = "JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP";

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
        app: std::sync::Mutex<Router>,
        realm_name: String,
        pool: PgPool,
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

    fn shared_ctx() -> &'static SharedContext {
        CTX.get_or_init(|| match tokio::runtime::Handle::try_current() {
            Ok(handle) => tokio::task::block_in_place(|| handle.block_on(init_shared_ctx())),
            Err(_) => rt().block_on(init_shared_ctx()),
        })
    }

    async fn init_shared_ctx() -> SharedContext {
        let db_host = env_or("DATABASE_HOST", "localhost");
        let db_port = env_u16_or("DATABASE_PORT", 5432);
        let db_name = env_or("DATABASE_NAME", "ferriskey");
        let db_user = env_or("DATABASE_USER", "ferriskey");
        let db_password = env_or("DATABASE_PASSWORD", "ferriskey");

        let schema = format!("sso_session_test_{}", Uuid::new_v4().simple());

        let admin_url = format!(
            "postgres://{}:{}@{}:{}/{}",
            db_user, db_password, db_host, db_port, db_name
        );

        let admin_pool = PgPool::connect(&admin_url)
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

        let pool = PgPool::connect(&schema_url)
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
            webapp_url: WEBAPP_URL.to_string(),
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

        let realm_name = format!("realm-{}", Uuid::new_v4().simple());

        service
            .initialize_application(StartupConfig {
                webapp_url: WEBAPP_URL.to_string(),
                master_realm_name: realm_name.clone(),
                admin_username: "admin".to_string(),
                admin_password: "admin".to_string(),
                admin_email: "admin@test.local".to_string(),
                default_client_id: SEEDED_CLIENT_ID.to_string(),
            })
            .await
            .expect("initialize application");

        seed_survey_client(&pool, &realm_name).await;
        seed_otp_user(&pool).await;
        seed_no_credential_user(&pool).await;

        let args = Arc::new(Args::default());
        let state = AppState::new(args, service);
        let app = router(state).expect("build router");

        SharedContext {
            app: std::sync::Mutex::new(app),
            realm_name,
            pool,
        }
    }

    async fn seed_survey_client(pool: &PgPool, realm_name: &str) {
        let client_uuid = Uuid::new_v4();

        sqlx::query(
            "INSERT INTO clients (id, realm_id, name, client_id, secret, enabled, protocol, \
             public_client, service_account_enabled, client_type, require_pkce) \
             SELECT $1, r.id, 'Survey', $2, 'survey-secret', TRUE, 'openid-connect', \
             FALSE, FALSE, 'confidential', FALSE \
             FROM realms r WHERE r.name = $3",
        )
        .bind(client_uuid)
        .bind(SURVEY_CLIENT_ID)
        .bind(realm_name)
        .execute(pool)
        .await
        .expect("insert survey client");

        sqlx::query(
            "INSERT INTO redirect_uris (id, client_id, value, enabled) VALUES ($1, $2, $3, TRUE)",
        )
        .bind(Uuid::new_v4())
        .bind(client_uuid)
        .bind(SURVEY_REDIRECT_URI)
        .execute(pool)
        .await
        .expect("insert survey redirect uri");
    }

    /// A second account signing in with a password and an OTP. It is cloned
    /// from `admin` (same password) so the suite needs no user API, and kept
    /// apart so the OTP never gets in the way of the tests signing in as admin.
    async fn seed_otp_user(pool: &PgPool) {
        let otp_user_id = Uuid::new_v4();
        let mut tx = pool.begin().await.expect("begin seeding the otp user");

        for statement in [
            "CREATE TEMP TABLE otp_user ON COMMIT DROP AS \
             SELECT * FROM users WHERE username = 'admin'",
            "UPDATE otp_user SET id = $1, username = 'otp-user', email = 'otp@test.local'",
            "INSERT INTO users SELECT * FROM otp_user",
            "CREATE TEMP TABLE otp_password ON COMMIT DROP AS \
             SELECT c.* FROM credentials c JOIN users u ON u.id = c.user_id \
             WHERE u.username = 'admin' AND c.credential_type = 'password'",
            "UPDATE otp_password SET id = gen_random_uuid(), user_id = $1",
            "INSERT INTO credentials SELECT * FROM otp_password",
        ] {
            let query = sqlx::query(statement);
            let query = if statement.contains("$1") {
                query.bind(otp_user_id)
            } else {
                query
            };
            query
                .execute(&mut *tx)
                .await
                .unwrap_or_else(|e| panic!("seed the otp user ({statement}): {e}"));
        }

        sqlx::query(
            "INSERT INTO credentials (id, credential_type, user_id, secret_data, \
             credential_data, user_label) \
             VALUES ($1, 'otp', $2, $3, '{}'::jsonb, 'test-authenticator')",
        )
        .bind(Uuid::new_v4())
        .bind(otp_user_id)
        .bind(OTP_SECRET)
        .execute(&mut *tx)
        .await
        .expect("enrol the otp user's authenticator");

        tx.commit().await.expect("commit the otp user");
    }

    async fn seed_no_credential_user(pool: &PgPool) {
        let user_id = Uuid::new_v4();
        let mut tx = pool
            .begin()
            .await
            .expect("begin seeding the no_credential user");

        for statement in [
            "CREATE TEMP TABLE nocred_user ON COMMIT DROP AS \
             SELECT * FROM users WHERE username = 'admin'",
            "UPDATE nocred_user SET id = $1, username = 'nocred-user', email = 'nocred@test.local'",
            "INSERT INTO users SELECT * FROM nocred_user",
        ] {
            let query = sqlx::query(statement);
            let query = if statement.contains("$1") {
                query.bind(user_id)
            } else {
                query
            };
            query
                .execute(&mut *tx)
                .await
                .unwrap_or_else(|e| panic!("seed the no_credential user ({statement}): {e}"));
        }

        tx.commit().await.expect("commit the no_credential user");
    }

    fn totp_code_for(secret_base32: &str) -> String {
        use hmac::{Hmac, KeyInit, Mac};
        use sha1::Sha1;

        let secret = base32::decode(base32::Alphabet::Rfc4648 { padding: false }, secret_base32)
            .expect("the enrolled secret decodes as base32");
        let counter = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system time after the unix epoch")
            .as_secs()
            / 30;

        let mut mac = Hmac::<Sha1>::new_from_slice(&secret).expect("hmac accepts any key length");
        mac.update(&counter.to_be_bytes());
        let digest = mac.finalize().into_bytes();

        let offset = (digest[19] & 0x0f) as usize;
        let truncated = ((digest[offset] as u32 & 0x7f) << 24)
            | ((digest[offset + 1] as u32) << 16)
            | ((digest[offset + 2] as u32) << 8)
            | (digest[offset + 3] as u32);

        format!("{:06}", truncated % 1_000_000)
    }

    fn make_server() -> TestServer {
        let app = shared_ctx()
            .app
            .lock()
            .expect("router mutex poisoned")
            .clone();
        TestServer::new(app).expect("create test server")
    }

    fn realm() -> &'static str {
        shared_ctx().realm_name.as_str()
    }

    fn issuer_param() -> String {
        urlencoding::encode(&format!("http://localhost/realms/{}", realm())).into_owned()
    }

    static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn serial() -> std::sync::MutexGuard<'static, ()> {
        SERIAL
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    async fn set_admin_enabled(enabled: bool) {
        sqlx::query("UPDATE users SET enabled = $1 WHERE username = 'admin'")
            .bind(enabled)
            .execute(&shared_ctx().pool)
            .await
            .expect("update admin enabled");
    }

    async fn set_user_registration(enabled: bool) {
        sqlx::query(
            "UPDATE realm_settings SET user_registration_enabled = $1 \
             WHERE realm_id = (SELECT id FROM realms WHERE name = $2)",
        )
        .bind(enabled)
        .bind(realm())
        .execute(&shared_ctx().pool)
        .await
        .expect("update user registration");
    }

    async fn count_sso_login_events() -> i64 {
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM security_events \
             WHERE event_type = 'login_success' AND details->>'method' = 'sso_session'",
        )
        .fetch_one(&shared_ctx().pool)
        .await
        .expect("count sso login events")
    }

    async fn count_admin_sessions() -> i64 {
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM user_sessions s \
             JOIN users u ON u.id = s.user_id WHERE u.username = 'admin'",
        )
        .fetch_one(&shared_ctx().pool)
        .await
        .expect("count admin sessions")
    }

    async fn start_console_authorization(server: &TestServer) -> axum_test::TestResponse {
        let response = server
            .get(&format!("/realms/{}/protocol/openid-connect/auth", realm()))
            .add_query_param("response_type", "code")
            .add_query_param("client_id", SEEDED_CLIENT_ID)
            .add_query_param(
                "redirect_uri",
                format!("{WEBAPP_URL}/realms/{}/authentication/callback", realm()).as_str(),
            )
            .add_query_param("scope", "openid")
            .add_query_param("state", "st")
            .add_query_param("code_challenge", S256_CHALLENGE)
            .add_query_param("code_challenge_method", "S256")
            .await;

        let status = response.status_code().as_u16();
        assert!(
            (300..=399).contains(&status),
            "expected a redirect from /auth, got {status}: {}",
            response.text()
        );

        response
    }

    async fn start_survey_authorization(
        server: &TestServer,
        sso_cookie: Option<&str>,
    ) -> axum_test::TestResponse {
        let mut request = server
            .get(&format!("/realms/{}/protocol/openid-connect/auth", realm()))
            .add_query_param("response_type", "code")
            .add_query_param("client_id", SURVEY_CLIENT_ID)
            .add_query_param("redirect_uri", SURVEY_REDIRECT_URI)
            .add_query_param("scope", "openid")
            .add_query_param("state", "survey-state");

        if let Some(value) = sso_cookie {
            request = request.add_header(
                "Cookie",
                axum::http::HeaderValue::from_str(&format!("FERRISKEY_SSO={value}"))
                    .expect("cookie header"),
            );
        }

        request.await
    }

    fn location_of(response: &axum_test::TestResponse) -> String {
        response
            .headers()
            .get("location")
            .expect("a redirect must carry a Location header")
            .to_str()
            .expect("Location must be readable")
            .to_string()
    }

    async fn sign_in(server: &TestServer) -> String {
        let authorize = start_console_authorization(server).await;

        let login = server
            .post(&format!("/realms/{}/login-actions/authenticate", realm()))
            .add_cookie(authorize.cookie("FERRISKEY_SESSION"))
            .add_query_param("client_id", SEEDED_CLIENT_ID)
            .json(&json!({ "username": "admin", "password": "admin" }))
            .await;

        assert_eq!(
            login.status_code(),
            200,
            "the login must succeed: {}",
            login.text()
        );

        login.cookie("FERRISKEY_SSO").value().to_string()
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test sso_session_test -- --ignored"]
    fn a_second_application_signs_in_from_the_session_cookie() {
        let _serial = serial();
        rt().block_on(async {
            set_admin_enabled(true).await;
            let server = make_server();
            let sso = sign_in(&server).await;

            let survey = start_survey_authorization(&server, Some(&sso)).await;
            let location = location_of(&survey);

            assert!(
                location.starts_with(SURVEY_REDIRECT_URI),
                "SSO must send the browser back to the application, not to the login page: {location}"
            );
            assert!(
                location.contains("code="),
                "the redirect must carry an authorization code: {location}"
            );
            assert!(
                location.contains("state=survey-state"),
                "the state must survive the round trip: {location}"
            );
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test sso_session_test -- --ignored"]
    fn the_login_hands_the_browser_an_opaque_session_cookie() {
        let _serial = serial();
        rt().block_on(async {
            set_admin_enabled(true).await;
            let server = make_server();
            let authorize = start_console_authorization(&server).await;

            let login = server
                .post(&format!("/realms/{}/login-actions/authenticate", realm()))
                .add_cookie(authorize.cookie("FERRISKEY_SESSION"))
                .add_query_param("client_id", SEEDED_CLIENT_ID)
                .json(&json!({ "username": "admin", "password": "admin" }))
                .await;

            let raw = login
                .headers()
                .get_all("set-cookie")
                .iter()
                .filter_map(|v| v.to_str().ok())
                .find(|v| v.starts_with("FERRISKEY_SSO="))
                .expect("the login must hand back an SSO cookie")
                .to_string();

            assert!(
                raw.contains("HttpOnly"),
                "the cookie must be HttpOnly: {raw}"
            );
            let value = login.cookie("FERRISKEY_SSO").value().to_string();
            assert_eq!(
                value.split('.').count(),
                1,
                "the cookie must not be a JWT: {value}"
            );
            assert!(
                value.len() >= 32,
                "the cookie must be hard to guess: {value}"
            );

            let session_ids = sqlx::query_scalar::<_, Uuid>(
                "SELECT s.id FROM user_sessions s JOIN users u ON u.id = s.user_id \
                 WHERE u.username = 'admin'",
            )
            .fetch_all(&shared_ctx().pool)
            .await
            .expect("read admin sessions");

            assert!(
                !session_ids.iter().any(|id| id.to_string() == value),
                "the cookie must not be the session id: {value}"
            );
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test sso_session_test -- --ignored"]
    fn the_second_application_joins_the_session_instead_of_opening_another() {
        let _serial = serial();
        rt().block_on(async {
            set_admin_enabled(true).await;
            let server = make_server();
            let sso = sign_in(&server).await;

            let before = count_admin_sessions().await;

            let survey = start_survey_authorization(&server, Some(&sso)).await;
            assert!(
                location_of(&survey).starts_with(SURVEY_REDIRECT_URI),
                "pre-condition: SSO must succeed"
            );

            assert_eq!(
                count_admin_sessions().await,
                before,
                "resuming a session must not open a second one for the same sign-in"
            );
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test sso_session_test -- --ignored"]
    fn resuming_a_session_is_recorded_as_a_login() {
        let _serial = serial();
        rt().block_on(async {
            set_admin_enabled(true).await;
            let server = make_server();
            let sso = sign_in(&server).await;

            let before = count_sso_login_events().await;

            let survey = start_survey_authorization(&server, Some(&sso)).await;
            assert!(
                location_of(&survey).starts_with(SURVEY_REDIRECT_URI),
                "pre-condition: SSO must succeed"
            );

            assert_eq!(
                count_sso_login_events().await,
                before + 1,
                "an SSO login must leave a trace in the audit log"
            );
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test sso_session_test -- --ignored"]
    fn a_disabled_user_cannot_resume_a_session() {
        let _serial = serial();
        rt().block_on(async {
            set_admin_enabled(true).await;
            let server = make_server();
            let sso = sign_in(&server).await;

            set_admin_enabled(false).await;

            let survey = start_survey_authorization(&server, Some(&sso)).await;
            set_admin_enabled(true).await;

            let location = location_of(&survey);

            assert!(
                !location.starts_with(SURVEY_REDIRECT_URI),
                "a disabled account must not walk away with an authorization code: {location}"
            );
            assert!(
                location.starts_with(WEBAPP_URL),
                "the browser must land on the login page instead: {location}"
            );
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test sso_session_test -- --ignored"]
    fn an_unknown_session_falls_back_to_the_login_page() {
        let _serial = serial();
        rt().block_on(async {
            let server = make_server();

            let survey =
                start_survey_authorization(&server, Some(&Uuid::new_v4().to_string())).await;
            let location = location_of(&survey);

            assert!(
                location.starts_with(WEBAPP_URL),
                "an unknown session must land on the login page: {location}"
            );
            assert!(
                location.contains("session_expired=1"),
                "the login page should say why the user is seeing it again: {location}"
            );
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test sso_session_test -- --ignored"]
    fn no_cookie_means_the_ordinary_login_page() {
        let _serial = serial();
        rt().block_on(async {
            let server = make_server();

            let survey = start_survey_authorization(&server, None).await;
            let location = location_of(&survey);

            assert!(
                location.starts_with(WEBAPP_URL),
                "the browser must land on the login page: {location}"
            );
            assert!(
                !location.contains("session_expired=1"),
                "a first visit is not an expired session: {location}"
            );
        });
    }

    fn code_of(location: &str) -> String {
        location
            .split_once('?')
            .map(|(_, query)| query)
            .unwrap_or_default()
            .split('&')
            .find_map(|pair| pair.strip_prefix("code="))
            .expect("the redirect must carry an authorization code")
            .to_string()
    }

    /// Sign in, then let the survey application obtain a code from the SSO
    /// session, returning that code unexchanged.
    async fn survey_code_from_sso(server: &TestServer) -> String {
        let sso = sign_in(server).await;
        let survey = start_survey_authorization(server, Some(&sso)).await;
        let location = location_of(&survey);
        assert!(
            location.starts_with(SURVEY_REDIRECT_URI),
            "pre-condition: SSO must succeed: {location}"
        );
        code_of(&location)
    }

    async fn exchange_survey_code(server: &TestServer, code: &str) -> axum_test::TestResponse {
        server
            .post(&format!(
                "/realms/{}/protocol/openid-connect/token",
                realm()
            ))
            .form(&[
                ("grant_type", "authorization_code"),
                ("client_id", SURVEY_CLIENT_ID),
                ("client_secret", "survey-secret"),
                ("code", code),
                ("redirect_uri", SURVEY_REDIRECT_URI),
            ])
            .await
    }

    async fn bound_session_query(sql: &str, code: &str) {
        let affected = sqlx::query(sqlx::AssertSqlSafe(sql.to_owned()))
            .bind(code)
            .execute(&shared_ctx().pool)
            .await
            .expect("alter the session bound to the code")
            .rows_affected();
        assert_eq!(affected, 1, "the code must be bound to exactly one session");
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test sso_session_test -- --ignored"]
    fn a_code_bound_to_a_live_session_is_exchanged() {
        let _serial = serial();
        rt().block_on(async {
            set_admin_enabled(true).await;
            let server = make_server();
            let code = survey_code_from_sso(&server).await;
            let before = count_admin_sessions().await;

            let token = exchange_survey_code(&server, &code).await;

            assert_eq!(
                token.status_code(),
                200,
                "the exchange must succeed: {}",
                token.text()
            );
            assert_eq!(
                count_admin_sessions().await,
                before,
                "the exchange must join the SSO session, not open another"
            );
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test sso_session_test -- --ignored"]
    fn a_code_whose_session_was_revoked_is_refused() {
        let _serial = serial();
        rt().block_on(async {
            set_admin_enabled(true).await;
            let server = make_server();
            let code = survey_code_from_sso(&server).await;

            bound_session_query(
                "DELETE FROM user_sessions WHERE id = \
                 (SELECT user_session_id FROM auth_sessions WHERE code = $1)",
                &code,
            )
            .await;
            let before = count_admin_sessions().await;

            let token = exchange_survey_code(&server, &code).await;

            assert_eq!(
                token.status_code(),
                400,
                "a code outliving its session must not be redeemed: {}",
                token.text()
            );
            assert_eq!(token.json::<serde_json::Value>()["error"], "invalid_grant");
            assert_eq!(
                count_admin_sessions().await,
                before,
                "a refused exchange must not open a fresh session"
            );
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test sso_session_test -- --ignored"]
    fn a_code_whose_session_is_being_revoked_is_refused() {
        let _serial = serial();
        rt().block_on(async {
            set_admin_enabled(true).await;
            let server = make_server();
            let code = survey_code_from_sso(&server).await;

            // Revocation cuts the SSO secret before touching the tokens.
            bound_session_query(
                "UPDATE user_sessions SET sso_token_hash = NULL WHERE id = \
                 (SELECT user_session_id FROM auth_sessions WHERE code = $1)",
                &code,
            )
            .await;

            let token = exchange_survey_code(&server, &code).await;

            assert_eq!(
                token.status_code(),
                400,
                "a session under revocation must not mint tokens: {}",
                token.text()
            );
            assert_eq!(token.json::<serde_json::Value>()["error"], "invalid_grant");
        });
    }

    async fn count_otp_user_sessions() -> i64 {
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM user_sessions s \
             JOIN users u ON u.id = s.user_id WHERE u.username = $1",
        )
        .bind(OTP_USERNAME)
        .fetch_one(&shared_ctx().pool)
        .await
        .expect("count otp user sessions")
    }

    fn sso_cookie_of(response: &axum_test::TestResponse) -> Option<String> {
        response
            .headers()
            .get_all("set-cookie")
            .iter()
            .filter_map(|v| v.to_str().ok())
            .find_map(|v| v.strip_prefix("FERRISKEY_SSO="))
            .and_then(|v| v.split(';').next())
            .filter(|v| !v.is_empty())
            .map(str::to_string)
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test sso_session_test -- --ignored"]
    fn an_otp_login_hands_out_the_session_cookie() {
        let _serial = serial();
        rt().block_on(async {
            let server = make_server();
            let authorize = start_console_authorization(&server).await;
            let session_code = authorize.cookie("FERRISKEY_SESSION").value().to_string();

            let password_step = server
                .post(&format!("/realms/{}/login-actions/authenticate", realm()))
                .add_cookie(authorize.cookie("FERRISKEY_SESSION"))
                .add_query_param("client_id", SEEDED_CLIENT_ID)
                .json(&json!({ "username": OTP_USERNAME, "password": "admin" }))
                .await;
            assert_eq!(
                password_step.status_code(),
                200,
                "the password step must succeed: {}",
                password_step.text()
            );
            assert_eq!(
                sso_cookie_of(&password_step),
                None,
                "a password alone must not open the SSO session while an OTP is due"
            );
            let step_token = password_step
                .cookie("FERRISKEY_LOGIN_ACTION")
                .value()
                .to_string();

            let otp_step = server
                .post(&format!("/realms/{}/login-actions/challenge-otp", realm()))
                .add_header(
                    "Cookie",
                    axum::http::HeaderValue::from_str(&format!(
                        "FERRISKEY_SESSION={session_code}; FERRISKEY_LOGIN_ACTION={step_token}"
                    ))
                    .expect("cookie header"),
                )
                .json(&json!({ "code": totp_code_for(OTP_SECRET) }))
                .await;
            assert_eq!(
                otp_step.status_code(),
                200,
                "the otp step must succeed: {}",
                otp_step.text()
            );
            let sso = sso_cookie_of(&otp_step)
                .expect("completing the login with an OTP must hand out the SSO cookie");
            let sessions_after_login = count_otp_user_sessions().await;

            let survey = start_survey_authorization(&server, Some(&sso)).await;
            let location = location_of(&survey);
            assert!(
                location.starts_with(SURVEY_REDIRECT_URI),
                "the second application must sign in from the OTP login's session: {location}"
            );

            let token = exchange_survey_code(&server, &code_of(&location)).await;
            assert_eq!(
                token.status_code(),
                200,
                "the exchange must succeed: {}",
                token.text()
            );
            assert_eq!(
                count_otp_user_sessions().await,
                sessions_after_login,
                "one sign-in, one session: the exchange must join the OTP login's session"
            );
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test sso_session_test -- --ignored"]
    fn the_token_endpoint_hands_out_no_cookie() {
        let _serial = serial();
        rt().block_on(async {
            set_admin_enabled(true).await;
            let server = make_server();
            let code = survey_code_from_sso(&server).await;

            let token = exchange_survey_code(&server, &code).await;

            assert_eq!(token.status_code(), 200, "{}", token.text());
            assert!(
                token.headers().get("set-cookie").is_none(),
                "a token response must not carry a bearer token in a cookie: {:?}",
                token.headers().get_all("set-cookie")
            );
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test sso_session_test -- --ignored"]
    fn a_legacy_identity_cookie_no_longer_signs_in() {
        let _serial = serial();
        rt().block_on(async {
            set_admin_enabled(true).await;
            let server = make_server();
            let code = survey_code_from_sso(&server).await;
            let token = exchange_survey_code(&server, &code).await;
            let access_token = token.json::<serde_json::Value>()["access_token"]
                .as_str()
                .expect("an access token")
                .to_string();

            let survey = server
                .get(&format!("/realms/{}/protocol/openid-connect/auth", realm()))
                .add_query_param("response_type", "code")
                .add_query_param("client_id", SURVEY_CLIENT_ID)
                .add_query_param("redirect_uri", SURVEY_REDIRECT_URI)
                .add_query_param("scope", "openid")
                .add_query_param("state", "survey-state")
                .add_header(
                    "Cookie",
                    axum::http::HeaderValue::from_str(&format!(
                        "FERRISKEY_IDENTITY={access_token}"
                    ))
                    .expect("cookie header"),
                )
                .await;
            let location = location_of(&survey);

            assert!(
                location.starts_with(WEBAPP_URL),
                "a valid access token in the old cookie must not sign anyone in: {location}"
            );
            assert!(
                survey
                    .headers()
                    .get_all("set-cookie")
                    .iter()
                    .filter_map(|v| v.to_str().ok())
                    .any(|v| v.starts_with("FERRISKEY_IDENTITY=") && v.contains("Max-Age=0")),
                "the old cookie must be cleared from the browser"
            );
        });
    }

    async fn set_remember_me_enabled(enabled: bool) {
        sqlx::query(
            "UPDATE realm_settings SET remember_me_enabled = $1 \
             WHERE realm_id = (SELECT id FROM realms WHERE name = $2)",
        )
        .bind(enabled)
        .bind(realm())
        .execute(&shared_ctx().pool)
        .await
        .expect("toggle remember me on the realm");
    }

    /// The raw `Set-Cookie` line handing out `FERRISKEY_SSO`, if any.
    fn sso_set_cookie(response: &axum_test::TestResponse) -> Option<String> {
        response
            .headers()
            .get_all("set-cookie")
            .iter()
            .filter_map(|v| v.to_str().ok())
            .find(|v| v.starts_with("FERRISKEY_SSO=") && !v.starts_with("FERRISKEY_SSO=;"))
            .map(str::to_string)
    }

    async fn sign_in_remembering(
        server: &TestServer,
        remember_me: bool,
    ) -> axum_test::TestResponse {
        let authorize = start_console_authorization(server).await;

        let login = server
            .post(&format!("/realms/{}/login-actions/authenticate", realm()))
            .add_cookie(authorize.cookie("FERRISKEY_SESSION"))
            .add_query_param("client_id", SEEDED_CLIENT_ID)
            .json(&json!({ "username": "admin", "password": "admin", "remember_me": remember_me }))
            .await;

        assert_eq!(
            login.status_code(),
            200,
            "the login must succeed: {}",
            login.text()
        );
        login
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test sso_session_test -- --ignored"]
    fn without_remember_me_the_cookie_dies_with_the_browser() {
        let _serial = serial();
        rt().block_on(async {
            set_admin_enabled(true).await;
            set_remember_me_enabled(true).await;
            let server = make_server();

            let login = sign_in_remembering(&server, false).await;
            set_remember_me_enabled(false).await;

            let raw = sso_set_cookie(&login).expect("the login must hand out an SSO cookie");
            assert!(
                !raw.contains("Max-Age") && !raw.contains("Expires"),
                "a login nobody asked to remember must get a browser-session cookie: {raw}"
            );
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test sso_session_test -- --ignored"]
    fn remember_me_keeps_the_cookie_past_the_browser() {
        let _serial = serial();
        rt().block_on(async {
            set_admin_enabled(true).await;
            set_remember_me_enabled(true).await;
            let server = make_server();

            let login = sign_in_remembering(&server, true).await;
            let sso = login.cookie("FERRISKEY_SSO").value().to_string();
            let survey = start_survey_authorization(&server, Some(&sso)).await;
            set_remember_me_enabled(false).await;

            let raw = sso_set_cookie(&login).expect("the login must hand out an SSO cookie");
            assert!(
                raw.contains("Max-Age"),
                "a remembered login must outlive the browser: {raw}"
            );

            assert!(
                location_of(&survey).starts_with(SURVEY_REDIRECT_URI),
                "pre-condition: SSO must succeed"
            );
            let reissued =
                sso_set_cookie(&survey).expect("SSO must re-issue the cookie to slide it");
            assert!(
                reissued.contains("Max-Age"),
                "re-issuing the cookie must keep it persistent: {reissued}"
            );
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test sso_session_test -- --ignored"]
    fn a_realm_without_remember_me_ignores_the_request() {
        let _serial = serial();
        rt().block_on(async {
            set_admin_enabled(true).await;
            set_remember_me_enabled(false).await;
            let server = make_server();

            let login = sign_in_remembering(&server, true).await;

            let raw = sso_set_cookie(&login).expect("the login must hand out an SSO cookie");
            assert!(
                !raw.contains("Max-Age"),
                "a realm that does not offer remember me must not honour it: {raw}"
            );
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test sso_session_test -- --ignored"]
    fn remember_me_survives_the_otp_step() {
        let _serial = serial();
        rt().block_on(async {
            set_remember_me_enabled(true).await;
            let server = make_server();
            let authorize = start_console_authorization(&server).await;
            let session_code = authorize.cookie("FERRISKEY_SESSION").value().to_string();

            let password_step = server
                .post(&format!("/realms/{}/login-actions/authenticate", realm()))
                .add_cookie(authorize.cookie("FERRISKEY_SESSION"))
                .add_query_param("client_id", SEEDED_CLIENT_ID)
                .json(
                    &json!({ "username": OTP_USERNAME, "password": "admin", "remember_me": true }),
                )
                .await;
            let step_token = password_step
                .cookie("FERRISKEY_LOGIN_ACTION")
                .value()
                .to_string();

            let otp_step = server
                .post(&format!("/realms/{}/login-actions/challenge-otp", realm()))
                .add_header(
                    "Cookie",
                    axum::http::HeaderValue::from_str(&format!(
                        "FERRISKEY_SESSION={session_code}; FERRISKEY_LOGIN_ACTION={step_token}"
                    ))
                    .expect("cookie header"),
                )
                .json(&json!({ "code": totp_code_for(OTP_SECRET) }))
                .await;
            set_remember_me_enabled(false).await;

            assert_eq!(otp_step.status_code(), 200, "{}", otp_step.text());
            let raw = sso_set_cookie(&otp_step).expect("the otp step must hand out the cookie");
            assert!(
                raw.contains("Max-Age"),
                "the choice made at the password step must reach the session the OTP opens: {raw}"
            );
        });
    }

    async fn survey_authorize_with(
        server: &TestServer,
        sso_cookie: Option<&str>,
        extra: &[(&str, &str)],
    ) -> axum_test::TestResponse {
        let mut request = server
            .get(&format!("/realms/{}/protocol/openid-connect/auth", realm()))
            .add_query_param("response_type", "code")
            .add_query_param("client_id", SURVEY_CLIENT_ID)
            .add_query_param("redirect_uri", SURVEY_REDIRECT_URI)
            .add_query_param("scope", "openid")
            .add_query_param("state", "survey-state");

        for (key, value) in extra {
            request = request.add_query_param(key, value);
        }

        if let Some(value) = sso_cookie {
            request = request.add_header(
                "Cookie",
                axum::http::HeaderValue::from_str(&format!("FERRISKEY_SSO={value}"))
                    .expect("cookie header"),
            );
        }

        request.await
    }

    fn clears_the_sso_cookie(response: &axum_test::TestResponse) -> bool {
        response
            .headers()
            .get_all("set-cookie")
            .iter()
            .filter_map(|v| v.to_str().ok())
            .any(|v| v.starts_with("FERRISKEY_SSO=") && v.contains("Max-Age=0"))
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test sso_session_test -- --ignored"]
    fn prompt_none_answers_from_the_session() {
        let _serial = serial();
        rt().block_on(async {
            set_admin_enabled(true).await;
            let server = make_server();
            let sso = sign_in(&server).await;

            let survey = survey_authorize_with(&server, Some(&sso), &[("prompt", "none")]).await;
            let location = location_of(&survey);

            assert!(
                location.starts_with(SURVEY_REDIRECT_URI) && location.contains("code="),
                "a live session must answer prompt=none with a code: {location}"
            );
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test sso_session_test -- --ignored"]
    fn prompt_none_without_a_session_hands_back_login_required() {
        let _serial = serial();
        rt().block_on(async {
            let server = make_server();

            let survey = survey_authorize_with(&server, None, &[("prompt", "none")]).await;

            assert_eq!(
                location_of(&survey),
                format!(
                    "{SURVEY_REDIRECT_URI}?error=login_required&state=survey-state&iss={}",
                    issuer_param()
                ),
                "prompt=none must never show a login page"
            );
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test sso_session_test -- --ignored"]
    fn prompt_none_combined_with_another_value_is_an_invalid_request() {
        let _serial = serial();
        rt().block_on(async {
            let server = make_server();

            let survey = survey_authorize_with(&server, None, &[("prompt", "none login")]).await;

            assert_eq!(
                location_of(&survey),
                format!(
                    "{SURVEY_REDIRECT_URI}?error=invalid_request&state=survey-state&iss={}",
                    issuer_param()
                )
            );
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test sso_session_test -- --ignored"]
    fn prompt_login_re_authenticates_into_the_same_session() {
        let _serial = serial();
        rt().block_on(async {
            set_admin_enabled(true).await;
            let server = make_server();
            let old_sso = sign_in(&server).await;
            let sessions_before = count_admin_sessions().await;

            let survey =
                survey_authorize_with(&server, Some(&old_sso), &[("prompt", "login")]).await;
            let location = location_of(&survey);
            assert!(
                location.starts_with(WEBAPP_URL) && !location.contains("session_expired=1"),
                "prompt=login must ask for the login again, without calling the session expired: {location}"
            );
            assert!(
                !clears_the_sso_cookie(&survey),
                "an abandoned re-login must not sign the other applications out"
            );

            let login = server
                .post(&format!("/realms/{}/login-actions/authenticate", realm()))
                .add_cookie(survey.cookie("FERRISKEY_SESSION"))
                .add_query_param("client_id", SURVEY_CLIENT_ID)
                .json(&json!({ "username": "admin", "password": "admin" }))
                .await;
            assert_eq!(login.status_code(), 200, "{}", login.text());
            let new_sso = login.cookie("FERRISKEY_SSO").value().to_string();

            assert_eq!(
                count_admin_sessions().await,
                sessions_before,
                "signing in again must re-authenticate the session, not open a second one"
            );
            assert_ne!(new_sso, old_sso, "the cookie secret must rotate");

            let with_old = start_survey_authorization(&server, Some(&old_sso)).await;
            assert!(
                location_of(&with_old).starts_with(WEBAPP_URL),
                "the secret replaced by the re-authentication must stop working"
            );
            let with_new = start_survey_authorization(&server, Some(&new_sso)).await;
            assert!(
                location_of(&with_new).starts_with(SURVEY_REDIRECT_URI),
                "the rotated secret must sign in"
            );
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test sso_session_test -- --ignored"]
    fn prompt_create_opens_the_register_page_even_with_a_live_session() {
        let _serial = serial();
        rt().block_on(async {
            set_admin_enabled(true).await;
            set_user_registration(true).await;
            let server = make_server();
            let sso = sign_in(&server).await;

            let survey = survey_authorize_with(&server, Some(&sso), &[("prompt", "create")]).await;
            let location = location_of(&survey);

            assert!(
                location.starts_with(&format!(
                    "{WEBAPP_URL}/realms/{}/authentication/register?",
                    realm()
                )),
                "prompt=create must not sign in from the session: {location}"
            );
            assert!(
                !clears_the_sso_cookie(&survey),
                "an abandoned registration must not sign the other applications out"
            );
            assert!(
                survey.maybe_cookie("FERRISKEY_SESSION").is_some(),
                "the register page needs the authorization session"
            );
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test sso_session_test -- --ignored"]
    fn max_age_asks_for_a_fresh_login_only_when_exceeded() {
        let _serial = serial();
        rt().block_on(async {
            set_admin_enabled(true).await;
            let server = make_server();
            let sso = sign_in(&server).await;

            sqlx::query(
                "UPDATE user_sessions SET authenticated_at = NOW() - INTERVAL '1 hour' \
                 WHERE user_id = (SELECT id FROM users WHERE username = 'admin')",
            )
            .execute(&shared_ctx().pool)
            .await
            .expect("age the admin sessions");

            let recent_enough =
                survey_authorize_with(&server, Some(&sso), &[("max_age", "7200")]).await;
            assert!(
                location_of(&recent_enough).starts_with(SURVEY_REDIRECT_URI),
                "an authentication within max_age must still sign in"
            );

            let too_old = survey_authorize_with(&server, Some(&sso), &[("max_age", "60")]).await;
            let location = location_of(&too_old);
            assert!(
                location.starts_with(WEBAPP_URL),
                "an authentication older than max_age must ask for the login again: {location}"
            );
            assert!(
                !clears_the_sso_cookie(&too_old),
                "the session is still live and must stay usable elsewhere"
            );
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test sso_session_test -- --ignored"]
    fn the_id_token_carries_the_authentication_time() {
        let _serial = serial();
        rt().block_on(async {
            set_admin_enabled(true).await;
            let server = make_server();
            let code = survey_code_from_sso(&server).await;
            let authenticated_at = sqlx::query_scalar::<_, i64>(
                "SELECT FLOOR(EXTRACT(EPOCH FROM s.authenticated_at))::BIGINT FROM user_sessions s \
                 JOIN auth_sessions a ON a.user_session_id = s.id WHERE a.code = $1",
            )
            .bind(&code)
            .fetch_one(&shared_ctx().pool)
            .await
            .expect("read the bound session's authentication time");

            let token = exchange_survey_code(&server, &code).await;
            let id_token = token.json::<serde_json::Value>()["id_token"]
                .as_str()
                .expect("an id token")
                .to_string();

            use base64::Engine as _;
            let payload = id_token.split('.').nth(1).expect("a JWT payload");
            let claims: serde_json::Value = serde_json::from_slice(
                &base64::engine::general_purpose::URL_SAFE_NO_PAD
                    .decode(payload)
                    .expect("base64url payload"),
            )
            .expect("JSON claims");

            assert_eq!(
                claims["auth_time"].as_i64(),
                Some(authenticated_at),
                "auth_time must be the session's last interactive authentication: {claims}"
            );
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test sso_session_test -- --ignored"]
    fn a_user_with_no_credential_cannot_login() {
        let _serial = serial();
        rt().block_on(async {
            let server = make_server();
            let authorize = start_console_authorization(&server).await;

            let login = server
                .post(&format!("/realms/{}/login-actions/authenticate", realm()))
                .add_cookie(authorize.cookie("FERRISKEY_SESSION"))
                .add_query_param("client_id", SEEDED_CLIENT_ID)
                .json(&json!({ "username": "nocred-user", "password": "admin" }))
                .await;

            assert_eq!(
                login.status_code(),
                401,
                "the login must fail with 401 Unauthorized for a user with no credentials instead of 500: {}",
                login.text()
            );
        });
    }

    fn jwt_claims(token: &str) -> serde_json::Value {
        use base64::Engine as _;
        let payload = token.split('.').nth(1).expect("a JWT payload");
        serde_json::from_slice(
            &base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(payload)
                .expect("base64url payload"),
        )
        .expect("JSON claims")
    }

    /// The claims of the id token and of the access token a code exchange hands out.
    async fn exchanged_claims(
        server: &TestServer,
        code: &str,
    ) -> (serde_json::Value, serde_json::Value) {
        let token = exchange_survey_code(server, code).await;
        assert_eq!(token.status_code(), 200, "{}", token.text());
        let body = token.json::<serde_json::Value>();

        (
            jwt_claims(body["id_token"].as_str().expect("an id token")),
            jwt_claims(body["access_token"].as_str().expect("an access token")),
        )
    }

    /// Sign the OTP user in through the password and OTP steps, returning
    /// the SSO cookie.
    async fn sign_in_with_otp(server: &TestServer) -> String {
        let authorize = start_console_authorization(server).await;
        let session_code = authorize.cookie("FERRISKEY_SESSION").value().to_string();

        let password_step = server
            .post(&format!("/realms/{}/login-actions/authenticate", realm()))
            .add_cookie(authorize.cookie("FERRISKEY_SESSION"))
            .add_query_param("client_id", SEEDED_CLIENT_ID)
            .json(&json!({ "username": OTP_USERNAME, "password": "admin" }))
            .await;
        assert_eq!(password_step.status_code(), 200, "{}", password_step.text());
        let step_token = password_step
            .cookie("FERRISKEY_LOGIN_ACTION")
            .value()
            .to_string();

        let otp_step = server
            .post(&format!("/realms/{}/login-actions/challenge-otp", realm()))
            .add_header(
                "Cookie",
                axum::http::HeaderValue::from_str(&format!(
                    "FERRISKEY_SESSION={session_code}; FERRISKEY_LOGIN_ACTION={step_token}"
                ))
                .expect("cookie header"),
            )
            .json(&json!({ "code": totp_code_for(OTP_SECRET) }))
            .await;
        assert_eq!(otp_step.status_code(), 200, "{}", otp_step.text());

        sso_cookie_of(&otp_step).expect("the OTP step must hand out the SSO cookie")
    }

    async fn set_acr_loa_map(map: serde_json::Value) {
        sqlx::query(
            "UPDATE realm_settings SET acr_loa_map = $1 \
             WHERE realm_id = (SELECT id FROM realms WHERE name = $2)",
        )
        .bind(map)
        .bind(realm())
        .execute(&shared_ctx().pool)
        .await
        .expect("set the realm acr map");
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test sso_session_test -- --ignored"]
    fn a_password_login_is_asserted_as_one_factor() {
        let _serial = serial();
        rt().block_on(async {
            set_admin_enabled(true).await;
            let server = make_server();
            let code = survey_code_from_sso(&server).await;

            let (id_claims, access_claims) = exchanged_claims(&server, &code).await;

            for claims in [&id_claims, &access_claims] {
                assert_eq!(claims["acr"], "1", "{claims}");
                assert_eq!(claims["amr"], json!(["pwd"]), "{claims}");
            }
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test sso_session_test -- --ignored"]
    fn a_refresh_keeps_asserting_how_the_session_authenticated() {
        let _serial = serial();
        rt().block_on(async {
            set_admin_enabled(true).await;
            let server = make_server();
            let code = survey_code_from_sso(&server).await;
            let token = exchange_survey_code(&server, &code).await;
            assert_eq!(token.status_code(), 200, "{}", token.text());
            let refresh_token = token.json::<serde_json::Value>()["refresh_token"]
                .as_str()
                .expect("a refresh token")
                .to_string();

            let refreshed = server
                .post(&format!(
                    "/realms/{}/protocol/openid-connect/token",
                    realm()
                ))
                .form(&[
                    ("grant_type", "refresh_token"),
                    ("client_id", SURVEY_CLIENT_ID),
                    ("client_secret", "survey-secret"),
                    ("refresh_token", refresh_token.as_str()),
                ])
                .await;
            assert_eq!(refreshed.status_code(), 200, "{}", refreshed.text());
            let access_claims = jwt_claims(
                refreshed.json::<serde_json::Value>()["access_token"]
                    .as_str()
                    .expect("an access token"),
            );

            assert_eq!(access_claims["acr"], "1", "{access_claims}");
            assert_eq!(access_claims["amr"], json!(["pwd"]), "{access_claims}");
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test sso_session_test -- --ignored"]
    fn an_otp_login_is_asserted_as_multi_factor_under_the_requested_name() {
        let _serial = serial();
        rt().block_on(async {
            set_acr_loa_map(json!({ "gold": 2 })).await;
            let server = make_server();
            let sso = sign_in_with_otp(&server).await;

            let survey =
                survey_authorize_with(&server, Some(&sso), &[("acr_values", "gold 1")]).await;
            let location = location_of(&survey);
            assert!(
                location.starts_with(SURVEY_REDIRECT_URI),
                "a multi-factor session answers a multi-factor request: {location}"
            );
            let (id_claims, access_claims) = exchanged_claims(&server, &code_of(&location)).await;
            set_acr_loa_map(json!({})).await;

            for claims in [&id_claims, &access_claims] {
                assert_eq!(claims["acr"], "gold", "{claims}");
                assert_eq!(claims["amr"], json!(["pwd", "otp", "mfa"]), "{claims}");
            }
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test sso_session_test -- --ignored"]
    fn a_session_below_the_requested_level_must_step_up() {
        let _serial = serial();
        rt().block_on(async {
            set_admin_enabled(true).await;
            let server = make_server();
            let sso = sign_in(&server).await;

            let enough = survey_authorize_with(&server, Some(&sso), &[("acr_values", "1")]).await;
            assert!(
                location_of(&enough).starts_with(SURVEY_REDIRECT_URI),
                "a single-factor session answers a single-factor request"
            );

            let step_up = survey_authorize_with(&server, Some(&sso), &[("acr_values", "2")]).await;
            let location = location_of(&step_up);
            assert!(
                location.starts_with(WEBAPP_URL),
                "a single-factor session must authenticate again for a multi-factor request: {location}"
            );
            assert!(
                !clears_the_sso_cookie(&step_up),
                "the session is still live and must stay usable elsewhere"
            );

            let password_step = server
                .post(&format!("/realms/{}/login-actions/authenticate", realm()))
                .add_cookie(step_up.cookie("FERRISKEY_SESSION"))
                .add_query_param("client_id", SURVEY_CLIENT_ID)
                .json(&json!({ "username": "admin", "password": "admin" }))
                .await;
            assert_eq!(password_step.status_code(), 200, "{}", password_step.text());
            let body = password_step.json::<serde_json::Value>();
            assert!(
                body["required_actions"].to_string().contains("configure_otp"),
                "a user without a second factor must enrol one to reach the level: {body}"
            );
            assert_eq!(
                sso_cookie_of(&password_step),
                None,
                "the password alone must not complete a multi-factor login"
            );
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test sso_session_test -- --ignored"]
    fn prompt_none_below_the_requested_level_needs_a_login() {
        let _serial = serial();
        rt().block_on(async {
            set_admin_enabled(true).await;
            let server = make_server();
            let sso = sign_in(&server).await;

            let silent = survey_authorize_with(
                &server,
                Some(&sso),
                &[("acr_values", "2"), ("prompt", "none")],
            )
            .await;
            let location = location_of(&silent);

            assert!(
                location.starts_with(SURVEY_REDIRECT_URI)
                    && location.contains("error=login_required"),
                "prompt=none cannot step up and must say so: {location}"
            );
        });
    }

    const ESSENTIAL_LEVEL_2: &str = r#"{"id_token":{"acr":{"essential":true,"values":["2"]}}}"#;
    const PASSWORD_ONLY: &str = "UPDATE user_sessions \
         SET authentication_factors = '[{\"factor\":\"password\",\"at\":\"2026-01-01T00:00:00Z\"}]' \
         WHERE id = (SELECT user_session_id FROM auth_sessions WHERE code = $1)";
    const HARDWARE_KEY_ONLY: &str = "UPDATE user_sessions \
         SET authentication_factors = '[{\"factor\":\"hardware_key\",\"at\":\"2026-01-01T00:00:00Z\"}]' \
         WHERE id = (SELECT user_session_id FROM auth_sessions WHERE code = $1)";

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test sso_session_test -- --ignored"]
    fn an_essential_acr_the_session_no_longer_meets_fails_the_exchange() {
        let _serial = serial();
        rt().block_on(async {
            let server = make_server();
            let sso = sign_in_with_otp(&server).await;
            let survey =
                survey_authorize_with(&server, Some(&sso), &[("claims", ESSENTIAL_LEVEL_2)]).await;
            let location = location_of(&survey);
            assert!(location.starts_with(SURVEY_REDIRECT_URI), "{location}");
            let code = code_of(&location);

            bound_session_query(PASSWORD_ONLY, &code).await;
            let token = exchange_survey_code(&server, &code).await;

            assert_eq!(token.status_code(), 400, "{}", token.text());
            assert_eq!(token.json::<serde_json::Value>()["error"], "invalid_grant");
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test sso_session_test -- --ignored"]
    fn a_voluntary_acr_the_session_no_longer_meets_is_asserted_as_reached() {
        let _serial = serial();
        rt().block_on(async {
            set_admin_enabled(true).await;
            let server = make_server();
            let sso = sign_in(&server).await;
            let first = start_survey_authorization(&server, Some(&sso)).await;
            bound_session_query(HARDWARE_KEY_ONLY, &code_of(&location_of(&first))).await;
            let survey = survey_authorize_with(&server, Some(&sso), &[("acr_values", "2")]).await;
            let code = code_of(&location_of(&survey));

            bound_session_query(PASSWORD_ONLY, &code).await;
            let (id_claims, _) = exchanged_claims(&server, &code).await;

            assert_eq!(id_claims["acr"], "1", "{id_claims}");
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test sso_session_test -- --ignored"]
    fn an_essential_acr_the_realm_does_not_know_is_refused() {
        let _serial = serial();
        rt().block_on(async {
            let server = make_server();
            let claims =
                r#"{"id_token":{"acr":{"essential":true,"values":["urn:example:unknown"]}}}"#;

            let refused = survey_authorize_with(&server, None, &[("claims", claims)]).await;
            let location = location_of(&refused);

            assert!(
                location.starts_with(SURVEY_REDIRECT_URI)
                    && location.contains("error=unmet_authentication_requirements"),
                "{location}"
            );
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test sso_session_test -- --ignored"]
    fn discovery_lists_the_acr_values_a_client_may_request() {
        let _serial = serial();
        rt().block_on(async {
            set_acr_loa_map(json!({ "gold": 2 })).await;
            let server = make_server();

            let discovery = server
                .get(&format!(
                    "/realms/{}/.well-known/openid-configuration",
                    realm()
                ))
                .await;
            set_acr_loa_map(json!({})).await;

            assert_eq!(discovery.status_code(), 200, "{}", discovery.text());
            let body = discovery.json::<serde_json::Value>();
            assert_eq!(body["acr_values_supported"], json!(["1", "2", "gold"]));
            assert_eq!(body["claims_parameter_supported"], true);
        });
    }
}
