mod common;

use common::{
    ClientSpec, SeededClient, TestApp, app, cached_app, introspect, master_instance, opaque_app, rt,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

async fn grant_client_credentials_in(
    server: &axum_test::TestServer,
    realm: &str,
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
    let response = server
        .post(&format!("/realms/{realm}/protocol/openid-connect/token"))
        .form(&form)
        .await;
    assert_eq!(response.status_code(), 200, "{}", response.text());
    response.json()
}

async fn introspect_in(
    server: &axum_test::TestServer,
    realm: &str,
    caller: &SeededClient,
    token: &str,
    extra: &[(&str, &str)],
) -> Value {
    let mut form: Vec<(&str, &str)> =
        vec![("token", token), ("client_id", caller.client_id.as_str())];
    if let Some(secret) = caller.secret.as_deref() {
        form.push(("client_secret", secret));
    }
    form.extend_from_slice(extra);
    let response = server
        .post(&format!(
            "/realms/{realm}/protocol/openid-connect/token/introspect"
        ))
        .form(&form)
        .await;
    assert_eq!(response.status_code(), 200, "{}", response.text());
    response.json()
}

async fn attach_audience_mapper(
    app: &TestApp,
    realm_id: Uuid,
    client_id: Uuid,
    target_audience: &str,
) {
    let scope_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO client_scopes (id, realm_id, name, description, protocol, default_scope_type, created_at, updated_at) \
         VALUES ($1, $2, $3, $3, 'openid-connect', 'DEFAULT', now(), now())",
    )
    .bind(scope_id)
    .bind(realm_id)
    .bind(format!("aud-scope-{}", scope_id.simple()))
    .execute(&app.pool)
    .await
    .expect("insert client scope");

    sqlx::query(
        "INSERT INTO client_scope_protocol_mappers (id, client_scope_id, name, mapper_type, config, created_at) \
         VALUES ($1, $2, $3, 'oidc-audience-mapper', $4, now())",
    )
    .bind(Uuid::new_v4())
    .bind(scope_id)
    .bind(format!("aud-mapper-{}", Uuid::new_v4().simple()))
    .bind(json!({
        "included.client.audience": target_audience,
        "access.token.claim": "true",
    }))
    .execute(&app.pool)
    .await
    .expect("insert audience mapper");

    sqlx::query(
        "INSERT INTO client_scope_mappings (client_id, client_scope_id, default_scope_type) \
         VALUES ($1, $2, 'DEFAULT')",
    )
    .bind(client_id)
    .bind(scope_id)
    .execute(&app.pool)
    .await
    .expect("attach client scope");
}

async fn bind_service_account_in(app: &TestApp, realm_id: Uuid, client: &SeededClient) -> Uuid {
    let user_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO users (id, realm_id, client_id, username, firstname, lastname, email, email_verified, enabled, created_at, updated_at) \
         VALUES ($1, $2, $3, $4, 'Service', 'Account', $5, true, true, now(), now())",
    )
    .bind(user_id)
    .bind(realm_id)
    .bind(client.id)
    .bind(format!("service-account-{}", client.client_id))
    .bind(format!("{}@serviceaccount.local", client.client_id))
    .execute(&app.pool)
    .await
    .expect("insert service account user");
    user_id
}

async fn create_managed_realm(
    server: &axum_test::TestServer,
    app: &TestApp,
) -> (String, Uuid, String) {
    let admin = app.admin_token(server).await;
    let realm_name = format!("aud-realm-{}", Uuid::new_v4().simple());
    let created = server
        .post("/realms")
        .authorization_bearer(&admin)
        .json(&json!({ "name": realm_name }))
        .await;
    assert_eq!(created.status_code(), 201, "{}", created.text());
    let body: Value = created.json();
    let realm_id = Uuid::parse_str(body["id"].as_str().expect("realm id")).expect("valid uuid");
    (realm_name, realm_id, admin)
}

