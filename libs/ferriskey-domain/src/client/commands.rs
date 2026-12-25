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
    /// Per-client secret lifetime override in seconds.
    /// `None` inherits the realm policy; `Some(0)` disables expiry; `Some(n)` sets a custom lifetime.
    pub secret_lifetime_secs: Option<i64>,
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

/// The shortest lifetime a client secret policy may set (1 second).
pub const MIN_SECRET_LIFETIME_SECS: i64 = 1;

/// The longest lifetime a client secret policy may set (10 years).
pub const MAX_SECRET_LIFETIME_SECS: i64 = 10 * 365 * 24 * 60 * 60;

/// The longest a previous secret may outlive its rotation.
pub const MAX_SECRET_GRACE_PERIOD_SECS: i64 = 30 * 24 * 60 * 60;

/// Validates a realm-level default client secret lifetime.
/// `None` leaves client secrets without an expiry; `Some(secs)` must be in `1..=MAX_SECRET_LIFETIME_SECS`.
pub fn validate_realm_secret_lifetime(secs: Option<i64>) -> Result<Option<i64>, CoreError> {
    match secs {
        None => Ok(None),
        Some(secs) if (MIN_SECRET_LIFETIME_SECS..=MAX_SECRET_LIFETIME_SECS).contains(&secs) => {
            Ok(Some(secs))
        }
        Some(secs) => Err(CoreError::InvalidSecretLifetime(format!(
            "{secs} seconds is outside {MIN_SECRET_LIFETIME_SECS}..={MAX_SECRET_LIFETIME_SECS}"
        ))),
    }
}

/// Validates a per-client secret lifetime override.
/// `None` inherits the realm policy; `Some(0)` disables expiry; `Some(n)` sets a custom lifetime.
pub fn validate_client_secret_lifetime(secs: Option<i64>) -> Result<Option<i64>, CoreError> {
    match secs {
        None => Ok(None),
        Some(0) => Ok(Some(0)),
        Some(secs) if (MIN_SECRET_LIFETIME_SECS..=MAX_SECRET_LIFETIME_SECS).contains(&secs) => {
            Ok(Some(secs))
        }
        Some(secs) => Err(CoreError::InvalidSecretLifetime(format!(
            "{secs} seconds is outside 0..={MAX_SECRET_LIFETIME_SECS}"
        ))),
    }
}

/// Validates a grace period (realm default or rotation request) in `0..=MAX_SECRET_GRACE_PERIOD_SECS`.
pub fn validate_secret_grace_period(secs: Option<i64>) -> Result<Option<i64>, CoreError> {
    match secs {
        None => Ok(None),
        Some(secs) if (0..=MAX_SECRET_GRACE_PERIOD_SECS).contains(&secs) => Ok(Some(secs)),
        Some(secs) => Err(CoreError::InvalidSecretGracePeriod(format!(
            "{secs} seconds is outside 0..={MAX_SECRET_GRACE_PERIOD_SECS}"
        ))),
    }
}

/// Resolves the effective secret lifetime for a confidential client from its
/// per-client override and the realm's default policy.
///
/// - `Some(0)` explicitly opts out of expiry (even if the realm sets one).
/// - `Some(n)` (`n > 0`) uses `n` seconds.
/// - `None` inherits `realm_default` (if positive).
pub fn effective_secret_lifetime_secs(
    client_override: Option<i64>,
    realm_default: Option<i64>,
) -> Option<i64> {
    match client_override {
        Some(0) => None,
        Some(secs) if secs > 0 => Some(secs),
        _ => realm_default.filter(|&secs| secs > 0),
    }
}

/// How a caller wants a client secret rotation to treat the replaced secret.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecretGracePeriod {
    /// Inherit the realm's authoritative `client_secret_default_grace_secs`
    /// (cutting off immediately when unset or `0`).
    RealmDefault,
    /// Explicit caller override: `None` cuts off immediately (`0`), while
    /// `Some(duration)` keeps the replaced secret working for `duration`.
    Explicit(Option<Duration>),
}

impl SecretGracePeriod {
    pub fn resolve(self, realm_default_secs: Option<i64>) -> Option<Duration> {
        match self {
            SecretGracePeriod::Explicit(duration) => duration,
            SecretGracePeriod::RealmDefault => realm_default_secs
                .filter(|&secs| secs > 0)
                .map(Duration::seconds),
        }
    }
}

