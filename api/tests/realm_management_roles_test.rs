mod common;

use axum::http::Method;
use axum_test::TestServer;
use common::{ADMIN_CLIENT_ID, ClientSpec, TestApp, master_instance, password_grant, rt};
use serde_json::{Value, json};
use uuid::Uuid;

const PASSWORD: &str = "Str0ng!P@ssword#2024";
const DELEGATED: &[&str] = &[
    "manage_roles",
    "manage_users",
    "manage_clients",
    "manage_identity_providers",
];

struct Api<'a> {
    app: &'a TestApp,
    server: &'a TestServer,
    token: String,
}

impl Api<'_> {
    async fn call(&self, method: Method, path: &str, body: Value) -> (u16, Value) {
        let response = self
            .server
            .method(method, &self.app.path(path))
            .authorization_bearer(&self.token)
            .json(&body)
            .await;
        let status = response.status_code().as_u16();
        (
            status,
            serde_json::from_str(&response.text()).unwrap_or(Value::Null),
        )
    }

    async fn create_role(&self, path: &str, permissions: &[&str]) -> (u16, Option<Uuid>) {
        let body = json!({
            "name": format!("role-{}", Uuid::new_v4().simple()),
            "permissions": permissions,
        });
        let (status, created) = self.call(Method::POST, path, body).await;
        let id = created["data"]["id"].as_str().or(created["id"].as_str());
        (status, id.and_then(|id| Uuid::parse_str(id).ok()))
    }
}

async fn management_client(app: &TestApp, realm: &str) -> Uuid {
    sqlx::query_scalar("SELECT id FROM clients WHERE client_id = $1 AND realm_id = $2")
        .bind(format!("{realm}-realm"))
        .bind(app.realm_id)
        .fetch_one(&app.pool)
        .await
        .expect("management client")
}

async fn every_role_operation(api: &Api<'_>, admin: &Api<'_>, client: Uuid) -> Vec<(String, u16)> {
    let roles = format!("/clients/{client}/roles");
    let user = api.app.user(api.server, PASSWORD).await;
    let alias = format!("idp-{}", Uuid::new_v4().simple());
    let (provider, body) = admin
        .call(
            Method::POST,
            "/identity-providers",
            json!({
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
            }),
        )
        .await;
    assert_eq!(provider, 201, "{body}");

    let (_, assigned) = admin.create_role(&roles, &["manage_users"]).await;
    let assigned = assigned.expect("role");
    let membership = format!("/users/{}/roles/{assigned}", user.id);
    let (granted, body) = admin.call(Method::POST, &membership, json!({})).await;
    assert_eq!(granted, 200, "{body}");
    let (_, target) = admin.create_role(&roles, &["manage_users"]).await;
    let target = target.expect("role");

    let mut statuses = vec![(
        "create".to_string(),
        api.create_role(&roles, &["manage_users"]).await.0,
    )];
    for (name, method, path, body) in [
        (
            "rename",
            Method::PUT,
            format!("/roles/{target}"),
            json!({"name": format!("renamed-{target}")}),
        ),
        (
            "permissions",
            Method::PATCH,
            format!("/roles/{target}/permissions"),
            json!({"permissions": ["manage_roles"]}),
        ),
        (
            "assign",
            Method::POST,
            format!("/users/{}/roles/{target}", user.id),
            json!({}),
        ),
        ("unassign", Method::DELETE, membership, json!({})),
        (
            "map",
            Method::POST,
            format!("/identity-providers/{alias}/mappers"),
            json!({"name": "m", "type": "hardcoded-role", "config": {"role_id": target}}),
        ),
        (
            "delete",
            Method::DELETE,
            format!("/roles/{target}"),
            json!({}),
        ),
    ] {
        statuses.push((name.to_string(), api.call(method, &path, body).await.0));
    }
    statuses
}