#[test]
#[ignore = "requires PostgreSQL — run: cargo test -p ferriskey-api --test introspection_audience_test -- --ignored"]
fn default_introspection_allows_unrelated_confidential_client() {
    let app = app();
    rt().block_on(async {
        let server = app.server();
        let admin = app.admin_token(&server).await;

        let issuer = app
            .client(ClientSpec::confidential().with_service_account())
            .await;
        app.bind_service_account(&server, &issuer).await;

        let caller = app.client(ClientSpec::confidential()).await;

        // Verify the client defaults to require_introspection_audience = false through the admin API.
        let fetched = server
            .get(&app.path(&format!("/clients/{}", caller.id)))
            .authorization_bearer(&admin)
            .await;
        assert_eq!(fetched.status_code(), 200, "{}", fetched.text());
        assert_eq!(
            fetched.json::<Value>()["data"]["require_introspection_audience"],
            json!(false)
        );

        let granted = grant_client_credentials_in(&server, &app.realm, &issuer, &[]).await;
        let access_token = granted["access_token"].as_str().expect("access_token");

        let body = introspect(&server, app, &caller, access_token).await;
        assert_eq!(body["active"], json!(true), "{body}");
    });
}

#[test]
#[ignore = "requires PostgreSQL — run: cargo test -p ferriskey-api --test introspection_audience_test -- --ignored"]
fn client_flag_enforces_audience_for_jwt_stored_and_azp_only_tokens_without_breaking_refresh() {
    let app = app();
    rt().block_on(async {
        let server = app.server();
        let admin = app.admin_token(&server).await;

        let downstream_resource = format!("https://downstream-{}.example.com", Uuid::new_v4().simple());
        sqlx::query(
            "UPDATE realm_settings \
             SET allowed_resources = array_append(allowed_resources, $2) \
             WHERE realm_id = $1 AND NOT ($2 = ANY(allowed_resources))",
        )
        .bind(app.realm_id)
        .bind(&downstream_resource)
        .execute(&app.pool)
        .await
        .expect("allow downstream resource");

        // Creating a client with require_introspection_audience = true via admin API persists it.
        let created_client_id = format!("strict-created-{}", Uuid::new_v4().simple());
        let created = server
            .post(&app.path("/clients"))
            .authorization_bearer(&admin)
            .json(&json!({
                "name": "Strict Created",
                "client_id": created_client_id,
                "client_type": "confidential",
                "public_client": false,
                "enabled": true,
                "protocol": "openid-connect",
                "service_account_enabled": false,
                "require_introspection_audience": true,
            }))
            .await;
        assert_eq!(created.status_code(), 201, "{}", created.text());
        assert_eq!(
            created.json::<Value>()["require_introspection_audience"],
            json!(true)
        );

        let issuer = app
            .client(ClientSpec::confidential().with_service_account())
            .await;
        app.bind_service_account(&server, &issuer).await;

        let caller = app
            .client(
                ClientSpec::confidential()
                    .with_service_account()
                    .with_direct_access(),
            )
            .await;
        let caller_sa_id = bind_service_account_in(app, app.realm_id, &caller).await;

        // Enable audience enforcement on caller via PATCH admin API.
        let updated = server
            .patch(&app.path(&format!("/clients/{}", caller.id)))
            .authorization_bearer(&admin)
            .json(&json!({ "require_introspection_audience": true }))
            .await;
        assert_eq!(updated.status_code(), 200, "{}", updated.text());
        assert_eq!(
            updated.json::<Value>()["data"]["require_introspection_audience"],
            json!(true)
        );

        // 1. Stateless JWT issued for another client without caller in `aud` -> minimal inactive body.
        let other_token = grant_client_credentials_in(&server, &app.realm, &issuer, &[]).await;
        let other_access = other_token["access_token"].as_str().expect("access_token");
        let rejected = introspect(&server, app, &caller, other_access).await;
        assert_eq!(rejected, json!({ "active": false }));

        // 2. Stateless JWT with `azp == caller` but `aud == [downstream_resource]` (unowned) -> inactive!
        let downstream_token = grant_client_credentials_in(
            &server,
            &app.realm,
            &caller,
            &[("resource", downstream_resource.as_str())],
        )
        .await;
        let downstream_access = downstream_token["access_token"]
            .as_str()
            .expect("access_token");
        let rejected_azp_only = introspect(&server, app, &caller, downstream_access).await;
        assert_eq!(rejected_azp_only, json!({ "active": false }));

        // 3. Stateless JWT where caller is explicitly added to `aud` via audience mapper -> active,
        //    including when an inaccurate `token_type_hint=refresh_token` is sent (RFC 7662 §2.1).
        let targeted_issuer = app
            .client(ClientSpec::confidential().with_service_account())
            .await;
        app.bind_service_account(&server, &targeted_issuer).await;
        attach_audience_mapper(app, app.realm_id, targeted_issuer.id, &caller.client_id).await;

        let targeted_token =
            grant_client_credentials_in(&server, &app.realm, &targeted_issuer, &[]).await;
        let targeted_access = targeted_token["access_token"]
            .as_str()
            .expect("access_token");
        let accepted = introspect(&server, app, &caller, targeted_access).await;
        assert_eq!(accepted["active"], json!(true), "{accepted}");

        let accepted_wrong_hint = introspect_in(
            &server,
            &app.realm,
            &caller,
            targeted_access,
            &[("token_type_hint", "refresh_token")],
        )
        .await;
        assert_eq!(
            accepted_wrong_hint["active"],
            json!(true),
            "{accepted_wrong_hint}"
        );

        let rejected_wrong_hint = introspect_in(
            &server,
            &app.realm,
            &caller,
            other_access,
            &[("token_type_hint", "refresh_token")],
        )
        .await;
        assert_eq!(rejected_wrong_hint, json!({ "active": false }));

        // 4. Stored access token:
        //    - bearer without caller in `aud` (even with `azp == caller`) -> inactive
        //    - stored non-bearer (`typ: "Refresh"`) even with caller in `aud` -> inactive
        //    - bearer with caller in `aud` -> active
        let now = chrono::Utc::now().timestamp();
        for (typ, aud, expect_active) in [
            ("Bearer", vec!["unrelated-api".to_string()], false),
            (
                "Refresh",
                vec!["unrelated-api".to_string(), caller.client_id.clone()],
                false,
            ),
            (
                "Bearer",
                vec!["unrelated-api".to_string(), caller.client_id.clone()],
                true,
            ),
        ] {
            let opaque_access = format!("stored-aud-{}", Uuid::new_v4().simple());
            let token_hash: String = Sha256::digest(opaque_access.as_bytes())
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            let stored_claims = json!({
                "sub": caller_sa_id,
                "iat": now,
                "exp": now + 300,
                "jti": Uuid::new_v4(),
                "iss": format!("{}/realms/{}", common::PUBLIC_URL, app.realm),
                "typ": typ,
                "azp": caller.client_id,
                "aud": aud,
                "scope": "openid",
                "preferred_username": "svc",
            });
            sqlx::query(
                "INSERT INTO access_tokens (id, token_hash, jti, user_id, realm_id, revoked, expires_at, claims, created_at) \
                 VALUES ($1, $2, $3, $4, $5, false, now() + interval '5 minutes', $6, now())",
            )
            .bind(Uuid::new_v4())
            .bind(&token_hash)
            .bind(Uuid::new_v4())
            .bind(caller_sa_id)
            .bind(app.realm_id)
            .bind(stored_claims)
            .execute(&app.pool)
            .await
            .expect("insert stored access token");

            let body = introspect(&server, app, &caller, &opaque_access).await;
            if expect_active {
                assert_eq!(body["active"], json!(true), "{body}");
            } else {
                assert_eq!(body, json!({ "active": false }));
            }
        }

        // 5. Refresh tokens continue to validate ownership via `azp` (regardless of hint)
        //    and remain inactive for foreign clients.
        let user = app.user(&server, "StrongPass!123").await;
        let pwd = server
            .post(&app.oidc("token"))
            .form(&[
                ("grant_type", "password"),
                ("client_id", caller.client_id.as_str()),
                ("client_secret", caller.secret.as_deref().unwrap()),
                ("username", user.username.as_str()),
                ("password", "StrongPass!123"),
            ])
            .await;
        assert_eq!(pwd.status_code(), 200, "{}", pwd.text());
        let refresh_token = pwd.json::<Value>()["refresh_token"]
            .as_str()
            .expect("refresh_token")
            .to_string();

        for hint in ["refresh_token", "access_token"] {
            let refresh_body = introspect_in(
                &server,
                &app.realm,
                &caller,
                &refresh_token,
                &[("token_type_hint", hint)],
            )
            .await;
            assert_eq!(
                refresh_body["active"],
                json!(true),
                "hint={hint}: {refresh_body}"
            );

            let foreign_refresh = introspect_in(
                &server,
                &app.realm,
                &issuer,
                &refresh_token,
                &[("token_type_hint", hint)],
            )
            .await;
            assert_eq!(
                foreign_refresh,
                json!({ "active": false }),
                "hint={hint}: foreign client must not see refresh token"
            );
        }
    });
}

