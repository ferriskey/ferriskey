mod common;

use axum::http::HeaderValue;
use axum_test::TestServer;
use chrono::{DateTime, Utc};
use common::{
    CALLBACK, ClientSpec, SEALING_KEYS, SeededClient, TestApp, cached_app, client_credentials,
    master_instance, rt, sealed_app,
};
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use serde_json::{Value, json};
use uuid::Uuid;

const ASSERTION_TYPE: &str = "urn:ietf:params:oauth:client-assertion-type:jwt-bearer";
const TOKEN_EXCHANGE_GRANT: &str = "urn:ietf:params:oauth:grant-type:token-exchange";
const ACCESS_TOKEN_TYPE: &str = "urn:ietf:params:oauth:token-type:access_token";
const PASSPHRASE_HEADER: &str = "x-ferriskey-bundle-passphrase";

async fn create_confidential_client(
    server: &TestServer,
    app: &TestApp,
    token: &str,
    extra: Value,
) -> (Uuid, String, String, Value) {
    let client_id = format!("lifetime-{}", Uuid::new_v4().simple());
    let mut payload = json!({
        "client_id": client_id,
        "name": "lifetime-client",
        "client_type": "confidential",
        "protocol": "openid-connect",
        "public_client": false,
        "service_account_enabled": true,
        "enabled": true,
    });
    if let (Some(base), Some(add)) = (payload.as_object_mut(), extra.as_object()) {
        for (key, value) in add {
            base.insert(key.clone(), value.clone());
        }
    }

    let created = server
        .post(&app.path("/clients"))
        .authorization_bearer(token)
        .json(&payload)
        .await;
    assert_eq!(created.status_code(), 201, "{}", created.text());
    let body: Value = created.json();
    let id = body["id"]
        .as_str()
        .and_then(|id| id.parse().ok())
        .expect("client id");
    let secret = body["client_secret"]
        .as_str()
        .expect("client secret")
        .to_string();
    (id, client_id, secret, body)
}

async fn update_realm_settings(
    server: &TestServer,
    app: &TestApp,
    token: &str,
    body: Value,
) -> axum_test::TestResponse {
    server
        .put(&format!("/realms/{}/settings", app.realm))
        .authorization_bearer(token)
        .json(&body)
        .await
}

async fn rotate(
    server: &TestServer,
    app: &TestApp,
    token: &str,
    id: Uuid,
    body: Value,
) -> axum_test::TestResponse {
    server
        .post(&app.path(&format!("/clients/{id}/client-secret/rotate")))
        .authorization_bearer(token)
        .json(&body)
        .await
}

async fn token_response(
    server: &TestServer,
    app: &TestApp,
    client_id: &str,
    secret: &str,
) -> axum_test::TestResponse {
    client_credentials(
        server,
        app,
        &SeededClient {
            id: Uuid::nil(),
            client_id: client_id.to_string(),
            secret: Some(secret.to_string()),
        },
    )
    .await
}

async fn expired_events(
    server: &TestServer,
    app: &TestApp,
    token: &str,
    client_id: Uuid,
) -> Vec<Value> {
    let response = server
        .get(&format!(
            "/realms/{}/seawatch/v1/security-events?event_types=client_secret_expired&limit=100",
            app.realm
        ))
        .authorization_bearer(token)
        .await;
    assert_eq!(response.status_code(), 200, "{}", response.text());
    response.json::<Value>()["data"]
        .as_array()
        .expect("events")
        .iter()
        .filter(|event| event["target_id"] == client_id.to_string().as_str())
        .cloned()
        .collect()
}

fn sign_client_secret_jwt(secret: &str, client_id: &str, audience: &str) -> String {
    let now = Utc::now().timestamp();
    let claims = json!({
        "iss": client_id,
        "sub": client_id,
        "aud": audience,
        "jti": Uuid::new_v4().to_string(),
        "iat": now,
        "exp": now + 60,
    });
    jsonwebtoken::encode(
        &Header::new(Algorithm::HS256),
        &claims,
        &EncodingKey::from_secret(secret.as_bytes()),
    )
    .expect("HS256 client assertion")
}

