mod common;

use std::future::Future;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use axum::http::HeaderValue;
use base64::Engine as _;
use common::{
    ADMIN_CLIENT_ID, ADMIN_PASSWORD, ADMIN_USERNAME, ClientSpec, SeededUser, TestApp, authorize,
    cached_app, cached_opaque_app, client_credentials, exchange_code, introspect, password_grant,
    query_param, refresh, rt,
};
use serde_json::{Value, json};
use tracing::field::{Field, Visit};
use tracing_subscriber::Layer;
use tracing_subscriber::layer::{Context, SubscriberExt};
use tracing_subscriber::util::SubscriberInitExt;

const PASSWORD_GRANT_BUDGET: usize = 8;
const WRONG_PASSWORD_BUDGET: usize = 6;
const UNKNOWN_USER_BUDGET: usize = 4;
const AUTHORIZE_BUDGET: usize = 4;
const AUTHENTICATE_BUDGET: usize = 8;
const CODE_EXCHANGE_BUDGET: usize = 7;
const CLIENT_CREDENTIALS_BUDGET: usize = 0;
const USERINFO_BUDGET: usize = 0;
const INTROSPECT_BUDGET: usize = 1;
const REFRESH_BUDGET: usize = 4;
const OPAQUE_REFRESH_BUDGET: usize = 1;
const MALFORMED_REFRESH_BUDGET: usize = 0;
const FORGED_BEARER_BUDGET: usize = 0;
const LIVENESS_BUDGET: usize = 0;
const CHOOSER_LIST_BUDGET: usize = 22;
// `the_account_chooser_cost_does_not_grow_with_the_logins_of_a_device` runs
// with `config_cache_ttl = 0`, so `store_event` reads `realm_settings` once
// per event to resolve the realm's PII policy.
const CHOOSER_AUTHENTICATE_BUDGET: usize = 19;
const CHOOSER_SELECT_BUDGET: usize = 20;

const BACKGROUND_WORK: &[&str] = &[
    "pg_notify",
    "webhook_deliveries",
    "webhook_outbox",
    "device_auth_sessions",
    "broker_auth_sessions",
    "password_reset_tokens",
    "UPDATE login_mail_outbox",
    "DELETE FROM \"compass_flows\"",
    "\"compass_flows\".\"started_at\" <",
    "DELETE FROM \"access_tokens\"",
    "DELETE FROM \"refresh_tokens\"",
    "DELETE FROM \"user_sessions\" WHERE \"user_sessions\".\"expires_at\"",
];

static STATEMENTS: Mutex<Vec<String>> = Mutex::new(Vec::new());
static RECORDER: OnceLock<()> = OnceLock::new();
static SERIAL: Mutex<()> = Mutex::new(());

fn serial() -> std::sync::MutexGuard<'static, ()> {
    SERIAL
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

struct StatementRecorder;

impl<S: tracing::Subscriber> Layer<S> for StatementRecorder {
    fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
        if event.metadata().target() != "sqlx::query" {
            return;
        }

        let mut visitor = StatementVisitor::default();
        event.record(&mut visitor);
        if let Some(statement) = visitor.statement() {
            STATEMENTS
                .lock()
                .expect("statement log poisoned")
                .push(statement);
        }
    }
}

#[derive(Default)]
struct StatementVisitor {
    summary: Option<String>,
    statement: Option<String>,
}

impl StatementVisitor {
    fn statement(self) -> Option<String> {
        self.statement
            .filter(|statement| !statement.is_empty())
            .or(self.summary)
    }
}

impl Visit for StatementVisitor {
    fn record_str(&mut self, field: &Field, value: &str) {
        match field.name() {
            "summary" => self.summary = Some(value.to_string()),
            "db.statement" => self.statement = Some(value.trim().to_string()),
            _ => {}
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        let rendered = format!("{value:?}");
        let rendered = rendered.trim_matches('"').trim().to_string();
        match field.name() {
            "summary" if self.summary.is_none() => self.summary = Some(rendered),
            "db.statement" if self.statement.is_none() => self.statement = Some(rendered),
            _ => {}
        }
    }
}

fn record_statements() {
    RECORDER.get_or_init(|| {
        tracing_subscriber::registry()
            .with(StatementRecorder)
            .init();
    });
}

fn is_background(statement: &str) -> bool {
    BACKGROUND_WORK
        .iter()
        .any(|pattern| statement.contains(pattern))
}

const COMPASS_FLUSH: &str = "WITH steps AS (";

fn collapse_compass_flushes(statements: Vec<String>) -> Vec<String> {
    let mut seen_flush = false;
    statements
        .into_iter()
        .filter(|statement| {
            if !statement.starts_with(COMPASS_FLUSH) {
                return true;
            }
            !std::mem::replace(&mut seen_flush, true)
        })
        .collect()
}

fn recorded() -> usize {
    STATEMENTS.lock().expect("statement log poisoned").len()
}

async fn settle() {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        let before = recorded();
        tokio::time::sleep(Duration::from_millis(250)).await;
        if recorded() == before || tokio::time::Instant::now() >= deadline {
            break;
        }
    }
}

