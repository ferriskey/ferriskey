use std::sync::Arc;

use chrono::{DateTime, Utc};
use uuid::Uuid;

use crate::domain::authentication::ports::{OpenedSsoSession, SsoSessionPort};
use crate::domain::authentication::value_objects::Identity;
use crate::domain::client::ports::{ClientRepository, RedirectUriRepository};
use crate::domain::common::entities::app_errors::CoreError;
use crate::domain::credential::ports::CredentialRepository;
use crate::domain::crypto::HasherRepository;
use crate::domain::password_policy::repository::PasswordPolicyRepository;
use crate::domain::realm::ports::RealmRepository;
use crate::domain::seawatch::ports::SecurityEventRepository;
use crate::domain::session::ports::TokenRevocationPort;
use crate::domain::trident::ports::{
    ActionTokenRepository, LoginMailOutbox, OtpEnrollmentRepository, PasswordResetTokenRepository,
    RegisterPublicKeyCredential, SetupOtpOutput, WebAuthnPublicKeyCreateOptionsOutput,
    WebAuthnRpInfo,
};
use crate::domain::user::entities::RequiredAction;
use crate::domain::user::ports::{UserPolicy, UserRepository, UserRequiredActionRepository};

mod flow;
mod send;
#[cfg(test)]
mod tests;

pub(super) const MIN_ACTION_TOKEN_LIFESPAN_SECONDS: u32 = 60;
pub(super) const OTP_ENROLLMENT_TTL_MINUTES: i64 = 5;
pub(super) const WEBAUTHN_CHALLENGE_TTL_MINUTES: i64 = 5;

#[derive(Debug, Clone)]
pub struct SendExecuteActionsEmailInput {
    pub realm_name: String,
    pub user_id: Uuid,
    pub actions: Vec<RequiredAction>,
    pub client_id: Option<String>,
    pub redirect_uri: Option<String>,
    pub lifespan_seconds: Option<u32>,
    pub base_url: String,
    pub user_agent: Option<String>,
}

#[derive(Debug, Clone)]
pub struct StartExecuteActionsInput {
    pub realm_name: String,
    pub token_id: Uuid,
    pub token: String,
    pub webapp_base_url: String,
}

#[derive(Debug, Clone)]
pub struct ExecuteActionsStatusInput {
    pub realm_name: String,
    pub token_id: Uuid,
    pub execution_token: String,
}

#[derive(Debug, Clone)]
pub struct ExecuteActionUpdatePasswordInput {
    pub realm_name: String,
    pub token_id: Uuid,
    pub execution_token: String,
    pub new_password: String,
    pub webapp_base_url: String,
}

#[derive(Debug, Clone)]
pub struct ExecuteActionSetupOtpInput {
    pub realm_name: String,
    pub token_id: Uuid,
    pub execution_token: String,
    pub issuer: String,
}

#[derive(Debug, Clone)]
pub struct ExecuteActionVerifyOtpInput {
    pub realm_name: String,
    pub token_id: Uuid,
    pub execution_token: String,
    pub code: String,
    pub label: String,
    pub webapp_base_url: String,
}

#[derive(Debug, Clone)]
pub struct ExecuteActionWebAuthnOptionsInput {
    pub realm_name: String,
    pub token_id: Uuid,
    pub execution_token: String,
    pub rp_info: WebAuthnRpInfo,
}

#[derive(Debug, Clone)]
pub struct ExecuteActionWebAuthnCreateInput {
    pub realm_name: String,
    pub token_id: Uuid,
    pub execution_token: String,
    pub rp_info: WebAuthnRpInfo,
    pub credential: RegisterPublicKeyCredential,
    pub webapp_base_url: String,
}

#[derive(Debug, Clone)]
pub struct ExecuteActionsStatus {
    pub email: String,
    pub current_action: RequiredAction,
    pub remaining_actions: Vec<RequiredAction>,
    pub completed_actions: Vec<RequiredAction>,
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub enum ExecuteActionsProgress {
    Pending {
        token_id: Uuid,
        execution_token: Option<String>,
        email: String,
        current_action: RequiredAction,
        remaining_actions: Vec<RequiredAction>,
        completed_actions: Vec<RequiredAction>,
        expires_at: DateTime<Utc>,
    },
    Completed {
        redirect_url: String,
        completed_actions: Vec<RequiredAction>,
        sso_session: OpenedSsoSession,
    },
}

pub trait ExecuteActionsService: Send + Sync {
    fn send_execute_actions_email(
        &self,
        identity: Identity,
        input: SendExecuteActionsEmailInput,
    ) -> impl Future<Output = Result<(), CoreError>> + Send;

