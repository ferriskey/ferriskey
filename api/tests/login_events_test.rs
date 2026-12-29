/// Integration tests for #2220: login security events carrying request context
/// (`ip_address`, `user_agent`, `trace_id`), dedicated `client_id`, working
/// `client_id` filtering across both login and client-management events, realm
/// PII mode transformation, and tamper-evident hash chain verification.
///
/// Require a running PostgreSQL instance. Run with:
///
///   cargo test -p ferriskey-api --test login_events_test -- --ignored
mod common;

use common::{CALLBACK, ClientSpec, TestApp, app, authorize, forwarded_app, rt};
use ferriskey_core::domain::seawatch::entities::SecurityEvent;
use ferriskey_core::domain::seawatch::hashing::{VerifyResult, verify_chain};
use ferriskey_core::domain::seawatch::pii::{
    hash_unknown_identifier, mask_ip, mask_user_agent, pseudonymise,
};
use serde_json::{Value, json};
use std::collections::HashMap;
use uuid::Uuid;

async fn fetch_events(
    server: &axum_test::TestServer,
    test_app: &TestApp,
    token: &str,
    query: &str,
) -> Vec<Value> {
    let path = if query.is_empty() {
        test_app.path("/seawatch/v1/security-events?limit=100")
    } else {
        test_app.path(&format!("/seawatch/v1/security-events?limit=100&{query}"))
    };
    let resp = server.get(&path).authorization_bearer(token).await;
    assert_eq!(
        resp.status_code(),
        200,
        "fetch security events ({path}): {}",
        resp.text()
    );
    resp.json::<Value>()["data"]
        .as_array()
        .expect("data array")
        .clone()
}

