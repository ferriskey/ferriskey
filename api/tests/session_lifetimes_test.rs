//! Session lifetimes that do not depend on the refresh token lifetime (#1995):
//! SSO sessions that slide up to a maximum, and the isolated sessions behind
//! `offline_access`.
//!
//! Time passes by moving the rows into the past, never by sleeping.

mod common;

use std::sync::{Mutex, MutexGuard};

use axum::http::HeaderValue;
use axum_test::{TestResponse, TestServer};
use chrono::{DateTime, Utc};
use common::{
    CALLBACK, ClientSpec, SeededClient, SeededUser, TestApp, app, decode_unverified, exchange_code,
    opaque_app, query_param, refresh, rt,
};
use serde_json::{Value, json};
use uuid::Uuid;

const PASSWORD: &str = "Correct-horse-battery-7";
const REFRESH_TOKEN_LIFETIME: i64 = 86_400;
const DAY: i64 = 86_400;
const TOLERANCE: i64 = 15;

const SSO_IDLE: &str = "sso_session_idle_timeout";
const SSO_MAX: &str = "sso_session_max_lifespan";
const OFFLINE_IDLE: &str = "offline_session_idle_timeout";
const OFFLINE_MAX: &str = "offline_session_max_lifespan";
const FIELDS: [&str; 4] = [SSO_IDLE, SSO_MAX, OFFLINE_IDLE, OFFLINE_MAX];

static SERIAL: Mutex<()> = Mutex::new(());

/// The realm settings are shared by the tests of a binary, so they take turns.
fn serial() -> MutexGuard<'static, ()> {
    SERIAL
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Both refresh token formats: JWT, then opaque.
fn both_formats() -> [&'static TestApp; 2] {
    [app(), opaque_app()]
}

async fn put_realm_settings(app: &TestApp, server: &TestServer, body: Value) -> TestResponse {
    let token = app.admin_token(server).await;
    server
        .put(&app.path("/settings"))
        .authorization_bearer(&token)
        .json(&body)
        .await
}

async fn patch_client(
    app: &TestApp,
    server: &TestServer,
    client: &SeededClient,
    body: Value,
) -> TestResponse {
    let token = app.admin_token(server).await;
    server
        .patch(&app.path(&format!("/clients/{}", client.id)))
        .authorization_bearer(&token)
        .json(&body)
        .await
}

/// Bound the sessions of the realm, clearing what `bounds` leaves out.
async fn bound_realm(app: &TestApp, server: &TestServer, bounds: &[(&str, i64)]) {
    let mut body: Value = FIELDS
        .iter()
        .map(|field| (field.to_string(), Value::Null))
        .collect::<serde_json::Map<_, _>>()
        .into();
    for (field, seconds) in bounds {
        body[*field] = json!(seconds);
    }
    let updated = put_realm_settings(app, server, body).await;
    assert_eq!(updated.status_code(), 200, "{}", updated.text());
}

async fn bound_client(
    app: &TestApp,
    server: &TestServer,
    client: &SeededClient,
    bounds: &[(&str, i64)],
) {
    let mut body = json!({});
    for (field, seconds) in bounds {
        body[*field] = json!(seconds);
    }
    let updated = patch_client(app, server, client, body).await;
    assert_eq!(updated.status_code(), 200, "{}", updated.text());
}

/// A public client that may ask for `offline_access` and use every grant.
async fn client(app: &TestApp) -> SeededClient {
    let client = app.client(ClientSpec::public().with_direct_access()).await;
    for scope in ["openid", "offline_access"] {
        app.ensure_client_scope(scope).await;
    }
    sqlx::query(
        "INSERT INTO client_scope_mappings (client_id, client_scope_id, default_scope_type) \
         SELECT $1, id, 'OPTIONAL' FROM client_scopes \
         WHERE realm_id = $2 AND name IN ('openid', 'offline_access')",
    )
    .bind(client.id)
    .bind(app.realm_id)
    .execute(&app.pool)
    .await
    .expect("attach the scopes");
    sqlx::query("UPDATE clients SET oauth_device_code_grant_enabled = true WHERE id = $1")
        .bind(client.id)
        .execute(&app.pool)
        .await
        .expect("allow the device grant");
    client
}

#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
struct SessionRow {
    id: Uuid,
    offline: bool,
    persistent: bool,
    sso_token_hash: Option<String>,
    device_session_id: Option<Uuid>,
    authenticated_at: DateTime<Utc>,
    expires_at: DateTime<Utc>,
}

impl SessionRow {
    fn assert_ends_in(&self, seconds: i64) {
        assert_near((self.expires_at - Utc::now()).num_seconds(), seconds);
    }
}

fn assert_near(actual: i64, expected: i64) {
    assert!(
        (actual - expected).abs() <= TOLERANCE,
        "{actual} seconds, expected about {expected}"
    );
}

async fn sessions_of(app: &TestApp, user: &SeededUser) -> Vec<SessionRow> {
    sqlx::query_as(
        "SELECT id, offline, persistent, sso_token_hash, device_session_id, authenticated_at, \
                expires_at AT TIME ZONE 'UTC' AS expires_at \
         FROM user_sessions WHERE user_id = $1::uuid ORDER BY offline, created_at",
    )
    .bind(&user.id)
    .fetch_all(&app.pool)
    .await
    .expect("read the sessions")
}

async fn session(app: &TestApp, id: Uuid) -> Option<SessionRow> {
    sqlx::query_as(
        "SELECT id, offline, persistent, sso_token_hash, device_session_id, authenticated_at, \
                expires_at AT TIME ZONE 'UTC' AS expires_at \
         FROM user_sessions WHERE id = $1",
    )
    .bind(id)
    .fetch_optional(&app.pool)
    .await
    .expect("read a session")
}

