mod common;

use axum_test::{TestResponse, TestServer};
use common::{ADMIN_CLIENT_ID, TestApp, app, password_grant, rt};
use serde_json::{Value, json};
use uuid::Uuid;

const PASSWORD: &str = "Str0ng!P@ssword#2024";

struct Targets {
    role_id: String,
    organization_id: String,
    group_id: String,
}

fn url(app: &TestApp, alias: &str, suffix: &str) -> String {
    app.path(&format!("/identity-providers/{alias}{suffix}"))
}

async fn create_provider_named(app: &TestApp, server: &TestServer, token: &str, alias: &str) {
    let response = server
        .post(&app.path("/identity-providers"))
        .authorization_bearer(token)
        .json(&json!({
            "alias": alias,
            "provider_id": "oidc",
            "enabled": true,
            "config": {
                "client_id": "upstream",
                "client_secret": "upstream-secret",
                "authorization_url": "http://upstream.test/authorize",
                "token_url": "http://upstream.test/token",
                "scopes": ["openid"],
            },
        }))
        .await;
    assert_eq!(
        response.status_code(),
        201,
        "create provider: {}",
        response.text()
    );
}

async fn create_provider(app: &TestApp, server: &TestServer, token: &str) -> String {
    let alias = format!("idp-{}", Uuid::new_v4().simple());
    create_provider_named(app, server, token, &alias).await;
    alias
}

async fn create_role(
    app: &TestApp,
    server: &TestServer,
    token: &str,
    permissions: &[&str],
) -> String {
    let response = server
        .post(&app.path("/roles"))
        .authorization_bearer(token)
        .json(&json!({
            "name": format!("role-{}", Uuid::new_v4().simple()),
            "description": "idp mapper api fixture",
            "permissions": permissions,
        }))
        .await;
    assert_eq!(
        response.status_code(),
        201,
        "create role: {}",
        response.text()
    );
    response.json::<Value>()["data"]["id"]
        .as_str()
        .expect("role id")
        .to_string()
}

async fn create_targets(app: &TestApp, server: &TestServer, token: &str) -> Targets {
    let role_id = create_role(app, server, token, &[]).await;
    let alias = format!("org-{}", Uuid::new_v4().simple());
    let organization = server
        .post(&app.path("/organizations"))
        .authorization_bearer(token)
        .json(&json!({"name": alias, "alias": alias}))
        .await;
    assert_eq!(organization.status_code(), 201, "{}", organization.text());
    let organization_id = organization.json::<Value>()["id"]
        .as_str()
        .expect("organization id")
        .to_string();
    let group = server
        .post(&app.path(&format!("/organizations/{organization_id}/groups")))
        .authorization_bearer(token)
        .json(&json!({"name": "mapped"}))
        .await;
    assert_eq!(group.status_code(), 201, "{}", group.text());
    let group_id = group.json::<Value>()["id"]
        .as_str()
        .expect("group id")
        .to_string();
    Targets {
        role_id,
        organization_id,
        group_id,
    }
}

fn config_for(mapper_type: &str, targets: &Targets) -> Value {
    let conditions = json!([
        {"claim": "groups", "match": "contains", "value": "data-admins"},
        {"claim": "realm_access.roles", "match": "regex", "value": "^a.*"},
        {"claim": r"http://s\.e\.com/r", "match": "equals", "value": "x"}
    ]);
    match mapper_type {
        "claim-to-role" => json!({"conditions": conditions, "role_id": targets.role_id}),
        "hardcoded-role" => json!({"role_id": targets.role_id}),
        "claim-to-attribute" => json!({"claim": "department", "attribute": "department"}),
        "claim-to-group" => json!({
            "conditions": conditions,
            "organization_id": targets.organization_id,
            "group_id": targets.group_id,
        }),
        _ => json!({"claim": "given_name", "property": "firstname"}),
    }
}

async fn post_mapper(
    app: &TestApp,
    server: &TestServer,
    token: &str,
    alias: &str,
    body: &Value,
) -> TestResponse {
    server
        .post(&url(app, alias, "/mappers"))
        .authorization_bearer(token)
        .json(body)
        .await
}

fn mapper_body(name: &str, mapper_type: &str, config: Value) -> Value {
    json!({"name": name, "type": mapper_type, "config": config})
}

async fn token_for(app: &TestApp, server: &TestServer, username: &str) -> String {
    let response = password_grant(server, app, ADMIN_CLIENT_ID, None, username, PASSWORD).await;
    assert_eq!(response.status_code(), 200, "grant: {}", response.text());
    response.json::<Value>()["access_token"]
        .as_str()
        .expect("access_token")
        .to_string()
}

