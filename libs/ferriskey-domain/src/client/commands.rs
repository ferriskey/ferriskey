use crate::certificate::CertificateSubject;
use chrono::{DateTime, Duration, Utc};
use uuid::Uuid;

use crate::authentication::entities::AuthProtocol;
use crate::client::entities::auth_method::{ClientJwks, TokenEndpointAuthMethod};
use crate::client::entities::{Client, ClientType};
use crate::client::value_objects::{
    CreateSamlAttributeMapperRequest, CreateTokenExchangePolicyRequest, CreateWebOriginRequest,
    SetClientSamlConfigRequest, UpdateClientRequest,
};
use crate::common::app_errors::CoreError;
use crate::realm::RealmId;

/// Prefix reserved by FerrisKey's sealed-secret envelope format (`fk1:<kid>:<ciphertext>`).
pub const RESERVED_SECRET_ENVELOPE_PREFIX: &str = "fk1:";

/// Shortest caller-supplied initial secret accepted at client creation.
pub const MIN_SUPPLIED_CLIENT_SECRET_LEN: usize = 32;

/// Longest caller-supplied initial secret accepted at client creation.
/// A 95-byte plaintext seals under AES-256-GCM to `12 + 95 + 16 = 123` bytes
/// (164 base64url chars), yielding `169 + key_id.len()` chars for the `fk1:`
/// envelope — fitting inside `clients.secret VARCHAR(255)` for all valid key IDs
/// up to `MAX_KEY_ID_LEN` (86 characters).
pub const MAX_SUPPLIED_CLIENT_SECRET_LEN: usize = 95;

/// Checks a caller-supplied UUID (`id` or `service_account_user_id`) is non-nil.
///
/// The nil UUID (`00000000-0000-0000-0000-000000000000`) is used as the initial
/// exclusive cursor (`WHERE id > $cursor`) by background backfill passes, so
/// persisting a nil primary key would exclude the row from secret backfills and
/// key rotation.
pub fn validate_supplied_uuid(field: &str, id: Uuid) -> Result<(), CoreError> {
    if id.is_nil() {
        return Err(CoreError::InvalidSuppliedId(format!(
            "{field} cannot be the nil UUID"
        )));
    }

    Ok(())
}

/// Checks a caller-supplied initial client secret for length, printable ASCII,
/// and absence of the reserved sealed-envelope prefix.
pub fn validate_supplied_client_secret(secret: &str) -> Result<(), CoreError> {
    if !(MIN_SUPPLIED_CLIENT_SECRET_LEN..=MAX_SUPPLIED_CLIENT_SECRET_LEN).contains(&secret.len()) {
        return Err(CoreError::InvalidInitialClientSecret(format!(
            "client secret must be between {MIN_SUPPLIED_CLIENT_SECRET_LEN} and {MAX_SUPPLIED_CLIENT_SECRET_LEN} printable ASCII characters"
        )));
    }

    if !secret.bytes().all(|byte| (0x20..=0x7e).contains(&byte)) {
        return Err(CoreError::InvalidInitialClientSecret(
            "client secret must contain only printable ASCII characters".to_string(),
        ));
    }

    if secret.trim().is_empty() {
        return Err(CoreError::InvalidInitialClientSecret(
            "client secret cannot be blank".to_string(),
        ));
    }

    if secret.starts_with(RESERVED_SECRET_ENVELOPE_PREFIX) {
        return Err(CoreError::InvalidInitialClientSecret(format!(
            "client secret must not start with the reserved prefix '{RESERVED_SECRET_ENVELOPE_PREFIX}'"
        )));
    }

    Ok(())
}

pub struct CreateClientInput {
    pub id: Option<Uuid>,
    pub service_account_user_id: Option<Uuid>,
    pub secret: Option<String>,
    pub realm_name: String,
    pub name: String,
    pub client_id: String,
    pub client_type: ClientType,
    pub service_account_enabled: bool,
    pub public_client: bool,
    pub protocol: AuthProtocol,
    pub enabled: bool,
    pub direct_access_grants_enabled: bool,
    pub oauth_device_code_grant_enabled: bool,
    pub token_exchange_enabled: bool,
    pub consent_required: bool,
    pub require_pkce: bool,
    /// Defaults to `none` for a public client, `client_secret_basic` otherwise.
    pub token_endpoint_auth_method: Option<TokenEndpointAuthMethod>,
    pub jwks: Option<ClientJwks>,
    pub jwks_uri: Option<String>,
    pub certificate_subject: Option<CertificateSubject>,
    pub tls_client_certificate_bound_access_tokens: bool,
    pub require_introspection_audience: bool,
}