async fn live_session(app: &TestApp, id: Uuid) -> SessionRow {
    session(app, id).await.expect("the session exists")
}

/// Let `seconds` pass for a session.
async fn elapse(app: &TestApp, id: Uuid, seconds: i64) {
    sqlx::query(
        "UPDATE user_sessions SET \
             authenticated_at = authenticated_at - make_interval(secs => $2), \
             created_at = created_at - make_interval(secs => $2), \
             last_seen_at = last_seen_at - make_interval(secs => $2), \
             expires_at = expires_at - make_interval(secs => $2) \
         WHERE id = $1",
    )
    .bind(id)
    .bind(seconds as f64)
    .execute(&app.pool)
    .await
    .expect("age a session");
}

/// Make a live session look like one used regularly since a login `seconds` ago.
async fn kept_in_use_since(app: &TestApp, id: Uuid, seconds: i64) {
    sqlx::query(
        "UPDATE user_sessions SET \
             authenticated_at = NOW() - make_interval(secs => $2), \
             last_seen_at = NOW() AT TIME ZONE 'UTC', \
             expires_at = (NOW() AT TIME ZONE 'UTC') + INTERVAL '60 seconds' \
         WHERE id = $1",
    )
    .bind(id)
    .bind(seconds as f64)
    .execute(&app.pool)
    .await
    .expect("age a login");
}

fn granted(response: TestResponse) -> Value {
    assert_eq!(response.status_code(), 200, "{}", response.text());
    response.json()
}

fn assert_invalid_grant(response: &TestResponse) {
    assert_eq!(response.status_code(), 400, "{}", response.text());
    assert_eq!(response.json::<Value>()["error"], "invalid_grant");
}

fn refresh_token(tokens: &Value) -> &str {
    tokens["refresh_token"].as_str().expect("refresh token")
}

fn sid(tokens: &Value) -> Uuid {
    decode_unverified(tokens["access_token"].as_str().expect("access token"))["sid"]
        .as_str()
        .and_then(|sid| sid.parse().ok())
        .expect("a sid claim")
}

/// How long the newest refresh token of a session lasts, as stored.
async fn stored_refresh_lifetime(app: &TestApp, session_id: Uuid) -> i64 {
    let expires_at: DateTime<Utc> = sqlx::query_scalar(
        "SELECT expires_at::timestamp AT TIME ZONE 'UTC' FROM refresh_tokens \
         WHERE session_id = $1 AND NOT revoked ORDER BY created_at DESC LIMIT 1",
    )
    .bind(session_id)
    .fetch_one(&app.pool)
    .await
    .expect("a live refresh token");
    (expires_at - Utc::now()).num_seconds()
}

async fn password_login(
    app: &TestApp,
    server: &TestServer,
    client: &SeededClient,
    user: &SeededUser,
    scope: &str,
) -> Value {
    granted(
        server
            .post(&app.oidc("token"))
            .form(&[
                ("grant_type", "password"),
                ("client_id", client.client_id.as_str()),
                ("username", user.username.as_str()),
                ("password", user.password.as_str()),
                ("scope", scope),
            ])
            .await,
    )
}

async fn refresh_with(
    app: &TestApp,
    server: &TestServer,
    client: &SeededClient,
    tokens: &Value,
) -> TestResponse {
    refresh(server, app, &client.client_id, None, refresh_token(tokens)).await
}

struct BrowserLogin {
    sso: String,
    code: String,
}

/// Sign in through the browser: the auth session, and the answer to the password.
async fn sign_in_response(
    app: &TestApp,
    server: &TestServer,
    client: &SeededClient,
    user: &SeededUser,
    scope: &str,
) -> (String, TestResponse) {
    let authorized = server
        .get(&app.oidc("auth"))
        .add_query_param("response_type", "code")
        .add_query_param("client_id", &client.client_id)
        .add_query_param("redirect_uri", CALLBACK)
        .add_query_param("scope", scope)
        .await;
    assert_eq!(authorized.status_code(), 302, "{}", authorized.text());
    let auth_session = authorized.cookie("FERRISKEY_SESSION");
    let login = server
        .post(&app.path("/login-actions/authenticate"))
        .add_cookie(auth_session.clone())
        .add_query_param("client_id", &client.client_id)
        .json(&json!({ "username": user.username, "password": user.password }))
        .await;
    assert_eq!(login.status_code(), 200, "{}", login.text());

    (auth_session.value().to_string(), login)
}

fn redirect_of(login: &TestResponse) -> String {
    login.json::<Value>()["url"]
        .as_str()
        .expect("redirect url")
        .to_string()
}

async fn browser_login(
    app: &TestApp,
    server: &TestServer,
    client: &SeededClient,
    user: &SeededUser,
    scope: &str,
) -> BrowserLogin {
    let (_, login) = sign_in_response(app, server, client, user, scope).await;

    BrowserLogin {
        sso: login.cookie("FERRISKEY_SSO").value().to_string(),
        code: query_param(&redirect_of(&login), "code").expect("authorization code"),
    }
}

fn sso_header(sso: &str) -> HeaderValue {
    HeaderValue::from_str(&format!("FERRISKEY_SSO={sso}")).expect("cookie header")
}

/// Ask for a code with an SSO cookie: the code, or `None` when the user has to
/// sign in again.
async fn resume(
    app: &TestApp,
    server: &TestServer,
    client: &SeededClient,
    sso: &str,
) -> Option<String> {
    let resumed = server
        .get(&app.oidc("auth"))
        .add_query_param("response_type", "code")
        .add_query_param("client_id", &client.client_id)
        .add_query_param("redirect_uri", CALLBACK)
        .add_query_param("scope", "openid")
        .add_header("Cookie", sso_header(sso))
        .await;
    assert_eq!(resumed.status_code(), 302, "{}", resumed.text());
    let location = resumed
        .header("location")
        .to_str()
        .expect("a location")
        .to_string();
    if location.starts_with(CALLBACK) {
        return Some(query_param(&location, "code").unwrap_or_else(|| panic!("{location}")));
    }
    assert!(
        location.contains("/authentication/login"),
        "neither a code nor the login page: {location}"
    );
    None
}