async fn capture<T>(work: impl Future<Output = T>) -> (T, Vec<String>) {
    settle().await;
    STATEMENTS.lock().expect("statement log poisoned").clear();
    let output = work.await;
    settle().await;

    let statements = STATEMENTS
        .lock()
        .expect("statement log poisoned")
        .drain(..)
        .filter(|statement| !is_background(statement))
        .collect();
    (output, collapse_compass_flushes(statements))
}

fn assert_within(step: &str, budget: usize, statements: &[String]) {
    let listing: Vec<String> = statements
        .iter()
        .enumerate()
        .map(|(index, statement)| {
            let first_line = statement.lines().next().unwrap_or_default();
            format!(
                "{:>3}  {}",
                index + 1,
                first_line.chars().take(110).collect::<String>()
            )
        })
        .collect();
    println!(
        "{step}: {} statements (budget {budget})\n{}",
        statements.len(),
        listing.join("\n")
    );
    assert!(
        statements.len() <= budget,
        "{step}: {} statements exceed the budget of {budget}",
        statements.len()
    );
}

fn with_forged_signature(token: &str) -> String {
    let (signing_input, _) = token.rsplit_once('.').expect("a compact JWS");
    let signature = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode([7u8; 256]);
    format!("{signing_input}.{signature}")
}

async fn browser_login(
    server: &axum_test::TestServer,
    app: &TestApp,
    client: &common::SeededClient,
    username: &str,
    password: &str,
) -> (Vec<String>, Vec<String>, Vec<String>) {
    let (authorized, authorize_statements) =
        capture(authorize(server, app, &client.client_id, &[])).await;
    assert_eq!(authorized.status_code(), 302, "{}", authorized.text());
    let session = authorized.cookie("FERRISKEY_SESSION");

    let (authenticated, authenticate_statements) = capture(async {
        server
            .post(&app.path("/login-actions/authenticate"))
            .add_cookie(session)
            .add_query_param("client_id", &client.client_id)
            .json(&json!({ "username": username, "password": password }))
            .await
    })
    .await;
    assert_eq!(authenticated.status_code(), 200, "{}", authenticated.text());
    let url = authenticated.json::<Value>()["url"]
        .as_str()
        .expect("redirect url")
        .to_string();
    let code = query_param(&url, "code").expect("authorization code");

    let (exchanged, exchange_statements) =
        capture(exchange_code(server, app, client, &code, &[])).await;
    assert_eq!(exchanged.status_code(), 200, "{}", exchanged.text());

    (
        authorize_statements,
        authenticate_statements,
        exchange_statements,
    )
}

async fn client_with_default_scopes(app: &TestApp) -> common::SeededClient {
    let client = app.client(ClientSpec::public().with_direct_access()).await;
    sqlx::query(
        "INSERT INTO client_scope_mappings (client_id, client_scope_id, default_scope_type) \
         SELECT $1, id, 'DEFAULT' FROM client_scopes \
         WHERE realm_id = $2 AND name IN ('openid', 'profile', 'email', 'roles')",
    )
    .bind(client.id)
    .bind(app.realm_id)
    .execute(&app.pool)
    .await
    .expect("attach the realm default scopes, as the client service does");
    client
}

