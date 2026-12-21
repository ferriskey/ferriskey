use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use ferriskey_domain::common::app_errors::CoreError;
use ferriskey_domain::realm::scope::{Scoped, Unscoped};
use ferriskey_domain::user::entities::User;

use super::entities::EmailVerificationToken;

#[derive(Debug, Clone)]
pub struct CreateEmailVerificationTokenInput {
    pub user_id: Uuid,
    pub realm_id: Uuid,
    pub token_hash: String,
    pub email: String,
    pub expires_at: DateTime<Utc>,
}

#[cfg_attr(any(test, feature = "mock"), mockall::automock)]
pub trait EmailVerificationTokenRepository: Send + Sync {
    fn create(
        &self,
        input: CreateEmailVerificationTokenInput,
    ) -> impl std::future::Future<Output = Result<EmailVerificationToken, CoreError>> + Send;

    fn find_valid_by_hash(
        &self,
        token_hash: &str,
        realm_id: Uuid,
    ) -> impl std::future::Future<
        Output = Result<Option<Unscoped<EmailVerificationToken>>, CoreError>,
    > + Send;

    /// Find a token by hash, regardless of whether it's been used or expired.
    /// Used for idempotency checks when a token was already processed.
    fn find_by_hash(
        &self,
        token_hash: &str,
        realm_id: Uuid,
    ) -> impl std::future::Future<
        Output = Result<Option<Unscoped<EmailVerificationToken>>, CoreError>,
    > + Send;

    fn mark_used(
        &self,
        token: &Scoped<EmailVerificationToken>,
    ) -> impl std::future::Future<Output = Result<(), CoreError>> + Send;

    fn delete_by_user_id(
        &self,
        user: &Scoped<User>,
    ) -> impl std::future::Future<Output = Result<u64, CoreError>> + Send;

    fn delete_expired(
        &self,
        before: DateTime<Utc>,
        limit: u64,
    ) -> impl std::future::Future<Output = Result<u64, CoreError>> + Send;
}

#[cfg_attr(any(test, feature = "mock"), mockall::automock)]
pub trait EmailVerificationService: Send + Sync {
    fn send_verification_email(
        &self,
        user_id: Uuid,
        realm_name: String,
        base_url: String,
        user_agent: Option<String>,
    ) -> impl std::future::Future<Output = Result<(), CoreError>> + Send;

    fn verify_email(
        &self,
        realm_name: String,
        token: String,
    ) -> impl std::future::Future<Output = Result<VerifyEmailResult, CoreError>> + Send;
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct VerifyEmailResult {
    pub user_id: Uuid,
    pub verified: bool,
}