#[test]
#[ignore = "requires PostgreSQL"]
fn without_bounds_a_session_lasts_one_refresh_token_lifetime_and_never_slides() {
    let _serial = serial();
    for app in both_formats() {
        rt().block_on(async {
            let server = app.server();
            bound_realm(app, &server, &[]).await;
            let client = client(app).await;
            let user = app.user(&server, PASSWORD).await;

            let tokens = password_login(app, &server, &client, &user, "openid").await;
            let opened = live_session(app, sid(&tokens)).await;
            assert!(!opened.offline);
            opened.assert_ends_in(REFRESH_TOKEN_LIFETIME);

            elapse(app, opened.id, 1_000).await;
            let aged = live_session(app, opened.id).await;
            granted(refresh_with(app, &server, &client, &tokens).await);
            assert_eq!(
                live_session(app, opened.id).await.expires_at,
                aged.expires_at,
                "a refresh must not move the expiry"
            );
            assert_near(
                stored_refresh_lifetime(app, opened.id).await,
                REFRESH_TOKEN_LIFETIME,
            );

            let user = app.user(&server, PASSWORD).await;
            let login = browser_login(app, &server, &client, &user, "openid").await;
            let opened = sessions_of(app, &user).await.remove(0);
            opened.assert_ends_in(REFRESH_TOKEN_LIFETIME);
            elapse(app, opened.id, 1_000).await;
            let aged = live_session(app, opened.id).await;
            assert!(resume(app, &server, &client, &login.sso).await.is_some());
            assert_eq!(
                live_session(app, opened.id).await.expires_at,
                aged.expires_at,
                "a resume must not move the expiry"
            );
        });
    }
}

#[test]
#[ignore = "requires PostgreSQL"]
fn a_refresh_slides_the_idle_timeout_of_an_sso_session() {
    let _serial = serial();
    for app in both_formats() {
        rt().block_on(async {
            let server = app.server();
            bound_realm(app, &server, &[(SSO_IDLE, 1_800)]).await;
            let client = client(app).await;
            let user = app.user(&server, PASSWORD).await;

            let mut tokens = password_login(app, &server, &client, &user, "openid").await;
            let id = sid(&tokens);
            live_session(app, id).await.assert_ends_in(1_800);

            // Three times 1,500 seconds is far past the first expiry.
            for _ in 0..3 {
                elapse(app, id, 1_500).await;
                live_session(app, id).await.assert_ends_in(300);
                tokens = granted(refresh_with(app, &server, &client, &tokens).await);
                assert_eq!(sid(&tokens), id);
                live_session(app, id).await.assert_ends_in(1_800);
                assert_near(
                    stored_refresh_lifetime(app, id).await,
                    REFRESH_TOKEN_LIFETIME,
                );
            }

            elapse(app, id, 1_900).await;
            let unused = live_session(app, id).await;
            assert_invalid_grant(&refresh_with(app, &server, &client, &tokens).await);
            assert!(
                session(app, id)
                    .await
                    .is_none_or(|row| row.expires_at == unused.expires_at),
                "an expired session must not come back"
            );
        });
    }
}

#[test]
#[ignore = "requires PostgreSQL"]
fn a_resume_slides_the_idle_timeout_of_an_sso_session() {
    let _serial = serial();
    rt().block_on(async {
        let app = app();
        let server = app.server();
        bound_realm(app, &server, &[(SSO_IDLE, 1_800)]).await;
        let client = client(app).await;
        let user = app.user(&server, PASSWORD).await;

        let login = browser_login(app, &server, &client, &user, "openid").await;
        let id = sessions_of(app, &user).await[0].id;
        live_session(app, id).await.assert_ends_in(1_800);

        for _ in 0..2 {
            elapse(app, id, 1_500).await;
            assert!(resume(app, &server, &client, &login.sso).await.is_some());
            live_session(app, id).await.assert_ends_in(1_800);
        }

        elapse(app, id, 1_900).await;
        assert_eq!(resume(app, &server, &client, &login.sso).await, None);
        assert_eq!(sessions_of(app, &user).await.len(), 1);
    });
}

#[test]
#[ignore = "requires PostgreSQL"]
fn an_sso_session_never_outlives_its_maximum_lifespan() {
    let _serial = serial();
    for app in both_formats() {
        rt().block_on(async {
            let server = app.server();
            bound_realm(app, &server, &[(SSO_IDLE, 1_800), (SSO_MAX, 3_600)]).await;
            let client = client(app).await;
            let user = app.user(&server, PASSWORD).await;

            let mut tokens = password_login(app, &server, &client, &user, "openid").await;
            let id = sid(&tokens);
            live_session(app, id).await.assert_ends_in(1_800);

            elapse(app, id, 1_500).await;
            tokens = granted(refresh_with(app, &server, &client, &tokens).await);
            live_session(app, id).await.assert_ends_in(1_800);

            elapse(app, id, 1_500).await;
            tokens = granted(refresh_with(app, &server, &client, &tokens).await);
            let capped = live_session(app, id).await;
            capped.assert_ends_in(600);
            assert_eq!(
                (capped.expires_at - capped.authenticated_at).num_seconds(),
                3_600
            );

            elapse(app, id, 700).await;
            assert_invalid_grant(&refresh_with(app, &server, &client, &tokens).await);
        });
    }
}

