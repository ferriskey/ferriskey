/// Integration test for the portal theme HTTP endpoints.
///
/// This test requires a running PostgreSQL instance.  It is marked `#[ignore]`
/// so it does not block regular `cargo test` runs.  Run it explicitly with:
///
///   cargo test -p ferriskey-api --test portal_theme_test -- --ignored
///
/// All assertions are bundled into a single test because `axum-prometheus`
/// installs a process-global metrics recorder, which prevents building more
/// than one router per test binary.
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

    use axum::http::HeaderValue;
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

    fn env_or(key: &str, default: &str) -> String {
        env::var(key).unwrap_or_else(|_| default.to_string())
    }

    fn env_u16_or(key: &str, default: u16) -> u16 {
        env::var(key)
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(default)
    }

    fn auth_header(token: &str) -> HeaderValue {
        format!("Bearer {}", token).parse().unwrap()
    }

    #[tokio::test]
    #[ignore]
    async fn portal_theme_endpoints_full_lifecycle() {
        let db_host = env_or("DATABASE_HOST", "localhost");
        let db_port = env_u16_or("DATABASE_PORT", 5432);
        let db_name = env_or("DATABASE_NAME", "ferriskey");
        let db_user = env_or("DATABASE_USER", "ferriskey");
        let db_password = env_or("DATABASE_PASSWORD", "ferriskey");

        let schema = format!("portal_theme_test_{}", Uuid::new_v4().simple());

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
        let state = AppState::new(args, service);
        let app = router(state).expect("build router");
        let server = TestServer::new(app).expect("create test server");

        // --- Admin endpoint requires auth.
        let unauth = server
            .get(&format!("/realms/{}/portal/theme", realm_name))
            .await;
        assert_ne!(
            unauth.status_code(),
            200,
            "admin GET must reject unauthenticated requests"
        );

        // --- Get an admin token.
        let token_response = server
            .post(&format!(
                "/realms/{}/protocol/openid-connect/token",
                realm_name
            ))
            .form(&[
                ("grant_type", "password"),
                ("client_id", "admin-cli"),
                ("username", "admin"),
                ("password", "admin"),
            ])
            .await;
        assert_eq!(token_response.status_code(), 200, "token request failed");
        let token_body: Value = token_response.json();
        let token = token_body["access_token"]
            .as_str()
            .expect("access_token in response")
            .to_string();

        // --- GET theme returns defaults when nothing has been stored.
        let initial_get = server
            .get(&format!("/realms/{}/portal/theme", realm_name))
            .add_header("Authorization", auth_header(&token))
            .await;
        assert_eq!(initial_get.status_code(), 200);
        let initial_body: Value = initial_get.json();
        assert!(initial_body["data"]["colors"]["primaryButton"].is_string());
        assert!(initial_body["data"]["fonts"]["baseSize"].is_number());
        assert!(initial_body["data"]["borders"]["buttonRadius"].is_number());

        // --- PUT then GET round-trips a partial config.
        let put_response = server
            .put(&format!("/realms/{}/portal/theme", realm_name))
            .add_header("Authorization", auth_header(&token))
            .json(&json!({
                "config": {
                    "colors": { "primaryButton": "#ff00aa" }
                }
            }))
            .await;
        assert_eq!(put_response.status_code(), 200);
        let put_body: Value = put_response.json();
        assert_eq!(
            put_body["data"]["config"]["colors"]["primaryButton"],
            "#ff00aa"
        );

        let after_put_get = server
            .get(&format!("/realms/{}/portal/theme", realm_name))
            .add_header("Authorization", auth_header(&token))
            .await;
        assert_eq!(after_put_get.status_code(), 200);
        let after_put_body: Value = after_put_get.json();
        assert_eq!(after_put_body["data"]["colors"]["primaryButton"], "#ff00aa");

        // --- A second PUT overwrites the existing row (no duplicate inserted).
        let overwrite = server
            .put(&format!("/realms/{}/portal/theme", realm_name))
            .add_header("Authorization", auth_header(&token))
            .json(&json!({ "config": { "colors": { "primaryButton": "#222222" } } }))
            .await;
        assert_eq!(overwrite.status_code(), 200);

        let count: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM portal_themes")
            .fetch_one(&pool)
            .await
            .expect("count theme rows");
        assert_eq!(
            count.0, 1,
            "upsert must update in place rather than insert duplicates"
        );

        // --- Login settings endpoint embeds the saved theme config (no auth required).
        let login_settings = server
            .get(&format!("/realms/{}/login-settings", realm_name))
            .await;
        assert_eq!(login_settings.status_code(), 200);
        let login_body: Value = login_settings.json();
        assert_eq!(login_body["theme"]["colors"]["primaryButton"], "#222222");

        // Page requirements need no token.
        // The login page reads them before sign-in.
        let requirements = server
            .get(&format!("/realms/{}/portal/page-requirements", realm_name))
            .await;
        assert_eq!(
            requirements.status_code(),
            200,
            "page requirements must not require a token"
        );
        let requirements_body: Value = requirements.json();
        let login_requirements = requirements_body["data"]
            .as_array()
            .expect("requirements array")
            .iter()
            .find(|entry| entry["page_type"] == "login")
            .expect("login page requirements");
        assert!(
            login_requirements["required_blocks"]
                .as_array()
                .expect("required blocks")
                .contains(&json!("password_input"))
        );

        let active_url = format!("/realms/{}/portal/active?page_type=login", realm_name);
        let deactivate_url = format!("/realms/{}/portal/themes/deactivate", realm_name);

        let active_before: Value = server.get(&active_url).await.json();
        assert!(
            active_before["theme_id"].is_string(),
            "the PUT above must leave an active theme: {active_before}"
        );

        let anonymous_deactivate = server.post(&deactivate_url).await;
        assert_eq!(anonymous_deactivate.status_code(), 401);
        let still_active: Value = server.get(&active_url).await.json();
        assert_eq!(still_active["theme_id"], active_before["theme_id"]);

        let deactivate = server
            .post(&deactivate_url)
            .add_header("Authorization", auth_header(&token))
            .await;
        assert_eq!(deactivate.status_code(), 204, "{}", deactivate.text());
        assert!(deactivate.text().is_empty());

        let active_after = server.get(&active_url).await;
        assert_eq!(active_after.status_code(), 200);
        let active_after: Value = active_after.json();
        assert!(active_after["theme_id"].is_null(), "{active_after}");
        assert!(active_after["layout_id"].is_null(), "{active_after}");
        assert_eq!(active_after["page_tree"], json!([]));
        assert_eq!(
            active_after["design_tokens"], initial_body["data"],
            "the default tokens must replace those of the deactivated theme"
        );

        let kept: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM portal_themes")
            .fetch_one(&pool)
            .await
            .expect("count theme rows");
        assert_eq!(kept.0, 1, "deactivating must not delete the theme");

        let deactivate_again = server
            .post(&deactivate_url)
            .add_header("Authorization", auth_header(&token))
            .await;
        assert_eq!(
            deactivate_again.status_code(),
            204,
            "{}",
            deactivate_again.text()
        );

        // --- OpenAPI exposes the admin endpoint.
        let openapi_response = server.get("/api-docs/openapi.json").await;
        assert_eq!(openapi_response.status_code(), 200);
        let openapi_body: Value = openapi_response.json();
        let paths = &openapi_body["paths"];
        assert!(paths["/realms/{realm_name}/portal/theme"].is_object());
        assert!(paths["/realms/{realm_name}/portal/page-requirements"]["get"].is_object());
        assert!(paths["/realms/{realm_name}/portal/themes/deactivate"]["post"].is_object());

        // --- Cleanup.
        let drop_schema = format!("DROP SCHEMA IF EXISTS \"{}\" CASCADE", schema);
        for attempt in 1.. {
            match admin_pool
                .execute(sqlx::query(sqlx::AssertSqlSafe(drop_schema.clone())))
                .await
            {
                Ok(_) => break,
                Err(sqlx::Error::Database(error))
                    if error.code().as_deref() == Some("40P01") && attempt < 5 => {}
                Err(error) => panic!("drop schema: {error:?}"),
            }
        }
    }
}
