mod common;

use axum_test::{TestRequest, TestResponse, TestServer};
use common::mtls::{
    CreatedClient, TestCertificate, client_credentials, create_client, create_client_response,
    presenting, self_signed_client,
};
use common::{
    ADMIN_PASSWORD, ADMIN_USERNAME, SeededUser, TRUSTED_PROXY, TestApp, app, decode_unverified,
    mtls_app, mtls_opaque_app, rt,
};
use serde_json::{Value, json};

const PASSWORD: &str = "Bound-Token-Passw0rd!";
const BOUND: &str = "tls_client_certificate_bound_access_tokens";

fn through_the_proxy(app: &TestApp) -> TestServer {
    app.server_reached_from(TRUSTED_PROXY)
}

async fn bound_secret_client(server: &TestServer, app: &TestApp) -> CreatedClient {
    create_client(
        server,
        app,
        json!({ BOUND: true, "direct_access_grants_enabled": true }),
    )
    .await
}

async fn bound_public_client(server: &TestServer, app: &TestApp) -> CreatedClient {
    create_client(
        server,
        app,
        json!({
            BOUND: true,
            "public_client": true,
            "client_type": "public",
            "service_account_enabled": false,
            "direct_access_grants_enabled": true,
        }),
    )
    .await
}

fn password_grant(
    server: &TestServer,
    app: &TestApp,
    client: &CreatedClient,
    user: &SeededUser,
) -> TestRequest {
    let mut form = vec![
        ("grant_type", "password"),
        ("client_id", client.client_id.as_str()),
        ("username", user.username.as_str()),
        ("password", user.password.as_str()),
        ("scope", "openid"),
    ];
    if let Some(secret) = client.secret.as_deref() {
        form.push(("client_secret", secret));
    }
    server.post(&app.oidc("token")).form(&form)
}

fn refresh_grant(
    server: &TestServer,
    app: &TestApp,
    client: &CreatedClient,
    refresh_token: &str,
) -> TestRequest {
    server.post(&app.oidc("token")).form(&[
        ("grant_type", "refresh_token"),
        ("client_id", client.client_id.as_str()),
        ("refresh_token", refresh_token),
    ])
}

async fn stop_binding(server: &TestServer, app: &TestApp, client: &CreatedClient) {
    let token = app.admin_token(server).await;
    let response = server
        .patch(&app.path(&format!("/clients/{}", client.id)))
        .add_header("Authorization", format!("Bearer {token}"))
        .json(&json!({ BOUND: false }))
        .await;

    assert_eq!(response.status_code(), 200, "{}", response.text());
}

fn tokens(response: TestResponse) -> Value {
    assert_eq!(response.status_code(), 200, "{}", response.text());
    response.json()
}

fn bound_thumbprint(access_token: &str) -> Value {
    decode_unverified(access_token)["cnf"]["x5t#S256"].clone()
}

