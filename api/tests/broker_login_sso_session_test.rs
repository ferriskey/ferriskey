mod common;

#[cfg(test)]
mod tests {
    use axum::{
        Json, Router,
        routing::{get, post},
    };
    use axum_extra::extract::cookie::Cookie;
    use axum_test::{TestResponse, TestServer};
    use serde_json::{Value, json};
    use tokio::net::TcpListener;
    use uuid::Uuid;

    use crate::common::{
        CALLBACK, ClientSpec, SeededClient, TestApp, app, authorize, decode_unverified,
        exchange_code, query_param, rt,
    };

    async fn upstream_provider() -> String {
        let subject = format!("upstream-{}", Uuid::new_v4().simple());
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind the upstream provider");
        let address = listener
            .local_addr()
            .expect("address of the upstream provider");
        let router = Router::new()
            .route(
                "/token",
                post(|| async {
                    Json(json!({
                        "access_token": "upstream-access-token",
                        "token_type": "Bearer",
                    }))
                }),
            )
            .route(
                "/userinfo",
                get(move || {
                    let subject = subject.clone();
                    async move {
                        Json(json!({
                            "sub": subject,
                            "email": format!("{subject}@idp.example"),
                            "email_verified": true,
                        }))
                    }
                }),
            );
        tokio::spawn(async move {
            axum::serve(listener, router)
                .await
                .expect("serve the upstream provider");
        });
        format!("http://{address}")
    }

    async fn identity_provider(app: &TestApp, server: &TestServer) -> String {
        let upstream = upstream_provider().await;
        let token = app.admin_token(server).await;
        let alias = format!("idp-{}", Uuid::new_v4().simple());
        let response = server
            .post(&app.path("/identity-providers"))
            .add_header("Authorization", format!("Bearer {token}"))
            .json(&json!({
                "alias": alias,
                "provider_id": "oidc",
                "enabled": true,
                "display_name": "Continue with the upstream provider",
                "store_token": false,
                "add_read_token_role_on_create": false,
                "trust_email": false,
                "link_only": false,
                "config": {
                    "client_id": "upstream-client",
                    "client_secret": "upstream-secret",
                    "authorization_url": "https://idp.example/authorize",
                    "token_url": format!("{upstream}/token"),
                    "userinfo_url": format!("{upstream}/userinfo"),
                    "scopes": ["openid", "email"],
                    "use_pkce": false,
                },
            }))
            .await;
        assert_eq!(
            response.status_code(),
            201,
            "create identity provider: {}",
            response.text()
        );
        alias
    }

    fn location_of(response: &TestResponse) -> String {
        response
            .headers()
            .get("location")
            .expect("Location header")
            .to_str()
            .expect("Location is utf-8")
            .to_string()
    }

    struct ProviderLogin {
        broker_state: String,
        cookies: Vec<Cookie<'static>>,
    }

    async fn start_provider_login(
        app: &TestApp,
        server: &TestServer,
        alias: &str,
        client: &SeededClient,
        state: &str,
    ) -> ProviderLogin {
        start_provider_login_asking(app, server, alias, client, state, &[]).await
    }

    async fn start_provider_login_asking(
        app: &TestApp,
        server: &TestServer,
        alias: &str,
        client: &SeededClient,
        state: &str,
        asked: &[(&str, &str)],
    ) -> ProviderLogin {
        let request: Vec<(&str, &str)> = [("state", state)]
            .into_iter()
            .chain(asked.iter().copied())
            .collect();
        let authorized = authorize(server, app, &client.client_id, &request).await;
        assert_eq!(
            authorized.status_code(),
            302,
            "authorize: {}",
            authorized.text()
        );
        let login = authorized.cookie("FERRISKEY_SESSION");

        let provider = server
            .get(&app.path(&format!("/broker/{alias}/login")))
            .add_query_param("client_id", &client.client_id)
            .add_query_param("redirect_uri", CALLBACK)
            .add_query_param("state", state)
            .add_cookie(login.clone())
            .await;
        assert_eq!(
            provider.status_code(),
            302,
            "the provider button did not redirect: {}",
            provider.text()
        );

        ProviderLogin {
            broker_state: query_param(&location_of(&provider), "state")
                .expect("broker state in Location"),
            cookies: [Some(login), provider.maybe_cookie("FERRISKEY_BROKER")]
                .into_iter()
                .flatten()
                .collect(),
        }
    }