async fn verify_realm_chain(
    server: &axum_test::TestServer,
    test_app: &TestApp,
    token: &str,
    realm_id: Uuid,
) {
    let ordered_ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM security_events WHERE realm_id = $1 ORDER BY created_at ASC, id ASC",
    )
    .bind(realm_id)
    .fetch_all(&test_app.pool)
    .await
    .expect("fetch chain order");

    assert!(!ordered_ids.is_empty(), "expected chained events in realm");

    let mut by_id: HashMap<Uuid, SecurityEvent> = HashMap::new();
    let mut page = 1u32;
    loop {
        let resp = server
            .get(&test_app.path(&format!(
                "/seawatch/v1/security-events?page={page}&limit=100"
            )))
            .authorization_bearer(token)
            .await;
        assert_eq!(resp.status_code(), 200, "list events: {}", resp.text());
        let body: Value = resp.json();
        let rows = body["data"].as_array().expect("data array");
        if rows.is_empty() {
            break;
        }
        for row in rows {
            let event: SecurityEvent =
                serde_json::from_value(row.clone()).expect("deserialize SecurityEvent");
            by_id.insert(event.id.0, event);
        }
        if body["metadata"]["next_page"].is_null() {
            break;
        }
        page += 1;
    }

    let ordered: Vec<SecurityEvent> = ordered_ids
        .into_iter()
        .map(|id| {
            by_id
                .remove(&id)
                .unwrap_or_else(|| panic!("event {id} missing from API listing"))
        })
        .collect();

    assert_eq!(verify_chain(&ordered), VerifyResult::Ok);
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test login_events_test -- --ignored"]
fn interactive_login_success_and_failure_carry_context_and_client_id() {
    let test_app = app();
    rt().block_on(async {
        let admin_srv = test_app.server();
        let token = test_app.admin_token(&admin_srv).await;
        let client = test_app.client(ClientSpec::public()).await;
        let user = test_app.user(&admin_srv, "Interactive-Pass-1!").await;

        let peer_srv = test_app.main_port_reached_from("198.51.100.77:54321");

        // 1. Failed interactive login with spoofed X-Forwarded-For (must be ignored
        //    because trust_forwarded_for is false), User-Agent, and W3C traceparent.
        let auth_resp = authorize(&peer_srv, test_app, &client.client_id, &[]).await;
        assert_eq!(auth_resp.status_code(), 302);
        let session_cookie = auth_resp.cookie("FERRISKEY_SESSION");

        let failed = peer_srv
            .post(&test_app.path("/login-actions/authenticate"))
            .add_cookie(session_cookie.clone())
            .add_query_param("client_id", &client.client_id)
            .add_header("x-forwarded-for", "203.0.113.1")
            .add_header("user-agent", "FerrisInteractive/1.0")
            .add_header(
                "traceparent",
                "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
            )
            .json(&json!({ "username": user.username, "password": "wrong-password" }))
            .await;
        assert_ne!(failed.status_code(), 200);

        // 2. Successful interactive login with x-request-id fallback.
        let succeeded = peer_srv
            .post(&test_app.path("/login-actions/authenticate"))
            .add_cookie(session_cookie)
            .add_query_param("client_id", &client.client_id)
            .add_header("x-forwarded-for", "203.0.113.2")
            .add_header("user-agent", "FerrisInteractive/1.0")
            .add_header("x-request-id", "req-interactive-ok")
            .json(&json!({ "username": user.username, "password": user.password }))
            .await;
        assert_eq!(
            succeeded.status_code(),
            200,
            "interactive login failed: {}",
            succeeded.text()
        );

        let events = fetch_events(
            &admin_srv,
            test_app,
            &token,
            &format!("client_id={}", client.id),
        )
        .await;

        let failure_event = events
            .iter()
            .find(|e| {
                e["event_type"] == "login_failure"
                    && e["actor_id"].as_str() == Some(user.id.as_str())
            })
            .unwrap_or_else(|| {
                panic!(
                    "expected login_failure for client {}: {events:?}",
                    client.id
                )
            });
        assert_eq!(failure_event["client_id"], json!(client.id));
        assert_eq!(failure_event["ip_address"], json!("198.51.100.77"));
        assert_eq!(failure_event["user_agent"], json!("FerrisInteractive/1.0"));
        assert_eq!(
            failure_event["trace_id"],
            json!("4bf92f3577b34da6a3ce929d0e0e4736")
        );

        let success_event = events
            .iter()
            .find(|e| {
                e["event_type"] == "login_success"
                    && e["actor_id"].as_str() == Some(user.id.as_str())
            })
            .unwrap_or_else(|| {
                panic!(
                    "expected login_success for client {}: {events:?}",
                    client.id
                )
            });
        assert_eq!(success_event["client_id"], json!(client.id));
        assert_eq!(success_event["ip_address"], json!("198.51.100.77"));
        assert_eq!(success_event["user_agent"], json!("FerrisInteractive/1.0"));
        assert_eq!(success_event["trace_id"], json!("req-interactive-ok"));

        verify_realm_chain(&admin_srv, test_app, &token, test_app.realm_id).await;
    });
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test login_events_test -- --ignored"]
fn direct_grant_respects_trust_forwarded_for_and_records_client_id() {
    let test_app = forwarded_app();
    rt().block_on(async {
        let admin_srv = test_app.server();
        let token = test_app.admin_token(&admin_srv).await;
        let client = test_app
            .client(ClientSpec::public().with_direct_access())
            .await;
        let user = test_app.user(&admin_srv, "DirectGrant-Pass-1!").await;

        let proxy_srv = test_app.main_port_reached_from("10.0.0.7:41000");

        let failed = proxy_srv
            .post(&test_app.oidc("token"))
            .add_header("x-forwarded-for", "203.0.113.88, 10.0.0.7")
            .add_header("user-agent", "DirectGrantAgent/2.0")
            .add_header("x-trace-id", "trace-direct-fail")
            .form(&[
                ("grant_type", "password"),
                ("client_id", client.client_id.as_str()),
                ("username", user.username.as_str()),
                ("password", "bad-password"),
                ("scope", "openid"),
            ])
            .await;
        assert_ne!(failed.status_code(), 200);

        let ok = proxy_srv
            .post(&test_app.oidc("token"))
            .add_header("x-forwarded-for", "203.0.113.88, 10.0.0.7")
            .add_header("user-agent", "DirectGrantAgent/2.0")
            .add_header("x-trace-id", "trace-direct-ok")
            .form(&[
                ("grant_type", "password"),
                ("client_id", client.client_id.as_str()),
                ("username", user.username.as_str()),
                ("password", user.password.as_str()),
                ("scope", "openid"),
            ])
            .await;
        assert_eq!(ok.status_code(), 200, "direct grant failed: {}", ok.text());

        let events = fetch_events(
            &admin_srv,
            test_app,
            &token,
            &format!("client_id={}", client.id),
        )
        .await;

        let failure = events
            .iter()
            .find(|e| e["event_type"] == "login_failure")
            .unwrap_or_else(|| panic!("expected direct grant login_failure: {events:?}"));
        assert_eq!(failure["client_id"], json!(client.id));
        assert_eq!(failure["ip_address"], json!("203.0.113.88"));
        assert_eq!(failure["user_agent"], json!("DirectGrantAgent/2.0"));
        assert_eq!(failure["trace_id"], json!("trace-direct-fail"));

        let success = events
            .iter()
            .find(|e| e["event_type"] == "login_success")
            .unwrap_or_else(|| panic!("expected direct grant login_success: {events:?}"));
        assert_eq!(success["client_id"], json!(client.id));
        assert_eq!(success["ip_address"], json!("203.0.113.88"));
        assert_eq!(success["user_agent"], json!("DirectGrantAgent/2.0"));
        assert_eq!(success["trace_id"], json!("trace-direct-ok"));

        verify_realm_chain(&admin_srv, test_app, &token, test_app.realm_id).await;
    });
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test login_events_test -- --ignored"]
fn sso_resume_and_reauthentication_attach_context_and_client_id() {
    let test_app = app();
    rt().block_on(async {
        let admin_srv = test_app.server();
        let token = test_app.admin_token(&admin_srv).await;
        let client_a = test_app.client(ClientSpec::public()).await;
        let client_b = test_app.client(ClientSpec::public()).await;
        let user = test_app.user(&admin_srv, "SsoResume-Pass-1!").await;

        let peer_srv = test_app.main_port_reached_from("198.51.100.88:50000");

        // Initial sign-in on client A to obtain the FERRISKEY_SSO cookie.
        let auth_a = authorize(&peer_srv, test_app, &client_a.client_id, &[]).await;
        assert_eq!(auth_a.status_code(), 302);
        let session_a = auth_a.cookie("FERRISKEY_SESSION");

        let login_a = peer_srv
            .post(&test_app.path("/login-actions/authenticate"))
            .add_cookie(session_a)
            .add_query_param("client_id", &client_a.client_id)
            .add_header("user-agent", "InitialLogin/1.0")
            .add_header("x-request-id", "req-initial-a")
            .json(&json!({ "username": user.username, "password": user.password }))
            .await;
        assert_eq!(login_a.status_code(), 200, "login A: {}", login_a.text());
        let sso_cookie = login_a.cookie("FERRISKEY_SSO");

        // Silent SSO resume on client B with distinct User-Agent & trace_id.
        let resume_b = peer_srv
            .get(&test_app.oidc("auth"))
            .add_cookie(sso_cookie.clone())
            .add_header("user-agent", "SsoResume/3.0")
            .add_header("x-request-id", "req-sso-resume-b")
            .add_query_param("response_type", "code")
            .add_query_param("client_id", &client_b.client_id)
            .add_query_param("redirect_uri", CALLBACK)
            .add_query_param("scope", "openid")
            .await;
        assert_eq!(
            resume_b.status_code(),
            302,
            "silent SSO resume should redirect back to callback: {}",
            resume_b.text()
        );
        let location_hdr = resume_b.header("location");
        let location = location_hdr.to_str().expect("location header");
        assert!(
            location.starts_with(&format!("{CALLBACK}?code=")),
            "expected authorization code redirect on silent SSO resume, got {location}"
        );

        let events_b = fetch_events(
            &admin_srv,
            test_app,
            &token,
            &format!("client_id={}", client_b.id),
        )
        .await;
        let resume_event = events_b
            .iter()
            .find(|e| {
                e["event_type"] == "login_success" && e["trace_id"] == json!("req-sso-resume-b")
            })
            .unwrap_or_else(|| {
                panic!(
                    "expected login_success for silent SSO resume on client {}: {events_b:?}",
                    client_b.id
                )
            });
        assert_eq!(resume_event["client_id"], json!(client_b.id));
        assert_eq!(resume_event["ip_address"], json!("198.51.100.88"));
        assert_eq!(resume_event["user_agent"], json!("SsoResume/3.0"));

        // Re-authentication on client B via prompt=login while holding the SSO cookie.
        let prompt_b = peer_srv
            .get(&test_app.oidc("auth"))
            .add_cookie(sso_cookie)
            .add_query_param("response_type", "code")
            .add_query_param("client_id", &client_b.client_id)
            .add_query_param("redirect_uri", CALLBACK)
            .add_query_param("scope", "openid")
            .add_query_param("prompt", "login")
            .await;
        assert_eq!(prompt_b.status_code(), 302);
        let reauth_session = prompt_b.cookie("FERRISKEY_SESSION");

        let reauth = peer_srv
            .post(&test_app.path("/login-actions/authenticate"))
            .add_cookie(reauth_session)
            .add_query_param("client_id", &client_b.client_id)
            .add_header("user-agent", "ReauthBrowser/4.0")
            .add_header("x-request-id", "req-reauth-b")
            .json(&json!({ "username": user.username, "password": user.password }))
            .await;
        assert_eq!(reauth.status_code(), 200, "reauth: {}", reauth.text());

        let events_b_after = fetch_events(
            &admin_srv,
            test_app,
            &token,
            &format!("client_id={}", client_b.id),
        )
        .await;
        let reauth_event = events_b_after
            .iter()
            .find(|e| e["event_type"] == "login_success" && e["trace_id"] == json!("req-reauth-b"))
            .unwrap_or_else(|| {
                panic!(
                    "expected login_success for reauth on client {}: {events_b_after:?}",
                    client_b.id
                )
            });
        assert_eq!(reauth_event["client_id"], json!(client_b.id));
        assert_eq!(reauth_event["ip_address"], json!("198.51.100.88"));
        assert_eq!(reauth_event["user_agent"], json!("ReauthBrowser/4.0"));
    });
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test login_events_test -- --ignored"]
fn client_id_filter_matches_both_login_events_and_client_management_events() {
    let test_app = app();
    rt().block_on(async {
        let admin_srv = test_app.server();
        let token = test_app.admin_token(&admin_srv).await;
        let user = test_app.user(&admin_srv, "FilterTest-Pass-1!").await;

        // Create client A through the management API so a `client_created`
        // event (target_id = client_a_uuid) is logged.
        let client_a_name = format!("filter-a-{}", Uuid::new_v4().simple());
        let created_a = admin_srv
            .post(&test_app.path("/clients"))
            .authorization_bearer(&token)
            .json(&json!({
                "name": client_a_name,
                "client_id": client_a_name,
                "client_type": "public",
                "public_client": true,
                "enabled": true,
                "direct_access_grants_enabled": true
            }))
            .await;
        assert_eq!(
            created_a.status_code(),
            201,
            "create client A: {}",
            created_a.text()
        );
        let client_a_uuid: Uuid = created_a.json::<Value>()["id"]
            .as_str()
            .expect("client A uuid")
            .parse()
            .expect("parse uuid");

        let client_b = test_app
            .client(ClientSpec::public().with_direct_access())
            .await;

        // Login via client A (success) and client B (failure).
        let ok_a = admin_srv
            .post(&test_app.oidc("token"))
            .form(&[
                ("grant_type", "password"),
                ("client_id", client_a_name.as_str()),
                ("username", user.username.as_str()),
                ("password", user.password.as_str()),
                ("scope", "openid"),
            ])
            .await;
        assert_eq!(ok_a.status_code(), 200, "login A: {}", ok_a.text());

        let fail_b = admin_srv
            .post(&test_app.oidc("token"))
            .form(&[
                ("grant_type", "password"),
                ("client_id", client_b.client_id.as_str()),
                ("username", user.username.as_str()),
                ("password", "wrong"),
                ("scope", "openid"),
            ])
            .await;
        assert_ne!(fail_b.status_code(), 200);

        // Delete client A so a client-management event (`client_deleted`, which
        // carries `target_id = client_a_uuid` and `client_id = None`) is logged.
        let deleted_a = admin_srv
            .delete(&test_app.path(&format!("/clients/{client_a_uuid}")))
            .authorization_bearer(&token)
            .await;
        assert_eq!(
            deleted_a.status_code(),
            200,
            "delete client A: {}",
            deleted_a.text()
        );

        let filtered = fetch_events(
            &admin_srv,
            test_app,
            &token,
            &format!("client_id={client_a_uuid}"),
        )
        .await;

        let has_client_deleted = filtered.iter().any(|e| {
            e["event_type"] == "client_deleted"
                && e["target_id"].as_str() == Some(&client_a_uuid.to_string())
        });
        let has_login_success = filtered.iter().any(|e| {
            e["event_type"] == "login_success"
                && e["client_id"].as_str() == Some(&client_a_uuid.to_string())
        });
        let has_client_b_event = filtered.iter().any(|e| {
            e["client_id"].as_str() == Some(&client_b.id.to_string())
                || e["target_id"].as_str() == Some(&client_b.id.to_string())
        });

        assert!(
            has_client_deleted,
            "expected client_deleted matched by target_id: {filtered:?}"
        );
        assert!(
            has_login_success,
            "expected login_success matched by client_id: {filtered:?}"
        );
        assert!(
            !has_client_b_event,
            "filter leaked client B events: {filtered:?}"
        );
    });
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test login_events_test -- --ignored"]
fn elevation_proof_failure_attaches_request_context() {
    let test_app = app();
    rt().block_on(async {
        let admin_srv = test_app.server();
        let admin_token = test_app.admin_token(&admin_srv).await;
        let client = test_app
            .client(ClientSpec::public().with_direct_access())
            .await;
        let user = test_app.user(&admin_srv, "Elevation-Pass-1!").await;

        let token_resp = admin_srv
            .post(&test_app.oidc("token"))
            .form(&[
                ("grant_type", "password"),
                ("client_id", client.client_id.as_str()),
                ("username", user.username.as_str()),
                ("password", user.password.as_str()),
                ("scope", "openid"),
            ])
            .await;
        assert_eq!(token_resp.status_code(), 200);
        let user_token = token_resp.json::<Value>()["access_token"]
            .as_str()
            .expect("user access_token")
            .to_string();

        let peer_srv = test_app.main_port_reached_from("198.51.100.55:44444");
        let resp = peer_srv
            .post(&test_app.path("/users/me/reauthenticate"))
            .authorization_bearer(&user_token)
            .add_header("user-agent", "ElevateClient/1.0")
            .add_header("x-request-id", "req-elevate-fail")
            .json(&json!({ "password": "wrong-elevation-password" }))
            .await;
        assert_eq!(resp.status_code(), 401);

        let events = fetch_events(
            &admin_srv,
            test_app,
            &admin_token,
            &format!("actor_id={}&event_types=login_failure", user.id),
        )
        .await;
        let elevation_fail = events
            .iter()
            .find(|e| {
                e["details"]["reason"].as_str() == Some("invalid_elevation_proof")
                    && e["trace_id"] == json!("req-elevate-fail")
            })
            .unwrap_or_else(|| panic!("expected invalid_elevation_proof failure: {events:?}"));
        assert_eq!(elevation_fail["ip_address"], json!("198.51.100.55"));
        assert_eq!(elevation_fail["user_agent"], json!("ElevateClient/1.0"));
    });
}

struct IsolatedRealmEnv {
    schema: String,
    admin_pool: sqlx::PgPool,
    pool: sqlx::PgPool,
    realm_name: String,
    realm_id: Uuid,
    admin_cli_id: Uuid,
    peer_srv: axum_test::TestServer,
}

impl IsolatedRealmEnv {
    async fn create(prefix: &str, config_cache_ttl_seconds: u64, peer_ip: &str) -> Self {
        use ferriskey_api::{
            application::http::server::{app_state::AppState, http_server::router},
            args::Args,
        };
        use ferriskey_core::{
            application::create_service,
            domain::common::{
                DatabaseConfig, FerriskeyConfig, PasswordHashingCost, entities::StartupConfig,
                ports::CoreService,
            },
        };
        use sqlx::Executor;
        use std::sync::Arc;

        let db_host = std::env::var("DATABASE_HOST").unwrap_or_else(|_| "localhost".to_string());
        let db_port: u16 = std::env::var("DATABASE_PORT")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(5432);
        let db_name = std::env::var("DATABASE_NAME").unwrap_or_else(|_| "ferriskey".to_string());
        let db_user = std::env::var("DATABASE_USER").unwrap_or_else(|_| "ferriskey".to_string());
        let db_password =
            std::env::var("DATABASE_PASSWORD").unwrap_or_else(|_| "ferriskey".to_string());

        let schema = format!("{prefix}_{}", Uuid::new_v4().simple());
        let admin_url = format!("postgres://{db_user}:{db_password}@{db_host}:{db_port}/{db_name}");
        let admin_pool = sqlx::PgPool::connect(&admin_url)
            .await
            .expect("connect admin pool");
        admin_pool
            .execute(sqlx::query(sqlx::AssertSqlSafe(format!(
                r#"CREATE SCHEMA IF NOT EXISTS "{schema}""#
            ))))
            .await
            .expect("create schema");

        let schema_url = format!(
            "postgres://{db_user}:{db_password}@{db_host}:{db_port}/{db_name}?options=-c search_path={}",
            urlencoding::encode(&schema)
        );
        let pool = sqlx::PgPool::connect(&schema_url)
            .await
            .expect("connect schema pool");
        sqlx::migrate!("../core/migrations")
            .run(&pool)
            .await
            .expect("run migrations");

        let svc = create_service(FerriskeyConfig {
            webhook_allow_private_endpoints: false,
            client_metadata_allow_private_endpoints: false,
            revocation_allow_private_endpoints: false,
            config_cache_ttl_seconds,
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
                max_connections: 10,
                min_connections: 1,
                statement_timeout: None,
            },
        })
        .await
        .expect("create service");

        let realm_name = format!("{prefix}-{}", Uuid::new_v4().simple());
        svc.initialize_application(StartupConfig {
            webapp_url: "http://localhost:5555".to_string(),
            master_realm_name: realm_name.clone(),
            admin_username: "admin".to_string(),
            admin_email: "admin@ferriskey.test".to_string(),
            admin_password: "Pii-Admin-Pass-1!".to_string(),
            default_client_id: "ferriskey-admin".to_string(),
        })
        .await
        .expect("initialize application");

        let realm_id: Uuid = sqlx::query_scalar("SELECT id FROM realms WHERE name = $1")
            .bind(&realm_name)
            .fetch_one(&pool)
            .await
            .expect("realm id");
        let admin_cli_id: Uuid = sqlx::query_scalar(
            "SELECT id FROM clients WHERE realm_id = $1 AND client_id = 'admin-cli'",
        )
        .bind(realm_id)
        .fetch_one(&pool)
        .await
        .expect("admin-cli client id");

        let state = AppState::new(Arc::new(Args::default()), svc);
        let base_router = router(state).expect("build router");
        let peer: std::net::SocketAddr = peer_ip.parse().expect("peer");
        let peer_srv = axum_test::TestServer::new(
            base_router.layer(axum::Extension(axum::extract::ConnectInfo(peer))),
        )
        .expect("build peer server");

        Self {
            schema,
            admin_pool,
            pool,
            realm_name,
            realm_id,
            admin_cli_id,
            peer_srv,
        }
    }

    async fn cleanup(self) {
        use sqlx::Executor;
        let Self {
            schema,
            admin_pool,
            pool,
            peer_srv,
            ..
        } = self;
        drop(peer_srv);
        pool.close().await;
        let _ = admin_pool
            .execute(sqlx::query(sqlx::AssertSqlSafe(format!(
                r#"DROP SCHEMA IF EXISTS "{schema}" CASCADE"#
            ))))
            .await;
        admin_pool.close().await;
    }
}

async fn with_isolated_realm<F, Fut>(
    prefix: &str,
    config_cache_ttl_seconds: u64,
    peer_ip: &str,
    body: F,
) where
    F: FnOnce(IsolatedRealmEnv) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = IsolatedRealmEnv> + Send + 'static,
{
    let env = IsolatedRealmEnv::create(prefix, config_cache_ttl_seconds, peer_ip).await;
    let schema = env.schema.clone();
    let admin_pool = env.admin_pool.clone();

    let result = tokio::spawn(async move {
        let env = body(env).await;
        env.cleanup().await;
    })
    .await;

    if let Err(join_err) = result {
        use sqlx::Executor;
        let _ = admin_pool
            .execute(sqlx::query(sqlx::AssertSqlSafe(format!(
                r#"DROP SCHEMA IF EXISTS "{schema}" CASCADE"#
            ))))
            .await;
        admin_pool.close().await;
        if join_err.is_panic() {
            std::panic::resume_unwind(join_err.into_panic());
        }
        panic!("isolated realm test task failed: {join_err}");
    }
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test login_events_test -- --ignored"]
fn realm_pii_modes_mask_and_pseudonymise_login_event_context() {
    rt().block_on(async {
        for (mode, pseudo_key) in [("mask", None), ("pseudonymise", Some("test-pseudo-secret"))] {
            let mode_owned = mode.to_string();
            let pseudo_owned = pseudo_key.map(str::to_string);
            with_isolated_realm(
                &format!("test_login_pii_{mode}"),
                0,
                "198.51.100.99:55555",
                move |env| async move {
                    // Configure realm PII mode before the first security event write.
                    sqlx::query(
                        "UPDATE realm_settings SET seawatch_pii_mode = $1, seawatch_pseudo_key = $2 WHERE realm_id = $3",
                    )
                    .bind(&mode_owned)
                    .bind(pseudo_owned.as_deref())
                    .bind(env.realm_id)
                    .execute(&env.pool)
                    .await
                    .expect("configure realm pii mode");

                    let raw_ua = "Mozilla/5.0 (Macintosh; Intel Mac OS X 14_0) FerrisKey/1.0";
                    let ok = env
                        .peer_srv
                        .post(&format!(
                            "/realms/{}/protocol/openid-connect/token",
                            env.realm_name
                        ))
                        .add_header("user-agent", raw_ua)
                        .add_header("x-request-id", format!("req-pii-{mode_owned}"))
                        .form(&[
                            ("grant_type", "password"),
                            ("client_id", "admin-cli"),
                            ("username", "admin"),
                            ("password", "Pii-Admin-Pass-1!"),
                            ("scope", "openid"),
                        ])
                        .await;
                    assert_eq!(ok.status_code(), 200, "login in {mode_owned}: {}", ok.text());
                    let admin_token = ok.json::<Value>()["access_token"]
                        .as_str()
                        .expect("access_token")
                        .to_string();

                    let resp = env
                        .peer_srv
                        .get(&format!(
                            "/realms/{}/seawatch/v1/security-events?limit=100&client_id={}",
                            env.realm_name, env.admin_cli_id
                        ))
                        .authorization_bearer(&admin_token)
                        .await;
                    assert_eq!(resp.status_code(), 200, "list events: {}", resp.text());
                    let events = resp.json::<Value>()["data"]
                        .as_array()
                        .expect("data array")
                        .clone();

                    let login_event = events
                        .iter()
                        .find(|e| e["event_type"] == "login_success")
                        .unwrap_or_else(|| {
                            panic!("expected login_success in {mode_owned}: {events:?}")
                        });

                    let stored_ip = login_event["ip_address"].as_str().expect("ip_address");
                    let stored_ua = login_event["user_agent"].as_str().expect("user_agent");
                    assert_ne!(stored_ip, "198.51.100.99", "raw IP leaked under {mode_owned}");
                    assert_ne!(stored_ua, raw_ua, "raw UA leaked under {mode_owned}");

                    match mode_owned.as_str() {
                        "mask" => {
                            assert_eq!(stored_ip, mask_ip("198.51.100.99"));
                            assert_eq!(stored_ua, mask_user_agent(raw_ua));
                        }
                        "pseudonymise" => {
                            let key = pseudo_owned.as_deref().expect("pseudo key");
                            assert_eq!(stored_ip, pseudonymise("198.51.100.99", key));
                            assert_eq!(stored_ua, pseudonymise(raw_ua, key));
                        }
                        _ => unreachable!(),
                    }

                    env
                },
            )
            .await;
        }
    });
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test login_events_test -- --ignored"]
fn realm_settings_update_immediately_invalidates_cached_pii_mode() {
    rt().block_on(async {
        with_isolated_realm(
            "test_pii_cache_inv",
            60,
            "198.51.100.98:55555",
            move |env| async move {
                let raw_ua = "Mozilla/5.0 (Linux) CacheTest/1.0";

                // Login 1 under default "off" mode populates the 60s PII cache.
                let first = env
                    .peer_srv
                    .post(&format!(
                        "/realms/{}/protocol/openid-connect/token",
                        env.realm_name
                    ))
                    .add_header("user-agent", raw_ua)
                    .add_header("x-request-id", "req-pii-cache-1")
                    .form(&[
                        ("grant_type", "password"),
                        ("client_id", "admin-cli"),
                        ("username", "admin"),
                        ("password", "Pii-Admin-Pass-1!"),
                        ("scope", "openid"),
                    ])
                    .await;
                assert_eq!(first.status_code(), 200, "login 1: {}", first.text());
                let admin_token = first.json::<Value>()["access_token"]
                    .as_str()
                    .expect("access_token")
                    .to_string();

                // Update realm settings to "mask" through the API (must invalidate immediately).
                let updated = env
                    .peer_srv
                    .put(&format!("/realms/{}/settings", env.realm_name))
                    .authorization_bearer(&admin_token)
                    .json(&json!({ "seawatch_pii_mode": "mask" }))
                    .await;
                assert_eq!(
                    updated.status_code(),
                    200,
                    "update settings: {}",
                    updated.text()
                );

                // Login 2 happens well before the 60s TTL expires and must already be masked.
                let second = env
                    .peer_srv
                    .post(&format!(
                        "/realms/{}/protocol/openid-connect/token",
                        env.realm_name
                    ))
                    .add_header("user-agent", raw_ua)
                    .add_header("x-request-id", "req-pii-cache-2")
                    .form(&[
                        ("grant_type", "password"),
                        ("client_id", "admin-cli"),
                        ("username", "admin"),
                        ("password", "Pii-Admin-Pass-1!"),
                        ("scope", "openid"),
                    ])
                    .await;
                assert_eq!(second.status_code(), 200, "login 2: {}", second.text());

                let resp = env
                    .peer_srv
                    .get(&format!(
                        "/realms/{}/seawatch/v1/security-events?limit=100&client_id={}",
                        env.realm_name, env.admin_cli_id
                    ))
                    .authorization_bearer(&admin_token)
                    .await;
                assert_eq!(resp.status_code(), 200, "list events: {}", resp.text());
                let events = resp.json::<Value>()["data"]
                    .as_array()
                    .expect("data array")
                    .clone();

                let first_event = events
                    .iter()
                    .find(|e| e["trace_id"] == json!("req-pii-cache-1"))
                    .expect("first login event");
                assert_eq!(first_event["ip_address"], json!("198.51.100.98"));
                assert_eq!(first_event["user_agent"], json!(raw_ua));

                let second_event = events
                    .iter()
                    .find(|e| e["trace_id"] == json!("req-pii-cache-2"))
                    .expect("second login event");
                assert_eq!(second_event["ip_address"], json!(mask_ip("198.51.100.98")));
                assert_eq!(second_event["user_agent"], json!(mask_user_agent(raw_ua)));

                env
            },
        )
        .await;
    });
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test login_events_test -- --ignored"]
fn long_user_agent_succeeds_for_direct_grant_and_interactive_login() {
    let test_app = app();
    rt().block_on(async {
        let admin_srv = test_app.server();
        let token = test_app.admin_token(&admin_srv).await;
        let client = test_app
            .client(ClientSpec::public().with_direct_access())
            .await;
        let user = test_app.user(&admin_srv, "LongUA-Pass-1!").await;
        let peer_srv = test_app.main_port_reached_from("198.51.100.70:44444");

        let long_ua = format!("Mozilla/5.0 ({}) FerrisKey/LongUA", "X".repeat(310));
        assert!(long_ua.len() > 300);

        // 1. Direct grant with 300+ char User-Agent must succeed and record event.
        let dg = peer_srv
            .post(&test_app.oidc("token"))
            .add_header("user-agent", long_ua.as_str())
            .add_header("x-request-id", "req-long-ua-dg")
            .form(&[
                ("grant_type", "password"),
                ("client_id", client.client_id.as_str()),
                ("username", user.username.as_str()),
                ("password", user.password.as_str()),
                ("scope", "openid"),
            ])
            .await;
        assert_eq!(dg.status_code(), 200, "direct grant long UA: {}", dg.text());

        // 2. Interactive login with 300+ char User-Agent must succeed and record event.
        let auth = authorize(&peer_srv, test_app, &client.client_id, &[]).await;
        assert_eq!(auth.status_code(), 302);
        let session_cookie = auth.cookie("FERRISKEY_SESSION");

        let login = peer_srv
            .post(&test_app.path("/login-actions/authenticate"))
            .add_cookie(session_cookie)
            .add_query_param("client_id", &client.client_id)
            .add_header("user-agent", long_ua.as_str())
            .add_header("x-request-id", "req-long-ua-interactive")
            .json(&json!({ "username": user.username, "password": user.password }))
            .await;
        assert_eq!(
            login.status_code(),
            200,
            "interactive login long UA: {}",
            login.text()
        );

        let events = fetch_events(
            &admin_srv,
            test_app,
            &token,
            &format!("client_id={}&event_types=login_success", client.id),
        )
        .await;

        for trace in ["req-long-ua-dg", "req-long-ua-interactive"] {
            let event = events
                .iter()
                .find(|e| e["trace_id"] == json!(trace))
                .unwrap_or_else(|| panic!("expected login_success for {trace}: {events:?}"));
            assert_eq!(event["client_id"], json!(client.id));
            assert_eq!(event["ip_address"], json!("198.51.100.70"));
            assert_eq!(event["user_agent"], json!(long_ua));
        }

        // Verify persisted user_sessions rows were safely truncated to <= 255 chars.
        let user_uuid = Uuid::parse_str(&user.id).expect("user uuid");
        let stored_uas: Vec<Option<String>> =
            sqlx::query_scalar("SELECT user_agent FROM user_sessions WHERE user_id = $1")
                .bind(user_uuid)
                .fetch_all(&test_app.pool)
                .await
                .expect("query user_sessions");
        assert!(stored_uas.len() >= 2);
        for stored in stored_uas.into_iter().flatten() {
            assert!(stored.chars().count() <= 255);
        }
    });
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test login_events_test -- --ignored"]
fn disabled_user_account_selection_and_device_verify_record_login_failure_with_context() {
    let test_app = app();
    rt().block_on(async {
        let admin_srv = test_app.server();
        let token = test_app.admin_token(&admin_srv).await;

        // Enable account chooser for this realm.
        sqlx::query("UPDATE realm_settings SET account_chooser_enabled = true WHERE realm_id = $1")
            .bind(test_app.realm_id)
            .execute(&test_app.pool)
            .await
            .expect("enable account chooser");

        let client = test_app
            .client(ClientSpec::public().with_direct_access())
            .await;
        sqlx::query("UPDATE clients SET oauth_device_code_grant_enabled = true WHERE id = $1")
            .bind(client.id)
            .execute(&test_app.pool)
            .await
            .expect("enable device grant on client");
        let user = test_app.user(&admin_srv, "SsoFail-Pass-1!").await;
        let peer_srv = test_app.main_port_reached_from("198.51.100.71:44445");

        // Sign in interactively to obtain both FERRISKEY_SSO and FERRISKEY_DEVICE cookies.
        let auth_1 = authorize(&peer_srv, test_app, &client.client_id, &[]).await;
        assert_eq!(auth_1.status_code(), 302);
        let session_cookie_1 = auth_1.cookie("FERRISKEY_SESSION");

        let login = peer_srv
            .post(&test_app.path("/login-actions/authenticate"))
            .add_cookie(session_cookie_1)
            .add_query_param("client_id", &client.client_id)
            .json(&json!({ "username": user.username, "password": user.password }))
            .await;
        assert_eq!(login.status_code(), 200, "login: {}", login.text());
        let sso_cookie = login.cookie("FERRISKEY_SSO");
        let device_cookie = login.cookie("FERRISKEY_DEVICE");

        let user_uuid = Uuid::parse_str(&user.id).expect("user uuid");
        let user_session_id: Uuid = sqlx::query_scalar(
            "SELECT id FROM user_sessions WHERE user_id = $1 ORDER BY created_at DESC LIMIT 1",
        )
        .bind(user_uuid)
        .fetch_one(&test_app.pool)
        .await
        .expect("user session id");

        // Initiate a device authorization request so device_verify has a pending user_code & client_id.
        let device_start = peer_srv
            .post(&test_app.oidc("auth/device"))
            .form(&[
                ("client_id", client.client_id.as_str()),
                ("scope", "openid"),
            ])
            .await;
        assert_eq!(
            device_start.status_code(),
            200,
            "device auth start: {}",
            device_start.text()
        );
        let user_code = device_start.json::<Value>()["user_code"]
            .as_str()
            .expect("user_code")
            .to_string();

        // Disable the user so both SSO paths hit `live_session_user` -> UserDisabled.
        sqlx::query("UPDATE users SET enabled = false WHERE id = $1")
            .bind(user_uuid)
            .execute(&test_app.pool)
            .await
            .expect("disable user");

        // Path 1: Account selection (`POST /login-actions/accounts/select`).
        let auth_2 = authorize(
            &peer_srv,
            test_app,
            &client.client_id,
            &[("prompt", "select_account")],
        )
        .await;
        assert_eq!(auth_2.status_code(), 302);
        let session_cookie_2 = auth_2.cookie("FERRISKEY_SESSION");

        let select_resp = peer_srv
            .post(&test_app.path("/login-actions/accounts/select"))
            .add_cookie(session_cookie_2)
            .add_cookie(device_cookie)
            .add_header("user-agent", "AccountChooserAgent/1.0")
            .add_header("x-request-id", "req-chooser-disabled")
            .json(&json!({ "session_id": user_session_id }))
            .await;
        assert_ne!(select_resp.status_code(), 200);

        // Path 2: Device verification (`POST /device/verify`).
        let verify_resp = peer_srv
            .post(&test_app.path("/device/verify"))
            .add_cookie(sso_cookie)
            .add_header("user-agent", "DeviceVerifyAgent/1.0")
            .add_header("x-request-id", "req-device-verify-disabled")
            .json(&json!({ "user_code": user_code, "action": "approve" }))
            .await;
        assert_eq!(verify_resp.status_code(), 401);

        let events = fetch_events(
            &admin_srv,
            test_app,
            &token,
            &format!("client_id={}&event_types=login_failure", client.id),
        )
        .await;

        let chooser_event = events
            .iter()
            .find(|e| e["trace_id"] == json!("req-chooser-disabled"))
            .unwrap_or_else(|| panic!("expected account_chooser LoginFailure event: {events:?}"));
        assert_eq!(chooser_event["actor_id"], json!(user.id));
        assert_eq!(chooser_event["client_id"], json!(client.id));
        assert_eq!(chooser_event["ip_address"], json!("198.51.100.71"));
        assert_eq!(
            chooser_event["user_agent"],
            json!("AccountChooserAgent/1.0")
        );
        assert_eq!(chooser_event["details"]["reason"], json!("user_disabled"));

        let device_event = events
            .iter()
            .find(|e| e["trace_id"] == json!("req-device-verify-disabled"))
            .unwrap_or_else(|| panic!("expected device_verify LoginFailure event: {events:?}"));
        assert_eq!(device_event["actor_id"], json!(user.id));
        assert_eq!(device_event["client_id"], json!(client.id));
        assert_eq!(device_event["ip_address"], json!("198.51.100.71"));
        assert_eq!(device_event["user_agent"], json!("DeviceVerifyAgent/1.0"));
        assert_eq!(device_event["details"]["reason"], json!("user_disabled"));
    });
}

#[derive(Clone, Default)]
struct LogBuffer(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for LogBuffer {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if let Ok(mut guard) = self.0.lock() {
            guard.extend_from_slice(buf);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogBuffer {
    type Writer = LogBuffer;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test login_events_test -- --ignored"]
fn unknown_account_failures_group_case_variants_by_keyed_hash_without_leaking_identifier() {
    use tracing::instrument::WithSubscriber;

    let test_app = app();
    rt().block_on(async {
        let admin_srv = test_app.server();
        let token = test_app.admin_token(&admin_srv).await;

        sqlx::query("UPDATE realm_settings SET magic_link_enabled = true WHERE realm_id = $1")
            .bind(test_app.realm_id)
            .execute(&test_app.pool)
            .await
            .expect("enable magic link");

        let client = test_app
            .client(ClientSpec::public().with_direct_access())
            .await;
        let existing = test_app.user(&admin_srv, "Existing-Pass-1!").await;

        let peer_srv = test_app.main_port_reached_from("198.51.100.66:45000");

        let probe = format!("Ghost.User.{}@Example.COM", Uuid::new_v4().simple());
        let probe_upper_padded = format!("  {probe}  ");
        let probe_lower = probe.to_lowercase();
        let other_probe = format!("other.ghost.{}@example.com", Uuid::new_v4().simple());

        // Capture baseline response for wrong password on an existing user to
        // prove unknown-account responses stay indistinguishable to callers.
        let baseline_resp = peer_srv
            .post(&test_app.oidc("token"))
            .form(&[
                ("grant_type", "password"),
                ("client_id", client.client_id.as_str()),
                ("username", existing.username.as_str()),
                ("password", "definitely-wrong"),
                ("scope", "openid"),
            ])
            .await;
        let baseline_status = baseline_resp.status_code();
        let baseline_body: Value = baseline_resp.json();

        let log_buffer = LogBuffer::default();
        let subscriber = tracing_subscriber::fmt::Subscriber::builder()
            .with_max_level(tracing::Level::DEBUG)
            .with_ansi(false)
            .with_writer(log_buffer.clone())
            .finish();

        let (resp_1_text, resp_2_text, resp_magic_text) = async {
            // Attempt 1 (direct grant, mixed case + surrounding whitespace)
            let resp_1 = peer_srv
                .post(&test_app.oidc("token"))
                .add_header("user-agent", "ProbeAgent/1.0")
                .add_header("x-request-id", "req-unknown-1")
                .form(&[
                    ("grant_type", "password"),
                    ("client_id", client.client_id.as_str()),
                    ("username", probe_upper_padded.as_str()),
                    ("password", "whatever"),
                    ("scope", "openid"),
                ])
                .await;
            assert_eq!(resp_1.status_code(), baseline_status);
            let resp_1_text = resp_1.text();
            let resp_1_body: Value = serde_json::from_str(&resp_1_text).expect("json error");
            assert_eq!(resp_1_body, baseline_body);

            // Attempt 2 (interactive login, lowercased variant)
            let auth = authorize(&peer_srv, test_app, &client.client_id, &[]).await;
            assert_eq!(auth.status_code(), 302);
            let session_cookie = auth.cookie("FERRISKEY_SESSION");
            let resp_2 = peer_srv
                .post(&test_app.path("/login-actions/authenticate"))
                .add_cookie(session_cookie)
                .add_query_param("client_id", &client.client_id)
                .add_header("user-agent", "ProbeAgent/2.0")
                .add_header("x-request-id", "req-unknown-2")
                .json(&json!({ "username": probe_lower, "password": "whatever" }))
                .await;
            assert_ne!(resp_2.status_code(), 200);
            let resp_2_text = resp_2.text();

            // Attempt 3 (different unknown identifier on a sibling instance to verify
            // cross-replica/restart determinism as well as distinct hashes)
            let sibling_app = test_app.sibling(Default::default()).await;
            let sibling_srv = sibling_app.main_port_reached_from("198.51.100.66:45001");
            let resp_3 = sibling_srv
                .post(&test_app.oidc("token"))
                .add_header("user-agent", "ProbeAgent/3.0")
                .add_header("x-request-id", "req-unknown-3")
                .form(&[
                    ("grant_type", "password"),
                    ("client_id", client.client_id.as_str()),
                    ("username", other_probe.as_str()),
                    ("password", "whatever"),
                    ("scope", "openid"),
                ])
                .await;
            assert_eq!(resp_3.status_code(), baseline_status);

            // Attempt 4 (same probe on sibling instance must produce identical hash)
            let resp_4 = sibling_srv
                .post(&test_app.oidc("token"))
                .add_header("user-agent", "ProbeAgent/4.0")
                .add_header("x-request-id", "req-unknown-4")
                .form(&[
                    ("grant_type", "password"),
                    ("client_id", client.client_id.as_str()),
                    ("username", probe.as_str()),
                    ("password", "whatever"),
                    ("scope", "openid"),
                ])
                .await;
            assert_eq!(resp_4.status_code(), baseline_status);

            // Attempt 5 (magic-link request with unknown email must return 200,
            // never log the raw email, and record the same keyed identifier_hash)
            let magic_auth = authorize(&peer_srv, test_app, &client.client_id, &[]).await;
            assert_eq!(magic_auth.status_code(), 302);
            let magic_cookie = magic_auth.cookie("FERRISKEY_SESSION");
            let resp_magic = peer_srv
                .post(&test_app.path("/login-actions/send-magic-link"))
                .add_cookie(magic_cookie)
                .add_header("user-agent", "ProbeAgent/5.0")
                .add_header("x-request-id", "req-unknown-magic")
                .json(&json!({ "email": probe }))
                .await;
            assert_eq!(
                resp_magic.status_code(),
                200,
                "magic link unknown email must return 200: {}",
                resp_magic.text()
            );
            let resp_magic_text = resp_magic.text();

            (resp_1_text, resp_2_text, resp_magic_text)
        }
        .with_subscriber(subscriber)
        .await;

        let captured_logs = String::from_utf8_lossy(
            &log_buffer.0.lock().expect("lock log buffer"),
        )
        .into_owned();
        assert!(
            captured_logs.contains("Processing magic link request")
                && captured_logs.contains("User not found for magic link generation"),
            "tracing capture must intercept handler/service logs at DEBUG level, got:\n{captured_logs}"
        );

        let events = fetch_events(
            &admin_srv,
            test_app,
            &token,
            &format!("client_id={}&event_types=login_failure", client.id),
        )
        .await;

        let find_by_trace = |trace: &str| {
            events
                .iter()
                .find(|e| e["trace_id"] == json!(trace))
                .unwrap_or_else(|| panic!("missing event for trace {trace}: {events:?}"))
        };

        let e1 = find_by_trace("req-unknown-1");
        let e2 = find_by_trace("req-unknown-2");
        let e3 = find_by_trace("req-unknown-3");
        let e4 = find_by_trace("req-unknown-4");
        let e_magic = find_by_trace("req-unknown-magic");

        for event in [e1, e2, e3, e4, e_magic] {
            assert!(event["actor_id"].is_null());
            assert_eq!(event["client_id"], json!(client.id));
            assert_eq!(event["ip_address"], json!("198.51.100.66"));
            assert_eq!(event["details"]["reason"], json!("user_not_found"));
        }
        assert_eq!(e_magic["user_agent"], json!("ProbeAgent/5.0"));

        let h1 = e1["details"]["identifier_hash"]
            .as_str()
            .expect("e1 identifier_hash");
        let h2 = e2["details"]["identifier_hash"]
            .as_str()
            .expect("e2 identifier_hash");
        let h3 = e3["details"]["identifier_hash"]
            .as_str()
            .expect("e3 identifier_hash");
        let h4 = e4["details"]["identifier_hash"]
            .as_str()
            .expect("e4 identifier_hash");
        let h_magic = e_magic["details"]["identifier_hash"]
            .as_str()
            .expect("e_magic identifier_hash");

        assert_eq!(h1.len(), 64);
        assert_eq!(h1, h2, "trimmed/lowercased variants must share hash");
        assert_eq!(h1, h4, "sibling instance must produce identical hash");
        assert_eq!(h1, h_magic, "magic-link unknown failure must share hash");
        assert_ne!(h1, h3, "distinct identifiers must produce distinct hashes");

        // Neither the raw identifiers nor the hash may leak to callers, events, or logs.
        let serialized_events = serde_json::to_string(&events).expect("serialize events");
        let probe_lower_log = captured_logs.to_lowercase();
        for forbidden in [&probe, &probe_lower, &other_probe] {
            assert!(!serialized_events.contains(forbidden));
            assert!(
                !probe_lower_log.contains(&forbidden.to_lowercase()),
                "raw unknown identifier '{forbidden}' leaked into tracing logs:\n{captured_logs}"
            );
        }
        assert!(!resp_1_text.contains(h1));
        assert!(!resp_2_text.contains(h1));
        assert!(!resp_magic_text.contains(h1));

        verify_realm_chain(&admin_srv, test_app, &token, test_app.realm_id).await;
    });
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test login_events_test -- --ignored"]
fn unknown_account_hash_uses_realm_pseudo_key_under_pseudonymise_mode() {
    rt().block_on(async {
        with_isolated_realm(
            "test_unknown_pseudo",
            0,
            "198.51.100.67:45002",
            move |env| async move {
                let pseudo_key = "realm-pseudonymise-key-v1";
                sqlx::query(
                    "UPDATE realm_settings SET seawatch_pii_mode = 'pseudonymise', seawatch_pseudo_key = $1 WHERE realm_id = $2",
                )
                .bind(pseudo_key)
                .bind(env.realm_id)
                .execute(&env.pool)
                .await
                .expect("enable pseudonymise");

                let admin_login = env
                    .peer_srv
                    .post(&format!(
                        "/realms/{}/protocol/openid-connect/token",
                        env.realm_name
                    ))
                    .form(&[
                        ("grant_type", "password"),
                        ("client_id", "admin-cli"),
                        ("username", "admin"),
                        ("password", "Pii-Admin-Pass-1!"),
                        ("scope", "openid"),
                    ])
                    .await;
                assert_eq!(admin_login.status_code(), 200);
                let admin_token = admin_login.json::<Value>()["access_token"]
                    .as_str()
                    .expect("token")
                    .to_string();

                let resp = env
                    .peer_srv
                    .post(&format!(
                        "/realms/{}/protocol/openid-connect/token",
                        env.realm_name
                    ))
                    .add_header("x-request-id", "req-pseudo-unknown")
                    .form(&[
                        ("grant_type", "password"),
                        ("client_id", "admin-cli"),
                        ("username", "  Phantom.Account@Example.COM "),
                        ("password", "nope"),
                        ("scope", "openid"),
                    ])
                    .await;
                assert_ne!(resp.status_code(), 200);

                let list = env
                    .peer_srv
                    .get(&format!(
                        "/realms/{}/seawatch/v1/security-events?limit=100&event_types=login_failure",
                        env.realm_name
                    ))
                    .authorization_bearer(&admin_token)
                    .await;
                assert_eq!(list.status_code(), 200);
                let events = list.json::<Value>()["data"]
                    .as_array()
                    .expect("data")
                    .clone();
                let event = events
                    .iter()
                    .find(|e| e["trace_id"] == json!("req-pseudo-unknown"))
                    .unwrap_or_else(|| {
                        panic!("expected pseudonymised unknown failure: {events:?}")
                    });

                assert_eq!(
                    event["details"]["identifier_hash"],
                    json!(hash_unknown_identifier(
                        "phantom.account@example.com",
                        pseudo_key
                    ))
                );

                env
            },
        )
        .await;
    });
}
