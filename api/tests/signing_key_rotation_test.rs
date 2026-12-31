mod common;

use axum_test::TestServer;
use common::{TestApp, app, password_grant, rt};
use ferriskey_security::jwt::{
    algorithm::SigningAlgorithm,
    entities::JwtKeyPair,
    token::{JWT_TYP, UnsignedToken},
};
use serde_json::Value;
use uuid::Uuid;

const PASSWORD: &str = "Str0ng!P@ssword#2024";

fn kid_of(token: &str) -> String {
    jsonwebtoken::decode_header(token)
        .expect("jwt header")
        .kid
        .expect("kid in header")
}

async fn published_kids(server: &TestServer, app: &TestApp) -> Vec<String> {
    let jwks: Value = server.get(&app.oidc("certs")).await.json();
    jwks["keys"]
        .as_array()
        .expect("jwks keys")
        .iter()
        .map(|key| key["kid"].as_str().expect("kid").to_string())
        .collect()
}

async fn listed_keys(server: &TestServer, app: &TestApp, token: &str) -> axum_test::TestResponse {
    server
        .get(&app.path("/keys"))
        .authorization_bearer(token)
        .await
}

fn status_of(keys: &Value, kid: &str) -> String {
    keys["data"]
        .as_array()
        .expect("listed keys")
        .iter()
        .find(|key| key["kid"] == kid)
        .and_then(|key| key["status"].as_str())
        .unwrap_or_else(|| panic!("{kid} is not listed: {keys}"))
        .to_string()
}

async fn security_events(app: &TestApp, event_type: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM security_events WHERE realm_id = $1 AND event_type = $2",
    )
    .bind(app.realm_id)
    .bind(event_type)
    .fetch_one(&app.pool)
    .await
    .expect("count security events")
}

#[test]
#[ignore = "requires PostgreSQL — run: cargo test -p ferriskey-api --test signing_key_rotation_test -- --ignored"]
fn a_rotated_key_keeps_verifying_until_it_is_revoked() {
    let app = app();
    rt().block_on(async {
        let server = app.server();
        let first_token = app.admin_token(&server).await;
        let first_kid = kid_of(&first_token);

        let user = app.user(&server, PASSWORD).await;
        let user_token = password_grant(
            &server,
            app,
            common::ADMIN_CLIENT_ID,
            None,
            &user.username,
            PASSWORD,
        )
        .await
        .json::<Value>()["access_token"]
            .as_str()
            .expect("user access token")
            .to_string();
        let refused = server
            .post(&app.path("/keys/rotate"))
            .authorization_bearer(&user_token)
            .await;
        assert_eq!(refused.status_code(), 403, "{}", refused.text());

        let rotated = server
            .post(&app.path("/keys/rotate"))
            .authorization_bearer(&first_token)
            .await;
        assert_eq!(rotated.status_code(), 201, "{}", rotated.text());
        let rotated: Value = rotated.json();
        let second_kid = rotated["data"]["kid"]
            .as_str()
            .expect("new kid")
            .to_string();
        assert_ne!(second_kid, first_kid);
        assert_eq!(rotated["data"]["status"], "active");

        assert_eq!(
            published_kids(&server, app).await,
            vec![second_kid.clone(), first_kid.clone()]
        );

        let still_valid = listed_keys(&server, app, &first_token).await;
        assert_eq!(still_valid.status_code(), 200, "{}", still_valid.text());
        let keys: Value = still_valid.json();
        assert_eq!(status_of(&keys, &first_kid), "passive");
        assert_eq!(status_of(&keys, &second_kid), "active");

        let second_token = app.admin_token(&server).await;
        assert_eq!(kid_of(&second_token), second_kid);

        let revoked = server
            .post(&app.path(&format!("/keys/{first_kid}/revoke")))
            .authorization_bearer(&second_token)
            .await;
        assert_eq!(revoked.status_code(), 200, "{}", revoked.text());
        assert_eq!(revoked.json::<Value>()["data"]["status"], "revoked");

        let rejected = listed_keys(&server, app, &first_token).await;
        assert_eq!(rejected.status_code(), 401, "{}", rejected.text());
        assert_eq!(published_kids(&server, app).await, vec![second_kid.clone()]);
        assert_eq!(
            listed_keys(&server, app, &second_token).await.status_code(),
            200
        );

        let unknown = server
            .post(&app.path(&format!("/keys/{}/revoke", Uuid::new_v4())))
            .authorization_bearer(&second_token)
            .await;
        assert_eq!(unknown.status_code(), 404, "{}", unknown.text());

        assert_eq!(security_events(app, "signing_key_rotated").await, 1);
        assert_eq!(security_events(app, "signing_key_revoked").await, 1);
    });
}