async fn user_with(
    app: &TestApp,
    server: &TestServer,
    admin: &str,
    permissions: &[&str],
) -> String {
    let user = app.user(server, PASSWORD).await;
    if !permissions.is_empty() {
        let role_id = create_role(app, server, admin, permissions).await;
        let assigned = server
            .post(&app.path(&format!("/users/{}/roles/{role_id}", user.id)))
            .authorization_bearer(admin)
            .json(&json!({}))
            .await;
        assert_eq!(assigned.status_code(), 200, "assign: {}", assigned.text());
    }
    token_for(app, server, &user.username).await
}

#[test]
#[ignore = "requires PostgreSQL - run: cargo test -p ferriskey-api --test idp_mapper_api_test -- --ignored"]
fn crud_round_trip_for_every_type() {
    rt().block_on(async {
        let app = app();
        let server = app.server();
        let admin = app.admin_token(&server).await;
        let alias = create_provider(app, &server, &admin).await;
        let targets = create_targets(app, &server, &admin).await;

        for mapper_type in [
            "claim-to-role",
            "hardcoded-role",
            "claim-to-attribute",
            "claim-to-group",
            "claim-to-property",
        ] {
            let config = config_for(mapper_type, &targets);
            let created = post_mapper(
                app,
                &server,
                &admin,
                &alias,
                &mapper_body(mapper_type, mapper_type, config.clone()),
            )
            .await;
            assert_eq!(
                created.status_code(),
                201,
                "{mapper_type}: {}",
                created.text()
            );
            let created: Value = created.json();
            assert_eq!(created["type"], mapper_type);
            assert_eq!(created["config"], config, "{mapper_type}");
            assert_eq!(created["sync_mode"], "import");
            assert_eq!(created["name"], mapper_type);
            let id = created["id"].as_str().expect("mapper id").to_string();
            assert!(created["identity_provider_id"].is_string());
            assert!(created["created_at"].is_string());

            let got = server
                .get(&url(app, &alias, &format!("/mappers/{id}")))
                .authorization_bearer(&admin)
                .await;
            assert_eq!(got.status_code(), 200);
            assert_eq!(got.json::<Value>(), created, "{mapper_type}");

            let listed: Value = server
                .get(&url(app, &alias, "/mappers"))
                .authorization_bearer(&admin)
                .await
                .json();
            assert!(
                listed["data"]
                    .as_array()
                    .expect("data")
                    .iter()
                    .any(|mapper| mapper["id"] == created["id"]),
                "{mapper_type} listed"
            );

            let mut replacement = config.clone();
            if mapper_type == "claim-to-attribute" {
                replacement["attribute"] = json!("dept");
            }
            let updated = server
                .put(&url(app, &alias, &format!("/mappers/{id}")))
                .authorization_bearer(&admin)
                .json(&json!({
                    "name": format!("{mapper_type}-renamed"),
                    "sync_mode": "force",
                    "type": mapper_type,
                    "config": replacement,
                }))
                .await;
            assert_eq!(updated.status_code(), 200, "{}", updated.text());
            let updated: Value = updated.json();
            assert_eq!(updated["id"], created["id"]);
            assert_eq!(updated["name"], format!("{mapper_type}-renamed"));
            assert_eq!(updated["sync_mode"], "force");
            assert_eq!(updated["config"], replacement);

            let deleted = server
                .delete(&url(app, &alias, &format!("/mappers/{id}")))
                .authorization_bearer(&admin)
                .await;
            assert_eq!(deleted.status_code(), 200);
            assert_eq!(deleted.json::<Value>()["count"], 1);

            let gone = server
                .get(&url(app, &alias, &format!("/mappers/{id}")))
                .authorization_bearer(&admin)
                .await;
            assert_eq!(gone.status_code(), 404);

            let recorded: Vec<String> = sqlx::query_scalar(
                "SELECT event_type FROM security_events \
                 WHERE target_type = 'identity_provider_mapper' AND target_id = $1 \
                   AND actor_id IS NOT NULL AND details->>'type' = $2 \
                 ORDER BY event_type",
            )
            .bind(Uuid::parse_str(&id).expect("mapper id"))
            .bind(mapper_type)
            .fetch_all(&app.pool)
            .await
            .expect("mapper events");
            assert_eq!(
                recorded,
                [
                    "identity_provider_mapper_created",
                    "identity_provider_mapper_deleted",
                    "identity_provider_mapper_updated",
                ],
                "{mapper_type} audit trail"
            );
        }

        let listed: Value = server
            .get(&url(app, &alias, "/mappers"))
            .authorization_bearer(&admin)
            .await
            .json();
        assert_eq!(listed["data"].as_array().expect("data").len(), 0);
    });
}

