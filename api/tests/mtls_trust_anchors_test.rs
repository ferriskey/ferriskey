mod common;

use axum_test::{TestResponse, TestServer};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use common::mtls::{TestAuthority, TestCertificate};
use common::{ADMIN_CLIENT_ID, TestApp, app, master_instance, password_grant, rt};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

const PASSWORD: &str = "Str0ng!P@ssword#2024";

fn anchors(app: &TestApp) -> String {
    app.path("/trust-anchors")
}

fn anchor(app: &TestApp, id: &str) -> String {
    app.path(&format!("/trust-anchors/{id}"))
}

fn unique(prefix: &str) -> String {
    format!("{prefix}-{}", Uuid::new_v4().simple())
}

async fn register(
    app: &TestApp,
    server: &TestServer,
    token: &str,
    name: &str,
    pem: &str,
) -> TestResponse {
    server
        .post(&anchors(app))
        .authorization_bearer(token)
        .json(&json!({"name": name, "certificate_pem": pem}))
        .await
}

async fn other_realm(app: &TestApp, server: &TestServer, token: &str) -> TestApp {
    let name = unique("other");
    let created = server
        .post("/realms")
        .authorization_bearer(token)
        .json(&json!({"name": name}))
        .await;
    assert_eq!(
        created.status_code(),
        201,
        "create realm: {}",
        created.text()
    );
    let id = created.json::<Value>()["id"]
        .as_str()
        .expect("realm id")
        .to_string();
    app.realm_view(&name, Uuid::parse_str(&id).expect("realm uuid"))
}

async fn events_about(app: &TestApp, anchor_id: &str) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT event_type FROM security_events WHERE realm_id = $1 AND target_id = $2 ORDER BY event_type",
    )
    .bind(app.realm_id)
    .bind(Uuid::parse_str(anchor_id).expect("anchor id"))
    .fetch_all(&app.pool)
    .await
    .expect("security events of the anchor")
}

fn der_of(pem: &str) -> Vec<u8> {
    let body: String = pem
        .lines()
        .filter(|line| !line.starts_with("-----"))
        .collect();
    STANDARD.decode(body).expect("base64 body")
}

