use chrono::{DateTime, Duration, Utc};
use ferriskey_trident::entities::{MagicLink, PasswordResetToken};
use uuid::Uuid;

use crate::domain::{
    authentication::{
        ports::{OpenedSsoSession, SessionOrigin},
        value_objects::Identity,
    },
    common::entities::app_errors::CoreError,
    crypto::HashResult,
    realm::entities::RealmId,
    trident::{
        entities::{MfaRecoveryCode, TotpSecret},
        login_mail::QueuedLoginMail,
    },
    user::entities::RequiredAction,
};

pub use webauthn_rs::prelude::{
    CreationChallengeResponse, PublicKeyCredential, RegisterPublicKeyCredential,
    RequestChallengeResponse,
};

pub trait TotpService: Send + Sync + Clone + 'static {
    fn generate_secret(&self) -> Result<TotpSecret, CoreError>;
    fn generate_otpauth_uri(&self, issuer: &str, user_email: &str, secret: &TotpSecret) -> String;
    fn verify(&self, secret: &TotpSecret, code: &str) -> Result<bool, CoreError>;
}

/// Required relying party information for the good use of Webauthn
pub struct WebAuthnRpInfo {
    /// https://www.w3.org/TR/2021/REC-webauthn-2-20210408/#relying-party-identifier
    /// tldr; a hostname which determines the scope of origin for the public key.
    /// e.g: if 'my-app.com' then only origins under 'my-app.com' ('api.my-app.com', 'client.my-app.com', etc.) will be allowed.
    ///
    /// For localhost apps set this to 'localhost'
    pub rp_id: String,

    /// Required for internal validation when receiving a payload from a client.
    /// The server decides which origin is allowed for this specific context. If the client's
    /// payload doesn't match, then no further verification is done and the payload is rejected.
    /// Must be a valid origin format string ! (scheme://host[:port])
    pub allowed_origin: String,
}

pub struct WebAuthnPublicKeyCreateOptionsInput {
    pub session_code: String,
    pub rp_info: WebAuthnRpInfo,
}
/// https://w3c.github.io/webauthn/#dictdef-publickeycredentialrpentity
pub struct WebAuthnPublicKeyCreateOptionsOutput(pub CreationChallengeResponse);

pub struct WebAuthnValidatePublicKeyInput {
    pub rp_info: WebAuthnRpInfo,
    pub session_code: String,
    pub webapp_base_url: String,
    pub second_factor_verified: bool,
    pub credential: RegisterPublicKeyCredential,
    pub origin: SessionOrigin,
}
pub struct WebAuthnValidatePublicKeyOutput {
    pub progress: LoginProgress,
}

/// Where a login stands once one of its steps succeeded: either more required
/// actions are due, or the login is over and the browser goes back to the client.
pub enum LoginProgress {
    ActionsPending(Vec<RequiredAction>),
    Completed {
        login_url: String,
        sso_session: Option<OpenedSsoSession>,
    },
}

impl std::fmt::Debug for LoginProgress {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ActionsPending(actions) => {
                f.debug_tuple("ActionsPending").field(actions).finish()
            }
            Self::Completed { login_url, .. } => f
                .debug_struct("Completed")
                .field("login_url", login_url)
                .finish_non_exhaustive(),
        }
    }
}

pub struct WebAuthnPublicKeyRequestOptionsInput {
    pub realm_name: String,
    pub session_code: String,
    pub rp_info: WebAuthnRpInfo,
}
pub struct WebAuthnPublicKeyRequestOptionsOutput(pub RequestChallengeResponse);

pub struct WebAuthnPublicKeyAuthenticateInput {
    pub realm_name: String,
    pub session_code: String,
    pub webapp_base_url: String,
    pub rp_info: WebAuthnRpInfo,
    pub credential: PublicKeyCredential,
    pub origin: SessionOrigin,
}
pub struct WebAuthnPublicKeyAuthenticateOutput {
    pub login_url: String,
    pub sso_session: Option<OpenedSsoSession>,
}

pub struct PasskeyRequestOptionsInput {
    pub realm_name: String,
    pub session_code: String,
    pub username: Option<String>,
    pub rp_info: WebAuthnRpInfo,
}

pub struct PasskeyAuthenticateInput {
    pub realm_name: String,
    pub session_code: String,
    pub webapp_base_url: String,
    pub rp_info: WebAuthnRpInfo,
    pub credential: PublicKeyCredential,
    pub remember_me: bool,
    pub origin: SessionOrigin,
}

pub struct PasskeyAuthenticateOutput {
    pub login_url: String,
    pub sso_session: Option<OpenedSsoSession>,
}

