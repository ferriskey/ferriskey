#![allow(deprecated)]

use std::{
    fmt::Display,
    net::IpAddr,
    num::{NonZeroU32, NonZeroU64, NonZeroUsize},
    path::PathBuf,
    time::Duration,
};

use axum::http::HeaderName;
use clap::{Parser, Subcommand, ValueEnum};
use ferriskey_core::domain::common::{
    DatabaseConfig, FerriskeyConfig, PasswordHashingCost, RefreshTokenCommit, RefreshTokenFormat,
    rate_limit::{
        LOGIN_THROTTLE_BASE_DELAY_SECONDS, LOGIN_THROTTLE_FAILURE_THRESHOLD,
        LOGIN_THROTTLE_MAX_DELAY_LIMIT_SECONDS, LOGIN_THROTTLE_MAX_DELAY_SECONDS,
        LOGIN_THROTTLE_MAX_WINDOW_SECONDS, LOGIN_THROTTLE_WINDOW_SECONDS, LoginThrottleConfig,
        MAX_TRACKED_ADDRESSES,
    },
};
use url::Url;

use crate::client_certificate::TrustedNetwork;

#[derive(Debug, Clone, Copy, ValueEnum, Default, PartialEq, Eq)]
pub enum RefreshTokenFormatArg {
    #[default]
    Jwt,
    Opaque,
}

impl From<RefreshTokenFormatArg> for RefreshTokenFormat {
    fn from(value: RefreshTokenFormatArg) -> Self {
        match value {
            RefreshTokenFormatArg::Jwt => RefreshTokenFormat::Jwt,
            RefreshTokenFormatArg::Opaque => RefreshTokenFormat::Opaque,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum, Default, PartialEq, Eq)]
pub enum RefreshTokenCommitArg {
    #[default]
    Durable,
    Async,
}

impl From<RefreshTokenCommitArg> for RefreshTokenCommit {
    fn from(value: RefreshTokenCommitArg) -> Self {
        match value {
            RefreshTokenCommitArg::Durable => RefreshTokenCommit::Durable,
            RefreshTokenCommitArg::Async => RefreshTokenCommit::Async,
        }
    }
}

#[derive(Debug, Clone, ValueEnum, Default)]
#[deprecated]
pub enum Environment {
    #[default]
    Development,
    Production,
}

impl From<String> for Environment {
    fn from(value: String) -> Self {
        match value.as_str() {
            "development" => Environment::Development,
            "production" => Environment::Production,
            _ => Environment::Development, // Default to Development if unknown
        }
    }
}

impl Display for Environment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Environment::Development => write!(f, "development"),
            Environment::Production => write!(f, "production"),
        }
    }
}

#[derive(Debug, Clone, Subcommand)]
pub enum Command {
    /// Generate the OpenAPI specification and print it to stdout (or a file).
    /// Does not require a running database.
    GenApi {
        /// Write the spec to this file instead of stdout
        #[arg(short, long, value_name = "FILE")]
        output: Option<PathBuf>,
    },
}