#[test]
#[ignore = "requires PostgreSQL — run: cargo test -p ferriskey-api --test introspection_audience_test -- --ignored"]
fn rfc8707_resource_ownership_satisfies_introspection_audience() {
    rt().block_on(async {
        let app = master_instance("").await;
        let server = app.server();
        let (realm, realm_id, admin) = create_managed_realm(&server, &app).await;

        let owned_resource = "https://mcp.example.com";
        let other_resource = "https://billing.example.com";

        let settings_resp = server
            .put(&format!("/realms/{realm}/settings"))
            .authorization_bearer(&admin)
            .json(&json!({
                "allowed_resources": [owned_resource, other_resource],
            }))
            .await;
        assert_eq!(settings_resp.status_code(), 200, "{}", settings_resp.text());

        let issuer = app
            .client_in(realm_id, ClientSpec::confidential().with_service_account())
            .await;
        bind_service_account_in(&app, realm_id, &issuer).await;

        let resource_server = app.client_in(realm_id, ClientSpec::confidential()).await;
        let other_server = app.client_in(realm_id, ClientSpec::confidential()).await;

        // Enable audience enforcement on resource_server only.
        let updated = server
            .patch(&format!("/realms/{realm}/clients/{}", resource_server.id))
            .authorization_bearer(&admin)
            .json(&json!({ "require_introspection_audience": true }))
            .await;
        assert_eq!(updated.status_code(), 200, "{}", updated.text());

        // Assign owned_resource to resource_server and other_resource to other_server.
        let owners = server
            .put(&format!("/realms/{realm}/resource-owners"))
            .authorization_bearer(&admin)
            .json(&json!({
                "owners": [
                    { "uri": owned_resource, "client_id": resource_server.id },
                    { "uri": other_resource, "client_id": other_server.id },
                ]
            }))
            .await;
        assert_eq!(owners.status_code(), 200, "{}", owners.text());

        // Token scoped to owned_resource -> active for resource_server.
        let owned_token =
            grant_client_credentials_in(&server, &realm, &issuer, &[("resource", owned_resource)])
                .await;
        let owned_access = owned_token["access_token"].as_str().expect("access_token");
        let accepted = introspect_in(&server, &realm, &resource_server, owned_access, &[]).await;
        assert_eq!(accepted["active"], json!(true), "{accepted}");
        assert_eq!(accepted["aud"], json!(owned_resource));

        // Token scoped to other_resource -> minimal inactive for resource_server.
        let other_token =
            grant_client_credentials_in(&server, &realm, &issuer, &[("resource", other_resource)])
                .await;
        let other_access = other_token["access_token"].as_str().expect("access_token");
        let rejected = introspect_in(&server, &realm, &resource_server, other_access, &[]).await;
        assert_eq!(rejected, json!({ "active": false }));
    });
}

