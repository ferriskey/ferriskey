use chrono::{DateTime, Utc};
use rand::{RngExt, distr::Alphanumeric};
use uuid::{NoContext, Timestamp, Uuid};

pub use ferriskey_domain::crypto::PasswordHashingCost;

pub mod email;
pub mod entities;
pub mod locale;
pub mod maintenance;
pub mod pagination;
pub mod policies;
pub mod ports;
pub mod rate_limit;
pub mod services;

pub struct AppConfig {
    pub database_url: String,
}

/// Format of newly issued refresh tokens. Both formats are accepted whatever the setting,
/// so a rolling update or a rollback never invalidates a token issued by the other version.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RefreshTokenFormat {
    /// RS256 JWT, the format issued before opaque refresh tokens.
    #[default]
    Jwt,
    /// `fkr_` + 32 random bytes, base64url. Only its SHA-256 is stored.
    Opaque,
}

/// Whether a refresh token rotation waits for its commit to reach the disk.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RefreshTokenCommit {
    /// The rotation is on disk before the response is sent.
    #[default]
    Durable,
    /// The rotation commits without waiting for the disk. A database crash can lose the last
    /// rotations: each consumed token then works once more, and its successor no longer does.
    /// Revocations stay durable.
    Async,
}

#[derive(Clone, Debug)]
pub struct FerriskeyConfig {
    pub database: DatabaseConfig,
    /// Public origin the admin console is served from. Seeding needs it to register
    /// the console's callback as an exact redirect URI — see [`console_callback_uri`].
    pub webapp_url: String,
    /// Opt-in escape hatch for local development: lets a webhook endpoint resolve to a loopback
    /// or private address. Off unless explicitly enabled. Link-local addresses stay refused even
    /// when this is on — see `PrivateEndpoints`.
    pub webhook_allow_private_endpoints: bool,
    pub config_cache_ttl_seconds: u64,
    pub password_hashing: PasswordHashingCost,
    /// Format of newly issued refresh tokens. Both formats are always accepted.
    pub refresh_token_format: RefreshTokenFormat,
    /// Whether issuing and rotating a refresh token waits for the disk.
    pub refresh_token_commit: RefreshTokenCommit,
    /// Test-only escape hatch: lets a client metadata document be fetched over http from a
    /// loopback or private address. Off unless explicitly enabled.
    pub client_metadata_allow_private_endpoints: bool,
    pub revocation_allow_private_endpoints: bool,
}

#[derive(Clone, Debug)]
pub struct DatabaseConfig {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: String,
    pub name: String,
    pub schema: String,
    pub max_connections: u32,
    pub min_connections: u32,
    pub statement_timeout: Option<std::time::Duration>,
}

/// The one redirect URI the admin console ever needs, for a given realm.
///
/// Seeded as an exact literal rather than a pattern: the console's callback route is
/// `/realms/{realm}/authentication/callback` (see `front/src/pages/authentication`),
/// so the full URI is known at seeding time and no wildcard is warranted. FerrisKey
/// used to seed `^/*` here, which matched every URI on earth (FK-002).
pub fn console_callback_uri(webapp_url: &str, realm_name: &str) -> String {
    format!(
        "{}/realms/{realm_name}/authentication/callback",
        webapp_url.trim_end_matches('/')
    )
}

pub fn generate_timestamp() -> (DateTime<Utc>, Timestamp) {
    let now = Utc::now();
    let seconds = now.timestamp().try_into().unwrap_or(0);
    let timestamp = Timestamp::from_unix(NoContext, seconds, 0);

    (now, timestamp)
}

pub fn generate_uuid_v7() -> Uuid {
    let (_, timestamp) = generate_timestamp();
    Uuid::new_v7(timestamp)
}

pub fn generate_random_string() -> String {
    rand::rng()
        .sample_iter(&Alphanumeric)
        .take(16)
        .map(char::from)
        .collect()
}

pub fn generate_random_token() -> String {
    rand::rng()
        .sample_iter(&Alphanumeric)
        .take(43)
        .map(char::from)
        .collect()
}
