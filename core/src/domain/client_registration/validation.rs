use std::collections::HashSet;

use url::{Host, Url};

use crate::domain::client::entities::auth_method::{
    ClientAuthSettings, InvalidClientAuth, TokenEndpointAuthMethod,
};
use crate::domain::client_registration::entities::{
    ClientRegistrationRequest, DEFAULT_CLIENT_NAME, GRANT_AUTHORIZATION_CODE, GRANT_REFRESH_TOKEN,
    MAX_CLIENT_NAME_CHARS, MAX_REDIRECT_URI_BYTES, MAX_REDIRECT_URIS, RESPONSE_TYPE_CODE,
    RegistrationError, ValidatedRegistration,
};
use crate::domain::client_registration::provision::STANDARD_SCOPES;

pub fn validate_redirect_uri(raw: &str) -> Result<(), RegistrationError> {
    if raw.len() > MAX_REDIRECT_URI_BYTES {
        return Err(RegistrationError::InvalidRedirectUri(
            "redirect uri too long",
        ));
    }

    let url = Url::parse(raw)
        .map_err(|_| RegistrationError::InvalidRedirectUri("redirect uri is not a valid url"))?;

    if url.fragment().is_some() || !url.username().is_empty() || url.password().is_some() {
        return Err(RegistrationError::InvalidRedirectUri(
            "redirect uri must not carry a fragment or credentials",
        ));
    }

    match (url.scheme(), url.host()) {
        ("https", Some(_)) => Ok(()),
        ("http", Some(host)) if is_loopback_host(&host) => Ok(()),
        _ => Err(RegistrationError::InvalidRedirectUri(
            "redirect uri must be https, or http on a loopback host",
        )),
    }
}

fn is_loopback_host(host: &Host<&str>) -> bool {
    match host {
        Host::Domain(domain) => domain.eq_ignore_ascii_case("localhost"),
        Host::Ipv4(ip) => ip.is_loopback(),
        Host::Ipv6(ip) => ip.is_loopback(),
    }
}

pub fn validate_registration(
    request: ClientRegistrationRequest,
    registrable_scopes: &HashSet<String>,
) -> Result<ValidatedRegistration, RegistrationError> {
    if request.supplied_id {
        return Err(RegistrationError::InvalidClientMetadata(
            "id cannot be supplied during dynamic client registration",
        ));
    }

    if request.supplied_service_account_user_id {
        return Err(RegistrationError::InvalidClientMetadata(
            "service_account_user_id cannot be supplied during dynamic client registration",
        ));
    }

    if request.supplied_secret || request.supplied_client_secret {
        return Err(RegistrationError::InvalidClientMetadata(
            "client secret cannot be supplied during dynamic client registration",
        ));
    }

    if request.redirect_uris.is_empty() || request.redirect_uris.len() > MAX_REDIRECT_URIS {
        return Err(RegistrationError::InvalidRedirectUri(
            "redirect_uris must hold between 1 and 10 uris",
        ));
    }

    for uri in &request.redirect_uris {
        validate_redirect_uri(uri)?;
    }

    let method = match request.token_endpoint_auth_method.as_deref() {
        None => TokenEndpointAuthMethod::ClientSecretBasic,
        Some(raw) => raw.parse().map_err(|_| {
            RegistrationError::InvalidClientMetadata("unsupported token_endpoint_auth_method")
        })?,
    };
    let public_client = method.is_public();
    let auth = ClientAuthSettings {
        method,
        jwks: request.jwks,
        jwks_uri: request.jwks_uri,
        certificate_subject: request.tls_client_auth.certificate_subject()?,
    };
    auth.validate(public_client)
        .map_err(|error| RegistrationError::InvalidClientMetadata(describe(error)))?;

    let grant_types = request
        .grant_types
        .unwrap_or_else(|| vec![GRANT_AUTHORIZATION_CODE.to_string()]);

    if !grant_types
        .iter()
        .all(|grant| [GRANT_AUTHORIZATION_CODE, GRANT_REFRESH_TOKEN].contains(&grant.as_str()))
        || !grant_types
            .iter()
            .any(|grant| grant == GRANT_AUTHORIZATION_CODE)
    {
        return Err(RegistrationError::InvalidClientMetadata(
            "grant_types must include authorization_code and may only add refresh_token",
        ));
    }

    let response_types = request
        .response_types
        .unwrap_or_else(|| vec![RESPONSE_TYPE_CODE.to_string()]);

    if response_types.is_empty() || !response_types.iter().all(|kind| kind == RESPONSE_TYPE_CODE) {
        return Err(RegistrationError::InvalidClientMetadata(
            "response_types may only be code",
        ));
    }

    let scopes = match request.scope.as_deref() {
        None => None,
        Some(raw) => {
            let requested: Vec<String> = raw.split_whitespace().map(str::to_string).collect();
            if !requested
                .iter()
                .all(|scope| registrable_scopes.contains(scope))
            {
                return Err(RegistrationError::InvalidClientMetadata(
                    "scope is not available for dynamic clients in this realm",
                ));
            }
            Some(requested)
        }
    };

    let client_name = match request.client_name.as_deref().map(str::trim) {
        Some(name) if name.chars().count() > MAX_CLIENT_NAME_CHARS => {
            return Err(RegistrationError::InvalidClientMetadata(
                "client_name is too long",
            ));
        }
        Some(name) if !name.is_empty() => name.to_string(),
        _ => DEFAULT_CLIENT_NAME.to_string(),
    };

    Ok(ValidatedRegistration {
        client_name,
        redirect_uris: request.redirect_uris,
        public_client,
        auth,
        grant_types,
        response_types,
        scopes,
        certificate_bound_access_tokens: request
            .tls_client_certificate_bound_access_tokens
            .unwrap_or(false),
    })
}