#[test]
#[ignore = "requires PostgreSQL — run: cargo test -p ferriskey-api --test client_secret_lifetime_test -- --ignored"]
fn expired_current_secret_is_refused_across_endpoints_and_emits_event_once() {
    let app = sealed_app();
    rt().block_on(async {
        let server = app.server();
        let token = app.admin_token(&server).await;

        let (id, client_id, secret, created) = create_confidential_client(
            &server,
            app,
            &token,
            json!({
                "secret_lifetime_secs": 3_600,
                "token_exchange_enabled": true,
            }),
        )
        .await;
        assert!(created["secret_expires_at"].is_string(), "{created}");
        assert_eq!(created["secret_lifetime_secs"], 3_600, "{created}");

        // Register a redirect URI so PAR works before expiry.
        let uri_res = server
            .post(&app.path(&format!("/clients/{id}/redirects")))
            .authorization_bearer(&token)
            .json(&json!({ "value": CALLBACK, "enabled": true }))
            .await;
        assert_eq!(uri_res.status_code(), 201, "{}", uri_res.text());

        // Before expiry: token issuance, introspection, PAR, and revocation succeed.
        let tok_res = token_response(&server, app, &client_id, &secret).await;
        assert_eq!(tok_res.status_code(), 200, "{}", tok_res.text());
        let access_token = tok_res.json::<Value>()["access_token"]
            .as_str()
            .expect("access_token")
            .to_string();

        let introspect_ok = server
            .post(&app.oidc("token/introspect"))
            .form(&[
                ("client_id", client_id.as_str()),
                ("client_secret", secret.as_str()),
                ("token", access_token.as_str()),
            ])
            .await;
        assert_eq!(
            introspect_ok.status_code(),
            200,
            "{}",
            introspect_ok.text()
        );

        let par_ok = server
            .post(&app.oidc("ext/par/request"))
            .form(&[
                ("client_id", client_id.as_str()),
                ("client_secret", secret.as_str()),
                ("response_type", "code"),
                ("redirect_uri", CALLBACK),
                ("scope", "openid"),
                ("code_challenge", "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"),
                ("code_challenge_method", "S256"),
            ])
            .await;
        assert_eq!(par_ok.status_code(), 201, "{}", par_ok.text());

        // Also create a client_secret_jwt client with a lifetime.
        let (jwt_id, jwt_client_id, jwt_secret, _) = create_confidential_client(
            &server,
            app,
            &token,
            json!({
                "secret_lifetime_secs": 3_600,
                "token_endpoint_auth_method": "client_secret_jwt",
            }),
        )
        .await;
        let discovery: Value = server
            .get(&format!(
                "/realms/{}/.well-known/openid-configuration",
                app.realm
            ))
            .await
            .json();
        let token_endpoint = discovery["token_endpoint"]
            .as_str()
            .expect("token_endpoint")
            .to_string();

        let assertion_ok = sign_client_secret_jwt(&jwt_secret, &jwt_client_id, &token_endpoint);
        let jwt_tok_ok = server
            .post(&app.oidc("token"))
            .form(&[
                ("grant_type", "client_credentials"),
                ("client_assertion_type", ASSERTION_TYPE),
                ("client_assertion", assertion_ok.as_str()),
            ])
            .await;
        assert_eq!(jwt_tok_ok.status_code(), 200, "{}", jwt_tok_ok.text());

        // Expire both clients' secrets in PostgreSQL.
        sqlx::query(
            "UPDATE clients SET secret_expires_at = NOW() - interval '5 seconds' WHERE id = ANY($1)",
        )
        .bind(vec![id, jwt_id])
        .execute(&app.pool)
        .await
        .expect("expire client secrets");

        // 1. /token (client_credentials)
        let expired_tok = token_response(&server, app, &client_id, &secret).await;
        assert_eq!(expired_tok.status_code(), 401, "{}", expired_tok.text());
        assert_eq!(expired_tok.json::<Value>()["error"], "invalid_client");

        // 2. /token/introspect
        let expired_introspect = server
            .post(&app.oidc("token/introspect"))
            .form(&[
                ("client_id", client_id.as_str()),
                ("client_secret", secret.as_str()),
                ("token", access_token.as_str()),
            ])
            .await;
        assert_eq!(
            expired_introspect.status_code(),
            401,
            "{}",
            expired_introspect.text()
        );
        assert_eq!(
            expired_introspect.json::<Value>()["error"],
            "invalid_client"
        );

        // 3. /revoke
        let expired_revoke = server
            .post(&app.oidc("revoke"))
            .form(&[
                ("client_id", client_id.as_str()),
                ("client_secret", secret.as_str()),
                ("token", access_token.as_str()),
            ])
            .await;
        assert_eq!(
            expired_revoke.status_code(),
            401,
            "{}",
            expired_revoke.text()
        );
        assert_eq!(expired_revoke.json::<Value>()["error"], "invalid_client");

        // 4. Token exchange
        let expired_exchange = server
            .post(&app.oidc("token"))
            .form(&[
                ("grant_type", TOKEN_EXCHANGE_GRANT),
                ("client_id", client_id.as_str()),
                ("client_secret", secret.as_str()),
                ("subject_token", access_token.as_str()),
                ("subject_token_type", ACCESS_TOKEN_TYPE),
            ])
            .await;
        assert_eq!(
            expired_exchange.status_code(),
            401,
            "{}",
            expired_exchange.text()
        );
        assert_eq!(expired_exchange.json::<Value>()["error"], "invalid_client");

        // 5. PAR
        let expired_par = server
            .post(&app.oidc("ext/par/request"))
            .form(&[
                ("client_id", client_id.as_str()),
                ("client_secret", secret.as_str()),
                ("response_type", "code"),
                ("redirect_uri", CALLBACK),
                ("scope", "openid"),
                ("code_challenge", "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"),
                ("code_challenge_method", "S256"),
            ])
            .await;
        assert_eq!(expired_par.status_code(), 401, "{}", expired_par.text());
        assert_eq!(expired_par.json::<Value>()["error"], "invalid_client");

        // 6. client_secret_jwt
        let assertion_expired =
            sign_client_secret_jwt(&jwt_secret, &jwt_client_id, &token_endpoint);
        let expired_jwt = server
            .post(&app.oidc("token"))
            .form(&[
                ("grant_type", "client_credentials"),
                ("client_assertion_type", ASSERTION_TYPE),
                ("client_assertion", assertion_expired.as_str()),
            ])
            .await;
        assert_eq!(expired_jwt.status_code(), 401, "{}", expired_jwt.text());
        assert_eq!(expired_jwt.json::<Value>()["error"], "invalid_client");

        // 7. Exactly ONE `client_secret_expired` event was emitted for `id` despite 5 rejected calls.
        let events = expired_events(&server, app, &token, id).await;
        assert_eq!(events.len(), 1, "expected 1 expiry event, got {events:?}");
        assert_eq!(events[0]["details"]["secret"], "current");
        assert!(events[0]["details"]["expired_at"].is_string());
    });
}

