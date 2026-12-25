mod common;

use std::sync::{Mutex, MutexGuard, PoisonError};

use axum_test::{TestResponse, TestServer};
use common::mtls::{
    CreatedClient, TestCertificate, client_credentials, create_client, create_client_response,
    presenting, self_signed_client,
};
use common::{TRUSTED_PROXY, TestApp, app, decode_unverified, mtls_app, rt};
use serde_json::{Value, json};
use uuid::Uuid;

const AUTHENTICATION: &str = "require_client_certificate_authentication";
const BOUND_TOKENS: &str = "require_certificate_bound_access_tokens";
const BOUND: &str = "tls_client_certificate_bound_access_tokens";
const PASSWORD: &str = "Realm-Rules-Passw0rd!";
const CALLBACK: &str = "https://app.example/callback";
const PKCE_CHALLENGE: &str = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";

static REALM_SETTINGS: Mutex<()> = Mutex::new(());

fn one_test_at_a_time() -> MutexGuard<'static, ()> {
    REALM_SETTINGS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

const FIELDS: [&str; 2] = [AUTHENTICATION, BOUND_TOKENS];

async fn update(app: &TestApp, server: &TestServer, admin: &str, body: Value) -> TestResponse {
    server
        .put(&app.path("/settings"))
        .authorization_bearer(admin)
        .json(&body)
        .await
}

