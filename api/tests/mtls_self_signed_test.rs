mod common;

use std::net::TcpListener;

use axum_test::TestServer;
use common::mtls::{
    CreatedClient, TestCertificate, client_credentials, create_client, create_client_response,
    presenting, self_signed_client,
};
use common::{
    CALLBACK, CLIENT_CERT_HEADER, TRUSTED_PROXY, TestApp, UNTRUSTED_PEER, app,
    certificate_header_listeners, mtls_app, rt,
};
use ferriskey_api::application::http::server::tls::serve_plain;
use ferriskey_api_core::client_certificate::CertificateSource;
use serde_json::{Value, json};
use uuid::Uuid;

const METHOD: &str = "self_signed_tls_client_auth";
const ASSERTION_TYPE: &str = "urn:ietf:params:oauth:client-assertion-type:jwt-bearer";
const PKCE_CHALLENGE: &str = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";

struct Endpoint<'a> {
    name: &'static str,
    path: String,
    form: &'a [(&'a str, &'a str)],
    accepted: u16,
}

fn through_the_proxy(app: &TestApp) -> TestServer {
    app.server_reached_from(TRUSTED_PROXY)
}

async fn access_token(
    server: &TestServer,
    app: &TestApp,
    client: &CreatedClient,
    certificate: &TestCertificate,
) -> String {
    let response = presenting(
        client_credentials(server, app, &client.client_id),
        certificate,
    )
    .await;
    assert_eq!(response.status_code(), 200, "{}", response.text());

    response.json::<Value>()["access_token"]
        .as_str()
        .expect("access_token")
        .to_string()
}

async fn issuer(server: &TestServer, app: &TestApp) -> String {
    let document = server
        .get(&app.path("/.well-known/openid-configuration"))
        .await;
    assert_eq!(document.status_code(), 200, "{}", document.text());

    document.json::<Value>()["issuer"]
        .as_str()
        .expect("issuer")
        .to_string()
}

fn with_an_assertion(
    server: &TestServer,
    app: &TestApp,
    client_id: &str,
    assertion: &str,
) -> axum_test::TestRequest {
    server.post(&app.oidc("token")).form(&[
        ("grant_type", "client_credentials"),
        ("client_id", client_id),
        ("client_assertion_type", ASSERTION_TYPE),
        ("client_assertion", assertion),
    ])
}