    async fn provider_callback(
        app: &TestApp,
        server: &TestServer,
        alias: &str,
        broker_state: &str,
        cookies: &[Cookie<'static>],
    ) -> TestResponse {
        let mut request = server
            .get(&app.path(&format!("/broker/{alias}/endpoint")))
            .add_query_param("code", "upstream-code")
            .add_query_param("state", broker_state);
        for cookie in cookies {
            request = request.add_cookie(cookie.clone());
        }
        request.await
    }

    async fn sign_in_through_provider(
        app: &TestApp,
        server: &TestServer,
        alias: &str,
        client: &SeededClient,
        state: &str,
    ) -> TestResponse {
        let login = start_provider_login(app, server, alias, client, state).await;
        let callback =
            provider_callback(app, server, alias, &login.broker_state, &login.cookies).await;
        assert_eq!(
            callback.status_code(),
            302,
            "the provider callback did not redirect: {}",
            callback.text()
        );
        callback
    }

    fn sso_cookie_of(callback: &TestResponse) -> Cookie<'static> {
        callback
            .maybe_cookie("FERRISKEY_SSO")
            .expect("a brokered login hands the browser a FERRISKEY_SSO cookie")
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test broker_login_sso_session_test -- --ignored"]
    fn a_brokered_login_hands_the_browser_an_sso_session_cookie() {
        rt().block_on(async {
            let app = app().sibling_reaching_private_endpoints().await;
            let server = app.server();
            let alias = identity_provider(&app, &server).await;
            let client = app.client(ClientSpec::public()).await;

            let callback =
                sign_in_through_provider(&app, &server, &alias, &client, "state-1").await;

            let location = location_of(&callback);
            assert!(
                location.starts_with(CALLBACK),
                "the callback sends the browser back to the client: {location}"
            );
            assert!(
                query_param(&location, "code").is_some(),
                "the redirect carries an authorization code: {location}"
            );
            assert!(!sso_cookie_of(&callback).value().is_empty());
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test broker_login_sso_session_test -- --ignored"]
    fn the_authorization_after_a_brokered_login_is_answered_from_its_session() {
        rt().block_on(async {
            let app = app().sibling_reaching_private_endpoints().await;
            let server = app.server();
            let alias = identity_provider(&app, &server).await;
            let client = app.client(ClientSpec::public()).await;
            let callback =
                sign_in_through_provider(&app, &server, &alias, &client, "state-1").await;

            let again = server
                .get(&app.oidc("auth"))
                .add_query_param("response_type", "code")
                .add_query_param("client_id", &client.client_id)
                .add_query_param("redirect_uri", CALLBACK)
                .add_query_param("scope", "openid")
                .add_query_param("state", "state-2")
                .add_cookie(sso_cookie_of(&callback))
                .await;

            let location = location_of(&again);
            assert!(
                location.starts_with(CALLBACK),
                "the session answers the request, the login page does not show again: {location}"
            );
            assert!(
                query_param(&location, "code").is_some(),
                "the redirect carries an authorization code: {location}"
            );
            assert_eq!(query_param(&location, "state").as_deref(), Some("state-2"));
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test broker_login_sso_session_test -- --ignored"]
    fn the_code_of_a_brokered_login_is_exchanged_in_the_session_the_login_opened() {
        rt().block_on(async {
            let app = app().sibling_reaching_private_endpoints().await;
            let server = app.server();
            let alias = identity_provider(&app, &server).await;
            let client = app.client(ClientSpec::public()).await;
            let callback =
                sign_in_through_provider(&app, &server, &alias, &client, "state-1").await;
            let code = query_param(&location_of(&callback), "code").expect("authorization code");
            let (opened,): (Option<Uuid>,) =
                sqlx::query_as("SELECT user_session_id FROM auth_sessions WHERE code = $1")
                    .bind(&code)
                    .fetch_one(&app.pool)
                    .await
                    .expect("auth session of the code");
            let opened = opened.expect("the code is bound to the session the login opened");

            let tokens = exchange_code(&server, &app, &client, &code, &[]).await;
            assert_eq!(
                tokens.status_code(),
                200,
                "exchange the code: {}",
                tokens.text()
            );

            let claims = decode_unverified(
                tokens.json::<Value>()["access_token"]
                    .as_str()
                    .expect("access_token"),
            );
            assert_eq!(claims["sid"].as_str(), Some(opened.to_string().as_str()));
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test broker_login_sso_session_test -- --ignored"]
    fn a_callback_opened_in_another_browser_is_refused_and_leaves_the_login_usable() {
        rt().block_on(async {
            let app = app().sibling_reaching_private_endpoints().await;
            let server = app.server();
            let alias = identity_provider(&app, &server).await;
            let client = app.client(ClientSpec::public()).await;
            let login = start_provider_login(&app, &server, &alias, &client, "state-1").await;

            let elsewhere =
                provider_callback(&app, &server, &alias, &login.broker_state, &[]).await;

            assert_eq!(elsewhere.status_code(), 400, "{}", elsewhere.text());
            assert!(
                elsewhere.maybe_cookie("FERRISKEY_SSO").is_none(),
                "a browser that did not start the login gets no session"
            );

            let own =
                provider_callback(&app, &server, &alias, &login.broker_state, &login.cookies).await;
            assert_eq!(own.status_code(), 302, "{}", own.text());
            assert!(own.maybe_cookie("FERRISKEY_SSO").is_some());
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test broker_login_sso_session_test -- --ignored"]
    fn a_callback_is_refused_in_a_browser_that_started_another_login() {
        rt().block_on(async {
            let app = app().sibling_reaching_private_endpoints().await;
            let server = app.server();
            let alias = identity_provider(&app, &server).await;
            let client = app.client(ClientSpec::public()).await;
            let planted = start_provider_login(&app, &server, &alias, &client, "state-1").await;
            let victim = start_provider_login(&app, &server, &alias, &client, "state-2").await;

            let callback = provider_callback(
                &app,
                &server,
                &alias,
                &planted.broker_state,
                &victim.cookies,
            )
            .await;

            assert_eq!(callback.status_code(), 400, "{}", callback.text());
            assert!(callback.maybe_cookie("FERRISKEY_SSO").is_none());
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test broker_login_sso_session_test -- --ignored"]
    fn a_finished_login_leaves_the_binding_of_a_login_started_meanwhile() {
        rt().block_on(async {
            let app = app().sibling_reaching_private_endpoints().await;
            let server = app.server();
            let alias = identity_provider(&app, &server).await;
            let client = app.client(ClientSpec::public()).await;
            let first = start_provider_login(&app, &server, &alias, &client, "state-1").await;
            let second = start_provider_login(&app, &server, &alias, &client, "state-2").await;

            let finished =
                provider_callback(&app, &server, &alias, &first.broker_state, &first.cookies).await;

            assert_eq!(finished.status_code(), 302, "{}", finished.text());
            assert!(
                finished.maybe_cookie("FERRISKEY_BROKER").is_none(),
                "the callback does not touch the binding cookie the browser holds"
            );

            let later =
                provider_callback(&app, &server, &alias, &second.broker_state, &second.cookies)
                    .await;
            assert_eq!(later.status_code(), 302, "{}", later.text());
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test broker_login_sso_session_test -- --ignored"]
    fn an_upstream_error_sent_from_another_browser_does_not_cancel_the_login() {
        rt().block_on(async {
            let app = app().sibling_reaching_private_endpoints().await;
            let server = app.server();
            let alias = identity_provider(&app, &server).await;
            let client = app.client(ClientSpec::public()).await;
            let login = start_provider_login(&app, &server, &alias, &client, "state-1").await;

            let elsewhere = server
                .get(&app.path(&format!("/broker/{alias}/endpoint")))
                .add_query_param("error", "access_denied")
                .add_query_param("state", &login.broker_state)
                .await;
            assert_eq!(elsewhere.status_code(), 400, "{}", elsewhere.text());

            let own =
                provider_callback(&app, &server, &alias, &login.broker_state, &login.cookies).await;
            assert_eq!(own.status_code(), 302, "{}", own.text());
        });
    }

    const OTP_SECRET: &str = "JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP";

    fn totp_code_for(secret_base32: &str) -> String {
        use hmac::{Hmac, KeyInit, Mac};
        use sha1::Sha1;

        let secret = base32::decode(base32::Alphabet::Rfc4648 { padding: false }, secret_base32)
            .expect("the enrolled secret decodes as base32");
        let counter = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system time after the unix epoch")
            .as_secs()
            / 30;

        let mut mac = Hmac::<Sha1>::new_from_slice(&secret).expect("hmac accepts any key length");
        mac.update(&counter.to_be_bytes());
        let digest = mac.finalize().into_bytes();

        let offset = (digest[19] & 0x0f) as usize;
        let truncated = ((digest[offset] as u32 & 0x7f) << 24)
            | ((digest[offset + 1] as u32) << 16)
            | ((digest[offset + 2] as u32) << 8)
            | (digest[offset + 3] as u32);

        format!("{:06}", truncated % 1_000_000)
    }

    async fn grant_otp_to_the_user_of(app: &TestApp, code: &str) {
        let (user_id,): (Uuid,) =
            sqlx::query_as("SELECT user_id FROM auth_sessions WHERE code = $1")
                .bind(code)
                .fetch_one(&app.pool)
                .await
                .expect("the user the code was issued to");

        sqlx::query(
            "INSERT INTO credentials (id, credential_type, user_id, secret_data, credential_data, user_label)
             VALUES ($1, 'otp', $2, $3, '{}'::jsonb, 'test-authenticator')",
        )
        .bind(Uuid::new_v4())
        .bind(user_id)
        .bind(OTP_SECRET)
        .execute(&app.pool)
        .await
        .expect("insert the OTP credential");
    }

    async fn enrol_otp_for_the_provider_user(
        app: &TestApp,
        server: &TestServer,
        alias: &str,
        client: &SeededClient,
    ) {
        let first = sign_in_through_provider(app, server, alias, client, "state-enrol").await;
        let code = query_param(&location_of(&first), "code").expect("authorization code");
        grant_otp_to_the_user_of(app, &code).await;
    }

    fn cookie_named(cookies: &[Cookie<'static>], name: &str) -> Cookie<'static> {
        cookies
            .iter()
            .find(|cookie| cookie.name() == name)
            .unwrap_or_else(|| panic!("the browser holds a {name} cookie"))
            .clone()
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test broker_login_sso_session_test -- --ignored"]
    fn ghsa_8rr8_cchv_m6vv_a_brokered_login_of_an_otp_holder_stops_at_the_otp_challenge() {
        rt().block_on(async {
            let app = app().sibling_reaching_private_endpoints().await;
            let server = app.server();
            let alias = identity_provider(&app, &server).await;
            let client = app.client(ClientSpec::public()).await;
            enrol_otp_for_the_provider_user(&app, &server, &alias, &client).await;

            let login = start_provider_login(&app, &server, &alias, &client, "state-1").await;
            let callback =
                provider_callback(&app, &server, &alias, &login.broker_state, &login.cookies).await;

            assert_eq!(callback.status_code(), 302, "{}", callback.text());
            let location = location_of(&callback);
            assert!(
                location.contains(&format!("/realms/{}/authentication/otp?", app.realm)),
                "the browser is sent to the OTP challenge: {location}"
            );
            assert_eq!(
                query_param(&location, "code"),
                None,
                "no authorization code before the OTP is answered: {location}"
            );
            assert_eq!(
                query_param(&location, "client_id").as_deref(),
                Some(client.client_id.as_str())
            );
            assert!(
                callback.maybe_cookie("FERRISKEY_SSO").is_none(),
                "no session opens before the OTP is answered"
            );
            assert!(
                callback.maybe_cookie("FERRISKEY_LOGIN_ACTION").is_some(),
                "the browser gets the step token of the challenge"
            );
            let session: Uuid = cookie_named(&login.cookies, "FERRISKEY_SESSION")
                .value()
                .parse()
                .expect("the session cookie names the login");
            let (code, opened): (Option<String>, Option<Uuid>) =
                sqlx::query_as("SELECT code, user_session_id FROM auth_sessions WHERE id = $1")
                    .bind(session)
                    .fetch_one(&app.pool)
                    .await
                    .expect("the login the callback resumed");
            assert_eq!((code, opened), (None, None));
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test broker_login_sso_session_test -- --ignored"]
    fn ghsa_8rr8_cchv_m6vv_answering_the_otp_finishes_the_brokered_login_with_two_factors() {
        rt().block_on(async {
            let app = app().sibling_reaching_private_endpoints().await;
            let server = app.server();
            let alias = identity_provider(&app, &server).await;
            let client = app.client(ClientSpec::public()).await;
            enrol_otp_for_the_provider_user(&app, &server, &alias, &client).await;
            let login = start_provider_login(&app, &server, &alias, &client, "state-1").await;
            let callback =
                provider_callback(&app, &server, &alias, &login.broker_state, &login.cookies).await;

            let challenge = server
                .post(&app.path("/login-actions/challenge-otp"))
                .add_header(
                    "Cookie",
                    format!(
                        "FERRISKEY_SESSION={}; FERRISKEY_LOGIN_ACTION={}",
                        cookie_named(&login.cookies, "FERRISKEY_SESSION").value(),
                        callback.cookie("FERRISKEY_LOGIN_ACTION").value()
                    ),
                )
                .json(&json!({ "code": totp_code_for(OTP_SECRET) }))
                .await;

            assert_eq!(challenge.status_code(), 200, "{}", challenge.text());
            assert!(challenge.maybe_cookie("FERRISKEY_SSO").is_some());
            let url = challenge.json::<Value>()["url"]
                .as_str()
                .expect("the redirect back to the client")
                .to_string();
            assert!(url.starts_with(CALLBACK), "{url}");
            assert_eq!(query_param(&url, "state").as_deref(), Some("state-1"));
            let code = query_param(&url, "code").expect("authorization code");
            let tokens = exchange_code(&server, &app, &client, &code, &[]).await;
            assert_eq!(tokens.status_code(), 200, "{}", tokens.text());
            let claims = decode_unverified(
                tokens.json::<Value>()["id_token"]
                    .as_str()
                    .expect("id_token"),
            );
            assert_eq!(claims["acr"].as_str(), Some("2"), "{claims}");
            assert!(
                claims["amr"]
                    .as_array()
                    .is_some_and(|amr| amr.iter().any(|value| value == "otp")),
                "{claims}"
            );
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test broker_login_sso_session_test -- --ignored"]
    fn ghsa_8rr8_cchv_m6vv_a_brokered_login_asked_for_two_factors_is_sent_to_enrol() {
        rt().block_on(async {
            let app = app().sibling_reaching_private_endpoints().await;
            let server = app.server();
            let alias = identity_provider(&app, &server).await;
            let client = app.client(ClientSpec::public()).await;

            let login = start_provider_login_asking(
                &app,
                &server,
                &alias,
                &client,
                "state-1",
                &[("acr_values", "2")],
            )
            .await;
            let callback =
                provider_callback(&app, &server, &alias, &login.broker_state, &login.cookies).await;

            assert_eq!(callback.status_code(), 302, "{}", callback.text());
            let location = location_of(&callback);
            assert!(
                location.ends_with(&format!(
                    "/realms/{}/authentication/required-action?execution=CONFIGURE_OTP",
                    app.realm
                )),
                "the browser is sent to enrol a second factor: {location}"
            );
            assert!(callback.maybe_cookie("FERRISKEY_SSO").is_none());
            assert!(callback.maybe_cookie("FERRISKEY_LOGIN_ACTION").is_some());
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test broker_login_sso_session_test -- --ignored"]
    fn ghsa_8rr8_cchv_m6vv_a_single_factor_session_no_longer_answers_for_an_otp_holder() {
        rt().block_on(async {
            let app = app().sibling_reaching_private_endpoints().await;
            let server = app.server();
            let alias = identity_provider(&app, &server).await;
            let client = app.client(ClientSpec::public()).await;
            let callback =
                sign_in_through_provider(&app, &server, &alias, &client, "state-1").await;
            let code = query_param(&location_of(&callback), "code").expect("authorization code");
            grant_otp_to_the_user_of(&app, &code).await;

            let again = server
                .get(&app.oidc("auth"))
                .add_query_param("response_type", "code")
                .add_query_param("client_id", &client.client_id)
                .add_query_param("redirect_uri", CALLBACK)
                .add_query_param("scope", "openid")
                .add_query_param("state", "state-2")
                .add_cookie(sso_cookie_of(&callback))
                .await;

            assert_eq!(again.status_code(), 302, "{}", again.text());
            let location = location_of(&again);
            assert!(
                !location.starts_with(CALLBACK),
                "a session without a second factor sends the OTP holder to sign in again: {location}"
            );
            assert_eq!(query_param(&location, "code"), None, "{location}");
        });
    }

    #[test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test broker_login_sso_session_test -- --ignored"]
    fn ghsa_8rr8_cchv_m6vv_a_single_factor_code_is_refused_once_the_account_has_an_otp() {
        rt().block_on(async {
            let app = app().sibling_reaching_private_endpoints().await;
            let server = app.server();
            let alias = identity_provider(&app, &server).await;
            let client = app.client(ClientSpec::public()).await;
            let callback =
                sign_in_through_provider(&app, &server, &alias, &client, "state-1").await;
            let code = query_param(&location_of(&callback), "code").expect("authorization code");
            grant_otp_to_the_user_of(&app, &code).await;

            let tokens = exchange_code(&server, &app, &client, &code, &[]).await;

            assert_eq!(
                tokens.status_code(),
                400,
                "a login without a second factor gets no tokens for an OTP holder"
            );
            assert_eq!(
                tokens.json::<Value>()["error"].as_str(),
                Some("invalid_grant"),
                "{}",
                tokens.text()
            );
        });
    }
}