#[test]
#[ignore = "requires PostgreSQL — run: cargo test -p ferriskey-api --test client_secret_lifetime_test -- --ignored"]
fn cached_client_still_enforces_secret_expiry_immediately() {
    let app = cached_app();
    rt().block_on(async {
        let server = app.server();
        let token = app.admin_token(&server).await;

        let (id, client_id, secret, _) =
            create_confidential_client(&server, app, &token, json!({ "secret_lifetime_secs": 2 }))
                .await;

        // Warm the client cache with a valid authentication.
        let ok = token_response(&server, app, &client_id, &secret).await;
        assert_eq!(ok.status_code(), 200, "{}", ok.text());

        // Wait past the 2-second lifetime without touching or invalidating the cache.
        tokio::time::sleep(std::time::Duration::from_millis(2_200)).await;

        let expired = token_response(&server, app, &client_id, &secret).await;
        assert_eq!(expired.status_code(), 401, "{}", expired.text());
        assert_eq!(expired.json::<Value>()["error"], "invalid_client");

        // Rotating clears the expiry and refreshes the cache immediately.
        let rotated = rotate(&server, app, &token, id, json!({ "grace_period_secs": 60 })).await;
        assert_eq!(rotated.status_code(), 200, "{}", rotated.text());
        let rotated_body: Value = rotated.json();
        // Already-expired secret must NOT be resurrected as previous_secret.
        assert!(
            rotated_body["previous_secret_expires_at"].is_null(),
            "{rotated_body}"
        );
        assert!(
            rotated_body["secret_expires_at"].is_string(),
            "{rotated_body}"
        );
        let new_secret = rotated_body["client_secret"].as_str().expect("new secret");

        assert_eq!(
            token_response(&server, app, &client_id, &secret)
                .await
                .status_code(),
            401
        );
        assert_eq!(
            token_response(&server, app, &client_id, new_secret)
                .await
                .status_code(),
            200
        );
    });
}

