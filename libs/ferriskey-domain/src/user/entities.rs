use std::fmt::Display;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::common::pagination::DateRange;
use crate::generate_uuid_v7;
use crate::realm::scope::RealmOwned;
use crate::realm::{Realm, RealmId};

#[derive(Debug, Clone, Deserialize, Serialize, ToSchema, PartialEq)]
pub struct UserAttribute {
    pub id: Uuid,
    pub user_id: Uuid,
    pub realm_id: RealmId,
    pub key: String,
    pub value: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}
use crate::role::entities::Role;

#[derive(Debug, Clone, Deserialize, Serialize, ToSchema, PartialEq)]
pub struct User {
    pub id: Uuid,
    pub realm_id: RealmId,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_id: Option<Uuid>,
    pub username: String,
    pub firstname: Option<String>,
    pub lastname: Option<String>,
    pub email: Option<String>,
    pub email_verified: bool,
    pub enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub roles: Option<Vec<Role>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub realm: Option<Realm>,
    pub required_actions: Vec<RequiredAction>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub failed_login_attempts: i32,
    pub locked_until: Option<DateTime<Utc>>,
    pub first_failed_login_at: Option<DateTime<Utc>>,
    pub consecutive_lockouts: i32,
    pub first_lockout_at: Option<DateTime<Utc>>,
    pub permanently_locked: bool,
    pub permanently_locked_at: Option<DateTime<Utc>>,
    pub locale: Option<String>,
    pub federation_provider_id: Option<Uuid>,
}

/// Lockout rules applied when recording a failed authentication attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LockoutPolicy {
    pub threshold: i32,
    pub duration_seconds: i32,
    pub wait_increment_seconds: i32,
    pub max_wait_seconds: Option<i32>,
    pub failure_window_seconds: Option<i32>,
    pub permanent_lockout_after: i32,
    pub lock_window_seconds: Option<i32>,
}

impl Default for LockoutPolicy {
    fn default() -> Self {
        Self {
            threshold: 10,
            duration_seconds: 900,
            wait_increment_seconds: 0,
            max_wait_seconds: None,
            failure_window_seconds: None,
            permanent_lockout_after: 0,
            lock_window_seconds: None,
        }
    }
}

impl LockoutPolicy {
    pub fn from_realm_settings(settings: Option<&crate::realm::RealmSetting>) -> Self {
        match settings {
            Some(s) => Self {
                threshold: s.lockout_threshold,
                duration_seconds: s.lockout_duration_seconds,
                wait_increment_seconds: s.lockout_wait_increment_seconds,
                max_wait_seconds: s.lockout_max_wait_seconds,
                failure_window_seconds: s.failure_window_seconds,
                permanent_lockout_after: s.permanent_lockout_after,
                lock_window_seconds: s.lock_window_seconds,
            },
            None => Self::default(),
        }
    }

    /// Fixed window during which prior temporary locks count toward
    /// progressive backoff and `permanent_lockout_after`. Falls back to
    /// `failure_window_seconds` when unset.
    pub fn effective_lock_window_seconds(&self) -> Option<i32> {
        self.lock_window_seconds.or(self.failure_window_seconds)
    }

    /// Compute wait duration in seconds for the `(prior_active_lockouts + 1)`-th
    /// temporary lock, clamped by `max_wait_seconds` when configured.
    /// Returns `0` when `duration_seconds <= 0` (lockout disabled).
    pub fn wait_seconds_for(&self, prior_active_lockouts: i32) -> i64 {
        if self.duration_seconds <= 0 {
            return 0;
        }
        let base = i64::from(self.duration_seconds);
        let inc = i64::from(self.wait_increment_seconds.max(0));
        let prior = i64::from(prior_active_lockouts.max(0));
        let raw = base.saturating_add(prior.saturating_mul(inc));
        match self.max_wait_seconds {
            Some(max_wait) => raw.min(i64::from(max_wait.max(0))),
            None => raw,
        }
    }
}

/// Outcome of atomically recording a failed authentication attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FailedLoginOutcome {
    /// Failure was counted, threshold was not reached (or lockout duration was 0).
    Recorded { failed_login_attempts: i32 },
    /// Threshold reached: a temporary lock just started.
    TemporaryLockStarted {
        locked_until: DateTime<Utc>,
        duration_seconds: i64,
        consecutive_lockouts: i32,
    },
    /// Threshold reached after `permanent_lockout_after` temporary locks: account
    /// is now permanently locked until an admin unlocks it.
    PermanentLockTriggered {
        permanently_locked_at: DateTime<Utc>,
        consecutive_lockouts: i32,
    },
    /// Account was already under an active temporary lock before this failure.
    AlreadyTemporarilyLocked,
    /// Account was already permanently locked before this failure.
    AlreadyPermanentlyLocked,
}

/// Outcome of atomically clearing an account's lockout state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct UnlockUserOutcome {
    pub was_permanently_locked: bool,
    pub was_temporarily_locked: bool,
    pub previous_consecutive_lockouts: i32,
}

