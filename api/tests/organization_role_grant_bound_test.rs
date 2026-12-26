//! GHSA-87v7-x7jx-mrh5. An administrator holding only `manage_organizations`
//! must not hand out, through a group or an organization membership, a role
//! granting permissions they do not hold. A group passes on its own roles and
//! those of its ancestors, so joining it is bounded like assigning them.

mod common;

use axum_test::{TestResponse, TestServer};
use common::{ADMIN_CLIENT_ID, SeededUser, TestApp, app, password_grant, rt};
use serde_json::{Value, json};
use uuid::Uuid;

const PASSWORD: &str = "Gr4nt-B0und-Passw0rd!";

struct Fixture {
    server: TestServer,
    admin_token: String,
    delegate: SeededUser,
    delegate_token: String,
    organization_id: String,
    privileged_role_id: String,
    privileged_group_id: String,
}

fn unique(prefix: &str) -> String {
    format!("{prefix}-{}", Uuid::new_v4().simple())
}

fn assert_status(response: &TestResponse, expected: u16, what: &str) {
    assert_eq!(
        response.status_code(),
        expected,
        "{what}: {}",
        response.text()
    );
}

async fn post(
    app: &TestApp,
    server: &TestServer,
    token: &str,
    path: &str,
    body: Value,
) -> TestResponse {
    server
        .post(&app.path(path))
        .authorization_bearer(token)
        .json(&body)
        .await
}

async fn create_role(
    app: &TestApp,
    server: &TestServer,
    token: &str,
    permissions: &[&str],
) -> String {
    let response = post(
        app,
        server,
        token,
        "/roles",
        json!({
            "name": unique("role"),
            "description": "grant bound test",
            "permissions": permissions,
        }),
    )
    .await;
    assert_status(&response, 201, "create role");
    response.json::<Value>()["data"]["id"]
        .as_str()
        .expect("role id")
        .to_string()
}

async fn fixture(app: &TestApp, delegate_permissions: &[&str]) -> Fixture {
    let server = app.server();
    let admin_token = app.admin_token(&server).await;

    let delegate = app.user(&server, PASSWORD).await;
    let delegate_role_id = create_role(app, &server, &admin_token, delegate_permissions).await;
    let assigned = post(
        app,
        &server,
        &admin_token,
        &format!("/users/{}/roles/{delegate_role_id}", delegate.id),
        json!({}),
    )
    .await;
    assert_status(&assigned, 200, "assign the delegate role");
    let grant = password_grant(
        &server,
        app,
        ADMIN_CLIENT_ID,
        None,
        &delegate.username,
        PASSWORD,
    )
    .await;
    assert_status(&grant, 200, "delegate token");
    let delegate_token = grant.json::<Value>()["access_token"]
        .as_str()
        .expect("access_token")
        .to_string();

    let alias = unique("org");
    let organization = post(
        app,
        &server,
        &admin_token,
        "/organizations",
        json!({"name": alias, "alias": alias}),
    )
    .await;
    assert_status(&organization, 201, "create organization");
    let organization_id = organization.json::<Value>()["id"]
        .as_str()
        .expect("organization id")
        .to_string();

    let privileged_role_id = create_role(app, &server, &admin_token, &["manage_realm"]).await;
    let mut fixture = Fixture {
        server,
        admin_token,
        delegate,
        delegate_token,
        organization_id,
        privileged_role_id,
        privileged_group_id: String::new(),
    };
    fixture.privileged_group_id = fixture.create_group(app, None).await;
    let granted = post(
        app,
        &fixture.server,
        &fixture.admin_token,
        &fixture.groups(&format!("/{}/roles", fixture.privileged_group_id)),
        json!({"role_id": fixture.privileged_role_id}),
    )
    .await;
    assert_status(&granted, 204, "a realm administrator assigns any role");
    fixture
}

impl Fixture {
    fn organization(&self, suffix: &str) -> String {
        format!("/organizations/{}{suffix}", self.organization_id)
    }

    fn groups(&self, suffix: &str) -> String {
        self.organization(&format!("/groups{suffix}"))
    }

    async fn attempt(&self, app: &TestApp, path: &str, body: Value) -> TestResponse {
        post(app, &self.server, &self.delegate_token, path, body).await
    }