#[test]
#[ignore = "requires PostgreSQL — run: cargo test -p ferriskey-api --test introspection_audience_test -- --ignored"]
fn realm_flag_enforces_audience_for_all_clients_even_when_client_flag_is_false() {
    rt().block_on(async {
        let app = master_instance("").await;
        let server = app.server();
        let (realm, realm_id, admin) = create_managed_realm(&server, &app).await;

        // Default realm setting is false.
        let initial = server
            .get(&format!("/realms/{realm}"))
            .authorization_bearer(&admin)
            .await;
        assert_eq!(initial.status_code(), 200, "{}", initial.text());
        assert_eq!(
            initial.json::<Value>()["settings"]["require_introspection_audience"],
            json!(false)
        );

        // Enable realm-wide introspection audience enforcement through the admin API.
        let updated = server
            .put(&format!("/realms/{realm}/settings"))
            .authorization_bearer(&admin)
            .json(&json!({ "require_introspection_audience": true }))
            .await;
        assert_eq!(updated.status_code(), 200, "{}", updated.text());
        assert_eq!(
            updated.json::<Value>()["data"]["settings"]["require_introspection_audience"],
            json!(true)
        );

        let issuer = app
            .client_in(realm_id, ClientSpec::confidential().with_service_account())
            .await;
        bind_service_account_in(&app, realm_id, &issuer).await;

        // Caller leaves client-level require_introspection_audience = false.
        let caller = app.client_in(realm_id, ClientSpec::confidential()).await;

        // Token without caller in `aud` is rejected because of the realm flag.
        let unrelated = grant_client_credentials_in(&server, &realm, &issuer, &[]).await;
        let unrelated_access = unrelated["access_token"].as_str().expect("access_token");
        let rejected = introspect_in(&server, &realm, &caller, unrelated_access, &[]).await;
        assert_eq!(rejected, json!({ "active": false }));

        // Token that includes caller in `aud` is accepted.
        let targeted_issuer = app
            .client_in(realm_id, ClientSpec::confidential().with_service_account())
            .await;
        bind_service_account_in(&app, realm_id, &targeted_issuer).await;
        attach_audience_mapper(&app, realm_id, targeted_issuer.id, &caller.client_id).await;

        let targeted = grant_client_credentials_in(&server, &realm, &targeted_issuer, &[]).await;
        let targeted_access = targeted["access_token"].as_str().expect("access_token");
        let accepted = introspect_in(&server, &realm, &caller, targeted_access, &[]).await;
        assert_eq!(accepted["active"], json!(true), "{accepted}");
    });
}