#[test]
#[ignore = "requires PostgreSQL — run: cargo test -p ferriskey-api --test client_secret_lifetime_test -- --ignored"]
fn grace_window_uses_realm_default_and_cannot_bypass_expired_current_secret() {
    let app = sealed_app();
    rt().block_on(async {
        let server = app.server();
        let token = app.admin_token(&server).await;

        // Configure realm default grace = 3600s and realm lifetime = 1800s.
        let updated = update_realm_settings(
            &server,
            app,
            &token,
            json!({
                "client_secret_lifetime_secs": 1_800,
                "client_secret_default_grace_secs": 3_600,
            }),
        )
        .await;
        assert_eq!(updated.status_code(), 200, "{}", updated.text());

        let (id, client_id, first, _) =
            create_confidential_client(&server, app, &token, json!({})).await;

        // Rotate omitting grace_period_secs -> uses realm default (3600s), clamped to new secret_expires_at (1800s).
        let rotated = rotate(&server, app, &token, id, json!({})).await;
        assert_eq!(rotated.status_code(), 200, "{}", rotated.text());
        let body: Value = rotated.json();
        let second = body["client_secret"]
            .as_str()
            .expect("second secret")
            .to_string();
        let secret_exp: DateTime<Utc> = body["secret_expires_at"]
            .as_str()
            .expect("secret_expires_at")
            .parse()
            .expect("rfc3339");
        let prev_exp: DateTime<Utc> = body["previous_secret_expires_at"]
            .as_str()
            .expect("previous_secret_expires_at")
            .parse()
            .expect("rfc3339");
        assert!(
            prev_exp <= secret_exp,
            "previous_secret_expires_at ({prev_exp}) must be clamped to secret_expires_at ({secret_exp})"
        );

        // Both work during grace window.
        assert_eq!(
            token_response(&server, app, &client_id, &first)
                .await
                .status_code(),
            200
        );
        assert_eq!(
            token_response(&server, app, &client_id, &second)
                .await
                .status_code(),
            200
        );

        // Reveal endpoint exposes secret_expires_at next to previous_secret.
        let revealed: Value = server
            .get(&app.path(&format!("/clients/{id}/client-secret")))
            .authorization_bearer(&token)
            .await
            .json();
        assert!(revealed["secret_expires_at"].is_string(), "{revealed}");
        assert_eq!(revealed["previous_secret"]["client_secret"], first.as_str());

        // Explicit grace_period_secs = 0 overrides realm default and cuts off immediately.
        let cut = rotate(&server, app, &token, id, json!({ "grace_period_secs": 0 })).await;
        assert_eq!(cut.status_code(), 200, "{}", cut.text());
        let cut_body: Value = cut.json();
        assert!(
            cut_body["previous_secret_expires_at"].is_null(),
            "{cut_body}"
        );
        let third = cut_body["client_secret"]
            .as_str()
            .expect("third secret")
            .to_string();
        assert_eq!(
            token_response(&server, app, &client_id, &second)
                .await
                .status_code(),
            401
        );
        assert_eq!(
            token_response(&server, app, &client_id, &third)
                .await
                .status_code(),
            200
        );

        // Rotate again with grace so previous_secret exists, then expire current secret only.
        let rotated2 = rotate(&server, app, &token, id, json!({ "grace_period_secs": 600 })).await;
        assert_eq!(rotated2.status_code(), 200, "{}", rotated2.text());
        let fourth = rotated2.json::<Value>()["client_secret"]
            .as_str()
            .expect("fourth secret")
            .to_string();

        sqlx::query(
            "UPDATE clients SET secret_expires_at = NOW() - interval '5 seconds', previous_secret_expires_at = (NOW() AT TIME ZONE 'UTC') + interval '10 minutes' WHERE id = $1",
        )
        .bind(id)
        .execute(&app.pool)
        .await
        .expect("expire current while leaving previous future");

        // Neither current nor previous secret may authenticate once current is expired.
        assert_eq!(
            token_response(&server, app, &client_id, &fourth)
                .await
                .status_code(),
            401
        );
        assert_eq!(
            token_response(&server, app, &client_id, &third)
                .await
                .status_code(),
            401
        );

        // Restore realm settings so other tests on the shared sealed_app start clean.
        let reset = update_realm_settings(
            &server,
            app,
            &token,
            json!({
                "client_secret_lifetime_secs": null,
                "client_secret_default_grace_secs": null,
            }),
        )
        .await;
        assert_eq!(reset.status_code(), 200, "{}", reset.text());
    });
}

