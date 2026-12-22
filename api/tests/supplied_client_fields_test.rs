mod common;

use std::sync::OnceLock;

use common::{
    ADMIN_CLIENT_ID, SEALING_KEYS, TestApp, decode_unverified, master_instance, password_grant, rt,
};
use serde_json::{Value, json};
use uuid::Uuid;

const USER_PASSWORD: &str = "Migrated-Pa55word!";
const SUPPLIED_SECRET: &str = "migrated-client-secret-with-32-plus-chars-012345";

struct Fixture {
    master: TestApp,
    tenant_realm: String,
    tenant_realm_id: Uuid,
    other_realm: String,
    other_realm_id: Uuid,
}

static FIXTURE: OnceLock<Fixture> = OnceLock::new();

fn fixture() -> &'static Fixture {
    FIXTURE.get_or_init(|| rt().block_on(boot_fixture()))
}

async fn boot_fixture() -> Fixture {
    let master = master_instance(SEALING_KEYS).await;
    let server = master.server();
    let token = master.admin_token(&server).await;

    let tenant_realm = format!("mig-a-{}", Uuid::new_v4().simple());
    let created_tenant = server
        .post("/realms")
        .authorization_bearer(&token)
        .json(&json!({ "name": tenant_realm }))
        .await;
    assert_eq!(
        created_tenant.status_code(),
        201,
        "{}",
        created_tenant.text()
    );
    let tenant_realm_id: Uuid = created_tenant.json::<Value>()["id"]
        .as_str()
        .and_then(|s| Uuid::parse_str(s).ok())
        .expect("tenant realm id");

    let other_realm = format!("mig-b-{}", Uuid::new_v4().simple());
    let created_other = server
        .post("/realms")
        .authorization_bearer(&token)
        .json(&json!({ "name": other_realm }))
        .await;
    assert_eq!(created_other.status_code(), 201, "{}", created_other.text());
    let other_realm_id: Uuid = created_other.json::<Value>()["id"]
        .as_str()
        .and_then(|s| Uuid::parse_str(s).ok())
        .expect("other realm id");

    // Re-issue token after creating realms so master admin carries permissions on both realms.
    Fixture {
        master,
        tenant_realm,
        tenant_realm_id,
        other_realm,
        other_realm_id,
    }
}

async fn count_clients_by_id(pool: &sqlx::PgPool, id: Uuid) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM clients WHERE id = $1")
        .bind(id)
        .fetch_one(pool)
        .await
        .expect("count clients by id")
}

async fn count_clients_by_client_id(pool: &sqlx::PgPool, client_id: &str) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM clients WHERE client_id = $1")
        .bind(client_id)
        .fetch_one(pool)
        .await
        .expect("count clients by client_id")
}

async fn count_users_by_id(pool: &sqlx::PgPool, id: Uuid) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE id = $1")
        .bind(id)
        .fetch_one(pool)
        .await
        .expect("count users by id")
}

async fn count_users_by_username(pool: &sqlx::PgPool, username: &str) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE username = $1")
        .bind(username)
        .fetch_one(pool)
        .await
        .expect("count users by username")
}

async fn count_scope_mappings_for_client(pool: &sqlx::PgPool, client_id: Uuid) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM client_scope_mappings WHERE client_id = $1")
        .bind(client_id)
        .fetch_one(pool)
        .await
        .expect("count scope mappings")
}