#[derive(Debug, Clone, Parser)]
#[command(about, version)]
pub struct Args {
    #[command(flatten)]
    pub admin: AdminArgs,
    #[command(flatten)]
    pub db: DatabaseArgs,
    #[arg(
        short,
        long,
        env,
        long_help = "The environment to run the application in",
        default_value_t = Environment::Development,
    )]
    pub env: Environment,
    #[command(flatten)]
    pub log: LogArgs,
    #[command(flatten)]
    pub server: ServerArgs,
    #[arg(
        long,
        env,
        default_value = "http://localhost:5555",
        long_help = "The url to the webapp to use"
    )]
    pub webapp_url: String,

    #[arg(
        long,
        env = "WEBAPP_URL_FROM_REQUEST",
        default_value_t = false,
        long_help = "Build the webapp links (login and consent pages, emailed links, WebAuthn origin) from the scheme and Host of each request, like the issuer, instead of WEBAPP_URL. For one deployment that serves several hostnames, each with the webapp at / and the API under SERVER_ROOT_PATH. The scheme is https when X-Forwarded-Proto is https, so the proxy must set or overwrite that header. Requires WEBAPP_ALLOWED_HOSTS: the server refuses to start without it, and a request whose Host is missing, repeated, not ASCII or not allowed is refused with 400. A passkey stays bound to the host it was registered on. WEBAPP_URL is still used to seed the admin console at start-up."
    )]
    pub webapp_url_from_request: bool,

    #[arg(
        long,
        env = "WEBAPP_ALLOWED_HOSTS",
        num_args = 0..,
        value_delimiter = ',',
        long_help = "Hosts the webapp is served on when WEBAPP_URL_FROM_REQUEST is on, comma-separated. Each entry is host, host:port, or *.domain where * stands for exactly one label (*.example.com matches acme.example.com, not example.com nor a.b.example.com). Case and one trailing dot are ignored; an entry without a port only matches the scheme's default port. Required when WEBAPP_URL_FROM_REQUEST is on: links are built from the Host header, so an unlisted host could otherwise put an attacker's address in password reset and magic link emails."
    )]
    pub webapp_allowed_hosts: Vec<String>,

    #[arg(
        long,
        env = "WEBHOOK_ALLOW_PRIVATE_ENDPOINTS",
        default_value_t = false,
        long_help = "Allow webhook endpoints to resolve to loopback or private addresses. For local development only — never enable this in production. Link-local addresses stay refused regardless."
    )]
    pub webhook_allow_private_endpoints: bool,

    #[arg(
        long,
        env = "CLIENT_METADATA_ALLOW_PRIVATE_ENDPOINTS",
        default_value_t = false,
        long_help = "Allow client metadata documents to be fetched over http from loopback or private addresses. For tests only — never enable this in production. Link-local addresses stay refused regardless."
    )]
    pub client_metadata_allow_private_endpoints: bool,
    #[arg(
        long,
        env = "REVOCATION_ALLOW_PRIVATE_ENDPOINTS",
        default_value_t = false,
        long_help = "Allow the CRL and OCSP sources of a trust anchor to resolve to loopback or private addresses. Turn it on when the certificate authority publishes revocation on an internal network. Leave it off when realm administrators are not trusted with the network FerrisKey runs in: they choose these addresses. Link-local and cloud metadata addresses stay refused regardless."
    )]
    pub revocation_allow_private_endpoints: bool,
    #[arg(
        long = "config-cache-ttl-seconds",
        env = "CONFIG_CACHE_TTL_SECONDS",
        default_value_t = 5,
        long_help = "How long an instance keeps a realm, its settings and a client in memory before reading them again (seconds). Writes made through the API invalidate the entry immediately on the instance that handled them; other instances see them after this delay. It also bounds how long the client credentials grant keeps using a service account's state, roles and groups: a change to them, on any instance, reaches new tokens only after this delay. 0 disables the cache."
    )]
    pub config_cache_ttl_seconds: u64,
    #[arg(
        long = "refresh-token-format",
        env = "REFRESH_TOKEN_FORMAT",
        value_enum,
        default_value_t = RefreshTokenFormatArg::Jwt,
        long_help = "Format of newly issued refresh tokens: `jwt` (RS256 JWT) or `opaque` (`fkr_` + 32 random bytes, only its SHA-256 is stored). Both formats are accepted from this version on. Enable `opaque` only once every replica runs a version that accepts it, and do not roll back below that version while opaque tokens are live: an older binary refuses them and their holders must sign in again."
    )]
    pub refresh_token_format: RefreshTokenFormatArg,
    #[arg(
        long = "refresh-token-commit",
        env = "REFRESH_TOKEN_COMMIT",
        value_enum,
        default_value_t = RefreshTokenCommitArg::Durable,
        long_help = "Whether issuing and rotating a refresh token waits for the database to write its commit to disk: `durable` (default) or `async`. `async` removes a disk flush from every refresh, which cuts its tail latency. Its cost: a database crash can lose the last rotations, so each token consumed by a lost rotation works once more and its successor no longer does. Revocations always wait for the disk. `async` opens up to DATABASE_MAX_CONNECTIONS more connections to the database."
    )]
    pub refresh_token_commit: RefreshTokenCommitArg,
    #[arg(
        long = "password-hash-memory-kib",
        env = "PASSWORD_HASH_MEMORY_KIB",
        default_value_t = 7168,
        long_help = "Memory cost of a new Argon2id password hash, in KiB. Verification reads the cost from the stored hash, so this only changes new hashes; a login whose stored hash used another cost is rehashed with this one. Refused below the OWASP floor at startup."
    )]
    pub password_hash_memory_kib: u32,
    #[arg(
        long = "password-hash-iterations",
        env = "PASSWORD_HASH_ITERATIONS",
        default_value_t = 5,
        long_help = "Number of Argon2id iterations of a new password hash. Refused below the OWASP floor at startup."
    )]
    pub password_hash_iterations: u32,
    #[arg(
        long = "password-hash-parallelism",
        env = "PASSWORD_HASH_PARALLELISM",
        default_value_t = 1,
        long_help = "Parallelism degree of a new Argon2id password hash."
    )]
    pub password_hash_parallelism: u32,
    #[arg(
        long = "password-hash-memory-budget-mib",
        env = "PASSWORD_HASH_MEMORY_BUDGET_MIB",
        default_value_t = 256,
        long_help = "Memory the instance lets Argon2 use at once across every password hash and verification in flight, in MiB. A request beyond the budget waits for memory to free up instead of allocating; one hash dearer than the budget runs alone. Must hold at least one hash of PASSWORD_HASH_MEMORY_KIB."
    )]
    pub password_hash_memory_budget_mib: u32,
    #[arg(
        long = "secrets-encryption-keys",
        env = "SECRETS_ENCRYPTION_KEYS",
        hide_env_values = true,
        default_value = "",
        long_help = "Keys that seal the secrets kept in the database (realm signing keys, TOTP seeds, SMTP passwords, client secrets, identity provider secrets, LDAP bind passwords, webhook secrets), written id:base64 and separated by commas. Each key is 32 random bytes in base64. The first key seals, every key opens, so a key is rotated by putting the new one first. Secrets already stored in clear are sealed at the next start. Leave it empty to keep them in clear."
    )]
    pub secrets_encryption_keys: String,
    #[arg(
        long,
        env = "AUTHZ_ENABLED",
        default_value_t = false,
        long_help = "Expose the AuthZEN evaluation endpoint and its metadata document. A realm still has to enable tenant authorization for itself."
    )]
    pub authz_enabled: bool,
    #[command(flatten)]
    pub observability: ObservabilityArgs,
    #[command(subcommand)]
    pub command: Option<Command>,
}

impl Default for Args {
    fn default() -> Self {
        Self {
            admin: AdminArgs::default(),
            db: DatabaseArgs::default(),
            env: Environment::Development,
            log: LogArgs::default(),
            server: ServerArgs::default(),
            webhook_allow_private_endpoints: false,
            client_metadata_allow_private_endpoints: false,
            revocation_allow_private_endpoints: false,
            config_cache_ttl_seconds: 5,
            refresh_token_format: RefreshTokenFormatArg::Jwt,
            refresh_token_commit: RefreshTokenCommitArg::Durable,
            password_hash_memory_kib: 7168,
            password_hash_iterations: 5,
            password_hash_parallelism: 1,
            password_hash_memory_budget_mib: 256,
            authz_enabled: false,
            secrets_encryption_keys: String::new(),
            webapp_url: "http://localhost:5555".to_string(),
            webapp_url_from_request: false,
            webapp_allowed_hosts: vec![],
            observability: ObservabilityArgs::default(),
            command: None,
        }
    }
}

#[derive(clap::Args, Debug, Clone)]
pub struct AdminArgs {
    #[arg(
        long = "admin-password",
        env = "ADMIN_PASSWORD",
        default_value = "admin",
        name = "ADMIN_PASSWORD",
        long_help = "The admin password to use"
    )]
    pub password: String,
    #[arg(
        long = "admin-email",
        env = "ADMIN_EMAIL",
        default_value = "admin@local",
        name = "ADMIN_EMAIL",
        long_help = "The admin email to use"
    )]
    pub email: String,
    #[arg(
        long = "admin-username",
        env = "ADMIN_USERNAME",
        default_value = "admin",
        name = "ADMIN_USERNAME",
        long_help = "The admin username to use"
    )]
    pub username: String,
}