pub struct CreateRedirectUriInput {
    pub client_id: Uuid,
    pub realm_name: String,
    pub payload: crate::client::value_objects::CreateRedirectUriRequest,
}

pub struct CreatePostLogoutRedirectUriInput {
    pub client_id: Uuid,
    pub realm_name: String,
    pub payload: crate::client::value_objects::CreateRedirectUriRequest,
}

pub struct CreateRoleInput {
    pub realm_name: String,
    pub client_id: Uuid,
    pub description: Option<String>,
    pub name: String,
    pub permissions: Vec<String>,
}

pub struct DeleteClientInput {
    pub realm_name: String,
    pub client_id: Uuid,
}

pub struct DeleteRedirectUriInput {
    pub realm_name: String,
    pub client_id: Uuid,
    pub uri_id: Uuid,
}

pub struct DeletePostLogoutRedirectUriInput {
    pub realm_name: String,
    pub client_id: Uuid,
    pub uri_id: Uuid,
}

pub struct GetClientInput {
    pub client_id: Uuid,
    pub realm_name: String,
}

/// The longest a previous secret may outlive its rotation.
pub const MAX_SECRET_GRACE_PERIOD_SECS: i64 = 30 * 24 * 60 * 60;

pub struct RotateClientSecretInput {
    pub client_id: Uuid,
    pub realm_name: String,
    /// How long the secret being replaced keeps working. `None` or `0` cuts it
    /// off immediately.
    pub grace_period_secs: Option<i64>,
}

impl RotateClientSecretInput {
    pub fn grace_period(&self) -> Result<Option<Duration>, CoreError> {
        match self.grace_period_secs {
            None | Some(0) => Ok(None),
            Some(secs) if (1..=MAX_SECRET_GRACE_PERIOD_SECS).contains(&secs) => {
                Ok(Some(Duration::seconds(secs)))
            }
            Some(secs) => Err(CoreError::InvalidSecretGracePeriod(format!(
                "{secs} seconds is outside 0..={MAX_SECRET_GRACE_PERIOD_SECS}"
            ))),
        }
    }
}

pub struct RotatedClientSecret {
    pub client_secret: String,
    pub previous_secret_expires_at: Option<DateTime<Utc>>,
}

pub struct RevealedPreviousSecret {
    pub client_secret: String,
    pub expires_at: DateTime<Utc>,
}

pub struct RevealedClientSecret {
    pub client_secret: Option<String>,
    pub previous: Option<RevealedPreviousSecret>,
}

pub struct ExpiredClientSecret {
    pub client_id: Uuid,
    pub realm_id: RealmId,
    pub expired_at: DateTime<Utc>,
}

/// What a rotation wrote. `replaced_expired` is the previous secret the
/// rotation overwrote when its grace period had already ended, so its expiry
/// is still reported even though the sweep will never see it.
pub struct SecretRotation {
    pub client: Client,
    pub replaced_expired: Option<ExpiredClientSecret>,
}

pub struct GetClientRolesInput {
    pub client_id: Uuid,
    pub realm_name: String,
}

pub struct GetRedirectUrisInput {
    pub realm_name: String,
    pub client_id: Uuid,
}

pub struct GetPostLogoutRedirectUrisInput {
    pub realm_name: String,
    pub client_id: Uuid,
}

pub struct UpdateClientInput {
    pub realm_name: String,
    pub client_id: Uuid,
    pub payload: UpdateClientRequest,
}

pub struct UpdateRedirectUriInput {
    pub realm_name: String,
    pub client_id: Uuid,
    pub redirect_uri_id: Uuid,
    pub enabled: bool,
}

pub struct UpdatePostLogoutRedirectUriInput {
    pub realm_name: String,
    pub client_id: Uuid,
    pub redirect_uri_id: Uuid,
    pub enabled: bool,
}

pub struct CreateWebOriginInput {
    pub client_id: Uuid,
    pub realm_name: String,
    pub payload: CreateWebOriginRequest,
}

pub struct GetWebOriginsInput {
    pub client_id: Uuid,
    pub realm_name: String,
}

pub struct DeleteWebOriginInput {
    pub realm_name: String,
    pub client_id: Uuid,
    pub web_origin_id: Uuid,
}