#[test]
#[ignore = "requires PostgreSQL — run: cargo test -p ferriskey-api --test login_statement_budget_test -- --ignored"]
fn spec_rtp_13_an_opaque_refresh_stays_within_one_statement() {
    let _serial = serial();
    record_statements();
    let app = cached_opaque_app();

    rt().block_on(async {
        let server = app.server();
        let client = client_with_default_scopes(app).await;
        let user = app.user(&server, "Correct-horse-battery-7").await;
        let login = || {
            password_grant(
                &server,
                app,
                &client.client_id,
                None,
                &user.username,
                &user.password,
            )
        };
        let token_of = |response: &axum_test::TestResponse| {
            response.json::<Value>()["refresh_token"]
                .as_str()
                .expect("refresh token")
                .to_string()
        };

        let first = token_of(&login().await);
        let warm = refresh(&server, app, &client.client_id, None, &first).await;
        assert_eq!(warm.status_code(), 200, "{}", warm.text());
        let again = refresh(&server, app, &client.client_id, None, &token_of(&warm)).await;
        let opaque = token_of(&again);
        assert!(opaque.starts_with("fkr_"), "{opaque}");

        let (refreshed, statements) =
            capture(refresh(&server, app, &client.client_id, None, &opaque)).await;
        assert_eq!(refreshed.status_code(), 200, "{}", refreshed.text());
        assert_within("opaque refresh", OPAQUE_REFRESH_BUDGET, &statements);
    });
}

#[test]
#[ignore = "requires PostgreSQL — run: cargo test -p ferriskey-api --test login_statement_budget_test -- --ignored"]
fn spec_rtp_12_a_malformed_token_is_rejected_without_sql() {
    let _serial = serial();
    record_statements();
    let app = cached_opaque_app();

    rt().block_on(async {
        let server = app.server();
        let client = client_with_default_scopes(app).await;
        let malformed = format!("fkr_{}", "A".repeat(42));
        let warm = refresh(&server, app, &client.client_id, None, &malformed).await;
        assert_eq!(warm.status_code(), 400, "{}", warm.text());

        let (refused, statements) =
            capture(refresh(&server, app, &client.client_id, None, &malformed)).await;

        assert_eq!(refused.status_code(), 400, "{}", refused.text());
        assert_within(
            "malformed opaque refresh",
            MALFORMED_REFRESH_BUDGET,
            &statements,
        );
    });
}