pub struct ChallengeOtpInput {
    pub session_code: String,
    pub webapp_base_url: String,
    pub code: String,
    pub origin: SessionOrigin,
}

pub struct ChallengeOtpOutput {
    pub progress: LoginProgress,
}

pub struct SetupOtpInput {
    pub issuer: String,
}

pub struct SetupOtpOutput {
    pub secret: String,
    pub otpauth_uri: String,
}

pub struct UpdatePasswordInput {
    pub realm_name: String,
    pub session_code: String,
    pub webapp_base_url: String,
    pub second_factor_verified: bool,
    pub value: String,
    pub origin: SessionOrigin,
}

#[derive(Debug)]
pub struct UpdatePasswordOutput {
    pub progress: LoginProgress,
    /// The password was already replaced earlier in this login: nothing was
    /// written, the login only moves on.
    pub already_updated: bool,
}

/// Deliberately carries no secret. The secret is read back from the pending
/// `OtpEnrollment` the server itself issued; taking it from the request body made the
/// verification a tautology and let a caller enrol a secret of their choosing (FK-003).
pub struct VerifyOtpInput {
    pub realm_name: String,
    pub session_code: String,
    pub webapp_base_url: String,
    pub second_factor_verified: bool,
    pub code: String,
    pub label: Option<String>,
    pub origin: SessionOrigin,
}

pub struct VerifyOtpOutput {
    pub message: String,
    pub user_id: Uuid,
    pub progress: LoginProgress,
}

pub struct GenerateRecoveryCodeInput {
    pub realm_name: String,
    pub session_id: Uuid,
    pub elevation_id: Uuid,
    pub amount: u8,
    pub format: String,
}

pub struct GenerateRecoveryCodeOutput {
    pub codes: Vec<String>,
}

pub struct BurnRecoveryCodeInput {
    pub realm_name: String,
    pub session_code: String,
    pub webapp_base_url: String,
    pub format: String,
    pub code: String,
    pub origin: SessionOrigin,
}

pub struct BurnRecoveryCodeOutput {
    pub progress: LoginProgress,
}

pub struct MagicLinkInput {
    pub realm_name: String,
    pub email: String,
    pub base_url: String,
    /// Session code from the FERRISKEY_SESSION cookie at send time,
    /// stored so verify can use the correct AuthSession without an OAuth redirect.
    pub session_code: Option<String>,
    /// The "remember me" choice, applied when the link completes the login.
    pub remember_me: bool,
    pub user_agent: Option<String>,
}

pub struct VerifyMagicLinkInput {
    pub magic_token_id: Uuid,
    pub magic_token: String,
    pub webapp_base_url: String,
    pub browser_session: Option<Uuid>,
    pub origin: SessionOrigin,
}

pub struct RequestPasswordResetInput {
    pub realm_name: String,
    pub email: String,
    pub base_url: String,
    /// Session code from the FERRISKEY_SESSION cookie at request time,
    /// stored so completion can resume the original OAuth flow.
    pub session_code: Option<String>,
    pub user_agent: Option<String>,
}

pub struct CompletePasswordResetInput {
    pub token_id: Uuid,
    pub token: String,
    pub new_password: String,
    pub webapp_base_url: String,
    pub browser_session: Option<Uuid>,
    pub origin: SessionOrigin,
}

pub struct CompletePasswordResetOutput {
    pub user_id: Uuid,
    pub realm_id: Uuid,
    /// When the password reset was initiated inside an OAuth flow, this is the
    /// login URL (containing an authorization code) the browser should be
    /// redirected to so the original client gets its callback.
    pub login_url: Option<String>,
    /// The SSO session opened alongside `login_url`, for the browser's cookie.
    pub sso_session: Option<OpenedSsoSession>,
}

#[derive(Debug)]
pub struct VerifyMagicLinkOutput {
    pub login_url: String,
    pub sso_session: Option<OpenedSsoSession>,
}

pub struct VerifyResetTokenInput {
    pub token_id: Uuid,
}

/// A TOTP secret proposed by `setup_otp` and awaiting confirmation by `verify_otp`.
///
/// It exists because the server previously kept no record of the secret it had just
/// generated: `verify_otp` took the secret back from the request body and checked the
/// submitted code against it, which is a tautology that always succeeds. The
/// enrolment is the server-side state that makes the check meaningful (FK-003).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OtpEnrollment {
    pub id: Uuid,
    pub user_id: Uuid,
    /// Base32, as stored for active OTP credentials.
    pub secret: String,
    pub expires_at: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
}