#[test]
#[ignore = "requires PostgreSQL — run: cargo test -p ferriskey-api --test signing_key_rotation_test -- --ignored"]
fn spec_2098_8_tokens_are_signed_with_rs256_beside_a_newer_es256_key() {
    let app = common::sealed_app();
    rt().block_on(async {
        let server = app.server();
        let admin = app.admin_token(&server).await;
        let (private, public) = JwtKeyPair::generate(SigningAlgorithm::Es256).expect("es256");
        let es256 = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO jwt_keys (id, realm_id, private_key, public_key, created_at, algorithm) \
             VALUES ($1, $2, $3, $4, NOW() + interval '1 hour', 'ES256')",
        )
        .bind(es256)
        .bind(app.realm_id)
        .bind(private)
        .bind(public)
        .execute(&app.pool)
        .await
        .expect("insert the es256 key");
        let rotated = server
            .post(&app.path("/keys/rotate"))
            .authorization_bearer(&admin)
            .await;
        assert_eq!(rotated.status_code(), 201, "{}", rotated.text());
        let rs256 = rotated.json::<Value>()["data"]["kid"]
            .as_str()
            .expect("kid")
            .to_string();

        let user = app.user(&server, PASSWORD).await;
        let tokens: Value = password_grant(
            &server,
            app,
            common::ADMIN_CLIENT_ID,
            None,
            &user.username,
            PASSWORD,
        )
        .await
        .json();
        for name in ["access_token", "refresh_token", "id_token"] {
            let token = tokens[name]
                .as_str()
                .unwrap_or_else(|| panic!("{name}: {tokens}"));
            let header = jsonwebtoken::decode_header(token).expect("jwt header");
            assert_eq!(header.alg, jsonwebtoken::Algorithm::RS256, "{name}");
            assert_eq!(header.kid.as_deref(), Some(rs256.as_str()), "{name}");
        }

        let profile = server
            .get(&app.path("/users/me"))
            .authorization_bearer(tokens["access_token"].as_str().expect("access token"))
            .await;
        assert_eq!(profile.status_code(), 200, "{}", profile.text());
        let published = published_kids(&server, app).await;
        assert_eq!(published[..2], [rs256, es256.to_string()]);
    });
}