async fn token_for(app: &TestApp, server: &TestServer, username: &str) -> String {
    let response = password_grant(server, app, ADMIN_CLIENT_ID, None, username, PASSWORD).await;
    assert_eq!(response.status_code(), 200, "grant: {}", response.text());
    response.json::<Value>()["access_token"]
        .as_str()
        .expect("access_token")
        .to_string()
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test mtls_trust_anchors_test -- --ignored"]
fn spec_2129_5_create_list_get_delete_round_trip() {
    rt().block_on(async {
        let app = app();
        let server = app.server();
        let admin = app.admin_token(&server).await;
        let authority = TestAuthority::new("Round Trip CA");
        let name = unique("round-trip");

        let created = register(app, &server, &admin, &name, &authority.pem).await;
        assert_eq!(created.status_code(), 201, "create: {}", created.text());
        let body = created.json::<Value>();
        let id = body["id"].as_str().expect("id").to_string();
        assert_eq!(body["name"], name);
        assert_eq!(
            der_of(body["certificate_pem"].as_str().expect("pem")),
            authority.der
        );
        assert_eq!(
            body["thumbprint"],
            URL_SAFE_NO_PAD.encode(Sha256::digest(&authority.der))
        );
        assert!(
            body["subject"]
                .as_str()
                .expect("subject")
                .contains("Round Trip CA")
        );
        for field in ["not_before", "not_after", "created_at", "updated_at"] {
            assert!(body[field].is_string(), "{field} missing in {body}");
        }
        assert_eq!(events_about(app, &id).await, ["trust_anchor_created"]);

        let listed = server.get(&anchors(app)).authorization_bearer(&admin).await;
        assert_eq!(listed.status_code(), 200, "list: {}", listed.text());
        let listed = listed.json::<Value>();
        let data = listed["data"].as_array().expect("data");
        assert!(data.iter().any(|entry| entry["id"] == id.as_str()));

        let fetched = server
            .get(&anchor(app, &id))
            .authorization_bearer(&admin)
            .await;
        assert_eq!(fetched.status_code(), 200, "get: {}", fetched.text());
        assert_eq!(fetched.json::<Value>(), body);

        let deleted = server
            .delete(&anchor(app, &id))
            .authorization_bearer(&admin)
            .await;
        assert_eq!(deleted.status_code(), 200, "delete: {}", deleted.text());
        assert_eq!(
            events_about(app, &id).await,
            ["trust_anchor_created", "trust_anchor_deleted"]
        );

        let gone = server
            .get(&anchor(app, &id))
            .authorization_bearer(&admin)
            .await;
        assert_eq!(gone.status_code(), 404);
        let listed = server
            .get(&anchors(app))
            .authorization_bearer(&admin)
            .await
            .json::<Value>();
        assert!(
            !listed["data"]
                .as_array()
                .expect("data")
                .iter()
                .any(|entry| entry["id"] == id.as_str())
        );
        let again = server
            .delete(&anchor(app, &id))
            .authorization_bearer(&admin)
            .await;
        assert_eq!(again.status_code(), 404);
        assert_eq!(events_about(app, &id).await.len(), 2);
    });
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test mtls_trust_anchors_test -- --ignored"]
fn spec_2129_5_refuses_a_certificate_that_is_not_a_ca() {
    rt().block_on(async {
        let app = app();
        let server = app.server();
        let admin = app.admin_token(&server).await;

        let leaf = TestCertificate::self_signed();
        let response = register(app, &server, &admin, &unique("leaf"), &leaf.pem()).await;
        assert_eq!(response.status_code(), 400, "{}", response.text());

        let garbage = register(app, &server, &admin, &unique("garbage"), "not a pem").await;
        assert_eq!(garbage.status_code(), 400, "{}", garbage.text());
    });
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test mtls_trust_anchors_test -- --ignored"]
fn spec_2129_5_refuses_a_duplicate_in_a_realm_but_not_across_realms() {
    rt().block_on(async {
        let instance = master_instance("").await;
        let app = &instance;
        let server = app.server();
        let admin = app.admin_token(&server).await;
        let authority = TestAuthority::new("Duplicate CA");

        let first = register(app, &server, &admin, &unique("first"), &authority.pem).await;
        assert_eq!(first.status_code(), 201, "{}", first.text());

        let same_certificate =
            register(app, &server, &admin, &unique("second"), &authority.pem).await;
        assert_eq!(
            same_certificate.status_code(),
            409,
            "{}",
            same_certificate.text()
        );

        let name = unique("named");
        let named = register(
            app,
            &server,
            &admin,
            &name,
            &TestAuthority::new("Other").pem,
        )
        .await;
        assert_eq!(named.status_code(), 201, "{}", named.text());
        let same_name = register(
            app,
            &server,
            &admin,
            &name,
            &TestAuthority::new("Third").pem,
        )
        .await;
        assert_eq!(same_name.status_code(), 409, "{}", same_name.text());

        let other = other_realm(app, &server, &admin).await;
        let elsewhere = register(&other, &server, &admin, &unique("first"), &authority.pem).await;
        assert_eq!(elsewhere.status_code(), 201, "{}", elsewhere.text());
    });
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test mtls_trust_anchors_test -- --ignored"]
fn spec_2129_5_an_anchor_is_invisible_through_another_realm() {
    rt().block_on(async {
        let instance = master_instance("").await;
        let app = &instance;
        let server = app.server();
        let admin = app.admin_token(&server).await;
        let authority = TestAuthority::new("Scoped CA");

        let created = register(app, &server, &admin, &unique("scoped"), &authority.pem).await;
        assert_eq!(created.status_code(), 201, "{}", created.text());
        let id = created.json::<Value>()["id"]
            .as_str()
            .expect("id")
            .to_string();

        let other = other_realm(app, &server, &admin).await;

        let read = server
            .get(&anchor(&other, &id))
            .authorization_bearer(&admin)
            .await;
        assert_eq!(read.status_code(), 404, "{}", read.text());

        let removed = server
            .delete(&anchor(&other, &id))
            .authorization_bearer(&admin)
            .await;
        assert_eq!(removed.status_code(), 404, "{}", removed.text());

        let listed = server
            .get(&anchors(&other))
            .authorization_bearer(&admin)
            .await;
        assert_eq!(listed.status_code(), 200, "{}", listed.text());
        let listed = listed.json::<Value>();
        assert!(listed["data"].as_array().expect("data").is_empty());

        let still_there = server
            .get(&anchor(app, &id))
            .authorization_bearer(&admin)
            .await;
        assert_eq!(still_there.status_code(), 200);
    });
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test mtls_trust_anchors_test -- --ignored"]
fn spec_2129_5_a_caller_without_realm_rights_is_forbidden() {
    rt().block_on(async {
        let app = app();
        let server = app.server();
        let admin = app.admin_token(&server).await;
        let authority = TestAuthority::new("Guarded CA");

        let created = register(app, &server, &admin, &unique("guarded"), &authority.pem).await;
        assert_eq!(created.status_code(), 201, "{}", created.text());
        let id = created.json::<Value>()["id"]
            .as_str()
            .expect("id")
            .to_string();

        let user = app.user(&server, PASSWORD).await;
        let token = token_for(app, &server, &user.username).await;

        let refused = register(
            app,
            &server,
            &token,
            &unique("denied"),
            &TestAuthority::new("Denied CA").pem,
        )
        .await;
        assert_eq!(refused.status_code(), 403, "{}", refused.text());

        let removal = server
            .delete(&anchor(app, &id))
            .authorization_bearer(&token)
            .await;
        assert_eq!(removal.status_code(), 403, "{}", removal.text());

        let still_there = server
            .get(&anchor(app, &id))
            .authorization_bearer(&admin)
            .await;
        assert_eq!(still_there.status_code(), 200);
    });
}

async fn register_with(
    app: &TestApp,
    server: &TestServer,
    token: &str,
    body: Value,
) -> TestResponse {
    server
        .post(&anchors(app))
        .authorization_bearer(token)
        .json(&body)
        .await
}

async fn amend(
    app: &TestApp,
    server: &TestServer,
    token: &str,
    id: &str,
    body: Value,
) -> TestResponse {
    server
        .put(&anchor(app, id))
        .authorization_bearer(token)
        .json(&body)
        .await
}

async fn created_id(
    app: &TestApp,
    server: &TestServer,
    token: &str,
    name: &str,
    authority: &TestAuthority,
) -> String {
    let created = register(app, server, token, name, &authority.pem).await;
    assert_eq!(created.status_code(), 201, "{}", created.text());
    created.json::<Value>()["id"]
        .as_str()
        .expect("id")
        .to_string()
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test mtls_trust_anchors_test -- --ignored"]
fn spec_2130_create_stores_the_revocation_settings() {
    rt().block_on(async {
        let app = app();
        let server = app.server();
        let admin = app.admin_token(&server).await;

        let created = register_with(
            app,
            &server,
            &admin,
            json!({
                "name": unique("revocation"),
                "certificate_pem": TestAuthority::new("Revocation CA").pem,
                "crl_url": "http://pki.example/ca.crl",
                "ocsp_url": "http://ocsp.example",
                "accept_unknown_revocation_status": true,
            }),
        )
        .await;
        assert_eq!(created.status_code(), 201, "{}", created.text());
        let body = created.json::<Value>();
        assert_eq!(body["crl_url"], "http://pki.example/ca.crl");
        assert_eq!(body["ocsp_url"], "http://ocsp.example");
        assert_eq!(body["accept_unknown_revocation_status"], true);

        let id = body["id"].as_str().expect("id");
        let fetched = server
            .get(&anchor(app, id))
            .authorization_bearer(&admin)
            .await
            .json::<Value>();
        assert_eq!(fetched, body);

        let plain = created_id(
            app,
            &server,
            &admin,
            &unique("plain"),
            &TestAuthority::new("Plain CA"),
        )
        .await;
        let plain = server
            .get(&anchor(app, &plain))
            .authorization_bearer(&admin)
            .await
            .json::<Value>();
        assert!(plain["crl_url"].is_null());
        assert!(plain["ocsp_url"].is_null());
        assert_eq!(plain["accept_unknown_revocation_status"], false);
    });
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test mtls_trust_anchors_test -- --ignored"]
fn spec_2130_update_sets_changes_and_clears_the_settings() {
    rt().block_on(async {
        let app = app();
        let server = app.server();
        let admin = app.admin_token(&server).await;
        let authority = TestAuthority::new("Update CA");
        let id = created_id(app, &server, &admin, &unique("update"), &authority).await;
        let before = server
            .get(&anchor(app, &id))
            .authorization_bearer(&admin)
            .await
            .json::<Value>();

        let renamed = unique("renamed");
        let set = amend(
            app,
            &server,
            &admin,
            &id,
            json!({
                "name": renamed,
                "crl_url": "https://pki.example/ca.crl",
                "ocsp_url": "https://ocsp.example/",
                "accept_unknown_revocation_status": true,
            }),
        )
        .await;
        assert_eq!(set.status_code(), 200, "{}", set.text());
        let set = set.json::<Value>();
        assert_eq!(set["name"], renamed);
        assert_eq!(set["crl_url"], "https://pki.example/ca.crl");
        assert_eq!(set["ocsp_url"], "https://ocsp.example/");
        assert_eq!(set["accept_unknown_revocation_status"], true);
        for field in [
            "id",
            "certificate_pem",
            "thumbprint",
            "subject",
            "created_at",
        ] {
            assert_eq!(set[field], before[field], "{field} changed");
        }

        let changed = amend(
            app,
            &server,
            &admin,
            &id,
            json!({"name": renamed, "crl_url": "http://other.example/ca.crl"}),
        )
        .await;
        assert_eq!(changed.status_code(), 200, "{}", changed.text());
        let changed = changed.json::<Value>();
        assert_eq!(changed["crl_url"], "http://other.example/ca.crl");
        assert_eq!(changed["ocsp_url"], "https://ocsp.example/");
        assert_eq!(changed["accept_unknown_revocation_status"], true);

        let cleared = amend(
            app,
            &server,
            &admin,
            &id,
            json!({
                "name": renamed,
                "crl_url": null,
                "ocsp_url": null,
                "accept_unknown_revocation_status": false,
            }),
        )
        .await;
        assert_eq!(cleared.status_code(), 200, "{}", cleared.text());
        let cleared = cleared.json::<Value>();
        assert!(cleared["crl_url"].is_null());
        assert!(cleared["ocsp_url"].is_null());
        assert_eq!(cleared["accept_unknown_revocation_status"], false);

        let fetched = server
            .get(&anchor(app, &id))
            .authorization_bearer(&admin)
            .await
            .json::<Value>();
        assert_eq!(fetched, cleared);
        assert_eq!(
            events_about(app, &id).await,
            [
                "trust_anchor_created",
                "trust_anchor_updated",
                "trust_anchor_updated",
                "trust_anchor_updated",
            ]
        );
    });
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test mtls_trust_anchors_test -- --ignored"]
fn issue_2196_simultaneous_updates_do_not_undo_each_other() {
    rt().block_on(async {
        let app = app();
        let server = app.server();
        let token = app.admin_token(&server).await;
        let name = unique("simultaneous");
        let id = created_id(
            app,
            &server,
            &token,
            &name,
            &TestAuthority::new("Simultaneous CA"),
        )
        .await;

        for round in 0..10 {
            let crl_url = format!("http://pki.example/{round}.crl");
            let ocsp_url = format!("http://ocsp.example/{round}");
            let (a, b, c) = tokio::join!(
                amend(
                    app,
                    &server,
                    &token,
                    &id,
                    json!({ "name": name, "crl_url": crl_url })
                ),
                amend(
                    app,
                    &server,
                    &token,
                    &id,
                    json!({ "name": name, "ocsp_url": ocsp_url })
                ),
                amend(app, &server, &token, &id, json!({ "name": name })),
            );
            for response in [a, b, c] {
                assert_eq!(response.status_code(), 200, "{}", response.text());
            }

            let stored = server
                .get(&anchor(app, &id))
                .authorization_bearer(&token)
                .await
                .json::<Value>();
            assert_eq!(stored["crl_url"], crl_url.as_str(), "round {round}");
            assert_eq!(stored["ocsp_url"], ocsp_url.as_str(), "round {round}");
        }
    });
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test mtls_trust_anchors_test -- --ignored"]
fn spec_2130_an_invalid_source_is_refused() {
    rt().block_on(async {
        let app = app();
        let server = app.server();
        let admin = app.admin_token(&server).await;
        let id = created_id(
            app,
            &server,
            &admin,
            &unique("invalid"),
            &TestAuthority::new("Invalid CA"),
        )
        .await;

        for (field, value) in [
            ("crl_url", "ftp://pki.example/ca.crl"),
            ("crl_url", "not a url"),
            ("ocsp_url", "http://user:secret@ocsp.example"),
        ] {
            let created = register_with(
                app,
                &server,
                &admin,
                json!({
                    "name": unique("bad"),
                    "certificate_pem": TestAuthority::new("Bad CA").pem,
                    field: value,
                }),
            )
            .await;
            assert_eq!(
                created.status_code(),
                400,
                "{field}={value}: {}",
                created.text()
            );

            let updated = amend(
                app,
                &server,
                &admin,
                &id,
                json!({"name": "kept", field: value}),
            )
            .await;
            assert_eq!(
                updated.status_code(),
                400,
                "{field}={value}: {}",
                updated.text()
            );
        }
    });
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test mtls_trust_anchors_test -- --ignored"]
fn spec_2130_an_anchor_cannot_be_updated_through_another_realm() {
    rt().block_on(async {
        let instance = master_instance("").await;
        let app = &instance;
        let server = app.server();
        let admin = app.admin_token(&server).await;
        let id = created_id(
            app,
            &server,
            &admin,
            &unique("scoped"),
            &TestAuthority::new("Scoped Update CA"),
        )
        .await;
        let other = other_realm(app, &server, &admin).await;

        let response = amend(&other, &server, &admin, &id, json!({"name": "hijacked"})).await;
        assert_eq!(response.status_code(), 404, "{}", response.text());

        let untouched = server
            .get(&anchor(app, &id))
            .authorization_bearer(&admin)
            .await
            .json::<Value>();
        assert_ne!(untouched["name"], "hijacked");
    });
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test mtls_trust_anchors_test -- --ignored"]
fn spec_2130_a_caller_without_realm_rights_cannot_update() {
    rt().block_on(async {
        let app = app();
        let server = app.server();
        let admin = app.admin_token(&server).await;
        let id = created_id(
            app,
            &server,
            &admin,
            &unique("guarded"),
            &TestAuthority::new("Guarded Update CA"),
        )
        .await;
        let user = app.user(&server, PASSWORD).await;
        let token = token_for(app, &server, &user.username).await;

        let response = amend(app, &server, &token, &id, json!({"name": "denied"})).await;

        assert_eq!(response.status_code(), 403, "{}", response.text());
    });
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test mtls_trust_anchors_test -- --ignored"]
fn spec_2130_renaming_to_the_name_of_another_anchor_is_a_conflict() {
    rt().block_on(async {
        let app = app();
        let server = app.server();
        let admin = app.admin_token(&server).await;
        let taken = unique("taken");
        created_id(
            app,
            &server,
            &admin,
            &taken,
            &TestAuthority::new("Taken CA"),
        )
        .await;
        let id = created_id(
            app,
            &server,
            &admin,
            &unique("mine"),
            &TestAuthority::new("Mine CA"),
        )
        .await;

        let response = amend(app, &server, &admin, &id, json!({"name": taken})).await;

        assert_eq!(response.status_code(), 409, "{}", response.text());
    });
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test mtls_trust_anchors_test -- --ignored"]
fn issue_2195_an_expired_authority_is_refused() {
    rt().block_on(async {
        let app = app();
        let server = app.server();
        let admin = app.admin_token(&server).await;

        let response = register(
            app,
            &server,
            &admin,
            &unique("expired"),
            &TestAuthority::expired("Expired CA").pem,
        )
        .await;

        assert_eq!(response.status_code(), 400, "{}", response.text());
        assert!(response.text().contains("expired"), "{}", response.text());
    });
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test mtls_trust_anchors_test -- --ignored"]
fn issue_2195_a_realm_holds_a_bounded_number_of_trust_anchors() {
    const LIMIT: usize = 50;
    const FREE: usize = 2;

    rt().block_on(async {
        let instance = master_instance("").await;
        let master = &instance;
        let server = master.server();
        let creator = master.admin_token(&server).await;
        let realm = other_realm(master, &server, &creator).await;
        let admin = master.admin_token(&server).await;
        let one_more = async || {
            register(
                &realm,
                &server,
                &admin,
                &unique("bounded"),
                &TestAuthority::new("Bounded CA").pem,
            )
            .await
        };

        let mut last = String::new();
        for _ in 0..LIMIT - FREE {
            let created = one_more().await;
            assert_eq!(created.status_code(), 201, "{}", created.text());
            last = created.json::<Value>()["id"]
                .as_str()
                .expect("id")
                .to_string();
        }

        let (a, b, c, d, e, f) = tokio::join!(
            one_more(),
            one_more(),
            one_more(),
            one_more(),
            one_more(),
            one_more()
        );
        let answers = [a, b, c, d, e, f];
        let created = answers
            .iter()
            .filter(|answer| answer.status_code() == 201)
            .count();
        assert_eq!(created, FREE, "anchors created past the limit");
        for refused in answers.iter().filter(|answer| answer.status_code() != 201) {
            assert_eq!(refused.status_code(), 409, "{}", refused.text());
            assert!(
                refused.text().contains("trust_anchor_limit_reached"),
                "{}",
                refused.text()
            );
        }

        let deleted = server
            .delete(&anchor(&realm, &last))
            .authorization_bearer(&admin)
            .await;
        assert_eq!(deleted.status_code(), 200, "{}", deleted.text());
        assert_eq!(one_more().await.status_code(), 201);
    });
}