#[cfg_attr(test, mockall::automock)]
pub trait OtpEnrollmentRepository: Send + Sync {
    /// Record a candidate secret, replacing any enrolment already pending for this
    /// user. Restarting the setup flow must invalidate the previous candidate.
    fn start_enrollment(
        &self,
        user_id: Uuid,
        secret: String,
        expires_at: DateTime<Utc>,
    ) -> impl Future<Output = Result<OtpEnrollment, CoreError>> + Send;

    /// Atomically claim the live enrolment for this user, or return `None` when there
    /// is none, it has expired, or it has already been claimed.
    ///
    /// Single-use is enforced here rather than by the caller: two concurrent
    /// `verify_otp` calls must not both succeed against the same candidate secret.
    fn consume_enrollment(
        &self,
        user_id: Uuid,
        now: DateTime<Utc>,
    ) -> impl Future<Output = Result<Option<OtpEnrollment>, CoreError>> + Send;

    /// Drop any pending enrolment for this user, used when an enrolment is abandoned.
    fn clear_enrollments(
        &self,
        user_id: Uuid,
    ) -> impl Future<Output = Result<u64, CoreError>> + Send;
}

#[cfg_attr(test, mockall::automock)]
pub trait RecoveryCodeRepository: Send + Sync {
    fn generate_recovery_code(&self) -> MfaRecoveryCode;
    fn generate_n_recovery_code(&self, n: usize) -> Vec<MfaRecoveryCode> {
        let mut out = Vec::<MfaRecoveryCode>::with_capacity(n);
        for _ in 0..n {
            out.push(self.generate_recovery_code());
        }
        out
    }

    /// Returns a string safe for long term storage
    /// Generally this is just hashing the code using an internal hasher
    fn secure_for_storage(
        &self,
        code: &MfaRecoveryCode,
    ) -> impl Future<Output = Result<HashResult, CoreError>> + Send;

    /// Compares the given human-readable formatted code against a stored credential
    fn verify(
        &self,
        in_code: &MfaRecoveryCode,
        secret_data: &str,
        hash_iterations: u32,
        algorithm: &str,
        salt: &str,
    ) -> impl Future<Output = Result<bool, CoreError>> + Send;
}

pub trait RecoveryCodeFormatter: Send + Sync {
    /// Returns a formatted string representing the code
    fn format(code: &MfaRecoveryCode) -> String;
    /// Returns wether or not a user string matches the expected format
    /// for this formatter.
    /// `decode` implementations must call this beforehand
    fn validate(code: &str) -> bool;
    /// Builds a code from a user string
    fn decode(code: String) -> Result<MfaRecoveryCode, CoreError>;
}

pub trait TridentService: Send + Sync {
    fn generate_recovery_code(
        &self,
        identity: Identity,
        input: GenerateRecoveryCodeInput,
    ) -> impl Future<Output = Result<GenerateRecoveryCodeOutput, CoreError>> + Send;
    fn burn_recovery_code(
        &self,
        identity: Identity,
        input: BurnRecoveryCodeInput,
    ) -> impl Future<Output = Result<BurnRecoveryCodeOutput, CoreError>> + Send;
    fn webauthn_public_key_create_options(
        &self,
        identity: Identity,
        input: WebAuthnPublicKeyCreateOptionsInput,
    ) -> impl Future<Output = Result<WebAuthnPublicKeyCreateOptionsOutput, CoreError>> + Send;
    fn webauthn_public_key_create(
        &self,
        identity: Identity,
        input: WebAuthnValidatePublicKeyInput,
    ) -> impl Future<Output = Result<WebAuthnValidatePublicKeyOutput, CoreError>> + Send;
    fn webauthn_public_key_request_options(
        &self,
        identity: Identity,
        input: WebAuthnPublicKeyRequestOptionsInput,
    ) -> impl Future<Output = Result<WebAuthnPublicKeyRequestOptionsOutput, CoreError>> + Send;
    fn webauthn_public_key_authenticate(
        &self,
        identity: Identity,
        input: WebAuthnPublicKeyAuthenticateInput,
    ) -> impl Future<Output = Result<WebAuthnPublicKeyAuthenticateOutput, CoreError>> + Send;

    fn challenge_otp(
        &self,
        identity: Identity,
        input: ChallengeOtpInput,
    ) -> impl Future<Output = Result<ChallengeOtpOutput, CoreError>> + Send;
    fn setup_otp(
        &self,
        identity: Identity,
        input: SetupOtpInput,
    ) -> impl Future<Output = Result<SetupOtpOutput, CoreError>> + Send;
    fn update_password(
        &self,
        identity: Identity,
        input: UpdatePasswordInput,
    ) -> impl Future<Output = Result<UpdatePasswordOutput, CoreError>> + Send;
    fn verify_otp(
        &self,
        identity: Identity,
        input: VerifyOtpInput,
    ) -> impl Future<Output = Result<VerifyOtpOutput, CoreError>> + Send;
    fn passkey_request_options(
        &self,
        input: PasskeyRequestOptionsInput,
    ) -> impl Future<Output = Result<WebAuthnPublicKeyRequestOptionsOutput, CoreError>> + Send;