    async fn create_group(&self, app: &TestApp, parent: Option<&str>) -> String {
        let response = self
            .attempt(
                app,
                &self.groups(""),
                json!({"name": unique("group"), "parent_group_id": parent}),
            )
            .await;
        assert_status(&response, 201, "create group");
        response.json::<Value>()["id"]
            .as_str()
            .expect("group id")
            .to_string()
    }

    async fn join(&self, app: &TestApp, group_id: &str) -> TestResponse {
        self.attempt(
            app,
            &self.groups(&format!("/{group_id}/members")),
            json!({"user_id": self.delegate.id}),
        )
        .await
    }

    async fn update_group(&self, app: &TestApp, group_id: &str, body: Value) -> TestResponse {
        self.server
            .put(&app.path(&self.groups(&format!("/{group_id}"))))
            .authorization_bearer(&self.delegate_token)
            .json(&body)
            .await
    }

    async fn read(&self, app: &TestApp, path: &str) -> String {
        let response = self
            .server
            .get(&app.path(path))
            .authorization_bearer(&self.admin_token)
            .await;
        assert_status(&response, 200, path);
        response.text()
    }
}

#[test]
#[ignore = "requires PostgreSQL - run: cargo test -p ferriskey-api --test organization_role_grant_bound_test -- --ignored"]
fn ghsa_87v7_x7jx_mrh5_a_group_role_above_the_caller_is_refused() {
    rt().block_on(async {
        let app = app();
        let fixture = fixture(app, &["manage_organizations"]).await;
        let group_id = fixture.create_group(app, None).await;
        let roles = fixture.groups(&format!("/{group_id}/roles"));

        let response = fixture
            .attempt(app, &roles, json!({"role_id": fixture.privileged_role_id}))
            .await;

        assert_status(&response, 403, "assign a manage_realm role to a group");
        assert!(
            !fixture
                .read(app, &roles)
                .await
                .contains(&fixture.privileged_role_id)
        );
    });
}

#[test]
#[ignore = "requires PostgreSQL - run: cargo test -p ferriskey-api --test organization_role_grant_bound_test -- --ignored"]
fn ghsa_87v7_x7jx_mrh5_a_member_role_above_the_caller_is_refused() {
    rt().block_on(async {
        let app = app();
        let fixture = fixture(app, &["manage_organizations"]).await;
        let joined = fixture
            .attempt(
                app,
                &fixture.organization("/members"),
                json!({"user_id": fixture.delegate.id}),
            )
            .await;
        assert_status(&joined, 201, "join the organization");
        let roles = fixture.organization(&format!("/members/{}/roles", fixture.delegate.id));

        let response = fixture
            .attempt(app, &roles, json!({"role_id": fixture.privileged_role_id}))
            .await;

        assert_status(&response, 403, "assign a manage_realm role to a member");
        assert!(
            !fixture
                .read(app, &roles)
                .await
                .contains(&fixture.privileged_role_id)
        );
    });
}

#[test]
#[ignore = "requires PostgreSQL - run: cargo test -p ferriskey-api --test organization_role_grant_bound_test -- --ignored"]
fn ghsa_87v7_x7jx_mrh5_joining_a_group_above_the_caller_is_refused() {
    rt().block_on(async {
        let app = app();
        let fixture = fixture(app, &["manage_organizations"]).await;
        let child = fixture
            .create_group(app, Some(&fixture.privileged_group_id))
            .await;
        let grandchild = fixture.create_group(app, Some(&child)).await;

        for (group_id, what) in [
            (&fixture.privileged_group_id, "the privileged group"),
            (&child, "a child of the privileged group"),
            (&grandchild, "a grandchild of the privileged group"),
        ] {
            let response = fixture.join(app, group_id).await;

            assert_status(&response, 403, what);
            assert!(
                !fixture
                    .read(app, &fixture.groups(&format!("/{group_id}/members")))
                    .await
                    .contains(&fixture.delegate.id),
                "{what}"
            );
        }
    });
}

