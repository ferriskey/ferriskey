mod common;

use common::{ClientSpec, SeededClient, TestApp, app, decode_unverified, introspect, rt};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

async fn setup_client_with_mappers(
    app: &TestApp,
    mappers: &[(&str, Value)],
) -> (SeededClient, Uuid) {
    let server = app.server();
    let client = app
        .client(ClientSpec::confidential().with_service_account())
        .await;
    app.bind_service_account(&server, &client).await;

    let scope_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO client_scopes (id, realm_id, name, description, protocol, default_scope_type, created_at, updated_at) \
         VALUES ($1, $2, $3, $3, 'openid-connect', 'DEFAULT', now(), now())",
    )
    .bind(scope_id)
    .bind(app.realm_id)
    .bind(format!("introspect-scope-{}", scope_id.simple()))
    .execute(&app.pool)
    .await
    .expect("insert client scope");

    for (idx, (mapper_type, config)) in mappers.iter().enumerate() {
        sqlx::query(
            "INSERT INTO client_scope_protocol_mappers (id, client_scope_id, name, mapper_type, config, created_at) \
             VALUES ($1, $2, $3, $4, $5, now())",
        )
        .bind(Uuid::new_v4())
        .bind(scope_id)
        .bind(format!("mapper-{idx}-{mapper_type}"))
        .bind(*mapper_type)
        .bind(config)
        .execute(&app.pool)
        .await
        .expect("insert protocol mapper");
    }

    sqlx::query(
        "INSERT INTO client_scope_mappings (client_id, client_scope_id, default_scope_type) VALUES ($1, $2, 'DEFAULT')",
    )
    .bind(client.id)
    .bind(scope_id)
    .execute(&app.pool)
    .await
    .expect("attach client scope");

    let user_id: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE client_id = $1")
        .bind(client.id)
        .fetch_one(&app.pool)
        .await
        .expect("service account user");

    (client, user_id)
}

async fn grant_client_credentials(
    server: &axum_test::TestServer,
    app: &TestApp,
    client: &SeededClient,
    extra: &[(&str, &str)],
) -> Value {
    let mut form: Vec<(&str, &str)> = vec![
        ("grant_type", "client_credentials"),
        ("client_id", client.client_id.as_str()),
    ];
    if let Some(secret) = client.secret.as_deref() {
        form.push(("client_secret", secret));
    }
    form.extend_from_slice(extra);
    let response = server.post(&app.oidc("token")).form(&form).await;
    assert_eq!(response.status_code(), 200, "{}", response.text());
    response.json()
}

#[test]
#[ignore = "requires PostgreSQL — run: cargo test -p ferriskey-api --test introspection_claims_test -- --ignored"]
fn client_credentials_introspection_returns_mapped_claims_and_honours_introspection_flag() {
    let app = app();
    rt().block_on(async {
        let server = app.server();
        let (client, user_id) = setup_client_with_mappers(
            app,
            &[
                (
                    "oidc-usermodel-property-mapper",
                    json!({
                        "user.attribute": "username",
                        "claim.name": "preferred_username",
                        "access.token.claim": "true",
                    }),
                ),
                (
                    "oidc-usermodel-realm-role-mapper",
                    json!({
                        "claim.name": "realm_access.roles",
                        "access.token.claim": "true",
                    }),
                ),
                (
                    "oidc-hardcoded-claim-mapper",
                    json!({
                        "claim.name": "service_tier",
                        "claim.value": "gold",
                        "access.token.claim": "true",
                    }),
                ),
                (
                    "oidc-hardcoded-claim-mapper",
                    json!({
                        "claim.name": "jwt_only_claim",
                        "claim.value": "internal",
                        "access.token.claim": "true",
                        "introspection.token.claim": "false",
                    }),
                ),
            ],
        )
        .await;

        let role_id = Uuid::new_v4();
        let role_name = format!("svc-role-{}", Uuid::new_v4().simple());
        sqlx::query("INSERT INTO roles (id, name, realm_id, client_id) VALUES ($1, $2, $3, NULL)")
            .bind(role_id)
            .bind(&role_name)
            .bind(app.realm_id)
            .execute(&app.pool)
            .await
            .expect("insert role");
        sqlx::query("INSERT INTO user_role (user_id, role_id) VALUES ($1, $2)")
            .bind(user_id)
            .bind(role_id)
            .execute(&app.pool)
            .await
            .expect("assign role");

        let granted = grant_client_credentials(&server, app, &client, &[]).await;
        let access_token = granted["access_token"].as_str().expect("access_token");
        let jwt_claims = decode_unverified(access_token);

        // The JWT carries both hardcoded claims.
        assert_eq!(jwt_claims["service_tier"], json!("gold"));
        assert_eq!(jwt_claims["jwt_only_claim"], json!("internal"));

        let body = introspect(&server, app, &client, access_token).await;

        assert_eq!(body["active"], json!(true));
        assert_eq!(body["azp"], json!(client.client_id));
        assert_eq!(body["client_id"], json!(client.client_id));
        assert_eq!(body["preferred_username"], jwt_claims["preferred_username"]);
        assert_eq!(body["username"], jwt_claims["preferred_username"]);
        assert_eq!(body["service_tier"], json!("gold"));
        assert!(
            body.get("jwt_only_claim").is_none(),
            "introspection.token.claim=false must omit the claim from introspection: {body}"
        );
        let roles = body["realm_access"]["roles"]
            .as_array()
            .expect("realm_access.roles array");
        assert!(
            roles.iter().any(|r| r == &json!(role_name)),
            "expected {role_name} in {body}"
        );

        // Multi-audience token emits aud as a JSON array (not space-joined string).
        let aud = body["aud"].as_array().expect("multi-audience aud array");
        assert!(
            aud.len() >= 2,
            "expected multiple audiences in array, got {aud:?}"
        );
    });
}