fn refused_as_invalid_client(response: &axum_test::TestResponse) -> bool {
    response.status_code() == 401
        && serde_json::from_str::<Value>(&response.text())
            .is_ok_and(|body| body["error"] == "invalid_client")
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test mtls_self_signed_test -- --ignored"]
fn spec_2128_1_a_registered_self_signed_certificate_gets_a_token() {
    rt().block_on(async {
        let app = mtls_app();
        let server = through_the_proxy(app);
        let certificate = TestCertificate::self_signed();
        let client = self_signed_client(&server, app, &certificate).await;

        let token = access_token(&server, app, &client, &certificate).await;

        assert_eq!(common::decode_unverified(&token)["azp"], client.client_id);
    });
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test mtls_self_signed_test -- --ignored"]
fn spec_2190_2_a_header_sent_through_the_main_port_is_not_read() {
    rt().block_on(async {
        let app = mtls_app();
        let server = through_the_proxy(app);
        let certificate = TestCertificate::self_signed();
        let client = self_signed_client(&server, app, &certificate).await;

        let through_the_main_port = presenting(
            client_credentials(
                &app.main_port_reached_from(TRUSTED_PROXY),
                app,
                &client.client_id,
            ),
            &certificate,
        )
        .await;

        assert!(
            refused_as_invalid_client(&through_the_main_port),
            "{} {}",
            through_the_main_port.status_code(),
            through_the_main_port.text()
        );
        access_token(&server, app, &client, &certificate).await;
    });
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test mtls_self_signed_test -- --ignored"]
fn spec_2190_4_each_port_reads_its_own_certificate_source() {
    rt().block_on(async {
        let app = mtls_app();
        let certificate = TestCertificate::self_signed();
        let client = self_signed_client(&through_the_proxy(app), app, &certificate).await;
        let header = certificate.header();
        let token_endpoint = app.oidc("token");
        let mut answers = Vec::new();

        for listener in certificate_header_listeners() {
            let socket = TcpListener::bind("127.0.0.1:0").expect("bind");
            let address = socket.local_addr().expect("local address");
            rt().spawn(serve_plain(
                socket,
                listener.route(app.router_reached_from(TRUSTED_PROXY)),
                axum_server::Handle::new(),
            ));

            let response = reqwest::Client::new()
                .post(format!("http://{address}{token_endpoint}"))
                .header(CLIENT_CERT_HEADER, header.as_bytes())
                .form(&[
                    ("grant_type", "client_credentials"),
                    ("client_id", client.client_id.as_str()),
                ])
                .send()
                .await
                .expect("answer");

            answers.push((listener.certificate_source, response.status().as_u16()));
        }

        assert_eq!(
            answers,
            vec![
                (CertificateSource::Handshake, 401),
                (CertificateSource::ForwardedHeader, 200),
            ]
        );
    });
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test mtls_self_signed_test -- --ignored"]
fn spec_2128_2_another_certificate_or_none_is_refused() {
    rt().block_on(async {
        let app = mtls_app();
        let server = through_the_proxy(app);
        let registered = TestCertificate::self_signed();
        let other = TestCertificate::self_signed();
        let client = self_signed_client(&server, app, &registered).await;

        let with_another =
            presenting(client_credentials(&server, app, &client.client_id), &other).await;
        let with_none = client_credentials(&server, app, &client.client_id).await;
        let from_a_stranger = presenting(
            client_credentials(
                &app.server_reached_from(UNTRUSTED_PEER),
                app,
                &client.client_id,
            ),
            &registered,
        )
        .await;
        let without_a_peer = presenting(
            client_credentials(&app.server(), app, &client.client_id),
            &registered,
        )
        .await;

        for (case, response) in [
            ("another certificate", with_another),
            ("no certificate", with_none),
            ("header from an untrusted peer", from_a_stranger),
            ("header without a peer address", without_a_peer),
        ] {
            assert!(
                refused_as_invalid_client(&response),
                "{case}: {} {}",
                response.status_code(),
                response.text()
            );
        }
    });
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test mtls_self_signed_test -- --ignored"]
fn spec_2128_3_a_secret_or_an_assertion_is_refused_for_a_certificate_client() {
    rt().block_on(async {
        let app = mtls_app();
        let server = through_the_proxy(app);
        let certificate = TestCertificate::self_signed();
        let client = self_signed_client(&server, app, &certificate).await;
        let secret = client.secret.clone().unwrap_or_else(|| "guess".to_string());

        let with_secret = presenting(
            server.post(&app.oidc("token")).form(&[
                ("grant_type", "client_credentials"),
                ("client_id", client.client_id.as_str()),
                ("client_secret", secret.as_str()),
            ]),
            &certificate,
        )
        .await;
        let audience = issuer(&server, app).await;
        let assertion_client = create_client(
            &server,
            app,
            json!({
                "token_endpoint_auth_method": "private_key_jwt",
                "jwks": certificate.key_set(),
            }),
        )
        .await;
        let accepted_elsewhere = with_an_assertion(
            &server,
            app,
            &assertion_client.client_id,
            &certificate.assertion(&assertion_client.client_id, &audience),
        )
        .await;
        assert_eq!(
            accepted_elsewhere.status_code(),
            200,
            "{}",
            accepted_elsewhere.text()
        );

        let with_assertion = presenting(
            with_an_assertion(
                &server,
                app,
                &client.client_id,
                &certificate.assertion(&client.client_id, &audience),
            ),
            &certificate,
        )
        .await;

        for (case, response) in [("secret", with_secret), ("assertion", with_assertion)] {
            assert!(
                refused_as_invalid_client(&response),
                "{case}: {} {}",
                response.status_code(),
                response.text()
            );
        }
    });
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test mtls_self_signed_test -- --ignored"]
fn issue_2196_an_empty_secret_does_not_refuse_a_certificate_client() {
    rt().block_on(async {
        let app = mtls_app();
        let server = through_the_proxy(app);
        let certificate = TestCertificate::self_signed();
        let client = self_signed_client(&server, app, &certificate).await;

        let response = presenting(
            server.post(&app.oidc("token")).form(&[
                ("grant_type", "client_credentials"),
                ("client_id", client.client_id.as_str()),
                ("client_secret", ""),
            ]),
            &certificate,
        )
        .await;

        assert_eq!(response.status_code(), 200, "{}", response.text());
    });
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test mtls_self_signed_test -- --ignored"]
fn spec_2128_4_saving_the_method_needs_keys_and_certificate_handling() {
    rt().block_on(async {
        let on = mtls_app();
        let off = app();
        let certificate = TestCertificate::self_signed();
        let with_keys = json!({
            "token_endpoint_auth_method": METHOD,
            "jwks": certificate.key_set(),
        });

        let (_, without_keys) = create_client_response(
            &on.server(),
            on,
            json!({ "token_endpoint_auth_method": METHOD }),
        )
        .await;
        let (_, while_off) = create_client_response(&off.server(), off, with_keys.clone()).await;

        assert_eq!(without_keys.status_code(), 400, "{}", without_keys.text());
        assert_eq!(while_off.status_code(), 422, "{}", while_off.text());
        assert!(
            while_off.text().contains("client_certificates_disabled"),
            "{}",
            while_off.text()
        );

        let (_, created) = create_client_response(&off.server(), off, json!({})).await;
        let id = created.json::<Value>()["id"]
            .as_str()
            .and_then(|id| Uuid::parse_str(id).ok())
            .expect("client id");
        let token = off.admin_token(&off.server()).await;
        let updated = off
            .server()
            .patch(&off.path(&format!("/clients/{id}")))
            .add_header("Authorization", format!("Bearer {token}"))
            .json(&with_keys)
            .await;

        assert_eq!(updated.status_code(), 422, "{}", updated.text());

        let registration = json!({
            "redirect_uris": [CALLBACK],
            "token_endpoint_auth_method": METHOD,
            "jwks": certificate.key_set(),
        });
        off.set_registration_toggles(false, false).await;
        let while_closed = off
            .server()
            .post(&off.path("/clients/register"))
            .json(&registration)
            .await;
        off.set_registration_toggles(true, false).await;
        let registered = off
            .server()
            .post(&off.path("/clients/register"))
            .json(&registration)
            .await;

        assert_eq!(while_closed.status_code(), 404, "{}", while_closed.text());
        assert_eq!(registered.status_code(), 400, "{}", registered.text());
        assert_eq!(
            registered.json::<Value>()["error"],
            "invalid_client_metadata"
        );
    });
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test mtls_self_signed_test -- --ignored"]
fn spec_2128_5_metadata_lists_the_method_only_while_certificate_handling_is_on() {
    rt().block_on(async {
        for (app, listed) in [(mtls_app(), true), (app(), false)] {
            for path in [
                format!("/realms/{}/.well-known/openid-configuration", app.realm),
                format!(
                    "/.well-known/oauth-authorization-server/realms/{}",
                    app.realm
                ),
            ] {
                let metadata = app.server().get(&path).await.json::<Value>();
                let methods = metadata["token_endpoint_auth_methods_supported"]
                    .as_array()
                    .expect("methods");

                assert_eq!(
                    methods.iter().any(|method| method == METHOD),
                    listed,
                    "{path}: {methods:?}"
                );
                assert!(methods.iter().any(|method| method == "private_key_jwt"));
            }
        }
    });
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test mtls_self_signed_test -- --ignored"]
fn spec_2128_6_the_other_endpoints_accept_the_same_proof() {
    rt().block_on(async {
        let app = mtls_app();
        let server = through_the_proxy(app);
        let certificate = TestCertificate::self_signed();
        let client = self_signed_client(&server, app, &certificate).await;
        let token = access_token(&server, app, &client, &certificate).await;
        let client_id = client.client_id.as_str();

        sqlx::query(
            "INSERT INTO redirect_uris (id, client_id, value, enabled) VALUES ($1,$2,$3,true)",
        )
        .bind(Uuid::new_v4())
        .bind(client.id)
        .bind(CALLBACK)
        .execute(&app.pool)
        .await
        .expect("insert redirect uri");

        let token_form = [("client_id", client_id), ("token", token.as_str())];
        let pushed_form = [
            ("client_id", client_id),
            ("response_type", "code"),
            ("redirect_uri", CALLBACK),
            ("scope", "openid"),
            ("state", "pushed-state"),
            ("code_challenge", PKCE_CHALLENGE),
            ("code_challenge_method", "S256"),
        ];
        let device_form = [("client_id", client_id)];
        let endpoints = [
            Endpoint {
                name: "introspection",
                path: app.oidc("token/introspect"),
                form: &token_form,
                accepted: 200,
            },
            Endpoint {
                name: "pushed authorization",
                path: app.oidc("ext/par/request"),
                form: &pushed_form,
                accepted: 201,
            },
            Endpoint {
                name: "device authorization",
                path: app.oidc("auth/device"),
                form: &device_form,
                accepted: 200,
            },
            Endpoint {
                name: "revocation",
                path: app.oidc("revoke"),
                form: &token_form,
                accepted: 200,
            },
        ];

        for endpoint in endpoints {
            let with_certificate = presenting(
                server.post(&endpoint.path).form(endpoint.form),
                &certificate,
            )
            .await;
            let without = server.post(&endpoint.path).form(endpoint.form).await;

            assert_eq!(
                with_certificate.status_code(),
                endpoint.accepted,
                "{} with the certificate: {}",
                endpoint.name,
                with_certificate.text()
            );
            assert!(
                without.status_code().is_client_error(),
                "{} without the certificate: {} {}",
                endpoint.name,
                without.status_code(),
                without.text()
            );
        }
    });
}