#[test]
#[ignore = "requires PostgreSQL - run: cargo test -p ferriskey-api --test idp_mapper_api_test -- --ignored"]
fn invalid_requests_answer_400_and_missing_things_404() {
    rt().block_on(async {
        let app = app();
        let server = app.server();
        let admin = app.admin_token(&server).await;
        let alias = create_provider(app, &server, &admin).await;
        let targets = create_targets(app, &server, &admin).await;

        let (other_realm, other_realm_id) = app.create_realm().await;
        let foreign_role = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO roles (id, name, description, permissions, realm_id, created_at, updated_at) VALUES ($1, $2, NULL, 0, $3, NOW(), NOW())",
        )
        .bind(foreign_role)
        .bind(format!("foreign-{other_realm}"))
        .bind(other_realm_id)
        .execute(&app.pool)
        .await
        .expect("insert foreign role");

        let role = &targets.role_id;
        let cases: Vec<(&str, Value)> = vec![
            (
                "invalid regex",
                mapper_body(
                    "m1",
                    "claim-to-role",
                    json!({"conditions": [{"claim": "g", "match": "regex", "value": "("}], "role_id": role}),
                ),
            ),
            (
                "role from another realm",
                mapper_body("m2", "hardcoded-role", json!({"role_id": foreign_role})),
            ),
            (
                "empty conditions",
                mapper_body(
                    "m3",
                    "claim-to-role",
                    json!({"conditions": [], "role_id": role}),
                ),
            ),
            ("unknown type", mapper_body("m4", "nope", json!({}))),
            ("missing config field", mapper_body("m5", "hardcoded-role", json!({}))),
            (
                "unknown config field",
                mapper_body("m6", "hardcoded-role", json!({"role_id": role, "extra": 1})),
            ),
            (
                "invalid claim path",
                mapper_body(
                    "m7",
                    "claim-to-attribute",
                    json!({"claim": "", "attribute": "a"}),
                ),
            ),
            (
                "unknown property",
                mapper_body(
                    "m8",
                    "claim-to-property",
                    json!({"claim": "x", "property": "nickname"}),
                ),
            ),
            (
                "missing name",
                json!({"type": "hardcoded-role", "config": {"role_id": role}}),
            ),
            (
                "unknown sync mode",
                json!({"name": "m9", "sync_mode": "sometimes", "type": "hardcoded-role", "config": {"role_id": role}}),
            ),
        ];
        for (label, body) in &cases {
            let response = post_mapper(app, &server, &admin, &alias, body).await;
            assert_eq!(response.status_code(), 400, "{label}: {}", response.text());
        }

        let missing_field = post_mapper(
            app,
            &server,
            &admin,
            &alias,
            &mapper_body("m10", "hardcoded-role", json!({})),
        )
        .await
        .text();
        assert!(missing_field.contains("role_id"), "{missing_field}");

        let first = post_mapper(
            app,
            &server,
            &admin,
            &alias,
            &mapper_body("dup", "hardcoded-role", json!({"role_id": role})),
        )
        .await;
        assert_eq!(first.status_code(), 201);
        let duplicate = post_mapper(
            app,
            &server,
            &admin,
            &alias,
            &mapper_body("dup", "hardcoded-role", json!({"role_id": role})),
        )
        .await;
        assert_eq!(duplicate.status_code(), 400, "{}", duplicate.text());

        let ghost = Uuid::new_v4();
        let body = mapper_body("x", "hardcoded-role", json!({"role_id": role}));
        assert_eq!(
            server
                .get(&url(app, &alias, &format!("/mappers/{ghost}")))
                .authorization_bearer(&admin)
                .await
                .status_code(),
            404
        );
        assert_eq!(
            server
                .put(&url(app, &alias, &format!("/mappers/{ghost}")))
                .authorization_bearer(&admin)
                .json(&body)
                .await
                .status_code(),
            404
        );
        assert_eq!(
            server
                .delete(&url(app, &alias, &format!("/mappers/{ghost}")))
                .authorization_bearer(&admin)
                .await
                .status_code(),
            404
        );

        assert_eq!(
            server
                .get(&url(app, "no-such-provider", "/mappers"))
                .authorization_bearer(&admin)
                .await
                .status_code(),
            404
        );
        assert_eq!(
            post_mapper(app, &server, &admin, "no-such-provider", &body)
                .await
                .status_code(),
            404
        );
        assert_eq!(
            server
                .get(&url(app, "no-such-provider", &format!("/mappers/{ghost}")))
                .authorization_bearer(&admin)
                .await
                .status_code(),
            404
        );
    });
}

