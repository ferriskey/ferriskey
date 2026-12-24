pub use ferriskey_trident::entities::*;

use chrono::{DateTime, Utc};
use ferriskey_domain::realm::{RealmId, scope::RealmOwned};
use ferriskey_domain::user::entities::RequiredAction;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::domain::authentication::entities::WebAuthnChallenge;

/// Single-use hashed action token sent by an admin via execute-actions-email.
///
/// The email link carries `token_id` + raw token (verified against `token_hash`).
/// Once redeemed, `consumed_at` is stamped atomically so the email link cannot
/// be reused, while the browser holds an `execution_token` (verified against
/// `execution_token_hash`) to step through `remaining_actions` in order until
/// `completed_at` is stamped and the low-assurance SSO session is opened.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActionToken {
    pub id: Uuid,
    pub user_id: Uuid,
    pub realm_id: Uuid,
    pub email: String,
    pub token_id: Uuid,
    pub token_hash: String,
    pub actions: Vec<RequiredAction>,
    pub remaining_actions: Vec<RequiredAction>,
    pub client_id: Option<Uuid>,
    pub redirect_uri: Option<String>,
    pub execution_token_hash: Option<String>,
    pub webauthn_challenge: Option<WebAuthnChallenge>,
    pub webauthn_challenge_issued_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub consumed_at: Option<DateTime<Utc>>,
    pub completed_at: Option<DateTime<Utc>>,
}

impl RealmOwned for ActionToken {
    fn realm_id(&self) -> RealmId {
        RealmId::new(self.realm_id)
    }
}

impl ActionToken {
    pub fn is_expired(&self) -> bool {
        Utc::now() >= self.expires_at
    }

    pub fn is_consumed(&self) -> bool {
        self.consumed_at.is_some()
    }

    pub fn is_completed(&self) -> bool {
        self.completed_at.is_some()
    }
}