impl Default for AdminArgs {
    fn default() -> Self {
        Self {
            password: "admin".to_string(),
            email: "admin@local".to_string(),
            username: "admin".to_string(),
        }
    }
}

pub const DEFAULT_DATABASE_MAX_CONNECTIONS: u32 = 20;
pub const DEFAULT_DATABASE_MIN_CONNECTIONS: u32 = 2;
pub const DEFAULT_DATABASE_STATEMENT_TIMEOUT_SECONDS: u64 = 30;
pub const DEFAULT_SERVER_REQUEST_TIMEOUT_SECONDS: u64 = 60;
pub const DEFAULT_LOGIN_THROTTLE_THRESHOLD: NonZeroU32 =
    NonZeroU32::new(LOGIN_THROTTLE_FAILURE_THRESHOLD).expect("non-zero login throttle threshold");
pub const DEFAULT_LOGIN_THROTTLE_BASE_DELAY_SECONDS: NonZeroU64 =
    NonZeroU64::new(LOGIN_THROTTLE_BASE_DELAY_SECONDS).expect("non-zero login throttle base delay");
pub const DEFAULT_LOGIN_THROTTLE_MAX_DELAY_SECONDS: NonZeroU64 =
    NonZeroU64::new(LOGIN_THROTTLE_MAX_DELAY_SECONDS).expect("non-zero login throttle max delay");
pub const DEFAULT_LOGIN_THROTTLE_WINDOW_SECONDS: NonZeroU64 =
    NonZeroU64::new(LOGIN_THROTTLE_WINDOW_SECONDS).expect("non-zero login throttle window");

#[derive(clap::Args, Debug, Clone)]
pub struct DatabaseArgs {
    #[arg(
        long = "database-host",
        env = "DATABASE_HOST",
        default_value = "localhost",
        name = "DATABASE_HOST",
        long_help = "The database host to use"
    )]
    pub host: String,
    #[arg(
        long = "database-name",
        env = "DATABASE_NAME",
        default_value = "ferriskey",
        name = "DATABASE_NAME",
        long_help = "The database name to use"
    )]
    pub name: String,
    #[arg(
        long = "database-password",
        env = "DATABASE_PASSWORD",
        default_value = "ferriskey",
        name = "DATABASE_PASSWORD",
        long_help = "The database password to use"
    )]
    pub password: String,
    #[arg(
        long = "database-port",
        env = "DATABASE_PORT",
        default_value_t = 5432,
        name = "DATABASE_PORT",
        long_help = "The database port to use"
    )]
    pub port: u16,
    #[arg(
        long = "database-user",
        env = "DATABASE_USER",
        default_value = "ferriskey",
        name = "DATABASE_USER",
        long_help = "The database user to use"
    )]
    pub user: String,
    #[arg(
        long = "database-schema",
        env = "DATABASE_SCHEMA",
        default_value = "public",
        name = "DATABASE_SCHEMA",
        long_help = "The database schema to use"
    )]
    pub schema: String,
    #[arg(
        long = "database-max-connections",
        env = "DATABASE_MAX_CONNECTIONS",
        name = "DATABASE_MAX_CONNECTIONS",
        long_help = "Maximum connections one instance opens to the database. Defaults to 20, or to the minimum when that is higher. The total across instances must stay under the server's max_connections. Each connection costs the database a few MiB, so a smaller pool is lighter on the database."
    )]
    pub max_connections: Option<u32>,
    #[arg(
        long = "database-min-connections",
        env = "DATABASE_MIN_CONNECTIONS",
        default_value_t = DEFAULT_DATABASE_MIN_CONNECTIONS,
        name = "DATABASE_MIN_CONNECTIONS",
        long_help = "Connections one instance keeps open when idle. Must not exceed the maximum."
    )]
    pub min_connections: u32,
    #[arg(
        long = "database-statement-timeout-seconds",
        env = "DATABASE_STATEMENT_TIMEOUT_SECONDS",
        default_value_t = DEFAULT_DATABASE_STATEMENT_TIMEOUT_SECONDS,
        name = "DATABASE_STATEMENT_TIMEOUT_SECONDS",
        long_help = "How long the database may run one statement before cancelling it (seconds), so a slow query or a held lock does not keep a pooled connection. A request answered 503 keeps its connection until its running statement ends, at most this long after that statement began. Keep it below SERVER_REQUEST_TIMEOUT_SECONDS. 0 leaves statements unbounded, whatever the role or database default."
    )]
    pub statement_timeout_seconds: u64,
}

impl DatabaseArgs {
    pub fn resolved_max_connections(&self) -> u32 {
        self.max_connections
            .unwrap_or_else(|| DEFAULT_DATABASE_MAX_CONNECTIONS.max(self.min_connections))
    }

    pub fn statement_timeout(&self) -> Option<Duration> {
        bounded(self.statement_timeout_seconds)
    }
}

fn bounded(seconds: u64) -> Option<Duration> {
    (seconds > 0).then(|| Duration::from_secs(seconds))
}

impl Default for DatabaseArgs {
    fn default() -> Self {
        Self {
            host: "localhost".to_string(),
            name: "ferriskey".to_string(),
            password: "postgres".to_string(),
            port: 5432,
            user: "postgres".to_string(),
            schema: "public".to_string(),
            max_connections: None,
            min_connections: DEFAULT_DATABASE_MIN_CONNECTIONS,
            statement_timeout_seconds: DEFAULT_DATABASE_STATEMENT_TIMEOUT_SECONDS,
        }
    }
}

impl From<Url> for DatabaseArgs {
    fn from(value: Url) -> Self {
        // Parse schema from query parameters if available
        let schema = value
            .query_pairs()
            .find(|(key, _)| key == "schema")
            .map(|(_, v)| v.to_string())
            .unwrap_or_else(|| "public".to_string());

        Self {
            host: value
                .host()
                .unwrap_or(url::Host::Domain("localhost"))
                .to_string(),
            name: value.path().to_string(),
            password: value.password().unwrap_or("").to_string(),
            port: value.port().unwrap_or(5432),
            user: value.username().to_string(),
            schema,
            max_connections: None,
            min_connections: DEFAULT_DATABASE_MIN_CONNECTIONS,
            statement_timeout_seconds: DEFAULT_DATABASE_STATEMENT_TIMEOUT_SECONDS,
        }
    }
}

