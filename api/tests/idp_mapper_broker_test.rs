use std::{
    collections::HashMap,
    env,
    sync::{Arc, Mutex, OnceLock},
};

use axum::{
    Form, Json, Router,
    extract::State,
    routing::{get, post},
};
use axum_test::{TestResponse, TestServer};
use chrono::{Duration, Utc};
use ferriskey_api::{
    application::http::server::{app_state::AppState, http_server::router},
    args::Args,
};
use ferriskey_core::{
    application::create_service_with_secrets,
    domain::common::{
        DatabaseConfig, FerriskeyConfig, PasswordHashingCost, entities::StartupConfig,
        ports::CoreService,
    },
};
use ferriskey_security::jwt::algorithm::SigningAlgorithm;
use ferriskey_security::jwt::entities::JwtKeyPair;
use serde_json::{Value, json};
use sqlx::{Executor, PgPool};
use uuid::Uuid;

const CALLBACK: &str = "http://localhost/callback";
const KID: &str = "fake-idp-key";
const IDP_CLIENT_ID: &str = "fake-idp-client";

struct FakeIdp {
    issuer: String,
    encoding: jsonwebtoken::EncodingKey,
    jwks: Value,
    tokens: Mutex<HashMap<String, String>>,
    userinfo: Mutex<HashMap<String, Value>>,
}

impl FakeIdp {
    fn sign(&self, claims: &Value) -> String {
        let mut header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::RS256);
        header.kid = Some(KID.to_string());
        jsonwebtoken::encode(&header, claims, &self.encoding).expect("sign id_token")
    }

    fn offer(&self, subject: &str, extra: Value, userinfo_extra: Value) -> String {
        let mut claims = json!({
            "sub": subject,
            "iss": self.issuer,
            "aud": IDP_CLIENT_ID,
            "exp": (Utc::now() + Duration::minutes(5)).timestamp(),
            "iat": Utc::now().timestamp(),
        });
        for (name, value) in extra.as_object().expect("claims object") {
            claims[name] = value.clone();
        }
        let code = format!("code-{}", Uuid::new_v4().simple());
        let mut userinfo = json!({"sub": subject});
        for (name, value) in userinfo_extra.as_object().expect("userinfo object") {
            userinfo[name] = value.clone();
        }
        self.userinfo
            .lock()
            .expect("userinfo table")
            .insert(code.clone(), userinfo);
        self.tokens
            .lock()
            .expect("token table")
            .insert(code.clone(), self.sign(&claims));
        code
    }
}

async fn token_endpoint(
    State(idp): State<Arc<FakeIdp>>,
    Form(form): Form<HashMap<String, String>>,
) -> Result<Json<Value>, axum::http::StatusCode> {
    let code = form
        .get("code")
        .ok_or(axum::http::StatusCode::BAD_REQUEST)?;
    let id_token = idp
        .tokens
        .lock()
        .expect("token table")
        .get(code)
        .cloned()
        .ok_or(axum::http::StatusCode::BAD_REQUEST)?;
    Ok(Json(json!({
        "access_token": code,
        "token_type": "Bearer",
        "expires_in": 300,
        "id_token": id_token,
    })))
}

async fn userinfo_endpoint(
    State(idp): State<Arc<FakeIdp>>,
    headers: axum::http::HeaderMap,
) -> Result<Json<Value>, axum::http::StatusCode> {
    let token = headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .ok_or(axum::http::StatusCode::UNAUTHORIZED)?;
    idp.userinfo
        .lock()
        .expect("userinfo table")
        .get(token)
        .cloned()
        .map(Json)
        .ok_or(axum::http::StatusCode::UNAUTHORIZED)
}

async fn jwks_endpoint(State(idp): State<Arc<FakeIdp>>) -> Json<Value> {
    Json(idp.jwks.clone())
}

struct Harness {
    router: Router,
    pool: PgPool,
    realm: String,
    realm_id: Uuid,
    idp: Arc<FakeIdp>,
    base: String,
}

static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
static HARNESS: OnceLock<Harness> = OnceLock::new();

fn rt() -> &'static tokio::runtime::Runtime {
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("build shared runtime")
    })
}

fn env_or(key: &str, default: &str) -> String {
    env::var(key).unwrap_or_else(|_| default.to_string())
}

