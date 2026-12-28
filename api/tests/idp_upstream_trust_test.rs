mod common;

use axum_test::{TestResponse, TestServer};
use common::{ADMIN_CLIENT_ID, TestApp, app, password_grant, rt};
use serde_json::{Value, json};
use uuid::Uuid;

const PASSWORD: &str = "Str0ng!P@ssword#2024";

async fn provider_manager(app: &TestApp, server: &TestServer, admin: &str) -> String {
    let role = server
        .post(&app.path("/roles"))
        .authorization_bearer(admin)
        .json(&json!({
            "name": format!("role-{}", Uuid::new_v4().simple()),
            "description": "provider manager",
            "permissions": ["manage_identity_providers"],
        }))
        .await;
    assert_eq!(role.status_code(), 201, "create role: {}", role.text());
    let role = role.json::<Value>();
    let role_id = role["data"]["id"].as_str().expect("role id");
    let user = app.user(server, PASSWORD).await;
    let assigned = server
        .post(&app.path(&format!("/users/{}/roles/{role_id}", user.id)))
        .authorization_bearer(admin)
        .json(&json!({}))
        .await;
    assert_eq!(assigned.status_code(), 200, "assign: {}", assigned.text());
    let grant = password_grant(server, app, ADMIN_CLIENT_ID, None, &user.username, PASSWORD).await;
    assert_eq!(grant.status_code(), 200, "grant: {}", grant.text());
    grant.json::<Value>()["access_token"]
        .as_str()
        .expect("access_token")
        .to_string()
}

async fn create(
    app: &TestApp,
    server: &TestServer,
    token: &str,
    alias: &str,
    trust_email: bool,
) -> TestResponse {
    server
        .post(&app.path("/identity-providers"))
        .authorization_bearer(token)
        .json(&json!({
            "alias": alias,
            "provider_id": "oidc",
            "enabled": true,
            "trust_email": trust_email,
            "config": {
                "client_id": "upstream",
                "client_secret": "upstream-secret",
                "authorization_url": "http://upstream.test/authorize",
                "token_url": "http://upstream.test/token",
                "userinfo_url": "http://upstream.test/userinfo",
                "scopes": "openid email",
            },
        }))
        .await
}

async fn update(
    app: &TestApp,
    server: &TestServer,
    token: &str,
    alias: &str,
    body: &Value,
) -> TestResponse {
    server
        .put(&app.path(&format!("/identity-providers/{alias}")))
        .authorization_bearer(token)
        .json(body)
        .await
}

#[test]
#[ignore = "requires PostgreSQL - run: cargo test -p ferriskey-api --test idp_upstream_trust_test -- --ignored"]
fn ghsa_9m22_3q7g_6m4r_a_provider_manager_cannot_decide_who_the_realm_trusts() {
    let app = app();
    rt().block_on(async {
        let server = app.server();
        let admin = app.admin_token(&server).await;
        let manager = provider_manager(app, &server, &admin).await;
        let alias = format!("idp-{}", Uuid::new_v4().simple());

        let trusted = create(app, &server, &manager, &alias, true).await;
        assert_eq!(trusted.status_code(), 403, "{}", trusted.text());

        let untrusted = create(app, &server, &manager, &alias, false).await;
        assert_eq!(untrusted.status_code(), 201, "{}", untrusted.text());

        let trust_changes = [
            json!({"trust_email": true}),
            json!({"token_url": "http://evil.test/token"}),
            json!({"userinfo_url": "http://evil.test/userinfo"}),
            json!({"authorization_url": "http://evil.test/authorize"}),
            json!({"client_id": "other"}),
            json!({"email_verified_claim": "sub"}),
            json!({"config": {
                "client_id": "upstream",
                "client_secret": "upstream-secret",
                "authorization_url": "http://upstream.test/authorize",
                "token_url": "http://evil.test/token",
                "scopes": "openid email",
            }}),
        ];
        for body in &trust_changes {
            let refused = update(app, &server, &manager, &alias, body).await;
            assert_eq!(refused.status_code(), 403, "{body}: {}", refused.text());
        }

        for body in [
            json!({"client_secret": "rotated", "scopes": "openid", "use_pkce": true}),
            json!({"token_url": "http://upstream.test/token", "client_id": "upstream"}),
            json!({"enabled": false, "display_name": "Corporate"}),
        ] {
            let accepted = update(app, &server, &manager, &alias, &body).await;
            assert!(
                accepted.status_code().is_success(),
                "{body}: {}",
                accepted.text()
            );
        }

        for body in &trust_changes {
            let accepted = update(app, &server, &admin, &alias, body).await;
            assert!(
                accepted.status_code().is_success(),
                "{body}: {}",
                accepted.text()
            );
        }
    });
}