#[test]
#[ignore = "requires PostgreSQL — run: cargo test -p ferriskey-api --test supplied_client_fields_test -- --ignored"]
fn omitting_supplied_fields_keeps_default_creation_behavior() {
    let f = fixture();
    rt().block_on(async {
        let server = f.master.server();
        let token = f.master.admin_token(&server).await;
        let client_id = format!("default-{}", Uuid::new_v4().simple());

        let response = server
            .post(&format!("/realms/{}/clients", f.tenant_realm))
            .authorization_bearer(&token)
            .json(&json!({
                "name": client_id,
                "client_id": client_id,
                "client_type": "confidential",
                "public_client": false,
                "service_account_enabled": true,
                "enabled": true,
            }))
            .await;

        assert_eq!(response.status_code(), 201, "{}", response.text());
        let body: Value = response.json();
        let id: Uuid = body["id"]
            .as_str()
            .and_then(|s| Uuid::parse_str(s).ok())
            .expect("minted client id");
        assert_eq!(id.get_version_num(), 7, "default id must stay UUID v7");

        let secret = body["client_secret"]
            .as_str()
            .expect("confidential client gets generated secret");
        assert!(!secret.is_empty());

        let stored_secret: String = sqlx::query_scalar("SELECT secret FROM clients WHERE id = $1")
            .bind(id)
            .fetch_one(&f.master.pool)
            .await
            .expect("stored secret");
        assert!(stored_secret.starts_with("fk1:kid-a:"), "{stored_secret}");
        assert!(!stored_secret.contains(secret));

        let sa_user_id: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE client_id = $1")
            .bind(id)
            .fetch_one(&f.master.pool)
            .await
            .expect("service account user created");
        assert_eq!(
            sa_user_id.get_version_num(),
            7,
            "default service account id must stay UUID v7"
        );
    });
}

#[test]
#[ignore = "requires PostgreSQL — run: cargo test -p ferriskey-api --test supplied_client_fields_test -- --ignored"]
fn supplied_id_service_account_user_id_and_secret_work_end_to_end() {
    let f = fixture();
    rt().block_on(async {
        let server = f.master.server();
        let token = f.master.admin_token(&server).await;

        let chosen_client_uuid = Uuid::new_v4();
        let chosen_sa_uuid = Uuid::new_v4();
        let client_id = format!("migrated-{}", Uuid::new_v4().simple());

        let created = server
            .post(&format!("/realms/{}/clients", f.tenant_realm))
            .authorization_bearer(&token)
            .json(&json!({
                "id": chosen_client_uuid,
                "name": "Migrated Confidential Client",
                "client_id": client_id,
                "client_type": "confidential",
                "public_client": false,
                "service_account_enabled": true,
                "service_account_user_id": chosen_sa_uuid,
                "secret": SUPPLIED_SECRET,
                "enabled": true,
            }))
            .await;

        assert_eq!(created.status_code(), 201, "{}", created.text());
        let body: Value = created.json();
        assert_eq!(body["id"], json!(chosen_client_uuid.to_string()));
        assert_eq!(body["client_secret"], json!(SUPPLIED_SECRET));

        // Verify secret is sealed at rest under the active key and never stored in plaintext.
        let stored_secret: String = sqlx::query_scalar("SELECT secret FROM clients WHERE id = $1")
            .bind(chosen_client_uuid)
            .fetch_one(&f.master.pool)
            .await
            .expect("stored secret");
        assert!(stored_secret.starts_with("fk1:kid-a:"), "{stored_secret}");
        assert!(!stored_secret.contains(SUPPLIED_SECRET));

        // Verify revealing the secret through the admin API returns the supplied secret.
        let revealed = server
            .get(&format!(
                "/realms/{}/clients/{}/client-secret",
                f.tenant_realm, chosen_client_uuid
            ))
            .authorization_bearer(&token)
            .await;
        assert_eq!(revealed.status_code(), 200, "{}", revealed.text());
        assert_eq!(
            revealed.json::<Value>()["client_secret"],
            json!(SUPPLIED_SECRET)
        );

        // Verify the service-account user carries the chosen UUID and username.
        let (sa_client_id, sa_username): (Option<Uuid>, String) =
            sqlx::query_as("SELECT client_id, username FROM users WHERE id = $1")
                .bind(chosen_sa_uuid)
                .fetch_one(&f.master.pool)
                .await
                .expect("service account user row");
        assert_eq!(sa_client_id, Some(chosen_client_uuid));
        assert_eq!(sa_username, format!("service-account-{client_id}"));

        // Request a client_credentials token using the supplied secret.
        let token_response = server
            .post(&format!(
                "/realms/{}/protocol/openid-connect/token",
                f.tenant_realm
            ))
            .form(&[
                ("grant_type", "client_credentials"),
                ("client_id", client_id.as_str()),
                ("client_secret", SUPPLIED_SECRET),
            ])
            .await;
        assert_eq!(
            token_response.status_code(),
            200,
            "{}",
            token_response.text()
        );
        let token_body: Value = token_response.json();
        let access_token = token_body["access_token"]
            .as_str()
            .expect("access_token present");
        let claims = decode_unverified(access_token);
        assert_eq!(claims["sub"], json!(chosen_sa_uuid.to_string()));
        assert_eq!(
            claims["preferred_username"],
            json!(format!("service-account-{client_id}"))
        );

        // A wrong secret is rejected.
        let wrong_secret = server
            .post(&format!(
                "/realms/{}/protocol/openid-connect/token",
                f.tenant_realm
            ))
            .form(&[
                ("grant_type", "client_credentials"),
                ("client_id", client_id.as_str()),
                ("client_secret", "wrong-secret-01234567890123456789012345"),
            ])
            .await;
        assert_eq!(wrong_secret.status_code(), 401, "{}", wrong_secret.text());
    });
}