fn harness() -> &'static Harness {
    HARNESS.get_or_init(|| rt().block_on(boot()))
}

async fn boot() -> Harness {
    let (private_pem, public_pem) =
        JwtKeyPair::generate(SigningAlgorithm::Rs256).expect("generate rsa key");
    let key_pair = JwtKeyPair::from_pem(
        SigningAlgorithm::Rs256,
        &private_pem,
        &public_pem,
        None,
        Uuid::nil(),
        Uuid::nil(),
    )
    .expect("idp key pair");
    let public = serde_json::to_value(key_pair.to_jwk_key().expect("idp jwk"))
        .expect("serialize the idp jwk");

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind fake idp");
    let address = listener.local_addr().expect("fake idp address");
    let base = format!("http://{address}");
    let idp = Arc::new(FakeIdp {
        issuer: base.clone(),
        encoding: jsonwebtoken::EncodingKey::from_rsa_pem(private_pem.as_bytes())
            .expect("encoding key"),
        jwks: json!({"keys": [{
            "kty": "RSA", "use": "sig", "kid": KID, "alg": "RS256",
            "n": public["n"], "e": public["e"],
        }]}),
        tokens: Mutex::new(HashMap::new()),
        userinfo: Mutex::new(HashMap::new()),
    });
    let idp_router = Router::new()
        .route("/token", post(token_endpoint))
        .route("/jwks", get(jwks_endpoint))
        .route("/userinfo", get(userinfo_endpoint))
        .with_state(Arc::clone(&idp));
    tokio::spawn(async move {
        let _ = axum::serve(listener, idp_router).await;
    });

    let host = env_or("DATABASE_HOST", "localhost");
    let port: u16 = env_or("DATABASE_PORT", "5432").parse().expect("port");
    let name = env_or("DATABASE_NAME", "ferriskey");
    let user = env_or("DATABASE_USER", "ferriskey");
    let password = env_or("DATABASE_PASSWORD", "ferriskey");
    let schema = format!("idpmap_{}", Uuid::new_v4().simple());
    let url = format!("postgres://{user}:{password}@{host}:{port}/{name}");

    PgPool::connect(&url)
        .await
        .expect("connect admin pool")
        .execute(sqlx::query(sqlx::AssertSqlSafe(format!(
            "CREATE SCHEMA IF NOT EXISTS \"{schema}\""
        ))))
        .await
        .expect("create schema");
    let pool = PgPool::connect(&format!(
        "{url}?options=-c search_path={}",
        urlencoding::encode(&schema)
    ))
    .await
    .expect("connect schema pool");
    sqlx::migrate!("../core/migrations")
        .run(&pool)
        .await
        .expect("run migrations");

    let service = create_service_with_secrets(
        FerriskeyConfig {
            webhook_allow_private_endpoints: true,
            client_metadata_allow_private_endpoints: false,
            revocation_allow_private_endpoints: false,
            config_cache_ttl_seconds: 0,
            password_hashing: PasswordHashingCost::default(),
            refresh_token_format: Default::default(),
            refresh_token_commit: Default::default(),
            webapp_url: "http://localhost:5555".to_string(),
            database: DatabaseConfig {
                host,
                port,
                username: user,
                password,
                name,
                schema,
                max_connections: 50,
                min_connections: 2,
                statement_timeout: None,
            },
        },
        "",
    )
    .await
    .expect("create service");

    let realm = format!("idpmap-{}", Uuid::new_v4().simple());
    service
        .initialize_application(StartupConfig {
            webapp_url: "http://localhost:5555".to_string(),
            master_realm_name: realm.clone(),
            admin_username: "admin".to_string(),
            admin_password: "admin".to_string(),
            admin_email: "admin@test.local".to_string(),
            default_client_id: "ferriskey-admin".to_string(),
        })
        .await
        .expect("initialize application");

    let (realm_id,): (Uuid,) = sqlx::query_as("SELECT id FROM realms WHERE name = $1")
        .bind(&realm)
        .fetch_one(&pool)
        .await
        .expect("realm id");

    let state = AppState::new(Arc::new(Args::default()), service);
    Harness {
        router: router(state).expect("build router"),
        pool,
        realm,
        realm_id,
        idp,
        base,
    }
}