#[test]
#[ignore = "requires PostgreSQL — run: cargo test -p ferriskey-api --test signing_key_rotation_test -- --ignored"]
fn spec_2099_7_the_api_accepts_a_token_of_every_active_key_under_its_own_algorithm_only() {
    let app = common::forwarded_app();
    rt().block_on(async {
        let server = app.server();
        let admin = app.admin_token(&server).await;
        let claims = common::decode_unverified(&admin);
        let mut keys = Vec::new();
        for algorithm in [
            SigningAlgorithm::Ps256,
            SigningAlgorithm::Es256,
            SigningAlgorithm::EdDsa,
        ] {
            let (private, public) = JwtKeyPair::generate(algorithm).expect("generate");
            let kid = Uuid::new_v4();
            let key = JwtKeyPair::from_pem(algorithm, &private, &public, None, app.realm_id, kid)
                .expect("load");
            sqlx::query(
                "INSERT INTO jwt_keys (id, realm_id, private_key, public_key, created_at, algorithm) \
                 VALUES ($1, $2, $3, $4, NOW(), $5)",
            )
            .bind(kid)
            .bind(app.realm_id)
            .bind(private)
            .bind(public)
            .bind(algorithm.as_str())
            .execute(&app.pool)
            .await
            .expect("insert the key");
            keys.push(key);
        }
        let rotated = server
            .post(&app.path("/keys/rotate"))
            .authorization_bearer(&admin)
            .await;
        assert_eq!(rotated.status_code(), 201, "{}", rotated.text());

        for key in &keys {
            let token = key
                .token(JWT_TYP, &claims)
                .and_then(UnsignedToken::sign)
                .expect("sign");
            let accepted = listed_keys(&server, app, &token).await;
            assert_eq!(
                accepted.status_code(),
                200,
                "{}: {}",
                key.algorithm,
                accepted.text()
            );
        }

        let ps256 = &keys[0];
        let mut header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::RS256);
        header.kid = Some(ps256.id.to_string());
        let mismatched = jsonwebtoken::encode(
            &header,
            &claims,
            &jsonwebtoken::EncodingKey::from_rsa_pem(ps256.private_key.as_bytes())
                .expect("encoding key"),
        )
        .expect("sign with another algorithm");
        let refused = listed_keys(&server, app, &mismatched).await;
        assert_eq!(refused.status_code(), 401, "{}", refused.text());
    });
}

async fn user_tokens(server: &TestServer, app: &TestApp, username: &str) -> Value {
    let response = password_grant(
        server,
        app,
        common::ADMIN_CLIENT_ID,
        None,
        username,
        PASSWORD,
    )
    .await;
    assert_eq!(response.status_code(), 200, "{}", response.text());
    response.json()
}

fn token_of<'a>(tokens: &'a Value, name: &str) -> &'a str {
    tokens[name]
        .as_str()
        .unwrap_or_else(|| panic!("{name}: {tokens}"))
}

fn algorithm_of(token: &str) -> jsonwebtoken::Algorithm {
    jsonwebtoken::decode_header(token).expect("jwt header").alg
}

fn active_kid(keys: &Value, algorithm: &str) -> String {
    keys["data"]
        .as_array()
        .expect("listed keys")
        .iter()
        .find(|key| key["algorithm"] == algorithm && key["status"] == "active")
        .and_then(|key| key["kid"].as_str())
        .unwrap_or_else(|| panic!("no active {algorithm} key: {keys}"))
        .to_string()
}

async fn advertised(server: &TestServer, app: &TestApp) -> [Value; 2] {
    let oidc: Value = server
        .get(&app.path("/.well-known/openid-configuration"))
        .await
        .json();
    let oauth: Value = server
        .get(&format!(
            "/.well-known/oauth-authorization-server/realms/{}",
            app.realm
        ))
        .await
        .json();

    [oidc, oauth].map(|document| document["id_token_signing_alg_values_supported"].clone())
}

#[test]
#[ignore = "requires PostgreSQL — run: cargo test -p ferriskey-api --test signing_key_rotation_test -- --ignored"]
fn spec_2100_the_realm_algorithm_signs_new_tokens_and_keeps_the_old_ones() {
    let app = common::cached_app();
    rt().block_on(the_realm_algorithm_signs_new_tokens(app));
}

#[test]
#[ignore = "requires PostgreSQL — run: cargo test -p ferriskey-api --test signing_key_rotation_test -- --ignored"]
fn the_realm_algorithm_applies_at_once_without_the_config_cache() {
    rt().block_on(async {
        let app = common::master_instance("").await;
        the_realm_algorithm_signs_new_tokens(&app).await;
    });
}