#[test]
#[ignore = "requires PostgreSQL — run: cargo test -p ferriskey-api --test supplied_client_fields_test -- --ignored"]
fn colliding_client_id_returns_409_same_and_cross_realm_without_partial_rows() {
    let f = fixture();
    rt().block_on(async {
        let server = f.master.server();
        let token = f.master.admin_token(&server).await;

        let taken_id = Uuid::new_v4();
        let original_client_id = format!("orig-{}", Uuid::new_v4().simple());

        let first = server
            .post(&format!("/realms/{}/clients", f.tenant_realm))
            .authorization_bearer(&token)
            .json(&json!({
                "id": taken_id,
                "name": "Original",
                "client_id": original_client_id,
                "client_type": "confidential",
                "public_client": false,
                "service_account_enabled": true,
                "enabled": true,
            }))
            .await;
        assert_eq!(first.status_code(), 201, "{}", first.text());

        // Collision in the same realm.
        let dup_same_realm_cid = format!("dup-same-{}", Uuid::new_v4().simple());
        let dup_same_sa_id = Uuid::new_v4();
        let same_realm = server
            .post(&format!("/realms/{}/clients", f.tenant_realm))
            .authorization_bearer(&token)
            .json(&json!({
                "id": taken_id,
                "name": "Duplicate Same Realm",
                "client_id": dup_same_realm_cid,
                "client_type": "confidential",
                "public_client": false,
                "service_account_enabled": true,
                "service_account_user_id": dup_same_sa_id,
                "enabled": true,
            }))
            .await;
        assert_eq!(same_realm.status_code(), 409, "{}", same_realm.text());
        assert_eq!(
            same_realm.json::<Value>()["reason"],
            json!("client_uuid_already_exists")
        );
        assert_eq!(
            count_clients_by_client_id(&f.master.pool, &dup_same_realm_cid).await,
            0
        );
        assert_eq!(count_users_by_id(&f.master.pool, dup_same_sa_id).await, 0);
        assert_eq!(
            count_users_by_username(
                &f.master.pool,
                &format!("service-account-{dup_same_realm_cid}")
            )
            .await,
            0
        );

        // Collision across realms.
        let dup_other_realm_cid = format!("dup-other-{}", Uuid::new_v4().simple());
        let dup_other_sa_id = Uuid::new_v4();
        let other_realm = server
            .post(&format!("/realms/{}/clients", f.other_realm))
            .authorization_bearer(&token)
            .json(&json!({
                "id": taken_id,
                "name": "Duplicate Other Realm",
                "client_id": dup_other_realm_cid,
                "client_type": "confidential",
                "public_client": false,
                "service_account_enabled": true,
                "service_account_user_id": dup_other_sa_id,
                "enabled": true,
            }))
            .await;
        assert_eq!(other_realm.status_code(), 409, "{}", other_realm.text());
        assert_eq!(
            other_realm.json::<Value>()["reason"],
            json!("client_uuid_already_exists")
        );
        assert_eq!(
            count_clients_by_client_id(&f.master.pool, &dup_other_realm_cid).await,
            0
        );
        assert_eq!(count_users_by_id(&f.master.pool, dup_other_sa_id).await, 0);

        // Original row is untouched.
        let stored_client_id: String =
            sqlx::query_scalar("SELECT client_id FROM clients WHERE id = $1")
                .bind(taken_id)
                .fetch_one(&f.master.pool)
                .await
                .expect("original client intact");
        assert_eq!(stored_client_id, original_client_id);
    });
}

