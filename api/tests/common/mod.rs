#![allow(dead_code)]

pub mod mtls;

use ferriskey_core::domain::common::PasswordHashingCost;
use std::{
    env,
    net::SocketAddr,
    sync::{Arc, Mutex, OnceLock},
};

use axum::Router;
use axum::extract::ConnectInfo;
use axum_test::TestServer;
use ferriskey_api::{
    application::http::server::{
        app_state::AppState,
        http_server::router,
        tls::{Listener, listeners},
    },
    args::{Args, ClientCertificateArgs, ServerArgs, TlsClientAuth},
};
use ferriskey_api_core::client_certificate::CertificateSource;
use ferriskey_core::{
    application::{create_service_with_login_throttle, create_service_with_secrets},
    domain::common::{
        DatabaseConfig, FerriskeyConfig, RefreshTokenCommit, RefreshTokenFormat,
        entities::StartupConfig, ports::CoreService,
    },
};
use serde_json::{Value, json};
use sqlx::{Executor, PgPool};
use uuid::Uuid;

pub const ADMIN_USERNAME: &str = "admin";
pub const ADMIN_PASSWORD: &str = "admin";
pub const ADMIN_CLIENT_ID: &str = "admin-cli";
pub const CALLBACK: &str = "http://localhost/callback";

pub struct TestApp {
    router: Mutex<Router>,
    pub realm: String,
    pub realm_id: Uuid,
    pub pool: PgPool,
    database: DatabaseConfig,
    config_cache_ttl_seconds: u64,
}

static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
static APP: OnceLock<TestApp> = OnceLock::new();
static CACHED_APP: OnceLock<TestApp> = OnceLock::new();
static FORWARDED_APP: OnceLock<TestApp> = OnceLock::new();
static SEALED_APP: OnceLock<TestApp> = OnceLock::new();
static OPAQUE_APP: OnceLock<TestApp> = OnceLock::new();
static OPAQUE_APP_JWT_VIEW: OnceLock<TestApp> = OnceLock::new();
static CACHED_OPAQUE_APP: OnceLock<TestApp> = OnceLock::new();
static ASYNC_COMMIT_OPAQUE_APP: OnceLock<TestApp> = OnceLock::new();

static MTLS_APP: OnceLock<TestApp> = OnceLock::new();
static MTLS_OPAQUE_APP: OnceLock<TestApp> = OnceLock::new();
static DIRECT_TLS_APP: OnceLock<TestApp> = OnceLock::new();

pub const PUBLIC_URL: &str = "https://auth.test";
pub const MTLS_PUBLIC_URL: &str = "https://mtls.auth.test";
pub const CLIENT_CERT_HEADER: &str = "client-cert";
pub const CLIENT_CERT_PORT: u16 = 3334;
pub const TRUSTED_PROXY: &str = "10.0.0.7:41000";
pub const UNTRUSTED_PEER: &str = "203.0.113.9:41000";

pub const SEALING_KEYS: &str = "kid-a:AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=";

pub fn rt() -> &'static tokio::runtime::Runtime {
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("build shared runtime")
    })
}

pub fn app() -> &'static TestApp {
    APP.get_or_init(|| boot_blocking(0, false, false))
}

pub fn cached_app() -> &'static TestApp {
    CACHED_APP.get_or_init(|| boot_blocking(60, true, false))
}

pub fn forwarded_app() -> &'static TestApp {
    FORWARDED_APP.get_or_init(|| boot_blocking(0, false, true))
}

pub fn opaque_app() -> &'static TestApp {
    OPAQUE_APP.get_or_init(|| boot_with(0, false, false, "", RefreshTokenFormat::Opaque))
}

pub fn jwt_view_of_opaque_app() -> &'static TestApp {
    let opaque = opaque_app();
    OPAQUE_APP_JWT_VIEW.get_or_init(|| {
        let sibling = opaque.sibling(RefreshTokenFormat::Jwt);
        match tokio::runtime::Handle::try_current() {
            Ok(handle) => tokio::task::block_in_place(|| handle.block_on(sibling)),
            Err(_) => rt().block_on(sibling),
        }
    })
}

