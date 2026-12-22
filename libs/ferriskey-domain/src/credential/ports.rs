use uuid::Uuid;
use webauthn_rs::prelude::{AuthenticationResult, Passkey};

use crate::auth::Identity;
use crate::common::app_errors::CoreError;
use crate::credential::entities::{
    Credential, CredentialError, CredentialOverview, DeleteCredentialInput, GetCredentialsInput,
};
use crate::crypto::HashResult;
use crate::realm::scope::Scoped;
use crate::user::entities::User;

pub trait CredentialService: Send + Sync {
    fn get_credentials(
        &self,
        identity: Identity,
        input: GetCredentialsInput,
    ) -> impl Future<Output = Result<Vec<CredentialOverview>, CoreError>> + Send;
    fn delete_credential(
        &self,
        identity: Identity,
        input: DeleteCredentialInput,
    ) -> impl Future<Output = Result<(), CoreError>> + Send;
}

#[cfg_attr(any(test, feature = "mock"), mockall::automock)]
pub trait CredentialRepository: Send + Sync {
    fn create_credential(
        &self,
        user_id: Uuid,
        credential_type: String,
        hash_result: HashResult,
        label: String,
        temporary: bool,
    ) -> impl Future<Output = Result<Credential, CredentialError>> + Send;

    fn get_password_credential(
        &self,
        user_id: Uuid,
    ) -> impl Future<Output = Result<Credential, CredentialError>> + Send;

    /// `temporary` is written, not preserved: a rehash must carry the current value
    /// through, while a self-service change must clear it. Leaving the column alone
    /// would keep an admin-set temporary password temporary after the user replaced
    /// it, and the login flow would ask them to change it again, forever.
    fn update_password_credential(
        &self,
        user_id: Uuid,
        expected_secret_data: &str,
        hash_result: HashResult,
        temporary: bool,
    ) -> impl Future<Output = Result<(), CredentialError>> + Send;

    fn has_password_credential(
        &self,
        user_id: Uuid,
    ) -> impl Future<Output = Result<bool, CredentialError>> + Send;

    fn delete_password_credential(
        &self,
        user_id: Uuid,
    ) -> impl Future<Output = Result<(), CredentialError>> + Send;

    fn set_password_credential(
        &self,
        user_id: Uuid,
        hash_result: HashResult,
        temporary: bool,
    ) -> impl Future<Output = Result<(), CredentialError>> + Send;

    fn get_credentials_by_user_id(
        &self,
        user_id: Uuid,
    ) -> impl Future<Output = Result<Vec<Credential>, CredentialError>> + Send;
    fn delete_by_id(
        &self,
        user: &Scoped<User>,
        credential_id: Uuid,
    ) -> impl Future<Output = Result<(), CredentialError>> + Send;
    fn create_custom_credential(
        &self,
        user_id: Uuid,
        credential_type: String, // "TOTP", "WEBAUTHN", etc.
        secret_data: String,     // base32 pour TOTP
        label: Option<String>,
        credential_data: serde_json::Value,
    ) -> impl Future<Output = Result<Credential, CredentialError>> + Send;

    /// Atomically replaces any existing OTP credential for `user_id` with a new
    /// one inside a transaction, avoiding unique-index conflicts during re-enrollment.
    fn replace_otp_credential(
        &self,
        user_id: Uuid,
        secret_data: String,
        label: Option<String>,
        credential_data: serde_json::Value,
    ) -> impl Future<Output = Result<Credential, CredentialError>> + Send;

    fn create_recovery_code_credentials(
        &self,
        user_id: Uuid,
        hash: Vec<HashResult>,
    ) -> impl Future<Output = Result<(), CredentialError>> + Send;

    fn create_webauthn_credential(
        &self,
        user_id: Uuid,
        webauthn_credential: Passkey,
    ) -> impl Future<Output = Result<Credential, CredentialError>> + Send;

    fn get_webauthn_public_key_credentials(
        &self,
        user_id: Uuid,
    ) -> impl Future<Output = Result<Vec<Credential>, CredentialError>> + Send;

    fn get_webauthn_credential_by_credential_id_and_user(
        &self,
        credential_id: &[u8],
        user: &Scoped<User>,
    ) -> impl Future<Output = Result<Option<Credential>, CredentialError>> + Send;

    /// Sometimes webauthn credential needs an internal counter updated after auth attempt
    fn update_webauthn_credential(
        &self,
        user: &Scoped<User>,
        auth_result: &AuthenticationResult,
    ) -> impl Future<Output = Result<bool, CredentialError>> + Send;
}