#[derive(clap::Args, Debug, Clone)]
pub struct LogArgs {
    #[arg(
        long = "log-filter",
        env = "LOG_FILTER",
        name = "LOG_FILTER",
        long_help = "The log filter to use\nhttps://docs.rs/tracing-subscriber/latest/tracing_subscriber/filter/struct.EnvFilter.html#directives",
        default_value = "info"
    )]
    pub filter: String,
    #[arg(
        long = "log-json",
        env = "LOG_JSON",
        name = "LOG_JSON",
        long_help = "Whether to log in JSON format"
    )]
    pub json: bool,
}

impl Default for LogArgs {
    fn default() -> Self {
        Self {
            filter: "info".to_string(),
            json: false,
        }
    }
}

#[derive(clap::Args, Debug, Clone)]
pub struct ServerArgs {
    #[arg(
        short,
        long,
        env,
        num_args = 0..,
        value_delimiter = ',',
        long_help = "Origins always allowed to call the API from a browser, comma-separated, on every route. Per-client web origins only cover realm-scoped routes, so a console served from a different origin than the API must keep its origin here: /config, the health probes and the API docs carry no realm and can be allowed by nothing else. Each entry must be a serialized origin (scheme://host[:port]), with no path and no wildcard.",
    )]
    pub allowed_origins: Vec<String>,
    #[arg(
        short = 'H',
        long = "server-host",
        env = "SERVER_HOST",
        name = "SERVER_HOST",
        default_value = "0.0.0.0",
        long_help = "The host to run the application on"
    )]
    pub host: String,
    #[arg(
        short = 'P',
        long = "server-port",
        env = "SERVER_PORT",
        name = "SERVER_PORT",
        default_value_t = 3333,
        long_help = "The port to run the application on"
    )]
    pub port: u16,
    #[arg(
        long = "server-root-path",
        env = "SERVER_ROOT_PATH",
        name = "SERVER_ROOT_PATH",
        default_value = "",
        long_help = "The root path to run the application on",
        value_parser = parse_root_path,
    )]
    pub root_path: String,
    #[arg(
        long = "server-public-url",
        env = "SERVER_PUBLIC_URL",
        name = "SERVER_PUBLIC_URL",
        long_help = "The origin browsers and service providers reach this deployment at, as scheme://host[:port]. Leave unset to derive it from each request's Host header, which is the historical behaviour. When set, the OIDC issuer, the discovery documents and the audience expected from client assertions use it, whatever Host and X-Forwarded-Proto a request carries. Setting it is required for SAML: an entity id is signed into every assertion, so it must not change when a request arrives through a different hostname."
    )]
    pub public_url: Option<String>,
    #[arg(
        long = "server-trust-forwarded-for",
        env = "SERVER_TRUST_FORWARDED_FOR",
        name = "SERVER_TRUST_FORWARDED_FOR",
        default_value_t = false,
        long_help = "Read the caller's address from the X-Forwarded-For header instead of the peer of the TCP connection. Leave it off unless a proxy you control is the only way in: when it is on, a client can put any address in that header and the recorded address is whatever it claims. With it off, a deployment behind a proxy records the proxy's address, which is honest but of little use."
    )]
    pub trust_forwarded_for: bool,
    #[arg(
        long = "server-login-throttle-threshold",
        env = "SERVER_LOGIN_THROTTLE_THRESHOLD",
        name = "SERVER_LOGIN_THROTTLE_THRESHOLD",
        default_value_t = DEFAULT_LOGIN_THROTTLE_THRESHOLD,
        long_help = "Consecutive authentication failures from one source IP (IPv4 address or IPv6 /64) before per-IP progressive throttling engages. Counts both known-user and unknown-username failures across password login, password grant, OTP, recovery codes, and re-authentication. Keep this below realm lockout_threshold so a single source IP is throttled before it can lock out an account."
    )]
    pub login_throttle_threshold: NonZeroU32,
    #[arg(
        long = "server-login-throttle-base-delay-seconds",
        env = "SERVER_LOGIN_THROTTLE_BASE_DELAY_SECONDS",
        name = "SERVER_LOGIN_THROTTLE_BASE_DELAY_SECONDS",
        default_value_t = DEFAULT_LOGIN_THROTTLE_BASE_DELAY_SECONDS,
        value_parser = parse_login_throttle_delay_seconds,
        long_help = "Initial cooldown in seconds (1..=86400) applied once a source IP reaches SERVER_LOGIN_THROTTLE_THRESHOLD authentication failures. Each subsequent failure doubles the cooldown up to SERVER_LOGIN_THROTTLE_MAX_DELAY_SECONDS."
    )]
    pub login_throttle_base_delay_seconds: NonZeroU64,
    #[arg(
        long = "server-login-throttle-max-delay-seconds",
        env = "SERVER_LOGIN_THROTTLE_MAX_DELAY_SECONDS",
        name = "SERVER_LOGIN_THROTTLE_MAX_DELAY_SECONDS",
        default_value_t = DEFAULT_LOGIN_THROTTLE_MAX_DELAY_SECONDS,
        value_parser = parse_login_throttle_delay_seconds,
        long_help = "Maximum progressive cooldown in seconds (1..=86400) enforced for a source IP after repeated authentication failures. Clamped to at least SERVER_LOGIN_THROTTLE_BASE_DELAY_SECONDS."
    )]
    pub login_throttle_max_delay_seconds: NonZeroU64,
    #[arg(
        long = "server-login-throttle-window-seconds",
        env = "SERVER_LOGIN_THROTTLE_WINDOW_SECONDS",
        name = "SERVER_LOGIN_THROTTLE_WINDOW_SECONDS",
        default_value_t = DEFAULT_LOGIN_THROTTLE_WINDOW_SECONDS,
        value_parser = parse_login_throttle_window_seconds,
        long_help = "Quiet period in seconds (1..=604800) after which an idle source IP's authentication failure counter resets. Clamped to at least SERVER_LOGIN_THROTTLE_MAX_DELAY_SECONDS."
    )]
    pub login_throttle_window_seconds: NonZeroU64,
    #[arg(
        long = "server-token-max-in-flight",
        env = "SERVER_TOKEN_MAX_IN_FLIGHT",
        name = "SERVER_TOKEN_MAX_IN_FLIGHT",
        long_help = "The most client_credentials token requests served at once. Past it, requests get 503 with a Retry-After header instead of queuing behind the ones in flight. Must be at least 1. Defaults to 32 per CPU the process may use."
    )]
    pub token_max_in_flight: Option<NonZeroUsize>,
    #[arg(
        long = "server-request-timeout-seconds",
        env = "SERVER_REQUEST_TIMEOUT_SECONDS",
        name = "SERVER_REQUEST_TIMEOUT_SECONDS",
        default_value_t = DEFAULT_SERVER_REQUEST_TIMEOUT_SECONDS,
        long_help = "How long one request may take before the server gives up on it and answers 503 (seconds). 0 leaves requests unbounded."
    )]
    pub request_timeout_seconds: u64,
    #[command(flatten)]
    pub tls: Option<ServerTlsArgs>,
    #[command(flatten)]
    pub client_certificate: Option<ClientCertificateArgs>,
    #[arg(
        long = "server-mtls-public-url",
        env = "SERVER_MTLS_PUBLIC_URL",
        name = "SERVER_MTLS_PUBLIC_URL",
        long_help = "The origin clients reach to present a certificate, as https://host[:port]: a certificate is only presented over TLS. It is published as mtls_endpoint_aliases (RFC 8705), so that only this host asks for a certificate and browsers on the public host are never prompted. Requires SERVER_PUBLIC_URL, and either SERVER_CLIENT_CERT_HEADER or SERVER_TLS_CLIENT_AUTH."
    )]
    pub mtls_public_url: Option<String>,
    #[arg(
        long = "server-tls-client-auth",
        env = "SERVER_TLS_CLIENT_AUTH",
        name = "SERVER_TLS_CLIENT_AUTH",
        value_enum,
        default_value_t = TlsClientAuth::None,
        long_help = "Whether this server asks for a client certificate when it terminates TLS itself: `none` never asks, `request` asks and still accepts a connection without one, `required` refuses the handshake without one. Any certificate is accepted at the handshake once the client proves it holds the key; whether it is trusted is decided per realm, from its trust anchors or from the keys registered on the client. Setting it turns client certificate handling on. Without SERVER_MTLS_PORT the setting applies to SERVER_PORT, the only port: `required` then also refuses health probes and browsers, which present no certificate. Requires SERVER_TLS_CERT."
    )]
    pub tls_client_auth: TlsClientAuth,
    #[arg(
        long = "server-mtls-port",
        env = "SERVER_MTLS_PORT",
        name = "SERVER_MTLS_PORT",
        long_help = "A second port that asks for the client certificate, so that SERVER_PORT never does and browsers are never prompted. Publish it with SERVER_MTLS_PUBLIC_URL. Requires SERVER_TLS_CLIENT_AUTH."
    )]
    pub mtls_port: Option<u16>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, clap::ValueEnum)]