fn describe(error: InvalidClientAuth) -> &'static str {
    match error {
        InvalidClientAuth::MethodMismatch => "unsupported token_endpoint_auth_method",
        InvalidClientAuth::BothKeySources => "jwks and jwks_uri cannot both be set",
        InvalidClientAuth::MissingKeys => "this authentication method needs jwks or jwks_uri",
        InvalidClientAuth::MalformedKeySet(_) => "jwks is not a valid JWK set",
        InvalidClientAuth::SecretKeyMaterial => "jwks must only hold public keys",
        InvalidClientAuth::InvalidJwksUri => "jwks_uri is not a valid url",
        InvalidClientAuth::MissingCertificateSubject => {
            "tls_client_auth needs one tls_client_auth subject"
        }
        InvalidClientAuth::UnexpectedCertificateSubject => {
            "only tls_client_auth takes a tls_client_auth subject"
        }
    }
}

pub fn effective_scope(requested: &[String]) -> String {
    let mut granted: Vec<&str> = STANDARD_SCOPES.to_vec();
    for scope in requested {
        if !granted.contains(&scope.as_str()) {
            granted.push(scope);
        }
    }
    granted.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::client::entities::auth_method::ClientJwks;

    fn scopes() -> HashSet<String> {
        STANDARD_SCOPES.iter().map(|s| s.to_string()).collect()
    }

    fn request() -> ClientRegistrationRequest {
        ClientRegistrationRequest {
            redirect_uris: vec!["https://app.example/callback".to_string()],
            client_name: Some("App".to_string()),
            token_endpoint_auth_method: Some("none".to_string()),
            ..Default::default()
        }
    }

    #[test]
    fn https_and_loopback_http_redirect_uris_are_accepted() {
        for uri in [
            "https://app.example/cb",
            "http://localhost:8080/cb",
            "http://127.0.0.1/cb",
            "http://[::1]:9000/cb",
        ] {
            assert!(validate_redirect_uri(uri).is_ok(), "{uri}");
        }
    }

    #[test]
    fn other_redirect_uris_are_refused() {
        for uri in [
            "http://app.example/cb",
            "http://localhost.evil.example/cb",
            "ftp://app.example/cb",
            "myapp://callback",
            "javascript:alert(1)",
            "^.*$",
            "https://app.example/cb#frag",
            "https://user:pw@app.example/cb",
            "not a url",
        ] {
            assert!(
                matches!(
                    validate_redirect_uri(uri),
                    Err(RegistrationError::InvalidRedirectUri(_))
                ),
                "{uri}"
            );
        }
    }

    #[test]
    fn a_public_registration_is_accepted() {
        let validated = validate_registration(request(), &scopes()).expect("valid");

        assert!(validated.public_client);
        assert_eq!(validated.grant_types, vec!["authorization_code"]);
        assert_eq!(validated.response_types, vec!["code"]);
        assert_eq!(validated.client_name, "App");
    }

    #[test]
    fn the_default_auth_method_is_a_confidential_one() {
        let mut req = request();
        req.token_endpoint_auth_method = None;

        let validated = validate_registration(req, &scopes()).expect("valid");

        assert!(!validated.public_client);
        assert_eq!(
            validated.auth.method,
            TokenEndpointAuthMethod::ClientSecretBasic
        );
    }

    #[test]
    fn redirect_uris_are_required() {
        let mut req = request();
        req.redirect_uris.clear();

        assert!(matches!(
            validate_registration(req, &scopes()),
            Err(RegistrationError::InvalidRedirectUri(_))
        ));
    }

    #[test]
    fn unsupported_metadata_is_refused() {
        let cases: Vec<fn(&mut ClientRegistrationRequest)> = vec![
            |r| r.token_endpoint_auth_method = Some("tls_client_auth".to_string()),
            |r| r.token_endpoint_auth_method = Some("private_key_jwt".to_string()),
            |r| {
                r.token_endpoint_auth_method = Some("private_key_jwt".to_string());
                r.jwks_uri = Some("https://app.example/jwks.json".to_string());
                r.jwks = Some(ClientJwks(
                    serde_json::json!({ "keys": [{ "kty": "RSA", "n": "a", "e": "AQAB" }] }),
                ));
            },
            |r| {
                r.token_endpoint_auth_method = Some("private_key_jwt".to_string());
                r.jwks = Some(ClientJwks(
                    serde_json::json!({ "keys": [{ "kty": "oct", "k": "c2VjcmV0" }] }),
                ));
            },
            |r| r.grant_types = Some(vec!["password".to_string()]),
            |r| r.grant_types = Some(vec!["refresh_token".to_string()]),
            |r| r.grant_types = Some(vec!["client_credentials".to_string()]),
            |r| r.response_types = Some(vec!["token".to_string()]),
            |r| r.response_types = Some(vec![]),
            |r| r.scope = Some("openid admin".to_string()),
            |r| r.client_name = Some("x".repeat(129)),
        ];

        for mutate in cases {
            let mut req = request();
            mutate(&mut req);
            assert!(matches!(
                validate_registration(req, &scopes()),
                Err(RegistrationError::InvalidClientMetadata(_))
            ));
        }
    }

    #[test]
    fn a_private_key_jwt_client_registers_with_its_keys() {
        let mut req = request();
        req.token_endpoint_auth_method = Some("private_key_jwt".to_string());
        req.jwks_uri = Some("https://app.example/jwks.json".to_string());

        let validated = validate_registration(req, &scopes()).expect("valid");

        assert_eq!(
            validated.auth.method,
            TokenEndpointAuthMethod::PrivateKeyJwt
        );
        assert!(!validated.public_client);
        assert_eq!(
            validated.auth.jwks_uri.as_deref(),
            Some("https://app.example/jwks.json")
        );
    }

    #[test]
    fn client_secret_jwt_is_a_confidential_method() {
        let mut req = request();
        req.token_endpoint_auth_method = Some("client_secret_jwt".to_string());

        let validated = validate_registration(req, &scopes()).expect("valid");

        assert!(!validated.public_client);
        assert!(validated.auth.method.needs_secret());
    }

    #[test]
    fn refresh_token_may_accompany_authorization_code() {
        let mut req = request();
        req.grant_types = Some(vec![
            "authorization_code".to_string(),
            "refresh_token".to_string(),
        ]);

        assert!(validate_registration(req, &scopes()).is_ok());
    }

    #[test]
    fn a_missing_name_gets_a_default() {
        let mut req = request();
        req.client_name = None;

        let validated = validate_registration(req, &scopes()).expect("valid");

        assert_eq!(validated.client_name, DEFAULT_CLIENT_NAME);
    }

    #[test]
    fn the_effective_scope_always_lists_the_standard_scopes_once() {
        assert_eq!(
            effective_scope(&["openid".to_string(), "extra".to_string()]),
            "openid profile email roles extra"
        );
    }

    #[test]
    fn admin_only_id_and_secret_fields_are_refused_in_dynamic_registration() {
        let payloads = [
            serde_json::json!({
                "redirect_uris": ["https://app.example/callback"],
                "id": "01950000-0000-7000-8000-000000000001"
            }),
            serde_json::json!({
                "redirect_uris": ["https://app.example/callback"],
                "id": null
            }),
            serde_json::json!({
                "redirect_uris": ["https://app.example/callback"],
                "service_account_user_id": "01950000-0000-7000-8000-000000000002"
            }),
            serde_json::json!({
                "redirect_uris": ["https://app.example/callback"],
                "secret": "a-supplied-secret-with-at-least-32-chars"
            }),
            serde_json::json!({
                "redirect_uris": ["https://app.example/callback"],
                "client_secret": "a-supplied-secret-with-at-least-32-chars"
            }),
        ];

        for payload in payloads {
            let req: ClientRegistrationRequest =
                serde_json::from_value(payload.clone()).expect("deserializes");
            assert!(
                matches!(
                    validate_registration(req, &scopes()),
                    Err(RegistrationError::InvalidClientMetadata(_))
                ),
                "expected refusal for payload {payload}"
            );
        }
    }

    #[test]
    fn openapi_schema_hides_refused_admin_only_fields() {
        use utoipa::PartialSchema;

        fn collect_property_names(value: &serde_json::Value, out: &mut HashSet<String>) {
            if let Some(obj) = value.as_object() {
                if let Some(props) = obj.get("properties").and_then(|v| v.as_object()) {
                    out.extend(props.keys().cloned());
                }
                for child in obj.values() {
                    collect_property_names(child, out);
                }
            } else if let Some(arr) = value.as_array() {
                for item in arr {
                    collect_property_names(item, out);
                }
            }
        }

        let schema = serde_json::to_value(ClientRegistrationRequest::schema())
            .expect("schema serializes to json");
        let mut properties = HashSet::new();
        collect_property_names(&schema, &mut properties);
        assert!(
            properties.contains("redirect_uris"),
            "expected redirect_uris in schema: {schema}"
        );

        for hidden in [
            "id",
            "supplied_id",
            "service_account_user_id",
            "supplied_service_account_user_id",
            "secret",
            "supplied_secret",
            "client_secret",
            "supplied_client_secret",
        ] {
            assert!(
                !properties.contains(hidden),
                "dynamic registration OpenAPI schema should not expose {hidden}: {schema}"
            );
        }
    }
}
