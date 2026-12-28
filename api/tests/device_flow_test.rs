/// Integration tests for the OAuth 2.0 Device Authorization Grant (RFC 8628).
///
/// These tests require a running PostgreSQL instance. They are marked `#[ignore]`
/// so they do not block regular `cargo test` runs. Run them explicitly with:
///
///   cargo test -p ferriskey-api --test device_flow_test -- --ignored
///
/// Environment variables (defaults shown):
///   DATABASE_HOST     = localhost
///   DATABASE_PORT     = 5432
///   DATABASE_NAME     = ferriskey
///   DATABASE_USER     = ferriskey
///   DATABASE_PASSWORD = ferriskey
///
/// ### Why a shared runtime and not `#[tokio::test]`?
///
/// `axum_prometheus::PrometheusMetricLayer::pair()` (called inside
/// `ferriskey_api::application::http::server::http_server::router`) installs a
/// **process-wide** metrics recorder that panics on a second call (see #1086).
/// Using a single long-lived `tokio::runtime::Runtime` ensures `router()` is
/// called exactly once and all async I/O (sqlx pool, Axum handlers) stays on the
/// same executor — required for correct scheduling.
///
/// `axum_test::TestServer::new(Router)` uses mock transport (no TCP listener,
/// no `tokio::spawn`), so it can be constructed synchronously and reused
/// across test functions without needing a runtime context at construction time.
#[cfg(test)]
mod tests {
    use ferriskey_core::domain::common::PasswordHashingCost;
    use std::{collections::HashSet, env, sync::Arc};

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

    fn env_or(key: &str, default: &str) -> String {
        env::var(key).unwrap_or_else(|_| default.to_string())
    }

    fn env_u16_or(key: &str, default: u16) -> u16 {
        env::var(key)
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(default)
    }

    /// Shared context built exactly once per process.
    struct SharedContext {
        /// The `Router` is `!Sync` (it holds boxed services), so it is guarded by a
        /// `Mutex` to let `SharedContext` live in a `OnceLock` static without
        /// `unsafe`. Each test briefly locks only to clone a fresh server.
        app: std::sync::Mutex<Router>,
        realm_name: String,
        /// Pool in the isolated test schema (for direct SQL in the expiry test).
        pool: sqlx::PgPool,
        service: ferriskey_core::application::services::ApplicationService,
    }

    /// Single long-lived multi-threaded runtime shared by all tests.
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

        let schema = format!("device_flow_test_{}", Uuid::new_v4().simple());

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

        let realm_name = format!("realm-{}", Uuid::new_v4().simple());

        // Use a non-"admin-cli" default_client_id so that the dedicated
        // admin-cli seeding path (direct_access_grants_enabled=true,
        // client_type=System) is not short-circuited by the generic
        // confidential-client creation that runs first for the default client
        // (see #1086).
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

        let args = Arc::new(Args::default());
        let state = AppState::new(args, service.clone());
        let app = router(state).expect("build router");