#[test]
#[ignore = "requires PostgreSQL"]
fn a_maximum_lowered_after_the_login_ends_the_session_at_its_next_use() {
    let _serial = serial();
    for app in both_formats() {
        rt().block_on(async {
            let server = app.server();
            bound_realm(app, &server, &[]).await;
            let client = client(app).await;
            let user = app.user(&server, PASSWORD).await;
            let tokens = password_login(app, &server, &client, &user, "openid").await;
            let browser_user = app.user(&server, PASSWORD).await;
            let login = browser_login(app, &server, &client, &browser_user, "openid").await;
            for id in [sid(&tokens), sessions_of(app, &browser_user).await[0].id] {
                elapse(app, id, 4_000).await;
            }

            bound_realm(app, &server, &[(SSO_MAX, 3_600)]).await;

            assert_invalid_grant(&refresh_with(app, &server, &client, &tokens).await);
            assert_eq!(resume(app, &server, &client, &login.sso).await, None);
        });
    }
}

#[test]
#[ignore = "requires PostgreSQL"]
fn a_client_overrides_the_session_lifetimes_of_its_realm() {
    let _serial = serial();
    for app in both_formats() {
        rt().block_on(async {
            let server = app.server();
            bound_realm(
                app,
                &server,
                &[
                    (SSO_IDLE, 1_800),
                    (SSO_MAX, 7_200),
                    (OFFLINE_IDLE, 10 * DAY),
                ],
            )
            .await;
            let plain = client(app).await;
            let strict = client(app).await;
            bound_client(
                app,
                &server,
                &strict,
                &[(SSO_IDLE, 600), (OFFLINE_IDLE, DAY)],
            )
            .await;
            let user = app.user(&server, PASSWORD).await;

            for (client, idle, offline_idle) in [(&plain, 1_800, 10 * DAY), (&strict, 600, DAY)] {
                let tokens = password_login(app, &server, client, &user, "openid").await;
                let id = sid(&tokens);
                live_session(app, id).await.assert_ends_in(idle);
                elapse(app, id, 500).await;
                let tokens = granted(refresh_with(app, &server, client, &tokens).await);
                live_session(app, id).await.assert_ends_in(idle);

                // The maximum lifespan is still the one of the realm.
                kept_in_use_since(app, id, 7_100).await;
                granted(refresh_with(app, &server, client, &tokens).await);
                live_session(app, id).await.assert_ends_in(100);

                let offline =
                    password_login(app, &server, client, &user, "openid offline_access").await;
                live_session(app, sid(&offline))
                    .await
                    .assert_ends_in(offline_idle);
            }
        });
    }
}

#[test]
#[ignore = "requires PostgreSQL"]
fn offline_access_gets_its_own_session_that_survives_a_browser_logout() {
    let _serial = serial();
    for app in both_formats() {
        rt().block_on(async {
            let server = app.server();
            bound_realm(app, &server, &[]).await;
            let client = client(app).await;
            let user = app.user(&server, PASSWORD).await;

            let login = browser_login(app, &server, &client, &user, "openid offline_access").await;
            let before = sessions_of(app, &user).await;
            assert_eq!(before.len(), 1, "{before:?}");

            let tokens = granted(exchange_code(&server, app, &client, &login.code, &[]).await);
            let after = sessions_of(app, &user).await;
            assert_eq!(after.len(), 2, "{after:?}");
            assert_eq!(after[0], before[0], "the browser session is left as it was");
            let offline = &after[1];
            assert!(offline.offline && !offline.persistent, "{offline:?}");
            assert_eq!(offline.sso_token_hash, None);
            assert_eq!(offline.device_session_id, None);
            assert_eq!(sid(&tokens), offline.id);
            offline.assert_ends_in(30 * DAY);
            assert_near(stored_refresh_lifetime(app, offline.id).await, 30 * DAY);
            assert!(
                resume(app, &server, &client, &login.sso).await.is_some(),
                "the SSO cookie still works"
            );

            let logout = server
                .get(&app.oidc("logout"))
                .add_header("Cookie", sso_header(&login.sso))
                .await;
            assert_eq!(logout.status_code(), 204, "{}", logout.text());
            assert_eq!(resume(app, &server, &client, &login.sso).await, None);

            // The offline session outlives the browser session and slides.
            elapse(app, offline.id, 20 * DAY).await;
            let tokens = granted(refresh_with(app, &server, &client, &tokens).await);
            assert_eq!(sid(&tokens), offline.id);
            live_session(app, offline.id).await.assert_ends_in(30 * DAY);
            assert_near(stored_refresh_lifetime(app, offline.id).await, 30 * DAY);
            if refresh_token(&tokens).contains('.') {
                let exp = decode_unverified(refresh_token(&tokens))["exp"]
                    .as_i64()
                    .expect("exp");
                assert_near(exp - Utc::now().timestamp(), 30 * DAY);
            }

            elapse(app, offline.id, 31 * DAY).await;
            assert_invalid_grant(&refresh_with(app, &server, &client, &tokens).await);
        });
    }
}

#[test]
#[ignore = "requires PostgreSQL"]
fn an_offline_refresh_token_never_outlives_the_maximum_of_its_session() {
    let _serial = serial();
    for app in both_formats() {
        rt().block_on(async {
            let server = app.server();
            bound_realm(
                app,
                &server,
                &[(OFFLINE_IDLE, 10 * DAY), (OFFLINE_MAX, 15 * DAY)],
            )
            .await;
            let client = client(app).await;
            let user = app.user(&server, PASSWORD).await;

            let tokens =
                password_login(app, &server, &client, &user, "openid offline_access").await;
            let id = sid(&tokens);
            assert!(live_session(app, id).await.offline);
            assert_near(stored_refresh_lifetime(app, id).await, 10 * DAY);

            elapse(app, id, 9 * DAY).await;
            granted(refresh_with(app, &server, &client, &tokens).await);
            live_session(app, id).await.assert_ends_in(6 * DAY);
            assert_near(stored_refresh_lifetime(app, id).await, 6 * DAY);
        });
    }
}

