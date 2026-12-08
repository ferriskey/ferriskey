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
        let authorized = authorize(server, app, &client.client_id, &[("state", state)]).await;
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
}