pub enum TlsClientAuth {
    #[default]
    None,
    Request,
    Required,
}

impl TlsClientAuth {
    pub fn asks_for_a_certificate(self) -> bool {
        self != Self::None
    }
}

impl Default for ServerArgs {
    fn default() -> Self {
        Self {
            allowed_origins: vec![],
            host: "0.0.0.0".into(),
            port: 3333,
            root_path: String::new(),
            public_url: None,
            trust_forwarded_for: false,
            login_throttle_threshold: DEFAULT_LOGIN_THROTTLE_THRESHOLD,
            login_throttle_base_delay_seconds: DEFAULT_LOGIN_THROTTLE_BASE_DELAY_SECONDS,
            login_throttle_max_delay_seconds: DEFAULT_LOGIN_THROTTLE_MAX_DELAY_SECONDS,
            login_throttle_window_seconds: DEFAULT_LOGIN_THROTTLE_WINDOW_SECONDS,
            token_max_in_flight: None,
            request_timeout_seconds: DEFAULT_SERVER_REQUEST_TIMEOUT_SECONDS,
            tls: None,
            client_certificate: None,
            mtls_public_url: None,
            tls_client_auth: TlsClientAuth::None,
            mtls_port: None,
        }
    }
}

impl ServerArgs {
    pub fn request_timeout(&self) -> Option<Duration> {
        bounded(self.request_timeout_seconds)
    }

    pub fn client_certificates_enabled(&self) -> bool {
        self.client_certificate.is_some() || self.tls_client_auth.asks_for_a_certificate()
    }

    pub fn login_throttle_config(&self) -> LoginThrottleConfig {
        let base_delay = Duration::from_secs(self.login_throttle_base_delay_seconds.get());
        let max_delay =
            Duration::from_secs(self.login_throttle_max_delay_seconds.get()).max(base_delay);

        LoginThrottleConfig {
            failure_threshold: self.login_throttle_threshold.get(),
            base_delay,
            max_delay,
            window: Duration::from_secs(self.login_throttle_window_seconds.get()),
            max_tracked: MAX_TRACKED_ADDRESSES,
        }
    }
}

