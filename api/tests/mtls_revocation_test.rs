mod common;

use axum_test::{TestResponse, TestServer};
use common::mtls::{
    RevocationSource, TestAuthority, TestCertificate, client_credentials, client_numbered,
    issued_client, presenting, trust_asking, trust_checking,
};
use common::{TRUSTED_PROXY, TestApp, mtls_app, rt};
use serde_json::{Value, json};
use uuid::Uuid;

const REVOKED: u64 = 0x2001;
const VALID: u64 = 0x2002;
const CRL_BYTES_LIMIT: usize = 5 * 1024 * 1024;
const CRL_ENTRY_BYTES: usize = 27;

struct Holder {
    client_id: String,
    certificate: TestCertificate,
}

fn through_the_proxy(app: &TestApp) -> TestServer {
    app.server_reached_from(TRUSTED_PROXY)
}

async fn holder(
    server: &TestServer,
    app: &TestApp,
    authority: &TestAuthority,
    serial: u64,
) -> Holder {
    let name = format!("holder-{}", Uuid::new_v4().simple());
    let client = issued_client(server, app, "subject_dn", &format!("CN={name},C=FR")).await;

    Holder {
        client_id: client.client_id,
        certificate: authority.issue(client_numbered(&name, serial)),
    }
}

async fn token_request(server: &TestServer, app: &TestApp, holder: &Holder) -> TestResponse {
    presenting(
        client_credentials(server, app, &holder.client_id),
        &holder.certificate,
    )
    .await
}

fn refused_as_invalid_client(response: &TestResponse) -> bool {
    response.status_code() == 401
        && serde_json::from_str::<Value>(&response.text())
            .is_ok_and(|body| body["error"] == "invalid_client")
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test mtls_revocation_test -- --ignored"]
fn spec_2130_1_a_certificate_listed_in_the_crl_of_its_anchor_is_refused() {
    rt().block_on(async {
        let app = mtls_app();
        let server = through_the_proxy(app);
        let authority = TestAuthority::new("Revoking CA");
        let crls = RevocationSource::publishing(authority.crl(&[REVOKED])).await;
        trust_checking(&server, app, &authority, Some(&crls.url)).await;

        let revoked = holder(&server, app, &authority, REVOKED).await;
        let valid = holder(&server, app, &authority, VALID).await;

        let refused = token_request(&server, app, &revoked).await;
        let accepted = token_request(&server, app, &valid).await;

        assert!(
            refused_as_invalid_client(&refused),
            "{} {}",
            refused.status_code(),
            refused.text()
        );
        assert_eq!(accepted.status_code(), 200, "{}", accepted.text());
    });
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test mtls_revocation_test -- --ignored"]
fn spec_2130_2_a_certificate_an_ocsp_responder_reports_revoked_is_refused() {
    rt().block_on(async {
        let app = mtls_app();
        let server = through_the_proxy(app);
        let authority = TestAuthority::new("Answering CA");
        let revoked = holder(&server, app, &authority, REVOKED).await;
        let valid = holder(&server, app, &authority, VALID).await;
        let responder = RevocationSource::reporting_revoked(&authority, &revoked.certificate).await;
        trust_asking(&server, app, &authority, &responder.url).await;

        let refused = token_request(&server, app, &revoked).await;
        let accepted = token_request(&server, app, &valid).await;

        assert!(
            refused_as_invalid_client(&refused),
            "{} {}",
            refused.status_code(),
            refused.text()
        );
        assert_eq!(accepted.status_code(), 200, "{}", accepted.text());
    });
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test mtls_revocation_test -- --ignored"]
fn spec_2130_3_an_unreadable_status_refuses_unless_the_anchor_accepts_it() {
    rt().block_on(async {
        let app = mtls_app();
        let server = through_the_proxy(app);
        let authority = TestAuthority::new("Silent CA");
        let unavailable = RevocationSource::unavailable().await;
        let crl_url = &unavailable.url;
        let anchor = trust_checking(&server, app, &authority, Some(crl_url)).await;
        let holder = holder(&server, app, &authority, VALID).await;

        let refused = token_request(&server, app, &holder).await;
        assert!(
            refused_as_invalid_client(&refused),
            "{} {}",
            refused.status_code(),
            refused.text()
        );

        let token = app.admin_token(&server).await;
        let updated = server
            .put(&app.path(&format!("/trust-anchors/{anchor}")))
            .add_header("Authorization", format!("Bearer {token}"))
            .json(&json!({
                "name": format!("lenient-{}", Uuid::new_v4().simple()),
                "crl_url": crl_url,
                "accept_unknown_revocation_status": true,
            }))
            .await;
        assert_eq!(updated.status_code(), 200, "{}", updated.text());

        let accepted = token_request(&server, app, &holder).await;
        assert_eq!(accepted.status_code(), 200, "{}", accepted.text());
    });
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test mtls_revocation_test -- --ignored"]
fn spec_2130_4_an_oversized_crl_or_a_forbidden_address_is_not_read() {
    rt().block_on(async {
        let app = mtls_app();
        let server = through_the_proxy(app);

        let oversized = TestAuthority::new("Oversized CA");
        let above_the_limit = oversized.crl_revoking_others(CRL_BYTES_LIMIT / CRL_ENTRY_BYTES + 1);
        assert!(
            (CRL_BYTES_LIMIT + 1..CRL_BYTES_LIMIT + 1024).contains(&above_the_limit.len()),
            "{}",
            above_the_limit.len()
        );
        let crls = RevocationSource::publishing(above_the_limit).await;
        trust_checking(&server, app, &oversized, Some(&crls.url)).await;
        let behind_an_oversized_crl = holder(&server, app, &oversized, VALID).await;

        let sized = TestAuthority::new("Sized CA");
        let within_the_limit = RevocationSource::publishing(
            sized.crl_revoking_others(CRL_BYTES_LIMIT / CRL_ENTRY_BYTES / 2),
        )
        .await;
        trust_checking(&server, app, &sized, Some(&within_the_limit.url)).await;
        let behind_a_large_crl = holder(&server, app, &sized, VALID).await;

        let metadata = TestAuthority::new("Metadata CA");
        trust_checking(
            &server,
            app,
            &metadata,
            Some("http://169.254.169.254/ca.crl"),
        )
        .await;
        let behind_a_forbidden_address = holder(&server, app, &metadata, VALID).await;

        for (case, holder) in [
            ("oversized crl", &behind_an_oversized_crl),
            ("forbidden address", &behind_a_forbidden_address),
        ] {
            let response = token_request(&server, app, holder).await;

            assert!(
                refused_as_invalid_client(&response),
                "{case}: {} {}",
                response.status_code(),
                response.text()
            );
        }

        let accepted = token_request(&server, app, &behind_a_large_crl).await;
        assert_eq!(accepted.status_code(), 200, "{}", accepted.text());
    });
}