#[test]
#[ignore = "requires PostgreSQL - run: cargo test -p ferriskey-api --test idp_mapper_api_test -- --ignored"]
fn view_right_reads_manage_right_writes() {
    rt().block_on(async {
        let app = app();
        let server = app.server();
        let admin = app.admin_token(&server).await;
        let alias = create_provider(app, &server, &admin).await;
        let targets = create_targets(app, &server, &admin).await;
        let body = mapper_body(
            "seed",
            "hardcoded-role",
            json!({"role_id": targets.role_id}),
        );
        let seeded: Value = post_mapper(app, &server, &admin, &alias, &body)
            .await
            .json();
        let id = seeded["id"].as_str().expect("id").to_string();

        let viewer = user_with(app, &server, &admin, &["view_identity_providers"]).await;
        let nobody = user_with(app, &server, &admin, &[]).await;

        let listed = server
            .get(&url(app, &alias, "/mappers"))
            .authorization_bearer(&viewer)
            .await;
        assert_eq!(listed.status_code(), 200);
        assert_eq!(
            server
                .get(&url(app, &alias, &format!("/mappers/{id}")))
                .authorization_bearer(&viewer)
                .await
                .status_code(),
            200
        );
        assert_eq!(
            server
                .get(&app.path("/identity-provider-mapper-types"))
                .authorization_bearer(&viewer)
                .await
                .status_code(),
            200
        );
        assert_eq!(
            post_mapper(
                app,
                &server,
                &viewer,
                &alias,
                &mapper_body("v", "hardcoded-role", json!({"role_id": targets.role_id}))
            )
            .await
            .status_code(),
            403
        );
        assert_eq!(
            server
                .put(&url(app, &alias, &format!("/mappers/{id}")))
                .authorization_bearer(&viewer)
                .json(&body)
                .await
                .status_code(),
            403
        );
        assert_eq!(
            server
                .delete(&url(app, &alias, &format!("/mappers/{id}")))
                .authorization_bearer(&viewer)
                .await
                .status_code(),
            403
        );

        for response in [
            server
                .get(&url(app, &alias, "/mappers"))
                .authorization_bearer(&nobody)
                .await,
            server
                .get(&url(app, &alias, &format!("/mappers/{id}")))
                .authorization_bearer(&nobody)
                .await,
            server
                .get(&app.path("/identity-provider-mapper-types"))
                .authorization_bearer(&nobody)
                .await,
            post_mapper(app, &server, &nobody, &alias, &body).await,
        ] {
            assert_eq!(response.status_code(), 403, "{}", response.text());
        }

        let provider_manager =
            user_with(app, &server, &admin, &["manage_identity_providers"]).await;
        for mapper_type in [
            "claim-to-role",
            "hardcoded-role",
            "claim-to-attribute",
            "claim-to-property",
        ] {
            let body = mapper_body("refused", mapper_type, config_for(mapper_type, &targets));
            let created = post_mapper(app, &server, &provider_manager, &alias, &body).await;
            assert_eq!(
                created.status_code(),
                403,
                "{mapper_type}: {}",
                created.text()
            );
            let updated = server
                .put(&url(app, &alias, &format!("/mappers/{id}")))
                .authorization_bearer(&provider_manager)
                .json(&body)
                .await;
            assert_eq!(
                updated.status_code(),
                403,
                "{mapper_type}: {}",
                updated.text()
            );
        }

        let manager = user_with(
            app,
            &server,
            &admin,
            &["manage_identity_providers", "manage_users"],
        )
        .await;
        let created = post_mapper(
            app,
            &server,
            &manager,
            &alias,
            &mapper_body(
                "by-manager",
                "hardcoded-role",
                json!({"role_id": targets.role_id}),
            ),
        )
        .await;
        assert_eq!(created.status_code(), 201, "{}", created.text());

        let powerful = create_role(app, &server, &admin, &["manage_realm"]).await;
        let escalation = post_mapper(
            app,
            &server,
            &manager,
            &alias,
            &mapper_body("escalation", "hardcoded-role", json!({"role_id": powerful})),
        )
        .await;
        assert_eq!(escalation.status_code(), 403, "{}", escalation.text());

        assert_eq!(
            server
                .get(&url(app, &alias, "/mappers"))
                .await
                .status_code(),
            401
        );
    });
}