    fn start_execute_actions(
        &self,
        input: StartExecuteActionsInput,
    ) -> impl Future<Output = Result<ExecuteActionsProgress, CoreError>> + Send;

    fn get_execute_actions_status(
        &self,
        input: ExecuteActionsStatusInput,
    ) -> impl Future<Output = Result<ExecuteActionsStatus, CoreError>> + Send;

    fn execute_action_update_password(
        &self,
        input: ExecuteActionUpdatePasswordInput,
    ) -> impl Future<Output = Result<ExecuteActionsProgress, CoreError>> + Send;

    fn execute_action_setup_otp(
        &self,
        input: ExecuteActionSetupOtpInput,
    ) -> impl Future<Output = Result<SetupOtpOutput, CoreError>> + Send;

    fn execute_action_verify_otp(
        &self,
        input: ExecuteActionVerifyOtpInput,
    ) -> impl Future<Output = Result<ExecuteActionsProgress, CoreError>> + Send;

    fn execute_action_webauthn_create_options(
        &self,
        input: ExecuteActionWebAuthnOptionsInput,
    ) -> impl Future<Output = Result<WebAuthnPublicKeyCreateOptionsOutput, CoreError>> + Send;

    fn execute_action_webauthn_create(
        &self,
        input: ExecuteActionWebAuthnCreateInput,
    ) -> impl Future<Output = Result<ExecuteActionsProgress, CoreError>> + Send;
}

#[derive(Clone, Debug)]
pub struct ExecuteActionsServiceImpl<
    RR,
    UR,
    CR,
    RUR,
    ATR,
    LMO,
    CRED,
    H,
    URA,
    PPR,
    PRTR,
    OER,
    TRV,
    SSO,
    SE,
    POL,
> where
    RR: RealmRepository,
    UR: UserRepository,
    CR: ClientRepository,
    RUR: RedirectUriRepository,
    ATR: ActionTokenRepository,
    LMO: LoginMailOutbox,
    CRED: CredentialRepository,
    H: HasherRepository,
    URA: UserRequiredActionRepository,
    PPR: PasswordPolicyRepository,
    PRTR: PasswordResetTokenRepository,
    OER: OtpEnrollmentRepository,
    TRV: TokenRevocationPort,
    SSO: SsoSessionPort,
    SE: SecurityEventRepository,
    POL: UserPolicy,
{
    pub(crate) realm_repository: Arc<RR>,
    pub(crate) user_repository: Arc<UR>,
    pub(crate) client_repository: Arc<CR>,
    pub(crate) redirect_uri_repository: Arc<RUR>,
    pub(crate) action_token_repository: Arc<ATR>,
    pub(crate) login_mail_outbox: Arc<LMO>,
    pub(crate) credential_repository: Arc<CRED>,
    pub(crate) hasher_repository: Arc<H>,
    pub(crate) user_required_action_repository: Arc<URA>,
    pub(crate) password_policy_repository: Arc<PPR>,
    pub(crate) password_reset_token_repository: Arc<PRTR>,
    pub(crate) otp_enrollment_repository: Arc<OER>,
    pub(crate) token_revocation: Arc<TRV>,
    pub(crate) sso_session: Arc<SSO>,
    pub(crate) security_event_repository: Arc<SE>,
    pub(crate) policy: Arc<POL>,
}

impl<RR, UR, CR, RUR, ATR, LMO, CRED, H, URA, PPR, PRTR, OER, TRV, SSO, SE, POL>
    ExecuteActionsServiceImpl<
        RR,
        UR,
        CR,
        RUR,
        ATR,
        LMO,
        CRED,
        H,
        URA,
        PPR,
        PRTR,
        OER,
        TRV,
        SSO,
        SE,
        POL,
    >
where
    RR: RealmRepository,
    UR: UserRepository,
    CR: ClientRepository,
    RUR: RedirectUriRepository,
    ATR: ActionTokenRepository,
    LMO: LoginMailOutbox,
    CRED: CredentialRepository,
    H: HasherRepository,
    URA: UserRequiredActionRepository,
    PPR: PasswordPolicyRepository,
    PRTR: PasswordResetTokenRepository,
    OER: OtpEnrollmentRepository,
    TRV: TokenRevocationPort,
    SSO: SsoSessionPort,
    SE: SecurityEventRepository,
    POL: UserPolicy,
{
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        realm_repository: Arc<RR>,
        user_repository: Arc<UR>,
        client_repository: Arc<CR>,
        redirect_uri_repository: Arc<RUR>,
        action_token_repository: Arc<ATR>,
        login_mail_outbox: Arc<LMO>,
        credential_repository: Arc<CRED>,
        hasher_repository: Arc<H>,
        user_required_action_repository: Arc<URA>,
        password_policy_repository: Arc<PPR>,
        password_reset_token_repository: Arc<PRTR>,
        otp_enrollment_repository: Arc<OER>,
        token_revocation: Arc<TRV>,
        sso_session: Arc<SSO>,
        security_event_repository: Arc<SE>,
        policy: Arc<POL>,
    ) -> Self {
        Self {
            realm_repository,
            user_repository,
            client_repository,
            redirect_uri_repository,
            action_token_repository,
            login_mail_outbox,
            credential_repository,
            hasher_repository,
            user_required_action_repository,
            password_policy_repository,
            password_reset_token_repository,
            otp_enrollment_repository,
            token_revocation,
            sso_session,
            security_event_repository,
            policy,
        }
    }
}