#[test]
#[ignore = "requires PostgreSQL - run: cargo test -p ferriskey-api --test organization_role_grant_bound_test -- --ignored"]
fn ghsa_87v7_x7jx_mrh5_moving_a_group_under_one_above_the_caller_is_refused() {
    rt().block_on(async {
        let app = app();
        let fixture = fixture(app, &["manage_organizations"]).await;
        let child = fixture
            .create_group(app, Some(&fixture.privileged_group_id))
            .await;
        let own = fixture.create_group(app, None).await;
        assert_status(&fixture.join(app, &own).await, 201, "join an own group");

        for parent in [&fixture.privileged_group_id, &child] {
            let response = fixture
                .update_group(app, &own, json!({"parent_group_id": parent}))
                .await;

            assert_status(&response, 403, "move under a privileged parent");
            assert!(
                !fixture
                    .read(app, &fixture.groups(&format!("/{own}")))
                    .await
                    .contains(parent.as_str())
            );
        }
    });
}

#[test]
#[ignore = "requires PostgreSQL - run: cargo test -p ferriskey-api --test organization_role_grant_bound_test -- --ignored"]
fn ghsa_87v7_x7jx_mrh5_mapping_a_group_above_the_caller_is_refused() {
    rt().block_on(async {
        let app = app();
        let fixture = fixture(app, &["manage_organizations", "manage_identity_providers"]).await;
        let child = fixture
            .create_group(app, Some(&fixture.privileged_group_id))
            .await;
        let harmless = fixture.create_group(app, None).await;
        let alias = unique("idp");
        let provider = fixture
            .attempt(
                app,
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
        assert_status(&provider, 201, "create provider");

        for (group_id, expected) in [
            (&fixture.privileged_group_id, 403),
            (&child, 403),
            (&harmless, 201),
        ] {
            let response = fixture
                .attempt(
                    app,
                    &format!("/identity-providers/{alias}/mappers"),
                    json!({
                        "name": unique("mapper"),
                        "type": "claim-to-group",
                        "config": {
                            "conditions": [{"claim": "groups", "match": "contains", "value": "a"}],
                            "organization_id": fixture.organization_id,
                            "group_id": group_id,
                        },
                    }),
                )
                .await;

            assert_status(&response, expected, "map a group");
        }
    });
}

#[test]
#[ignore = "requires PostgreSQL - run: cargo test -p ferriskey-api --test organization_role_grant_bound_test -- --ignored"]
fn a_delegate_still_grants_roles_within_its_own_permissions() {
    rt().block_on(async {
        let app = app();
        let fixture = fixture(app, &["manage_organizations"]).await;
        let joined = fixture
            .attempt(
                app,
                &fixture.organization("/members"),
                json!({"user_id": fixture.delegate.id}),
            )
            .await;
        assert_status(&joined, 201, "join the organization");
        let parent = fixture.create_group(app, None).await;
        let child = fixture.create_group(app, None).await;

        for permissions in [&[][..], &["manage_organizations"][..]] {
            let role_id =
                create_role(app, &fixture.server, &fixture.admin_token, permissions).await;
            for path in [
                fixture.groups(&format!("/{parent}/roles")),
                fixture.organization(&format!("/members/{}/roles", fixture.delegate.id)),
            ] {
                let response = fixture
                    .attempt(app, &path, json!({"role_id": role_id}))
                    .await;
                assert_status(&response, 204, &path);
            }
        }

        let moved = fixture
            .update_group(app, &child, json!({"parent_group_id": parent}))
            .await;
        assert_status(&moved, 200, "move under a group within bounds");
        assert_status(&fixture.join(app, &child).await, 201, "join the child");
    });
}

#[test]
#[ignore = "requires PostgreSQL - run: cargo test -p ferriskey-api --test organization_role_grant_bound_test -- --ignored"]
fn a_delegate_still_renames_a_group_that_stays_under_a_privileged_parent() {
    rt().block_on(async {
        let app = app();
        let fixture = fixture(app, &["manage_organizations"]).await;
        let child = fixture
            .create_group(app, Some(&fixture.privileged_group_id))
            .await;

        let response = fixture
            .update_group(
                app,
                &child,
                json!({
                    "name": unique("renamed"),
                    "parent_group_id": fixture.privileged_group_id,
                }),
            )
            .await;

        assert_status(&response, 200, "rename without moving");
    });
}