    fn passkey_authenticate(
        &self,
        input: PasskeyAuthenticateInput,
    ) -> impl Future<Output = Result<PasskeyAuthenticateOutput, CoreError>> + Send;

    fn generate_magic_link(
        &self,
        input: MagicLinkInput,
    ) -> impl Future<Output = Result<(), CoreError>> + Send;
    fn verify_magic_link(
        &self,
        input: VerifyMagicLinkInput,
    ) -> impl Future<Output = Result<VerifyMagicLinkOutput, CoreError>> + Send;

    fn request_password_reset(
        &self,
        input: RequestPasswordResetInput,
    ) -> impl Future<Output = Result<(), CoreError>> + Send;

    fn complete_password_reset(
        &self,
        input: CompletePasswordResetInput,
    ) -> impl Future<Output = Result<CompletePasswordResetOutput, CoreError>> + Send;

    fn verify_reset_token(
        &self,
        input: VerifyResetTokenInput,
    ) -> impl Future<Output = Result<(), CoreError>> + Send;
}

#[cfg_attr(test, mockall::automock)]
pub trait MagicLinkRepository: Send + Sync {
    fn create_magic_link(
        &self,
        user_id: Uuid,
        realm_id: Uuid,
        magic_token_id: Uuid,
        magic_token_hash: &str,
        expires_at: DateTime<Utc>,
        auth_session_code: Option<Uuid>,
    ) -> impl Future<Output = Result<(), CoreError>> + Send;

    fn get_by_token_id(
        &self,
        magic_token_id: Uuid,
    ) -> impl Future<Output = Result<Option<MagicLink>, CoreError>> + Send;

    fn delete_by_token_id(
        &self,
        magic_token_id: Uuid,
    ) -> impl Future<Output = Result<(), CoreError>> + Send;

    fn count_active_by_user_id(
        &self,
        user_id: Uuid,
    ) -> impl Future<Output = Result<i64, CoreError>> + Send;

    fn delete_expired(
        &self,
        before: DateTime<Utc>,
        limit: u64,
    ) -> impl Future<Output = Result<u64, CoreError>> + Send;
}

#[cfg_attr(test, mockall::automock)]
pub trait PasswordResetTokenRepository: Send + Sync {
    fn create(
        &self,
        token: &PasswordResetToken,
    ) -> impl Future<Output = Result<(), CoreError>> + Send;

    fn get_by_token_id(
        &self,
        token_id: Uuid,
    ) -> impl Future<Output = Result<Option<PasswordResetToken>, CoreError>> + Send;

    fn delete_by_token_id(
        &self,
        token_id: Uuid,
    ) -> impl Future<Output = Result<(), CoreError>> + Send;

    fn delete_all_by_user_id(
        &self,
        user_id: Uuid,
    ) -> impl Future<Output = Result<(), CoreError>> + Send;

    fn count_active_by_user_id(
        &self,
        user_id: Uuid,
    ) -> impl Future<Output = Result<i64, CoreError>> + Send;

    fn delete_expired(
        &self,
        before: DateTime<Utc>,
        limit: u64,
    ) -> impl Future<Output = Result<u64, CoreError>> + Send;
}

#[cfg_attr(test, mockall::automock)]
pub trait LoginMailOutbox: Send + Sync {
    fn enqueue(&self, mail: &QueuedLoginMail)
    -> impl Future<Output = Result<(), CoreError>> + Send;

    fn claim_next(
        &self,
        lease: Duration,
        busy_realms: &[RealmId],
    ) -> impl Future<Output = Result<Option<QueuedLoginMail>, CoreError>> + Send;

    fn issue_token(
        &self,
        mail: &QueuedLoginMail,
        token_id: Uuid,
        token_hash: &str,
    ) -> impl Future<Output = Result<bool, CoreError>> + Send;

    fn complete(
        &self,
        mail: &QueuedLoginMail,
    ) -> impl Future<Output = Result<(), CoreError>> + Send;

    fn discard(&self, mail: &QueuedLoginMail)
    -> impl Future<Output = Result<(), CoreError>> + Send;

    fn retry_at(
        &self,
        mail: &QueuedLoginMail,
        next_attempt_at: DateTime<Utc>,
    ) -> impl Future<Output = Result<(), CoreError>> + Send;
}