#[test]
#[ignore = "requires PostgreSQL - run: cargo test -p ferriskey-api --test realm_management_roles_test -- --ignored"]
fn only_a_master_administrator_changes_the_roles_of_a_realm_management_client() {
    rt().block_on(async {
        let app = master_instance("").await;
        let server = app.server();
        let tenant = format!("tenant-{}", Uuid::new_v4().simple());
        let created = server
            .post("/realms")
            .authorization_bearer(&app.admin_token(&server).await)
            .json(&json!({ "name": tenant }))
            .await;
        assert_eq!(created.status_code(), 201, "{}", created.text());
        let admin = Api {
            app: &app,
            server: &server,
            token: app.admin_token(&server).await,
        };

        let caller = app.user(&server, PASSWORD).await;
        let (_, role) = admin.create_role("/roles", DELEGATED).await;
        let role = role.expect("role");
        let (assigned, body) = admin
            .call(
                Method::POST,
                &format!("/users/{}/roles/{role}", caller.id),
                json!({}),
            )
            .await;
        assert_eq!(assigned, 200, "{body}");
        let granted = password_grant(
            &server,
            &app,
            ADMIN_CLIENT_ID,
            None,
            &caller.username,
            PASSWORD,
        )
        .await;
        let delegate = Api {
            app: &app,
            server: &server,
            token: granted.json::<Value>()["access_token"]
                .as_str()
                .expect("access token")
                .to_string(),
        };

        let of_tenant = management_client(&app, &tenant).await;
        let of_master = management_client(&app, "master").await;
        let ordinary = app.client(ClientSpec::public()).await.id;

        for (operation, status) in every_role_operation(&delegate, &admin, of_tenant).await {
            assert_eq!(status, 403, "{operation} by a delegate");
        }
        for (caller, client) in [
            (&admin, of_tenant),
            (&delegate, of_master),
            (&delegate, ordinary),
        ] {
            for (operation, status) in every_role_operation(caller, &admin, client).await {
                assert!((200..300).contains(&status), "{operation}: {status}");
            }
        }
    });
}

#[test]
#[ignore = "requires PostgreSQL - run: cargo test -p ferriskey-api --test realm_management_roles_test -- --ignored"]
fn a_realm_admin_creates_a_client_role_and_is_told_when_its_name_is_taken() {
    rt().block_on(async {
        let master = master_instance("").await;
        let server = master.server();
        let tenant = format!("tenant-{}", Uuid::new_v4().simple());
        let master_token = master.admin_token(&server).await;
        let created = server
            .post("/realms")
            .authorization_bearer(&master_token)
            .json(&json!({ "name": tenant }))
            .await;
        assert_eq!(created.status_code(), 201, "{}", created.text());
        let tenant_id: Uuid = sqlx::query_scalar("SELECT id FROM realms WHERE name = $1")
            .bind(&tenant)
            .fetch_one(&master.pool)
            .await
            .expect("tenant realm");
        let app = master.realm_view(&tenant, tenant_id);
        let platform = Api {
            app: &app,
            server: &server,
            token: master_token,
        };

        let (created, user) = platform
            .call(
                Method::POST,
                "/users",
                json!({
                    "username": "tenant-admin",
                    "firstname": "Tenant",
                    "lastname": "Admin",
                    "email": "tenant-admin@ferriskey.test",
                    "email_verified": true,
                }),
            )
            .await;
        assert_eq!(created, 200, "{user}");
        let user = user["data"]["id"].as_str().expect("user id");
        let (reset, body) = platform
            .call(
                Method::PUT,
                &format!("/users/{user}/reset-password"),
                json!({ "value": PASSWORD, "temporary": false, "credential_type": "password" }),
            )
            .await;
        assert_eq!(reset, 200, "{body}");
        let (_, role) = platform
            .create_role("/roles", &["manage_realm", "manage_roles", "view_realm"])
            .await;
        let role = role.expect("realm role");
        let (assigned, body) = platform
            .call(
                Method::POST,
                &format!("/users/{user}/roles/{role}"),
                json!({}),
            )
            .await;
        assert_eq!(assigned, 200, "{body}");

        let login = app
            .client_in(tenant_id, ClientSpec::public().with_direct_access())
            .await;
        let granted = password_grant(
            &server,
            &app,
            &login.client_id,
            None,
            "tenant-admin",
            PASSWORD,
        )
        .await;
        assert_eq!(granted.status_code(), 200, "{}", granted.text());
        let tenant_admin = Api {
            app: &app,
            server: &server,
            token: granted.json::<Value>()["access_token"]
                .as_str()
                .expect("access token")
                .to_string(),
        };

        let client = app.client_in(tenant_id, ClientSpec::public()).await.id;
        let other = app.client_in(tenant_id, ClientSpec::public()).await.id;
        let peek = json!({ "name": "peek", "permissions": ["view_realm"] });

        let first = tenant_admin
            .call(
                Method::POST,
                &format!("/clients/{client}/roles"),
                peek.clone(),
            )
            .await;
        assert_eq!(first.0, 201, "{first:?}");

        for (caller, path) in [
            (&tenant_admin, format!("/clients/{client}/roles")),
            (&tenant_admin, format!("/clients/{other}/roles")),
            (&tenant_admin, "/roles".to_string()),
            (&platform, format!("/clients/{client}/roles")),
        ] {
            let (status, body) = caller.call(Method::POST, &path, peek.clone()).await;
            assert_eq!(status, 409, "{path}: {body}");
        }
    });
}