impl Harness {
    fn server(&self) -> TestServer {
        TestServer::new(self.router.clone()).expect("create test server")
    }

    fn path(&self, suffix: &str) -> String {
        format!("/realms/{}{suffix}", self.realm)
    }

    async fn admin_token(&self, server: &TestServer) -> String {
        let response = server
            .post(&self.path("/protocol/openid-connect/token"))
            .form(&[
                ("grant_type", "password"),
                ("client_id", "admin-cli"),
                ("username", "admin"),
                ("password", "admin"),
                ("scope", "openid"),
            ])
            .await;
        response.json::<Value>()["access_token"]
            .as_str()
            .expect("admin access_token")
            .to_string()
    }

    async fn provider(&self, server: &TestServer) -> (String, Uuid) {
        let token = self.admin_token(server).await;
        let alias = format!("idp-{}", Uuid::new_v4().simple());
        let response = server
            .post(&self.path("/identity-providers"))
            .authorization_bearer(&token)
            .json(&json!({
                "alias": alias,
                "provider_id": "oidc",
                "enabled": true,
                "display_name": "Fake upstream",
                "store_token": false,
                "add_read_token_role_on_create": false,
                "trust_email": false,
                "link_only": false,
                "config": {
                    "client_id": IDP_CLIENT_ID,
                    "client_secret": "fake-idp-secret",
                    "authorization_url": format!("{}/authorize", self.base),
                    "token_url": format!("{}/token", self.base),
                    "jwks_url": format!("{}/jwks", self.base),
                    "userinfo_url": format!("{}/userinfo", self.base),
                    "issuer": self.base,
                    "scopes": ["openid"],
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
        let (id,): (Uuid,) =
            sqlx::query_as("SELECT id FROM identity_providers WHERE realm_id = $1 AND alias = $2")
                .bind(self.realm_id)
                .bind(&alias)
                .fetch_one(&self.pool)
                .await
                .expect("provider id");
        (alias, id)
    }

    async fn public_client(&self) -> String {
        let id = Uuid::new_v4();
        let client_id = format!("public-{}", Uuid::new_v4().simple());
        let now = Utc::now().naive_utc();
        sqlx::query(
            r#"INSERT INTO clients
               (id, realm_id, name, client_id, secret, enabled, protocol, public_client,
                service_account_enabled, direct_access_grants_enabled, client_type,
                require_pkce, created_at, updated_at)
               VALUES ($1,$2,$3,$3,NULL,true,'openid-connect',true,false,false,'public',false,$4,$4)"#,
        )
        .bind(id)
        .bind(self.realm_id)
        .bind(&client_id)
        .bind(now)
        .execute(&self.pool)
        .await
        .expect("insert client");
        sqlx::query(
            "INSERT INTO redirect_uris (id, client_id, value, enabled) VALUES ($1,$2,$3,true)",
        )
        .bind(Uuid::new_v4())
        .bind(id)
        .bind(CALLBACK)
        .execute(&self.pool)
        .await
        .expect("insert redirect uri");
        client_id
    }

    async fn role(&self) -> Uuid {
        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO roles (id, name, realm_id) VALUES ($1, $2, $3)")
            .bind(id)
            .bind(format!("role-{}", id.simple()))
            .bind(self.realm_id)
            .execute(&self.pool)
            .await
            .expect("insert role");
        id
    }

    async fn mapper(
        &self,
        provider_id: Uuid,
        name: &str,
        mapper_type: &str,
        sync_mode: &str,
        config: Value,
    ) -> Uuid {
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO identity_provider_mappers \
             (id, identity_provider_id, realm_id, name, mapper_type, sync_mode, config) \
             VALUES ($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(id)
        .bind(provider_id)
        .bind(self.realm_id)
        .bind(name)
        .bind(mapper_type)
        .bind(sync_mode)
        .bind(config)
        .execute(&self.pool)
        .await
        .expect("insert mapper");
        id
    }

    async fn login(
        &self,
        server: &TestServer,
        alias: &str,
        client_id: &str,
        subject: &str,
        claims: Value,
    ) -> TestResponse {
        self.login_with_userinfo(server, alias, client_id, subject, claims, json!({}))
            .await
    }

    async fn login_with_userinfo(
        &self,
        server: &TestServer,
        alias: &str,
        client_id: &str,
        subject: &str,
        claims: Value,
        userinfo: Value,
    ) -> TestResponse {
        let started = server
            .get(&self.path(&format!("/broker/{alias}/login")))
            .add_query_param("client_id", client_id)
            .add_query_param("redirect_uri", CALLBACK)
            .add_query_param("state", "app-state")
            .await;
        assert_eq!(
            started.status_code(),
            302,
            "broker login: {}",
            started.text()
        );
        let location = started
            .headers()
            .get("location")
            .and_then(|value| value.to_str().ok())
            .expect("Location header")
            .to_string();
        let broker_state = location
            .split_once('?')
            .map(|(_, query)| query)
            .and_then(|query| {
                query
                    .split('&')
                    .find_map(|pair| pair.strip_prefix("state="))
            })
            .map(|state| {
                urlencoding::decode(state)
                    .expect("state is utf-8")
                    .into_owned()
            })
            .expect("broker state in Location");

        let code = self.idp.offer(subject, claims, userinfo);
        let callback = server
            .get(&self.path(&format!("/broker/{alias}/endpoint")))
            .add_query_param("code", &code)
            .add_query_param("state", &broker_state)
            .add_cookie(started.cookie("FERRISKEY_BROKER"))
            .await;
        assert_eq!(
            callback.status_code(),
            302,
            "broker callback: {}",
            callback.text()
        );
        assert!(
            callback
                .headers()
                .get("location")
                .and_then(|value| value.to_str().ok())
                .is_some_and(
                    |location| location.starts_with(CALLBACK) && location.contains("code=")
                ),
            "the login did not end with an authorization code"
        );
        callback
    }

    async fn user_of(&self, provider_id: Uuid, subject: &str) -> Uuid {
        sqlx::query_scalar(
            "SELECT user_id FROM identity_provider_links \
             WHERE identity_provider_id = $1 AND identity_provider_user_id = $2",
        )
        .bind(provider_id)
        .bind(subject)
        .fetch_one(&self.pool)
        .await
        .expect("linked user")
    }

    async fn holds_role(&self, user_id: Uuid, role_id: Uuid) -> bool {
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM user_role WHERE user_id = $1 AND role_id = $2",
        )
        .bind(user_id)
        .bind(role_id)
        .fetch_one(&self.pool)
        .await
        .expect("count roles");
        count > 0
    }

    async fn attribute(&self, user_id: Uuid, key: &str) -> Option<String> {
        sqlx::query_scalar("SELECT value FROM user_attributes WHERE user_id = $1 AND key = $2")
            .bind(user_id)
            .bind(key)
            .fetch_optional(&self.pool)
            .await
            .expect("read attribute")
    }

    async fn events(&self, provider_id: Uuid, event_type: &str) -> i64 {
        sqlx::query_scalar(
            "SELECT COUNT(*) FROM security_events WHERE realm_id = $1 AND event_type = $2 \
             AND details->>'identity_provider_id' = $3",
        )
        .bind(self.realm_id)
        .bind(event_type)
        .bind(provider_id.to_string())
        .fetch_one(&self.pool)
        .await
        .expect("count events")
    }
}

fn admin_role_config(role_id: Uuid) -> Value {
    json!({
        "conditions": [{"claim": "groups", "match": "contains", "value": "data-admins"}],
        "role_id": role_id,
    })
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test idp_mapper_broker_test -- --ignored"]
fn a_first_brokered_login_grants_the_role_of_a_matching_claim() {
    let h = harness();
    rt().block_on(async {
        let server = h.server();
        let (alias, provider_id) = h.provider(&server).await;
        let client = h.public_client().await;
        let role = h.role().await;
        h.mapper(
            provider_id,
            "admins",
            "claim-to-role",
            "import",
            admin_role_config(role),
        )
        .await;

        h.login(
            &server,
            &alias,
            &client,
            "sub-1",
            json!({"groups": ["a", "data-admins"]}),
        )
        .await;

        let user = h.user_of(provider_id, "sub-1").await;
        assert!(h.holds_role(user, role).await);
        assert_eq!(
            h.events(provider_id, "identity_provider_mapper_applied")
                .await,
            1
        );
    });
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test idp_mapper_broker_test -- --ignored"]
fn an_import_mapper_does_not_run_again_on_a_returning_login() {
    let h = harness();
    rt().block_on(async {
        let server = h.server();
        let (alias, provider_id) = h.provider(&server).await;
        let client = h.public_client().await;
        let role = h.role().await;
        h.mapper(
            provider_id,
            "admins",
            "claim-to-role",
            "import",
            admin_role_config(role),
        )
        .await;

        h.login(&server, &alias, &client, "sub-2", json!({"groups": ["a"]}))
            .await;
        h.login(
            &server,
            &alias,
            &client,
            "sub-2",
            json!({"groups": ["data-admins"]}),
        )
        .await;

        let user = h.user_of(provider_id, "sub-2").await;
        assert!(!h.holds_role(user, role).await);
    });
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test idp_mapper_broker_test -- --ignored"]
fn a_force_mapper_revokes_its_own_grant_when_the_claim_goes_away() {
    let h = harness();
    rt().block_on(async {
        let server = h.server();
        let (alias, provider_id) = h.provider(&server).await;
        let client = h.public_client().await;
        let role = h.role().await;
        h.mapper(
            provider_id,
            "admins",
            "claim-to-role",
            "force",
            admin_role_config(role),
        )
        .await;

        h.login(
            &server,
            &alias,
            &client,
            "sub-3",
            json!({"groups": ["data-admins"]}),
        )
        .await;
        let user = h.user_of(provider_id, "sub-3").await;
        assert!(h.holds_role(user, role).await);

        h.login(&server, &alias, &client, "sub-3", json!({"groups": ["a"]}))
            .await;

        assert!(!h.holds_role(user, role).await);
    });
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test idp_mapper_broker_test -- --ignored"]
fn a_claim_to_attribute_mapper_writes_the_user_attribute() {
    let h = harness();
    rt().block_on(async {
        let server = h.server();
        let (alias, provider_id) = h.provider(&server).await;
        let client = h.public_client().await;
        h.mapper(
            provider_id,
            "department",
            "claim-to-attribute",
            "import",
            json!({"claim": "department", "attribute": "department"}),
        )
        .await;

        h.login(
            &server,
            &alias,
            &client,
            "sub-4",
            json!({"department": "finance"}),
        )
        .await;

        let user = h.user_of(provider_id, "sub-4").await;
        assert_eq!(
            h.attribute(user, "department").await.as_deref(),
            Some("finance")
        );
    });
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test idp_mapper_broker_test -- --ignored"]
fn a_mapper_whose_role_was_deleted_does_not_block_the_login() {
    let h = harness();
    rt().block_on(async {
        let server = h.server();
        let (alias, provider_id) = h.provider(&server).await;
        let client = h.public_client().await;
        let missing_role = Uuid::new_v4();
        h.mapper(
            provider_id,
            "admins",
            "claim-to-role",
            "import",
            admin_role_config(missing_role),
        )
        .await;

        h.login(
            &server,
            &alias,
            &client,
            "sub-5",
            json!({"groups": ["data-admins"]}),
        )
        .await;

        let user = h.user_of(provider_id, "sub-5").await;
        assert!(!h.holds_role(user, missing_role).await);
        assert_eq!(
            h.events(provider_id, "identity_provider_mapper_failed")
                .await,
            1
        );
    });
}

#[test]
#[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-api --test idp_mapper_broker_test -- --ignored"]
fn a_claim_present_only_in_userinfo_drives_a_claim_to_role_mapper() {
    let h = harness();
    rt().block_on(async {
        let server = h.server();
        let (alias, provider_id) = h.provider(&server).await;
        let client = h.public_client().await;
        let role = h.role().await;
        h.mapper(
            provider_id,
            "admins",
            "claim-to-role",
            "import",
            admin_role_config(role),
        )
        .await;

        h.login_with_userinfo(
            &server,
            &alias,
            &client,
            "sub-6",
            json!({"email": "u6@example.com", "email_verified": true}),
            json!({"groups": ["a", "data-admins"]}),
        )
        .await;

        let user = h.user_of(provider_id, "sub-6").await;
        assert!(h.holds_role(user, role).await);
    });
}
