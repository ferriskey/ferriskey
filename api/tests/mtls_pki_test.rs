mod common;

use axum_test::{TestResponse, TestServer};
use common::mtls::{
    TestAuthority, TestCertificate, client_credentials, client_named, create_client_response,
    issued_client, presenting, trust,
};
use common::{CALLBACK, TRUSTED_PROXY, TestApp, mtls_app, rt};
use rcgen::SanType;
use serde_json::{Value, json};
use uuid::Uuid;

const METHOD: &str = "tls_client_auth";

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

fn billing() -> String {
    format!("billing-{}", Uuid::new_v4().simple())
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test mtls_pki_test -- --ignored"]
fn spec_2129_1_a_certificate_of_a_realm_anchor_with_the_registered_subject_gets_a_token() {
    rt().block_on(async {
        let app = mtls_app();
        let server = through_the_proxy(app);
        let authority = TestAuthority::new("Example CA");
        trust(&server, app, &authority).await;

        let name = billing();
        let dns = format!("{name}.example.com");
        let uri = format!("spiffe://example.com/{name}");
        let email = format!("{name}@example.com");
        let mut params = client_named(&name);
        params.subject_alt_names = vec![
            SanType::DnsName(dns.clone().try_into().expect("dns")),
            SanType::URI(uri.clone().try_into().expect("uri")),
            SanType::IpAddress("10.9.8.7".parse().expect("ip")),
            SanType::Rfc822Name(email.clone().try_into().expect("email")),
        ];
        let certificate = authority.issue(params);

        for (kind, value) in [
            ("subject_dn", format!("CN={name},C=FR")),
            ("subject_dn", format!("cn={name}, c=fr")),
            ("san_dns", dns),
            ("san_uri", uri),
            ("san_ip", "10.9.8.7".to_string()),
            ("san_email", email),
        ] {
            let client = issued_client(&server, app, kind, &value).await;
            let response = token_request(&server, app, &client.client_id, &certificate).await;

            assert_eq!(
                response.status_code(),
                200,
                "{kind} {value}: {}",
                response.text()
            );
        }
    });
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test mtls_pki_test -- --ignored"]
fn spec_2129_2_an_anchor_of_another_realm_does_not_vouch_for_a_certificate() {
    rt().block_on(async {
        let app = mtls_app();
        let server = through_the_proxy(app);
        let elsewhere = TestAuthority::new("Elsewhere CA");
        let (_, other_realm_id) = app.create_realm().await;

        sqlx::query(
            "INSERT INTO realm_trust_anchors \
             (id, realm_id, name, certificate_der, thumbprint, subject, not_before, not_after) \
             VALUES ($1, $2, 'elsewhere', $3, $4, 'CN=Elsewhere CA,C=FR', NOW(), NOW() + INTERVAL '1 year')",
        )
        .bind(Uuid::new_v4())
        .bind(other_realm_id)
        .bind(&elsewhere.der)
        .bind(TestCertificate::thumbprint_of(&elsewhere.der))
        .execute(&app.pool)
        .await
        .expect("insert the anchor of the other realm");

        let name = billing();
        let certificate = elsewhere.issue(client_named(&name));
        let client = issued_client(&server, app, "subject_dn", &format!("CN={name},C=FR")).await;

        let response = token_request(&server, app, &client.client_id, &certificate).await;

        assert!(
            refused_as_invalid_client(&response),
            "{} {}",
            response.status_code(),
            response.text()
        );
    });
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test mtls_pki_test -- --ignored"]
fn spec_2129_3_an_expired_misnamed_or_unvouched_certificate_is_refused() {
    rt().block_on(async {
        let app = mtls_app();
        let server = through_the_proxy(app);
        let authority = TestAuthority::new("Example CA");
        let stranger = TestAuthority::new("Example CA");
        trust(&server, app, &authority).await;

        let name = billing();
        let client = issued_client(&server, app, "subject_dn", &format!("CN={name},C=FR")).await;

        let mut expired = client_named(&name);
        expired.not_before = rcgen::date_time_ymd(2000, 1, 1);
        expired.not_after = rcgen::date_time_ymd(2001, 1, 1);

        let valid = authority.issue(client_named(&name));
        let accepted = token_request(&server, app, &client.client_id, &valid).await;
        assert_eq!(accepted.status_code(), 200, "{}", accepted.text());

        for (case, certificate) in [
            ("expired", authority.issue(expired)),
            ("another subject", authority.issue(client_named("payroll"))),
            ("unknown issuer", stranger.issue(client_named(&name))),
            ("self-signed", TestCertificate::self_signed()),
        ] {
            let response = token_request(&server, app, &client.client_id, &certificate).await;

            assert!(
                refused_as_invalid_client(&response),
                "{case}: {} {}",
                response.status_code(),
                response.text()
            );
        }

        let without = client_credentials(&server, app, &client.client_id).await;
        assert!(refused_as_invalid_client(&without), "{}", without.text());
    });
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test mtls_pki_test -- --ignored"]
fn spec_2129_4_saving_the_method_needs_exactly_one_subject() {
    rt().block_on(async {
        let app = mtls_app();
        let server = app.server();

        let (_, without_subject) = create_client_response(
            &server,
            app,
            json!({ "token_endpoint_auth_method": METHOD }),
        )
        .await;
        let (_, unusable_subject) = create_client_response(
            &server,
            app,
            json!({
                "token_endpoint_auth_method": METHOD,
                "certificate_subject": { "kind": "subject_dn", "value": "billing" },
            }),
        )
        .await;
        let (_, subject_on_another_method) = create_client_response(
            &server,
            app,
            json!({
                "certificate_subject": { "kind": "san_dns", "value": "billing.example.com" },
            }),
        )
        .await;

        assert_eq!(
            without_subject.status_code(),
            400,
            "{}",
            without_subject.text()
        );
        assert!(
            unusable_subject.status_code().is_client_error(),
            "{}",
            unusable_subject.text()
        );
        assert_eq!(
            subject_on_another_method.status_code(),
            400,
            "{}",
            subject_on_another_method.text()
        );

        app.set_registration_toggles(true, false).await;
        let register = |subject: Value| {
            let mut body = json!({
                "redirect_uris": [CALLBACK],
                "token_endpoint_auth_method": METHOD,
            });
            body.as_object_mut()
                .expect("object")
                .extend(subject.as_object().expect("object").clone());
            server.post(&app.path("/clients/register")).json(&body)
        };

        let one = register(json!({ "tls_client_auth_san_dns": "Billing.Example.com" })).await;
        let two = register(json!({
            "tls_client_auth_san_dns": "billing.example.com",
            "tls_client_auth_subject_dn": "CN=billing",
        }))
        .await;
        let none = register(json!({})).await;

        assert_eq!(one.status_code(), 201, "{}", one.text());
        assert_eq!(
            one.json::<Value>()["tls_client_auth_san_dns"],
            "billing.example.com"
        );
        for refused in [two, none] {
            assert_eq!(refused.status_code(), 400, "{}", refused.text());
            assert_eq!(refused.json::<Value>()["error"], "invalid_client_metadata");
        }
    });
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test mtls_pki_test -- --ignored"]
fn a_client_reads_back_and_changes_its_subject() {
    rt().block_on(async {
        let app = mtls_app();
        let server = app.server();
        let client = issued_client(&server, app, "subject_dn", " cn = billing , C=FR ").await;
        let token = app.admin_token(&server).await;
        let path = app.path(&format!("/clients/{}", client.id));
        let read = || async {
            server
                .get(&path)
                .add_header("Authorization", format!("Bearer {token}"))
                .await
                .json::<Value>()
        };

        let stored = read().await;
        assert_eq!(
            stored["data"]["certificate_subject"],
            json!({ "kind": "subject_dn", "value": "CN=billing,C=FR" }),
            "{stored}"
        );

        let updated = server
            .patch(&path)
            .add_header("Authorization", format!("Bearer {token}"))
            .json(&json!({
                "certificate_subject": { "kind": "san_ip", "value": "10.0.0.1" },
            }))
            .await;
        assert_eq!(updated.status_code(), 200, "{}", updated.text());
        assert_eq!(
            read().await["data"]["certificate_subject"],
            json!({ "kind": "san_ip", "value": "10.0.0.1" })
        );

        let cleared = server
            .patch(&path)
            .add_header("Authorization", format!("Bearer {token}"))
            .json(&json!({ "certificate_subject": null }))
            .await;
        assert_eq!(cleared.status_code(), 400, "{}", cleared.text());
    });
}