#[test]
#[ignore = "requires PostgreSQL — run: cargo test -p ferriskey-api --test login_statement_budget_test -- --ignored"]
fn a_login_stays_within_its_statement_budget() {
    let _serial = serial();
    record_statements();
    let app = cached_app();

    rt().block_on(async {
        let server = app.server();
        let client = client_with_default_scopes(app).await;
        let user = app.user(&server, "Correct-horse-battery-7").await;

        let warm = password_grant(
            &server,
            app,
            &client.client_id,
            None,
            &user.username,
            &user.password,
        )
        .await;
        assert_eq!(warm.status_code(), 200, "{}", warm.text());
        browser_login(&server, app, &client, &user.username, &user.password).await;
        password_grant(
            &server,
            app,
            ADMIN_CLIENT_ID,
            None,
            ADMIN_USERNAME,
            ADMIN_PASSWORD,
        )
        .await;

        let (granted, statements) = capture(password_grant(
            &server,
            app,
            &client.client_id,
            None,
            &user.username,
            &user.password,
        ))
        .await;
        assert_eq!(granted.status_code(), 200, "{}", granted.text());
        assert_within("password grant", PASSWORD_GRANT_BUDGET, &statements);

        let (authorize_statements, authenticate_statements, exchange_statements) =
            browser_login(&server, app, &client, &user.username, &user.password).await;
        assert_within(
            "authorization request",
            AUTHORIZE_BUDGET,
            &authorize_statements,
        );
        assert_within(
            "authenticate",
            AUTHENTICATE_BUDGET,
            &authenticate_statements,
        );
        assert_within("code exchange", CODE_EXCHANGE_BUDGET, &exchange_statements);

        let (refused, statements) = capture(password_grant(
            &server,
            app,
            &client.client_id,
            None,
            &user.username,
            "not-the-password",
        ))
        .await;
        assert_ne!(refused.status_code(), 200);
        assert_within("wrong password", WRONG_PASSWORD_BUDGET, &statements);

        // Warm the realm's lazy audit key row before measuring the steady-state
        // unknown-user login statement budget.
        let warm_unknown = password_grant(
            &server,
            app,
            &client.client_id,
            None,
            "nobody-here",
            "not-the-password",
        )
        .await;
        assert_ne!(warm_unknown.status_code(), 200);

        let (refused, statements) = capture(password_grant(
            &server,
            app,
            &client.client_id,
            None,
            "nobody-here",
            "not-the-password",
        ))
        .await;
        assert_ne!(refused.status_code(), 200);
        assert_within("unknown user", UNKNOWN_USER_BUDGET, &statements);

        let service = app
            .client(ClientSpec::confidential().with_service_account())
            .await;
        app.bind_service_account(&server, &service).await;
        let warm = client_credentials(&server, app, &service).await;
        assert_eq!(warm.status_code(), 200, "{}", warm.text());
        let (granted, statements) = capture(client_credentials(&server, app, &service)).await;
        assert_eq!(granted.status_code(), 200, "{}", granted.text());
        assert_within("client credentials", CLIENT_CREDENTIALS_BUDGET, &statements);

        let issued = password_grant(
            &server,
            app,
            &client.client_id,
            None,
            &user.username,
            &user.password,
        )
        .await;
        let access_token = issued.json::<Value>()["access_token"]
            .as_str()
            .expect("access token")
            .to_string();
        let refresh_token = issued.json::<Value>()["refresh_token"]
            .as_str()
            .expect("refresh token")
            .to_string();

        let (refreshed, statements) = capture(refresh(
            &server,
            app,
            &client.client_id,
            None,
            &refresh_token,
        ))
        .await;
        assert_eq!(refreshed.status_code(), 200, "{}", refreshed.text());
        assert_within("refresh", REFRESH_BUDGET, &statements);

        let warm = server
            .get(&app.oidc("userinfo"))
            .authorization_bearer(&access_token)
            .await;
        assert_eq!(warm.status_code(), 200, "{}", warm.text());
        let (info, statements) = capture(async {
            server
                .get(&app.oidc("userinfo"))
                .authorization_bearer(&access_token)
                .await
        })
        .await;
        assert_eq!(info.status_code(), 200, "{}", info.text());
        assert_within("userinfo", USERINFO_BUDGET, &statements);

        introspect(&server, app, &service, &access_token).await;
        let (introspected, statements) =
            capture(introspect(&server, app, &service, &access_token)).await;
        assert_eq!(introspected["active"], json!(true), "{introspected}");
        assert_within("introspect", INTROSPECT_BUDGET, &statements);

        let forged = with_forged_signature(&access_token);

        let (refused, statements) = capture(async {
            server
                .get(&app.oidc("userinfo"))
                .authorization_bearer(&forged)
                .await
        })
        .await;
        assert_eq!(refused.status_code(), 401, "{}", refused.text());
        assert_within(
            "forged bearer on userinfo",
            FORGED_BEARER_BUDGET,
            &statements,
        );

        let (refused, statements) = capture(async {
            server
                .get(&app.path("/users"))
                .authorization_bearer(&forged)
                .await
        })
        .await;
        assert_eq!(refused.status_code(), 401, "{}", refused.text());
        assert_within(
            "forged bearer on the management api",
            FORGED_BEARER_BUDGET,
            &statements,
        );
    });
}

#[tokio::test]
#[ignore = "requires PostgreSQL — run: cargo test -p ferriskey-api --test login_statement_budget_test -- --ignored"]
async fn the_liveness_probe_answers_without_a_statement() {
    tokio::task::spawn_blocking(|| {
        let _serial = serial();
        record_statements();
        let app = cached_app();

        rt().block_on(async {
            let server = app.server();

            let (ready, statements) = capture(async { server.get("/health/ready").await }).await;
            assert_eq!(ready.status_code(), 200, "{}", ready.text());
            assert!(!statements.is_empty(), "readiness keeps the database check");

            let (live, statements) = capture(async { server.get("/health/live").await }).await;
            assert_eq!(live.status_code(), 200, "{}", live.text());
            assert_eq!(live.json::<Value>()["status"], json!("ok"));
            assert_within("liveness probe", LIVENESS_BUDGET, &statements);
        });
    })
    .await
    .expect("liveness scenario");
}

#[derive(Default)]
struct Browser {
    device: Option<String>,
    sso: Option<String>,
}

impl Browser {
    fn cookies(&self, session: Option<&str>) -> HeaderValue {
        let mut pairs = Vec::new();
        if let Some(session) = session {
            pairs.push(format!("FERRISKEY_SESSION={session}"));
        }
        if let Some(device) = &self.device {
            pairs.push(format!("FERRISKEY_DEVICE={device}"));
        }
        if let Some(sso) = &self.sso {
            pairs.push(format!("FERRISKEY_SSO={sso}"));
        }
        HeaderValue::from_str(&pairs.join("; ")).expect("cookie header")
    }