#[test]
#[ignore = "requires PostgreSQL — run: cargo test -p ferriskey-api --test client_secret_lifetime_test -- --ignored"]
fn realm_policy_first_save_and_per_client_overrides_and_validation() {
    rt().block_on(async {
        let app = master_instance(SEALING_KEYS).await;
        let server = app.server();
        let token = app.admin_token(&server).await;

        // Create 3 confidential clients before any realm policy exists:
        // 1. inheriting client (secret_lifetime_secs = null, secret_expires_at = null)
        // 2. exempt client (secret_lifetime_secs = 0 -> never expires)
        // 3. custom client (secret_lifetime_secs = 7200 -> already has secret_expires_at)
        let (inherit_id, _, _, inherit_created) =
            create_confidential_client(&server, &app, &token, json!({})).await;
        assert!(inherit_created["secret_expires_at"].is_null());

        let (exempt_id, _, _, exempt_created) =
            create_confidential_client(&server, &app, &token, json!({ "secret_lifetime_secs": 0 }))
                .await;
        assert!(exempt_created["secret_expires_at"].is_null());
        assert_eq!(exempt_created["secret_lifetime_secs"], 0);

        let (custom_id, _, _, custom_created) = create_confidential_client(
            &server,
            &app,
            &token,
            json!({ "secret_lifetime_secs": 7_200 }),
        )
        .await;
        let original_custom_exp = custom_created["secret_expires_at"]
            .as_str()
            .expect("custom expiry")
            .to_string();

        // Public client must reject secret_lifetime_secs override on create and update.
        let public_create = server
            .post(&app.path("/clients"))
            .authorization_bearer(&token)
            .json(&json!({
                "client_id": format!("pub-{}", Uuid::new_v4().simple()),
                "name": "pub",
                "client_type": "public",
                "public_client": true,
                "enabled": true,
                "secret_lifetime_secs": 3_600,
            }))
            .await;
        assert_eq!(public_create.status_code(), 400, "{}", public_create.text());
        assert_eq!(
            public_create.json::<Value>()["reason"],
            "invalid_secret_lifetime"
        );

        let public_client = app.client(ClientSpec::public()).await;
        let public_patch = server
            .patch(&app.path(&format!("/clients/{}", public_client.id)))
            .authorization_bearer(&token)
            .json(&json!({ "secret_lifetime_secs": 3_600 }))
            .await;
        assert_eq!(public_patch.status_code(), 400, "{}", public_patch.text());
        assert_eq!(
            public_patch.json::<Value>()["reason"],
            "invalid_secret_lifetime"
        );

        // Invalid bounds on realm settings are rejected.
        for bad_lifetime in [0_i64, -1, 315_360_001] {
            let res = update_realm_settings(
                &server,
                &app,
                &token,
                json!({ "client_secret_lifetime_secs": bad_lifetime }),
            )
            .await;
            assert_eq!(res.status_code(), 400, "{bad_lifetime}: {}", res.text());
            assert_eq!(res.json::<Value>()["reason"], "invalid_secret_lifetime");
        }
        for bad_grace in [-1_i64, 2_592_001] {
            let res = update_realm_settings(
                &server,
                &app,
                &token,
                json!({ "client_secret_default_grace_secs": bad_grace }),
            )
            .await;
            assert_eq!(res.status_code(), 400, "{bad_grace}: {}", res.text());
            assert_eq!(res.json::<Value>()["reason"], "invalid_secret_grace_period");
        }

        // First realm policy save: sets secret_expires_at on inheriting client,
        // leaves exempt (0), custom (already had expiry), and public clients untouched.
        let saved = update_realm_settings(
            &server,
            &app,
            &token,
            json!({
                "client_secret_lifetime_secs": 86_400,
                "dcr_enabled": true,
            }),
        )
        .await;
        assert_eq!(saved.status_code(), 200, "{}", saved.text());

        let inherit_after: Value = server
            .get(&app.path(&format!("/clients/{inherit_id}")))
            .authorization_bearer(&token)
            .await
            .json();
        assert!(
            inherit_after["data"]["secret_expires_at"].is_string(),
            "existing inheriting client should receive expiry on first policy save: {inherit_after}"
        );

        let exempt_after: Value = server
            .get(&app.path(&format!("/clients/{exempt_id}")))
            .authorization_bearer(&token)
            .await
            .json();
        assert!(
            exempt_after["data"]["secret_expires_at"].is_null(),
            "exempt client (0) must stay without expiry: {exempt_after}"
        );

        let custom_after: Value = server
            .get(&app.path(&format!("/clients/{custom_id}")))
            .authorization_bearer(&token)
            .await
            .json();
        assert_eq!(
            custom_after["data"]["secret_expires_at"]
                .as_str()
                .expect("custom expiry"),
            original_custom_exp,
            "existing custom expiry must not be overwritten"
        );

        // PATCH client override: setting secret_lifetime_secs = 0 clears secret_expires_at.
        let patched_never = server
            .patch(&app.path(&format!("/clients/{inherit_id}")))
            .authorization_bearer(&token)
            .json(&json!({ "secret_lifetime_secs": 0 }))
            .await;
        assert_eq!(patched_never.status_code(), 200, "{}", patched_never.text());
        let patched_body: Value = patched_never.json();
        assert_eq!(patched_body["data"]["secret_lifetime_secs"], 0);
        assert!(patched_body["data"]["secret_expires_at"].is_null());

        // PATCH back to null (inherit realm policy) re-applies expiry.
        let patched_inherit = server
            .patch(&app.path(&format!("/clients/{inherit_id}")))
            .authorization_bearer(&token)
            .json(&json!({ "secret_lifetime_secs": null }))
            .await;
        assert_eq!(
            patched_inherit.status_code(),
            200,
            "{}",
            patched_inherit.text()
        );
        let inherit_again: Value = patched_inherit.json();
        assert!(inherit_again["data"]["secret_lifetime_secs"].is_null());
        assert!(inherit_again["data"]["secret_expires_at"].is_string());

        // DCR confidential client receives secret_expires_at and reports client_secret_expires_at as Unix timestamp.
        let dcr = server
            .post(&app.path("/clients/register"))
            .json(&json!({
                "client_name": "dcr-confidential",
                "redirect_uris": [CALLBACK],
                "token_endpoint_auth_method": "client_secret_basic",
            }))
            .await;
        assert_eq!(dcr.status_code(), 201, "{}", dcr.text());
        let dcr_body: Value = dcr.json();
        let dcr_exp = dcr_body["client_secret_expires_at"]
            .as_i64()
            .expect("client_secret_expires_at unix timestamp");
        assert!(
            dcr_exp > Utc::now().timestamp(),
            "DCR confidential client should expire in the future: {dcr_body}"
        );
    });
}

