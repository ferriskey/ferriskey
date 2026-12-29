use chrono::{DateTime, Utc};
use ferriskey_domain::common::app_errors::CoreError;
use ferriskey_domain::realm::RealmId;
use ferriskey_domain::realm::scope::RealmOwned;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TotpCredentialData {
    pub algorithm: String,
    pub digits: u32,
    pub period: u64,
    pub issuer: String,
    pub account_name: String,
}

#[derive(Debug, Clone)]
pub struct TotpSecret {
    base32: String,
}

impl TotpSecret {
    pub fn from_base32(base32: &str) -> Self {
        Self {
            base32: base32.to_string(),
        }
    }

    pub fn from_bytes(bytes: [u8; 20]) -> Self {
        let base32 = base32::encode(base32::Alphabet::Rfc4648 { padding: false }, &bytes);
        Self { base32 }
    }

    pub fn base32_encoded(&self) -> &str {
        &self.base32
    }

    pub fn to_bytes(&self) -> Result<[u8; 20], CoreError> {
        let decoded = base32::decode(base32::Alphabet::Rfc4648 { padding: false }, &self.base32)
            .ok_or(CoreError::InvalidTotpSecretFormat)?;

        if decoded.len() != 20 {
            return Err(CoreError::InvalidTotpSecretFormat);
        }

        let mut bytes = [0u8; 20];
        bytes.copy_from_slice(&decoded);
        Ok(bytes)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct MfaRecoveryCode(pub Vec<u8>);

impl MfaRecoveryCode {
    pub fn from_bytes(bytes: &[u8]) -> MfaRecoveryCode {
        MfaRecoveryCode(bytes.to_vec())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MagicLink {
    pub id: Uuid,
    pub user_id: Uuid,
    pub realm_id: Uuid,
    pub magic_token_id: Uuid,
    pub magic_token_hash: String,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    /// Session code of the AuthSession that was active when the magic link was created.
    /// Used at verify time to redirect the user to the correct client, bypassing the
    /// OAuth redirect loop that would otherwise default to `security-admin-console`.
    pub auth_session_code: Option<Uuid>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ActiveMagicLinks {
    pub for_user: usize,
    pub for_auth_session: usize,
}

impl RealmOwned for MagicLink {
    fn realm_id(&self) -> RealmId {
        RealmId::new(self.realm_id)
    }
}

impl MagicLink {
    pub fn is_expired(&self) -> bool {
        Utc::now() > self.expires_at
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PasswordResetToken {
    pub id: Uuid,
    pub user_id: Uuid,
    pub realm_id: Uuid,
    pub token_id: Uuid,
    pub token_hash: String,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    /// Session code of the AuthSession that was active when the password reset
    /// was requested. Used at completion time to redirect the user back to the
    /// original OAuth client (e.g. an external SPA) instead of dropping them on
    /// the FerrisKey console.
    pub auth_session_code: Option<Uuid>,
}

impl PasswordResetToken {
    pub fn is_expired(&self) -> bool {
        Utc::now() > self.expires_at
    }
}