/// The realm of [`opaque_app`], served by an instance whose refresh tokens skip waiting for the
/// disk.
pub fn async_commit_opaque_app() -> &'static TestApp {
    let opaque = opaque_app();
    ASYNC_COMMIT_OPAQUE_APP.get_or_init(|| {
        let sibling = opaque.sibling_with(RefreshTokenFormat::Opaque, RefreshTokenCommit::Async);
        match tokio::runtime::Handle::try_current() {
            Ok(handle) => tokio::task::block_in_place(|| handle.block_on(sibling)),
            Err(_) => rt().block_on(sibling),
        }
    })
}

pub fn cached_opaque_app() -> &'static TestApp {
    CACHED_OPAQUE_APP.get_or_init(|| boot_with(60, true, false, "", RefreshTokenFormat::Opaque))
}

pub fn sealed_app() -> &'static TestApp {
    SEALED_APP.get_or_init(|| boot_sealed_blocking(SEALING_KEYS))
}

fn reading_client_certificates() -> ServerArgs {
    ServerArgs {
        public_url: Some(PUBLIC_URL.to_string()),
        mtls_public_url: Some(MTLS_PUBLIC_URL.to_string()),
        client_certificate: Some(ClientCertificateArgs {
            header: CLIENT_CERT_HEADER.parse().expect("header name"),
            trusted_proxies: vec!["10.0.0.0/8".parse().expect("trusted network")],
            port: CLIENT_CERT_PORT,
        }),
        ..ServerArgs::default()
    }
}

pub fn certificate_header_listeners() -> Vec<Listener> {
    listeners(&reading_client_certificates())
}

pub fn mtls_app() -> &'static TestApp {
    MTLS_APP
        .get_or_init(|| boot_server(reading_client_certificates(), RefreshTokenFormat::default()))
}

pub fn mtls_opaque_app() -> &'static TestApp {
    MTLS_OPAQUE_APP
        .get_or_init(|| boot_server(reading_client_certificates(), RefreshTokenFormat::Opaque))
}

pub fn direct_tls_app() -> &'static TestApp {
    DIRECT_TLS_APP.get_or_init(|| {
        boot_server(
            ServerArgs {
                tls_client_auth: TlsClientAuth::Request,
                ..ServerArgs::default()
            },
            RefreshTokenFormat::default(),
        )
    })
}

fn boot_blocking(
    config_cache_ttl_seconds: u64,
    seed_default_scopes: bool,
    trust_forwarded_for: bool,
) -> TestApp {
    boot_with(
        config_cache_ttl_seconds,
        seed_default_scopes,
        trust_forwarded_for,
        "",
        RefreshTokenFormat::default(),
    )
}

fn boot_sealed_blocking(secrets_encryption_keys: &str) -> TestApp {
    boot_with(
        0,
        false,
        false,
        secrets_encryption_keys,
        RefreshTokenFormat::default(),
    )
}

/// A fresh instance whose master realm is named `master`, as in production:
/// realm creation and realm import look the master realm up by that name.
pub async fn master_instance(secrets_encryption_keys: &str) -> TestApp {
    TestApp::boot(
        0,
        false,
        ServerArgs::default(),
        secrets_encryption_keys,
        RefreshTokenFormat::default(),
        Some("master"),
    )
    .await
}

pub fn boot_server_with_args(server: ServerArgs) -> TestApp {
    boot_server(server, RefreshTokenFormat::default())
}

fn boot_server(server: ServerArgs, refresh_token_format: RefreshTokenFormat) -> TestApp {
    block_on_boot(TestApp::boot(
        0,
        false,
        server,
        "",
        refresh_token_format,
        None,
    ))
}

fn block_on_boot(boot: impl Future<Output = TestApp>) -> TestApp {
    match tokio::runtime::Handle::try_current() {
        Ok(handle) => tokio::task::block_in_place(|| handle.block_on(boot)),
        Err(_) => rt().block_on(boot),
    }
}

fn boot_with(
    config_cache_ttl_seconds: u64,
    seed_default_scopes: bool,
    trust_forwarded_for: bool,
    secrets_encryption_keys: &str,
    refresh_token_format: RefreshTokenFormat,
) -> TestApp {
    block_on_boot(TestApp::boot(
        config_cache_ttl_seconds,
        seed_default_scopes,
        ServerArgs {
            trust_forwarded_for,
            ..ServerArgs::default()
        },
        secrets_encryption_keys,
        refresh_token_format,
        None,
    ))
}

fn env_or(key: &str, default: &str) -> String {
    env::var(key).unwrap_or_else(|_| default.to_string())
}