/// Computes `previous_secret_expires_at` on rotation:
/// - If the replaced secret is already expired (`old_expires_at <= now`),
///   returns `None` so rotation never resurrects an expired secret.
/// - Otherwise clamps `now + grace` to `min(now + grace, new_expires_at, old_expires_at)`
///   so the old secret never outlives either its original deadline or the new secret.
pub fn compute_previous_secret_expires_at(
    now: DateTime<Utc>,
    grace: Option<Duration>,
    old_expires_at: Option<DateTime<Utc>>,
    new_expires_at: Option<DateTime<Utc>>,
) -> Option<DateTime<Utc>> {
    if old_expires_at.is_some_and(|exp| exp <= now) {
        return None;
    }
    grace.map(|duration| {
        let mut candidate = now + duration;
        if let Some(new_exp) = new_expires_at {
            candidate = candidate.min(new_exp);
        }
        if let Some(old_exp) = old_expires_at {
            candidate = candidate.min(old_exp);
        }
        candidate
    })
}

pub struct RotateClientSecretInput {
    pub client_id: Uuid,
    pub realm_name: String,
    /// How long the secret being replaced keeps working. `None` falls back to
    /// the realm's `client_secret_default_grace_secs` (or immediate cut-off if
    /// unset); `Some(0)` always cuts off immediately.
    pub grace_period_secs: Option<i64>,
}

impl RotateClientSecretInput {
    pub fn grace_period(&self) -> Result<Option<Duration>, CoreError> {
        self.grace_period_with_default(None)
    }

    pub fn grace_period_request(&self) -> Result<SecretGracePeriod, CoreError> {
        match validate_secret_grace_period(self.grace_period_secs)? {
            None => Ok(SecretGracePeriod::RealmDefault),
            Some(0) => Ok(SecretGracePeriod::Explicit(None)),
            Some(secs) => Ok(SecretGracePeriod::Explicit(Some(Duration::seconds(secs)))),
        }
    }

    pub fn grace_period_with_default(
        &self,
        realm_default_secs: Option<i64>,
    ) -> Result<Option<Duration>, CoreError> {
        let resolved = match self.grace_period_secs {
            Some(explicit) => Some(explicit),
            None => realm_default_secs,
        };
        match validate_secret_grace_period(resolved)? {
            None | Some(0) => Ok(None),
            Some(secs) => Ok(Some(Duration::seconds(secs))),
        }
    }
}

pub struct RotatedClientSecret {
    pub client_secret: String,
    pub secret_expires_at: Option<DateTime<Utc>>,
    pub previous_secret_expires_at: Option<DateTime<Utc>>,
}

pub struct RevealedPreviousSecret {
    pub client_secret: String,
    pub expires_at: DateTime<Utc>,
}

pub struct RevealedClientSecret {
    pub client_secret: Option<String>,
    pub secret_expires_at: Option<DateTime<Utc>>,
    pub previous: Option<RevealedPreviousSecret>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExpiredSecretKind {
    Current,
    Previous,
}

impl ExpiredSecretKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            ExpiredSecretKind::Current => "current",
            ExpiredSecretKind::Previous => "previous",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpiredClientSecret {
    pub client_id: Uuid,
    pub realm_id: RealmId,
    pub expired_at: DateTime<Utc>,
    pub kind: ExpiredSecretKind,
}

/// What a rotation wrote. `replaced_expired` holds any secret the rotation
/// overwrote whose expiry had already passed without being reported yet
/// (an already-expired current secret and/or an ended previous secret), so
/// each expiry is reported once even though the sweep will never see it.
pub struct SecretRotation {
    pub client: Client,
    pub replaced_expired: Vec<ExpiredClientSecret>,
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
    fn omitted_grace_period_falls_back_to_realm_default_while_explicit_zero_cuts_off() {
        assert!(matches!(
            rotation(None).grace_period_with_default(Some(3600)),
            Ok(Some(grace)) if grace == Duration::hours(1)
        ));
        assert!(matches!(
            rotation(None).grace_period_with_default(Some(0)),
            Ok(None)
        ));
        assert!(matches!(
            rotation(Some(0)).grace_period_with_default(Some(3600)),
            Ok(None)
        ));
        assert!(matches!(
            rotation(Some(60)).grace_period_with_default(Some(3600)),
            Ok(Some(grace)) if grace == Duration::seconds(60)
        ));

        assert_eq!(
            rotation(None).grace_period_request().unwrap(),
            SecretGracePeriod::RealmDefault
        );
        assert_eq!(
            rotation(Some(0)).grace_period_request().unwrap(),
            SecretGracePeriod::Explicit(None)
        );
        assert_eq!(
            rotation(Some(60)).grace_period_request().unwrap(),
            SecretGracePeriod::Explicit(Some(Duration::seconds(60)))
        );
        assert_eq!(
            SecretGracePeriod::RealmDefault.resolve(Some(3600)),
            Some(Duration::hours(1))
        );
        assert_eq!(SecretGracePeriod::Explicit(None).resolve(Some(3600)), None);
    }