#[test]
#[ignore = "requires PostgreSQL — run: cargo test -p ferriskey-api --test supplied_client_fields_test -- --ignored"]
fn colliding_service_account_user_id_returns_409_and_leaves_no_partial_client() {
    let f = fixture();
    rt().block_on(async {
        let server = f.master.server();
        let token = f.master.admin_token(&server).await;

        // Create an existing user in tenant_realm and another in other_realm.
        let existing_same_realm_user = Uuid::new_v4();
        let create_u1 = server
            .post(&format!("/realms/{}/users", f.tenant_realm))
            .authorization_bearer(&token)
            .json(&json!({
                "id": existing_same_realm_user,
                "username": format!("u1-{}", Uuid::new_v4().simple()),
                "firstname": "Same",
                "lastname": "Realm",
                "email": format!("u1-{}@example.com", Uuid::new_v4().simple()),
                "email_verified": true,
            }))
            .await;
        assert_eq!(create_u1.status_code(), 200, "{}", create_u1.text());

        let existing_other_realm_user = Uuid::new_v4();
        let create_u2 = server
            .post(&format!("/realms/{}/users", f.other_realm))
            .authorization_bearer(&token)
            .json(&json!({
                "id": existing_other_realm_user,
                "username": format!("u2-{}", Uuid::new_v4().simple()),
                "firstname": "Other",
                "lastname": "Realm",
                "email": format!("u2-{}@example.com", Uuid::new_v4().simple()),
                "email_verified": true,
            }))
            .await;
        assert_eq!(create_u2.status_code(), 200, "{}", create_u2.text());

        for (label, colliding_sa_id) in [
            ("same-realm", existing_same_realm_user),
            ("cross-realm", existing_other_realm_user),
        ] {
            let fresh_client_uuid = Uuid::new_v4();
            let fresh_client_id = format!("rollback-{label}-{}", Uuid::new_v4().simple());

            let conflict = server
                .post(&format!("/realms/{}/clients", f.tenant_realm))
                .authorization_bearer(&token)
                .json(&json!({
                    "id": fresh_client_uuid,
                    "name": "Should Roll Back",
                    "client_id": fresh_client_id,
                    "client_type": "confidential",
                    "public_client": false,
                    "service_account_enabled": true,
                    "service_account_user_id": colliding_sa_id,
                    "secret": SUPPLIED_SECRET,
                    "enabled": true,
                }))
                .await;

            assert_eq!(conflict.status_code(), 409, "{label}: {}", conflict.text());
            assert_eq!(
                conflict.json::<Value>()["reason"],
                json!("user_id_already_exists")
            );
            assert_eq!(
                count_clients_by_id(&f.master.pool, fresh_client_uuid).await,
                0,
                "{label}: client row must be rolled back"
            );
            assert_eq!(
                count_clients_by_client_id(&f.master.pool, &fresh_client_id).await,
                0,
                "{label}: client_id row must be rolled back"
            );
            assert_eq!(
                count_scope_mappings_for_client(&f.master.pool, fresh_client_uuid).await,
                0,
                "{label}: scope mappings must not be written"
            );
            assert_eq!(
                count_users_by_username(
                    &f.master.pool,
                    &format!("service-account-{fresh_client_id}")
                )
                .await,
                0
            );
        }
    });
}