fn env_u16_or(key: &str, default: u16) -> u16 {
    env::var(key)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

impl TestApp {
    async fn boot(
        config_cache_ttl_seconds: u64,
        seed_default_scopes: bool,
        server: ServerArgs,
        secrets_encryption_keys: &str,
        refresh_token_format: RefreshTokenFormat,
        master_realm: Option<&str>,
    ) -> TestApp {
        let host = env_or("DATABASE_HOST", "localhost");
        let port = env_u16_or("DATABASE_PORT", 5432);
        let name = env_or("DATABASE_NAME", "ferriskey");
        let user = env_or("DATABASE_USER", "ferriskey");
        let password = env_or("DATABASE_PASSWORD", "ferriskey");
        let schema = format!("oidc_{}", Uuid::new_v4().simple());
        let base = format!("postgres://{user}:{password}@{host}:{port}/{name}");

        PgPool::connect(&base)
            .await
            .expect("connect admin pool")
            .execute(sqlx::query(sqlx::AssertSqlSafe(format!(
                "CREATE SCHEMA IF NOT EXISTS \"{schema}\""
            ))))
            .await
            .expect("create schema");

        let pool = PgPool::connect(&format!(
            "{base}?options=-c search_path={}",
            urlencoding::encode(&schema)
        ))
        .await
        .expect("connect schema pool");

        sqlx::migrate!("../core/migrations")
            .run(&pool)
            .await
            .expect("run migrations");

        let database = DatabaseConfig {
            host,
            port,
            username: user,
            password,
            name,
            schema,
            max_connections: 100,
            min_connections: 5,
            statement_timeout: None,
        };

        let service = create_service_with_login_throttle(
            FerriskeyConfig {
                webhook_allow_private_endpoints: false,
                client_metadata_allow_private_endpoints: false,
                revocation_allow_private_endpoints: server.client_certificate.is_some(),
                config_cache_ttl_seconds,
                password_hashing: PasswordHashingCost::default(),
                refresh_token_format,
                refresh_token_commit: Default::default(),
                webapp_url: "http://localhost:5555".to_string(),
                database: database.clone(),
            },
            secrets_encryption_keys,
            server.login_throttle_config(),
        )
        .await
        .expect("create service");

        let realm = master_realm
            .map(str::to_owned)
            .unwrap_or_else(|| format!("oidc-{}", Uuid::new_v4().simple()));
        service
            .initialize_application(StartupConfig {
                webapp_url: "http://localhost:5555".to_string(),
                master_realm_name: realm.clone(),
                admin_username: ADMIN_USERNAME.to_string(),
                admin_password: ADMIN_PASSWORD.to_string(),
                admin_email: "admin@test.local".to_string(),
                default_client_id: "ferriskey-admin".to_string(),
            })
            .await
            .expect("initialize application");

        if seed_default_scopes {
            service
                .run_data_migrations()
                .await
                .expect("seed the default client scopes");
        }

        let (realm_id,): (Uuid,) = sqlx::query_as("SELECT id FROM realms WHERE name = $1")
            .bind(&realm)
            .fetch_one(&pool)
            .await
            .expect("fetch realm id");

        let args = Args {
            server,
            ..Args::default()
        };
        let state = AppState::new(Arc::new(args), service);
        let router = router(state).expect("build router");

        TestApp {
            router: Mutex::new(router),
            realm,
            realm_id,
            pool,
            database,
            config_cache_ttl_seconds,
        }
    }

    pub async fn sibling(&self, refresh_token_format: RefreshTokenFormat) -> TestApp {
        self.sibling_with(refresh_token_format, RefreshTokenCommit::default())
            .await
    }

    pub async fn sibling_with(
        &self,
        refresh_token_format: RefreshTokenFormat,
        refresh_token_commit: RefreshTokenCommit,
    ) -> TestApp {
        self.sibling_configured(refresh_token_format, refresh_token_commit, false)
            .await
    }

    pub async fn sibling_reaching_private_endpoints(&self) -> TestApp {
        self.sibling_configured(
            RefreshTokenFormat::default(),
            RefreshTokenCommit::default(),
            true,
        )
        .await
    }

    pub async fn sibling_with_server(&self, server: ServerArgs) -> TestApp {
        let service = create_service_with_login_throttle(
            FerriskeyConfig {
                webhook_allow_private_endpoints: false,
                client_metadata_allow_private_endpoints: false,
                revocation_allow_private_endpoints: server.client_certificate.is_some(),
                config_cache_ttl_seconds: self.config_cache_ttl_seconds,
                password_hashing: PasswordHashingCost::default(),
                refresh_token_format: RefreshTokenFormat::default(),
                refresh_token_commit: RefreshTokenCommit::default(),
                webapp_url: "http://localhost:5555".to_string(),
                database: DatabaseConfig {
                    max_connections: 10,
                    min_connections: 1,
                    statement_timeout: None,
                    ..self.database.clone()
                },
            },
            "",
            server.login_throttle_config(),
        )
        .await
        .expect("create sibling service");

        let args = Args {
            server,
            ..Args::default()
        };
        let state = AppState::new(Arc::new(args), service);
        TestApp {
            router: Mutex::new(router(state).expect("build router")),
            realm: self.realm.clone(),
            realm_id: self.realm_id,
            pool: self.pool.clone(),
            database: self.database.clone(),
            config_cache_ttl_seconds: self.config_cache_ttl_seconds,
        }
    }

    async fn sibling_configured(
        &self,
        refresh_token_format: RefreshTokenFormat,
        refresh_token_commit: RefreshTokenCommit,
        allow_private_endpoints: bool,
    ) -> TestApp {
        let service = create_service_with_secrets(
            FerriskeyConfig {
                webhook_allow_private_endpoints: allow_private_endpoints,
                client_metadata_allow_private_endpoints: false,
                revocation_allow_private_endpoints: false,
                config_cache_ttl_seconds: self.config_cache_ttl_seconds,
                password_hashing: PasswordHashingCost::default(),
                refresh_token_format,
                refresh_token_commit,
                webapp_url: "http://localhost:5555".to_string(),
                database: DatabaseConfig {
                    max_connections: 10,
                    min_connections: 1,
                    statement_timeout: None,
                    ..self.database.clone()
                },
            },
            "",
        )
        .await
        .expect("create sibling service");

        let state = AppState::new(Arc::new(Args::default()), service);
        TestApp {
            router: Mutex::new(router(state).expect("build router")),
            realm: self.realm.clone(),
            realm_id: self.realm_id,
            pool: self.pool.clone(),
            database: self.database.clone(),
            config_cache_ttl_seconds: self.config_cache_ttl_seconds,
        }
    }

    /// The same instance, with the realm helpers pointed at another realm.
    pub fn realm_view(&self, realm: &str, realm_id: Uuid) -> TestApp {
        TestApp {
            router: Mutex::new(self.router.lock().expect("router mutex poisoned").clone()),
            realm: realm.to_string(),
            realm_id,
            pool: self.pool.clone(),
            database: self.database.clone(),
            config_cache_ttl_seconds: self.config_cache_ttl_seconds,
        }
    }

    pub fn server(&self) -> TestServer {
        let router = self.router.lock().expect("router mutex poisoned").clone();
        TestServer::new(router).expect("create test server")
    }

    pub fn router(&self) -> Router {
        self.router.lock().expect("router mutex poisoned").clone()
    }

    pub fn router_reached_from(&self, peer: &str) -> Router {
        let peer: SocketAddr = peer.parse().expect("peer address");

        self.router().layer(axum::Extension(ConnectInfo(peer)))
    }

    pub fn server_reached_from(&self, peer: &str) -> TestServer {
        let router = self
            .router_reached_from(peer)
            .layer(axum::Extension(CertificateSource::ForwardedHeader));

        TestServer::new(router).expect("create test server")
    }

    pub fn main_port_reached_from(&self, peer: &str) -> TestServer {
        TestServer::new(self.router_reached_from(peer)).expect("create test server")
    }

    pub fn path(&self, suffix: &str) -> String {
        format!("/realms/{}{suffix}", self.realm)
    }

    pub fn oidc(&self, endpoint: &str) -> String {
        self.path(&format!("/protocol/openid-connect/{endpoint}"))
    }

    pub async fn client(&self, spec: ClientSpec) -> SeededClient {
        self.client_in(self.realm_id, spec).await
    }

    pub async fn create_realm(&self) -> (String, Uuid) {
        let id = Uuid::new_v4();
        let name = format!("other-{}", Uuid::new_v4().simple());
        sqlx::query(
            "INSERT INTO realms (id, name, created_at, updated_at) VALUES ($1, $2, NOW(), NOW())",
        )
        .bind(id)
        .bind(&name)
        .execute(&self.pool)
        .await
        .expect("insert realm");
        sqlx::query("INSERT INTO realm_settings (id, realm_id) VALUES ($1, $2)")
            .bind(Uuid::new_v4())
            .bind(id)
            .execute(&self.pool)
            .await
            .expect("insert realm settings");
        (name, id)
    }

    pub async fn client_in(&self, realm_id: Uuid, spec: ClientSpec) -> SeededClient {
        let id = Uuid::new_v4();
        let client_id = format!("{}-{}", spec.prefix, Uuid::new_v4().simple());
        let now = chrono::Utc::now().naive_utc();
        let client_type = if spec.public {
            "public"
        } else {
            "confidential"
        };

        sqlx::query(
            r#"INSERT INTO clients
               (id, realm_id, name, client_id, secret, enabled, protocol, public_client,
                service_account_enabled, direct_access_grants_enabled, client_type,
                require_pkce, created_at, updated_at)
               VALUES ($1,$2,$3,$3,$4,$5,'openid-connect',$6,$7,$8,$9,$10,$11,$11)"#,
        )
        .bind(id)
        .bind(realm_id)
        .bind(&client_id)
        .bind(spec.secret.as_deref())
        .bind(spec.enabled)
        .bind(spec.public)
        .bind(spec.service_account)
        .bind(spec.direct_access)
        .bind(client_type)
        .bind(spec.require_pkce)
        .bind(now)
        .execute(&self.pool)
        .await
        .expect("insert client");

        for uri in &spec.redirect_uris {
            sqlx::query(
                "INSERT INTO redirect_uris (id, client_id, value, enabled) VALUES ($1,$2,$3,true)",
            )
            .bind(Uuid::new_v4())
            .bind(id)
            .bind(uri)
            .execute(&self.pool)
            .await
            .expect("insert redirect uri");
        }

        SeededClient {
            id,
            client_id,
            secret: spec.secret,
        }
    }

    pub async fn set_allowed_resources(&self, resources: &[&str]) {
        let resources: Vec<String> = resources.iter().map(ToString::to_string).collect();
        sqlx::query("UPDATE realm_settings SET allowed_resources = $1 WHERE realm_id = $2")
            .bind(resources)
            .bind(self.realm_id)
            .execute(&self.pool)
            .await
            .expect("set allowed resources");
    }

    pub async fn ensure_client_scope(&self, name: &str) {
        let now = chrono::Utc::now().naive_utc();
        sqlx::query(
            "INSERT INTO client_scopes (id, realm_id, name, protocol, default_scope_type, created_at, updated_at)
             SELECT $1, $2, $3, 'openid-connect', 'none', $4, $4
             WHERE NOT EXISTS (SELECT 1 FROM client_scopes WHERE realm_id = $2 AND name = $3)",
        )
        .bind(Uuid::new_v4())
        .bind(self.realm_id)
        .bind(name)
        .bind(now)
        .execute(&self.pool)
        .await
        .expect("ensure client scope");
    }

    pub async fn set_registration_toggles(&self, dcr_enabled: bool, cimd_enabled: bool) {
        sqlx::query(
            "UPDATE realm_settings SET dcr_enabled = $1, cimd_enabled = $2 WHERE realm_id = $3",
        )
        .bind(dcr_enabled)
        .bind(cimd_enabled)
        .bind(self.realm_id)
        .execute(&self.pool)
        .await
        .expect("set registration toggles");
    }

    pub async fn set_user_registration(&self, enabled: bool) {
        sqlx::query("UPDATE realm_settings SET user_registration_enabled = $1 WHERE realm_id = $2")
            .bind(enabled)
            .bind(self.realm_id)
            .execute(&self.pool)
            .await
            .expect("set user registration");
    }

    pub async fn set_client_enabled(&self, client: &SeededClient, enabled: bool) {
        sqlx::query("UPDATE clients SET enabled = $1 WHERE id = $2")
            .bind(enabled)
            .bind(client.id)
            .execute(&self.pool)
            .await
            .expect("toggle client");
    }

    pub async fn add_post_logout_redirect_uri(&self, client: &SeededClient, uri: &str) {
        let now = chrono::Utc::now().naive_utc();
        sqlx::query(
            "INSERT INTO post_logout_redirect_uris (id, client_id, value, enabled, created_at, updated_at) VALUES ($1,$2,$3,true,$4,$4)",
        )
        .bind(Uuid::new_v4())
        .bind(client.id)
        .bind(uri)
        .bind(now)
        .execute(&self.pool)
        .await
        .expect("insert post logout redirect uri");
    }

    pub async fn set_id_token_lifetime(&self, client: &SeededClient, seconds: i32) {
        sqlx::query("UPDATE clients SET id_token_lifetime_secs = $1 WHERE id = $2")
            .bind(seconds)
            .bind(client.id)
            .execute(&self.pool)
            .await
            .expect("set id token lifetime");
    }

    pub async fn bind_service_account(&self, server: &TestServer, client: &SeededClient) {
        let user = self.user(server, "Service-Account-Passw0rd!").await;
        sqlx::query("UPDATE users SET client_id = $1 WHERE id = $2::uuid")
            .bind(client.id)
            .bind(&user.id)
            .execute(&self.pool)
            .await
            .expect("bind service account user");
    }

    pub async fn admin_token(&self, server: &TestServer) -> String {
        password_grant(
            server,
            self,
            ADMIN_CLIENT_ID,
            None,
            ADMIN_USERNAME,
            ADMIN_PASSWORD,
        )
        .await
        .json::<Value>()["access_token"]
            .as_str()
            .expect("admin access_token")
            .to_string()
    }

    pub async fn user(&self, server: &TestServer, password: &str) -> SeededUser {
        let token = self.admin_token(server).await;
        let username = format!("u-{}", Uuid::new_v4().simple());

        let created = server
            .post(&self.path("/users"))
            .authorization_bearer(&token)
            .json(&json!({
                "username": username,
                "firstname": "Test",
                "lastname": "User",
                "email": format!("{username}@ferriskey.test"),
                "email_verified": true,
            }))
            .await;
        assert_eq!(
            created.status_code(),
            200,
            "create user: {}",
            created.text()
        );
        let id = created.json::<Value>()["data"]["id"]
            .as_str()
            .expect("created user id")
            .to_string();

        let reset = server
            .put(&self.path(&format!("/users/{id}/reset-password")))
            .authorization_bearer(&token)
            .json(&json!({
                "value": password,
                "temporary": false,
                "credential_type": "password",
            }))
            .await;
        assert_eq!(reset.status_code(), 200, "reset password: {}", reset.text());

        SeededUser {
            id,
            username,
            password: password.to_string(),
        }
    }
}

pub struct ClientSpec {
    pub prefix: &'static str,
    pub public: bool,
    pub secret: Option<String>,
    pub enabled: bool,
    pub service_account: bool,
    pub direct_access: bool,
    pub require_pkce: bool,
    pub redirect_uris: Vec<String>,
}

impl ClientSpec {
    pub fn public() -> Self {
        Self {
            prefix: "public",
            public: true,
            secret: None,
            enabled: true,
            service_account: false,
            direct_access: false,
            require_pkce: false,
            redirect_uris: vec![CALLBACK.to_string()],
        }
    }

    pub fn confidential() -> Self {
        Self {
            prefix: "confidential",
            public: false,
            secret: Some(format!("secret-{}", Uuid::new_v4().simple())),
            ..Self::public()
        }
    }

    pub fn with_direct_access(mut self) -> Self {
        self.direct_access = true;
        self
    }

    pub fn with_service_account(mut self) -> Self {
        self.service_account = true;
        self
    }

    pub fn with_required_pkce(mut self) -> Self {
        self.require_pkce = true;
        self
    }
}

pub struct SeededClient {
    pub id: Uuid,
    pub client_id: String,
    pub secret: Option<String>,
}

pub struct SeededUser {
    pub id: String,
    pub username: String,
    pub password: String,
}

pub async fn authorize(
    server: &TestServer,
    app: &TestApp,
    client_id: &str,
    extra: &[(&str, &str)],
) -> axum_test::TestResponse {
    let mut request = server
        .get(&app.oidc("auth"))
        .add_query_param("response_type", "code")
        .add_query_param("client_id", client_id)
        .add_query_param("redirect_uri", CALLBACK)
        .add_query_param("scope", "openid");
    for (key, value) in extra {
        request = request.add_query_param(key, value);
    }
    request.await
}

pub async fn sign_in_for_code(
    server: &TestServer,
    app: &TestApp,
    client_id: &str,
    username: &str,
    password: &str,
    extra: &[(&str, &str)],
) -> String {
    let url = sign_in_for_redirect(server, app, client_id, username, password, extra).await;
    query_param(&url, "code").expect("authorization code in redirect")
}

pub async fn sign_in_for_redirect(
    server: &TestServer,
    app: &TestApp,
    client_id: &str,
    username: &str,
    password: &str,
    extra: &[(&str, &str)],
) -> String {
    let authorized = authorize(server, app, client_id, extra).await;
    assert_eq!(
        authorized.status_code(),
        302,
        "authorize: {}",
        authorized.text()
    );
    let session = authorized.cookie("FERRISKEY_SESSION");

    let authenticated = server
        .post(&app.path("/login-actions/authenticate"))
        .add_cookie(session)
        .add_query_param("client_id", client_id)
        .json(&json!({ "username": username, "password": password }))
        .await;
    assert_eq!(
        authenticated.status_code(),
        200,
        "authenticate: {}",
        authenticated.text()
    );

    authenticated.json::<Value>()["url"]
        .as_str()
        .expect("redirect url")
        .to_string()
}

pub fn query_param(url: &str, key: &str) -> Option<String> {
    let query = url.split_once('?')?.1;
    let query = query.split('#').next().unwrap_or(query);
    query.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        (k == key).then(|| {
            urlencoding::decode(v)
                .map(|s| s.into_owned())
                .unwrap_or_default()
        })
    })
}