impl<RR, UR, CR, RUR, ATR, LMO, CRED, H, URA, PPR, PRTR, OER, TRV, SSO, SE, POL>
    ExecuteActionsService
    for ExecuteActionsServiceImpl<
        RR,
        UR,
        CR,
        RUR,
        ATR,
        LMO,
        CRED,
        H,
        URA,
        PPR,
        PRTR,
        OER,
        TRV,
        SSO,
        SE,
        POL,
    >
where
    RR: RealmRepository,
    UR: UserRepository,
    CR: ClientRepository,
    RUR: RedirectUriRepository,
    ATR: ActionTokenRepository,
    LMO: LoginMailOutbox,
    CRED: CredentialRepository,
    H: HasherRepository,
    URA: UserRequiredActionRepository,
    PPR: PasswordPolicyRepository,
    PRTR: PasswordResetTokenRepository,
    OER: OtpEnrollmentRepository,
    TRV: TokenRevocationPort,
    SSO: SsoSessionPort,
    SE: SecurityEventRepository,
    POL: UserPolicy,
{
    async fn send_execute_actions_email(
        &self,
        identity: Identity,
        input: SendExecuteActionsEmailInput,
    ) -> Result<(), CoreError> {
        ExecuteActionsServiceImpl::send_execute_actions_email(self, identity, input).await
    }

    async fn start_execute_actions(
        &self,
        input: StartExecuteActionsInput,
    ) -> Result<ExecuteActionsProgress, CoreError> {
        self.start_execute_actions_flow(input).await
    }

    async fn get_execute_actions_status(
        &self,
        input: ExecuteActionsStatusInput,
    ) -> Result<ExecuteActionsStatus, CoreError> {
        self.get_execute_actions_status_flow(input).await
    }

    async fn execute_action_update_password(
        &self,
        input: ExecuteActionUpdatePasswordInput,
    ) -> Result<ExecuteActionsProgress, CoreError> {
        self.execute_action_update_password_flow(input).await
    }

    async fn execute_action_setup_otp(
        &self,
        input: ExecuteActionSetupOtpInput,
    ) -> Result<SetupOtpOutput, CoreError> {
        self.execute_action_setup_otp_flow(input).await
    }

    async fn execute_action_verify_otp(
        &self,
        input: ExecuteActionVerifyOtpInput,
    ) -> Result<ExecuteActionsProgress, CoreError> {
        self.execute_action_verify_otp_flow(input).await
    }

    async fn execute_action_webauthn_create_options(
        &self,
        input: ExecuteActionWebAuthnOptionsInput,
    ) -> Result<WebAuthnPublicKeyCreateOptionsOutput, CoreError> {
        self.execute_action_webauthn_create_options_flow(input)
            .await
    }

    async fn execute_action_webauthn_create(
        &self,
        input: ExecuteActionWebAuthnCreateInput,
    ) -> Result<ExecuteActionsProgress, CoreError> {
        self.execute_action_webauthn_create_flow(input).await
    }
}