#[test]
#[ignore = "requires PostgreSQL"]
fn revoking_an_offline_session_kills_its_refresh_token() {
    let _serial = serial();
    for app in both_formats() {
        rt().block_on(async {
            let server = app.server();
            bound_realm(app, &server, &[]).await;
            let client = client(app).await;
            let user = app.user(&server, PASSWORD).await;
            let tokens =
                password_login(app, &server, &client, &user, "openid offline_access").await;
            let sso = password_login(app, &server, &client, &user, "openid").await;

            let admin = app.admin_token(&server).await;
            let listed = server
                .get(&app.path(&format!("/users/{}/sessions", user.id)))
                .authorization_bearer(&admin)
                .await;
            let listed: Value = granted(listed);
            let offline_of = |id: Uuid| {
                listed["data"]
                    .as_array()
                    .expect("sessions")
                    .iter()
                    .find(|row| row["id"] == id.to_string())
                    .map(|row| row["offline"].clone())
            };
            assert_eq!(offline_of(sid(&tokens)), Some(json!(true)));
            assert_eq!(offline_of(sid(&sso)), Some(json!(false)));

            let revoked = server
                .delete(&app.path(&format!("/users/{}/sessions/{}", user.id, sid(&tokens))))
                .authorization_bearer(&admin)
                .await;
            assert_eq!(revoked.status_code(), 204, "{}", revoked.text());

            assert_invalid_grant(&refresh_with(app, &server, &client, &tokens).await);
            granted(refresh_with(app, &server, &client, &sso).await);
        });
    }
}

#[test]
#[ignore = "requires PostgreSQL"]
fn revoking_the_other_sessions_of_a_user_ends_the_offline_ones() {
    let _serial = serial();
    rt().block_on(async {
        let app = app();
        let server = app.server();
        bound_realm(app, &server, &[]).await;
        let client = client(app).await;
        let user = app.user(&server, PASSWORD).await;
        let offline = password_login(app, &server, &client, &user, "openid offline_access").await;
        let current = password_login(app, &server, &client, &user, "openid").await;

        let revoked = server
            .post(&app.path("/users/me/sessions/revoke-others"))
            .authorization_bearer(current["access_token"].as_str().expect("access token"))
            .await;
        assert!(
            revoked.status_code().is_success(),
            "{} {}",
            revoked.status_code(),
            revoked.text()
        );

        assert_invalid_grant(&refresh_with(app, &server, &client, &offline).await);
        granted(refresh_with(app, &server, &client, &current).await);
    });
}

#[test]
#[ignore = "requires PostgreSQL"]
fn replaying_a_code_revokes_the_offline_tokens_it_issued() {
    let _serial = serial();
    rt().block_on(async {
        let app = app();
        let server = app.server();
        bound_realm(app, &server, &[]).await;
        let client = client(app).await;
        let user = app.user(&server, PASSWORD).await;
        let login = browser_login(app, &server, &client, &user, "openid offline_access").await;
        let tokens = granted(exchange_code(&server, app, &client, &login.code, &[]).await);

        let replayed = exchange_code(&server, app, &client, &login.code, &[]).await;
        assert_eq!(replayed.status_code(), 400, "{}", replayed.text());

        assert_invalid_grant(&refresh_with(app, &server, &client, &tokens).await);
    });
}

#[test]
#[ignore = "requires PostgreSQL"]
fn the_device_grant_opens_an_offline_session_for_offline_access() {
    let _serial = serial();
    rt().block_on(async {
        let app = app();
        let server = app.server();
        bound_realm(app, &server, &[(OFFLINE_IDLE, 5 * DAY)]).await;
        let client = client(app).await;
        let user = app.user(&server, PASSWORD).await;
        let login = browser_login(app, &server, &client, &user, "openid").await;

        let started: Value = granted(
            server
                .post(&app.oidc("auth/device"))
                .form(&[
                    ("client_id", client.client_id.as_str()),
                    ("scope", "openid offline_access"),
                ])
                .await,
        );
        let approved = server
            .post(&app.path("/device/verify"))
            .add_header("Cookie", sso_header(&login.sso))
            .json(&json!({ "user_code": started["user_code"], "action": "approve" }))
            .await;
        assert_eq!(approved.status_code(), 200, "{}", approved.text());
        let tokens = granted(
            server
                .post(&app.oidc("token"))
                .form(&[
                    ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                    ("client_id", client.client_id.as_str()),
                    (
                        "device_code",
                        started["device_code"].as_str().expect("device code"),
                    ),
                ])
                .await,
        );

        let opened = live_session(app, sid(&tokens)).await;
        assert!(opened.offline);
        assert_eq!(opened.sso_token_hash, None);
        opened.assert_ends_in(5 * DAY);
        granted(refresh_with(app, &server, &client, &tokens).await);
    });
}