pub async fn exchange_code(
    server: &TestServer,
    app: &TestApp,
    client: &SeededClient,
    code: &str,
    extra: &[(&str, &str)],
) -> axum_test::TestResponse {
    let mut form: Vec<(&str, &str)> = vec![
        ("grant_type", "authorization_code"),
        ("client_id", client.client_id.as_str()),
        ("code", code),
        ("redirect_uri", CALLBACK),
    ];
    if let Some(secret) = client.secret.as_deref() {
        form.push(("client_secret", secret));
    }
    form.extend_from_slice(extra);
    server.post(&app.oidc("token")).form(&form).await
}

pub async fn password_grant(
    server: &TestServer,
    app: &TestApp,
    client_id: &str,
    client_secret: Option<&str>,
    username: &str,
    password: &str,
) -> axum_test::TestResponse {
    let mut form: Vec<(&str, &str)> = vec![
        ("grant_type", "password"),
        ("client_id", client_id),
        ("username", username),
        ("password", password),
        ("scope", "openid"),
    ];
    if let Some(secret) = client_secret {
        form.push(("client_secret", secret));
    }
    server.post(&app.oidc("token")).form(&form).await
}

pub async fn refresh(
    server: &TestServer,
    app: &TestApp,
    client_id: &str,
    client_secret: Option<&str>,
    refresh_token: &str,
) -> axum_test::TestResponse {
    let mut form: Vec<(&str, &str)> = vec![
        ("grant_type", "refresh_token"),
        ("client_id", client_id),
        ("refresh_token", refresh_token),
    ];
    if let Some(secret) = client_secret {
        form.push(("client_secret", secret));
    }
    server.post(&app.oidc("token")).form(&form).await
}

pub async fn introspect(
    server: &TestServer,
    app: &TestApp,
    client: &SeededClient,
    token: &str,
) -> Value {
    let response = server
        .post(&app.oidc("token/introspect"))
        .form(&[
            ("client_id", client.client_id.as_str()),
            (
                "client_secret",
                client.secret.as_deref().unwrap_or_default(),
            ),
            ("token", token),
        ])
        .await;
    assert_eq!(
        response.status_code(),
        200,
        "introspect: {}",
        response.text()
    );
    response.json()
}

pub fn decode_unverified(jwt: &str) -> Value {
    use base64::Engine;
    let payload = jwt.split('.').nth(1).expect("jwt payload segment");
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload)
        .expect("base64url payload");
    serde_json::from_slice(&bytes).expect("json payload")
}

pub async fn client_credentials(
    server: &TestServer,
    app: &TestApp,
    client: &SeededClient,
) -> axum_test::TestResponse {
    let mut form: Vec<(&str, &str)> = vec![
        ("grant_type", "client_credentials"),
        ("client_id", client.client_id.as_str()),
    ];
    if let Some(secret) = client.secret.as_deref() {
        form.push(("client_secret", secret));
    }
    server.post(&app.oidc("token")).form(&form).await
}