pub struct CreateTokenExchangePolicyInput {
    pub realm_name: String,
    pub client_id: Uuid,
    pub payload: CreateTokenExchangePolicyRequest,
}

pub struct GetTokenExchangePoliciesInput {
    pub realm_name: String,
    pub client_id: Uuid,
}

pub struct DeleteTokenExchangePolicyInput {
    pub realm_name: String,
    pub client_id: Uuid,
    pub policy_id: Uuid,
}

pub struct GetClientSamlConfigInput {
    pub realm_name: String,
    pub client_id: Uuid,
}

pub struct SetClientSamlConfigInput {
    pub realm_name: String,
    pub client_id: Uuid,
    pub payload: SetClientSamlConfigRequest,
}

pub struct CreateSamlAttributeMapperInput {
    pub realm_name: String,
    pub client_id: Uuid,
    pub payload: CreateSamlAttributeMapperRequest,
}

pub struct GetSamlAttributeMappersInput {
    pub realm_name: String,
    pub client_id: Uuid,
}

pub struct DeleteSamlAttributeMapperInput {
    pub realm_name: String,
    pub client_id: Uuid,
    pub mapper_id: Uuid,
}

#[cfg(test)]
mod tests {
    use chrono::Duration;

    use super::*;

    fn rotation(grace_period_secs: Option<i64>) -> RotateClientSecretInput {
        RotateClientSecretInput {
            client_id: Uuid::new_v4(),
            realm_name: "acme".to_string(),
            grace_period_secs,
        }
    }

    #[test]
    fn no_grace_period_cuts_the_old_secret_off() {
        assert!(matches!(rotation(None).grace_period(), Ok(None)));
        assert!(matches!(rotation(Some(0)).grace_period(), Ok(None)));
    }

    #[test]
    fn a_grace_period_up_to_the_maximum_is_kept() {
        assert!(matches!(
            rotation(Some(86_400)).grace_period(),
            Ok(Some(grace)) if grace == Duration::days(1)
        ));
        assert!(matches!(
            rotation(Some(MAX_SECRET_GRACE_PERIOD_SECS)).grace_period(),
            Ok(Some(grace)) if grace == Duration::days(30)
        ));
    }

    #[test]
    fn a_negative_or_oversized_grace_period_is_refused() {
        for secs in [-1, MAX_SECRET_GRACE_PERIOD_SECS + 1, i64::MAX, i64::MIN] {
            assert!(
                matches!(
                    rotation(Some(secs)).grace_period(),
                    Err(CoreError::InvalidSecretGracePeriod(_))
                ),
                "{secs}"
            );
        }
    }

    #[test]
    fn supplied_client_secret_accepts_printable_ascii_within_bounds() {
        assert!(validate_supplied_client_secret(&"a".repeat(32)).is_ok());
        assert!(validate_supplied_client_secret(&"x".repeat(95)).is_ok());
        assert!(validate_supplied_client_secret("Ab0!@#$%^&*()-_=+[]{}|;:',.<>/?~ ").is_ok());
    }

    #[test]
    fn supplied_client_secret_refuses_short_long_blank_prefix_or_non_printable_values() {
        for bad in [
            String::new(),
            "a".repeat(31),
            "a".repeat(96),
            " ".repeat(32),
            format!("fk1:{}", "a".repeat(32)),
            format!("fk1:kid-a:{}", "a".repeat(32)),
            format!("{}\n{}", "a".repeat(16), "b".repeat(16)),
            format!("{}\t{}", "a".repeat(16), "b".repeat(16)),
            format!("{}\0{}", "a".repeat(16), "b".repeat(16)),
            format!("{}\x7f{}", "a".repeat(16), "b".repeat(16)),
            format!("{}é{}", "a".repeat(16), "b".repeat(16)),
        ] {
            assert!(
                matches!(
                    validate_supplied_client_secret(&bad),
                    Err(CoreError::InvalidInitialClientSecret(_))
                ),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn supplied_uuid_rejects_nil_and_accepts_non_nil() {
        assert!(matches!(
            validate_supplied_uuid("id", Uuid::nil()),
            Err(CoreError::InvalidSuppliedId(msg)) if msg.contains("id")
        ));
        assert!(matches!(
            validate_supplied_uuid("service_account_user_id", Uuid::nil()),
            Err(CoreError::InvalidSuppliedId(msg)) if msg.contains("service_account_user_id")
        ));
        assert!(validate_supplied_uuid("id", Uuid::new_v4()).is_ok());
    }
}