async fn read(app: &TestApp, server: &TestServer, admin: &str) -> Value {
    let response = server.get(&app.path("")).authorization_bearer(admin).await;
    assert_eq!(response.status_code(), 200, "{}", response.text());
    response.json::<Value>()["settings"].clone()
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test mtls_realm_rules_test -- --ignored"]
fn settings_default_to_false_and_toggle_independently() {
    let _settings = one_test_at_a_time();
    rt().block_on(async {
        let app = mtls_app();
        let server = app.server();
        let admin = app.admin_token(&server).await;

        let initial = read(app, &server, &admin).await;
        for field in FIELDS {
            assert_eq!(initial[field], false, "{field}");
        }

        for field in FIELDS {
            let other = FIELDS.iter().find(|name| **name != field).expect("other");

            let on = update(app, &server, &admin, json!({ field: true })).await;
            assert_eq!(on.status_code(), 200, "{}", on.text());
            let settings = read(app, &server, &admin).await;
            assert_eq!(settings[field], true, "{field}");
            assert_eq!(settings[*other], false, "{other}");

            let off = update(app, &server, &admin, json!({ field: false })).await;
            assert_eq!(off.status_code(), 200, "{}", off.text());
            let settings = read(app, &server, &admin).await;
            assert_eq!(settings[field], false, "{field}");
        }
    });
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test mtls_realm_rules_test -- --ignored"]
fn settings_refuse_a_rule_while_certificate_handling_is_off() {
    let _settings = one_test_at_a_time();
    rt().block_on(async {
        let app = app();
        let server = app.server();
        let admin = app.admin_token(&server).await;

        for field in FIELDS {
            let refused = update(app, &server, &admin, json!({ field: true })).await;
            assert_eq!(refused.status_code(), 422, "{field}: {}", refused.text());
            assert!(
                refused.text().contains("client_certificates_disabled"),
                "{field}: {}",
                refused.text()
            );

            let accepted = update(app, &server, &admin, json!({ field: false })).await;
            assert_eq!(accepted.status_code(), 200, "{field}: {}", accepted.text());
        }

        let settings = read(app, &server, &admin).await;
        for field in FIELDS {
            assert_eq!(settings[field], false, "{field}");
        }
    });
}

async fn with_rules(app: &TestApp, server: &TestServer, rules: Value) {
    let admin = app.admin_token(server).await;
    let mut body = json!({ AUTHENTICATION: false, BOUND_TOKENS: false });
    body.as_object_mut()
        .expect("object")
        .extend(rules.as_object().expect("object").clone());

    let response = update(app, server, &admin, body).await;

    assert_eq!(response.status_code(), 200, "{}", response.text());
}

fn secret_credentials(
    server: &TestServer,
    app: &TestApp,
    client: &CreatedClient,
) -> axum_test::TestRequest {
    server.post(&app.oidc("token")).form(&[
        ("grant_type", "client_credentials"),
        ("client_id", client.client_id.as_str()),
        (
            "client_secret",
            client.secret.as_deref().expect("client secret"),
        ),
    ])
}

fn error_of(response: &TestResponse) -> Value {
    serde_json::from_str::<Value>(&response.text())
        .map(|body| body["error"].clone())
        .unwrap_or(Value::Null)
}

async fn patch_client(
    app: &TestApp,
    server: &TestServer,
    client: &CreatedClient,
    body: Value,
) -> TestResponse {
    let admin = app.admin_token(server).await;
    server
        .patch(&app.path(&format!("/clients/{}", client.id)))
        .authorization_bearer(&admin)
        .json(&body)
        .await
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test mtls_realm_rules_test -- --ignored"]
fn spec_2133_1_a_realm_can_require_certificate_authentication() {
    let _settings = one_test_at_a_time();
    rt().block_on(async {
        let app = mtls_app();
        let server = app.server_reached_from(TRUSTED_PROXY);
        let certificate = TestCertificate::self_signed();
        let by_secret = create_client(&server, app, json!({})).await;
        let by_certificate = self_signed_client(&server, app, &certificate).await;
        let by_assertion = create_client(
            &server,
            app,
            json!({
                "token_endpoint_auth_method": "private_key_jwt",
                "jwks": certificate.key_set(),
            }),
        )
        .await;

        with_rules(app, &server, json!({ AUTHENTICATION: true })).await;

        let (_, created_naming_a_secret) = create_client_response(
            &server,
            app,
            json!({ "token_endpoint_auth_method": "client_secret_basic" }),
        )
        .await;
        let created_without_a_method = create_client(&server, app, json!({})).await;
        let created_for_saml = create_client(
            &server,
            app,
            json!({ "protocol": "saml", "token_endpoint_auth_method": "client_secret_basic" }),
        )
        .await;
        let not_yet_in_line = secret_credentials(&server, app, &created_without_a_method).await;
        let keys_replaced = patch_client(
            app,
            &server,
            &by_assertion,
            json!({
                "token_endpoint_auth_method": "private_key_jwt",
                "jwks": TestCertificate::self_signed().key_set(),
            }),
        )
        .await;
        let downgraded = patch_client(
            app,
            &server,
            &by_certificate,
            json!({ "token_endpoint_auth_method": "client_secret_basic" }),
        )
        .await;
        let renamed = patch_client(app, &server, &by_secret, json!({ "name": "renamed" })).await;
        let at_the_token_endpoint = secret_credentials(&server, app, &by_secret).await;
        let with_a_certificate = presenting(
            client_credentials(&server, app, &by_certificate.client_id),
            &certificate,
        )
        .await;
        let compliant = self_signed_client(&server, app, &TestCertificate::self_signed()).await;

        with_rules(app, &server, json!({})).await;
        let once_lifted = secret_credentials(&server, app, &by_secret).await;

        assert_eq!(
            created_naming_a_secret.status_code(),
            400,
            "{}",
            created_naming_a_secret.text()
        );
        assert!(!created_for_saml.client_id.is_empty());
        assert_eq!(
            not_yet_in_line.status_code(),
            400,
            "{}",
            not_yet_in_line.text()
        );
        assert_eq!(error_of(&not_yet_in_line), "unauthorized_client");
        assert_eq!(keys_replaced.status_code(), 200, "{}", keys_replaced.text());
        assert_eq!(downgraded.status_code(), 400, "{}", downgraded.text());
        assert_eq!(renamed.status_code(), 200, "{}", renamed.text());
        assert_eq!(
            at_the_token_endpoint.status_code(),
            400,
            "{}",
            at_the_token_endpoint.text()
        );
        assert_eq!(error_of(&at_the_token_endpoint), "unauthorized_client");
        assert_eq!(
            with_a_certificate.status_code(),
            200,
            "{}",
            with_a_certificate.text()
        );
        assert!(!compliant.client_id.is_empty());
        assert_eq!(once_lifted.status_code(), 200, "{}", once_lifted.text());
    });
}

async fn traced_flows(app: &TestApp, client: &CreatedClient) -> Vec<String> {
    sqlx::query_scalar("SELECT status::text FROM compass_flows WHERE client_id = $1")
        .bind(&client.client_id)
        .fetch_all(&app.pool)
        .await
        .expect("read compass flows")
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test mtls_realm_rules_test -- --ignored"]
fn a_client_credentials_grant_refused_by_a_rule_leaves_a_failed_flow() {
    let _settings = one_test_at_a_time();
    rt().block_on(async {
        let app = mtls_app();
        sqlx::query("UPDATE realm_settings SET compass_enabled = true WHERE realm_id = $1")
            .bind(app.realm_id)
            .execute(&app.pool)
            .await
            .expect("enable compass");
        let server = app.server_reached_from(TRUSTED_PROXY);
        let by_secret = create_client(&server, app, json!({})).await;

        with_rules(app, &server, json!({ AUTHENTICATION: true })).await;
        let refused = secret_credentials(&server, app, &by_secret).await;
        with_rules(app, &server, json!({})).await;
        assert_eq!(error_of(&refused), "unauthorized_client");

        let mut flows = Vec::new();
        for _ in 0..40 {
            flows = traced_flows(app, &by_secret).await;
            if !flows.is_empty() && flows.iter().all(|status| status != "pending") {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        }
        assert_eq!(flows.len(), 1, "the refused grant leaves one flow");
        assert!(flows[0].eq_ignore_ascii_case("failure"), "{flows:?}");
    });
}

async fn failed_steps(app: &TestApp, client: &CreatedClient) -> Vec<(String, Option<String>)> {
    sqlx::query_as(
        "SELECT s.error_code, s.error_message FROM compass_flow_steps s \
         JOIN compass_flows f ON f.id = s.flow_id \
         WHERE f.client_id = $1 AND s.status = 'failure'",
    )
    .bind(&client.client_id)
    .fetch_all(&app.pool)
    .await
    .expect("read compass steps")
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test mtls_realm_rules_test -- --ignored"]
fn a_grant_refused_for_unbound_tokens_keeps_its_failed_step() {
    let _settings = one_test_at_a_time();
    rt().block_on(async {
        let app = mtls_app();
        sqlx::query("UPDATE realm_settings SET compass_enabled = true WHERE realm_id = $1")
            .bind(app.realm_id)
            .execute(&app.pool)
            .await
            .expect("enable compass");
        let server = app.server_reached_from(TRUSTED_PROXY);
        let unbound = create_client(&server, app, json!({})).await;

        with_rules(app, &server, json!({ BOUND_TOKENS: true })).await;
        let refused = secret_credentials(&server, app, &unbound).await;
        with_rules(app, &server, json!({})).await;
        assert_eq!(error_of(&refused), "unauthorized_client");

        let mut steps = Vec::new();
        for _ in 0..40 {
            steps = failed_steps(app, &unbound).await;
            if !steps.is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        }
        assert_eq!(steps.len(), 1, "the refused grant keeps its failed step");
        let (code, message) = &steps[0];
        assert_eq!(code, "unauthorized_client");
        assert!(
            message
                .as_deref()
                .is_some_and(|message| message.contains("certificate-bound access tokens")),
            "{message:?}"
        );
    });
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test mtls_realm_rules_test -- --ignored"]
fn spec_2133_2_a_realm_can_require_certificate_bound_tokens() {
    let _settings = one_test_at_a_time();
    rt().block_on(async {
        let app = mtls_app();
        let server = app.server_reached_from(TRUSTED_PROXY);
        let certificate = TestCertificate::self_signed();
        let unbound = create_client(&server, app, json!({})).await;
        let bound = create_client(&server, app, json!({ BOUND: true })).await;

        with_rules(app, &server, json!({ BOUND_TOKENS: true })).await;

        let created_unbound = create_client(&server, app, json!({})).await;
        let not_yet_in_line = presenting(
            secret_credentials(&server, app, &created_unbound),
            &certificate,
        )
        .await;
        let left_unbound = patch_client(
            app,
            &server,
            &unbound,
            json!({ BOUND: false, "name": "still unbound" }),
        )
        .await;
        let loosened = patch_client(app, &server, &bound, json!({ BOUND: false })).await;
        let at_the_token_endpoint =
            presenting(secret_credentials(&server, app, &unbound), &certificate).await;
        let with_bound_tokens =
            presenting(secret_credentials(&server, app, &bound), &certificate).await;
        let compliant = create_client(&server, app, json!({ BOUND: true })).await;

        with_rules(app, &server, json!({})).await;

        assert_eq!(
            not_yet_in_line.status_code(),
            400,
            "{}",
            not_yet_in_line.text()
        );
        assert_eq!(error_of(&not_yet_in_line), "unauthorized_client");
        assert_eq!(left_unbound.status_code(), 200, "{}", left_unbound.text());
        assert_eq!(loosened.status_code(), 400, "{}", loosened.text());
        assert_eq!(
            at_the_token_endpoint.status_code(),
            400,
            "{}",
            at_the_token_endpoint.text()
        );
        assert_eq!(error_of(&at_the_token_endpoint), "unauthorized_client");
        assert_eq!(
            with_bound_tokens.status_code(),
            200,
            "{}",
            with_bound_tokens.text()
        );
        assert_eq!(
            decode_unverified(
                with_bound_tokens.json::<Value>()["access_token"]
                    .as_str()
                    .expect("token")
            )["cnf"]["x5t#S256"],
            certificate.thumbprint()
        );
        assert!(!compliant.client_id.is_empty());
    });
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test mtls_realm_rules_test -- --ignored"]
fn spec_2133_3_public_clients_are_not_affected_by_the_rules() {
    let _settings = one_test_at_a_time();
    rt().block_on(async {
        let app = mtls_app();
        let server = app.server_reached_from(TRUSTED_PROXY);
        let user = app.user(&server, PASSWORD).await;

        with_rules(
            app,
            &server,
            json!({ AUTHENTICATION: true, BOUND_TOKENS: true }),
        )
        .await;

        let (client_id, created) = create_client_response(
            &server,
            app,
            json!({
                "public_client": true,
                "client_type": "public",
                "service_account_enabled": false,
                "direct_access_grants_enabled": true,
            }),
        )
        .await;
        let signed_in = server
            .post(&app.oidc("token"))
            .form(&[
                ("grant_type", "password"),
                ("client_id", client_id.as_str()),
                ("username", user.username.as_str()),
                ("password", user.password.as_str()),
                ("scope", "openid"),
            ])
            .await;

        with_rules(app, &server, json!({})).await;

        assert_eq!(created.status_code(), 201, "{}", created.text());
        assert_eq!(signed_in.status_code(), 200, "{}", signed_in.text());
    });
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test mtls_realm_rules_test -- --ignored"]
fn the_rules_reach_dynamic_registration_and_every_grant() {
    let _settings = one_test_at_a_time();
    rt().block_on(async {
        let app = mtls_app();
        let server = app.server_reached_from(TRUSTED_PROXY);
        let admin = app.admin_token(&server).await;
        let user = app.user(&server, PASSWORD).await;
        let by_secret = create_client(
            &server,
            app,
            json!({ "token_exchange_enabled": true, "direct_access_grants_enabled": true }),
        )
        .await;
        let secret = by_secret.secret.as_deref().expect("client secret");
        let signed_in = server
            .post(&app.oidc("token"))
            .form(&[
                ("grant_type", "password"),
                ("client_id", by_secret.client_id.as_str()),
                ("client_secret", secret),
                ("username", user.username.as_str()),
                ("password", user.password.as_str()),
                ("scope", "openid"),
            ])
            .await;
        assert_eq!(signed_in.status_code(), 200, "{}", signed_in.text());
        let subject_token = signed_in.json::<Value>()["access_token"]
            .as_str()
            .expect("access token")
            .to_string();
        let exchange = || {
            server.post(&app.oidc("token")).form(&[
                (
                    "grant_type",
                    "urn:ietf:params:oauth:grant-type:token-exchange",
                ),
                ("subject_token", subject_token.as_str()),
                (
                    "subject_token_type",
                    "urn:ietf:params:oauth:token-type:access_token",
                ),
                ("client_id", by_secret.client_id.as_str()),
                ("client_secret", secret),
            ])
        };
        let register = |method: &'static str| {
            server.post(&app.path("/clients/register")).json(&json!({
                "redirect_uris": ["https://app.example/cb"],
                "token_endpoint_auth_method": method,
            }))
        };
        let opened = update(app, &server, &admin, json!({ "dcr_enabled": true })).await;
        assert_eq!(opened.status_code(), 200, "{}", opened.text());
        let exchanged_before = exchange().await;

        with_rules(app, &server, json!({ AUTHENTICATION: true })).await;

        let registered_with_a_secret = register("client_secret_basic").await;
        let registered_public = register("none").await;
        let device_poll = server
            .post(&app.oidc("token"))
            .form(&[
                ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                ("device_code", "01a25da8-e700-73f1-84c0-e62abb12cf08"),
                ("client_id", by_secret.client_id.as_str()),
                ("client_secret", secret),
            ])
            .await;
        let exchanged = exchange().await;

        with_rules(app, &server, json!({})).await;
        let closed = update(app, &server, &admin, json!({ "dcr_enabled": false })).await;
        assert_eq!(closed.status_code(), 200, "{}", closed.text());

        assert_eq!(
            registered_with_a_secret.status_code(),
            400,
            "{}",
            registered_with_a_secret.text()
        );
        assert_eq!(
            error_of(&registered_with_a_secret),
            "invalid_client_metadata"
        );
        assert_eq!(
            registered_public.status_code(),
            201,
            "{}",
            registered_public.text()
        );
        assert_eq!(error_of(&device_poll), "unauthorized_client");
        assert_eq!(
            exchanged_before.status_code(),
            200,
            "{}",
            exchanged_before.text()
        );
        assert_eq!(error_of(&exchanged), "unauthorized_client");
    });
}

async fn answers_outside_the_token_endpoint(
    app: &TestApp,
    server: &TestServer,
    client: &CreatedClient,
    token: &str,
) -> [(&'static str, u16, Value); 4] {
    let credentials = [
        ("client_id", client.client_id.as_str()),
        (
            "client_secret",
            client.secret.as_deref().expect("client secret"),
        ),
    ];
    let send = |path: &str, parameters: &[(&str, &str)]| {
        let form: Vec<(&str, &str)> = credentials.iter().chain(parameters).copied().collect();
        server.post(&app.oidc(path)).form(&form)
    };

    let introspected = send("token/introspect", &[("token", token)]).await;
    let pushed = send(
        "ext/par/request",
        &[
            ("redirect_uri", CALLBACK),
            ("response_type", "code"),
            ("scope", "openid"),
            ("state", "pushed-state"),
            ("code_challenge", PKCE_CHALLENGE),
            ("code_challenge_method", "S256"),
        ],
    )
    .await;
    let device_started = send("auth/device", &[]).await;
    let revoked = send("revoke", &[("token", token)]).await;

    [
        ("introspection", introspected),
        ("pushed authorization", pushed),
        ("device authorization", device_started),
        ("revocation", revoked),
    ]
    .map(|(name, response)| (name, response.status_code().as_u16(), error_of(&response)))
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test mtls_realm_rules_test -- --ignored"]
fn spec_2133_4_the_rules_reach_every_endpoint_a_client_authenticates_at_but_revocation() {
    let _settings = one_test_at_a_time();
    rt().block_on(async {
        let app = mtls_app();
        let server = app.server_reached_from(TRUSTED_PROXY);
        let client = create_client(&server, app, json!({})).await;
        sqlx::query(
            "INSERT INTO redirect_uris (id, client_id, value, enabled) VALUES ($1,$2,$3,true)",
        )
        .bind(Uuid::new_v4())
        .bind(client.id)
        .bind(CALLBACK)
        .execute(&app.pool)
        .await
        .expect("insert redirect uri");
        let signed_in = secret_credentials(&server, app, &client).await;
        assert_eq!(signed_in.status_code(), 200, "{}", signed_in.text());
        let token = signed_in.json::<Value>()["access_token"]
            .as_str()
            .expect("access token")
            .to_string();

        with_rules(app, &server, json!({ AUTHENTICATION: true })).await;
        let by_secret = answers_outside_the_token_endpoint(app, &server, &client, &token).await;
        with_rules(app, &server, json!({ BOUND_TOKENS: true })).await;
        let unbound = answers_outside_the_token_endpoint(app, &server, &client, &token).await;
        with_rules(app, &server, json!({})).await;
        let once_lifted = answers_outside_the_token_endpoint(app, &server, &client, &token).await;

        let refused = json!("unauthorized_client");
        assert_eq!(
            by_secret,
            [
                ("introspection", 400, refused.clone()),
                ("pushed authorization", 400, refused.clone()),
                ("device authorization", 400, refused.clone()),
                ("revocation", 200, Value::Null),
            ]
        );
        assert_eq!(
            unbound,
            [
                ("introspection", 200, Value::Null),
                ("pushed authorization", 400, refused.clone()),
                ("device authorization", 400, refused),
                ("revocation", 200, Value::Null),
            ]
        );
        assert_eq!(
            once_lifted,
            [
                ("introspection", 200, Value::Null),
                ("pushed authorization", 201, Value::Null),
                ("device authorization", 200, Value::Null),
                ("revocation", 200, Value::Null),
            ]
        );
    });
}

async fn recorded_rule_changes(app: &TestApp) -> Vec<Value> {
    sqlx::query_scalar(
        "SELECT details FROM security_events \
         WHERE realm_id = $1 AND event_type = 'realm_config_changed' ORDER BY created_at",
    )
    .bind(app.realm_id)
    .fetch_all(&app.pool)
    .await
    .expect("security events of the realm")
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test mtls_realm_rules_test -- --ignored"]
fn issue_2196_changing_a_rule_records_a_security_event() {
    let _settings = one_test_at_a_time();
    rt().block_on(async {
        let app = mtls_app();
        let server = app.server();
        let admin = app.admin_token(&server).await;
        let already_there = recorded_rule_changes(app).await.len();

        for body in [
            json!({ BOUND_TOKENS: true }),
            json!({ BOUND_TOKENS: true }),
            json!({ "remember_me_enabled": true }),
            json!({ BOUND_TOKENS: false }),
        ] {
            let updated = update(app, &server, &admin, body).await;
            assert_eq!(updated.status_code(), 200, "{}", updated.text());
        }

        let recorded = recorded_rule_changes(app).await.split_off(already_there);
        let rules = |bound: bool| json!({ AUTHENTICATION: false, BOUND_TOKENS: bound });
        assert_eq!(
            recorded,
            [
                json!({ "before": rules(false), "after": rules(true) }),
                json!({ "before": rules(true), "after": rules(false) }),
            ]
        );
    });
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test mtls_realm_rules_test -- --ignored"]
fn issue_2196_simultaneous_changes_of_a_rule_are_all_recorded() {
    let _settings = one_test_at_a_time();
    rt().block_on(async {
        let app = mtls_app();
        let server = app.server();
        let admin = app.admin_token(&server).await;
        let already_there = recorded_rule_changes(app).await.len();

        for _ in 0..10 {
            let (a, b, c, d) = tokio::join!(
                update(app, &server, &admin, json!({ BOUND_TOKENS: true })),
                update(app, &server, &admin, json!({ BOUND_TOKENS: false })),
                update(app, &server, &admin, json!({ BOUND_TOKENS: true })),
                update(app, &server, &admin, json!({ BOUND_TOKENS: false })),
            );
            for response in [a, b, c, d] {
                assert_eq!(response.status_code(), 200, "{}", response.text());
            }
        }
        let left_on = read(app, &server, &admin).await[BOUND_TOKENS] == true;
        let recorded = recorded_rule_changes(app).await.split_off(already_there);
        with_rules(app, &server, json!({ BOUND_TOKENS: false })).await;

        let turned = |on: bool| {
            recorded
                .iter()
                .filter(|change| change["after"][BOUND_TOKENS] == on)
                .count()
        };
        assert_eq!(turned(true), turned(false) + usize::from(left_on));
    });
}