#[derive(clap::Args, Debug, Clone)]
#[group(requires_all = [
    "SERVER_CLIENT_CERT_HEADER",
    "SERVER_CLIENT_CERT_TRUSTED_PROXIES",
    "SERVER_CLIENT_CERT_PORT",
])]
pub struct ClientCertificateArgs {
    #[arg(
        long = "server-client-cert-header",
        env = "SERVER_CLIENT_CERT_HEADER",
        name = "SERVER_CLIENT_CERT_HEADER",
        long_help = "The request header in which the TLS-terminating proxy forwards the client certificate, as an RFC 9440 byte sequence (Client-Cert) or as percent-encoded PEM (nginx $ssl_client_escaped_cert). Setting it turns client certificate handling on. It is read on SERVER_CLIENT_CERT_PORT only. The proxy must overwrite this header on every request it forwards to that port: a value sent by a client would otherwise be taken for a certificate the proxy saw.",
        required = false
    )]
    pub header: HeaderName,
    #[arg(
        long = "server-client-cert-trusted-proxies",
        env = "SERVER_CLIENT_CERT_TRUSTED_PROXIES",
        name = "SERVER_CLIENT_CERT_TRUSTED_PROXIES",
        num_args = 1..,
        value_delimiter = ',',
        long_help = "The proxies allowed to set SERVER_CLIENT_CERT_HEADER, comma-separated, each an IP address or a CIDR network. The header is read only on SERVER_CLIENT_CERT_PORT and only when the TCP peer is one of them, and ignored from anyone else.",
        required = false
    )]
    pub trusted_proxies: Vec<TrustedNetwork>,
    #[arg(
        long = "server-client-cert-port",
        env = "SERVER_CLIENT_CERT_PORT",
        name = "SERVER_CLIENT_CERT_PORT",
        long_help = "The port on which SERVER_CLIENT_CERT_HEADER is read. Route the host where clients present their certificate to this port, and every other route to SERVER_PORT: the header is never read on SERVER_PORT or SERVER_MTLS_PORT, whoever sends it. This port never asks for a certificate in the TLS handshake. Must differ from SERVER_PORT and SERVER_MTLS_PORT.",
        required = false
    )]
    pub port: u16,
}

impl ClientCertificateArgs {
    pub fn trusts(&self, peer: IpAddr) -> bool {
        self.trusted_proxies
            .iter()
            .any(|network| network.contains(peer))
    }
}

#[derive(clap::Args, Debug, Clone)]
#[group(requires_all = ["SERVER_TLS_CERT", "SERVER_TLS_KEY"])]
pub struct ServerTlsArgs {
    #[arg(
        long = "server-tls-cert",
        env = "SERVER_TLS_CERT",
        name = "SERVER_TLS_CERT",
        long_help = "Path to the TLS cert file in PEM format",
        required = false
    )]
    pub cert: PathBuf,
    #[arg(
        long = "server-tls-key",
        env = "SERVER_TLS_KEY",
        name = "SERVER_TLS_KEY",
        long_help = "Path to the TLS key file in PEM format",
        required = false
    )]
    pub key: PathBuf,
}

#[derive(clap::Args, Debug, Clone)]
pub struct ObservabilityArgs {
    #[arg(
        long = "active-observability",
        env = "ACTIVE_OBSERVABILITY",
        name = "ACTIVE_OBSERVABILITY",
        default_value_t = false,
        long_help = "Whether to enable observability features like tracing and metrics",
        required = false
    )]
    pub active_observability: bool,
    #[arg(
        short = 'O',
        long = "otlp-endpoint",
        env = "OTLP_ENDPOINT",
        name = "OTLP_ENDPOINT",
        long_help = "The endpoint for the traces collector",
        required = false
    )]
    pub otlp_endpoint: Option<String>,
    #[arg(
        short = 'M',
        long = "metrics-endpoint",
        env = "METRICS_ENDPOINT",
        name = "METRICS_ENDPOINT",
        long_help = "The endpoint for the metrics collector",
        required = false
    )]
    pub metrics_endpoint: Option<String>,
}

impl Default for ObservabilityArgs {
    fn default() -> Self {
        Self {
            active_observability: false,
            otlp_endpoint: Some("http://localhost:4317".to_string()),
            metrics_endpoint: Some("http://localhost:4317".to_string()),
        }
    }
}

fn parse_root_path(value: &str) -> Result<String, String> {
    let value = value.trim_end_matches('/');
    if value.is_empty() || value.starts_with('/') {
        Ok(value.into())
    } else {
        Ok(format!("/{value}"))
    }
}

fn parse_login_throttle_delay_seconds(value: &str) -> Result<NonZeroU64, String> {
    let parsed: NonZeroU64 = value.parse().map_err(|_| {
        format!("must be an integer between 1 and {LOGIN_THROTTLE_MAX_DELAY_LIMIT_SECONDS}")
    })?;
    if parsed.get() > LOGIN_THROTTLE_MAX_DELAY_LIMIT_SECONDS {
        return Err(format!(
            "must be at most {LOGIN_THROTTLE_MAX_DELAY_LIMIT_SECONDS} seconds"
        ));
    }
    Ok(parsed)
}

fn parse_login_throttle_window_seconds(value: &str) -> Result<NonZeroU64, String> {
    let parsed: NonZeroU64 = value.parse().map_err(|_| {
        format!("must be an integer between 1 and {LOGIN_THROTTLE_MAX_WINDOW_SECONDS}")
    })?;
    if parsed.get() > LOGIN_THROTTLE_MAX_WINDOW_SECONDS {
        return Err(format!(
            "must be at most {LOGIN_THROTTLE_MAX_WINDOW_SECONDS} seconds"
        ));
    }
    Ok(parsed)
}

