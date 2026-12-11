use chrono::{DateTime, Utc};
use rand::{RngExt, distr::Alphanumeric};
use uuid::{NoContext, Timestamp, Uuid};

pub mod auth;
pub mod authentication;
pub mod certificate;
pub mod client;
pub mod common;
pub mod credential;
pub mod crypto;
pub mod device_session;
pub mod elevation;
pub mod maintenance;
pub mod realm;
pub mod role;
pub mod session;
pub mod token_lifetime;
pub mod user;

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