#[test]
#[ignore = "requires PostgreSQL — run: cargo test -p ferriskey-api --test introspection_claims_test -- --ignored"]
fn single_audience_introspection_serializes_aud_as_string_and_inactive_is_minimal() {
    let app = app();
    rt().block_on(async {
        let server = app.server();
        let resource = "https://billing.example.com";
        sqlx::query(
            "UPDATE realm_settings \
             SET allowed_resources = array_append(allowed_resources, $2) \
             WHERE realm_id = $1 AND NOT ($2 = ANY(allowed_resources))",
        )
        .bind(app.realm_id)
        .bind(resource)
        .execute(&app.pool)
        .await
        .expect("allow billing resource");

        let client = app
            .client(ClientSpec::confidential().with_service_account())
            .await;
        app.bind_service_account(&server, &client).await;

        let granted =
            grant_client_credentials(&server, app, &client, &[("resource", resource)]).await;
        let access_token = granted["access_token"].as_str().expect("access_token");

        let body = introspect(&server, app, &client, access_token).await;
        assert_eq!(body["active"], json!(true));
        assert_eq!(body["aud"], json!(resource));

        let inactive = introspect(&server, app, &client, "not-a-valid-token").await;
        assert_eq!(inactive, json!({ "active": false }));
    });
}

#[test]
#[ignore = "requires PostgreSQL — run: cargo test -p ferriskey-api --test introspection_claims_test -- --ignored"]
fn stored_access_token_introspection_returns_mapped_claims_and_honours_exclusions() {
    let app = app();
    rt().block_on(async {
        let server = app.server();
        let (client, user_id) = setup_client_with_mappers(
            app,
            &[
                (
                    "oidc-hardcoded-claim-mapper",
                    json!({
                        "claim.name": "tenant",
                        "claim.value": "stored-tenant",
                        "access.token.claim": "true",
                    }),
                ),
                (
                    "oidc-hardcoded-claim-mapper",
                    json!({
                        "claim.name": "jwt_only",
                        "claim.value": "hidden",
                        "access.token.claim": "true",
                        "introspection.token.claim": "false",
                    }),
                ),
            ],
        )
        .await;

        sqlx::query(
            "UPDATE realm_settings \
             SET allowed_resources = array_append(allowed_resources, $2) \
             WHERE realm_id = $1 AND NOT ($2 = ANY(allowed_resources))",
        )
        .bind(app.realm_id)
        .bind("stored-audience")
        .execute(&app.pool)
        .await
        .expect("allow stored-audience resource");

        let opaque_token = format!("stored-access-{}", Uuid::new_v4().simple());
        let token_hash: String = Sha256::digest(opaque_token.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let now = chrono::Utc::now().timestamp();
        let stored_claims = json!({
            "sub": user_id,
            "iat": now,
            "exp": now + 300,
            "jti": Uuid::new_v4(),
            "iss": format!("{}/realms/{}", common::PUBLIC_URL, app.realm),
            "typ": "Bearer",
            "azp": client.client_id,
            "aud": ["stored-audience"],
            "scope": "openid profile",
            "preferred_username": "stored-svc",
            "email": "stored@example.com",
            "tenant": "stored-tenant",
            "jwt_only": "hidden",
        });

        sqlx::query(
            "INSERT INTO access_tokens (id, token_hash, jti, user_id, realm_id, revoked, expires_at, claims, created_at) \
             VALUES ($1, $2, $3, $4, $5, false, now() + interval '5 minutes', $6, now())",
        )
        .bind(Uuid::new_v4())
        .bind(&token_hash)
        .bind(Uuid::new_v4())
        .bind(user_id)
        .bind(app.realm_id)
        .bind(stored_claims)
        .execute(&app.pool)
        .await
        .expect("insert stored access token");

        let body = introspect(&server, app, &client, &opaque_token).await;
        assert_eq!(body["active"], json!(true));
        assert_eq!(body["azp"], json!(client.client_id));
        assert_eq!(body["preferred_username"], json!("stored-svc"));
        assert_eq!(body["username"], json!("stored-svc"));
        assert_eq!(body["email"], json!("stored@example.com"));
        assert_eq!(body["aud"], json!("stored-audience"));
        assert_eq!(body["tenant"], json!("stored-tenant"));
        assert!(body.get("jwt_only").is_none());
    });
}