#[test]
#[ignore = "requires PostgreSQL — run: cargo test -p ferriskey-api --test supplied_client_fields_test -- --ignored"]
fn unprivileged_caller_gets_403_not_409_for_colliding_ids() {
    let f = fixture();
    rt().block_on(async {
        let server = f.master.server();
        let admin_token = f.master.admin_token(&server).await;

        let existing_client_id = Uuid::new_v4();
        let existing_sa_id = Uuid::new_v4();
        let seed_client = server
            .post(&format!("/realms/{}/clients", f.tenant_realm))
            .authorization_bearer(&admin_token)
            .json(&json!({
                "id": existing_client_id,
                "name": "Existing",
                "client_id": format!("existing-{}", Uuid::new_v4().simple()),
                "client_type": "confidential",
                "public_client": false,
                "service_account_enabled": true,
                "service_account_user_id": existing_sa_id,
                "enabled": true,
            }))
            .await;
        assert_eq!(seed_client.status_code(), 201, "{}", seed_client.text());

        // Create an unprivileged user in tenant_realm and sign them in.
        let tenant_app = f.master.realm_view(&f.tenant_realm, f.tenant_realm_id);
        let unprivileged_username = format!("unpriv-{}", Uuid::new_v4().simple());
        let created_user = server
            .post(&format!("/realms/{}/users", f.tenant_realm))
            .authorization_bearer(&admin_token)
            .json(&json!({
                "username": unprivileged_username,
                "firstname": "No",
                "lastname": "Perms",
                "email": format!("{unprivileged_username}@example.com"),
                "email_verified": true,
            }))
            .await;
        assert_eq!(created_user.status_code(), 200, "{}", created_user.text());
        let unprivileged_id = created_user.json::<Value>()["data"]["id"]
            .as_str()
            .expect("created user id")
            .to_string();

        let reset_pw = server
            .put(&format!(
                "/realms/{}/users/{}/reset-password",
                f.tenant_realm, unprivileged_id
            ))
            .authorization_bearer(&admin_token)
            .json(&json!({ "value": USER_PASSWORD, "temporary": false }))
            .await;
        assert_eq!(reset_pw.status_code(), 200, "{}", reset_pw.text());

        let unpriv_token = password_grant(
            &server,
            &tenant_app,
            ADMIN_CLIENT_ID,
            None,
            &unprivileged_username,
            USER_PASSWORD,
        )
        .await
        .json::<Value>()["access_token"]
            .as_str()
            .expect("unprivileged access token")
            .to_string();

        // Probing an existing client id or service account id must return 403, never 409.
        for payload in [
            json!({
                "id": existing_client_id,
                "name": "Probe Client",
                "client_id": format!("probe-c-{}", Uuid::new_v4().simple()),
                "client_type": "confidential",
                "public_client": false,
                "enabled": true,
            }),
            json!({
                "name": "Probe SA",
                "client_id": format!("probe-sa-{}", Uuid::new_v4().simple()),
                "client_type": "confidential",
                "public_client": false,
                "service_account_enabled": true,
                "service_account_user_id": existing_sa_id,
                "enabled": true,
            }),
        ] {
            let response = server
                .post(&format!("/realms/{}/clients", f.tenant_realm))
                .authorization_bearer(&unpriv_token)
                .json(&payload)
                .await;
            assert_eq!(response.status_code(), 403, "{}", response.text());
        }
    });
}