async fn the_realm_algorithm_signs_new_tokens(app: &TestApp) {
    use jsonwebtoken::Algorithm::{ES256, RS256};
    use serde_json::json;

    let server = app.server();
    let admin = app.admin_token(&server).await;
    let user = app.user(&server, PASSWORD).await;
    let before = user_tokens(&server, app, &user.username).await;
    assert_eq!(algorithm_of(token_of(&before, "access_token")), RS256);
    assert_eq!(
        advertised(&server, app).await,
        [json!(["RS256"]), json!(["RS256"])]
    );

    for unknown in ["RSA256", "HS256", "es256", ""] {
        let refused = server
            .put(&app.path("/settings"))
            .authorization_bearer(&admin)
            .json(&json!({ "default_signing_algorithm": unknown }))
            .await;
        assert_eq!(
            refused.status_code(),
            400,
            "{unknown:?}: {}",
            refused.text()
        );
    }

    let chosen = server
        .put(&app.path("/settings"))
        .authorization_bearer(&admin)
        .json(&json!({ "default_signing_algorithm": "ES256" }))
        .await;
    assert!(chosen.status_code().is_success(), "{}", chosen.text());

    let listed: Value = listed_keys(&server, app, &admin).await.json();
    active_kid(&listed, "ES256");
    active_kid(&listed, "RS256");
    assert_eq!(
        advertised(&server, app).await,
        [json!(["RS256", "ES256"]), json!(["RS256", "ES256"])]
    );
    let after = user_tokens(&server, app, &user.username).await;
    for name in ["access_token", "refresh_token", "id_token"] {
        assert_eq!(algorithm_of(token_of(&after, name)), ES256, "{name}");
    }

    for tokens in [&before, &after] {
        let profile = server
            .get(&app.path("/users/me"))
            .authorization_bearer(token_of(tokens, "access_token"))
            .await;
        assert_eq!(profile.status_code(), 200, "{}", profile.text());
        let refreshed = common::refresh(
            &server,
            app,
            common::ADMIN_CLIENT_ID,
            None,
            token_of(tokens, "refresh_token"),
        )
        .await;
        assert_eq!(refreshed.status_code(), 200, "{}", refreshed.text());
        let refreshed: Value = refreshed.json();
        assert_eq!(algorithm_of(token_of(&refreshed, "access_token")), ES256);
    }

    let keys: Value = listed_keys(&server, app, &admin).await.json();
    let rotate = async |query: &str| {
        let rotated = server
            .post(&app.path(&format!("/keys/rotate{query}")))
            .authorization_bearer(&admin)
            .await;
        assert_eq!(rotated.status_code(), 201, "{}", rotated.text());
        let rotated: Value = rotated.json();
        let all: Value = listed_keys(&server, app, &admin).await.json();
        (rotated["data"]["algorithm"].clone(), all)
    };

    let (algorithm, default_rotated) = rotate("").await;
    assert_eq!(algorithm, "ES256");
    assert_ne!(
        active_kid(&default_rotated, "ES256"),
        active_kid(&keys, "ES256")
    );
    assert_eq!(
        active_kid(&default_rotated, "RS256"),
        active_kid(&keys, "RS256")
    );
    let signed = user_tokens(&server, app, &user.username).await;
    for name in ["access_token", "refresh_token", "id_token"] {
        assert_eq!(
            kid_of(token_of(&signed, name)),
            active_kid(&default_rotated, "ES256"),
            "{name}"
        );
    }

    let (algorithm, rs256_rotated) = rotate("?algorithm=RS256").await;
    assert_eq!(algorithm, "RS256");
    assert_ne!(
        active_kid(&rs256_rotated, "RS256"),
        active_kid(&keys, "RS256")
    );
    assert_eq!(
        active_kid(&rs256_rotated, "ES256"),
        active_kid(&default_rotated, "ES256")
    );

    let unknown = server
        .post(&app.path("/keys/rotate?algorithm=RSA256"))
        .authorization_bearer(&admin)
        .await;
    assert_eq!(unknown.status_code(), 400, "{}", unknown.text());
}