#[test]
#[ignore = "requires PostgreSQL — run: cargo test -p ferriskey-api --test client_secret_lifetime_test -- --ignored"]
fn realm_transfer_preserves_client_secret_lifetime_and_expiry() {
    rt().block_on(async {
        let source = master_instance(SEALING_KEYS).await;
        let target =
            master_instance("target-ring:ICEiIyQlJicoKSorLC0uLzAxMjM0NTY3ODk6Ozw9Pj8=").await;

        let source_server = source.server();
        let target_server = target.server();
        let source_token = source.admin_token(&source_server).await;
        let target_token = target.admin_token(&target_server).await;

        let realm_name = format!("move-secret-{}", Uuid::new_v4().simple());
        let created_realm = source_server
            .post("/realms")
            .authorization_bearer(&source_token)
            .json(&json!({ "name": realm_name }))
            .await;
        assert_eq!(created_realm.status_code(), 201, "{}", created_realm.text());

        let updated = source_server
            .put(&format!("/realms/{realm_name}/settings"))
            .authorization_bearer(&source_token)
            .json(&json!({
                "client_secret_lifetime_secs": 7_776_000,
                "client_secret_default_grace_secs": 86_400,
            }))
            .await;
        assert_eq!(updated.status_code(), 200, "{}", updated.text());

        let client_id = format!("moved-client-{}", Uuid::new_v4().simple());
        let created_client = source_server
            .post(&format!("/realms/{realm_name}/clients"))
            .authorization_bearer(&source_token)
            .json(&json!({
                "client_id": client_id,
                "name": "moved",
                "client_type": "confidential",
                "protocol": "openid-connect",
                "public_client": false,
                "service_account_enabled": true,
                "enabled": true,
                "secret_lifetime_secs": 86_400,
            }))
            .await;
        assert_eq!(
            created_client.status_code(),
            201,
            "{}",
            created_client.text()
        );
        let client_body: Value = created_client.json();
        let id = client_body["id"].as_str().expect("id").to_string();
        let secret = client_body["client_secret"]
            .as_str()
            .expect("secret")
            .to_string();
        let expected_expires_at = client_body["secret_expires_at"]
            .as_str()
            .expect("secret_expires_at")
            .to_string();

        let passphrase = "transfer-passphrase-for-secret-lifetime";
        let exported = source_server
            .post(&format!("/realms/{realm_name}/export"))
            .authorization_bearer(&source_token)
            .add_header(
                PASSPHRASE_HEADER,
                HeaderValue::from_str(passphrase).expect("header"),
            )
            .await;
        assert_eq!(exported.status_code(), 200, "{}", exported.text());
        let bundle = exported.into_bytes();

        let imported = target_server
            .post("/realms/import")
            .authorization_bearer(&target_token)
            .add_header(
                PASSPHRASE_HEADER,
                HeaderValue::from_str(passphrase).expect("header"),
            )
            .content_type("application/vnd.ferriskey.realm-bundle")
            .bytes(bundle)
            .await;
        assert_eq!(imported.status_code(), 201, "{}", imported.text());

        let target_realm: Value = target_server
            .get(&format!("/realms/{realm_name}"))
            .authorization_bearer(&target_token)
            .await
            .json();
        assert_eq!(
            target_realm["settings"]["client_secret_lifetime_secs"],
            7_776_000
        );
        assert_eq!(
            target_realm["settings"]["client_secret_default_grace_secs"],
            86_400
        );

        let target_client: Value = target_server
            .get(&format!("/realms/{realm_name}/clients/{id}"))
            .authorization_bearer(&target_token)
            .await
            .json();
        assert_eq!(target_client["data"]["secret_lifetime_secs"], 86_400);
        assert_eq!(
            target_client["data"]["secret_expires_at"],
            expected_expires_at.as_str()
        );

        // Client secret still authenticates on the target instance.
        let tok = target_server
            .post(&format!(
                "/realms/{realm_name}/protocol/openid-connect/token"
            ))
            .form(&[
                ("grant_type", "client_credentials"),
                ("client_id", client_id.as_str()),
                ("client_secret", secret.as_str()),
            ])
            .await;
        assert_eq!(tok.status_code(), 200, "{}", tok.text());
    });
}