#[test]
#[ignore = "requires PostgreSQL — run: cargo test -p ferriskey-api --test supplied_client_fields_test -- --ignored"]
fn invalid_initial_secret_and_disallowed_service_account_user_id_return_400() {
    let f = fixture();
    rt().block_on(async {
        let server = f.master.server();
        let token = f.master.admin_token(&server).await;

        let cases = vec![
            (
                "secret-on-public",
                "invalid_initial_client_secret",
                json!({
                    "name": "Public With Secret",
                    "client_type": "public",
                    "public_client": true,
                    "secret": SUPPLIED_SECRET,
                    "enabled": true,
                }),
            ),
            (
                "secret-too-short",
                "invalid_initial_client_secret",
                json!({
                    "name": "Short Secret",
                    "client_type": "confidential",
                    "public_client": false,
                    "secret": "a".repeat(31),
                    "enabled": true,
                }),
            ),
            (
                "secret-too-long",
                "invalid_initial_client_secret",
                json!({
                    "name": "Long Secret",
                    "client_type": "confidential",
                    "public_client": false,
                    "secret": "a".repeat(97),
                    "enabled": true,
                }),
            ),
            (
                "secret-reserved-envelope-prefix",
                "invalid_initial_client_secret",
                json!({
                    "name": "Reserved Prefix Secret",
                    "client_type": "confidential",
                    "public_client": false,
                    "secret": format!("fk1:{}", "a".repeat(32)),
                    "enabled": true,
                }),
            ),
            (
                "nil-client-id",
                "invalid_supplied_id",
                json!({
                    "id": Uuid::nil(),
                    "name": "Nil Client ID",
                    "client_type": "confidential",
                    "public_client": false,
                    "enabled": true,
                }),
            ),
            (
                "nil-service-account-user-id",
                "invalid_supplied_id",
                json!({
                    "name": "Nil SA ID",
                    "client_type": "confidential",
                    "public_client": false,
                    "service_account_enabled": true,
                    "service_account_user_id": Uuid::nil(),
                    "enabled": true,
                }),
            ),
            (
                "secret-non-printable",
                "invalid_initial_client_secret",
                json!({
                    "name": "Control Char Secret",
                    "client_type": "confidential",
                    "public_client": false,
                    "secret": format!("{}\n", "a".repeat(32)),
                    "enabled": true,
                }),
            ),
            (
                "secret-blank",
                "invalid_initial_client_secret",
                json!({
                    "name": "Blank Secret",
                    "client_type": "confidential",
                    "public_client": false,
                    "secret": " ".repeat(32),
                    "enabled": true,
                }),
            ),
            (
                "sa-user-id-without-sa-enabled",
                "service_account_user_id_not_allowed",
                json!({
                    "name": "No Service Account",
                    "client_type": "confidential",
                    "public_client": false,
                    "service_account_enabled": false,
                    "service_account_user_id": Uuid::new_v4(),
                    "enabled": true,
                }),
            ),
        ];

        for (label, expected_reason, mut payload) in cases {
            let cid = format!("bad-{label}-{}", Uuid::new_v4().simple());
            payload["client_id"] = json!(cid);

            let response = server
                .post(&format!("/realms/{}/clients", f.tenant_realm))
                .authorization_bearer(&token)
                .json(&payload)
                .await;

            assert_eq!(response.status_code(), 400, "{label}: {}", response.text());
            assert_eq!(
                response.json::<Value>()["reason"],
                json!(expected_reason),
                "{label}"
            );
            assert_eq!(count_clients_by_client_id(&f.master.pool, &cid).await, 0);
        }
    });
}

#[test]
#[ignore = "requires PostgreSQL — run: cargo test -p ferriskey-api --test supplied_client_fields_test -- --ignored"]
fn updating_a_client_refuses_mutating_id() {
    let f = fixture();
    rt().block_on(async {
        let server = f.master.server();
        let token = f.master.admin_token(&server).await;

        let original_id = Uuid::new_v4();
        let created = server
            .post(&format!("/realms/{}/clients", f.tenant_realm))
            .authorization_bearer(&token)
            .json(&json!({
                "id": original_id,
                "name": "Immutable Id",
                "client_id": format!("immut-{}", Uuid::new_v4().simple()),
                "client_type": "confidential",
                "public_client": false,
                "enabled": true,
            }))
            .await;
        assert_eq!(created.status_code(), 201, "{}", created.text());

        let new_id = Uuid::new_v4();
        for (label, body) in [
            ("id", json!({ "id": new_id, "name": "Renamed" })),
            (
                "service_account_user_id",
                json!({ "service_account_user_id": Uuid::new_v4(), "name": "Renamed" }),
            ),
            (
                "secret",
                json!({ "secret": SUPPLIED_SECRET, "name": "Renamed" }),
            ),
        ] {
            let patched = server
                .patch(&format!(
                    "/realms/{}/clients/{}",
                    f.tenant_realm, original_id
                ))
                .authorization_bearer(&token)
                .json(&body)
                .await;

            assert_eq!(patched.status_code(), 400, "{label}: {}", patched.text());
            assert_eq!(
                patched.json::<Value>()["reason"],
                json!("immutable_field"),
                "{label}"
            );
        }

        assert_eq!(count_clients_by_id(&f.master.pool, original_id).await, 1);
        assert_eq!(count_clients_by_id(&f.master.pool, new_id).await, 0);

        // Unrelated read-only fields sent by external callers continue to be ignored.
        let benign_patch = server
            .patch(&format!(
                "/realms/{}/clients/{}",
                f.tenant_realm, original_id
            ))
            .authorization_bearer(&token)
            .json(&json!({
                "name": "Renamed Cleanly",
                "created_at": "2025-01-01T00:00:00Z",
                "protocol": "openid-connect",
                "public_client": false,
            }))
            .await;
        assert_eq!(benign_patch.status_code(), 200, "{}", benign_patch.text());
        assert_eq!(
            benign_patch.json::<Value>()["data"]["name"],
            json!("Renamed Cleanly")
        );
    });
}