    fn remember(&mut self, response: &axum_test::TestResponse) {
        if let Some(device) = set_cookie_value(response, "FERRISKEY_DEVICE") {
            self.device = Some(device);
        }
        if let Some(sso) = set_cookie_value(response, "FERRISKEY_SSO") {
            self.sso = Some(sso);
        }
    }
}

fn set_cookie_value(response: &axum_test::TestResponse, name: &str) -> Option<String> {
    response
        .headers()
        .get_all("set-cookie")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find(|value| value.starts_with(&format!("{name}=")))
        .and_then(|raw| raw.split(';').next())
        .and_then(|pair| pair.split_once('='))
        .map(|(_, value)| value.to_string())
}

async fn begin_chooser_flow(
    server: &axum_test::TestServer,
    app: &TestApp,
    client: &common::SeededClient,
    browser: &Browser,
    prompt_login: bool,
) -> String {
    let mut request = server
        .get(&app.oidc("auth"))
        .add_query_param("response_type", "code")
        .add_query_param("client_id", &client.client_id)
        .add_query_param("redirect_uri", common::CALLBACK)
        .add_query_param("scope", "openid")
        .add_query_param("state", "chooser-state")
        .add_header("Cookie", browser.cookies(None));
    if prompt_login {
        request = request.add_query_param("prompt", "login");
    }
    let response = request.await;
    assert_eq!(response.status_code(), 302, "{}", response.text());
    response.cookie("FERRISKEY_SESSION").value().to_string()
}

fn chooser_authenticate<'a>(
    server: &'a axum_test::TestServer,
    app: &'a TestApp,
    client: &'a common::SeededClient,
    user: &'a SeededUser,
    browser: &'a Browser,
    session: &'a str,
) -> impl Future<Output = axum_test::TestResponse> + 'a {
    server
        .post(&app.path("/login-actions/authenticate"))
        .add_header("Cookie", browser.cookies(Some(session)))
        .add_query_param("client_id", &client.client_id)
        .json(&json!({ "username": user.username, "password": user.password }))
        .into_future()
}

async fn chooser_login(
    server: &axum_test::TestServer,
    app: &TestApp,
    client: &common::SeededClient,
    user: &SeededUser,
    browser: &mut Browser,
) {
    let session = begin_chooser_flow(server, app, client, browser, browser.sso.is_some()).await;
    let response = chooser_authenticate(server, app, client, user, browser, &session).await;
    assert_eq!(response.status_code(), 200, "{}", response.text());
    browser.remember(&response);
}

async fn chooser_entries(
    server: &axum_test::TestServer,
    app: &TestApp,
    client: &common::SeededClient,
    browser: &Browser,
) -> axum_test::TestResponse {
    server
        .get(&app.path("/login-actions/accounts"))
        .add_query_param("client_id", &client.client_id)
        .add_header("Cookie", browser.cookies(None))
        .await
}

async fn user_in(
    server: &axum_test::TestServer,
    base: &TestApp,
    realm_id: uuid::Uuid,
    password: &str,
) -> SeededUser {
    let user = base.user(server, password).await;
    sqlx::query("UPDATE users SET realm_id = $1 WHERE id = $2::uuid")
        .bind(realm_id)
        .bind(&user.id)
        .execute(&base.pool)
        .await
        .expect("move the user to the dedicated realm");
    user
}

