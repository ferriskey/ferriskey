use chrono::Duration;
use uuid::Uuid;

use crate::auth::Identity;
use crate::common::app_errors::CoreError;
use crate::common::pagination::{Page, PageRequest};
use crate::realm::scope::{Scoped, Unscoped};
use crate::session::entities::{SessionError, SessionFilter, SessionSortField, UserSession};
use crate::token_lifetime::SessionSlide;
use crate::user::entities::User;

#[cfg_attr(any(test, feature = "mock"), mockall::automock)]
pub trait TokenRevocationPort: Send + Sync {
    fn revoke_session_tokens(
        &self,
        session: &Scoped<UserSession>,
    ) -> impl Future<Output = Result<(), CoreError>> + Send;

    fn revoke_all_user_access(
        &self,
        user_id: Uuid,
        realm_id: Uuid,
    ) -> impl Future<Output = Result<(), CoreError>> + Send;
}

pub trait UserSessionService: Send + Sync {
    fn create_session(
        &self,
        user_id: Uuid,
        realm_id: Uuid,
        user_agent: Option<String>,
        ip_address: Option<String>,
        session_duration: Duration,
        soft_expiry_duration: Option<Duration>,
    ) -> impl Future<Output = Result<UserSession, SessionError>> + Send;
}

pub trait UserSessionManagementService: Send + Sync {
    fn list_sessions(
        &self,
        identity: Identity,
        realm_name: String,
        user_id: Uuid,
        request: PageRequest<SessionFilter, SessionSortField>,
    ) -> impl Future<Output = Result<Page<UserSession>, CoreError>> + Send;

    /// The live sessions of the caller other than `keep_session_id`, every
    /// one of them its own, for a sweep that revokes them one by one through
    /// `revoke_session`.
    fn list_other_sessions(
        &self,
        identity: Identity,
        realm_name: String,
        keep_session_id: Uuid,
    ) -> impl Future<Output = Result<Vec<UserSession>, CoreError>> + Send;

    /// Revoke a session by hard-deleting its row. Returns the session as it was
    /// just before deletion so callers can emit an audit event for it — the row
    /// is gone afterwards and cannot be read back.
    fn revoke_session(
        &self,
        identity: Identity,
        realm_name: String,
        user_id: Uuid,
        session_id: Uuid,
    ) -> impl Future<Output = Result<UserSession, CoreError>> + Send;
}

#[cfg_attr(any(test, feature = "mock"), mockall::automock)]
pub trait UserSessionRepository: Send + Sync {
    fn create(
        &self,
        session: &UserSession,
    ) -> impl Future<Output = Result<(), SessionError>> + Send;

    fn find_by_user_id(
        &self,
        user_id: &Uuid,
    ) -> impl Future<Output = Result<Unscoped<UserSession>, SessionError>> + Send;

    fn find_all_by_user_and_realm(
        &self,
        user_id: Uuid,
        realm_id: Uuid,
    ) -> impl Future<Output = Result<Vec<UserSession>, SessionError>> + Send;

    fn list(
        &self,
        user: &Scoped<User>,
        request: &PageRequest<SessionFilter, SessionSortField>,
    ) -> impl Future<Output = Result<Page<UserSession>, SessionError>> + Send;

    fn find_by_id(
        &self,
        session_id: Uuid,
    ) -> impl Future<Output = Result<Option<Unscoped<UserSession>>, SessionError>> + Send;

    fn find_by_sso_token_hash(
        &self,
        sso_token_hash: &str,
    ) -> impl Future<Output = Result<Option<Unscoped<UserSession>>, SessionError>> + Send;

    fn delete(
        &self,
        session: &Scoped<UserSession>,
    ) -> impl Future<Output = Result<(), SessionError>> + Send;

    fn delete_all_by_user(
        &self,
        user_id: Uuid,
        realm_id: Uuid,
    ) -> impl Future<Output = Result<u64, SessionError>> + Send;

    fn delete_expired(
        &self,
        before: chrono::DateTime<chrono::Utc>,
        limit: u64,
    ) -> impl Future<Output = Result<u64, SessionError>> + Send;

    /// Record a use of the session, and move its expiry as `slide` says, from
    /// the expiry stored by then: uses that overlap keep the latest one. A
    /// session that is gone or already expired is never brought back, sliding it
    /// fails with `SessionError::NotFound`.
    fn update_last_seen(
        &self,
        session: &Scoped<UserSession>,
        slide: Option<SessionSlide>,
    ) -> impl Future<Output = Result<(), SessionError>> + Send;

    fn set_sso_token_hash(
        &self,
        session: &Scoped<UserSession>,
        sso_token_hash: &str,
    ) -> impl Future<Output = Result<(), SessionError>> + Send;

    /// Record a fresh interactive authentication in an existing session: new
    /// SSO secret, `authenticated_at`, lifetime and persistence. When
    /// `keeps_later_expiry` is true, an existing later expiry on a shared
    /// session is retained; otherwise the session's expiry is reset directly.
    fn reauthenticate(
        &self,
        session: &Scoped<UserSession>,
        keeps_later_expiry: bool,
    ) -> impl Future<Output = Result<(), SessionError>> + Send;

    /// Detach the SSO cookie from the session, so it can no longer resume the
    /// session at `/auth` while the row itself is kept.
    fn clear_sso_token_hash(
        &self,
        session: &Scoped<UserSession>,
    ) -> impl Future<Output = Result<(), SessionError>> + Send;

    fn attach_device(
        &self,
        session: &Scoped<UserSession>,
        device_session_id: Uuid,
    ) -> impl Future<Output = Result<(), SessionError>> + Send;

    fn detach_device(
        &self,
        session: &Scoped<UserSession>,
    ) -> impl Future<Output = Result<(), SessionError>> + Send;

    fn rotate_sso_token_hash(
        &self,
        session: &Scoped<UserSession>,
        expected_sso_token_hash: &str,
        expected_device_session_id: Uuid,
        new_sso_token_hash: &str,
    ) -> impl Future<Output = Result<(), SessionError>> + Send;

    fn detach_from_device(
        &self,
        session: &Scoped<UserSession>,
        expected_device_session_id: Uuid,
    ) -> impl Future<Output = Result<(), SessionError>> + Send;

    #[allow(clippy::needless_lifetimes)]
    fn find_resumable_by_device<'a>(
        &self,
        device_session_id: Uuid,
        realm_id: Uuid,
        active_sso_token_hash: Option<&'a str>,
        limit: u64,
    ) -> impl Future<Output = Result<Vec<UserSession>, SessionError>> + Send;
}
