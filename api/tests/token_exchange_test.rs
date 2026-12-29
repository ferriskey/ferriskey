//! The RFC 8693 exchange against a real database: tokens are signed with the
//! realm key, persisted, and verified again. The service-level tests check the
//! exchange rules with typed errors; the `token_endpoint_*` tests check the
//! wire format of `POST .../protocol/openid-connect/token` (#1054).

#[cfg(test)]
mod tests {
    use ferriskey_core::domain::common::PasswordHashingCost;
    use std::{env, sync::Arc};

    use axum::{Router, http::HeaderValue};
    use axum_test::TestServer;
    use base64::{
        Engine,
        engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
    };
    use ferriskey_api::{
        application::http::server::{app_state::AppState, http_server::router},
        args::Args,
    };
    use ferriskey_core::{
        application::{create_service, services::ApplicationService},
        domain::{
            authentication::token_exchange::{
                TokenExchangeError, TokenExchangeInput, TokenExchangeOutput,
            },
            common::{
                DatabaseConfig, FerriskeyConfig, entities::StartupConfig, ports::CoreService,
            },
        },
    };
    use serde_json::{Value, json};
    use sqlx::Executor;
    use uuid::Uuid;

    const WEBAPP_URL: &str = "http://localhost:5555";
    const MASTER_REALM: &str = "master";
    const SEEDED_CLIENT_ID: &str = "ferriskey-admin";
    const MASTER_ADMIN_USERNAME: &str = "admin";
    const MASTER_ADMIN_PASSWORD: &str = "admin";
    const REALM: &str = "exchange";
    const USERNAME: &str = "alice";
    const PASSWORD: &str = "Exchange-Passw0rd!";
    const ACCESS_TOKEN_URN: &str = "urn:ietf:params:oauth:token-type:access_token";
    const REFRESH_TOKEN_URN: &str = "urn:ietf:params:oauth:token-type:refresh_token";

    fn env_or(key: &str, default: &str) -> String {
        env::var(key).unwrap_or_else(|_| default.to_string())
    }

    fn env_u16_or(key: &str, default: u16) -> u16 {
        env::var(key)
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(default)
    }

    struct SharedContext {
        app: std::sync::Mutex<Router>,
        opaque_app: std::sync::Mutex<Router>,
        service: ApplicationService,
        pool: sqlx::PgPool,
    }

    static RUNTIME: std::sync::OnceLock<tokio::runtime::Runtime> = std::sync::OnceLock::new();
    static CTX: std::sync::OnceLock<SharedContext> = std::sync::OnceLock::new();

