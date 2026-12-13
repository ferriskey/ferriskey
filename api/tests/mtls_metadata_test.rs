mod common;

use common::{MTLS_PUBLIC_URL, app, mtls_app, rt};
use serde_json::Value;

const OPENID_CONFIGURATION: &str = "openid-configuration";
const AUTHORIZATION_SERVER: &str = "oauth-authorization-server";

fn metadata_paths(realm: &str) -> [(&'static str, String); 2] {
    [
        (
            OPENID_CONFIGURATION,
            format!("/realms/{realm}/.well-known/openid-configuration"),
        ),
        (
            AUTHORIZATION_SERVER,
            format!("/.well-known/oauth-authorization-server/realms/{realm}"),
        ),
    ]
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test mtls_metadata_test -- --ignored"]
fn spec_2127_1_metadata_has_no_mtls_aliases_by_default() {
    rt().block_on(async {
        let app = app();
        let server = app.server();

        for (document, path) in metadata_paths(&app.realm) {
            let metadata = server.get(&path).await.json::<Value>();

            assert!(
                metadata.get("mtls_endpoint_aliases").is_none(),
                "{document}: {metadata}"
            );
        }
    });
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test mtls_metadata_test -- --ignored"]
fn spec_2127_2_metadata_lists_the_mtls_endpoints_under_the_mtls_host() {
    rt().block_on(async {
        let app = mtls_app();
        let server = app.server();
        let mtls = format!(
            "{MTLS_PUBLIC_URL}/realms/{}/protocol/openid-connect",
            app.realm
        );

        for (document, path) in metadata_paths(&app.realm) {
            let metadata = server.get(&path).await.json::<Value>();
            let aliases = &metadata["mtls_endpoint_aliases"];

            let issuer = metadata["issuer"].as_str().expect("issuer");

            assert!(!issuer.starts_with(MTLS_PUBLIC_URL), "{document}: {issuer}");
            assert_eq!(
                metadata["token_endpoint"],
                format!("{issuer}/protocol/openid-connect/token"),
                "{document}"
            );
            assert_eq!(aliases["token_endpoint"], format!("{mtls}/token"));
            assert_eq!(aliases["revocation_endpoint"], format!("{mtls}/revoke"));
            assert_eq!(
                aliases["introspection_endpoint"],
                format!("{mtls}/token/introspect")
            );
            assert_eq!(
                aliases["device_authorization_endpoint"],
                format!("{mtls}/auth/device")
            );
            assert_eq!(
                aliases["pushed_authorization_request_endpoint"],
                format!("{mtls}/ext/par/request")
            );

            let userinfo = aliases.get("userinfo_endpoint");
            if document == OPENID_CONFIGURATION {
                assert_eq!(userinfo, Some(&Value::String(format!("{mtls}/userinfo"))));
            } else {
                assert_eq!(userinfo, None, "{metadata}");
            }
        }
    });
}