#[test]
#[ignore = "requires PostgreSQL — run: cargo test -p ferriskey-api --test introspection_audience_test -- --ignored"]
fn excluded_audience_mapper_still_authorizes_against_token_aud_while_omitting_mapped_aud() {
    let app = app();
    rt().block_on(async {
        let server = app.server();
        let admin = app.admin_token(&server).await;

        let issuer = app
            .client(ClientSpec::confidential().with_service_account())
            .await;
        app.bind_service_account(&server, &issuer).await;

        let caller = app.client(ClientSpec::confidential()).await;
        let updated = server
            .patch(&app.path(&format!("/clients/{}", caller.id)))
            .authorization_bearer(&admin)
            .json(&json!({ "require_introspection_audience": true }))
            .await;
        assert_eq!(updated.status_code(), 200, "{}", updated.text());

        let scope_id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO client_scopes (id, realm_id, name, description, protocol, default_scope_type, created_at, updated_at) \
             VALUES ($1, $2, $3, $3, 'openid-connect', 'DEFAULT', now(), now())",
        )
        .bind(scope_id)
        .bind(app.realm_id)
        .bind(format!("hidden-aud-scope-{}", scope_id.simple()))
        .execute(&app.pool)
        .await
        .expect("insert client scope");

        sqlx::query(
            "INSERT INTO client_scope_protocol_mappers (id, client_scope_id, name, mapper_type, config, created_at) \
             VALUES ($1, $2, $3, 'oidc-audience-mapper', $4, now())",
        )
        .bind(Uuid::new_v4())
        .bind(scope_id)
        .bind(format!("hidden-aud-mapper-{}", Uuid::new_v4().simple()))
        .bind(json!({
            "included.client.audience": caller.client_id,
            "access.token.claim": "true",
            "introspection.token.claim": "false",
        }))
        .execute(&app.pool)
        .await
        .expect("insert hidden audience mapper");

        sqlx::query(
            "INSERT INTO client_scope_mappings (client_id, client_scope_id, default_scope_type) \
             VALUES ($1, $2, 'DEFAULT')",
        )
        .bind(issuer.id)
        .bind(scope_id)
        .execute(&app.pool)
        .await
        .expect("attach client scope");

        let granted = grant_client_credentials_in(&server, &app.realm, &issuer, &[]).await;
        let access_token = granted["access_token"].as_str().expect("access_token");

        let body = introspect(&server, app, &caller, access_token).await;
        assert_eq!(body["active"], json!(true), "{body}");
        // Excluded mapped audience must be omitted from the response `aud`.
        let aud_contains_caller = match &body["aud"] {
            Value::String(single) => single == &caller.client_id,
            Value::Array(items) => items.iter().any(|entry| entry == &json!(caller.client_id)),
            _ => false,
        };
        assert!(
            !aud_contains_caller,
            "introspection.token.claim=false must omit mapped audience from response: {body}"
        );
    });
}