    fn rt() -> &'static tokio::runtime::Runtime {
        RUNTIME.get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .expect("build shared runtime")
        })
    }

    fn shared_ctx() -> &'static SharedContext {
        CTX.get_or_init(|| match tokio::runtime::Handle::try_current() {
            Ok(handle) => tokio::task::block_in_place(|| handle.block_on(init_shared_ctx())),
            Err(_) => rt().block_on(init_shared_ctx()),
        })
    }

    async fn init_shared_ctx() -> SharedContext {
        let db_host = env_or("DATABASE_HOST", "localhost");
        let db_port = env_u16_or("DATABASE_PORT", 5432);
        let db_name = env_or("DATABASE_NAME", "ferriskey");
        let db_user = env_or("DATABASE_USER", "ferriskey");
        let db_password = env_or("DATABASE_PASSWORD", "ferriskey");

        let schema = format!("token_exchange_test_{}", Uuid::new_v4().simple());

        let admin_url = format!(
            "postgres://{}:{}@{}:{}/{}",
            db_user, db_password, db_host, db_port, db_name
        );
        let admin_pool = sqlx::PgPool::connect(&admin_url)
            .await
            .expect("connect admin pool");
        admin_pool
            .execute(sqlx::query(sqlx::AssertSqlSafe(format!(
                "CREATE SCHEMA IF NOT EXISTS \"{}\"",
                schema
            ))))
            .await
            .expect("create schema");

        let schema_url = format!(
            "postgres://{}:{}@{}:{}/{}?options=-c search_path={}",
            db_user,
            db_password,
            db_host,
            db_port,
            db_name,
            urlencoding::encode(&schema)
        );
        let pool = sqlx::PgPool::connect(&schema_url)
            .await
            .expect("connect schema pool");
        sqlx::migrate!("../core/migrations")
            .run(&pool)
            .await
            .expect("run migrations");

        let db_config = DatabaseConfig {
            host: db_host,
            port: db_port,
            username: db_user,
            password: db_password,
            name: db_name,
            schema: schema.clone(),
            max_connections: 100,
            min_connections: 5,
            statement_timeout: None,
        };

        let service = create_service(FerriskeyConfig {
            webhook_allow_private_endpoints: false,
            client_metadata_allow_private_endpoints: false,
            revocation_allow_private_endpoints: false,
            config_cache_ttl_seconds: 0,
            password_hashing: PasswordHashingCost::default(),
            refresh_token_format: Default::default(),
            refresh_token_commit: Default::default(),
            webapp_url: WEBAPP_URL.to_string(),
            database: db_config.clone(),
        })
        .await
        .expect("create service");

        service
            .initialize_application(StartupConfig {
                webapp_url: WEBAPP_URL.to_string(),
                master_realm_name: MASTER_REALM.to_string(),
                admin_username: MASTER_ADMIN_USERNAME.to_string(),
                admin_password: MASTER_ADMIN_PASSWORD.to_string(),
                admin_email: "admin@test.local".to_string(),
                default_client_id: SEEDED_CLIENT_ID.to_string(),
            })
            .await
            .expect("initialize application");

        let opaque_service = create_service(FerriskeyConfig {
            webhook_allow_private_endpoints: false,
            client_metadata_allow_private_endpoints: false,
            revocation_allow_private_endpoints: false,
            config_cache_ttl_seconds: 0,
            password_hashing: PasswordHashingCost::default(),
            refresh_token_format: ferriskey_core::domain::common::RefreshTokenFormat::Opaque,
            refresh_token_commit: Default::default(),
            webapp_url: WEBAPP_URL.to_string(),
            database: db_config,
        })
        .await
        .expect("create opaque service");

        let state = AppState::new(Arc::new(Args::default()), service.clone());
        let app = router(state).expect("build router");
        let opaque_state = AppState::new(Arc::new(Args::default()), opaque_service);
        let opaque_app = router(opaque_state).expect("build opaque router");

        let ctx = SharedContext {
            app: std::sync::Mutex::new(app),
            opaque_app: std::sync::Mutex::new(opaque_app),
            service,
            pool,
        };

        seed(&ctx).await;

        ctx
    }

    async fn seed(ctx: &SharedContext) {
        let app = ctx.app.lock().expect("router mutex poisoned").clone();
        let server = TestServer::new(app).expect("create test server");
        let master = password_token(
            &server,
            MASTER_REALM,
            "admin-cli",
            None,
            MASTER_ADMIN_USERNAME,
            MASTER_ADMIN_PASSWORD,
        )
        .await;

        let response = server
            .post("/realms")
            .add_header("Authorization", auth_header(&master))
            .json(&json!({ "name": REALM, "display_name": REALM }))
            .await;
        assert_eq!(response.status_code(), 201, "{}", response.text());

        let response = server
            .post(&format!("/realms/{REALM}/users"))
            .add_header("Authorization", auth_header(&master))
            .json(&json!({
                "username": USERNAME,
                "firstname": USERNAME,
                "lastname": "Exchange",
                "email": format!("{USERNAME}@exchange.local"),
                "email_verified": true,
            }))
            .await;
        assert_eq!(response.status_code(), 200, "{}", response.text());
        let user_id = response.json::<Value>()["data"]["id"]
            .as_str()
            .expect("user id")
            .to_string();

        let response = server
            .put(&format!("/realms/{REALM}/users/{user_id}/reset-password"))
            .add_header("Authorization", auth_header(&master))
            .json(&json!({
                "value": PASSWORD,
                "temporary": false,
                "credential_type": "password",
            }))
            .await;
        assert_eq!(response.status_code(), 200, "{}", response.text());
    }

    fn make_server() -> TestServer {
        let app = shared_ctx()
            .app
            .lock()
            .expect("router mutex poisoned")
            .clone();
        TestServer::new(app).expect("create test server")
    }

    fn make_opaque_server() -> TestServer {
        let app = shared_ctx()
            .opaque_app
            .lock()
            .expect("opaque router mutex poisoned")
            .clone();
        TestServer::new(app).expect("create opaque test server")
    }

    fn auth_header(token: &str) -> HeaderValue {
        format!("Bearer {}", token)
            .parse()
            .expect("bearer header is valid ASCII")
    }

    async fn password_token(
        server: &TestServer,
        realm: &str,
        client_id: &str,
        client_secret: Option<&str>,
        username: &str,
        password: &str,
    ) -> String {
        let mut form = vec![
            ("grant_type", "password"),
            ("client_id", client_id),
            ("username", username),
            ("password", password),
            ("scope", "openid profile email"),
        ];
        if let Some(secret) = client_secret {
            form.push(("client_secret", secret));
        }

        let response = server
            .post(&format!("/realms/{realm}/protocol/openid-connect/token"))
            .form(&form)
            .await;
        assert_eq!(
            response.status_code(),
            200,
            "token request for {username}@{realm} failed: {}",
            response.text()
        );
        response.json::<Value>()["access_token"]
            .as_str()
            .expect("access_token in response")
            .to_string()
    }

    async fn master_token(server: &TestServer) -> String {
        password_token(
            server,
            MASTER_REALM,
            "admin-cli",
            None,
            MASTER_ADMIN_USERNAME,
            MASTER_ADMIN_PASSWORD,
        )
        .await
    }

    struct TestClient {
        uuid: String,
        client_id: String,
        secret: String,
    }

    async fn create_client(server: &TestServer, prefix: &str, token_exchange: bool) -> TestClient {
        create_client_with(server, prefix, token_exchange, false).await
    }

    async fn create_client_with(
        server: &TestServer,
        prefix: &str,
        token_exchange: bool,
        service_account: bool,
    ) -> TestClient {
        let master = master_token(server).await;
        let client_id = format!("{prefix}-{}", Uuid::new_v4().simple());

        let response = server
            .post(&format!("/realms/{REALM}/clients"))
            .add_header("Authorization", auth_header(&master))
            .json(&json!({
                "client_id": client_id,
                "name": prefix,
                "client_type": "confidential",
                "protocol": "openid-connect",
                "public_client": false,
                "service_account_enabled": service_account,
                "direct_access_grants_enabled": true,
                "enabled": true,
                "oauth_device_code_grant_enabled": false,
                "token_exchange_enabled": token_exchange,
            }))
            .await;
        assert_eq!(response.status_code(), 201, "{}", response.text());
        let body: Value = response.json();

        TestClient {
            uuid: body["id"].as_str().expect("client id").to_string(),
            client_id,
            secret: body["client_secret"]
                .as_str()
                .expect("creation hands back the plaintext secret")
                .to_string(),
        }
    }

    /// Creates a policy letting `client` target `audience`, and returns its id.
    async fn create_policy(
        server: &TestServer,
        client: &TestClient,
        audience: &TestClient,
        allowed_scopes: &[&str],
        allow_impersonation: bool,
        allow_delegation: bool,
    ) -> String {
        let master = master_token(server).await;
        let response = server
            .post(&format!(
                "/realms/{REALM}/clients/{}/token-exchange-policies",
                client.uuid
            ))
            .add_header("Authorization", auth_header(&master))
            .json(&json!({
                "target_audience": audience.client_id,
                "allowed_scopes": allowed_scopes,
                "allow_impersonation": allow_impersonation,
                "allow_delegation": allow_delegation,
            }))
            .await;
        assert_eq!(response.status_code(), 201, "{}", response.text());
        response.json::<Value>()["id"]
            .as_str()
            .expect("policy id")
            .to_string()
    }

    async fn subject_token_for(server: &TestServer, client: &TestClient) -> String {
        password_token(
            server,
            REALM,
            &client.client_id,
            Some(&client.secret),
            USERNAME,
            PASSWORD,
        )
        .await
    }

    async fn exchange(
        client: &TestClient,
        subject_token: &str,
        scope: Option<&str>,
        audience: Option<&str>,
    ) -> Result<TokenExchangeOutput, TokenExchangeError> {
        shared_ctx()
            .service
            .exchange_subject_token(
                REALM.to_string(),
                client.client_id.clone(),
                ferriskey_core::domain::authentication::client_authentication::ClientCredential::secret(
                    client.secret.clone(),
                ),
                None,
                TokenExchangeInput {
                    subject_token: subject_token.to_string(),
                    subject_token_type: ACCESS_TOKEN_URN.to_string(),
                    requested_token_type: None,
                    audience: audience.map(str::to_string),
                    resource: None,
                    scope: scope.map(str::to_string),
                    actor_token: None,
                    actor_token_type: None,
                    ip_address: None,
                    user_agent: None,
                },
            )
            .await
    }

    fn claims(token: &str) -> Value {
        let payload = token.split('.').nth(1).expect("a JWT has a payload");
        let bytes = URL_SAFE_NO_PAD
            .decode(payload)
            .expect("the payload is base64url");
        serde_json::from_slice(&bytes).expect("the payload is JSON")
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test token_exchange_test -- --ignored"]
    fn a_client_narrows_its_own_token_and_the_result_verifies() {
        rt().block_on(async {
            let server = make_server();
            let gateway = create_client(&server, "gateway", true).await;
            let subject_token = subject_token_for(&server, &gateway).await;
            let subject = claims(&subject_token);

            let output = exchange(&gateway, &subject_token, Some("profile"), None)
                .await
                .expect("a client may narrow its own token");
            assert_eq!(output.scope.as_deref(), Some("profile"));

            let issued = claims(&output.access_token);
            assert_eq!(issued["sub"], subject["sub"]);
            assert_eq!(issued["sid"], subject["sid"]);
            assert_eq!(issued["aud"], subject["aud"]);
            assert_eq!(issued["azp"], json!(gateway.client_id));
            assert_eq!(issued["scope"], json!("profile"));
            assert!(issued["exp"].as_i64() <= subject["exp"].as_i64());
            assert_ne!(issued["jti"], subject["jti"]);

            // The protocol mappers run again for the narrowed scope: the email
            // mapper belongs to the `email` scope, so its claim is gone.
            assert_eq!(
                subject["email"],
                json!(format!("{USERNAME}@exchange.local"))
            );
            assert!(issued.get("email").is_none(), "{issued}");
            assert_eq!(issued["preferred_username"], json!(USERNAME));

            // The issued token is signed with the realm key and persisted, so it
            // is itself a valid subject token.
            exchange(&gateway, &output.access_token, None, None)
                .await
                .expect("the exchanged token verifies like any access token");
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test token_exchange_test -- --ignored"]
    fn an_audience_needs_a_policy_and_is_capped_by_it() {
        rt().block_on(async {
            let server = make_server();
            let gateway = create_client(&server, "gateway", true).await;
            let orders = create_client(&server, "orders", false).await;
            let subject_token = subject_token_for(&server, &gateway).await;

            let refused = exchange(&gateway, &subject_token, None, Some(&orders.client_id)).await;
            assert_eq!(refused.err(), Some(TokenExchangeError::InvalidTarget));

            create_policy(&server, &gateway, &orders, &["profile"], true, false).await;

            let output = exchange(&gateway, &subject_token, None, Some(&orders.client_id))
                .await
                .expect("the policy allows this audience");
            let issued = claims(&output.access_token);
            assert_eq!(issued["aud"], json!([orders.client_id]));
            assert_eq!(issued["scope"], json!("profile"));

            let above = exchange(
                &gateway,
                &subject_token,
                Some("email"),
                Some(&orders.client_id),
            )
            .await;
            assert_eq!(above.err(), Some(TokenExchangeError::InvalidScope));
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test token_exchange_test -- --ignored"]
    fn a_client_without_the_flag_is_refused() {
        rt().block_on(async {
            let server = make_server();
            let gateway = create_client(&server, "gateway", false).await;
            let subject_token = subject_token_for(&server, &gateway).await;

            let refused = exchange(&gateway, &subject_token, None, None).await;
            assert_eq!(refused.err(), Some(TokenExchangeError::UnauthorizedClient));
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test token_exchange_test -- --ignored"]
    fn a_client_cannot_exchange_a_token_it_is_not_a_party_to() {
        rt().block_on(async {
            let server = make_server();
            let gateway = create_client(&server, "gateway", true).await;
            let intruder = create_client(&server, "intruder", true).await;
            let subject_token = subject_token_for(&server, &gateway).await;

            let refused = exchange(&intruder, &subject_token, None, None).await;
            assert_eq!(refused.err(), Some(TokenExchangeError::UnauthorizedClient));
        });
    }

    const TOKEN_EXCHANGE_GRANT: &str = "urn:ietf:params:oauth:grant-type:token-exchange";

    fn token_path() -> String {
        format!("/realms/{REALM}/protocol/openid-connect/token")
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test token_exchange_test -- --ignored"]
    fn token_endpoint_answers_with_the_rfc8693_body_and_no_cookie() {
        rt().block_on(async {
            let server = make_server();
            let gateway = create_client(&server, "gateway", true).await;
            let subject_token = subject_token_for(&server, &gateway).await;

            let response = server
                .post(&token_path())
                .form(&[
                    ("grant_type", TOKEN_EXCHANGE_GRANT),
                    ("client_id", gateway.client_id.as_str()),
                    ("client_secret", gateway.secret.as_str()),
                    ("subject_token", subject_token.as_str()),
                    ("subject_token_type", ACCESS_TOKEN_URN),
                    ("scope", "profile"),
                ])
                .await;

            assert_eq!(response.status_code(), 200, "{}", response.text());
            assert!(response.maybe_header("set-cookie").is_none());
            assert_eq!(response.header("cache-control"), "no-store");

            let body: Value = response.json();
            assert_eq!(body["issued_token_type"], json!(ACCESS_TOKEN_URN));
            assert_eq!(body["token_type"], json!("Bearer"));
            assert_eq!(body["scope"], json!("profile"));
            assert!(body["expires_in"].as_i64().is_some_and(|secs| secs > 0));
            assert!(body.get("refresh_token").is_none());
            assert!(body.get("id_token").is_none());
            let issued = claims(body["access_token"].as_str().expect("access_token"));
            assert_eq!(issued["azp"], json!(gateway.client_id));
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test token_exchange_test -- --ignored"]
    fn token_endpoint_accepts_basic_client_authentication() {
        rt().block_on(async {
            let server = make_server();
            let gateway = create_client(&server, "gateway", true).await;
            let subject_token = subject_token_for(&server, &gateway).await;
            let basic = format!(
                "Basic {}",
                STANDARD.encode(format!("{}:{}", gateway.client_id, gateway.secret))
            );

            let response = server
                .post(&token_path())
                .add_header(
                    "Authorization",
                    basic.parse::<HeaderValue>().expect("header"),
                )
                .form(&[
                    ("grant_type", TOKEN_EXCHANGE_GRANT),
                    ("subject_token", subject_token.as_str()),
                    ("subject_token_type", ACCESS_TOKEN_URN),
                ])
                .await;

            assert_eq!(response.status_code(), 200, "{}", response.text());
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test token_exchange_test -- --ignored"]
    fn token_endpoint_refuses_a_bad_secret_with_a_401_challenge() {
        rt().block_on(async {
            let server = make_server();
            let gateway = create_client(&server, "gateway", true).await;
            let subject_token = subject_token_for(&server, &gateway).await;

            let response = server
                .post(&token_path())
                .form(&[
                    ("grant_type", TOKEN_EXCHANGE_GRANT),
                    ("client_id", gateway.client_id.as_str()),
                    ("client_secret", "not-the-secret"),
                    ("subject_token", subject_token.as_str()),
                    ("subject_token_type", ACCESS_TOKEN_URN),
                ])
                .await;

            assert_eq!(response.status_code(), 401, "{}", response.text());
            assert_eq!(response.header("www-authenticate"), "Basic");
            assert_eq!(response.json::<Value>()["error"], json!("invalid_client"));
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test token_exchange_test -- --ignored"]
    fn token_endpoint_errors_use_the_rfc6749_body() {
        rt().block_on(async {
            let server = make_server();
            let gateway = create_client(&server, "gateway", true).await;
            let subject_token = subject_token_for(&server, &gateway).await;
            let id_token_urn = "urn:ietf:params:oauth:token-type:id_token";

            let cases: [(&[(&str, &str)], &str); 4] = [
                (&[], "invalid_request"),
                (
                    &[
                        ("subject_token", subject_token.as_str()),
                        ("subject_token_type", id_token_urn),
                    ],
                    "unsupported_token_type",
                ),
                (
                    &[
                        ("subject_token", subject_token.as_str()),
                        ("subject_token_type", ACCESS_TOKEN_URN),
                        ("scope", "admin"),
                    ],
                    "invalid_scope",
                ),
                (
                    &[
                        ("subject_token", subject_token.as_str()),
                        ("subject_token_type", ACCESS_TOKEN_URN),
                        ("audience", "nobody"),
                    ],
                    "invalid_target",
                ),
            ];

            for (extra, code) in cases {
                let mut form = vec![
                    ("grant_type", TOKEN_EXCHANGE_GRANT),
                    ("client_id", gateway.client_id.as_str()),
                    ("client_secret", gateway.secret.as_str()),
                ];
                form.extend_from_slice(extra);

                let response = server.post(&token_path()).form(&form).await;
                assert_eq!(response.status_code(), 400, "{code}: {}", response.text());
                let body: Value = response.json();
                assert_eq!(body["error"], json!(code));
                assert!(body["error_description"].is_string());
            }
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test token_exchange_test -- --ignored"]
    fn the_openapi_document_describes_the_rfc8693_request_and_response() {
        rt().block_on(async {
            let server = make_server();
            let doc: Value = server.get("/api-docs/openapi.json").await.json();
            let schemas = &doc["components"]["schemas"];

            let request = &schemas["TokenRequestValidator"]["properties"];
            for field in [
                "subject_token",
                "subject_token_type",
                "requested_token_type",
                "audience",
                "resource",
                "actor_token",
                "actor_token_type",
            ] {
                assert!(
                    request.get(field).is_some(),
                    "TokenRequestValidator lacks {field}"
                );
            }

            let variants = schemas["TokenResponse"]["oneOf"].to_string();
            assert!(variants.contains("JwtToken"), "{variants}");
            assert!(variants.contains("TokenExchangeOutput"), "{variants}");
            let output_props = &schemas["TokenExchangeOutput"]["properties"];
            assert!(output_props.get("refresh_token").is_some());
            assert!(output_props.get("refresh_expires_in").is_some());

            assert!(
                schemas["TokenExchangePolicy"]["properties"]
                    .get("allow_refresh_token")
                    .is_some()
            );
            assert!(
                schemas["CreateTokenExchangePolicyValidator"]["properties"]
                    .get("allow_refresh_token")
                    .is_some()
            );

            let unauthorized = schemas["TokenUnauthorizedResponse"]["oneOf"].to_string();
            assert!(unauthorized.contains("ApiErrorResponse"), "{unauthorized}");
            assert!(
                unauthorized.contains("OAuth2ErrorResponse"),
                "{unauthorized}"
            );
        });
    }

    /// The full password-grant response of `client` for the test user: access,
    /// refresh and ID tokens.
    async fn password_grant(server: &TestServer, client: &TestClient) -> Value {
        let response = server
            .post(&token_path())
            .form(&[
                ("grant_type", "password"),
                ("client_id", client.client_id.as_str()),
                ("client_secret", client.secret.as_str()),
                ("username", USERNAME),
                ("password", PASSWORD),
                ("scope", "openid profile email"),
            ])
            .await;
        assert_eq!(response.status_code(), 200, "{}", response.text());
        response.json()
    }

    async fn exchange_over_http(
        server: &TestServer,
        client: &TestClient,
        subject_token: &str,
    ) -> axum_test::TestResponse {
        server
            .post(&token_path())
            .form(&[
                ("grant_type", TOKEN_EXCHANGE_GRANT),
                ("client_id", client.client_id.as_str()),
                ("client_secret", client.secret.as_str()),
                ("subject_token", subject_token),
                ("subject_token_type", ACCESS_TOKEN_URN),
            ])
            .await
    }

    fn assert_oauth_error(response: &axum_test::TestResponse, status: u16, code: &str) {
        assert_eq!(
            response.status_code(),
            status,
            "{code}: {}",
            response.text()
        );
        assert_eq!(response.json::<Value>()["error"], json!(code));
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test token_exchange_test -- --ignored"]
    fn token_endpoint_refuses_a_public_client() {
        rt().block_on(async {
            let server = make_server();
            let gateway = create_client(&server, "gateway", true).await;
            let subject_token = subject_token_for(&server, &gateway).await;

            let master = master_token(&server).await;
            let public_id = format!("spa-{}", Uuid::new_v4().simple());
            let response = server
                .post(&format!("/realms/{REALM}/clients"))
                .add_header("Authorization", auth_header(&master))
                .json(&json!({
                    "client_id": public_id,
                    "name": "spa",
                    "client_type": "public",
                    "protocol": "openid-connect",
                    "public_client": true,
                    "service_account_enabled": false,
                    "direct_access_grants_enabled": false,
                    "enabled": true,
                    "oauth_device_code_grant_enabled": false,
                    "token_exchange_enabled": true,
                }))
                .await;
            assert_eq!(response.status_code(), 201, "{}", response.text());

            let response = server
                .post(&token_path())
                .form(&[
                    ("grant_type", TOKEN_EXCHANGE_GRANT),
                    ("client_id", public_id.as_str()),
                    ("subject_token", subject_token.as_str()),
                    ("subject_token_type", ACCESS_TOKEN_URN),
                ])
                .await;

            assert_oauth_error(&response, 401, "invalid_client");
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test token_exchange_test -- --ignored"]
    fn token_endpoint_refuses_an_unusable_subject_token() {
        rt().block_on(async {
            let server = make_server();
            let gateway = create_client(&server, "gateway", true).await;
            let tokens = password_grant(&server, &gateway).await;
            let refresh_token = tokens["refresh_token"].as_str().expect("refresh_token");

            let revoked = password_grant(&server, &gateway).await;
            let revoked_token = revoked["access_token"].as_str().expect("access_token");
            let response = server
                .post(&format!("/realms/{REALM}/protocol/openid-connect/revoke"))
                .form(&[
                    ("token", revoked_token),
                    ("token_type_hint", "access_token"),
                    ("client_id", gateway.client_id.as_str()),
                    ("client_secret", gateway.secret.as_str()),
                ])
                .await;
            assert_eq!(response.status_code(), 200, "{}", response.text());

            for (label, subject_token) in [
                ("malformed", "not-a-jwt"),
                ("refresh token", refresh_token),
                ("revoked", revoked_token),
            ] {
                let response = exchange_over_http(&server, &gateway, subject_token).await;
                assert_eq!(response.status_code(), 400, "{label}: {}", response.text());
                assert_eq!(
                    response.json::<Value>()["error"],
                    json!("invalid_request"),
                    "{label}"
                );
            }
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test token_exchange_test -- --ignored"]
    fn token_endpoint_refuses_a_subject_token_of_another_realm() {
        rt().block_on(async {
            let server = make_server();
            let gateway = create_client(&server, "gateway", true).await;
            // Signed by the master realm key, not this realm's.
            let foreign = master_token(&server).await;

            let response = exchange_over_http(&server, &gateway, &foreign).await;

            assert_oauth_error(&response, 400, "invalid_request");
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test token_exchange_test -- --ignored"]
    fn an_exchanged_token_dies_with_the_subject_session() {
        rt().block_on(async {
            let server = make_server();
            let gateway = create_client(&server, "gateway", true).await;
            let tokens = password_grant(&server, &gateway).await;
            let subject_token = tokens["access_token"].as_str().expect("access_token");
            let id_token = tokens["id_token"].as_str().expect("id_token");

            let response = exchange_over_http(&server, &gateway, subject_token).await;
            assert_eq!(response.status_code(), 200, "{}", response.text());
            let exchanged = response.json::<Value>()["access_token"]
                .as_str()
                .expect("access_token")
                .to_string();

            let introspect = || {
                server
                    .post(&format!(
                        "/realms/{REALM}/protocol/openid-connect/token/introspect"
                    ))
                    .form(&[
                        ("token", exchanged.as_str()),
                        ("client_id", gateway.client_id.as_str()),
                        ("client_secret", gateway.secret.as_str()),
                    ])
            };

            let before = introspect().await;
            assert_eq!(before.status_code(), 200, "{}", before.text());
            assert_eq!(before.json::<Value>()["active"], json!(true));

            let response = server
                .post(&format!("/realms/{REALM}/protocol/openid-connect/logout"))
                .form(&[("id_token_hint", id_token)])
                .await;
            assert!(
                response.status_code().is_success() || response.status_code().is_redirection(),
                "logout failed: {}",
                response.text()
            );

            let after = introspect().await;
            assert_eq!(after.status_code(), 200, "{}", after.text());
            assert_eq!(
                after.json::<Value>()["active"],
                json!(false),
                "the exchanged token shares the subject's sid and must die with it"
            );
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test token_exchange_test -- --ignored"]
    fn discovery_advertises_every_live_grant() {
        rt().block_on(async {
            let server = make_server();
            let response = server
                .get(&format!("/realms/{REALM}/.well-known/openid-configuration"))
                .await;
            assert_eq!(response.status_code(), 200, "{}", response.text());
            let body: Value = response.json();

            let grants: Vec<&str> = body["grant_types_supported"]
                .as_array()
                .expect("grant_types_supported is an array")
                .iter()
                .filter_map(Value::as_str)
                .collect();
            for grant in [
                "authorization_code",
                "refresh_token",
                "client_credentials",
                "password",
                "urn:ietf:params:oauth:grant-type:device_code",
                TOKEN_EXCHANGE_GRANT,
            ] {
                assert!(grants.contains(&grant), "{grant} missing from {grants:?}");
            }

            let device_endpoint = body["device_authorization_endpoint"]
                .as_str()
                .expect("device_authorization_endpoint is advertised");
            assert!(
                device_endpoint.ends_with(&format!(
                    "/realms/{REALM}/protocol/openid-connect/auth/device"
                )),
                "{device_endpoint}"
            );
        });
    }

    async fn exchange_for_audience(
        server: &TestServer,
        client: &TestClient,
        subject_token: &str,
        audience: &TestClient,
    ) -> axum_test::TestResponse {
        server
            .post(&token_path())
            .form(&[
                ("grant_type", TOKEN_EXCHANGE_GRANT),
                ("client_id", client.client_id.as_str()),
                ("client_secret", client.secret.as_str()),
                ("subject_token", subject_token),
                ("subject_token_type", ACCESS_TOKEN_URN),
                ("audience", audience.client_id.as_str()),
            ])
            .await
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test token_exchange_test -- --ignored"]
    fn a_policy_without_impersonation_refuses_a_plain_exchange() {
        rt().block_on(async {
            let server = make_server();
            let gateway = create_client(&server, "gateway", true).await;
            let orders = create_client(&server, "orders", false).await;
            create_policy(&server, &gateway, &orders, &["profile"], false, false).await;
            let subject_token = subject_token_for(&server, &gateway).await;

            let response = exchange_for_audience(&server, &gateway, &subject_token, &orders).await;

            assert_oauth_error(&response, 400, "unauthorized_client");
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test token_exchange_test -- --ignored"]
    fn deleting_the_policy_stops_the_next_exchange() {
        rt().block_on(async {
            let server = make_server();
            let gateway = create_client(&server, "gateway", true).await;
            let orders = create_client(&server, "orders", false).await;
            let policy_id =
                create_policy(&server, &gateway, &orders, &["profile"], true, false).await;
            let subject_token = subject_token_for(&server, &gateway).await;

            let allowed = exchange_for_audience(&server, &gateway, &subject_token, &orders).await;
            assert_eq!(allowed.status_code(), 200, "{}", allowed.text());

            let master = master_token(&server).await;
            let deleted = server
                .delete(&format!(
                    "/realms/{REALM}/clients/{}/token-exchange-policies/{policy_id}",
                    gateway.uuid
                ))
                .add_header("Authorization", auth_header(&master))
                .await;
            assert!(deleted.status_code().is_success(), "{}", deleted.text());

            let refused = exchange_for_audience(&server, &gateway, &subject_token, &orders).await;
            assert_oauth_error(&refused, 400, "invalid_target");
        });
    }

    /// A `client_credentials` token of `client`: the client itself as actor.
    async fn service_token(server: &TestServer, client: &TestClient) -> String {
        let response = server
            .post(&token_path())
            .form(&[
                ("grant_type", "client_credentials"),
                ("client_id", client.client_id.as_str()),
                ("client_secret", client.secret.as_str()),
            ])
            .await;
        assert_eq!(response.status_code(), 200, "{}", response.text());
        response.json::<Value>()["access_token"]
            .as_str()
            .expect("access_token")
            .to_string()
    }

    async fn delegated_exchange(
        server: &TestServer,
        client: &TestClient,
        subject_token: &str,
        actor_token: &str,
        audience: &TestClient,
    ) -> axum_test::TestResponse {
        server
            .post(&token_path())
            .form(&[
                ("grant_type", TOKEN_EXCHANGE_GRANT),
                ("client_id", client.client_id.as_str()),
                ("client_secret", client.secret.as_str()),
                ("subject_token", subject_token),
                ("subject_token_type", ACCESS_TOKEN_URN),
                ("actor_token", actor_token),
                ("actor_token_type", ACCESS_TOKEN_URN),
                ("audience", audience.client_id.as_str()),
            ])
            .await
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test token_exchange_test -- --ignored"]
    fn a_delegated_exchange_carries_the_act_claim() {
        rt().block_on(async {
            let server = make_server();
            let gateway = create_client_with(&server, "gateway", true, true).await;
            let orders = create_client(&server, "orders", false).await;
            create_policy(&server, &gateway, &orders, &["profile"], false, true).await;
            let subject_token = subject_token_for(&server, &gateway).await;
            let actor_token = service_token(&server, &gateway).await;
            let actor = claims(&actor_token);

            let response =
                delegated_exchange(&server, &gateway, &subject_token, &actor_token, &orders).await;

            assert_eq!(response.status_code(), 200, "{}", response.text());
            let issued = claims(
                response.json::<Value>()["access_token"]
                    .as_str()
                    .expect("token"),
            );
            assert_eq!(issued["sub"], claims(&subject_token)["sub"]);
            assert_eq!(
                issued["act"],
                json!({ "sub": actor["sub"], "client_id": gateway.client_id })
            );
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test token_exchange_test -- --ignored"]
    fn delegation_is_refused_without_allow_delegation() {
        rt().block_on(async {
            let server = make_server();
            let gateway = create_client_with(&server, "gateway", true, true).await;
            let orders = create_client(&server, "orders", false).await;
            create_policy(&server, &gateway, &orders, &["profile"], true, false).await;
            let subject_token = subject_token_for(&server, &gateway).await;
            let actor_token = service_token(&server, &gateway).await;

            let response =
                delegated_exchange(&server, &gateway, &subject_token, &actor_token, &orders).await;

            assert_oauth_error(&response, 400, "unauthorized_client");
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test token_exchange_test -- --ignored"]
    fn an_actor_token_of_another_client_is_refused() {
        rt().block_on(async {
            let server = make_server();
            let gateway = create_client_with(&server, "gateway", true, true).await;
            let other = create_client_with(&server, "other", false, true).await;
            let orders = create_client(&server, "orders", false).await;
            create_policy(&server, &gateway, &orders, &["profile"], false, true).await;
            let subject_token = subject_token_for(&server, &gateway).await;
            let foreign_actor = service_token(&server, &other).await;

            let response =
                delegated_exchange(&server, &gateway, &subject_token, &foreign_actor, &orders)
                    .await;

            assert_oauth_error(&response, 400, "invalid_request");
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test token_exchange_test -- --ignored"]
    fn a_chained_delegation_nests_the_previous_act() {
        rt().block_on(async {
            let server = make_server();
            let gateway = create_client_with(&server, "gateway", true, true).await;
            let orders = create_client(&server, "orders", false).await;
            create_policy(&server, &gateway, &orders, &["profile"], false, true).await;
            let subject_token = subject_token_for(&server, &gateway).await;
            let actor_token = service_token(&server, &gateway).await;
            let actor_sub = claims(&actor_token)["sub"].clone();

            let first =
                delegated_exchange(&server, &gateway, &subject_token, &actor_token, &orders).await;
            assert_eq!(first.status_code(), 200, "{}", first.text());
            let first_token = first.json::<Value>()["access_token"]
                .as_str()
                .expect("token")
                .to_string();

            let second =
                delegated_exchange(&server, &gateway, &first_token, &actor_token, &orders).await;
            assert_eq!(second.status_code(), 200, "{}", second.text());
            let issued = claims(
                second.json::<Value>()["access_token"]
                    .as_str()
                    .expect("token"),
            );

            let link = json!({ "sub": actor_sub, "client_id": gateway.client_id });
            let mut expected = link.clone();
            expected["act"] = link;
            assert_eq!(issued["act"], expected);
        });
    }

    async fn create_policy_with_refresh(
        server: &TestServer,
        client: &TestClient,
        audience: &TestClient,
        allowed_scopes: &[&str],
        allow_impersonation: bool,
        allow_delegation: bool,
        allow_refresh_token: bool,
    ) -> String {
        let master = master_token(server).await;
        let response = server
            .post(&format!(
                "/realms/{REALM}/clients/{}/token-exchange-policies",
                client.uuid
            ))
            .add_header("Authorization", auth_header(&master))
            .json(&json!({
                "target_audience": audience.client_id,
                "allowed_scopes": allowed_scopes,
                "allow_impersonation": allow_impersonation,
                "allow_delegation": allow_delegation,
                "allow_refresh_token": allow_refresh_token,
            }))
            .await;
        assert_eq!(response.status_code(), 201, "{}", response.text());
        response.json::<Value>()["id"]
            .as_str()
            .expect("policy id")
            .to_string()
    }

    async fn create_test_user(server: &TestServer, prefix: &str) -> (String, String, String) {
        let master = master_token(server).await;
        let username = format!("{prefix}-{}", Uuid::new_v4().simple());
        let password = format!("Pass-{prefix}-123!");

        let response = server
            .post(&format!("/realms/{REALM}/users"))
            .add_header("Authorization", auth_header(&master))
            .json(&json!({
                "username": username,
                "firstname": prefix,
                "lastname": "Exchange",
                "email": format!("{username}@exchange.local"),
                "email_verified": true,
            }))
            .await;
        assert_eq!(response.status_code(), 200, "{}", response.text());
        let user_id = response.json::<Value>()["data"]["id"]
            .as_str()
            .expect("user id")
            .to_string();

        let response = server
            .put(&format!("/realms/{REALM}/users/{user_id}/reset-password"))
            .add_header("Authorization", auth_header(&master))
            .json(&json!({
                "value": password,
                "temporary": false,
                "credential_type": "password",
            }))
            .await;
        assert_eq!(response.status_code(), 200, "{}", response.text());

        (user_id, username, password)
    }

    async fn exchange_for_refresh(
        server: &TestServer,
        client: &TestClient,
        subject_token: &str,
        audience: Option<&TestClient>,
        scope: Option<&str>,
        actor_token: Option<&str>,
    ) -> axum_test::TestResponse {
        let mut form = vec![
            ("grant_type", TOKEN_EXCHANGE_GRANT),
            ("client_id", client.client_id.as_str()),
            ("client_secret", client.secret.as_str()),
            ("subject_token", subject_token),
            ("subject_token_type", ACCESS_TOKEN_URN),
            ("requested_token_type", REFRESH_TOKEN_URN),
        ];
        if let Some(audience) = audience {
            form.push(("audience", audience.client_id.as_str()));
        }
        if let Some(scope) = scope {
            form.push(("scope", scope));
        }
        if let Some(actor_token) = actor_token {
            form.push(("actor_token", actor_token));
            form.push(("actor_token_type", ACCESS_TOKEN_URN));
        }
        server.post(&token_path()).form(&form).await
    }

    async fn refresh_grant(
        server: &TestServer,
        client: &TestClient,
        refresh_token: &str,
        scope: Option<&str>,
        resource: Option<&str>,
    ) -> axum_test::TestResponse {
        let mut form = vec![
            ("grant_type", "refresh_token"),
            ("client_id", client.client_id.as_str()),
            ("client_secret", client.secret.as_str()),
            ("refresh_token", refresh_token),
        ];
        if let Some(scope) = scope {
            form.push(("scope", scope));
        }
        if let Some(resource) = resource {
            form.push(("resource", resource));
        }
        server.post(&token_path()).form(&form).await
    }

    async fn list_security_events(server: &TestServer, event_type: &str) -> Vec<Value> {
        let master = master_token(server).await;
        let response = server
            .get(&format!(
                "/realms/{REALM}/seawatch/v1/security-events?event_types={event_type}&limit=100"
            ))
            .add_header("Authorization", auth_header(&master))
            .await;
        assert_eq!(response.status_code(), 200, "{}", response.text());
        response.json::<Value>()["data"]
            .as_array()
            .cloned()
            .unwrap_or_default()
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test token_exchange_test -- --ignored"]
    fn refresh_token_exchange_is_refused_by_default_and_without_audience() {
        rt().block_on(async {
            let server = make_server();
            let gateway = create_client(&server, "gateway", true).await;
            let orders = create_client(&server, "orders", false).await;
            create_policy(&server, &gateway, &orders, &["profile"], true, false).await;
            let subject_token = subject_token_for(&server, &gateway).await;

            // Policy has allow_refresh_token = false (default).
            let refused_by_policy = exchange_for_refresh(
                &server,
                &gateway,
                &subject_token,
                Some(&orders),
                Some("profile"),
                None,
            )
            .await;
            assert_oauth_error(&refused_by_policy, 400, "unsupported_token_type");

            // Downscoping without an audience cannot obtain a refresh token.
            let refused_no_aud = exchange_for_refresh(
                &server,
                &gateway,
                &subject_token,
                None,
                Some("profile"),
                None,
            )
            .await;
            assert_oauth_error(&refused_no_aud, 400, "unsupported_token_type");
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test token_exchange_test -- --ignored"]
    fn exchanged_refresh_token_outlives_short_subject_token_is_capped_by_session_and_rotates() {
        rt().block_on(async {
            for server in [make_server(), make_opaque_server()] {
                let gateway = create_client(&server, "gateway", true).await;
                let orders = create_client(&server, "orders", false).await;
                let other = create_client(&server, "other", true).await;
                let master = master_token(&server).await;

                // Make gateway's access tokens short-lived (30s) while its refresh token
                // lifetime is long (7200s), so the SSO session cap is exercised.
                let updated = server
                    .patch(&format!("/realms/{REALM}/clients/{}", gateway.uuid))
                    .add_header("Authorization", auth_header(&master))
                    .json(&json!({
                        "access_token_lifetime": 30,
                        "refresh_token_lifetime": 7200,
                    }))
                    .await;
                assert_eq!(updated.status_code(), 200, "{}", updated.text());

                let policy_id = create_policy_with_refresh(
                    &server,
                    &gateway,
                    &orders,
                    &["openid", "profile", "email"],
                    true,
                    false,
                    true,
                )
                .await;

                let subject_token = subject_token_for(&server, &gateway).await;
                let subject_claims = claims(&subject_token);
                let sid = Uuid::parse_str(subject_claims["sid"].as_str().expect("sid"))
                    .expect("sid uuid");

                // Cap the SSO session to 1200s from now (< 7200s refresh_token_lifetime,
                // >> 30s subject access_token_lifetime).
                sqlx::query(
                    "UPDATE user_sessions SET expires_at = (NOW() AT TIME ZONE 'UTC') + INTERVAL '1200 seconds' WHERE id = $1",
                )
                .bind(sid)
                .execute(&shared_ctx().pool)
                .await
                .expect("cap user session expiry");

                let exchanged = exchange_for_refresh(
                    &server,
                    &gateway,
                    &subject_token,
                    Some(&orders),
                    Some("openid profile"),
                    None,
                )
                .await;
                assert_eq!(exchanged.status_code(), 200, "{}", exchanged.text());
                let body: Value = exchanged.json();

                assert_eq!(body["issued_token_type"], json!(REFRESH_TOKEN_URN));
                assert_eq!(body["token_type"], json!("Bearer"));
                let expires_in = body["expires_in"].as_i64().expect("expires_in");
                let refresh_expires_in = body["refresh_expires_in"]
                    .as_i64()
                    .expect("refresh_expires_in");
                assert!(expires_in <= 30, "initial access token capped by subject: {expires_in}");
                assert!(
                    refresh_expires_in > 600 && refresh_expires_in <= 1205,
                    "refresh token outlives 30s subject token and is capped by 1200s session: {refresh_expires_in}"
                );
                let rt1 = body["refresh_token"]
                    .as_str()
                    .expect("refresh_token")
                    .to_string();

                // Another client cannot refresh it.
                let wrong_client = refresh_grant(&server, &other, &rt1, None, None).await;
                assert_oauth_error(&wrong_client, 400, "invalid_grant");

                // Scope widening beyond the exchanged grant is refused without killing rt1.
                let widened = refresh_grant(&server, &gateway, &rt1, Some("openid email"), None).await;
                assert_oauth_error(&widened, 400, "invalid_grant");

                // offline_access on refresh is refused.
                let offline =
                    refresh_grant(&server, &gateway, &rt1, Some("openid offline_access"), None)
                        .await;
                assert_oauth_error(&offline, 400, "invalid_grant");

                // Adding resource on refresh of an exchanged token is refused.
                let with_resource = refresh_grant(
                    &server,
                    &gateway,
                    &rt1,
                    None,
                    Some("https://orders.example.com"),
                )
                .await;
                assert_oauth_error(&with_resource, 400, "invalid_grant");

                // Narrowing scope on refresh succeeds and mints an access token for the
                // target audience with the narrower scope and a rotated refresh token.
                let refreshed =
                    refresh_grant(&server, &gateway, &rt1, Some("profile"), None).await;
                assert_eq!(refreshed.status_code(), 200, "{}", refreshed.text());
                let refreshed_body: Value = refreshed.json();
                let access2 = claims(
                    refreshed_body["access_token"]
                        .as_str()
                        .expect("refreshed access_token"),
                );
                assert_eq!(access2["aud"], json!([orders.client_id]));
                assert_eq!(access2["azp"], json!(gateway.client_id));
                assert_eq!(access2["sub"], subject_claims["sub"]);
                assert_eq!(access2["sid"], subject_claims["sid"]);
                assert_eq!(access2["scope"], json!("profile"));
                assert!(access2.get("email").is_none(), "narrowed scope drops email: {access2}");
                assert_eq!(access2["preferred_username"], json!(USERNAME));
                assert!(
                    refreshed_body.get("id_token").is_none(),
                    "exchanged refresh must not mint an id_token"
                );
                let rt2 = refreshed_body["refresh_token"]
                    .as_str()
                    .expect("rotated refresh_token")
                    .to_string();
                assert_ne!(rt2, rt1);
                let rotated_refresh_expires_in = refreshed_body["refresh_expires_in"]
                    .as_i64()
                    .expect("rotated refresh_expires_in");
                assert!(
                    rotated_refresh_expires_in <= 1205,
                    "rotated refresh token stays capped by session: {rotated_refresh_expires_in}"
                );

                // Replaying rt1 triggers reuse detection and revokes the whole family (including rt2).
                let replay = refresh_grant(&server, &gateway, &rt1, None, None).await;
                assert_oauth_error(&replay, 400, "invalid_grant");
                let revoked_successor = refresh_grant(&server, &gateway, &rt2, None, None).await;
                assert_oauth_error(&revoked_successor, 400, "invalid_grant");

                // Verify SeaWatch audit events record refresh_token_issued and exchanged_token_refreshed.
                let exchange_events = list_security_events(&server, "token_exchanged").await;
                assert!(
                    exchange_events.iter().any(|ev| {
                        ev["status"] == "success"
                            && ev["details"]["policy_id"] == policy_id
                            && ev["details"]["refresh_token_issued"] == json!(true)
                    }),
                    "expected TokenExchanged event with refresh_token_issued=true for policy {policy_id}"
                );

                let refresh_events =
                    list_security_events(&server, "exchanged_token_refreshed").await;
                assert!(
                    refresh_events.iter().any(|ev| {
                        ev["status"] == "success"
                            && ev["details"]["policy_id"] == policy_id
                            && ev["details"]["audience"] == orders.client_id
                            && ev["details"]["scope"] == "profile"
                    }),
                    "expected ExchangedTokenRefreshed event for policy {policy_id}"
                );
            }
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test token_exchange_test -- --ignored"]
    fn delegated_exchanged_refresh_token_preserves_act_claim_across_rotations() {
        rt().block_on(async {
            for server in [make_server(), make_opaque_server()] {
                let gateway = create_client_with(&server, "gateway", true, true).await;
                let orders = create_client(&server, "orders", false).await;
                create_policy_with_refresh(
                    &server,
                    &gateway,
                    &orders,
                    &["openid", "profile"],
                    false,
                    true,
                    true,
                )
                .await;

                let subject_token = subject_token_for(&server, &gateway).await;
                let actor_token = service_token(&server, &gateway).await;
                let expected_act = json!({
                    "sub": claims(&actor_token)["sub"],
                    "client_id": gateway.client_id,
                });

                let exchanged = exchange_for_refresh(
                    &server,
                    &gateway,
                    &subject_token,
                    Some(&orders),
                    Some("profile"),
                    Some(&actor_token),
                )
                .await;
                assert_eq!(exchanged.status_code(), 200, "{}", exchanged.text());
                let body: Value = exchanged.json();
                assert_eq!(
                    claims(body["access_token"].as_str().expect("access_token"))["act"],
                    expected_act
                );
                let rt1 = body["refresh_token"].as_str().expect("rt1").to_string();

                let r1 = refresh_grant(&server, &gateway, &rt1, None, None).await;
                assert_eq!(r1.status_code(), 200, "{}", r1.text());
                let r1_body: Value = r1.json();
                assert_eq!(
                    claims(r1_body["access_token"].as_str().expect("at2"))["act"],
                    expected_act
                );
                let rt2 = r1_body["refresh_token"].as_str().expect("rt2").to_string();

                let r2 = refresh_grant(&server, &gateway, &rt2, None, None).await;
                assert_eq!(r2.status_code(), 200, "{}", r2.text());
                let r2_body: Value = r2.json();
                let at3 = claims(r2_body["access_token"].as_str().expect("at3"));
                assert_eq!(at3["act"], expected_act);
                assert_eq!(at3["aud"], json!([orders.client_id]));
            }
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test token_exchange_test -- --ignored"]
    fn client_credentials_subject_fails_refresh_request_but_still_exchanges_access_token() {
        rt().block_on(async {
            let server = make_server();
            let gateway = create_client_with(&server, "gateway", true, true).await;
            let orders = create_client(&server, "orders", false).await;
            create_policy_with_refresh(
                &server,
                &gateway,
                &orders,
                &["openid", "profile"],
                true,
                false,
                true,
            )
            .await;

            let cc_token = service_token(&server, &gateway).await;
            assert!(claims(&cc_token).get("sid").is_none());

            // Requesting a refresh token with a session-less client_credentials subject fails.
            let refused =
                exchange_for_refresh(&server, &gateway, &cc_token, Some(&orders), None, None).await;
            assert_oauth_error(&refused, 400, "invalid_request");

            // Plain access-token exchange with client_credentials keeps working unchanged.
            let allowed = exchange_for_audience(&server, &gateway, &cc_token, &orders).await;
            assert_eq!(allowed.status_code(), 200, "{}", allowed.text());
            let body: Value = allowed.json();
            assert_eq!(body["issued_token_type"], json!(ACCESS_TOKEN_URN));
            assert!(body.get("refresh_token").is_none());
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test token_exchange_test -- --ignored"]
    fn offline_access_is_still_refused_when_allow_refresh_token_is_true() {
        rt().block_on(async {
            let server = make_server();
            let gateway = create_client(&server, "gateway", true).await;
            let orders = create_client(&server, "orders", false).await;
            create_policy_with_refresh(
                &server,
                &gateway,
                &orders,
                &["openid", "offline_access"],
                true,
                false,
                true,
            )
            .await;
            let subject_token = subject_token_for(&server, &gateway).await;

            let refused = exchange_for_refresh(
                &server,
                &gateway,
                &subject_token,
                Some(&orders),
                Some("offline_access"),
                None,
            )
            .await;
            assert_oauth_error(&refused, 400, "invalid_scope");
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test token_exchange_test -- --ignored"]
    fn deleting_or_disabling_policy_stops_exchanged_refresh() {
        rt().block_on(async {
            for server in [make_server(), make_opaque_server()] {
                let master = master_token(&server).await;
                let gateway = create_client(&server, "gateway", true).await;
                let orders = create_client(&server, "orders", false).await;
                let billing = create_client(&server, "billing", false).await;

                let orders_policy = create_policy_with_refresh(
                    &server,
                    &gateway,
                    &orders,
                    &["profile"],
                    true,
                    false,
                    true,
                )
                .await;
                let billing_policy = create_policy_with_refresh(
                    &server,
                    &gateway,
                    &billing,
                    &["profile"],
                    true,
                    false,
                    true,
                )
                .await;

                let subject_token = subject_token_for(&server, &gateway).await;

                // 1) Deleting the policy immediately invalidates the exchanged refresh token.
                let ex1 = exchange_for_refresh(
                    &server,
                    &gateway,
                    &subject_token,
                    Some(&orders),
                    Some("profile"),
                    None,
                )
                .await;
                assert_eq!(ex1.status_code(), 200, "{}", ex1.text());
                let rt_deleted_policy = ex1.json::<Value>()["refresh_token"]
                    .as_str()
                    .expect("rt")
                    .to_string();

                let deleted = server
                    .delete(&format!(
                        "/realms/{REALM}/clients/{}/token-exchange-policies/{orders_policy}",
                        gateway.uuid
                    ))
                    .add_header("Authorization", auth_header(&master))
                    .await;
                assert!(deleted.status_code().is_success(), "{}", deleted.text());

                let refused_deleted =
                    refresh_grant(&server, &gateway, &rt_deleted_policy, None, None).await;
                assert_oauth_error(&refused_deleted, 400, "invalid_grant");

                // 2) Turning allow_refresh_token off invalidates the exchanged refresh token.
                let ex2 = exchange_for_refresh(
                    &server,
                    &gateway,
                    &subject_token,
                    Some(&billing),
                    Some("profile"),
                    None,
                )
                .await;
                assert_eq!(ex2.status_code(), 200, "{}", ex2.text());
                let rt_disabled_flag = ex2.json::<Value>()["refresh_token"]
                    .as_str()
                    .expect("rt")
                    .to_string();

                let billing_policy_uuid = Uuid::parse_str(&billing_policy).expect("policy uuid");
                sqlx::query(
                    "UPDATE token_exchange_policies SET allow_refresh_token = FALSE WHERE id = $1",
                )
                .bind(billing_policy_uuid)
                .execute(&shared_ctx().pool)
                .await
                .expect("disable allow_refresh_token");

                let refused_disabled =
                    refresh_grant(&server, &gateway, &rt_disabled_flag, None, None).await;
                assert_oauth_error(&refused_disabled, 400, "invalid_grant");
            }
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test token_exchange_test -- --ignored"]
    fn session_logout_revocation_password_reset_and_user_disable_cut_off_exchanged_refresh() {
        rt().block_on(async {
            for server in [make_server(), make_opaque_server()] {
                let master = master_token(&server).await;
                let gateway = create_client(&server, "gateway", true).await;
                let orders = create_client(&server, "orders", false).await;
                create_policy_with_refresh(
                    &server,
                    &gateway,
                    &orders,
                    &["openid", "profile"],
                    true,
                    false,
                    true,
                )
                .await;

                // 1) OIDC logout cuts off the exchanged refresh token.
                let grant = password_grant(&server, &gateway).await;
                let access = grant["access_token"].as_str().expect("access");
                let id_token = grant["id_token"].as_str().expect("id_token");
                let ex = exchange_for_refresh(
                    &server,
                    &gateway,
                    access,
                    Some(&orders),
                    Some("profile"),
                    None,
                )
                .await;
                assert_eq!(ex.status_code(), 200, "{}", ex.text());
                let rt_logout = ex.json::<Value>()["refresh_token"]
                    .as_str()
                    .expect("rt")
                    .to_string();

                let logout = server
                    .post(&format!("/realms/{REALM}/protocol/openid-connect/logout"))
                    .form(&[("id_token_hint", id_token)])
                    .await;
                assert!(
                    logout.status_code().is_success() || logout.status_code().is_redirection(),
                    "logout failed: {}",
                    logout.text()
                );
                let after_logout = refresh_grant(&server, &gateway, &rt_logout, None, None).await;
                assert_oauth_error(&after_logout, 400, "invalid_grant");

                // 2) Admin session revocation cuts off the exchanged refresh token.
                let (user_id, username, password) = create_test_user(&server, "revoke").await;
                let subject_token = password_token(
                    &server,
                    REALM,
                    &gateway.client_id,
                    Some(&gateway.secret),
                    &username,
                    &password,
                )
                .await;
                let sid = claims(&subject_token)["sid"]
                    .as_str()
                    .expect("sid")
                    .to_string();
                let ex = exchange_for_refresh(
                    &server,
                    &gateway,
                    &subject_token,
                    Some(&orders),
                    Some("profile"),
                    None,
                )
                .await;
                assert_eq!(ex.status_code(), 200, "{}", ex.text());
                let rt_admin_revoke = ex.json::<Value>()["refresh_token"]
                    .as_str()
                    .expect("rt")
                    .to_string();

                let revoked = server
                    .delete(&format!("/realms/{REALM}/users/{user_id}/sessions/{sid}"))
                    .add_header("Authorization", auth_header(&master))
                    .await;
                assert!(revoked.status_code().is_success(), "{}", revoked.text());
                let after_revoke =
                    refresh_grant(&server, &gateway, &rt_admin_revoke, None, None).await;
                assert_oauth_error(&after_revoke, 400, "invalid_grant");

                // 3) Password reset revokes the user's sessions and cuts off the exchanged refresh token.
                let subject_token = password_token(
                    &server,
                    REALM,
                    &gateway.client_id,
                    Some(&gateway.secret),
                    &username,
                    &password,
                )
                .await;
                let ex = exchange_for_refresh(
                    &server,
                    &gateway,
                    &subject_token,
                    Some(&orders),
                    Some("profile"),
                    None,
                )
                .await;
                assert_eq!(ex.status_code(), 200, "{}", ex.text());
                let rt_pw_reset = ex.json::<Value>()["refresh_token"]
                    .as_str()
                    .expect("rt")
                    .to_string();

                let new_password = "New-Password-456!";
                let reset = server
                    .put(&format!("/realms/{REALM}/users/{user_id}/reset-password"))
                    .add_header("Authorization", auth_header(&master))
                    .json(&json!({
                        "value": new_password,
                        "temporary": false,
                        "credential_type": "password",
                    }))
                    .await;
                assert_eq!(reset.status_code(), 200, "{}", reset.text());
                let after_reset = refresh_grant(&server, &gateway, &rt_pw_reset, None, None).await;
                assert_oauth_error(&after_reset, 400, "invalid_grant");

                // 4) Disabling the account cuts off the exchanged refresh token.
                let subject_token = password_token(
                    &server,
                    REALM,
                    &gateway.client_id,
                    Some(&gateway.secret),
                    &username,
                    new_password,
                )
                .await;
                let ex = exchange_for_refresh(
                    &server,
                    &gateway,
                    &subject_token,
                    Some(&orders),
                    Some("profile"),
                    None,
                )
                .await;
                assert_eq!(ex.status_code(), 200, "{}", ex.text());
                let rt_disabled_user = ex.json::<Value>()["refresh_token"]
                    .as_str()
                    .expect("rt")
                    .to_string();

                let disable = server
                    .put(&format!("/realms/{REALM}/users/{user_id}"))
                    .add_header("Authorization", auth_header(&master))
                    .json(&json!({
                        "firstname": "revoke",
                        "lastname": "Exchange",
                        "email": format!("{username}@exchange.local"),
                        "email_verified": true,
                        "enabled": false,
                    }))
                    .await;
                assert_eq!(disable.status_code(), 200, "{}", disable.text());
                let after_disable =
                    refresh_grant(&server, &gateway, &rt_disabled_user, None, None).await;
                assert_oauth_error(&after_disable, 400, "invalid_grant");
            }
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test token_exchange_test -- --ignored"]
    fn scope_narrowing_on_refresh_preserves_original_grant_and_blocks_widening() {
        rt().block_on(async {
            for (is_jwt, server) in [(true, make_server()), (false, make_opaque_server())] {
                let gateway = create_client(&server, "gateway", true).await;
                let orders = create_client(&server, "orders", false).await;
                create_policy_with_refresh(
                    &server,
                    &gateway,
                    &orders,
                    &["openid", "profile", "email"],
                    true,
                    false,
                    true,
                )
                .await;

                let subject_token = subject_token_for(&server, &gateway).await;
                let exchanged = exchange_for_refresh(
                    &server,
                    &gateway,
                    &subject_token,
                    Some(&orders),
                    Some("openid profile"),
                    None,
                )
                .await;
                assert_eq!(exchanged.status_code(), 200, "{}", exchanged.text());
                let rt1 = exchanged.json::<Value>()["refresh_token"]
                    .as_str()
                    .expect("rt1")
                    .to_string();

                // Rotation 1: narrow the access token to "profile" (RFC 6749 §6).
                let r1 = refresh_grant(&server, &gateway, &rt1, Some("profile"), None).await;
                assert_eq!(r1.status_code(), 200, "{}", r1.text());
                let r1_body: Value = r1.json();
                assert_eq!(
                    claims(r1_body["access_token"].as_str().expect("at2"))["scope"],
                    json!("profile")
                );
                let rt2 = r1_body["refresh_token"].as_str().expect("rt2").to_string();
                if is_jwt {
                    assert_eq!(claims(&rt2)["scope"], json!("openid profile"));
                }

                // Widening beyond the original grant ("email" was never granted) must fail
                // without revoking rt2.
                let widen =
                    refresh_grant(&server, &gateway, &rt2, Some("openid email"), None).await;
                assert_oauth_error(&widen, 400, "invalid_grant");

                // Rotation 2 without explicit scope restores the full original grant ("openid profile").
                let r2 = refresh_grant(&server, &gateway, &rt2, None, None).await;
                assert_eq!(r2.status_code(), 200, "{}", r2.text());
                let r2_body: Value = r2.json();
                assert_eq!(
                    claims(r2_body["access_token"].as_str().expect("at3"))["scope"],
                    json!("openid profile")
                );
            }
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test token_exchange_test -- --ignored"]
    fn disabling_delegation_or_impersonation_on_policy_blocks_existing_exchanged_refresh() {
        rt().block_on(async {
            for server in [make_server(), make_opaque_server()] {
                let gateway = create_client_with(&server, "gateway", true, true).await;
                let orders = create_client(&server, "orders", false).await;
                let billing = create_client(&server, "billing", false).await;

                let imp_policy = create_policy_with_refresh(
                    &server,
                    &gateway,
                    &orders,
                    &["profile"],
                    true,
                    true,
                    true,
                )
                .await;
                let del_policy = create_policy_with_refresh(
                    &server,
                    &gateway,
                    &billing,
                    &["profile"],
                    true,
                    true,
                    true,
                )
                .await;

                let subject_token = subject_token_for(&server, &gateway).await;
                let actor_token = service_token(&server, &gateway).await;

                // 1) Impersonation refresh token stops working once allow_impersonation = FALSE,
                // even though allow_refresh_token and allow_delegation remain TRUE.
                let ex_imp = exchange_for_refresh(
                    &server,
                    &gateway,
                    &subject_token,
                    Some(&orders),
                    Some("profile"),
                    None,
                )
                .await;
                assert_eq!(ex_imp.status_code(), 200, "{}", ex_imp.text());
                let rt_imp = ex_imp.json::<Value>()["refresh_token"]
                    .as_str()
                    .expect("rt_imp")
                    .to_string();

                sqlx::query(
                    "UPDATE token_exchange_policies SET allow_impersonation = FALSE WHERE id = $1",
                )
                .bind(Uuid::parse_str(&imp_policy).expect("uuid"))
                .execute(&shared_ctx().pool)
                .await
                .expect("disable impersonation");

                let refused_imp = refresh_grant(&server, &gateway, &rt_imp, None, None).await;
                assert_oauth_error(&refused_imp, 400, "invalid_grant");

                // 2) Delegation refresh token stops working once allow_delegation = FALSE,
                // even though allow_refresh_token and allow_impersonation remain TRUE.
                let ex_del = exchange_for_refresh(
                    &server,
                    &gateway,
                    &subject_token,
                    Some(&billing),
                    Some("profile"),
                    Some(&actor_token),
                )
                .await;
                assert_eq!(ex_del.status_code(), 200, "{}", ex_del.text());
                let rt_del = ex_del.json::<Value>()["refresh_token"]
                    .as_str()
                    .expect("rt_del")
                    .to_string();

                sqlx::query(
                    "UPDATE token_exchange_policies SET allow_delegation = FALSE WHERE id = $1",
                )
                .bind(Uuid::parse_str(&del_policy).expect("uuid"))
                .execute(&shared_ctx().pool)
                .await
                .expect("disable delegation");

                let refused_del = refresh_grant(&server, &gateway, &rt_del, None, None).await;
                assert_oauth_error(&refused_del, 400, "invalid_grant");
            }
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test token_exchange_test -- --ignored"]
    fn initial_exchanged_access_token_is_capped_by_session_expiry_and_recreated_target_client_is_rejected()
     {
        rt().block_on(async {
            for server in [make_server(), make_opaque_server()] {
                let master = master_token(&server).await;
                let gateway = create_client(&server, "gateway", true).await;
                let target_client_id = format!("recreated-target-{}", Uuid::new_v4().simple());

                let create_target = |cid: &str| {
                    let server = &server;
                    let master = &master;
                    let cid = cid.to_string();
                    async move {
                        let resp = server
                            .post(&format!("/realms/{REALM}/clients"))
                            .add_header("Authorization", auth_header(master))
                            .json(&json!({
                                "client_id": cid,
                                "name": "target",
                                "client_type": "confidential",
                                "protocol": "openid-connect",
                                "public_client": false,
                                "service_account_enabled": false,
                                "direct_access_grants_enabled": true,
                                "enabled": true,
                                "oauth_device_code_grant_enabled": false,
                                "token_exchange_enabled": false,
                            }))
                            .await;
                        assert_eq!(resp.status_code(), 201, "{}", resp.text());
                        let body: Value = resp.json();
                        TestClient {
                            uuid: body["id"].as_str().expect("id").to_string(),
                            client_id: cid,
                            secret: body["client_secret"].as_str().expect("secret").to_string(),
                        }
                    }
                };

                let target_v1 = create_target(&target_client_id).await;
                create_policy_with_refresh(
                    &server,
                    &gateway,
                    &target_v1,
                    &["profile"],
                    true,
                    false,
                    true,
                )
                .await;

                // Cap the SSO session to 20s (< 300s default access token lifetime)
                // before the initial exchange to verify initial access_token exp is capped.
                let subject_token = subject_token_for(&server, &gateway).await;
                let sid = Uuid::parse_str(claims(&subject_token)["sid"].as_str().expect("sid"))
                    .expect("sid uuid");
                sqlx::query(
                    "UPDATE user_sessions SET expires_at = (NOW() AT TIME ZONE 'UTC') + INTERVAL '20 seconds' WHERE id = $1",
                )
                .bind(sid)
                .execute(&shared_ctx().pool)
                .await
                .expect("shorten session expiry");

                let exchanged = exchange_for_refresh(
                    &server,
                    &gateway,
                    &subject_token,
                    Some(&target_v1),
                    Some("profile"),
                    None,
                )
                .await;
                assert_eq!(exchanged.status_code(), 200, "{}", exchanged.text());
                let body: Value = exchanged.json();
                let expires_in = body["expires_in"].as_i64().expect("expires_in");
                assert!(
                    expires_in > 0 && expires_in <= 20,
                    "initial exchanged access token must be capped by SSO session: {expires_in}"
                );
                let rt1 = body["refresh_token"].as_str().expect("rt1").to_string();

                // Delete target_v1 and recreate a brand new client with the exact same client_id.
                let deleted = server
                    .delete(&format!("/realms/{REALM}/clients/{}", target_v1.uuid))
                    .add_header("Authorization", auth_header(&master))
                    .await;
                assert!(deleted.status_code().is_success(), "{}", deleted.text());

                let target_v2 = create_target(&target_client_id).await;
                assert_ne!(target_v2.uuid, target_v1.uuid);

                // Refreshing the old exchanged refresh token must fail because target UUID changed.
                let refused = refresh_grant(&server, &gateway, &rt1, None, None).await;
                assert_oauth_error(&refused, 400, "invalid_grant");
            }
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test token_exchange_test -- --ignored"]
    fn cross_realm_opaque_refresh_with_same_client_id_neither_mutates_nor_audits() {
        rt().block_on(async {
            let server = make_opaque_server();
            let master = master_token(&server).await;

            // Create a second realm and create a client with the exact same client_id in both realms.
            let other_realm = format!("other-realm-{}", Uuid::new_v4().simple());
            let created_realm = server
                .post("/realms")
                .add_header("Authorization", auth_header(&master))
                .json(&json!({ "name": other_realm, "display_name": other_realm }))
                .await;
            assert_eq!(created_realm.status_code(), 201, "{}", created_realm.text());

            let shared_client_id = format!("shared-gw-{}", Uuid::new_v4().simple());
            let create_in = |realm: &str, cid: &str, token_exchange: bool| {
                let server = &server;
                let master = &master;
                let realm = realm.to_string();
                let cid = cid.to_string();
                async move {
                    let resp = server
                        .post(&format!("/realms/{realm}/clients"))
                        .add_header("Authorization", auth_header(master))
                        .json(&json!({
                            "client_id": cid,
                            "name": cid,
                            "client_type": "confidential",
                            "protocol": "openid-connect",
                            "public_client": false,
                            "service_account_enabled": false,
                            "direct_access_grants_enabled": true,
                            "enabled": true,
                            "oauth_device_code_grant_enabled": false,
                            "token_exchange_enabled": token_exchange,
                        }))
                        .await;
                    assert_eq!(resp.status_code(), 201, "{}", resp.text());
                    let body: Value = resp.json();
                    TestClient {
                        uuid: body["id"].as_str().expect("id").to_string(),
                        client_id: cid,
                        secret: body["client_secret"].as_str().expect("secret").to_string(),
                    }
                }
            };

            let gw_a = create_in(REALM, &shared_client_id, true).await;
            let gw_b = create_in(&other_realm, &shared_client_id, true).await;
            let orders_a = create_client(&server, "orders-a", false).await;
            create_policy_with_refresh(
                &server,
                &gw_a,
                &orders_a,
                &["openid", "profile"],
                true,
                false,
                true,
            )
            .await;

            let subject_token = subject_token_for(&server, &gw_a).await;
            let exchanged = exchange_for_refresh(
                &server,
                &gw_a,
                &subject_token,
                Some(&orders_a),
                Some("openid profile"),
                None,
            )
            .await;
            assert_eq!(exchanged.status_code(), 200, "{}", exchanged.text());
            let rt_a = exchanged.json::<Value>()["refresh_token"]
                .as_str()
                .expect("rt_a")
                .to_string();
            assert!(rt_a.starts_with("fkrx_"), "{rt_a}");

            // Present realm A's opaque refresh token to realm B (plain, with scope, and with resource).
            for extra in [
                vec![],
                vec![("scope", "profile")],
                vec![("scope", "admin")],
                vec![("resource", "https://evil.example")],
            ] {
                let mut form = vec![
                    ("grant_type", "refresh_token"),
                    ("client_id", gw_b.client_id.as_str()),
                    ("client_secret", gw_b.secret.as_str()),
                    ("refresh_token", rt_a.as_str()),
                ];
                form.extend(extra);
                let cross = server
                    .post(&format!("/realms/{other_realm}/protocol/openid-connect/token"))
                    .form(&form)
                    .await;
                assert_oauth_error(&cross, 400, "invalid_grant");
            }

            // Realm B must NOT have any exchanged_token_refreshed audit events leaked from realm A.
            let b_events = server
                .get(&format!(
                    "/realms/{other_realm}/seawatch/v1/security-events?event_types=exchanged_token_refreshed&limit=50"
                ))
                .add_header("Authorization", auth_header(&master))
                .await;
            assert_eq!(b_events.status_code(), 200, "{}", b_events.text());
            assert!(
                b_events.json::<Value>()["data"]
                    .as_array()
                    .expect("events array")
                    .is_empty(),
                "realm B must not receive audit events for realm A's refresh token"
            );

            // Realm A's opaque refresh token must still be unconsumed and valid in realm A.
            let ok_a = refresh_grant(&server, &gw_a, &rt_a, None, None).await;
            assert_eq!(ok_a.status_code(), 200, "{}", ok_a.text());
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test token_exchange_test -- --ignored"]
    fn exchanged_refresh_token_uses_distinct_wire_format_and_rejects_mismatches() {
        use ferriskey_core::domain::jwt::OpaqueRefreshToken;

        rt().block_on(async {
            // 1) JWT format: typ = "ExchangedRefresh", preserved on rotation, rejects mismatch.
            {
                let server = make_server();
                let gateway = create_client(&server, "gateway", true).await;
                let orders = create_client(&server, "orders", false).await;
                let policy_id = create_policy_with_refresh(
                    &server,
                    &gateway,
                    &orders,
                    &["openid", "profile"],
                    true,
                    false,
                    true,
                )
                .await;

                let grant = password_grant(&server, &gateway).await;
                let ordinary_rt = grant["refresh_token"]
                    .as_str()
                    .expect("ordinary refresh_token")
                    .to_string();
                assert_eq!(claims(&ordinary_rt)["typ"], json!("Refresh"));

                let subject_token = grant["access_token"].as_str().expect("access_token");
                let exchanged = exchange_for_refresh(
                    &server,
                    &gateway,
                    subject_token,
                    Some(&orders),
                    Some("profile"),
                    None,
                )
                .await;
                assert_eq!(exchanged.status_code(), 200, "{}", exchanged.text());
                let rt1 = exchanged.json::<Value>()["refresh_token"]
                    .as_str()
                    .expect("rt1")
                    .to_string();
                assert_eq!(claims(&rt1)["typ"], json!("ExchangedRefresh"));

                let r1 = refresh_grant(&server, &gateway, &rt1, None, None).await;
                assert_eq!(r1.status_code(), 200, "{}", r1.text());
                let rt2 = r1.json::<Value>()["refresh_token"]
                    .as_str()
                    .expect("rt2")
                    .to_string();
                assert_eq!(claims(&rt2)["typ"], json!("ExchangedRefresh"));

                // Mismatch A: ExchangedRefresh JWT whose DB row has no exchange context -> invalid_grant.
                let rt2_jti =
                    Uuid::parse_str(claims(&rt2)["jti"].as_str().expect("jti")).expect("uuid");
                sqlx::query(
                    "UPDATE refresh_tokens \
                     SET exchange_policy_id = NULL, exchange_audience = NULL, \
                         exchange_target_client_id = NULL, exchange_mode = NULL, exchange_act = NULL \
                     WHERE jti = $1",
                )
                .bind(rt2_jti)
                .execute(&shared_ctx().pool)
                .await
                .expect("clear exchange context");
                let mismatched_exchanged = refresh_grant(&server, &gateway, &rt2, None, None).await;
                assert_oauth_error(&mismatched_exchanged, 400, "invalid_grant");

                // Mismatch B: Ordinary Refresh JWT whose DB row has exchange context -> invalid_grant.
                let ordinary_jti =
                    Uuid::parse_str(claims(&ordinary_rt)["jti"].as_str().expect("jti"))
                        .expect("uuid");
                sqlx::query(
                    "UPDATE refresh_tokens \
                     SET exchange_policy_id = $2, exchange_audience = $3, \
                         exchange_target_client_id = $4, exchange_mode = 'impersonation' \
                     WHERE jti = $1",
                )
                .bind(ordinary_jti)
                .bind(Uuid::parse_str(&policy_id).expect("policy uuid"))
                .bind(&orders.client_id)
                .bind(Uuid::parse_str(&orders.uuid).expect("orders uuid"))
                .execute(&shared_ctx().pool)
                .await
                .expect("inject exchange context on ordinary jwt");
                let mismatched_ordinary =
                    refresh_grant(&server, &gateway, &ordinary_rt, None, None).await;
                assert_oauth_error(&mismatched_ordinary, 400, "invalid_grant");
            }

            // 2) Opaque format: "fkrx_" prefix, preserved on rotation, rejects prefix/row mismatch.
            {
                let server = make_opaque_server();
                let gateway = create_client(&server, "gateway", true).await;
                let orders = create_client(&server, "orders", false).await;
                create_policy_with_refresh(
                    &server,
                    &gateway,
                    &orders,
                    &["openid", "profile"],
                    true,
                    false,
                    true,
                )
                .await;

                let grant = password_grant(&server, &gateway).await;
                let ordinary_rt = grant["refresh_token"]
                    .as_str()
                    .expect("ordinary opaque refresh_token")
                    .to_string();
                assert!(ordinary_rt.starts_with("fkr_"), "{ordinary_rt}");

                let subject_token = grant["access_token"].as_str().expect("access_token");
                let exchanged = exchange_for_refresh(
                    &server,
                    &gateway,
                    subject_token,
                    Some(&orders),
                    Some("profile"),
                    None,
                )
                .await;
                assert_eq!(exchanged.status_code(), 200, "{}", exchanged.text());
                let rt1 = exchanged.json::<Value>()["refresh_token"]
                    .as_str()
                    .expect("rt1")
                    .to_string();
                assert!(rt1.starts_with("fkrx_"), "{rt1}");

                let r1 = refresh_grant(&server, &gateway, &rt1, None, None).await;
                assert_eq!(r1.status_code(), 200, "{}", r1.text());
                let rt2 = r1.json::<Value>()["refresh_token"]
                    .as_str()
                    .expect("rt2")
                    .to_string();
                assert!(rt2.starts_with("fkrx_"), "{rt2}");

                // Mismatch A: fkr_ token pointing to an exchanged row -> invalid_grant.
                let fake_ordinary = OpaqueRefreshToken::generate();
                let rt2_hash = rt2
                    .parse::<OpaqueRefreshToken>()
                    .expect("parse rt2")
                    .hash();
                sqlx::query("UPDATE refresh_tokens SET token_hash = $1 WHERE token_hash = $2")
                    .bind(fake_ordinary.hash().as_bytes())
                    .bind(rt2_hash.as_bytes())
                    .execute(&shared_ctx().pool)
                    .await
                    .expect("rebind exchanged row to fkr_ hash");
                let mismatch_a =
                    refresh_grant(&server, &gateway, fake_ordinary.as_str(), None, None).await;
                assert_oauth_error(&mismatch_a, 400, "invalid_grant");

                // Mismatch B: fkrx_ token pointing to an ordinary row -> invalid_grant.
                let fake_exchanged = OpaqueRefreshToken::generate_exchanged();
                let ordinary_hash = ordinary_rt
                    .parse::<OpaqueRefreshToken>()
                    .expect("parse ordinary")
                    .hash();
                sqlx::query("UPDATE refresh_tokens SET token_hash = $1 WHERE token_hash = $2")
                    .bind(fake_exchanged.hash().as_bytes())
                    .bind(ordinary_hash.as_bytes())
                    .execute(&shared_ctx().pool)
                    .await
                    .expect("rebind ordinary row to fkrx_ hash");
                let mismatch_b =
                    refresh_grant(&server, &gateway, fake_exchanged.as_str(), None, None).await;
                assert_oauth_error(&mismatch_b, 400, "invalid_grant");
            }
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test token_exchange_test -- --ignored"]
    fn opaque_policy_scope_narrowing_persists_without_scope_param_and_empty_intersection_fails() {
        rt().block_on(async {
            let server = make_opaque_server();
            let gateway = create_client(&server, "gateway", true).await;
            let orders = create_client(&server, "orders", false).await;
            let policy_id = create_policy_with_refresh(
                &server,
                &gateway,
                &orders,
                &["openid", "profile"],
                true,
                false,
                true,
            )
            .await;
            let policy_uuid = Uuid::parse_str(&policy_id).expect("policy uuid");

            let subject_token = subject_token_for(&server, &gateway).await;
            let exchanged = exchange_for_refresh(
                &server,
                &gateway,
                &subject_token,
                Some(&orders),
                Some("openid profile"),
                None,
            )
            .await;
            assert_eq!(exchanged.status_code(), 200, "{}", exchanged.text());
            let rt1 = exchanged.json::<Value>()["refresh_token"]
                .as_str()
                .expect("rt1")
                .to_string();
            assert!(rt1.starts_with("fkrx_"), "{rt1}");

            // Admin narrows policy allowed_scopes from "openid profile" to "profile".
            sqlx::query(
                "UPDATE token_exchange_policies SET allowed_scopes = 'profile' WHERE id = $1",
            )
            .bind(policy_uuid)
            .execute(&shared_ctx().pool)
            .await
            .expect("narrow policy scopes");

            // Refresh WITHOUT passing a scope parameter: must narrow to "profile",
            // return `scope` in the token response (RFC 6749 §5.1), and persist it.
            let r1 = refresh_grant(&server, &gateway, &rt1, None, None).await;
            assert_eq!(r1.status_code(), 200, "{}", r1.text());
            let r1_body: Value = r1.json();
            assert_eq!(r1_body["scope"], json!("profile"));
            assert_eq!(
                claims(r1_body["access_token"].as_str().expect("at2"))["scope"],
                json!("profile")
            );
            let rt2 = r1_body["refresh_token"].as_str().expect("rt2").to_string();
            assert!(rt2.starts_with("fkrx_"), "{rt2}");

            // Admin widens policy allowed_scopes back to "openid profile".
            sqlx::query(
                "UPDATE token_exchange_policies SET allowed_scopes = 'openid profile' WHERE id = $1",
            )
            .bind(policy_uuid)
            .execute(&shared_ctx().pool)
            .await
            .expect("re-widen policy scopes");

            // Subsequent refresh without scope MUST stay narrowed to "profile" (never restore "openid").
            let r2 = refresh_grant(&server, &gateway, &rt2, None, None).await;
            assert_eq!(r2.status_code(), 200, "{}", r2.text());
            let r2_body: Value = r2.json();
            assert_eq!(
                claims(r2_body["access_token"].as_str().expect("at3"))["scope"],
                json!("profile")
            );
            let rt3 = r2_body["refresh_token"].as_str().expect("rt3").to_string();
            assert!(rt3.starts_with("fkrx_"), "{rt3}");

            // Explicitly requesting "openid profile" on rt3 must fail.
            let widen = refresh_grant(&server, &gateway, &rt3, Some("openid profile"), None).await;
            assert_oauth_error(&widen, 400, "invalid_grant");

            // Narrow policy allowed_scopes to a disjoint set "email" -> empty intersection fails
            // with invalid_grant and logs an audit failure without consuming rt3.
            sqlx::query(
                "UPDATE token_exchange_policies SET allowed_scopes = 'email' WHERE id = $1",
            )
            .bind(policy_uuid)
            .execute(&shared_ctx().pool)
            .await
            .expect("disjoint policy scopes");

            let before_empty = list_security_events(&server, "exchanged_token_refreshed")
                .await
                .into_iter()
                .filter(|ev| {
                    ev["status"] == "failure"
                        && ev["details"]["policy_id"] == policy_id
                        && ev["details"]["reason"] == "invalid_scope"
                })
                .count();

            let empty_intersection = refresh_grant(&server, &gateway, &rt3, None, None).await;
            assert_oauth_error(&empty_intersection, 400, "invalid_grant");

            let after_empty = list_security_events(&server, "exchanged_token_refreshed")
                .await
                .into_iter()
                .filter(|ev| {
                    ev["status"] == "failure"
                        && ev["details"]["policy_id"] == policy_id
                        && ev["details"]["reason"] == "invalid_scope"
                })
                .count();
            assert_eq!(
                after_empty,
                before_empty + 1,
                "expected a new failed ExchangedTokenRefreshed audit event for empty scope intersection"
            );

            // Confirm rt3 was not consumed when refused for empty intersection.
            sqlx::query(
                "UPDATE token_exchange_policies SET allowed_scopes = 'profile' WHERE id = $1",
            )
            .bind(policy_uuid)
            .execute(&shared_ctx().pool)
            .await
            .expect("restore profile scope");
            let recovered = refresh_grant(&server, &gateway, &rt3, None, None).await;
            assert_eq!(recovered.status_code(), 200, "{}", recovered.text());
            assert_eq!(
                claims(recovered.json::<Value>()["access_token"].as_str().expect("at4"))["scope"],
                json!("profile")
            );
        });
    }
}
