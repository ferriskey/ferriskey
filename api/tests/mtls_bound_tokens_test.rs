mod common;

use axum_test::{TestRequest, TestResponse, TestServer};
use common::mtls::{
    CreatedClient, TestCertificate, client_credentials, create_client, create_client_response,
    presenting, self_signed_client,
};
use common::{
    ADMIN_PASSWORD, ADMIN_USERNAME, CALLBACK, SeededUser, TRUSTED_PROXY, TestApp, app, authorize,
    decode_unverified, mtls_app, mtls_opaque_app, query_param, rt,
};
use serde_json::{Value, json};
use uuid::Uuid;

const PASSWORD: &str = "Bound-Token-Passw0rd!";
const BOUND: &str = "tls_client_certificate_bound_access_tokens";
const DEVICE_CODE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";
const PKCE_VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
const PKCE_CHALLENGE: &str = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";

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

async fn unbound_public_client(server: &TestServer, app: &TestApp) -> CreatedClient {
    create_client(
        server,
        app,
        json!({
            "public_client": true,
            "client_type": "public",
            "service_account_enabled": false,
            "direct_access_grants_enabled": true,
        }),
    )
    .await
}

async fn set_binding(server: &TestServer, app: &TestApp, client: &CreatedClient, bound: bool) {
    let token = app.admin_token(server).await;
    let response = server
        .patch(&app.path(&format!("/clients/{}", client.id)))
        .add_header("Authorization", format!("Bearer {token}"))
        .json(&json!({ BOUND: bound }))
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

struct SignedIn {
    code: String,
    sso: String,
}

async fn redirecting_to_the_callback(app: &TestApp, client: &CreatedClient) {
    sqlx::query("INSERT INTO redirect_uris (id, client_id, value, enabled) VALUES ($1,$2,$3,true)")
        .bind(Uuid::new_v4())
        .bind(client.id)
        .bind(CALLBACK)
        .execute(&app.pool)
        .await
        .expect("insert redirect uri");
}

async fn sign_in(
    server: &TestServer,
    app: &TestApp,
    client: &CreatedClient,
    user: &SeededUser,
) -> SignedIn {
    let authorized = authorize(
        server,
        app,
        &client.client_id,
        &[
            ("code_challenge", PKCE_CHALLENGE),
            ("code_challenge_method", "S256"),
        ],
    )
    .await;
    assert_eq!(authorized.status_code(), 302, "{}", authorized.text());

    let authenticated = server
        .post(&app.path("/login-actions/authenticate"))
        .add_cookie(authorized.cookie("FERRISKEY_SESSION"))
        .add_query_param("client_id", &client.client_id)
        .json(&json!({ "username": user.username, "password": user.password }))
        .await;
    assert_eq!(authenticated.status_code(), 200, "{}", authenticated.text());
    let redirect = authenticated.json::<Value>()["url"]
        .as_str()
        .expect("redirect url")
        .to_string();

    SignedIn {
        code: query_param(&redirect, "code").expect("authorization code"),
        sso: authenticated.cookie("FERRISKEY_SSO").value().to_string(),
    }
}

fn code_grant(
    server: &TestServer,
    app: &TestApp,
    client: &CreatedClient,
    code: &str,
) -> TestRequest {
    server.post(&app.oidc("token")).form(&[
        ("grant_type", "authorization_code"),
        ("client_id", client.client_id.as_str()),
        ("client_secret", client.secret.as_deref().expect("secret")),
        ("code", code),
        ("code_verifier", PKCE_VERIFIER),
        ("redirect_uri", CALLBACK),
    ])
}

async fn approved_device_code(
    server: &TestServer,
    app: &TestApp,
    client: &CreatedClient,
    sso: &str,
) -> String {
    let started = server
        .post(&app.oidc("auth/device"))
        .form(&[
            ("client_id", client.client_id.as_str()),
            ("client_secret", client.secret.as_deref().expect("secret")),
            ("scope", "openid"),
        ])
        .await;
    assert_eq!(started.status_code(), 200, "{}", started.text());
    let started = started.json::<Value>();

    let approved = server
        .post(&app.path("/device/verify"))
        .add_header("Cookie", format!("FERRISKEY_SSO={sso}"))
        .json(&json!({
            "user_code": started["user_code"],
            "action": "approve",
        }))
        .await;
    assert_eq!(approved.status_code(), 200, "{}", approved.text());

    started["device_code"]
        .as_str()
        .expect("device code")
        .to_string()
}

fn device_grant(
    server: &TestServer,
    app: &TestApp,
    client: &CreatedClient,
    device_code: &str,
) -> TestRequest {
    server.post(&app.oidc("token")).form(&[
        ("grant_type", DEVICE_CODE_GRANT),
        ("client_id", client.client_id.as_str()),
        ("client_secret", client.secret.as_deref().expect("secret")),
        ("device_code", device_code),
    ])
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test mtls_bound_tokens_test -- --ignored"]
fn spec_2132_1_an_authorization_code_gives_tokens_naming_the_certificate() {
    rt().block_on(async {
        let app = mtls_app();
        let server = through_the_proxy(app);
        let user = app.user(&server, PASSWORD).await;
        let client = bound_secret_client(&server, app).await;
        redirecting_to_the_callback(app, &client).await;
        let certificate = TestCertificate::self_signed();

        let refused = sign_in(&server, app, &client, &user).await;
        let without = code_grant(&server, app, &client, &refused.code).await;
        assert_eq!(without.status_code(), 400, "{}", without.text());
        assert_eq!(error_of(&without), "invalid_request");

        let signed_in = sign_in(&server, app, &client, &user).await;
        let issued = tokens(
            presenting(
                code_grant(&server, app, &client, &signed_in.code),
                &certificate,
            )
            .await,
        );

        assert_eq!(
            bound_thumbprint(issued["access_token"].as_str().expect("token")),
            certificate.thumbprint()
        );
    });
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test mtls_bound_tokens_test -- --ignored"]
fn spec_2132_1_a_device_code_gives_tokens_naming_the_certificate() {
    rt().block_on(async {
        let app = mtls_app();
        let server = through_the_proxy(app);
        let user = app.user(&server, PASSWORD).await;
        let client = bound_secret_client(&server, app).await;
        redirecting_to_the_callback(app, &client).await;
        let certificate = TestCertificate::self_signed();
        let signed_in = sign_in(&server, app, &client, &user).await;

        let refused = approved_device_code(&server, app, &client, &signed_in.sso).await;
        let without = device_grant(&server, app, &client, &refused).await;
        assert_eq!(without.status_code(), 400, "{}", without.text());
        assert_eq!(error_of(&without), "invalid_request");

        let device_code = approved_device_code(&server, app, &client, &signed_in.sso).await;
        let issued = tokens(
            presenting(
                device_grant(&server, app, &client, &device_code),
                &certificate,
            )
            .await,
        );

        assert_eq!(
            bound_thumbprint(issued["access_token"].as_str().expect("token")),
            certificate.thumbprint()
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
fn issue_2196_a_refresh_token_issued_before_binding_is_refused_once_tokens_are_bound() {
    rt().block_on(async {
        for app in [mtls_app(), mtls_opaque_app()] {
            let server = through_the_proxy(app);
            let user = app.user(&server, PASSWORD).await;
            let client = unbound_public_client(&server, app).await;
            let issued = tokens(password_grant(&server, app, &client, &user).await);
            let unbound = issued["refresh_token"].as_str().expect("refresh token");
            set_binding(&server, app, &client, true).await;
            let certificate = TestCertificate::self_signed();

            let refused =
                presenting(refresh_grant(&server, app, &client, unbound), &certificate).await;

            assert_eq!(refused.status_code(), 400, "{}", refused.text());
            assert_eq!(error_of(&refused), "invalid_grant", "{}", refused.text());
            let signed_in_again = tokens(
                presenting(password_grant(&server, app, &client, &user), &certificate).await,
            );
            let refreshed = tokens(
                presenting(
                    refresh_grant(
                        &server,
                        app,
                        &client,
                        signed_in_again["refresh_token"]
                            .as_str()
                            .expect("refresh token"),
                    ),
                    &certificate,
                )
                .await,
            );
            assert_eq!(
                bound_thumbprint(refreshed["access_token"].as_str().expect("token")),
                certificate.thumbprint()
            );
        }
    });
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test mtls_bound_tokens_test -- --ignored"]
fn replaying_a_refresh_token_used_before_binding_revokes_its_family() {
    rt().block_on(async {
        for app in [mtls_app(), mtls_opaque_app()] {
            let server = through_the_proxy(app);
            let user = app.user(&server, PASSWORD).await;
            let client = unbound_public_client(&server, app).await;
            let issued = tokens(password_grant(&server, app, &client, &user).await);
            let used = issued["refresh_token"].as_str().expect("refresh token");
            let successor = tokens(refresh_grant(&server, app, &client, used).await);
            set_binding(&server, app, &client, true).await;

            let replayed = presenting(
                refresh_grant(&server, app, &client, used),
                &TestCertificate::self_signed(),
            )
            .await;
            set_binding(&server, app, &client, false).await;
            let after = refresh_grant(
                &server,
                app,
                &client,
                successor["refresh_token"].as_str().expect("refresh token"),
            )
            .await;

            assert_eq!(replayed.status_code(), 400, "{}", replayed.text());
            assert!(
                replayed.text().contains("already been used"),
                "{}",
                replayed.text()
            );
            assert!(
                after.status_code().is_client_error(),
                "the family is revoked: {} {}",
                after.status_code(),
                after.text()
            );
        }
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
            set_binding(&server, app, &client, false).await;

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
            for document in [
                format!("/realms/{}/.well-known/openid-configuration", app.realm),
                format!(
                    "/.well-known/oauth-authorization-server/realms/{}",
                    app.realm
                ),
            ] {
                let metadata = app.server().get(&document).await.json::<Value>();

                assert_eq!(
                    metadata.get(BOUND),
                    enabled.then_some(&Value::Bool(true)),
                    "{document}: {metadata}"
                );
            }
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

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test mtls_bound_tokens_test -- --ignored"]
fn the_browser_system_clients_refuse_bound_tokens() {
    rt().block_on(async {
        let app = mtls_app();
        let server = through_the_proxy(app);
        let token = app.admin_token(&server).await;

        for client_id in ["security-admin-console", "ferriskey-account"] {
            let id = create_client(
                &server,
                app,
                json!({
                    "client_id": client_id,
                    "public_client": true,
                    "client_type": "public",
                    "service_account_enabled": false,
                    "oauth_device_code_grant_enabled": false,
                }),
            )
            .await
            .id;

            let refused = server
                .patch(&app.path(&format!("/clients/{id}")))
                .add_header("Authorization", format!("Bearer {token}"))
                .json(&json!({ BOUND: true }))
                .await;
            assert_eq!(
                refused.status_code(),
                400,
                "{client_id}: {}",
                refused.text()
            );

            let stored: bool = sqlx::query_scalar(
                "SELECT tls_client_certificate_bound_access_tokens FROM clients WHERE id = $1",
            )
            .bind(id)
            .fetch_one(&app.pool)
            .await
            .expect("read the client");
            assert!(!stored, "{client_id} must stay unbound");

            let renamed = server
                .patch(&app.path(&format!("/clients/{id}")))
                .add_header("Authorization", format!("Bearer {token}"))
                .json(&json!({ "client_id": format!("{client_id}-old") }))
                .await;
            assert_eq!(renamed.status_code(), 200, "{}", renamed.text());

            let (_, created_bound) = create_client_response(
                &server,
                app,
                json!({
                    "client_id": client_id,
                    "public_client": true,
                    "client_type": "public",
                    "service_account_enabled": false,
                    "oauth_device_code_grant_enabled": false,
                    BOUND: true,
                }),
            )
            .await;
            assert_eq!(
                created_bound.status_code(),
                400,
                "{client_id}: {}",
                created_bound.text()
            );
        }
    });
}