#[test]
#[ignore = "requires PostgreSQL — run: cargo test -p ferriskey-api --test client_secret_lifetime_test -- --ignored"]
fn patch_secret_lifetime_never_resurrects_expired_secret_and_preserves_token_lifetimes() {
    let app = sealed_app();
    rt().block_on(async {
        let server = app.server();
        let token = app.admin_token(&server).await;

        let (id, client_id, secret, _) = create_confidential_client(
            &server,
            app,
            &token,
            json!({ "secret_lifetime_secs": 3_600 }),
        )
        .await;

        // Configure token lifetime overrides on the client.
        let set_tokens = server
            .patch(&app.path(&format!("/clients/{id}")))
            .authorization_bearer(&token)
            .json(&json!({
                "access_token_lifetime": 60,
                "refresh_token_lifetime": 1_200,
                "id_token_lifetime": 120,
                "temporary_token_lifetime": 90,
            }))
            .await;
        assert_eq!(set_tokens.status_code(), 200, "{}", set_tokens.text());
        let set_body: Value = set_tokens.json();
        assert_eq!(set_body["data"]["access_token_lifetime"], 60);
        assert_eq!(set_body["data"]["refresh_token_lifetime"], 1_200);
        assert_eq!(set_body["data"]["id_token_lifetime"], 120);
        assert_eq!(set_body["data"]["temporary_token_lifetime"], 90);

        // PATCHing secret_lifetime_secs must preserve all 4 token lifetime overrides.
        let patch_secret = server
            .patch(&app.path(&format!("/clients/{id}")))
            .authorization_bearer(&token)
            .json(&json!({ "secret_lifetime_secs": 7_200 }))
            .await;
        assert_eq!(patch_secret.status_code(), 200, "{}", patch_secret.text());
        let patch_body: Value = patch_secret.json();
        assert_eq!(patch_body["data"]["secret_lifetime_secs"], 7_200);
        assert_eq!(patch_body["data"]["access_token_lifetime"], 60);
        assert_eq!(patch_body["data"]["refresh_token_lifetime"], 1_200);
        assert_eq!(patch_body["data"]["id_token_lifetime"], 120);
        assert_eq!(patch_body["data"]["temporary_token_lifetime"], 90);

        // Explicit null still clears an individual token lifetime while preserving the others.
        let clear_access = server
            .patch(&app.path(&format!("/clients/{id}")))
            .authorization_bearer(&token)
            .json(&json!({ "access_token_lifetime": null }))
            .await;
        assert_eq!(clear_access.status_code(), 200, "{}", clear_access.text());
        let cleared_body: Value = clear_access.json();
        assert!(cleared_body["data"]["access_token_lifetime"].is_null());
        assert_eq!(cleared_body["data"]["refresh_token_lifetime"], 1_200);

        // Expire the current secret in PostgreSQL.
        sqlx::query(
            "UPDATE clients SET secret_expires_at = NOW() - interval '10 seconds' WHERE id = $1",
        )
        .bind(id)
        .execute(&app.pool)
        .await
        .expect("expire secret");

        let before_patch: Value = server
            .get(&app.path(&format!("/clients/{id}")))
            .authorization_bearer(&token)
            .await
            .json();
        let expired_ts = before_patch["data"]["secret_expires_at"]
            .as_str()
            .expect("expired secret_expires_at")
            .to_string();

        // Attempting to disable expiry (0) or extend it on an already-expired secret
        // must NOT resurrect it; authentication must remain refused until rotated.
        let try_disable = server
            .patch(&app.path(&format!("/clients/{id}")))
            .authorization_bearer(&token)
            .json(&json!({ "secret_lifetime_secs": 0 }))
            .await;
        assert_eq!(try_disable.status_code(), 200, "{}", try_disable.text());
        let disable_body: Value = try_disable.json();
        assert_eq!(disable_body["data"]["secret_lifetime_secs"], 0);
        assert_eq!(
            disable_body["data"]["secret_expires_at"],
            expired_ts.as_str(),
            "expired secret_expires_at must not be cleared by PATCH"
        );

        let rejected = token_response(&server, app, &client_id, &secret).await;
        assert_eq!(rejected.status_code(), 401, "{}", rejected.text());
        assert_eq!(rejected.json::<Value>()["error"], "invalid_client");

        // Rotating restores authentication and applies the new lifetime override (0 => never expires).
        let rotated = rotate(&server, app, &token, id, json!({})).await;
        assert_eq!(rotated.status_code(), 200, "{}", rotated.text());
        let rotated_body: Value = rotated.json();
        assert!(
            rotated_body["secret_expires_at"].is_null(),
            "{rotated_body}"
        );
        assert!(
            rotated_body["previous_secret_expires_at"].is_null(),
            "{rotated_body}"
        );
        let new_secret = rotated_body["client_secret"].as_str().expect("new secret");
        assert_eq!(
            token_response(&server, app, &client_id, new_secret)
                .await
                .status_code(),
            200
        );
    });
}