#[test]
#[ignore = "requires PostgreSQL"]
fn only_an_offline_access_the_user_consented_to_opens_an_offline_session() {
    let _serial = serial();
    rt().block_on(async {
        let app = app();
        let server = app.server();
        bound_realm(app, &server, &[]).await;
        app.ensure_client_scope("contacts").await;

        for (approved, offline) in [
            (json!(["contacts"]), false),
            (json!(["contacts", "offline_access"]), true),
        ] {
            let client = client(app).await;
            sqlx::query(
                "INSERT INTO client_scope_mappings (client_id, client_scope_id, default_scope_type) \
                 SELECT $1, id, 'OPTIONAL' FROM client_scopes WHERE realm_id = $2 AND name = 'contacts'",
            )
            .bind(client.id)
            .bind(app.realm_id)
            .execute(&app.pool)
            .await
            .expect("attach the scope");
            let updated =
                patch_client(app, &server, &client, json!({ "consent_required": true })).await;
            assert_eq!(updated.status_code(), 200, "{}", updated.text());
            let user = app.user(&server, PASSWORD).await;

            let (auth_session, login) = sign_in_response(
                app,
                &server,
                &client,
                &user,
                "openid contacts offline_access",
            )
            .await;
            let decided: Value = granted(
                server
                    .post(&app.path("/auth/consent"))
                    .add_header(
                        "Cookie",
                        HeaderValue::from_str(&format!("FERRISKEY_SESSION={auth_session}"))
                            .expect("cookie header"),
                    )
                    .json(&json!({
                        "consent_token": query_param(&redirect_of(&login), "consent_token").expect("consent token"),
                        "approved_scopes": approved,
                    }))
                    .await,
            );
            let code = query_param(
                decided["redirect_url"].as_str().expect("redirect url"),
                "code",
            )
            .expect("authorization code");
            let tokens = granted(exchange_code(&server, app, &client, &code, &[]).await);

            let opened = live_session(app, sid(&tokens)).await;
            assert_eq!(opened.offline, offline, "approved {approved}");
            opened.assert_ends_in(if offline {
                30 * DAY
            } else {
                REFRESH_TOKEN_LIFETIME
            });
        }
    });
}

#[test]
#[ignore = "requires PostgreSQL"]
fn the_api_validates_keeps_and_clears_the_session_lifetimes() {
    let _serial = serial();
    rt().block_on(async {
        let app = app();
        let server = app.server();
        bound_realm(app, &server, &[]).await;
        let client = client(app).await;

        for field in FIELDS {
            for refused in [json!(0), json!(-1), json!(2_147_483_648_i64), json!("60")] {
                let body = json!({ field: refused });
                let realm = put_realm_settings(app, &server, body.clone()).await;
                assert!(
                    realm.status_code().is_client_error(),
                    "realm {body}: {}",
                    realm.status_code()
                );
                let patched = patch_client(app, &server, &client, body.clone()).await;
                assert!(
                    patched.status_code().is_client_error(),
                    "client {body}: {}",
                    patched.status_code()
                );
            }
        }

        let all = json!({ SSO_IDLE: 60, SSO_MAX: 120, OFFLINE_IDLE: 180, OFFLINE_MAX: 240 });
        for (body, expected) in [
            (all, [json!(60), json!(120), json!(180), json!(240)]),
            (
                json!({ "access_token_lifetime": 300 }),
                [json!(60), json!(120), json!(180), json!(240)],
            ),
            (
                json!({ SSO_MAX: null }),
                [json!(60), json!(null), json!(180), json!(240)],
            ),
        ] {
            let realm = put_realm_settings(app, &server, body.clone()).await;
            assert_eq!(realm.status_code(), 200, "{}", realm.text());
            let patched = patch_client(app, &server, &client, body.clone()).await;
            assert_eq!(patched.status_code(), 200, "{}", patched.text());

            let columns = "sso_session_idle_timeout_secs, sso_session_max_lifespan_secs, \
                           offline_session_idle_timeout_secs, offline_session_max_lifespan_secs";
            for (table, key, id) in [
                ("realm_settings", "realm_id", app.realm_id),
                ("clients", "id", client.id),
            ] {
                let row: (Option<i32>, Option<i32>, Option<i32>, Option<i32>) = sqlx::query_as(
                    sqlx::AssertSqlSafe(format!("SELECT {columns} FROM {table} WHERE {key} = $1")),
                )
                .bind(id)
                .fetch_one(&app.pool)
                .await
                .expect("read the lifetimes");
                assert_eq!(
                    [json!(row.0), json!(row.1), json!(row.2), json!(row.3)],
                    expected,
                    "{table} after {body}"
                );
            }

            let token = app.admin_token(&server).await;
            let shown: Value = granted(
                server
                    .get(&app.path(&format!("/clients/{}", client.id)))
                    .authorization_bearer(&token)
                    .await,
            );
            for (field, value) in FIELDS.iter().zip(&expected) {
                assert_eq!(&shown["data"][field], value, "{field} in {shown}");
            }
        }
        bound_realm(app, &server, &[]).await;
    });
}

/// Sign in to `first`, then resume the SSO session into `second`: the cookie,
/// and the tokens of each. They share one session.
async fn shared_login(
    app: &TestApp,
    server: &TestServer,
    user: &SeededUser,
    first: &SeededClient,
    second: &SeededClient,
) -> (String, Value, Value) {
    let login = browser_login(app, server, first, user, "openid").await;
    let first_tokens = granted(exchange_code(server, app, first, &login.code, &[]).await);
    let code = resume(app, server, second, &login.sso)
        .await
        .expect("the second client resumes the session");
    let second_tokens = granted(exchange_code(server, app, second, &code, &[]).await);
    assert_eq!(sid(&first_tokens), sid(&second_tokens));

    (login.sso, first_tokens, second_tokens)
}

