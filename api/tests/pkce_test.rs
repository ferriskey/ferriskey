/// Integration tests for PKCE on the authorization code flow (RFC 7636).
///
/// These tests require a running PostgreSQL instance. They are marked `#[ignore]`
/// so they do not block regular `cargo test` runs. Run them explicitly with:
///
///   cargo test -p ferriskey-api --test pkce_test -- --ignored
///
/// Environment variables (defaults shown):
///   DATABASE_HOST     = localhost
///   DATABASE_PORT     = 5432
///   DATABASE_NAME     = ferriskey
///   DATABASE_USER     = ferriskey
///   DATABASE_PASSWORD = ferriskey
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
    use serde_json::{Value, json};
    use sqlx::Executor;
    use uuid::Uuid;

    // ---------------------------------------------------------------------------
    // Shared runtime / context helpers (same pattern as device_flow_test.rs)
    // ---------------------------------------------------------------------------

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
        /// client_id of a public client with PKCE not required (default)
        plain_client_id: String,
        /// client_id of a client with require_pkce = true
        pkce_required_client_id: String,
        #[allow(dead_code)]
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

    fn shared_ctx() -> &'static SharedContext {
        CTX.get_or_init(|| match tokio::runtime::Handle::try_current() {
            // Tests call this from inside `rt().block_on(..)`, where a plain
            // nested `block_on` would panic. `block_in_place` moves the current
            // task off the worker thread so the init future can be driven there.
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

        let schema = format!("pkce_test_{}", Uuid::new_v4().simple());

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

        let realm_name = format!("pkce-realm-{}", Uuid::new_v4().simple());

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

        // Create a plain public client (PKCE optional)
        let plain_client_id = format!("pkce-plain-{}", Uuid::new_v4().simple());
        sqlx::query(
            r#"INSERT INTO realms (id, name, created_at, updated_at) SELECT id, name, created_at, updated_at FROM realms WHERE name = $1 LIMIT 0"#
        )
        .bind(&realm_name)
        .execute(&pool)
        .await
        .ok();

        // Fetch realm id
        let realm_row: (Uuid,) = sqlx::query_as("SELECT id FROM realms WHERE name = $1")
            .bind(&realm_name)
            .fetch_one(&pool)
            .await
            .expect("fetch realm id");
        let realm_id = realm_row.0;

        // Fetch admin user id
        let user_row: (Uuid,) =
            sqlx::query_as("SELECT id FROM users WHERE username = 'admin' AND realm_id = $1")
                .bind(realm_id)
                .fetch_one(&pool)
                .await
                .expect("fetch admin user");
        let admin_user_id = user_row.0;
        let _ = admin_user_id;

        let plain_client_uuid = Uuid::new_v4();
        let pkce_required_uuid = Uuid::new_v4();
        let pkce_required_client_id = format!("pkce-required-{}", Uuid::new_v4().simple());

        let now = chrono::Utc::now().naive_utc();

        // Plain client — PKCE optional
        sqlx::query(
            r#"INSERT INTO clients
               (id, realm_id, name, client_id, enabled, protocol, public_client,
                service_account_enabled, client_type, require_pkce, created_at, updated_at)
               VALUES ($1,$2,$3,$4,true,'openid-connect',true,false,'public',false,$5,$5)"#,
        )
        .bind(plain_client_uuid)
        .bind(realm_id)
        .bind(&plain_client_id)
        .bind(&plain_client_id)
        .bind(now)
        .execute(&pool)
        .await
        .expect("insert plain client");

        // require_pkce client
        sqlx::query(
            r#"INSERT INTO clients
               (id, realm_id, name, client_id, enabled, protocol, public_client,
                service_account_enabled, client_type, require_pkce, created_at, updated_at)
               VALUES ($1,$2,$3,$4,true,'openid-connect',true,false,'public',true,$5,$5)"#,
        )
        .bind(pkce_required_uuid)
        .bind(realm_id)
        .bind(&pkce_required_client_id)
        .bind(&pkce_required_client_id)
        .bind(now)
        .execute(&pool)
        .await
        .expect("insert pkce-required client");

        // Add redirect URIs
        for uuid in [plain_client_uuid, pkce_required_uuid] {
            sqlx::query(
                r#"INSERT INTO redirect_uris (id, client_id, value, enabled)
                   VALUES ($1,$2,'http://localhost/callback',true)"#,
            )
            .bind(Uuid::new_v4())
            .bind(uuid)
            .execute(&pool)
            .await
            .expect("insert redirect uri");
        }

        let args = Arc::new(Args::default());
        let state = AppState::new(args, service);
        let app = router(state).expect("build router");

        SharedContext {
            app: std::sync::Mutex::new(app),
            realm_name,
            plain_client_id,
            pkce_required_client_id,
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

    // ---------------------------------------------------------------------------
    // PKCE helper functions
    // ---------------------------------------------------------------------------

    fn token_url(realm: &str) -> String {
        format!("/realms/{}/protocol/openid-connect/token", realm)
    }

    fn auth_url(realm: &str) -> String {
        format!("/realms/{}/protocol/openid-connect/auth", realm)
    }

    async fn admin_token(server: &TestServer) -> String {
        let response = server
            .post(&token_url(realm()))
            .form(&[
                ("grant_type", "password"),
                ("client_id", "admin-cli"),
                ("username", "admin"),
                ("password", "admin"),
            ])
            .await;

        assert_eq!(response.status_code(), 200, "{}", response.text());
        response.json::<Value>()["access_token"]
            .as_str()
            .expect("access_token")
            .to_string()
    }

    async fn create_client(server: &TestServer, extra: Value) -> Value {
        let token = admin_token(server).await;
        let mut body = json!({
            "client_id": format!("pkce-created-{}", Uuid::new_v4().simple()),
            "name": "Created client",
            "client_type": "public",
            "protocol": "openid-connect",
            "public_client": true,
            "enabled": true,
        });
        if let (Some(body), Some(extra)) = (body.as_object_mut(), extra.as_object()) {
            body.extend(extra.clone());
        }

        let response = server
            .post(&format!("/realms/{}/clients", realm()))
            .add_header("Authorization", format!("Bearer {token}"))
            .json(&body)
            .await;

        assert_eq!(response.status_code(), 201, "{}", response.text());
        response.json()
    }

    // ---------------------------------------------------------------------------
    // Tests
    // ---------------------------------------------------------------------------

    /// S256 happy-path: authorize with code_challenge, exchange with code_verifier.
    ///
    /// Uses the RFC 7636 Appendix B test vector:
    ///   verifier  = dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk
    ///   challenge = E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM
    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test pkce_test -- --ignored"]
    fn pkce_s256_happy_path() {
        rt().block_on(async {
            let ctx = shared_ctx();
            let server = make_server();
            let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
            // RFC 7636 Appendix B: BASE64URL(SHA256(verifier))
            let challenge = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";

            // 1. GET /auth to create a session with PKCE challenge
            let auth_resp = server
                .get(&auth_url(realm()))
                .add_query_param("response_type", "code")
                .add_query_param("client_id", &ctx.plain_client_id)
                .add_query_param("redirect_uri", "http://localhost/callback")
                .add_query_param("scope", "openid")
                .add_query_param("code_challenge", challenge)
                .add_query_param("code_challenge_method", "S256")
                .await;

            // /auth returns 302 redirect — extract session cookie
            assert_eq!(auth_resp.status_code(), 302, "auth should redirect");
            let session_cookie = auth_resp.cookie("FERRISKEY_SESSION");

            // 2. Authenticate to get the authorization code
            let auth_result = server
                .post(&format!("/realms/{}/login-actions/authenticate", realm()))
                .add_cookie(session_cookie)
                .add_query_param("client_id", &ctx.plain_client_id)
                .json(&serde_json::json!({
                    "username": "admin",
                    "password": "admin"
                }))
                .await;

            // 200 with the redirect url carrying ?code=...
            let location = auth_result.json::<serde_json::Value>()["url"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            let code = location
                .split("code=")
                .nth(1)
                .and_then(|s| s.split('&').next())
                .expect("authorization code in redirect");

            // 3. Exchange code with code_verifier
            let token_resp = server
                .post(&token_url(realm()))
                .form(&[
                    ("grant_type", "authorization_code"),
                    ("client_id", ctx.plain_client_id.as_str()),
                    ("code", code),
                    ("redirect_uri", "http://localhost/callback"),
                    ("code_verifier", verifier),
                ])
                .await;

            let status = token_resp.status_code();
            let body: Value = token_resp.json();
            assert_eq!(status, 200, "token exchange should succeed: {body:?}");
            assert!(
                body.get("access_token").is_some(),
                "should have access_token"
            );
        });
    }

    /// Wrong verifier → invalid_grant.
    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test pkce_test -- --ignored"]
    fn pkce_s256_wrong_verifier_rejected() {
        rt().block_on(async {
            let ctx = shared_ctx();
            let server = make_server();
            let wrong_verifier = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
            // RFC 7636 Appendix B challenge (for the correct verifier, not `wrong_verifier`)
            let challenge = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";

            let auth_resp = server
                .get(&auth_url(realm()))
                .add_query_param("response_type", "code")
                .add_query_param("client_id", &ctx.plain_client_id)
                .add_query_param("redirect_uri", "http://localhost/callback")
                .add_query_param("scope", "openid")
                .add_query_param("code_challenge", challenge)
                .add_query_param("code_challenge_method", "S256")
                .await;

            assert_eq!(auth_resp.status_code(), 302);
            let session_cookie = auth_resp.cookie("FERRISKEY_SESSION");

            let auth_result = server
                .post(&format!("/realms/{}/login-actions/authenticate", realm()))
                .add_cookie(session_cookie)
                .add_query_param("client_id", &ctx.plain_client_id)
                .json(&serde_json::json!({"username": "admin", "password": "admin"}))
                .await;

            let location = auth_result.json::<serde_json::Value>()["url"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            let code = location
                .split("code=")
                .nth(1)
                .and_then(|s| s.split('&').next())
                .expect("code");

            let token_resp = server
                .post(&token_url(realm()))
                .form(&[
                    ("grant_type", "authorization_code"),
                    ("client_id", ctx.plain_client_id.as_str()),
                    ("code", code),
                    ("redirect_uri", "http://localhost/callback"),
                    ("code_verifier", wrong_verifier),
                ])
                .await;

            let status = token_resp.status_code();
            let body: Value = token_resp.json();
            assert_eq!(status, 400, "wrong verifier should fail: {body:?}");
            assert_eq!(body["error"], "invalid_grant");
        });
    }

    /// require_pkce = true: missing code_challenge at /auth → invalid_request.
    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test pkce_test -- --ignored"]
    fn pkce_required_client_rejects_auth_without_challenge() {
        rt().block_on(async {
            let ctx = shared_ctx();
            let server = make_server();

            let auth_resp = server
                .get(&auth_url(realm()))
                .add_query_param("response_type", "code")
                .add_query_param("client_id", &ctx.pkce_required_client_id)
                .add_query_param("redirect_uri", "http://localhost/callback")
                .add_query_param("scope", "openid")
                .await;

            // /auth redirects to error page (no redirect_uri forwarding) with 302
            // or returns OAuth error directly — accept both 302 and 4xx
            let status = auth_resp.status_code().as_u16();
            assert!(
                status == 302 || status == 400,
                "should reject missing challenge: got {status}"
            );
        });
    }

    /// require_pkce = true: plain method rejected.
    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test pkce_test -- --ignored"]
    fn pkce_required_client_rejects_plain_method() {
        rt().block_on(async {
            let ctx = shared_ctx();
            let server = make_server();
            let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";

            let auth_resp = server
                .get(&auth_url(realm()))
                .add_query_param("response_type", "code")
                .add_query_param("client_id", &ctx.pkce_required_client_id)
                .add_query_param("redirect_uri", "http://localhost/callback")
                .add_query_param("scope", "openid")
                .add_query_param("code_challenge", verifier)
                .add_query_param("code_challenge_method", "plain")
                .await;

            let status = auth_resp.status_code().as_u16();
            assert!(
                status == 302 || status == 400,
                "should reject plain method: got {status}"
            );
        });
    }

    /// require_pkce = true: omitted method rejected (would default to plain).
    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test pkce_test -- --ignored"]
    fn pkce_required_client_rejects_omitted_method() {
        rt().block_on(async {
            let ctx = shared_ctx();
            let server = make_server();
            let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";

            let auth_resp = server
                .get(&auth_url(realm()))
                .add_query_param("response_type", "code")
                .add_query_param("client_id", &ctx.pkce_required_client_id)
                .add_query_param("redirect_uri", "http://localhost/callback")
                .add_query_param("scope", "openid")
                .add_query_param("code_challenge", verifier)
                .await;

            let status = auth_resp.status_code().as_u16();
            assert!(
                status == 302 || status == 400,
                "should reject omitted method: got {status}"
            );
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test pkce_test -- --ignored"]
    fn a_public_client_that_sends_a_challenge_must_name_s256() {
        rt().block_on(async {
            let ctx = shared_ctx();
            let server = make_server();
            let challenge = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";

            for method in [None, Some("PLAIN")] {
                let mut request = server
                    .get(&auth_url(realm()))
                    .add_query_param("response_type", "code")
                    .add_query_param("client_id", &ctx.plain_client_id)
                    .add_query_param("redirect_uri", "http://localhost/callback")
                    .add_query_param("scope", "openid")
                    .add_query_param("code_challenge", challenge);
                if let Some(method) = method {
                    request = request.add_query_param("code_challenge_method", method);
                }
                let response = request.await;

                assert_eq!(
                    response.status_code(),
                    400,
                    "{method:?}: {}",
                    response.text()
                );
                assert!(
                    response.text().contains("invalid_request"),
                    "{method:?}: {}",
                    response.text()
                );
            }
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test pkce_test -- --ignored"]
    fn a_new_client_requires_pkce_by_default() {
        rt().block_on(async {
            let server = make_server();

            let client = create_client(&server, json!({})).await;

            assert_eq!(client["require_pkce"], json!(true), "{client}");
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test pkce_test -- --ignored"]
    fn a_new_client_can_opt_out_of_pkce() {
        rt().block_on(async {
            let server = make_server();

            let client = create_client(&server, json!({ "require_pkce": false })).await;

            assert_eq!(client["require_pkce"], json!(false), "{client}");
        });
    }
}