    #[test]
    fn previous_secret_expiry_clamps_to_old_and_new_deadlines_and_never_resurrects() {
        let now = Utc::now();
        let grace = Some(Duration::hours(24));

        // Already-expired old secret is never resurrected.
        assert_eq!(
            compute_previous_secret_expires_at(
                now,
                grace,
                Some(now - Duration::seconds(1)),
                Some(now + Duration::days(30)),
            ),
            None
        );

        // Old secret expiring in 5 minutes caps the 24h grace at 5 minutes.
        let old_exp = now + Duration::minutes(5);
        assert_eq!(
            compute_previous_secret_expires_at(
                now,
                grace,
                Some(old_exp),
                Some(now + Duration::days(30)),
            ),
            Some(old_exp)
        );

        // New secret expiring in 1 hour caps the 24h grace at 1 hour.
        let new_exp = now + Duration::hours(1);
        assert_eq!(
            compute_previous_secret_expires_at(
                now,
                grace,
                Some(now + Duration::days(10)),
                Some(new_exp),
            ),
            Some(new_exp)
        );

        // When grace is shorter than both deadlines, grace wins.
        assert_eq!(
            compute_previous_secret_expires_at(
                now,
                Some(Duration::minutes(10)),
                Some(now + Duration::days(10)),
                Some(now + Duration::days(30)),
            ),
            Some(now + Duration::minutes(10))
        );
    }

    #[test]
    fn realm_secret_lifetime_validation_enforces_positive_bounds() {
        assert_eq!(validate_realm_secret_lifetime(None).unwrap(), None);
        assert_eq!(
            validate_realm_secret_lifetime(Some(MIN_SECRET_LIFETIME_SECS)).unwrap(),
            Some(MIN_SECRET_LIFETIME_SECS)
        );
        assert_eq!(
            validate_realm_secret_lifetime(Some(MAX_SECRET_LIFETIME_SECS)).unwrap(),
            Some(MAX_SECRET_LIFETIME_SECS)
        );
        for secs in [0, -1, MAX_SECRET_LIFETIME_SECS + 1, i64::MIN, i64::MAX] {
            assert!(
                matches!(
                    validate_realm_secret_lifetime(Some(secs)),
                    Err(CoreError::InvalidSecretLifetime(_))
                ),
                "{secs}"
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

    #[test]
    fn client_secret_lifetime_validation_allows_zero_opt_out() {
        assert_eq!(validate_client_secret_lifetime(None).unwrap(), None);
        assert_eq!(validate_client_secret_lifetime(Some(0)).unwrap(), Some(0));
        assert_eq!(
            validate_client_secret_lifetime(Some(MAX_SECRET_LIFETIME_SECS)).unwrap(),
            Some(MAX_SECRET_LIFETIME_SECS)
        );
        for secs in [-1, MAX_SECRET_LIFETIME_SECS + 1, i64::MIN, i64::MAX] {
            assert!(
                matches!(
                    validate_client_secret_lifetime(Some(secs)),
                    Err(CoreError::InvalidSecretLifetime(_))
                ),
                "{secs}"
            );
        }
    }

    #[test]
    fn effective_secret_lifetime_resolves_override_opt_out_and_inheritance() {
        assert_eq!(effective_secret_lifetime_secs(None, None), None);
        assert_eq!(
            effective_secret_lifetime_secs(None, Some(86_400)),
            Some(86_400)
        );
        assert_eq!(effective_secret_lifetime_secs(Some(0), Some(86_400)), None);
        assert_eq!(
            effective_secret_lifetime_secs(Some(3_600), Some(86_400)),
            Some(3_600)
        );
        assert_eq!(
            effective_secret_lifetime_secs(Some(3_600), None),
            Some(3_600)
        );
    }
}