        SharedContext {
            app: std::sync::Mutex::new(app),
            realm_name,
            pool,
            service,
        }
    }

    /// Build a fresh `TestServer` from the shared router clone.
    ///
    /// `TestServer::new(Router)` uses mock (in-memory) transport and does not
    /// call `tokio::spawn`, so it is safe to call synchronously before entering
    /// `rt().block_on()`.
    fn make_server() -> TestServer {
        // Ensure the shared context exists before building a TestServer.
        let ctx = shared_ctx();
        let app = ctx.app.lock().expect("router mutex poisoned").clone();
        TestServer::new(app).expect("create test server")
    }

    fn realm() -> &'static str {
        shared_ctx().realm_name.as_str()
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

    fn auth_header(token: &str) -> HeaderValue {
        format!("Bearer {}", token).parse().unwrap()
    }

    /// Create a public client with the device authorization grant enabled.
    /// Returns the generated `client_id` string.
    async fn create_device_client(server: &TestServer, admin_token: &str) -> String {
        let client_id = format!("device-client-{}", Uuid::new_v4().simple());

        let response = server
            .post(&format!("/realms/{}/clients", realm()))
            .add_header("Authorization", auth_header(admin_token))
            .json(&json!({
                "client_id": client_id,
                "name": "Device Test Client",
                "client_type": "public",
                "protocol": "openid-connect",
                "public_client": true,
                "service_account_enabled": false,
                "direct_access_grants_enabled": false,
                "enabled": true,
                "oauth_device_code_grant_enabled": true
            }))
            .await;

        assert_eq!(
            response.status_code(),
            201,
            "client creation failed: {}",
            response.text()
        );
        client_id
    }

    async fn create_confidential_device_client(
        server: &TestServer,
        admin_token: &str,
    ) -> (String, String) {
        let client_id = format!("device-conf-{}", Uuid::new_v4().simple());

        let response = server
            .post(&format!("/realms/{}/clients", realm()))
            .add_header("Authorization", auth_header(admin_token))
            .json(&json!({
                "client_id": client_id,
                "name": "Confidential Device Test Client",
                "client_type": "confidential",
                "protocol": "openid-connect",
                "public_client": false,
                "service_account_enabled": false,
                "direct_access_grants_enabled": false,
                "enabled": true,
                "oauth_device_code_grant_enabled": true
            }))
            .await;

        assert_eq!(
            response.status_code(),
            201,
            "confidential client creation failed: {}",
            response.text()
        );

        let body: Value = response.json();
        let secret = body["client_secret"]
            .as_str()
            .unwrap_or_else(|| panic!("a confidential client carries a secret: {body}"))
            .to_string();
        assert!(!secret.is_empty(), "the client secret must not be empty");

        (client_id, secret)
    }

    async fn initiate_raw(server: &TestServer, fields: &[(&str, &str)]) -> TestResponse {
        server
            .post(&format!(
                "/realms/{}/protocol/openid-connect/auth/device",
                realm()
            ))
            .form(fields)
            .await
    }

    /// POST to the device authorization endpoint. Returns the parsed JSON body.
    async fn initiate(server: &TestServer, client_id: &str, scope: Option<&str>) -> Value {
        let mut fields = vec![("client_id", client_id)];
        let scope_str;
        if let Some(s) = scope {
            scope_str = s.to_string();
            fields.push(("scope", scope_str.as_str()));
        }

        let resp = server
            .post(&format!(
                "/realms/{}/protocol/openid-connect/auth/device",
                realm()
            ))
            .form(&fields)
            .await;

        assert_eq!(
            resp.status_code(),
            200,
            "device authorization initiate failed: {}",
            resp.text()
        );
        resp.json()
    }

    /// POST to the token endpoint with the device_code grant. Returns the raw response.
    async fn poll(server: &TestServer, client_id: &str, device_code: &str) -> TestResponse {
        server
            .post(&format!(
                "/realms/{}/protocol/openid-connect/token",
                realm()
            ))
            .form(&[
                ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                ("device_code", device_code),
                ("client_id", client_id),
            ])
            .await
    }

    const S256_CHALLENGE: &str = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";

    const OTP_SECRET: &str = "JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP";

    async fn seed_user() -> (Uuid, String) {
        let user_id = Uuid::new_v4();
        let username = format!("device-user-{}", user_id.simple());
        let mut tx = shared_ctx()
            .pool
            .begin()
            .await
            .expect("begin seeding a user");

        for statement in [
            "CREATE TEMP TABLE seeded_user ON COMMIT DROP AS \
             SELECT * FROM users WHERE username = 'admin'",
            "UPDATE seeded_user SET id = $1, username = $2, email = $2 || '@test.local'",
            "INSERT INTO users SELECT * FROM seeded_user",
            "CREATE TEMP TABLE seeded_password ON COMMIT DROP AS \
             SELECT c.* FROM credentials c JOIN users u ON u.id = c.user_id \
             WHERE u.username = 'admin' AND c.credential_type = 'password'",
            "UPDATE seeded_password SET id = gen_random_uuid(), user_id = $1",
            "INSERT INTO credentials SELECT * FROM seeded_password",
        ] {
            let mut query = sqlx::query(statement);
            if statement.contains("$1") {
                query = query.bind(user_id);
            }
            if statement.contains("$2") {
                query = query.bind(&username);
            }
            query
                .execute(&mut *tx)
                .await
                .unwrap_or_else(|e| panic!("seed a user ({statement}): {e}"));
        }

        tx.commit().await.expect("commit the seeded user");

        (user_id, username)
    }

    async fn enrol_otp(user_id: Uuid) {
        sqlx::query(
            "INSERT INTO credentials (id, credential_type, user_id, secret_data, \
             credential_data, user_label) \
             VALUES ($1, 'otp', $2, $3, '{}'::jsonb, 'test-authenticator')",
        )
        .bind(Uuid::new_v4())
        .bind(user_id)
        .bind(OTP_SECRET)
        .execute(&shared_ctx().pool)
        .await
        .expect("enrol an authenticator");
    }

    async fn hold_to_mfa(user_id: Uuid) {
        let role_id = Uuid::new_v4();

        sqlx::query(
            "INSERT INTO roles (id, name, description, permissions, realm_id, require_mfa, \
             created_at, updated_at) \
             SELECT $1, $2, NULL, 0, realm_id, true, NOW(), NOW() FROM users WHERE id = $3",
        )
        .bind(role_id)
        .bind(format!("mfa-{}", role_id.simple()))
        .bind(user_id)
        .execute(&shared_ctx().pool)
        .await
        .expect("create a role that requires mfa");

        sqlx::query(
            "INSERT INTO user_role (user_id, role_id, created_at, updated_at) \
             VALUES ($1, $2, NOW(), NOW())",
        )
        .bind(user_id)
        .bind(role_id)
        .execute(&shared_ctx().pool)
        .await
        .expect("assign the role");
    }

    async fn put_under_maintenance(client_id: &str, reason: &str) {
        sqlx::query(
            "UPDATE clients SET maintenance_enabled = true, maintenance_reason = $1 \
             WHERE client_id = $2",
        )
        .bind(reason)
        .bind(client_id)
        .execute(&shared_ctx().pool)
        .await
        .expect("put the client under maintenance");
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

    async fn start_browser_login(server: &TestServer) -> TestResponse {
        server
            .get(&format!("/realms/{}/protocol/openid-connect/auth", realm()))
            .add_query_param("response_type", "code")
            .add_query_param("client_id", "ferriskey-admin")
            .add_query_param(
                "redirect_uri",
                format!(
                    "http://localhost:5555/realms/{}/authentication/callback",
                    realm()
                )
                .as_str(),
            )
            .add_query_param("scope", "openid")
            .add_query_param("state", "st")
            .add_query_param("code_challenge", S256_CHALLENGE)
            .add_query_param("code_challenge_method", "S256")
            .await
    }

    async fn password_step(
        server: &TestServer,
        authorize: &TestResponse,
        username: &str,
    ) -> TestResponse {
        let login = server
            .post(&format!("/realms/{}/login-actions/authenticate", realm()))
            .add_cookie(authorize.cookie("FERRISKEY_SESSION"))
            .add_query_param("client_id", "ferriskey-admin")
            .json(&json!({ "username": username, "password": "admin" }))
            .await;

        assert_eq!(
            login.status_code(),
            200,
            "login of {username} failed: {}",
            login.text()
        );

        login
    }

    async fn sign_in_as(server: &TestServer, username: &str) -> String {
        let authorize = start_browser_login(server).await;

        password_step(server, &authorize, username)
            .await
            .cookie("FERRISKEY_SSO")
            .value()
            .to_string()
    }

    async fn sign_in(server: &TestServer) -> String {
        sign_in_as(server, "admin").await
    }

    async fn sign_in_with_otp(server: &TestServer, username: &str) -> String {
        let authorize = start_browser_login(server).await;
        let session_code = authorize.cookie("FERRISKEY_SESSION").value().to_string();
        let step_token = password_step(server, &authorize, username)
            .await
            .cookie("FERRISKEY_LOGIN_ACTION")
            .value()
            .to_string();

        let otp_step = server
            .post(&format!("/realms/{}/login-actions/challenge-otp", realm()))
            .add_header(
                "Cookie",
                HeaderValue::from_str(&format!(
                    "FERRISKEY_SESSION={session_code}; FERRISKEY_LOGIN_ACTION={step_token}"
                ))
                .expect("cookie header"),
            )
            .json(&json!({ "code": totp_code_for(OTP_SECRET) }))
            .await;
        assert_eq!(otp_step.status_code(), 200, "{}", otp_step.text());

        otp_step.cookie("FERRISKEY_SSO").value().to_string()
    }

    fn sso_cookie_header(sso: &str) -> HeaderValue {
        HeaderValue::from_str(&format!("FERRISKEY_SSO={sso}")).unwrap()
    }

    /// POST to the device verify endpoint (approve or deny), signed in through
    /// the given `FERRISKEY_SSO` cookie.
    async fn verify(server: &TestServer, sso: &str, user_code: &str, action: &str) -> TestResponse {
        verify_in_realm(server, realm(), sso, user_code, action).await
    }

    async fn verify_in_realm(
        server: &TestServer,
        realm_name: &str,
        sso: &str,
        user_code: &str,
        action: &str,
    ) -> TestResponse {
        server
            .post(&format!("/realms/{}/device/verify", realm_name))
            .add_header("Cookie", sso_cookie_header(sso))
            .json(&json!({
                "user_code": user_code,
                "action": action
            }))
            .await
    }

    fn decode_jwt_payload(token: &str) -> Value {
        use base64::Engine;
        let payload = token.split('.').nth(1).expect("a JWT has three parts");
        let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(payload)
            .expect("JWT payload is base64url");
        serde_json::from_slice(&bytes).expect("JWT payload is JSON")
    }

    // -------------------------------------------------------------------------
    // Tests
    // -------------------------------------------------------------------------

    #[test]
    #[ignore]
    fn happy_path_initiate_verify_poll_returns_token() {
        // Build the server synchronously (mock transport, no runtime needed).
        let server = make_server();
        rt().block_on(async {
            let admin_token = get_admin_token(&server).await;
            let client_id = create_device_client(&server, &admin_token).await;

            let init_body = initiate(&server, &client_id, Some("openid")).await;
            let device_code = init_body["device_code"].as_str().expect("device_code");
            let user_code = init_body["user_code"].as_str().expect("user_code");

            let verify_resp = verify(&server, &sign_in(&server).await, user_code, "approve").await;
            assert_eq!(
                verify_resp.status_code(),
                200,
                "approve failed: {}",
                verify_resp.text()
            );
            let verify_body: Value = verify_resp.json();
            assert_eq!(verify_body["status"], "approved");

            let poll_resp = poll(&server, &client_id, device_code).await;
            assert_eq!(
                poll_resp.status_code(),
                200,
                "poll after approve failed: {}",
                poll_resp.text()
            );
            let token_body: Value = poll_resp.json();
            let access_token = token_body["access_token"]
                .as_str()
                .expect("access_token in poll response");
            assert!(!access_token.is_empty(), "access_token must not be empty");
        });
    }

    #[test]
    #[ignore]
    fn an_account_with_an_otp_gets_its_tokens_after_a_two_factor_login() {
        let server = make_server();
        rt().block_on(async {
            let admin_token = get_admin_token(&server).await;
            let client_id = create_device_client(&server, &admin_token).await;
            let (user_id, username) = seed_user().await;
            enrol_otp(user_id).await;

            let init_body = initiate(&server, &client_id, Some("openid")).await;
            let device_code = init_body["device_code"].as_str().expect("device_code");
            let user_code = init_body["user_code"].as_str().expect("user_code");

            let sso = sign_in_with_otp(&server, &username).await;
            let approval = verify(&server, &sso, user_code, "approve").await;
            assert_eq!(approval.status_code(), 200, "{}", approval.text());

            let poll_resp = poll(&server, &client_id, device_code).await;
            assert_eq!(poll_resp.status_code(), 200, "{}", poll_resp.text());
            let body: Value = poll_resp.json();
            let claims = decode_jwt_payload(body["access_token"].as_str().expect("access_token"));
            assert_eq!(claims["sub"], user_id.to_string(), "{claims:?}");
        });
    }

    #[test]
    #[ignore]
    fn an_account_held_to_mfa_without_an_otp_is_still_refused() {
        let server = make_server();
        rt().block_on(async {
            let admin_token = get_admin_token(&server).await;
            let client_id = create_device_client(&server, &admin_token).await;
            let (user_id, username) = seed_user().await;
            let sso = sign_in_as(&server, &username).await;
            hold_to_mfa(user_id).await;

            let init_body = initiate(&server, &client_id, Some("openid")).await;
            let device_code = init_body["device_code"].as_str().expect("device_code");
            let user_code = init_body["user_code"].as_str().expect("user_code");

            let approval = verify(&server, &sso, user_code, "approve").await;
            assert_eq!(approval.status_code(), 200, "{}", approval.text());

            let poll_resp = poll(&server, &client_id, device_code).await;
            assert_eq!(poll_resp.status_code(), 400, "{}", poll_resp.text());
            let body: Value = poll_resp.json();
            assert_eq!(body["error"], "access_denied", "{body:?}");
            assert_eq!(
                body["error_description"],
                "Tokens cannot be issued for this account because the required action(s) configure_otp are still owed.",
                "{body:?}"
            );
        });
    }

    #[test]
    #[ignore]
    fn a_single_factor_session_cannot_approve_once_its_account_has_an_otp() {
        let server = make_server();
        rt().block_on(async {
            let admin_token = get_admin_token(&server).await;
            let client_id = create_device_client(&server, &admin_token).await;
            let (user_id, username) = seed_user().await;
            let sso = sign_in_as(&server, &username).await;
            enrol_otp(user_id).await;

            let init_body = initiate(&server, &client_id, Some("openid")).await;
            let device_code = init_body["device_code"].as_str().expect("device_code");
            let user_code = init_body["user_code"].as_str().expect("user_code");

            let approval = verify(&server, &sso, user_code, "approve").await;
            assert_eq!(approval.status_code(), 401, "{}", approval.text());
            let refusal: Value = approval.json();
            assert_eq!(refusal["error"], "login_required", "{refusal:?}");

            let poll_resp = poll(&server, &client_id, device_code).await;
            assert_eq!(poll_resp.status_code(), 400, "{}", poll_resp.text());
            let body: Value = poll_resp.json();
            assert_eq!(body["error"], "authorization_pending", "{body:?}");
        });
    }

    #[test]
    #[ignore]
    fn a_client_under_maintenance_refuses_the_poll_with_an_oauth_error() {
        let server = make_server();
        rt().block_on(async {
            let admin_token = get_admin_token(&server).await;
            let client_id = create_device_client(&server, &admin_token).await;

            let init_body = initiate(&server, &client_id, Some("openid")).await;
            let device_code = init_body["device_code"].as_str().expect("device_code");
            let user_code = init_body["user_code"].as_str().expect("user_code");

            let approval = verify(&server, &sign_in(&server).await, user_code, "approve").await;
            assert_eq!(approval.status_code(), 200, "{}", approval.text());
            put_under_maintenance(&client_id, "Scheduled maintenance").await;

            let poll_resp = poll(&server, &client_id, device_code).await;
            assert_eq!(poll_resp.status_code(), 400, "{}", poll_resp.text());
            let body: Value = poll_resp.json();
            assert_eq!(body["error"], "access_denied", "{body:?}");
            assert_eq!(
                body["error_description"], "Scheduled maintenance",
                "{body:?}"
            );
        });
    }

    #[test]
    #[ignore]
    fn a_confidential_client_cannot_initiate_without_its_secret() {
        let server = make_server();
        rt().block_on(async {
            let admin_token = get_admin_token(&server).await;
            let (client_id, secret) =
                create_confidential_device_client(&server, &admin_token).await;

            let resp = initiate_raw(&server, &[("client_id", client_id.as_str())]).await;
            assert_eq!(
                resp.status_code(),
                400,
                "a confidential client must not initiate without its secret: {}",
                resp.text()
            );
            let body: Value = resp.json();
            assert_eq!(body["error"], "invalid_client", "body: {body:?}");

            let resp = initiate_raw(
                &server,
                &[
                    ("client_id", client_id.as_str()),
                    ("client_secret", "not-the-secret"),
                ],
            )
            .await;
            assert_eq!(
                resp.status_code(),
                400,
                "a wrong secret must not be accepted: {}",
                resp.text()
            );

            let resp = initiate_raw(
                &server,
                &[
                    ("client_id", client_id.as_str()),
                    ("client_secret", secret.as_str()),
                ],
            )
            .await;
            assert_eq!(
                resp.status_code(),
                200,
                "the correct secret must be accepted: {}",
                resp.text()
            );
        });
    }

    #[test]
    #[ignore]
    fn a_confidential_client_cannot_poll_without_its_secret() {
        let server = make_server();
        rt().block_on(async {
            let admin_token = get_admin_token(&server).await;
            let (client_id, secret) =
                create_confidential_device_client(&server, &admin_token).await;

            let init = initiate_raw(
                &server,
                &[
                    ("client_id", client_id.as_str()),
                    ("client_secret", secret.as_str()),
                ],
            )
            .await;
            assert_eq!(init.status_code(), 200, "initiate failed: {}", init.text());
            let init_body: Value = init.json();
            let device_code = init_body["device_code"].as_str().expect("device_code");
            let user_code = init_body["user_code"].as_str().expect("user_code");

            let verify_resp = verify(&server, &sign_in(&server).await, user_code, "approve").await;
            assert_eq!(
                verify_resp.status_code(),
                200,
                "approve failed: {}",
                verify_resp.text()
            );

            let resp = poll(&server, &client_id, device_code).await;
            assert_eq!(
                resp.status_code(),
                400,
                "polling without the client secret must be refused: {}",
                resp.text()
            );
            let body: Value = resp.json();
            assert_eq!(body["error"], "invalid_client", "body: {body:?}");
        });
    }

    #[test]
    #[ignore]
    fn approval_through_another_realm_path_is_refused() {
        let server = make_server();
        rt().block_on(async {
            let admin_token = get_admin_token(&server).await;
            let client_id = create_device_client(&server, &admin_token).await;

            let init_body = initiate(&server, &client_id, Some("openid")).await;
            let device_code = init_body["device_code"].as_str().expect("device_code");
            let user_code = init_body["user_code"].as_str().expect("user_code");

            let other_realm = format!("other-{}", Uuid::new_v4().simple());

            let resp = verify_in_realm(
                &server,
                &other_realm,
                &sign_in(&server).await,
                user_code,
                "approve",
            )
            .await;
            assert_eq!(
                resp.status_code(),
                401,
                "a session of another realm must not sign the caller in on this realm's path: {}",
                resp.text()
            );

            let poll_resp = poll(&server, &client_id, device_code).await;
            assert_eq!(
                poll_resp.status_code(),
                400,
                "the session must still be pending: {}",
                poll_resp.text()
            );
            let body: Value = poll_resp.json();
            assert_eq!(
                body["error"], "authorization_pending",
                "the refused approval must not have advanced the session: {body:?}"
            );
        });
    }

    #[test]
    #[ignore]
    fn the_purge_removes_expired_sessions_and_spares_the_others() {
        let server = make_server();
        rt().block_on(async {
            let admin_token = get_admin_token(&server).await;
            let client_id = create_device_client(&server, &admin_token).await;

            let live = initiate(&server, &client_id, Some("openid")).await;
            let live_code = live["device_code"].as_str().expect("device_code").to_string();

            let stale = initiate(&server, &client_id, Some("openid")).await;
            let stale_code = stale["device_code"].as_str().expect("device_code").to_string();

            sqlx::query(
                "UPDATE device_auth_sessions SET expires_at = now() - interval '1 hour'                  WHERE device_code = $1::uuid",
            )
            .bind(&stale_code)
            .execute(&shared_ctx().pool)
            .await
            .expect("backdate the stale session");

            let removed = shared_ctx()
                .service
                .purge_expired_device_sessions()
                .await
                .expect("purge should succeed");
            assert!(removed >= 1, "the expired session must be removed");

            let resp = poll(&server, &client_id, &stale_code).await;
            let body: Value = resp.json();
            assert_eq!(
                body["error"], "invalid_grant",
                "a purged session must be unknown, not merely expired: {body:?}"
            );

            let resp = poll(&server, &client_id, &live_code).await;
            let body: Value = resp.json();
            assert_eq!(
                body["error"], "authorization_pending",
                "a live session must survive the purge: {body:?}"
            );
        });
    }

    #[test]
    #[ignore]
    fn the_consent_preview_names_the_client_and_the_requested_scopes() {
        let server = make_server();
        rt().block_on(async {
            let admin_token = get_admin_token(&server).await;
            let client_id = create_device_client(&server, &admin_token).await;

            let init_body = initiate(&server, &client_id, Some("openid")).await;
            let user_code = init_body["user_code"].as_str().expect("user_code");

            let resp = server
                .get(&format!("/realms/{}/device/preview", realm()))
                .add_query_param("user_code", user_code)
                .add_header("Cookie", sso_cookie_header(&sign_in(&server).await))
                .await;

            assert_eq!(resp.status_code(), 200, "preview failed: {}", resp.text());
            let body: Value = resp.json();
            assert_eq!(
                body["client_id"], client_id,
                "the preview must name the requesting client: {body:?}"
            );
            let scopes: Vec<String> = body["scopes"]
                .as_array()
                .expect("scopes array")
                .iter()
                .map(|v| v.as_str().unwrap_or_default().to_string())
                .collect();
            assert!(
                scopes.iter().any(|s| s == "openid"),
                "the preview must list what is being granted: {body:?}"
            );
        });
    }

    #[test]
    #[ignore]
    fn the_consent_preview_requires_an_identity() {
        let server = make_server();
        rt().block_on(async {
            let admin_token = get_admin_token(&server).await;
            let client_id = create_device_client(&server, &admin_token).await;

            let init_body = initiate(&server, &client_id, Some("openid")).await;
            let user_code = init_body["user_code"].as_str().expect("user_code");

            let resp = server
                .get(&format!("/realms/{}/device/preview", realm()))
                .add_query_param("user_code", user_code)
                .await;

            assert_eq!(
                resp.status_code(),
                401,
                "the preview must not be an anonymous oracle over user codes: {}",
                resp.text()
            );
        });
    }

    #[test]
    #[ignore]
    fn the_issued_token_carries_the_client_and_the_granted_scope() {
        let server = make_server();
        rt().block_on(async {
            let admin_token = get_admin_token(&server).await;
            let client_id = create_device_client(&server, &admin_token).await;

            let init_body = initiate(&server, &client_id, Some("openid")).await;
            let device_code = init_body["device_code"].as_str().expect("device_code");
            let user_code = init_body["user_code"].as_str().expect("user_code");

            let verify_resp = verify(&server, &sign_in(&server).await, user_code, "approve").await;
            assert_eq!(
                verify_resp.status_code(),
                200,
                "approve failed: {}",
                verify_resp.text()
            );

            let poll_resp = poll(&server, &client_id, device_code).await;
            assert_eq!(
                poll_resp.status_code(),
                200,
                "poll failed: {}",
                poll_resp.text()
            );
            let body: Value = poll_resp.json();

            let claims = decode_jwt_payload(body["access_token"].as_str().expect("access_token"));
            assert_eq!(
                claims["azp"], client_id,
                "the token must name the client it was issued to: {claims:?}"
            );
            let scope = claims["scope"].as_str().unwrap_or("");
            assert!(
                scope.contains("openid"),
                "the granted scope must reach the token: {claims:?}"
            );

            let refresh =
                decode_jwt_payload(body["refresh_token"].as_str().expect("refresh_token"));
            assert_eq!(
                refresh["azp"], client_id,
                "the refresh token must carry the same client: {refresh:?}"
            );

            let id_token = body["id_token"]
                .as_str()
                .expect("an openid grant must yield an id_token");
            let id_claims = decode_jwt_payload(id_token);
            assert_eq!(
                id_claims["aud"], client_id,
                "the id_token must be audienced to the client: {id_claims:?}"
            );
        });
    }

    #[test]
    #[ignore]
    fn a_scope_the_client_does_not_have_is_refused_at_initiation() {
        let server = make_server();
        rt().block_on(async {
            let admin_token = get_admin_token(&server).await;
            let client_id = create_device_client(&server, &admin_token).await;

            let resp = initiate_raw(
                &server,
                &[
                    ("client_id", client_id.as_str()),
                    ("scope", "openid not-a-scope-of-this-client"),
                ],
            )
            .await;

            assert_eq!(
                resp.status_code(),
                400,
                "an unassigned scope must be refused before any user is prompted: {}",
                resp.text()
            );
            let body: Value = resp.json();
            assert_eq!(body["error"], "invalid_scope", "body: {body:?}");
        });
    }

    #[test]
    #[ignore]
    fn second_poll_after_token_issuance_returns_invalid_grant() {
        let server = make_server();
        rt().block_on(async {
            let admin_token = get_admin_token(&server).await;
            let client_id = create_device_client(&server, &admin_token).await;

            let init_body = initiate(&server, &client_id, Some("openid")).await;
            let device_code = init_body["device_code"].as_str().expect("device_code");
            let user_code = init_body["user_code"].as_str().expect("user_code");

            let verify_resp = verify(&server, &sign_in(&server).await, user_code, "approve").await;
            assert_eq!(
                verify_resp.status_code(),
                200,
                "approve failed: {}",
                verify_resp.text()
            );

            let first = poll(&server, &client_id, device_code).await;
            assert_eq!(
                first.status_code(),
                200,
                "first poll must issue a token: {}",
                first.text()
            );

            let second = poll(&server, &client_id, device_code).await;
            assert_eq!(
                second.status_code(),
                400,
                "a device_code must not be replayable: {}",
                second.text()
            );
            let body: Value = second.json();
            assert_eq!(
                body["error"], "invalid_grant",
                "replay must be refused as invalid_grant: {body:?}"
            );
        });
    }

    #[test]
    #[ignore]
    fn poll_before_verify_returns_authorization_pending() {
        let server = make_server();
        rt().block_on(async {
            let admin_token = get_admin_token(&server).await;
            let client_id = create_device_client(&server, &admin_token).await;

            let init_body = initiate(&server, &client_id, None).await;
            let device_code = init_body["device_code"].as_str().expect("device_code");

            let poll_resp = poll(&server, &client_id, device_code).await;
            assert_eq!(
                poll_resp.status_code(),
                400,
                "expected 400, got: {}",
                poll_resp.text()
            );
            let body: Value = poll_resp.json();
            assert_eq!(
                body["error"], "authorization_pending",
                "unexpected error body: {body}"
            );
        });
    }

    #[test]
    #[ignore]
    fn two_polls_within_interval_returns_slow_down() {
        let server = make_server();
        rt().block_on(async {
            let admin_token = get_admin_token(&server).await;
            let client_id = create_device_client(&server, &admin_token).await;

            let init_body = initiate(&server, &client_id, None).await;
            let device_code = init_body["device_code"].as_str().expect("device_code");

            // First poll records last_polled_at → authorization_pending.
            let poll1 = poll(&server, &client_id, device_code).await;
            assert_eq!(
                poll1.status_code(),
                400,
                "poll #1 expected 400: {}",
                poll1.text()
            );
            let body1: Value = poll1.json();
            assert_eq!(
                body1["error"], "authorization_pending",
                "poll #1 unexpected error: {body1}"
            );

            // Second poll arrives within the 5-second interval → slow_down.
            let poll2 = poll(&server, &client_id, device_code).await;
            assert_eq!(
                poll2.status_code(),
                400,
                "poll #2 expected 400: {}",
                poll2.text()
            );
            let body2: Value = poll2.json();
            assert_eq!(
                body2["error"], "slow_down",
                "poll #2 unexpected error: {body2}"
            );
        });
    }

    #[test]
    #[ignore]
    fn poll_after_expiry_returns_expired_token() {
        let server = make_server();
        rt().block_on(async {
            let admin_token = get_admin_token(&server).await;
            let client_id = create_device_client(&server, &admin_token).await;

            let init_body = initiate(&server, &client_id, None).await;
            let device_code = init_body["device_code"].as_str().expect("device_code");

            // Validate the device_code is a UUID before interpolating it into SQL.
            let dc = uuid::Uuid::parse_str(device_code).expect("device_code is a uuid");
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "UPDATE device_auth_sessions SET expires_at = now() - interval '1 hour' WHERE device_code = '{}'",
                dc
            )))
            .execute(&shared_ctx().pool)
            .await
            .expect("expire session");

            let poll_resp = poll(&server, &client_id, device_code).await;
            assert_eq!(
                poll_resp.status_code(),
                400,
                "expected 400 for expired session: {}",
                poll_resp.text()
            );
            let body: Value = poll_resp.json();
            assert_eq!(
                body["error"],
                "expired_token",
                "unexpected error body: {body}"
            );
        });
    }

    #[test]
    #[ignore]
    fn poll_after_deny_returns_access_denied() {
        let server = make_server();
        rt().block_on(async {
            let admin_token = get_admin_token(&server).await;
            let client_id = create_device_client(&server, &admin_token).await;

            let init_body = initiate(&server, &client_id, None).await;
            let device_code = init_body["device_code"].as_str().expect("device_code");
            let user_code = init_body["user_code"].as_str().expect("user_code");

            let deny_resp = verify(&server, &sign_in(&server).await, user_code, "deny").await;
            assert_eq!(
                deny_resp.status_code(),
                200,
                "deny failed: {}",
                deny_resp.text()
            );
            let deny_body: Value = deny_resp.json();
            assert_eq!(deny_body["status"], "denied");

            let poll_resp = poll(&server, &client_id, device_code).await;
            assert_eq!(
                poll_resp.status_code(),
                400,
                "expected 400 after deny: {}",
                poll_resp.text()
            );
            let body: Value = poll_resp.json();
            assert_eq!(
                body["error"], "access_denied",
                "unexpected error body: {body}"
            );
        });
    }

    #[test]
    #[ignore]
    fn user_codes_are_unique_across_many_initiates() {
        // The deterministic collision-retry path itself is covered by the unit
        // test `initiate_retries_on_user_code_collision` in
        // `core/src/domain/authentication/device_flow/services.rs`; a true
        // random collision cannot be forced through the HTTP layer, so this
        // asserts the generation+uniqueness machinery end-to-end.
        let server = make_server();
        rt().block_on(async {
            let admin_token = get_admin_token(&server).await;
            let client_id = create_device_client(&server, &admin_token).await;

            let mut user_codes = HashSet::new();
            for _ in 0..30 {
                let body = initiate(&server, &client_id, None).await;
                let code = body["user_code"]
                    .as_str()
                    .expect("user_code in response")
                    .to_string();
                user_codes.insert(code);
            }

            assert_eq!(user_codes.len(), 30, "expected 30 unique user codes");
        });
    }

    #[test]
    #[ignore]
    fn poll_with_mismatched_client_returns_invalid_client() {
        let server = make_server();
        rt().block_on(async {
            let admin_token = get_admin_token(&server).await;

            // Client A initiates the flow.
            let client_a = create_device_client(&server, &admin_token).await;
            // Client B is a separate device-grant-enabled client.
            let client_b = create_device_client(&server, &admin_token).await;

            let init_body = initiate(&server, &client_a, None).await;
            let device_code = init_body["device_code"].as_str().expect("device_code");

            // Poll with A's device_code but B's client_id — exercises the
            // device_code ↔ client binding check, not merely "client not found".
            let poll_resp = poll(&server, &client_b, device_code).await;
            assert_eq!(
                poll_resp.status_code(),
                400,
                "expected 400 for mismatched client: {}",
                poll_resp.text()
            );
            let body: Value = poll_resp.json();
            assert_eq!(
                body["error"], "invalid_client",
                "unexpected error body: {body}"
            );
        });
    }

    #[test]
    #[ignore]
    fn the_seeded_admin_cli_cannot_start_a_device_flow() {
        let server = make_server();
        rt().block_on(async {
            let resp = initiate_raw(&server, &[("client_id", "admin-cli")]).await;
            let body: Value = resp.json();

            assert_eq!(resp.status_code(), 400, "body: {body:?}");
            assert_eq!(body["error"], "unauthorized_client", "body: {body:?}");
            assert!(body.get("device_code").is_none(), "body: {body:?}");
        });
    }

    #[test]
    #[ignore]
    fn ghsa_67x3_q9vp_932h_the_delivery_history_gives_no_usable_device_code() {
        let server = make_server();
        rt().block_on(async {
            let admin_token = get_admin_token(&server).await;
            let client_id = create_device_client(&server, &admin_token).await;
            let created = server
                .post(&format!("/realms/{}/webhooks", realm()))
                .add_header("Authorization", auth_header(&admin_token))
                .json(&json!({
                    "endpoint": "https://example.com/hook",
                    "subscribers": ["auth.device_flow.initiated"],
                    "headers": {},
                }))
                .await;
            assert_eq!(created.status_code(), 200, "{}", created.text());
            let webhook_id = created.json::<Value>()["data"]["id"]
                .as_str()
                .and_then(|id| Uuid::parse_str(id).ok())
                .expect("webhook id in response");

            let started = initiate(&server, &client_id, None).await;
            let device_code = started["device_code"].as_str().expect("device_code");

            let delivery_id: Uuid = sqlx::query_scalar(
                "SELECT d.id FROM webhook_deliveries d \
                 JOIN clients c ON c.id::text = d.payload->'data'->>'client_id' \
                 WHERE d.webhook_id = $1 AND c.client_id = $2",
            )
            .bind(webhook_id)
            .bind(&client_id)
            .fetch_one(&shared_ctx().pool)
            .await
            .expect("the event is queued");
            let delivery = server
                .get(&format!(
                    "/realms/{}/webhooks/{webhook_id}/deliveries/{delivery_id}",
                    realm()
                ))
                .add_header("Authorization", auth_header(&admin_token))
                .await;
            assert_eq!(delivery.status_code(), 200, "{}", delivery.text());
            assert!(
                !delivery.text().contains(device_code),
                "{}",
                delivery.text()
            );

            let payload: Value =
                sqlx::query_scalar("SELECT payload FROM webhook_deliveries WHERE id = $1")
                    .bind(delivery_id)
                    .fetch_one(&shared_ctx().pool)
                    .await
                    .expect("stored payload");
            for field in ["device_code", "session_id"] {
                let sent = payload["data"][field]
                    .as_str()
                    .expect("the event identifies the session");
                let stolen = poll(&server, &client_id, sent).await;
                assert_eq!(stolen.status_code(), 400, "{field}: {}", stolen.text());
                assert_ne!(
                    stolen.json::<Value>()["error"],
                    "authorization_pending",
                    "{field}: {}",
                    stolen.text()
                );
            }
            let own = poll(&server, &client_id, device_code).await;
            assert_eq!(
                own.json::<Value>()["error"],
                "authorization_pending",
                "{}",
                own.text()
            );
        });
    }
}