#[tokio::test]
#[ignore = "requires PostgreSQL — run: cargo test -p ferriskey-api --test login_statement_budget_test -- --ignored"]
async fn the_account_chooser_cost_does_not_grow_with_the_logins_of_a_device() {
    tokio::task::spawn_blocking(|| {
        let _serial = serial();
        record_statements();
        let base = common::app();

        rt().block_on(async {
            let server = base.server();
            let (realm, realm_id) = base.create_realm().await;
            sqlx::query(
                "INSERT INTO realm_settings (id, realm_id, account_chooser_enabled) VALUES ($1, $2, TRUE)",
            )
            .bind(uuid::Uuid::new_v4())
            .bind(realm_id)
            .execute(&base.pool)
            .await
            .expect("enable the chooser in a dedicated realm");
            let app = base.realm_view(&realm, realm_id);
            let client = base.client_in(realm_id, ClientSpec::public()).await;
            let password = "Str0ng!P@ssword#2024";
            let alice = user_in(&server, base, realm_id, password).await;
            let bob = user_in(&server, base, realm_id, password).await;
            let mut browser = Browser::default();

            chooser_login(&server, &app, &client, &alice, &mut browser).await;
            chooser_login(&server, &app, &client, &bob, &mut browser).await;

            chooser_entries(&server, &app, &client, &browser).await;
            let (listed, first) = capture(chooser_entries(&server, &app, &client, &browser)).await;
            assert_eq!(listed.status_code(), 200, "{}", listed.text());
            assert_eq!(listed.json::<Value>()["data"].as_array().map(Vec::len), Some(2));
            let n1 = first.len();

            for _ in 0..2 {
                browser.sso = None;
                chooser_login(&server, &app, &client, &alice, &mut browser).await;
            }
            let alice_sessions: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM user_sessions WHERE user_id = $1::uuid AND device_session_id IS NOT NULL",
            )
            .bind(&alice.id)
            .fetch_one(&base.pool)
            .await
            .expect("count sessions");
            assert_eq!(alice_sessions, 3);

            chooser_entries(&server, &app, &client, &browser).await;
            let (listed, statements) = capture(chooser_entries(&server, &app, &client, &browser)).await;
            assert_eq!(listed.status_code(), 200, "{}", listed.text());
            let data = listed.json::<Value>()["data"].as_array().cloned().unwrap_or_default();
            assert_eq!(data.len(), 2, "{data:?}");
            assert_within("chooser list", CHOOSER_LIST_BUDGET, &statements);
            assert_eq!(
                statements.len(),
                n1,
                "the listing must not cost more once a user has logged in again"
            );

            let mut returning = Browser {
                device: browser.device.clone(),
                sso: None,
            };
            let auth_session = begin_chooser_flow(&server, &app, &client, &returning, false).await;
            let (authenticated, statements) = capture(chooser_authenticate(
                &server,
                &app,
                &client,
                &bob,
                &returning,
                &auth_session,
            ))
            .await;
            assert_eq!(authenticated.status_code(), 200, "{}", authenticated.text());
            returning.remember(&authenticated);
            assert_within(
                "chooser authenticate",
                CHOOSER_AUTHENTICATE_BUDGET,
                &statements,
            );
            assert!(
                statements
                    .iter()
                    .all(|statement| !statement.contains("DELETE FROM \"device_sessions\"")),
                "{statements:?}"
            );

            let selectable = data
                .iter()
                .find(|entry| entry["is_active"] != true)
                .and_then(|entry| entry["session_id"].as_str())
                .expect("a selectable entry")
                .to_string();
            let picker = Browser {
                device: returning.device.clone(),
                sso: None,
            };
            let auth_session = begin_chooser_flow(&server, &app, &client, &picker, false).await;
            let (selected, statements) = capture(async {
                server
                    .post(&app.path("/login-actions/accounts/select"))
                    .add_header("Cookie", picker.cookies(Some(&auth_session)))
                    .json(&json!({ "session_id": selectable }))
                    .await
            })
            .await;
            assert_eq!(selected.status_code(), 200, "{}", selected.text());
            assert_within("chooser select", CHOOSER_SELECT_BUDGET, &statements);
        });
    })
    .await
    .expect("chooser scenario");
}

#[test]
fn compass_flushes_split_by_timing_count_as_one_statement() {
    let statements = vec![
        "SELECT 1".to_string(),
        "WITH steps AS (".to_string(),
        "UPDATE auth_sessions".to_string(),
        "WITH steps AS (".to_string(),
    ];

    assert_eq!(
        collapse_compass_flushes(statements),
        vec![
            "SELECT 1".to_string(),
            "WITH steps AS (".to_string(),
            "UPDATE auth_sessions".to_string(),
        ]
    );
}

#[test]
fn statements_other_than_compass_flushes_are_never_collapsed() {
    let statements = vec![
        "SELECT 1".to_string(),
        "SELECT 1".to_string(),
        "WITH locked AS (".to_string(),
        "WITH locked AS (".to_string(),
    ];

    assert_eq!(collapse_compass_flushes(statements.clone()), statements);
}