#[test]
#[ignore = "requires PostgreSQL"]
fn a_client_with_a_shorter_idle_timeout_is_refused_without_ending_the_shared_session() {
    let _serial = serial();
    for app in both_formats() {
        rt().block_on(async {
            let server = app.server();
            bound_realm(app, &server, &[]).await;
            let long = client(app).await;
            let short = client(app).await;
            bound_client(app, &server, &long, &[(SSO_IDLE, 3_600)]).await;
            bound_client(app, &server, &short, &[(SSO_IDLE, 600)]).await;
            let user = app.user(&server, PASSWORD).await;

            let (sso, long_tokens, short_tokens) =
                shared_login(app, &server, &user, &long, &short).await;
            let id = sid(&long_tokens);
            live_session(app, id).await.assert_ends_in(3_600);

            elapse(app, id, 300).await;
            let short_tokens = granted(refresh_with(app, &server, &short, &short_tokens).await);
            assert!(resume(app, &server, &short, &sso).await.is_some());
            live_session(app, id).await.assert_ends_in(3_300);

            elapse(app, id, 700).await;
            let before = live_session(app, id).await;
            assert_invalid_grant(&refresh_with(app, &server, &short, &short_tokens).await);
            assert_eq!(resume(app, &server, &short, &sso).await, None);
            assert_eq!(live_session(app, id).await, before, "nothing moved");

            let long_tokens = granted(refresh_with(app, &server, &long, &long_tokens).await);
            assert_eq!(sid(&long_tokens), id);
            assert!(resume(app, &server, &long, &sso).await.is_some());
            live_session(app, id).await.assert_ends_in(3_600);
        });
    }
}

#[test]
#[ignore = "requires PostgreSQL"]
fn signing_in_again_to_a_shorter_client_leaves_the_shared_session_as_long() {
    let _serial = serial();
    rt().block_on(async {
        let app = app();
        let server = app.server();
        bound_realm(app, &server, &[]).await;
        let long = client(app).await;
        let short = client(app).await;
        bound_client(app, &server, &long, &[(SSO_IDLE, 3_600)]).await;
        bound_client(app, &server, &short, &[(SSO_IDLE, 600)]).await;
        let user = app.user(&server, PASSWORD).await;
        let (sso, long_tokens, _) = shared_login(app, &server, &user, &long, &short).await;
        let id = sid(&long_tokens);
        elapse(app, id, 700).await;

        let authorized = server
            .get(&app.oidc("auth"))
            .add_query_param("response_type", "code")
            .add_query_param("client_id", &short.client_id)
            .add_query_param("redirect_uri", CALLBACK)
            .add_query_param("scope", "openid")
            .add_header("Cookie", sso_header(&sso))
            .await;
        let login = server
            .post(&app.path("/login-actions/authenticate"))
            .add_cookie(authorized.cookie("FERRISKEY_SESSION"))
            .add_query_param("client_id", &short.client_id)
            .json(&json!({ "username": user.username, "password": user.password }))
            .await;
        assert_eq!(login.status_code(), 200, "{}", login.text());

        let sessions = sessions_of(app, &user).await;
        assert_eq!(sessions.len(), 1, "the login reuses the session");
        assert_eq!(sessions[0].id, id);
        sessions[0].assert_ends_in(2_900);
        let code = query_param(&redirect_of(&login), "code").expect("authorization code");
        let short_tokens = granted(exchange_code(&server, app, &short, &code, &[]).await);
        granted(refresh_with(app, &server, &short, &short_tokens).await);
        granted(refresh_with(app, &server, &long, &long_tokens).await);
    });
}

#[test]
#[ignore = "requires PostgreSQL"]
fn each_client_of_a_shared_session_keeps_to_its_own_maximum_lifespan() {
    let _serial = serial();
    for app in both_formats() {
        rt().block_on(async {
            let server = app.server();
            bound_realm(app, &server, &[(SSO_MAX, 3_600)]).await;
            let plain = client(app).await;
            let short = client(app).await;
            let long = client(app).await;
            bound_client(app, &server, &short, &[(SSO_MAX, 900)]).await;
            bound_client(app, &server, &long, &[(SSO_MAX, 7_200)]).await;
            let user = app.user(&server, PASSWORD).await;

            let (sso, plain_tokens, short_tokens) =
                shared_login(app, &server, &user, &plain, &short).await;
            let id = sid(&plain_tokens);
            live_session(app, id).await.assert_ends_in(3_600);
            elapse(app, id, 1_000).await;
            assert_invalid_grant(&refresh_with(app, &server, &short, &short_tokens).await);
            assert_eq!(resume(app, &server, &short, &sso).await, None);
            granted(refresh_with(app, &server, &plain, &plain_tokens).await);
            live_session(app, id).await.assert_ends_in(2_600);

            let (sso, long_tokens, plain_tokens) =
                shared_login(app, &server, &user, &long, &plain).await;
            let id = sid(&long_tokens);
            live_session(app, id).await.assert_ends_in(7_200);
            let plain_tokens = granted(refresh_with(app, &server, &plain, &plain_tokens).await);
            live_session(app, id).await.assert_ends_in(7_200);
            elapse(app, id, 3_700).await;
            assert_invalid_grant(&refresh_with(app, &server, &plain, &plain_tokens).await);
            assert_eq!(resume(app, &server, &plain, &sso).await, None);
            granted(refresh_with(app, &server, &long, &long_tokens).await);
            live_session(app, id).await.assert_ends_in(3_500);
        });
    }
}

#[test]
#[ignore = "requires PostgreSQL"]
fn refreshes_at_the_same_time_leave_a_shared_session_its_latest_expiry() {
    let _serial = serial();
    for app in both_formats() {
        rt().block_on(async {
            let server = app.server();
            bound_realm(app, &server, &[]).await;
            let long = client(app).await;
            let short = client(app).await;
            bound_client(app, &server, &long, &[(SSO_IDLE, 3_600)]).await;
            bound_client(app, &server, &short, &[(SSO_IDLE, 600)]).await;
            let user = app.user(&server, PASSWORD).await;
            let (_, mut long_tokens, mut short_tokens) =
                shared_login(app, &server, &user, &long, &short).await;
            let id = sid(&long_tokens);

            for _ in 0..10 {
                elapse(app, id, 500).await;
                let (from_long, from_short) = tokio::join!(
                    refresh_with(app, &server, &long, &long_tokens),
                    refresh_with(app, &server, &short, &short_tokens),
                );
                long_tokens = granted(from_long);
                short_tokens = granted(from_short);
                live_session(app, id).await.assert_ends_in(3_600);
            }
        });
    }
}