impl UnlockUserOutcome {
    /// Returns `true` when the unlock lifted an active temporary or permanent lock.
    pub fn transitioned(&self) -> bool {
        self.was_permanently_locked || self.was_temporarily_locked
    }
}

impl User {
    pub fn is_locked(&self, now: DateTime<Utc>) -> bool {
        self.permanently_locked || self.locked_until.is_some_and(|t| t > now)
    }

    pub fn is_temporarily_locked(&self, now: DateTime<Utc>) -> bool {
        !self.permanently_locked && self.locked_until.is_some_and(|t| t > now)
    }

    pub fn needs_lockout_reset(&self) -> bool {
        self.failed_login_attempts > 0
            || self.first_failed_login_at.is_some()
            || self.locked_until.is_some()
            || self.consecutive_lockouts > 0
            || self.first_lockout_at.is_some()
    }
}

impl RealmOwned for User {
    fn realm_id(&self) -> RealmId {
        self.realm_id
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UserFilter {
    pub search: Option<String>,
    pub username: Option<String>,
    pub email: Option<String>,
    pub firstname: Option<String>,
    pub lastname: Option<String>,
    pub enabled: Option<bool>,
    pub email_verified: Option<bool>,
    pub service_account: Option<bool>,
    pub role_id: Option<Uuid>,
    pub ids: Option<Vec<Uuid>>,
    pub not_in_group: Option<Uuid>,
    pub not_in_organization: Option<Uuid>,
    pub created: DateRange,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum UserSortField {
    Username,
    Email,
    Firstname,
    Lastname,
    Enabled,
    #[default]
    CreatedAt,
    UpdatedAt,
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    fn make_user() -> User {
        let now = Utc::now();
        User {
            id: uuid::Uuid::new_v4(),
            realm_id: crate::realm::RealmId::default(),
            client_id: None,
            username: "test".to_string(),
            firstname: None,
            lastname: None,
            email: None,
            email_verified: false,
            enabled: true,
            roles: None,
            realm: None,
            required_actions: Vec::new(),
            created_at: now,
            updated_at: now,
            failed_login_attempts: 0,
            locked_until: None,
            first_failed_login_at: None,
            consecutive_lockouts: 0,
            first_lockout_at: None,
            permanently_locked: false,
            permanently_locked_at: None,
            locale: None,
            federation_provider_id: None,
        }
    }

    #[test]
    fn not_locked_when_locked_until_is_none() {
        let user = make_user();
        assert!(!user.is_locked(Utc::now()));
    }

    #[test]
    fn locked_when_locked_until_is_in_the_future() {
        let mut user = make_user();
        user.locked_until = Some(Utc::now() + Duration::seconds(900));
        assert!(user.is_locked(Utc::now()));
        assert!(user.is_temporarily_locked(Utc::now()));
    }

    #[test]
    fn not_locked_when_locked_until_is_in_the_past() {
        let mut user = make_user();
        user.locked_until = Some(Utc::now() - Duration::seconds(1));
        assert!(!user.is_locked(Utc::now()));
        assert!(!user.is_temporarily_locked(Utc::now()));
    }

    #[test]
    fn locked_when_permanently_locked_even_without_locked_until() {
        let mut user = make_user();
        user.permanently_locked = true;
        user.permanently_locked_at = Some(Utc::now() - Duration::days(30));
        user.locked_until = None;
        assert!(user.is_locked(Utc::now()));
        assert!(!user.is_temporarily_locked(Utc::now()));
    }

    #[test]
    fn lockout_policy_wait_grows_linearly_and_respects_ceiling() {
        let policy = LockoutPolicy {
            threshold: 3,
            duration_seconds: 60,
            wait_increment_seconds: 60,
            max_wait_seconds: Some(1800),
            failure_window_seconds: Some(600),
            permanent_lockout_after: 0,
            lock_window_seconds: None,
        };
        assert_eq!(policy.wait_seconds_for(0), 60);
        assert_eq!(policy.wait_seconds_for(1), 120);
        assert_eq!(policy.wait_seconds_for(2), 180);
        assert_eq!(policy.wait_seconds_for(29), 1800);
        assert_eq!(policy.wait_seconds_for(30), 1800);
        assert_eq!(policy.effective_lock_window_seconds(), Some(600));
    }

    #[test]
    fn lockout_policy_wait_is_zero_when_base_duration_is_zero() {
        let policy = LockoutPolicy {
            threshold: 3,
            duration_seconds: 0,
            wait_increment_seconds: 60,
            max_wait_seconds: Some(1800),
            failure_window_seconds: Some(600),
            permanent_lockout_after: 2,
            lock_window_seconds: None,
        };
        assert_eq!(policy.wait_seconds_for(0), 0);
        assert_eq!(policy.wait_seconds_for(3), 0);
    }

    #[test]
    fn lockout_policy_lock_window_overrides_failure_window() {
        let policy = LockoutPolicy {
            failure_window_seconds: Some(600),
            lock_window_seconds: Some(3600),
            ..LockoutPolicy::default()
        };
        assert_eq!(policy.effective_lock_window_seconds(), Some(3600));
    }

    fn make_config() -> UserConfig {
        UserConfig {
            id: None,
            realm_id: crate::realm::RealmId::default(),
            client_id: None,
            username: "test".to_string(),
            firstname: None,
            lastname: None,
            email: None,
            email_verified: false,
            enabled: true,
        }
    }

    #[test]
    fn new_generates_a_time_ordered_id_when_none_is_supplied() {
        let user = User::new(make_config());

        assert_eq!(user.id.get_version_num(), 7);
    }

    #[test]
    fn new_keeps_a_supplied_id() {
        let supplied = uuid::Uuid::new_v4();

        let user = User::new(UserConfig {
            id: Some(supplied),
            ..make_config()
        });

        assert_eq!(user.id, supplied);
        assert_eq!(user.id.get_version_num(), 4);
    }

    #[test]
    fn a_lockout_reset_is_only_needed_after_a_failure_or_a_lock() {
        let mut user = User::new(UserConfig {
            id: None,
            realm_id: RealmId::from(Uuid::new_v4()),
            client_id: None,
            username: "alice".to_string(),
            firstname: None,
            lastname: None,
            email: None,
            email_verified: true,
            enabled: true,
        });
        assert!(!user.needs_lockout_reset());

        user.failed_login_attempts = 1;
        assert!(user.needs_lockout_reset());

        user.failed_login_attempts = 0;
        user.locked_until = Some(Utc::now());
        assert!(user.needs_lockout_reset());

        user.locked_until = None;
        user.consecutive_lockouts = 2;
        assert!(user.needs_lockout_reset());

        user.consecutive_lockouts = 0;
        user.first_failed_login_at = Some(Utc::now());
        assert!(user.needs_lockout_reset());

        user.first_failed_login_at = None;
        user.first_lockout_at = Some(Utc::now());
        assert!(user.needs_lockout_reset());
    }
}

pub struct UserConfig {
    pub id: Option<Uuid>,
    pub realm_id: RealmId,
    pub client_id: Option<Uuid>,
    pub username: String,
    pub firstname: Option<String>,
    pub lastname: Option<String>,
    pub email: Option<String>,
    pub email_verified: bool,
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, ToSchema)]
pub enum RequiredAction {
    #[serde(rename = "configure_otp")]
    ConfigureOtp,

    #[serde(rename = "verify_email")]
    VerifyEmail,

    #[serde(rename = "update_password")]
    UpdatePassword,

    #[serde(rename = "configure_passkey")]
    ConfigurePasskey,
}

impl RequiredAction {
    pub fn allowed_values() -> Vec<&'static str> {
        vec![
            "configure_otp",
            "verify_email",
            "update_password",
            "configure_passkey",
        ]
    }
}

impl Display for RequiredAction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RequiredAction::ConfigureOtp => write!(f, "configure_otp"),
            RequiredAction::VerifyEmail => write!(f, "verify_email"),
            RequiredAction::UpdatePassword => write!(f, "update_password"),
            RequiredAction::ConfigurePasskey => write!(f, "configure_passkey"),
        }
    }
}