fn error_of(response: &TestResponse) -> Value {
    serde_json::from_str::<Value>(&response.text())
        .map(|body| body["error"].clone())
        .unwrap_or(Value::Null)
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test mtls_bound_tokens_test -- --ignored"]
fn spec_2132_1_a_bound_token_client_gets_tokens_naming_its_certificate() {
    rt().block_on(async {
        let app = mtls_app();
        let server = through_the_proxy(app);
        let user = app.user(&server, PASSWORD).await;

        let certificate = TestCertificate::self_signed();
        let mut by_certificate = self_signed_client(&server, app, &certificate).await;
        let token = app.admin_token(&server).await;
        let enabled = server
            .patch(&app.path(&format!("/clients/{}", by_certificate.id)))
            .add_header("Authorization", format!("Bearer {token}"))
            .json(&json!({ BOUND: true }))
            .await;
        assert_eq!(enabled.status_code(), 200, "{}", enabled.text());
        by_certificate.secret = None;

        let from_credentials = tokens(
            presenting(
                client_credentials(&server, app, &by_certificate.client_id),
                &certificate,
            )
            .await,
        );
        assert_eq!(
            bound_thumbprint(from_credentials["access_token"].as_str().expect("token")),
            certificate.thumbprint()
        );

        let by_secret = bound_secret_client(&server, app).await;
        let other = TestCertificate::self_signed();
        let from_password =
            tokens(presenting(password_grant(&server, app, &by_secret, &user), &other).await);
        assert_eq!(
            bound_thumbprint(from_password["access_token"].as_str().expect("token")),
            other.thumbprint()
        );

        let refreshed = tokens(
            presenting(
                server.post(&app.oidc("token")).form(&[
                    ("grant_type", "refresh_token"),
                    ("client_id", by_secret.client_id.as_str()),
                    (
                        "client_secret",
                        by_secret.secret.as_deref().expect("client secret"),
                    ),
                    (
                        "refresh_token",
                        from_password["refresh_token"].as_str().expect("refresh"),
                    ),
                ]),
                &certificate,
            )
            .await,
        );
        assert_eq!(
            bound_thumbprint(refreshed["access_token"].as_str().expect("token")),
            certificate.thumbprint()
        );

        let unbound = create_client(&server, app, json!({})).await;
        let plain = tokens(
            presenting(
                server.post(&app.oidc("token")).form(&[
                    ("grant_type", "client_credentials"),
                    ("client_id", unbound.client_id.as_str()),
                    (
                        "client_secret",
                        unbound.secret.as_deref().expect("client secret"),
                    ),
                ]),
                &certificate,
            )
            .await,
        );
        assert_eq!(
            decode_unverified(plain["access_token"].as_str().expect("token")).get("cnf"),
            None
        );
    });
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test mtls_bound_tokens_test -- --ignored"]
fn spec_2132_2_a_bound_token_client_without_a_certificate_is_refused() {
    rt().block_on(async {
        let app = mtls_app();
        let server = through_the_proxy(app);
        let user = app.user(&server, PASSWORD).await;
        let client = bound_secret_client(&server, app).await;

        let response = password_grant(&server, app, &client, &user).await;

        assert_eq!(response.status_code(), 400, "{}", response.text());
        assert_eq!(error_of(&response), "invalid_request");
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
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test mtls_bound_tokens_test -- --ignored"]
fn a_bound_token_client_refused_for_its_missing_certificate_leaves_a_failed_flow() {
    rt().block_on(async {
        let app = mtls_app();
        sqlx::query("UPDATE realm_settings SET compass_enabled = true WHERE realm_id = $1")
            .bind(app.realm_id)
            .execute(&app.pool)
            .await
            .expect("enable compass");
        let server = through_the_proxy(app);
        let user = app.user(&server, PASSWORD).await;
        let client = bound_secret_client(&server, app).await;

        let response = password_grant(&server, app, &client, &user).await;
        assert_eq!(response.status_code(), 400, "{}", response.text());

        let mut flows = Vec::new();
        for _ in 0..40 {
            flows = traced_flows(app, &client).await;
            if !flows.is_empty() && flows.iter().all(|status| status != "pending") {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        }
        assert_eq!(flows.len(), 1, "the refused grant leaves one flow");
        assert!(flows[0].eq_ignore_ascii_case("failure"), "{flows:?}");
    });
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test mtls_bound_tokens_test -- --ignored"]
fn spec_2132_3_introspection_returns_the_confirmation() {
    rt().block_on(async {
        let app = mtls_app();
        let server = through_the_proxy(app);
        let user = app.user(&server, PASSWORD).await;
        let client = bound_secret_client(&server, app).await;
        let certificate = TestCertificate::self_signed();
        let issued =
            tokens(presenting(password_grant(&server, app, &client, &user), &certificate).await);

        let introspected = server
            .post(&app.oidc("token/introspect"))
            .form(&[
                ("client_id", client.client_id.as_str()),
                (
                    "client_secret",
                    client.secret.as_deref().expect("client secret"),
                ),
                ("token", issued["access_token"].as_str().expect("token")),
            ])
            .await;

        assert_eq!(introspected.status_code(), 200, "{}", introspected.text());
        let body = introspected.json::<Value>();
        assert_eq!(body["active"], true, "{body}");
        assert_eq!(body["cnf"]["x5t#S256"], certificate.thumbprint(), "{body}");
    });
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test mtls_bound_tokens_test -- --ignored"]
fn spec_2132_4_a_bound_token_is_refused_without_its_certificate() {
    rt().block_on(async {
        let app = mtls_app();
        let server = through_the_proxy(app);
        let user = app.user(&server, PASSWORD).await;
        let client = bound_secret_client(&server, app).await;
        let certificate = TestCertificate::self_signed();
        let other = TestCertificate::self_signed();
        let issued =
            tokens(presenting(password_grant(&server, app, &client, &user), &certificate).await);
        let access_token = issued["access_token"].as_str().expect("token");
        let userinfo = || {
            server
                .get(&app.oidc("userinfo"))
                .add_header("Authorization", format!("Bearer {access_token}"))
        };

        let with_its_certificate = presenting(userinfo(), &certificate).await;
        let without = userinfo().await;
        let with_another = presenting(userinfo(), &other).await;

        assert_eq!(
            with_its_certificate.status_code(),
            200,
            "{}",
            with_its_certificate.text()
        );
        assert_eq!(without.status_code(), 401, "{}", without.text());
        assert_eq!(with_another.status_code(), 401, "{}", with_another.text());
    });
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test mtls_bound_tokens_test -- --ignored"]
fn spec_2132_4_a_bound_token_is_refused_by_the_admin_api_without_its_certificate() {
    rt().block_on(async {
        let app = mtls_app();
        let server = through_the_proxy(app);
        let client = bound_secret_client(&server, app).await;
        let certificate = TestCertificate::self_signed();
        let other = TestCertificate::self_signed();
        let administrator = SeededUser {
            id: String::new(),
            username: ADMIN_USERNAME.to_string(),
            password: ADMIN_PASSWORD.to_string(),
        };
        let issued = tokens(
            presenting(
                password_grant(&server, app, &client, &administrator),
                &certificate,
            )
            .await,
        );
        let access_token = issued["access_token"].as_str().expect("token");
        let list_clients = || {
            server
                .get(&app.path("/clients"))
                .add_header("Authorization", format!("Bearer {access_token}"))
        };

        let with_its_certificate = presenting(list_clients(), &certificate).await;
        let without = list_clients().await;
        let with_another = presenting(list_clients(), &other).await;

        assert_eq!(
            with_its_certificate.status_code(),
            200,
            "{}",
            with_its_certificate.text()
        );
        assert_eq!(without.status_code(), 401, "{}", without.text());
        assert_eq!(with_another.status_code(), 401, "{}", with_another.text());
    });
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test mtls_bound_tokens_test -- --ignored"]
fn spec_2132_5_a_public_client_refreshes_only_with_the_certificate_of_its_refresh_token() {
    rt().block_on(async {
        let app = mtls_app();
        let server = through_the_proxy(app);
        let user = app.user(&server, PASSWORD).await;
        let client = bound_public_client(&server, app).await;
        let certificate = TestCertificate::self_signed();
        let other = TestCertificate::self_signed();
        let issued =
            tokens(presenting(password_grant(&server, app, &client, &user), &certificate).await);
        let refresh_token = issued["refresh_token"].as_str().expect("refresh token");

        let with_another =
            presenting(refresh_grant(&server, app, &client, refresh_token), &other).await;
        let without = refresh_grant(&server, app, &client, refresh_token).await;

        assert!(
            with_another.status_code().is_client_error(),
            "{} {}",
            with_another.status_code(),
            with_another.text()
        );
        assert!(
            without.status_code().is_client_error(),
            "{} {}",
            without.status_code(),
            without.text()
        );

        let refreshed = tokens(
            presenting(
                refresh_grant(&server, app, &client, refresh_token),
                &certificate,
            )
            .await,
        );
        assert_eq!(
            bound_thumbprint(refreshed["access_token"].as_str().expect("token")),
            certificate.thumbprint()
        );

        let again_with_another = presenting(
            refresh_grant(
                &server,
                app,
                &client,
                refreshed["refresh_token"].as_str().expect("refresh token"),
            ),
            &other,
        )
        .await;
        assert!(
            again_with_another.status_code().is_client_error(),
            "{} {}",
            again_with_another.status_code(),
            again_with_another.text()
        );
    });
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test mtls_bound_tokens_test -- --ignored"]
fn a_refresh_token_stays_bound_once_its_client_stops_binding_tokens() {
    rt().block_on(async {
        for app in [mtls_app(), mtls_opaque_app()] {
            let server = through_the_proxy(app);
            let user = app.user(&server, PASSWORD).await;
            let client = bound_public_client(&server, app).await;
            let certificate = TestCertificate::self_signed();
            let other = TestCertificate::self_signed();
            let issued = tokens(
                presenting(password_grant(&server, app, &client, &user), &certificate).await,
            );
            let refresh_token = issued["refresh_token"].as_str().expect("refresh token");
            stop_binding(&server, app, &client).await;

            let without = refresh_grant(&server, app, &client, refresh_token).await;
            let with_another =
                presenting(refresh_grant(&server, app, &client, refresh_token), &other).await;

            assert_eq!(error_of(&without), "invalid_grant", "{}", without.text());
            assert_eq!(
                error_of(&with_another),
                "invalid_grant",
                "{}",
                with_another.text()
            );

            let refreshed = tokens(
                presenting(
                    refresh_grant(&server, app, &client, refresh_token),
                    &certificate,
                )
                .await,
            );
            assert_eq!(
                bound_thumbprint(refreshed["access_token"].as_str().expect("token")),
                Value::Null
            );
        }
    });
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test mtls_bound_tokens_test -- --ignored"]
fn spec_2132_6_metadata_and_the_client_api_follow_certificate_handling() {
    rt().block_on(async {
        for (app, enabled) in [(mtls_app(), true), (app(), false)] {
            let metadata = app
                .server()
                .get(&format!(
                    "/realms/{}/.well-known/openid-configuration",
                    app.realm
                ))
                .await
                .json::<Value>();

            assert_eq!(
                metadata.get(BOUND),
                enabled.then_some(&Value::Bool(true)),
                "{metadata}"
            );
        }

        let off = app();
        let (_, refused) = create_client_response(&off.server(), off, json!({ BOUND: true })).await;
        assert_eq!(refused.status_code(), 422, "{}", refused.text());
        assert!(
            refused.text().contains("client_certificates_disabled"),
            "{}",
            refused.text()
        );
    });
}