impl From<Args> for FerriskeyConfig {
    fn from(value: Args) -> Self {
        let max_connections = value.db.resolved_max_connections();
        let statement_timeout = value.db.statement_timeout();

        FerriskeyConfig {
            database: DatabaseConfig {
                host: value.db.host,
                name: value.db.name,
                password: value.db.password,
                port: value.db.port,
                username: value.db.user,
                schema: value.db.schema,
                max_connections,
                min_connections: value.db.min_connections,
                statement_timeout,
            },
            webapp_url: value.webapp_url,
            webhook_allow_private_endpoints: value.webhook_allow_private_endpoints,
            client_metadata_allow_private_endpoints: value.client_metadata_allow_private_endpoints,
            revocation_allow_private_endpoints: value.revocation_allow_private_endpoints,
            config_cache_ttl_seconds: value.config_cache_ttl_seconds,
            refresh_token_format: value.refresh_token_format.into(),
            refresh_token_commit: value.refresh_token_commit.into(),
            password_hashing: PasswordHashingCost {
                memory_kib: value.password_hash_memory_kib,
                iterations: value.password_hash_iterations,
                parallelism: value.password_hash_parallelism,
                memory_budget_kib: value.password_hash_memory_budget_mib.saturating_mul(1024),
            },
        }
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use clap::Parser;

    #[derive(Parser)]
    struct DatabaseOnly {
        #[command(flatten)]
        db: DatabaseArgs,
    }

    #[derive(Parser)]
    struct ServerOnly {
        #[command(flatten)]
        server: ServerArgs,
    }

    mod client_certificate {
        use super::*;
        use clap::{CommandFactory, FromArgMatches};

        fn parse<const N: usize>(arguments: [&'static str; N]) -> Result<ServerArgs, clap::Error> {
            let command = ServerOnly::command().mut_args(|argument| argument.env(None::<&str>));
            let matches = command.try_get_matches_from(arguments)?;

            ServerOnly::from_arg_matches(&matches).map(|parsed| parsed.server)
        }

        #[test]
        fn certificate_handling_is_off_by_default() {
            let server = parse(["ferriskey"]).expect("parse");

            assert!(server.client_certificate.is_none());
            assert!(!server.client_certificates_enabled());
            assert!(!ServerArgs::default().client_certificates_enabled());
        }

        #[test]
        fn tls_client_auth_turns_it_on_without_a_proxy() {
            for (value, expected) in [
                ("request", TlsClientAuth::Request),
                ("required", TlsClientAuth::Required),
            ] {
                let server =
                    parse(["ferriskey", "--server-tls-client-auth", value]).expect("parse");

                assert_eq!(server.tls_client_auth, expected);
                assert!(server.client_certificate.is_none());
                assert!(server.client_certificates_enabled());
            }

            let off = parse(["ferriskey", "--server-tls-client-auth", "none"]).expect("parse");
            assert_eq!(off.tls_client_auth, TlsClientAuth::None);
            assert!(!off.client_certificates_enabled());
            assert_eq!(
                parse(["ferriskey"]).expect("parse").tls_client_auth,
                TlsClientAuth::None
            );
            assert!(parse(["ferriskey", "--server-tls-client-auth", "optional"]).is_err());
        }

        #[test]
        fn the_mtls_port_is_read() {
            let server = parse(["ferriskey", "--server-mtls-port", "8443"]).expect("parse");

            assert_eq!(server.mtls_port, Some(8443));
            assert_eq!(parse(["ferriskey"]).expect("parse").mtls_port, None);
        }

        #[test]
        fn the_header_its_proxies_and_its_port_turn_it_on() {
            let server = parse([
                "ferriskey",
                "--server-client-cert-header",
                "Client-Cert",
                "--server-client-cert-trusted-proxies",
                "10.0.0.0/8,192.168.1.7",
                "--server-client-cert-port",
                "3334",
            ])
            .expect("parse");
            let settings = server.client_certificate.as_ref().expect("settings");

            assert!(server.client_certificates_enabled());
            assert_eq!(settings.header.as_str(), "client-cert");
            assert_eq!(settings.port, 3334);
            assert_eq!(settings.trusted_proxies.len(), 2);
            assert!(settings.trusts("10.9.9.9".parse().expect("address")));
            assert!(settings.trusts("192.168.1.7".parse().expect("address")));
            assert!(!settings.trusts("192.168.1.8".parse().expect("address")));
        }

        #[test]
        fn spec_2127_3_the_header_without_its_proxies_is_refused() {
            assert!(
                parse([
                    "ferriskey",
                    "--server-client-cert-header",
                    "Client-Cert",
                    "--server-client-cert-port",
                    "3334",
                ])
                .is_err()
            );
            assert!(
                parse([
                    "ferriskey",
                    "--server-client-cert-trusted-proxies",
                    "10.0.0.0/8",
                    "--server-client-cert-port",
                    "3334",
                ])
                .is_err()
            );
        }

        #[test]
        fn spec_2190_1_the_header_without_its_port_is_refused() {
            assert!(
                parse([
                    "ferriskey",
                    "--server-client-cert-header",
                    "Client-Cert",
                    "--server-client-cert-trusted-proxies",
                    "10.0.0.0/8",
                ])
                .is_err()
            );
            assert!(parse(["ferriskey", "--server-client-cert-port", "3334"]).is_err());
        }

        #[test]
        fn an_unusable_header_name_proxy_or_port_is_refused() {
            for [header, proxies, port] in [
                ["client cert", "10.0.0.0/8", "3334"],
                ["Client-Cert", "proxy.internal", "3334"],
                ["Client-Cert", "10.0.0.0/8", "70000"],
            ] {
                assert!(
                    parse([
                        "ferriskey",
                        "--server-client-cert-header",
                        header,
                        "--server-client-cert-trusted-proxies",
                        proxies,
                        "--server-client-cert-port",
                        port,
                    ])
                    .is_err(),
                    "{header} {proxies} {port}"
                );
            }
        }
    }

    mod database_pool {
        use super::*;
        use clap::{CommandFactory, FromArgMatches};

        fn parse<const N: usize>(arguments: [&'static str; N]) -> DatabaseArgs {
            let command = DatabaseOnly::command().mut_args(|argument| argument.env(None::<&str>));
            let matches = command.try_get_matches_from(arguments).unwrap();

            DatabaseOnly::from_arg_matches(&matches).unwrap().db
        }

        #[test]
        fn a_replica_opens_a_small_pool_by_default() {
            let parsed = parse(["ferriskey"]);

            assert_eq!(parsed.resolved_max_connections(), 20);
            assert_eq!(parsed.min_connections, 2);
        }

        #[test]
        fn every_way_to_build_the_args_agrees_on_the_pool() {
            let url = Url::parse("postgres://u:p@db:5432/ferriskey").unwrap();

            for db in [DatabaseArgs::default(), DatabaseArgs::from(url)] {
                assert_eq!(
                    db.resolved_max_connections(),
                    DEFAULT_DATABASE_MAX_CONNECTIONS
                );
                assert_eq!(db.min_connections, DEFAULT_DATABASE_MIN_CONNECTIONS);
            }
        }

        #[test]
        fn spec_2028_statements_are_bounded_by_default() {
            let url = Url::parse("postgres://u:p@db:5432/ferriskey").unwrap();

            for db in [
                parse(["ferriskey"]),
                DatabaseArgs::default(),
                DatabaseArgs::from(url),
            ] {
                assert_eq!(db.statement_timeout(), Some(Duration::from_secs(30)));
            }
        }

        #[test]
        fn spec_2028_3_a_zero_statement_timeout_leaves_statements_unbounded() {
            let parsed = parse(["ferriskey", "--database-statement-timeout-seconds", "0"]);

            assert_eq!(parsed.statement_timeout(), None);
        }

        #[test]
        fn spec_2028_the_request_budget_defaults_above_the_statement_budget() {
            let server = ServerArgs::default();

            assert_eq!(server.request_timeout(), Some(Duration::from_secs(60)));
            assert!(server.request_timeout() > DatabaseArgs::default().statement_timeout());
            assert_eq!(
                ServerArgs {
                    request_timeout_seconds: 0,
                    ..ServerArgs::default()
                }
                .request_timeout(),
                None
            );
        }

        #[test]
        fn the_pool_size_stays_configurable() {
            let parsed = parse([
                "ferriskey",
                "--database-max-connections",
                "7",
                "--database-min-connections",
                "1",
            ]);

            assert_eq!(
                (parsed.resolved_max_connections(), parsed.min_connections),
                (7, 1)
            );
        }

        #[test]
        fn a_minimum_above_the_default_maximum_raises_the_maximum_with_it() {
            let parsed = parse(["ferriskey", "--database-min-connections", "30"]);

            assert_eq!(parsed.resolved_max_connections(), 30);
        }

        #[test]
        fn an_explicit_maximum_below_the_minimum_is_left_for_the_startup_check() {
            let parsed = parse([
                "ferriskey",
                "--database-max-connections",
                "5",
                "--database-min-connections",
                "30",
            ]);

            assert_eq!(parsed.resolved_max_connections(), 5);
        }
    }

    mod parse_root_path {
        use super::*;

        #[test]
        fn empty() {
            let path = parse_root_path("").unwrap();
            assert_eq!(path, "");
        }

        #[test]
        fn slash() {
            let path = parse_root_path("/").unwrap();
            assert_eq!(path, "");
        }

        #[test]
        fn api() {
            let path = parse_root_path("api").unwrap();
            assert_eq!(path, "/api");
        }

        #[test]
        fn api_slash() {
            let path = parse_root_path("api/").unwrap();
            assert_eq!(path, "/api");
        }

        #[test]
        fn slash_api() {
            let path = parse_root_path("/api").unwrap();
            assert_eq!(path, "/api");
        }

        #[test]
        fn slash_api_slash() {
            let path = parse_root_path("/api/").unwrap();
            assert_eq!(path, "/api");
        }
    }

    mod login_throttle {
        use super::*;
        use clap::{CommandFactory, FromArgMatches};

        fn parse<const N: usize>(arguments: [&'static str; N]) -> Result<ServerArgs, clap::Error> {
            let command = ServerOnly::command().mut_args(|argument| argument.env(None::<&str>));
            let matches = command.try_get_matches_from(arguments)?;

            ServerOnly::from_arg_matches(&matches).map(|parsed| parsed.server)
        }

        #[test]
        fn defaults_match_core_login_throttle_config() {
            let parsed = parse(["ferriskey"]).expect("parse defaults");

            for server in [parsed, ServerArgs::default()] {
                let config = server.login_throttle_config();
                let expected = LoginThrottleConfig::default();
                assert_eq!(config.failure_threshold, expected.failure_threshold);
                assert_eq!(config.base_delay, expected.base_delay);
                assert_eq!(config.max_delay, expected.max_delay);
                assert_eq!(config.window, expected.window);
                assert_eq!(config.max_tracked, expected.max_tracked);
            }
        }

        #[test]
        fn cli_flags_override_login_throttle_parameters() {
            let server = parse([
                "ferriskey",
                "--server-login-throttle-threshold",
                "3",
                "--server-login-throttle-base-delay-seconds",
                "4",
                "--server-login-throttle-max-delay-seconds",
                "60",
                "--server-login-throttle-window-seconds",
                "120",
            ])
            .expect("parse custom throttle flags");

            let config = server.login_throttle_config();
            assert_eq!(config.failure_threshold, 3);
            assert_eq!(config.base_delay, Duration::from_secs(4));
            assert_eq!(config.max_delay, Duration::from_secs(60));
            assert_eq!(config.window, Duration::from_secs(120));
        }

        #[test]
        fn max_delay_below_base_delay_is_clamped_to_base_delay() {
            let server = parse([
                "ferriskey",
                "--server-login-throttle-base-delay-seconds",
                "20",
                "--server-login-throttle-max-delay-seconds",
                "5",
            ])
            .expect("parse clamped max delay");

            let config = server.login_throttle_config();
            assert_eq!(config.base_delay, Duration::from_secs(20));
            assert_eq!(config.max_delay, Duration::from_secs(20));
        }

        #[test]
        fn zero_values_are_rejected() {
            for flag in [
                "--server-login-throttle-threshold",
                "--server-login-throttle-base-delay-seconds",
                "--server-login-throttle-max-delay-seconds",
                "--server-login-throttle-window-seconds",
            ] {
                assert!(
                    parse(["ferriskey", flag, "0"]).is_err(),
                    "{flag}=0 must be rejected"
                );
            }
        }

        #[test]
        fn values_above_duration_limits_are_rejected() {
            assert!(
                parse([
                    "ferriskey",
                    "--server-login-throttle-base-delay-seconds",
                    "86401"
                ])
                .is_err()
            );
            assert!(
                parse([
                    "ferriskey",
                    "--server-login-throttle-max-delay-seconds",
                    "86401"
                ])
                .is_err()
            );
            assert!(
                parse([
                    "ferriskey",
                    "--server-login-throttle-window-seconds",
                    "604801"
                ])
                .is_err()
            );
            assert!(
                parse([
                    "ferriskey",
                    "--server-login-throttle-max-delay-seconds",
                    "86400"
                ])
                .is_ok()
            );
            assert!(
                parse([
                    "ferriskey",
                    "--server-login-throttle-window-seconds",
                    "604800"
                ])
                .is_ok()
            );
        }
    }
}