#[test]
#[ignore = "requires PostgreSQL — run: cargo test -p ferriskey-api --test client_secret_lifetime_test -- --ignored"]
fn stale_realm_cache_still_enforces_authoritative_db_policy_and_clamps_grace() {
    let app = cached_app();
    rt().block_on(async {
        let server = app.server();
        let token = app.admin_token(&server).await;

        // Warm the local realm settings cache with no policy (NULL).
        let clear = update_realm_settings(
            &server,
            app,
            &token,
            json!({
                "client_secret_lifetime_secs": null,
                "client_secret_default_grace_secs": null,
            }),
        )
        .await;
        assert_eq!(clear.status_code(), 200, "{}", clear.text());

        let warmed = server
            .get(&format!("/realms/{}", app.realm))
            .authorization_bearer(&token)
            .await;
        assert_eq!(warmed.status_code(), 200);

        // Simulate another instance activating a realm policy directly in PostgreSQL
        // while this instance still holds the cached NULL policy.
        sqlx::query(
            "UPDATE realm_settings \
             SET client_secret_lifetime_secs = 7200, client_secret_default_grace_secs = 600 \
             WHERE realm_id = (SELECT id FROM realms WHERE name = $1)",
        )
        .bind(&app.realm)
        .execute(&app.pool)
        .await
        .expect("update realm_settings directly in DB");

        // Creating a confidential client must read the authoritative DB policy
        // and persist a non-null secret_expires_at despite the stale cache.
        let (id, _client_id, _secret, created) =
            create_confidential_client(&server, app, &token, json!({})).await;
        assert!(
            created["secret_expires_at"].is_string(),
            "stale realm cache must not produce NULL secret_expires_at: {created}"
        );

        // Shorten current secret expiry to 60s in DB, then rotate with default grace (600s).
        // Previous secret expiry must be clamped to <= old secret expiry (~60s, not 600s).
        sqlx::query(
            "UPDATE clients SET secret_expires_at = NOW() + interval '60 seconds' WHERE id = $1",
        )
        .bind(id)
        .execute(&app.pool)
        .await
        .expect("shorten secret_expires_at");

        let before_rotate: Value = server
            .get(&app.path(&format!("/clients/{id}")))
            .authorization_bearer(&token)
            .await
            .json();
        let old_expires_at: DateTime<Utc> = before_rotate["data"]["secret_expires_at"]
            .as_str()
            .expect("old secret_expires_at")
            .parse()
            .expect("rfc3339");

        let rotated = rotate(&server, app, &token, id, json!({})).await;
        assert_eq!(rotated.status_code(), 200, "{}", rotated.text());
        let rotated_body: Value = rotated.json();
        assert!(
            rotated_body["secret_expires_at"].is_string(),
            "rotated secret must inherit authoritative DB lifetime: {rotated_body}"
        );
        let prev_expires_at: DateTime<Utc> = rotated_body["previous_secret_expires_at"]
            .as_str()
            .expect("clamped previous_secret_expires_at")
            .parse()
            .expect("rfc3339");
        assert!(
            prev_expires_at <= old_expires_at + chrono::Duration::seconds(1),
            "previous_secret_expires_at ({prev_expires_at}) must not outlive old_expires_at ({old_expires_at})"
        );

        // Reset realm settings so sibling tests on cached_app() start clean.
        let reset = update_realm_settings(
            &server,
            app,
            &token,
            json!({
                "client_secret_lifetime_secs": null,
                "client_secret_default_grace_secs": null,
            }),
        )
        .await;
        assert_eq!(reset.status_code(), 200, "{}", reset.text());
    });
}