#[test]
#[ignore = "requires PostgreSQL"]
fn a_logout_naming_an_offline_session_ends_the_browser_session_only() {
    let _serial = serial();
    for app in both_formats() {
        rt().block_on(async {
            let server = app.server();
            bound_realm(app, &server, &[]).await;
            let client = client(app).await;
            let user = app.user(&server, PASSWORD).await;
            let bystander = app.user(&server, PASSWORD).await;
            let login = browser_login(app, &server, &client, &user, "openid offline_access").await;
            let other = browser_login(app, &server, &client, &bystander, "openid").await;
            let tokens = granted(exchange_code(&server, app, &client, &login.code, &[]).await);
            let id_token = tokens["id_token"].as_str().expect("id_token").to_string();
            let logout = |sso: Option<String>| {
                let mut request = server
                    .get(&app.oidc("logout"))
                    .add_query_param("id_token_hint", &id_token);
                if let Some(sso) = sso {
                    request = request.add_header("Cookie", sso_header(&sso));
                }
                async move {
                    let response = request.await;
                    assert_eq!(response.status_code(), 204, "{}", response.text());
                }
            };

            // Without a cookie, or with the one of somebody else, nothing ends.
            logout(None).await;
            logout(Some(other.sso.clone())).await;
            assert_eq!(sessions_of(app, &user).await.len(), 2);
            assert!(resume(app, &server, &client, &other.sso).await.is_some());
            assert!(resume(app, &server, &client, &login.sso).await.is_some());
            let tokens = granted(refresh_with(app, &server, &client, &tokens).await);

            logout(Some(login.sso.clone())).await;
            assert_eq!(resume(app, &server, &client, &login.sso).await, None);
            let left = sessions_of(app, &user).await;
            assert_eq!(left.len(), 1, "{left:?}");
            assert_eq!(left[0].id, sid(&tokens));
            assert!(left[0].offline);
            granted(refresh_with(app, &server, &client, &tokens).await);
        });
    }
}

/// Make every write of a session's use fail, or let it through again.
async fn refuse_session_writes(app: &TestApp, id: Uuid, refuse: bool) {
    let statements = if refuse {
        format!(
            "CREATE FUNCTION refuse_session_write() RETURNS trigger LANGUAGE plpgsql AS \
             $$ BEGIN RAISE EXCEPTION 'refused'; END $$; \
             CREATE TRIGGER refuse_session_write BEFORE UPDATE OF last_seen_at ON user_sessions \
             FOR EACH ROW WHEN (OLD.id = '{id}') EXECUTE FUNCTION refuse_session_write()"
        )
    } else {
        "DROP TRIGGER refuse_session_write ON user_sessions; DROP FUNCTION refuse_session_write()"
            .to_string()
    };
    sqlx::raw_sql(sqlx::AssertSqlSafe(statements))
        .execute(&app.pool)
        .await
        .expect("change the trigger");
}

#[test]
#[ignore = "requires PostgreSQL"]
fn a_session_that_cannot_be_slid_fails_the_request() {
    let _serial = serial();
    for app in both_formats() {
        rt().block_on(async {
            let server = app.server();
            bound_realm(app, &server, &[]).await;
            let client = client(app).await;
            let user = app.user(&server, PASSWORD).await;
            let login = browser_login(app, &server, &client, &user, "openid").await;
            let tokens = granted(exchange_code(&server, app, &client, &login.code, &[]).await);
            let id = sid(&tokens);

            refuse_session_writes(app, id, true).await;
            let unbounded = resume(app, &server, &client, &login.sso).await;
            bound_realm(app, &server, &[(SSO_IDLE, 1_800)]).await;
            let resumed = resume(app, &server, &client, &login.sso).await;
            let refreshed = refresh_with(app, &server, &client, &tokens).await;
            refuse_session_writes(app, id, false).await;

            assert!(unbounded.is_some(), "a session that does not slide goes on");
            assert_eq!(resumed, None);
            assert_eq!(refreshed.status_code(), 500, "{}", refreshed.text());
        });
    }
}

#[test]
#[ignore = "requires PostgreSQL"]
fn a_partial_client_update_keeps_the_token_lifetimes_it_leaves_out() {
    let _serial = serial();
    rt().block_on(async {
        let app = app();
        let server = app.server();
        bound_realm(app, &server, &[]).await;
        let client = client(app).await;
        let tokens = [
            "access_token_lifetime",
            "refresh_token_lifetime",
            "id_token_lifetime",
            "temporary_token_lifetime",
        ];

        for (body, expected) in [
            (
                json!({
                    "access_token_lifetime": 60,
                    "refresh_token_lifetime": 7_200,
                    "id_token_lifetime": 120,
                    "temporary_token_lifetime": 180,
                }),
                [json!(60), json!(7_200), json!(120), json!(180)],
            ),
            (
                json!({ SSO_IDLE: 600 }),
                [json!(60), json!(7_200), json!(120), json!(180)],
            ),
            (
                json!({ "refresh_token_lifetime": null }),
                [json!(60), json!(null), json!(120), json!(180)],
            ),
        ] {
            let patched = patch_client(app, &server, &client, body.clone()).await;
            assert_eq!(patched.status_code(), 200, "{}", patched.text());
            let patched: Value = patched.json();
            for (field, value) in tokens.iter().zip(&expected) {
                assert_eq!(&patched["data"][field], value, "{field} after {body}");
            }
        }

        let refused = patch_client(
            app,
            &server,
            &client,
            json!({ "refresh_token_lifetime": 2_147_483_648_i64 }),
        )
        .await;
        assert_eq!(
            refused.status_code(),
            400,
            "{} {}",
            refused.status_code(),
            refused.text()
        );
    });
}