#[test]
#[ignore = "requires PostgreSQL - run: cargo test -p ferriskey-api --test idp_mapper_api_test -- --ignored"]
fn deleting_the_provider_removes_its_mappers() {
    rt().block_on(async {
        let app = app();
        let server = app.server();
        let admin = app.admin_token(&server).await;
        let alias = create_provider(app, &server, &admin).await;
        let targets = create_targets(app, &server, &admin).await;
        let created: Value = post_mapper(
            app,
            &server,
            &admin,
            &alias,
            &mapper_body("m", "hardcoded-role", json!({"role_id": targets.role_id})),
        )
        .await
        .json();
        let id = Uuid::parse_str(created["id"].as_str().expect("id")).expect("uuid");

        let deleted = server
            .delete(&url(app, &alias, ""))
            .authorization_bearer(&admin)
            .await;
        assert_eq!(deleted.status_code(), 200, "{}", deleted.text());

        let remaining: i64 =
            sqlx::query_scalar("SELECT count(*) FROM identity_provider_mappers WHERE id = $1")
                .bind(id)
                .fetch_one(&app.pool)
                .await
                .expect("count mappers");
        assert_eq!(remaining, 0);

        create_provider_named(app, &server, &admin, &alias).await;
        let listed: Value = server
            .get(&url(app, &alias, "/mappers"))
            .authorization_bearer(&admin)
            .await
            .json();
        assert_eq!(listed["data"].as_array().expect("data").len(), 0);
        assert_eq!(
            server
                .get(&url(app, &alias, &format!("/mappers/{id}")))
                .authorization_bearer(&admin)
                .await
                .status_code(),
            404
        );
    });
}

#[test]
#[ignore = "requires PostgreSQL - run: cargo test -p ferriskey-api --test idp_mapper_api_test -- --ignored"]
fn mapper_types_catalog_does_not_shadow_a_provider_alias() {
    rt().block_on(async {
        let app = app();
        let server = app.server();
        let admin = app.admin_token(&server).await;

        let response = server
            .get(&app.path("/identity-provider-mapper-types"))
            .authorization_bearer(&admin)
            .await;
        assert_eq!(response.status_code(), 200, "{}", response.text());
        let catalog: Value = response.json();
        let types: Vec<&str> = catalog["types"]
            .as_array()
            .expect("types")
            .iter()
            .map(|descriptor| descriptor["type"].as_str().expect("type"))
            .collect();
        assert_eq!(
            types,
            [
                "claim-to-role",
                "hardcoded-role",
                "claim-to-attribute",
                "claim-to-group",
                "claim-to-property"
            ]
        );
        let group = &catalog["types"][3];
        assert!(group["display_name"].is_string());
        assert_eq!(
            group["fields"],
            json!([
                {"name": "conditions", "kind": "conditions", "required": true},
                {"name": "organization_id", "kind": "organization_id", "required": true},
                {"name": "group_id", "kind": "group_id", "required": true},
            ])
        );
        assert_eq!(
            catalog["match_kinds"],
            json!(["equals", "contains", "regex"])
        );
        assert_eq!(catalog["sync_modes"], json!(["import", "force"]));

        create_provider_named(app, &server, &admin, "mapper-types").await;
        let provider = server
            .get(&url(app, "mapper-types", ""))
            .authorization_bearer(&admin)
            .await;
        assert_eq!(provider.status_code(), 200, "{}", provider.text());
        assert!(provider.json::<Value>().get("types").is_none());

        let targets = create_targets(app, &server, &admin).await;
        let created = post_mapper(
            app,
            &server,
            &admin,
            "mapper-types",
            &mapper_body("m", "hardcoded-role", json!({"role_id": targets.role_id})),
        )
        .await;
        assert_eq!(created.status_code(), 201, "{}", created.text());
        let listed = server
            .get(&url(app, "mapper-types", "/mappers"))
            .authorization_bearer(&admin)
            .await;
        assert_eq!(listed.status_code(), 200);
        assert_eq!(
            listed.json::<Value>()["data"]
                .as_array()
                .expect("data")
                .len(),
            1
        );

        let update = server
            .put(&url(app, "mapper-types", ""))
            .authorization_bearer(&admin)
            .json(&json!({"display_name": "still reachable"}))
            .await;
        assert_eq!(update.status_code(), 200, "{}", update.text());
        let deleted = server
            .delete(&url(app, "mapper-types", ""))
            .authorization_bearer(&admin)
            .await;
        assert_eq!(deleted.status_code(), 200, "{}", deleted.text());
    });
}