#[test]
#[ignore = "requires PostgreSQL — run: cargo test -p ferriskey-api --test introspection_audience_test -- --ignored"]
fn opaque_refresh_token_ownership_is_preserved_when_audience_enforcement_is_enabled() {
    let app = opaque_app();
    rt().block_on(async {
        let server = app.server();
        let admin = app.admin_token(&server).await;

        let owner = app
            .client(ClientSpec::confidential().with_direct_access())
            .await;
        let foreign = app.client(ClientSpec::confidential()).await;

        for client in [&owner, &foreign] {
            let updated = server
                .patch(&app.path(&format!("/clients/{}", client.id)))
                .authorization_bearer(&admin)
                .json(&json!({ "require_introspection_audience": true }))
                .await;
            assert_eq!(updated.status_code(), 200, "{}", updated.text());
        }

        let user = app.user(&server, "StrongPass!123").await;
        let pwd = server
            .post(&app.oidc("token"))
            .form(&[
                ("grant_type", "password"),
                ("client_id", owner.client_id.as_str()),
                ("client_secret", owner.secret.as_deref().unwrap()),
                ("username", user.username.as_str()),
                ("password", "StrongPass!123"),
            ])
            .await;
        assert_eq!(pwd.status_code(), 200, "{}", pwd.text());
        let refresh_token = pwd.json::<Value>()["refresh_token"]
            .as_str()
            .expect("refresh_token")
            .to_string();
        assert!(
            refresh_token.starts_with("fkr_"),
            "expected opaque refresh token, got {refresh_token}"
        );

        let owner_body = introspect(&server, app, &owner, &refresh_token).await;
        assert_eq!(owner_body["active"], json!(true), "{owner_body}");

        let foreign_body = introspect(&server, app, &foreign, &refresh_token).await;
        assert_eq!(foreign_body, json!({ "active": false }));
    });
}

#[test]
#[ignore = "requires PostgreSQL — run: cargo test -p ferriskey-api --test introspection_audience_test -- --ignored"]
fn toggling_flags_after_warming_config_cache_takes_effect_immediately() {
    let app = cached_app();
    rt().block_on(async {
        let server = app.server();
        let admin = app.admin_token(&server).await;

        let issuer = app
            .client(ClientSpec::confidential().with_service_account())
            .await;
        app.bind_service_account(&server, &issuer).await;
        let caller = app.client(ClientSpec::confidential()).await;

        let granted = grant_client_credentials_in(&server, &app.realm, &issuer, &[]).await;
        let access_token = granted["access_token"].as_str().expect("access_token");

        // Warm config cache with both flags false -> active.
        assert_eq!(
            introspect(&server, app, &caller, access_token).await["active"],
            json!(true)
        );

        // Toggle client flag true -> immediately enforced (cache invalidated).
        let on = server
            .patch(&app.path(&format!("/clients/{}", caller.id)))
            .authorization_bearer(&admin)
            .json(&json!({ "require_introspection_audience": true }))
            .await;
        assert_eq!(on.status_code(), 200, "{}", on.text());
        assert_eq!(
            introspect(&server, app, &caller, access_token).await,
            json!({ "active": false })
        );

        // Toggle client flag back to false -> immediately allowed again.
        let off = server
            .patch(&app.path(&format!("/clients/{}", caller.id)))
            .authorization_bearer(&admin)
            .json(&json!({ "require_introspection_audience": false }))
            .await;
        assert_eq!(off.status_code(), 200, "{}", off.text());
        assert_eq!(
            introspect(&server, app, &caller, access_token).await["active"],
            json!(true)
        );

        // Toggle realm flag true -> immediately enforced (cache invalidated).
        let realm_on = server
            .put(&app.path("/settings"))
            .authorization_bearer(&admin)
            .json(&json!({ "require_introspection_audience": true }))
            .await;
        assert_eq!(realm_on.status_code(), 200, "{}", realm_on.text());
        assert_eq!(
            introspect(&server, app, &caller, access_token).await,
            json!({ "active": false })
        );

        // Toggle realm flag back to false -> immediately allowed again.
        let realm_off = server
            .put(&app.path("/settings"))
            .authorization_bearer(&admin)
            .json(&json!({ "require_introspection_audience": false }))
            .await;
        assert_eq!(realm_off.status_code(), 200, "{}", realm_off.text());
        assert_eq!(
            introspect(&server, app, &caller, access_token).await["active"],
            json!(true)
        );
    });
}
