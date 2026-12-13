mod common;

use axum_test::{TestResponse, TestServer};
use common::mtls::{
    TestAuthority, TestCertificate, client_credentials, client_named, create_client_response,
    issued_client, presenting, trust,
};
use common::{CALLBACK, TRUSTED_PROXY, TestApp, mtls_app, rt};
use serde_json::{Value, json};
use uuid::Uuid;

const KIND: &str = "subject_dn_pattern";

fn through_the_proxy(app: &TestApp) -> TestServer {
    app.server_reached_from(TRUSTED_PROXY)
}

async fn token_request(
    server: &TestServer,
    app: &TestApp,
    client_id: &str,
    certificate: &TestCertificate,
) -> TestResponse {
    presenting(client_credentials(server, app, client_id), certificate).await
}

fn refused_as_invalid_client(response: &TestResponse) -> bool {
    response.status_code() == 401
        && serde_json::from_str::<Value>(&response.text())
            .is_ok_and(|body| body["error"] == "invalid_client")
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test mtls_subject_pattern_test -- --ignored"]
fn spec_2131_1_a_pattern_accepts_the_certificates_whose_whole_name_it_matches() {
    rt().block_on(async {
        let app = mtls_app();
        let server = through_the_proxy(app);
        let authority = TestAuthority::new("Pattern CA");
        trust(&server, app, &authority).await;
        let fleet = format!("fleet{}", Uuid::new_v4().simple());

        for pattern in [
            format!("CN={fleet}-[0-9]+,C=FR"),
            format!("CN={fleet}-[0-9]+, C=FR"),
        ] {
            let client = issued_client(&server, app, KIND, &pattern).await;

            for name in [format!("{fleet}-1"), format!("{fleet}-42")] {
                let certificate = authority.issue(client_named(&name));
                let response = token_request(&server, app, &client.client_id, &certificate).await;

                assert_eq!(
                    response.status_code(),
                    200,
                    "{pattern} {name}: {}",
                    response.text()
                );
            }
        }
    });
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test mtls_subject_pattern_test -- --ignored"]
fn spec_2131_2_a_pattern_does_not_accept_a_longer_name() {
    rt().block_on(async {
        let app = mtls_app();
        let server = through_the_proxy(app);
        let authority = TestAuthority::new("Pattern CA");
        trust(&server, app, &authority).await;
        let app_name = format!("app{}", Uuid::new_v4().simple());
        let client = issued_client(&server, app, KIND, &format!("CN={app_name},C=FR")).await;

        let exact = authority.issue(client_named(&app_name));
        let accepted = token_request(&server, app, &client.client_id, &exact).await;
        assert_eq!(accepted.status_code(), 200, "{}", accepted.text());

        for name in [format!("{app_name}-2"), format!("x{app_name}")] {
            let certificate = authority.issue(client_named(&name));
            let response = token_request(&server, app, &client.client_id, &certificate).await;

            assert!(
                refused_as_invalid_client(&response),
                "{name}: {} {}",
                response.status_code(),
                response.text()
            );
        }
    });
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test mtls_subject_pattern_test -- --ignored"]
fn spec_2131_3_an_invalid_pattern_is_refused_when_the_client_is_saved() {
    rt().block_on(async {
        let app = mtls_app();
        let server = app.server();

        for pattern in ["CN=(app", "CN=app)|(X", ""] {
            let (_, response) = create_client_response(
                &server,
                app,
                json!({
                    "token_endpoint_auth_method": "tls_client_auth",
                    "certificate_subject": { "kind": KIND, "value": pattern },
                }),
            )
            .await;

            assert!(
                response.status_code().is_client_error(),
                "{pattern:?}: {} {}",
                response.status_code(),
                response.text()
            );
        }

        let client = issued_client(&server, app, KIND, "CN=app-[0-9]+,C=FR").await;
        let token = app.admin_token(&server).await;
        let stored = server
            .get(&app.path(&format!("/clients/{}", client.id)))
            .add_header("Authorization", format!("Bearer {token}"))
            .await
            .json::<Value>();
        assert_eq!(
            stored["data"]["certificate_subject"],
            json!({ "kind": KIND, "value": "CN=app-[0-9]+,C=FR" })
        );

        app.set_registration_toggles(true, false).await;
        let registered = server
            .post(&app.path("/clients/register"))
            .json(&json!({
                "redirect_uris": [CALLBACK],
                "token_endpoint_auth_method": "tls_client_auth",
                "tls_client_auth_subject_dn_pattern": "CN=.*",
            }))
            .await;
        assert_eq!(registered.status_code(), 400, "{}", registered.text());
    });
}