impl TryFrom<String> for RequiredAction {
    type Error = RequiredActionError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        match value.as_str() {
            "configure_otp" => Ok(RequiredAction::ConfigureOtp),
            "verify_email" => Ok(RequiredAction::VerifyEmail),
            "update_password" => Ok(RequiredAction::UpdatePassword),
            "configure_passkey" => Ok(RequiredAction::ConfigurePasskey),
            _ => Err(RequiredActionError::Invalid),
        }
    }
}

#[derive(Debug, Clone, Error)]
pub enum RequiredActionError {
    #[error("Required action not found")]
    NotFound,
    #[error("Required action already exists")]
    AlreadyExists,
    #[error("Invalid required action")]
    Invalid,
    #[error("Internal server error")]
    InternalServerError,
}

impl User {
    pub fn new(user_config: UserConfig) -> Self {
        let now = Utc::now();
        let id = user_config.id.unwrap_or_else(generate_uuid_v7);

        Self {
            id,
            realm_id: user_config.realm_id,
            client_id: user_config.client_id,
            username: user_config.username,
            firstname: user_config.firstname,
            lastname: user_config.lastname,
            email: user_config.email,
            email_verified: user_config.email_verified,
            enabled: user_config.enabled,
            roles: Some(Vec::new()),
            realm: None,
            required_actions: Vec::new(),
            created_at: now,
            updated_at: now,
            failed_login_attempts: 0,
            locked_until: None,
            first_failed_login_at: None,
            consecutive_lockouts: 0,
            first_lockout_at: None,
            permanently_locked: false,
            permanently_locked_at: None,
            locale: None,
            federation_provider_id: None,
        }
    }
}