#[test]
#[ignore = "requires PostgreSQL — run: cargo test -p ferriskey-api --test supplied_client_fields_test -- --ignored"]
fn dynamic_client_registration_refuses_id_service_account_user_id_and_secret() {
    let f = fixture();
    rt().block_on(async {
        // Enable DCR on the secondary realm so we do not perturb other tests.
        sqlx::query("UPDATE realm_settings SET dcr_enabled = true WHERE realm_id = $1")
            .bind(f.other_realm_id)
            .execute(&f.master.pool)
            .await
            .expect("enable dcr on other_realm");

        let server = f.master.server();

        let cases = [
            (
                "id",
                json!({
                    "redirect_uris": ["https://app.example/callback"],
                    "client_name": "DCR With ID",
                    "id": Uuid::new_v4(),
                }),
            ),
            (
                "service_account_user_id",
                json!({
                    "redirect_uris": ["https://app.example/callback"],
                    "client_name": "DCR With SA ID",
                    "service_account_user_id": Uuid::new_v4(),
                }),
            ),
            (
                "secret",
                json!({
                    "redirect_uris": ["https://app.example/callback"],
                    "client_name": "DCR With Secret",
                    "secret": SUPPLIED_SECRET,
                }),
            ),
            (
                "client_secret",
                json!({
                    "redirect_uris": ["https://app.example/callback"],
                    "client_name": "DCR With Client Secret",
                    "client_secret": SUPPLIED_SECRET,
                }),
            ),
        ];

        for (label, payload) in cases {
            let response = server
                .post(&format!("/realms/{}/clients/register", f.other_realm))
                .json(&payload)
                .await;

            assert_eq!(response.status_code(), 400, "{label}: {}", response.text());
            let body: Value = response.json();
            assert_eq!(
                body["error"],
                json!("invalid_client_metadata"),
                "{label}: {body}"
            );
        }

        let dynamic_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM clients WHERE realm_id = $1 AND registration_source = 'dynamic'",
        )
        .bind(f.other_realm_id)
        .fetch_one(&f.master.pool)
        .await
        .expect("count dynamic clients");
        assert_eq!(
            dynamic_count, 0,
            "refused DCR payloads must not create rows"
        );
    });
}

#[test]
#[ignore = "requires PostgreSQL — run: cargo test -p ferriskey-api --test supplied_client_fields_test -- --ignored"]
fn unencrypted_instance_rejects_fk1_prefixed_secret_without_persisting() {
    rt().block_on(async {
        let app = master_instance("").await;
        let server = app.server();
        let token = app.admin_token(&server).await;

        let client_id = format!("fk1-unencrypted-{}", Uuid::new_v4().simple());
        let response = server
            .post(&format!("/realms/{}/clients", app.realm))
            .authorization_bearer(&token)
            .json(&json!({
                "name": "Reserved Prefix On Unencrypted Instance",
                "client_id": client_id,
                "client_type": "confidential",
                "public_client": false,
                "secret": format!("fk1:{}", "a".repeat(36)),
                "enabled": true,
            }))
            .await;

        assert_eq!(response.status_code(), 400, "{}", response.text());
        assert_eq!(
            response.json::<Value>()["reason"],
            json!("invalid_initial_client_secret")
        );
        assert_eq!(count_clients_by_client_id(&app.pool, &client_id).await, 0);
    });
}
