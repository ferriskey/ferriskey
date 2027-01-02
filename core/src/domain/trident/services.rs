use std::{
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use chrono::{Duration, Utc};
use ferriskey_compass::{
    entities::{FlowId, FlowStepName},
    recorder::FlowRecorder,
    value_objects::StepOutcome,
};
use ferriskey_domain::elevation::entities::ElevationId;
use ferriskey_domain::elevation::ports::ElevationRepository;
use ferriskey_domain::elevation::{self, Claim};
use ferriskey_domain::generate_uuid_v7;
use ferriskey_security::crypto::password_check::verify_password_hash;
use futures::future::try_join_all;
use hmac::{Hmac, KeyInit, Mac};
use rand::RngExt;
use sha1::Sha1;
use tracing::{debug, error, info, warn};
use uuid::Uuid;
use webauthn_rs::prelude::*;

use crate::{
    domain::{
        authentication::{
            assurance::{AcrLoaMap, AuthenticationFactor, VerifiedFactor},
            entities::{AuthCompletion, AuthSession, WebAuthnChallenge},
            ports::{
                AdmitLoginInput, AuthSessionRepository, LoginAdmission, LoginAdmissionPort,
                OpenedSsoSession, SsoSessionPort,
            },
            services::{consent_error_redirect, format_auth_completion},
            value_objects::Identity,
        },
        common::{entities::app_errors::CoreError, generate_random_token},
        credential::{
            entities::{Credential, CredentialData, CredentialType},
            ports::CredentialRepository,
        },
        crypto::HasherRepository,
        password_policy::{
            entity::PasswordPolicy, repository::PasswordPolicyRepository,
            service::violations_to_core_error, validator,
        },
        realm::{
            entities::{RealmId, RealmScope, Scoped, Unscoped},
            ports::RealmRepository,
        },
        seawatch::{
            entities::{EventStatus, SecurityEvent, SecurityEventType},
            ports::SecurityEventRepository,
        },
        session::ports::TokenRevocationPort,
        trident::{
            entities::{MfaRecoveryCode, PasswordResetToken, TotpSecret},
            login_mail::{
                LoginMailKind, QueuedLoginMail, is_pending_token_hash, pending_token_hash,
            },
            mfa_policy::{PendingAuthStep, pending_auth_step},
            ports::{
                BurnRecoveryCodeInput, BurnRecoveryCodeOutput, ChallengeOtpInput,
                ChallengeOtpOutput, CompletePasswordResetInput, CompletePasswordResetOutput,
                GenerateRecoveryCodeInput, GenerateRecoveryCodeOutput, LoginMailOutbox,
                LoginProgress, MagicLinkInput, MagicLinkRepository, OtpEnrollmentRepository,
                PasskeyAuthenticateInput, PasskeyAuthenticateOutput, PasskeyRequestOptionsInput,
                PasswordResetTokenRepository, RecoveryCodeFormatter, RecoveryCodeRepository,
                RequestPasswordResetInput, SetupOtpInput, SetupOtpOutput, TridentService,
                UpdatePasswordInput, UpdatePasswordOutput, VerifyMagicLinkInput,
                VerifyMagicLinkOutput, VerifyOtpInput, VerifyOtpOutput, VerifyResetTokenInput,
                WebAuthnPublicKeyAuthenticateInput, WebAuthnPublicKeyAuthenticateOutput,
                WebAuthnPublicKeyCreateOptionsInput, WebAuthnPublicKeyCreateOptionsOutput,
                WebAuthnPublicKeyRequestOptionsInput, WebAuthnPublicKeyRequestOptionsOutput,
                WebAuthnRpInfo, WebAuthnValidatePublicKeyInput, WebAuthnValidatePublicKeyOutput,
            },
        },
        user::{
            entities::{RequiredAction, RequiredActionError, User},
            ports::{UserRepository, UserRequiredActionRepository, UserRoleRepository},
        },
        webhook::{
            entities::{webhook_payload::WebhookPayload, webhook_trigger::WebhookTrigger},
            ports::WebhookRepository,
        },
    },
    infrastructure::recovery_code::formatters::{
        B32Split4RecoveryCodeFormatter, RecoveryCodeFormat,
    },
};

type HmacSha1 = Hmac<Sha1>;

/// How long a candidate TOTP secret handed out by `setup_otp` stays claimable by
/// `verify_otp`. Short enough that an abandoned enrolment is not left standing as a
/// second, silently-valid factor.
const OTP_ENROLLMENT_TTL_MINUTES: i64 = 5;
const MAX_ACTIVE_MAGIC_LINKS_PER_AUTH_SESSION: usize = 3;
const MAX_ACTIVE_MAGIC_LINKS_PER_USER: usize = 20;

/// How long a WebAuthn registration challenge stays usable. The challenge was already
/// stamped with `webauthn_challenge_issued_at` but nothing ever read it back.
const WEBAUTHN_CHALLENGE_TTL_MINUTES: i64 = 5;

/// The login a step belongs to, and whether its second factor was answered.
struct LoginStep<'a> {
    session_code: &'a str,
    webapp_base_url: &'a str,
    second_factor_verified: bool,
}

#[derive(Debug)]
pub(crate) enum LoginFinish {
    Completed {
        login_url: String,
        sso_session: OpenedSsoSession,
    },
    ConsentRequired {
        redirect_url: String,
    },
}

impl LoginFinish {
    fn into_parts(self) -> (String, Option<OpenedSsoSession>) {
        match self {
            LoginFinish::Completed {
                login_url,
                sso_session,
            } => (login_url, Some(sso_session)),
            LoginFinish::ConsentRequired { redirect_url } => (redirect_url, None),
        }
    }
}

fn login_url_from(completion: AuthCompletion) -> Result<String, CoreError> {
    completion.into_redirect_url().ok_or_else(|| {
        error!("this login step can only hand back a redirect url, not a form post");

        CoreError::ServiceUnavailable(
            "this login step cannot deliver the requested response".to_string(),
        )
    })
}

pub(crate) fn generate_secret() -> Result<TotpSecret, CoreError> {
    let mut bytes = [0u8; 20];
    rand::rng().fill(&mut bytes[..]);

    let base32 = base32::encode(base32::Alphabet::Rfc4648 { padding: false }, &bytes);

    Ok(TotpSecret::from_base32(&base32))
}

pub(crate) fn generate_otpauth_uri(issuer: &str, user_email: &str, secret: &TotpSecret) -> String {
    let encoded_secret = secret.base32_encoded();

    let issuer_encoded = urlencoding::encode(issuer);
    let label_encoded = urlencoding::encode(user_email);

    format!(
        "otpauth://totp/{label_encoded}?secret={encoded_secret}&issuer={issuer_encoded}&algorithm=SHA1&digits=6&period=30"
    )
}

fn generate_totp_code(secret: &[u8], counter: u64, digits: u32) -> Result<u32, CoreError> {
    let mut mac = HmacSha1::new_from_slice(secret).map_err(|_| CoreError::InternalServerError)?;

    let mut counter_bytes = [0u8; 8];

    counter_bytes.copy_from_slice(&counter.to_be_bytes());

    mac.update(&counter_bytes);

    let hmac_result = mac.finalize().into_bytes();

    let offset = (hmac_result[19] & 0x0f) as usize;
    let code = ((hmac_result[offset] as u32 & 0x7f) << 24)
        | ((hmac_result[offset + 1] as u32) << 16)
        | ((hmac_result[offset + 2] as u32) << 8)
        | (hmac_result[offset + 3] as u32);

    Ok(code % 10u32.pow(digits))
}

pub(crate) fn verify(secret: &TotpSecret, code: &str) -> Result<bool, CoreError> {
    let Ok(expected_code) = code.parse::<u32>() else {
        error!("failed to parse code: {}", code);
        return Ok(false);
    };

    let Ok(secret_bytes) = secret.to_bytes() else {
        error!("failed to convert secret to bytes");
        return Ok(false);
    };

    let time_step = 30;
    let digits = 6;

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system time before UNIX_EPOCH")
        .as_secs();

    let counter = now / time_step;

    let counters_to_check = [counter.saturating_sub(1), counter, counter + 1];

    for &check_counter in counters_to_check.iter() {
        let generated = generate_totp_code(&secret_bytes, check_counter, digits)?;

        if generated == expected_code {
            return Ok(true);
        }
    }

    Ok(false)
}

fn format_code(code: &MfaRecoveryCode, format: RecoveryCodeFormat) -> String {
    match format {
        RecoveryCodeFormat::B32Split4 => B32Split4RecoveryCodeFormatter::format(code),
    }
}

fn decode_string(code: String, format: RecoveryCodeFormat) -> Result<MfaRecoveryCode, CoreError> {
    match format {
        RecoveryCodeFormat::B32Split4 => B32Split4RecoveryCodeFormatter::decode(code),
    }
}

pub(crate) fn build_webauthn_client(rp_info: WebAuthnRpInfo) -> Result<Webauthn, CoreError> {
    let rp_url = Url::parse(&rp_info.allowed_origin).map_err(|e| {
        error!("Failed to parse server_host as URL: {e}");
        CoreError::InternalServerError
    })?;

    WebauthnBuilder::new(&rp_info.rp_id, &rp_url)
        .map_err(|e| {
            error!("Failed to build Webauthn client: {e:?}");
            CoreError::InternalServerError
        })?
        .build()
        .map_err(|e| {
            error!("Failed to build Webauthn client: {e:?}");
            CoreError::InternalServerError
        })
}

#[derive(Clone, Debug)]
pub struct TridentServiceImpl<
    CR,
    RC,
    AS,
    H,
    URA,
    ML,
    UR,
    RR,
    LMO,
    PRT,
    SE,
    WH,
    PPR,
    OER,
    URR,
    TRV,
    SSO,
    EL,
    ADM,
> where
    CR: CredentialRepository,
    RC: RecoveryCodeRepository,
    AS: AuthSessionRepository,
    H: HasherRepository,
    URA: UserRequiredActionRepository,
    ML: MagicLinkRepository,
    UR: UserRepository,
    RR: RealmRepository,
    LMO: LoginMailOutbox,
    PRT: PasswordResetTokenRepository,
    SE: SecurityEventRepository,
    WH: WebhookRepository,
    PPR: PasswordPolicyRepository,
    OER: OtpEnrollmentRepository,
    URR: UserRoleRepository,
    TRV: TokenRevocationPort,
    SSO: SsoSessionPort,
    EL: ElevationRepository,
    ADM: LoginAdmissionPort,
{
    pub(crate) credential_repository: Arc<CR>,
    pub(crate) recovery_code_repository: Arc<RC>,
    pub(crate) auth_session_repository: Arc<AS>,
    pub(crate) hasher_repository: Arc<H>,
    pub(crate) user_required_action_repository: Arc<URA>,
    pub(crate) magic_link_repository: Arc<ML>,
    pub(crate) user_repository: Arc<UR>,
    pub(crate) realm_repository: Arc<RR>,
    pub(crate) login_mail_outbox: Arc<LMO>,
    pub(crate) password_reset_token_repository: Arc<PRT>,
    pub(crate) security_event_repository: Arc<SE>,
    pub(crate) webhook_repository: Arc<WH>,
    pub(crate) password_policy_repository: Arc<PPR>,
    pub(crate) otp_enrollment_repository: Arc<OER>,
    pub(crate) user_role_repository: Arc<URR>,
    pub(crate) token_revocation: Arc<TRV>,
    pub(crate) sso_session: Arc<SSO>,
    pub(crate) elevation_repository: Arc<EL>,
    pub(crate) admission: Arc<ADM>,
    pub(crate) flow_recorder: FlowRecorder,
}

impl<CR, RC, AS, H, URA, ML, UR, RR, LMO, PRT, SE, WH, PPR, OER, URR, TRV, SSO, EL, ADM>
    TridentServiceImpl<
        CR,
        RC,
        AS,
        H,
        URA,
        ML,
        UR,
        RR,
        LMO,
        PRT,
        SE,
        WH,
        PPR,
        OER,
        URR,
        TRV,
        SSO,
        EL,
        ADM,
    >
where
    CR: CredentialRepository,
    RC: RecoveryCodeRepository,
    AS: AuthSessionRepository,
    H: HasherRepository,
    URA: UserRequiredActionRepository,
    ML: MagicLinkRepository,
    UR: UserRepository,
    RR: RealmRepository,
    LMO: LoginMailOutbox,
    PRT: PasswordResetTokenRepository,
    SE: SecurityEventRepository,
    WH: WebhookRepository,
    PPR: PasswordPolicyRepository,
    OER: OtpEnrollmentRepository,
    URR: UserRoleRepository,
    TRV: TokenRevocationPort,
    SSO: SsoSessionPort,
    EL: ElevationRepository,
    ADM: LoginAdmissionPort,
{
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        credential_repository: Arc<CR>,
        recovery_code_repository: Arc<RC>,
        auth_session_repository: Arc<AS>,
        hasher_repository: Arc<H>,
        user_required_action_repository: Arc<URA>,
        magic_link_repository: Arc<ML>,
        user_repository: Arc<UR>,
        realm_repository: Arc<RR>,
        login_mail_outbox: Arc<LMO>,
        password_reset_token_repository: Arc<PRT>,
        security_event_repository: Arc<SE>,
        webhook_repository: Arc<WH>,
        password_policy_repository: Arc<PPR>,
        otp_enrollment_repository: Arc<OER>,
        user_role_repository: Arc<URR>,
        token_revocation: Arc<TRV>,
        sso_session: Arc<SSO>,
        elevation_repository: Arc<EL>,
        admission: Arc<ADM>,
        flow_recorder: FlowRecorder,
    ) -> Self {
        Self {
            credential_repository,
            recovery_code_repository,
            auth_session_repository,
            hasher_repository,
            user_required_action_repository,
            magic_link_repository,
            user_repository,
            realm_repository,
            login_mail_outbox,
            password_reset_token_repository,
            security_event_repository,
            webhook_repository,
            password_policy_repository,
            otp_enrollment_repository,
            user_role_repository,
            token_revocation,
            sso_session,
            elevation_repository,
            admission,
            flow_recorder,
        }
    }

    /// `login` is the login the step belongs to: a level its client asked
    /// for and its factors do not reach yet holds the user to MFA.
    async fn pending_auth_step_for(
        &self,
        user_id: Uuid,
        scope: &RealmScope,
        actions_satisfied_by_path: &[RequiredAction],
        login: Option<&AuthSession>,
    ) -> Result<Option<PendingAuthStep>, CoreError> {
        let user = self
            .user_repository
            .get_by_id(user_id)
            .await?
            .in_realm(scope)?
            .into_inner();

        let credentials = self
            .credential_repository
            .get_credentials_by_user_id(user_id)
            .await
            .map_err(|_| CoreError::GetUserCredentialsError)?;

        let has_otp_credential = credentials
            .iter()
            .any(|credential| credential.credential_type == CredentialType::Otp);
        let has_temporary_password = credentials.iter().any(|credential| credential.temporary);

        let roles = self.user_role_repository.get_user_roles(user_id).await?;

        let settings = self
            .realm_repository
            .get_realm_settings(user.realm_id)
            .await?;

        let persisted_actions = user
            .required_actions
            .into_iter()
            .filter(|action| !actions_satisfied_by_path.contains(action))
            .collect::<Vec<RequiredAction>>();

        let default_acr_loa_map = AcrLoaMap::default();
        let acr_loa_map = settings
            .as_ref()
            .map_or(&default_acr_loa_map, |settings| &settings.acr_loa_map);

        Ok(pending_auth_step(
            &persisted_actions,
            settings.as_ref(),
            &roles,
            has_otp_credential,
            has_temporary_password,
            login.and_then(|login| login.level_still_owed(user_id, acr_loa_map)),
        ))
    }

    async fn step_requires(
        &self,
        user_id: Uuid,
        scope: &RealmScope,
        action: RequiredAction,
        login: Option<&AuthSession>,
    ) -> Result<bool, CoreError> {
        Ok(matches!(
            self.pending_auth_step_for(user_id, scope, &[], login).await?,
            Some(PendingAuthStep::RequiredActions(actions)) if actions.contains(&action)
        ))
    }

    async fn store_auth_code_and_generate_login_url(
        &self,
        auth_session: &AuthSession,
        user_id: Uuid,
        scope: &RealmScope,
        actions_satisfied_by_path: &[RequiredAction],
        webapp_base_url: &str,
    ) -> Result<LoginFinish, CoreError> {
        if let Some(step) = self
            .pending_auth_step_for(
                user_id,
                scope,
                actions_satisfied_by_path,
                Some(auth_session),
            )
            .await?
        {
            warn!(
                user_id = %user_id,
                ?step,
                "refusing to issue an authorization code while an authentication step is due"
            );

            return Err(CoreError::Forbidden(
                "an authentication step is still due for this user".to_string(),
            ));
        }

        self.complete_login(auth_session, user_id, scope, webapp_base_url)
            .await
    }

    /// Move a login forward once one of its steps succeeded. `satisfied` is what
    /// that step just completed, so a failed clean-up of its row cannot send the
    /// user back to it.
    async fn progress_login(
        &self,
        step: LoginStep<'_>,
        user_id: Uuid,
        scope: &RealmScope,
        satisfied: &[RequiredAction],
    ) -> Result<LoginProgress, CoreError> {
        let session_code =
            Uuid::parse_str(step.session_code).map_err(|_| CoreError::SessionCreateError)?;
        let auth_session = self.login_of(session_code, scope).await?;

        match self
            .pending_auth_step_for(user_id, scope, satisfied, Some(&auth_session))
            .await?
        {
            Some(PendingAuthStep::RequiredActions(actions)) => {
                return Ok(LoginProgress::ActionsPending(actions));
            }
            Some(PendingAuthStep::OtpChallenge) if !step.second_factor_verified => {
                warn!(user_id = %user_id, "Refused to complete a login: the OTP was not answered");
                return Err(CoreError::Forbidden(
                    "the second factor of this login is still due".to_string(),
                ));
            }
            _ => {}
        }

        let (login_url, sso_session) = self
            .complete_login(&auth_session, user_id, scope, step.webapp_base_url)
            .await?
            .into_parts();

        Ok(LoginProgress::Completed {
            login_url,
            sso_session,
        })
    }

    async fn login_of(
        &self,
        session_code: Uuid,
        scope: &RealmScope,
    ) -> Result<AuthSession, CoreError> {
        Ok(self
            .auth_session_repository
            .get_by_session_code(session_code)
            .await
            .map_err(|_| CoreError::SessionNotFound)?
            .in_realm(scope)
            .map_err(|_| CoreError::SessionNotFound)?
            .into_inner())
    }

    /// Record on the login a factor `user_id` just answered.
    async fn record_factor(
        &self,
        auth_session: &mut AuthSession,
        user_id: Uuid,
        factor: AuthenticationFactor,
    ) -> Result<(), CoreError> {
        let verified = VerifiedFactor::now(user_id, factor);

        self.auth_session_repository
            .record_verified_factor(auth_session.id, verified)
            .await
            .map_err(|e| {
                warn!(error = ?e, ?factor, "Failed to record a factor on the login");
                CoreError::InternalServerError
            })?;
        auth_session.verified_factors.push(verified);

        Ok(())
    }

    /// Record the "remember me" choice made alongside a first factor that
    /// completes the login on its own (passkey).
    async fn record_remember_me(
        &self,
        auth_session: &mut AuthSession,
        remember_me: bool,
    ) -> Result<(), CoreError> {
        if auth_session.remember_me == remember_me {
            return Ok(());
        }

        self.auth_session_repository
            .set_remember_me(auth_session.id, remember_me)
            .await
            .map_err(|e| {
                warn!(error = ?e, "Failed to record the remember-me choice");
                CoreError::InternalServerError
            })?;
        auth_session.remember_me = remember_me;

        Ok(())
    }

    /// End a login: open the SSO session it completes into, stamp the
    /// authorization code, and bind the two so the code exchange joins that
    /// session instead of opening another one.
    async fn complete_login(
        &self,
        auth_session: &AuthSession,
        user_id: Uuid,
        scope: &RealmScope,
        webapp_base_url: &str,
    ) -> Result<LoginFinish, CoreError> {
        let user = self
            .user_repository
            .get_by_id(user_id)
            .await?
            .in_realm(scope)?
            .into_inner();

        if !user.enabled {
            warn!(user_id = %user_id, "Refused to complete a login: the account is disabled");
            return Err(CoreError::UserDisabled);
        }

        if user.is_locked(Utc::now()) {
            warn!(user_id = %user_id, "Refused to complete a login: the account is locked");
            return Err(CoreError::AccountLocked);
        }

        if user.needs_lockout_reset()
            && let Err(err) = self
                .user_repository
                .reset_failed_login_attempts(user_id)
                .await
        {
            warn!(
                user_id = %user_id,
                error = ?err,
                "Failed to reset failed login attempts while progressing login"
            );
        }

        let admission = self
            .admission
            .admit(AdmitLoginInput {
                user_id,
                auth_session: auth_session.clone(),
                scope: scope.clone(),
                webapp_base_url: webapp_base_url.to_string(),
            })
            .await?;

        if let LoginAdmission::ConsentRequired { redirect_url } = admission {
            return Ok(LoginFinish::ConsentRequired { redirect_url });
        }

        let sso_session = self
            .sso_session
            .open_for_login(
                scope,
                user_id,
                auth_session.client_id,
                auth_session.remember_me,
                auth_session.reauth_session_id,
                auth_session.factors_of(user_id),
            )
            .await?;

        let authorization_code = generate_random_token();

        self.auth_session_repository
            .complete_login(
                auth_session.id,
                authorization_code.clone(),
                user_id,
                sso_session.session_id,
            )
            .await
            .map_err(|e| {
                warn!(
                    client_id = %auth_session.client_id,
                    sso_session_id = %sso_session.session_id,
                    error = ?e,
                    "failed to complete the login on the auth session"
                );
                CoreError::AuthorizationCodeStorageFailed
            })?;

        Ok(LoginFinish::Completed {
            login_url: login_url_from(format_auth_completion(auth_session, &authorization_code)?)?,
            sso_session,
        })
    }

    async fn enqueue_login_mail(&self, mail: &QueuedLoginMail) -> Result<(), CoreError> {
        let Err(error) = self.login_mail_outbox.enqueue(mail).await else {
            return Ok(());
        };

        warn!(
            user_id = %mail.user_id,
            email_type = mail.kind.email_type(),
            error = ?error,
            "The login mail outbox is unavailable, the mail was not queued"
        );
        let _ = self
            .security_event_repository
            .store_event(
                SecurityEvent::new(
                    mail.realm_id,
                    SecurityEventType::EmailNotSent,
                    EventStatus::Failure,
                    mail.user_id,
                )
                .with_details(serde_json::json!({
                    "reason": "The login mail outbox is unavailable",
                    "email_type": mail.kind.email_type(),
                    "error_code": "MAIL_OUTBOX_UNAVAILABLE",
                    "user_id": mail.user_id.to_string(),
                })),
            )
            .await
            .inspect_err(|e| warn!("Failed to log email not sent event: {}", e));

        Err(error)
    }

    async fn resolve_webauthn_credential(
        &self,
        credential_id: &[u8],
        user_handle: &[u8],
        scope: &RealmScope,
    ) -> Result<(Scoped<User>, Credential), CoreError> {
        let user_uuid =
            Uuid::from_slice(user_handle).map_err(|_| CoreError::WebAuthnChallengeFailed)?;

        let user = self
            .user_repository
            .get_by_id(user_uuid)
            .await
            .map_err(|_| CoreError::WebAuthnChallengeFailed)?
            .in_realm(scope)
            .map_err(|_| CoreError::WebAuthnChallengeFailed)?;

        let credential = self
            .credential_repository
            .get_webauthn_credential_by_credential_id_and_user(credential_id, &user)
            .await
            .map_err(|_| CoreError::InternalServerError)?
            .ok_or(CoreError::WebAuthnChallengeFailed)?;

        Ok((user, credential))
    }
}

impl<CR, RC, AS, H, URA, ML, UR, RR, LMO, PRT, SE, WH, PPR, OER, URR, TRV, SSO, EL, ADM>
    TridentService
    for TridentServiceImpl<
        CR,
        RC,
        AS,
        H,
        URA,
        ML,
        UR,
        RR,
        LMO,
        PRT,
        SE,
        WH,
        PPR,
        OER,
        URR,
        TRV,
        SSO,
        EL,
        ADM,
    >
where
    CR: CredentialRepository,
    RC: RecoveryCodeRepository,
    AS: AuthSessionRepository,
    H: HasherRepository,
    URA: UserRequiredActionRepository,
    ML: MagicLinkRepository,
    UR: UserRepository,
    RR: RealmRepository,
    LMO: LoginMailOutbox,
    PRT: PasswordResetTokenRepository,
    SE: SecurityEventRepository,
    WH: WebhookRepository,
    PPR: PasswordPolicyRepository,
    OER: OtpEnrollmentRepository,
    URR: UserRoleRepository,
    TRV: TokenRevocationPort,
    SSO: SsoSessionPort,
    EL: ElevationRepository,
    ADM: LoginAdmissionPort,
{
    async fn generate_recovery_code(
        &self,
        identity: Identity,
        input: GenerateRecoveryCodeInput,
    ) -> Result<GenerateRecoveryCodeOutput, CoreError> {
        if !matches!(identity, Identity::User(_)) {
            return Err(CoreError::Forbidden("is not user".to_string()));
        }

        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;

        let user = self
            .user_repository
            .get_by_id(identity.id())
            .await?
            .in_realm(&scope)?;

        if user.get().is_locked(Utc::now()) {
            warn!(
                user_id = %user.get().id,
                "Refused recovery code generation: the account is locked"
            );
            return Err(CoreError::AccountLocked);
        }

        elevation::claim(
            self.elevation_repository.as_ref(),
            &scope,
            Claim {
                caller: user.get().id,
                session_id: input.session_id,
                elevation_id: ElevationId::new(input.elevation_id),
                now: Utc::now(),
            },
        )
        .await?
        .primary()?;

        let format =
            RecoveryCodeFormat::try_from(input.format).map_err(CoreError::RecoveryCodeGenError)?;

        let stored_codes = self
            .credential_repository
            .get_credentials_by_user_id(user.get().id)
            .await
            .map_err(|_| CoreError::InternalServerError)?
            .into_iter()
            .filter(|cred| cred.credential_type.as_str() == "recovery-code")
            .collect::<Vec<Credential>>();

        let codes = self
            .recovery_code_repository
            .generate_n_recovery_code(input.amount as usize);

        // These are probably not concurrent jobs !
        // They should be parallelized with threads instead of IO tasks for faster operation
        let futures = codes
            .iter()
            .map(|code| self.recovery_code_repository.secure_for_storage(code));
        let secure_codes = try_join_all(futures).await?;

        self.credential_repository
            .create_recovery_code_credentials(user.get().id, secure_codes)
            .await
            .map_err(|e| {
                error!("{e}");
                CoreError::InternalServerError
            })?;

        // Once new codes stored it's now safe to invalidate the previous recovery codes
        let _ = {
            let futures = stored_codes
                .into_iter()
                .map(|c| self.credential_repository.delete_by_id(&user, c.id));
            try_join_all(futures).await
        }
        .map_err(|e| {
            error!("Failed to delete previously fetched credentials: {e}");
            CoreError::InternalServerError
        })?;

        // Now format the codes into human-readable format for
        // distribution to the user
        let codes = codes
            .into_iter()
            .map(|c| format_code(&c, format.clone()))
            .collect::<Vec<String>>();

        Ok(GenerateRecoveryCodeOutput { codes })
    }

    async fn burn_recovery_code(
        &self,
        identity: Identity,
        input: BurnRecoveryCodeInput,
    ) -> Result<BurnRecoveryCodeOutput, CoreError> {
        if !matches!(identity, Identity::User(_)) {
            return Err(CoreError::Forbidden("Is not an user".to_string()));
        }

        let session_code =
            Uuid::parse_str(&input.session_code).map_err(|_| CoreError::SessionCreateError)?;

        let format =
            RecoveryCodeFormat::try_from(input.format).map_err(CoreError::RecoveryCodeBurnError)?;

        let user_code = decode_string(input.code, format)?;

        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;

        let mut auth_session = self.login_of(session_code, &scope).await?;

        let user = self
            .user_repository
            .get_by_id(identity.id())
            .await?
            .in_realm(&scope)?;

        if user.get().is_locked(Utc::now()) {
            warn!(
                user_id = %user.get().id,
                "Refused a recovery code verification: the account is locked"
            );
            return Err(CoreError::AccountLocked);
        }

        let user_credentials = self
            .credential_repository
            .get_credentials_by_user_id(user.get().id)
            .await
            .map_err(|_| CoreError::GetUserCredentialsError)?;

        if !user_credentials
            .iter()
            .any(|credential| credential.credential_type == CredentialType::Otp)
        {
            warn!(
                user_id = %user.get().id,
                "Refused a recovery code: no OTP challenge is due for this login"
            );
            return Err(CoreError::Forbidden(
                "a recovery code only answers a pending OTP challenge".to_string(),
            ));
        }

        let recovery_code_creds = user_credentials
            .into_iter()
            .filter(|cred| cred.credential_type == CredentialType::RecoveryCode)
            .collect::<Vec<Credential>>();

        // This is a suboptimal way to do it but I was having ownership errors
        let mut burnt_code: Option<Credential> = None;
        for code_cred in recovery_code_creds.into_iter() {
            if let CredentialData::Hash {
                hash_iterations,
                algorithm,
            } = &code_cred.credential_data
            {
                let salt = code_cred
                    .salt
                    .as_ref()
                    .ok_or(CoreError::InternalServerError)?;

                let result = self
                    .recovery_code_repository
                    .verify(
                        &user_code,
                        &code_cred.secret_data,
                        *hash_iterations,
                        algorithm,
                        salt,
                    )
                    .await?;

                if result {
                    burnt_code = Some(code_cred);
                    break;
                }
            } else {
                error!(
                    "A recovery code credential has no Hash credential data. This is a server bug. Do not forward this message back to the user"
                );
                return Err(CoreError::InternalServerError);
            }
        }

        // This doesn't check if there are multiple matches because it is not necessarly a bug
        // It is highly unlikely but a user may have multiple identical recovery codes
        // or it could also be a duplicate storage bug.
        // Anyway, this is not the place to check such a bug
        let Some(burnt_code) = burnt_code else {
            let now = Utc::now();
            match self.realm_repository.get_realm_settings(scope.id()).await {
                Ok(settings) => {
                    let policy = crate::domain::user::entities::LockoutPolicy::from_realm_settings(
                        settings.as_ref(),
                    );

                    if let Err(e) = crate::domain::user::lockout::record_failed_login_and_notify(
                        self.user_repository.as_ref(),
                        self.security_event_repository.as_ref(),
                        self.webhook_repository.as_ref(),
                        scope.id(),
                        user.get().id,
                        now,
                        policy,
                    )
                    .await
                    {
                        error!(
                            user_id = %user.get().id,
                            error = %e,
                            "Failed to count a wrong recovery code toward the lockout"
                        );
                    }
                }
                Err(e) => {
                    error!(
                        realm_id = ?scope.id(),
                        user_id = %user.get().id,
                        error = %e,
                        "Failed to load realm settings for recovery-code lockout policy; skipping lockout increment"
                    );
                }
            }

            return Err(CoreError::RecoveryCodeBurnError(
                "The provided code is invalid or has already been used".to_string(),
            ));
        };

        self
            .credential_repository
            .delete_by_id(&user, burnt_code.id)
            .await
            .map_err(|e| {
                error!("Failed to delete a credential even though it was just fetched with the same repository: {e}");
                CoreError::InternalServerError
            })?;

        // The one-time recovery code has already been consumed; do not abort the login
        // if resetting the lockout counter fails.
        if user.get().needs_lockout_reset()
            && let Err(e) = self
                .user_repository
                .reset_failed_login_attempts(user.get().id)
                .await
        {
            warn!(
                user_id = %user.get().id,
                error = ?e,
                "Failed to reset failed login attempts after burning recovery code"
            );
        }

        self.record_factor(
            &mut auth_session,
            user.get().id,
            AuthenticationFactor::RecoveryCode,
        )
        .await?;

        let progress = self
            .progress_login(
                LoginStep {
                    session_code: &input.session_code,
                    webapp_base_url: &input.webapp_base_url,
                    second_factor_verified: true,
                },
                user.get().id,
                &scope,
                &[],
            )
            .await?;

        Ok(BurnRecoveryCodeOutput { progress })
    }

    async fn webauthn_public_key_create_options(
        &self,
        identity: Identity,
        input: WebAuthnPublicKeyCreateOptionsInput,
    ) -> Result<WebAuthnPublicKeyCreateOptionsOutput, CoreError> {
        let user = match identity {
            Identity::User(user) => user,
            _ => return Err(CoreError::Forbidden("is not user".to_string())),
        };

        let session_code =
            Uuid::parse_str(&input.session_code).map_err(|_| CoreError::SessionCreateError)?;

        let scope = RealmScope::from_realm(
            self.realm_repository
                .get_by_id(user.realm_id)
                .await?
                .ok_or(CoreError::InvalidRealm)?,
        );

        let fresh_user = self
            .user_repository
            .get_by_id(user.id)
            .await?
            .in_realm(&scope)?;

        if fresh_user.get().is_locked(Utc::now()) {
            warn!(
                user_id = %fresh_user.get().id,
                "Refused WebAuthn registration options: the account is locked"
            );
            return Err(CoreError::AccountLocked);
        }

        let auth_session = self
            .auth_session_repository
            .get_by_session_code(session_code)
            .await
            .map_err(|_| CoreError::InternalServerError)?
            .in_realm(&scope)
            .map_err(|_| CoreError::SessionNotFound)?
            .into_inner();

        let webauthn = build_webauthn_client(input.rp_info)?;

        let credentials = self
            .credential_repository
            .get_webauthn_public_key_credentials(user.id)
            .await
            .map_err(|_| CoreError::InternalServerError)?;

        let credentials = {
            let filtered = credentials
                .into_iter()
                .filter_map(|v| v.webauthn_credential_id)
                .collect::<Vec<CredentialID>>();
            if filtered.is_empty() {
                None
            } else {
                // User already has passkeys — clear the required action if present
                let _ = self
                    .user_required_action_repository
                    .remove_required_action(user.id, RequiredAction::ConfigurePasskey)
                    .await;
                Some(filtered)
            }
        };

        let (ccr, pr) = webauthn
            .start_passkey_registration(
                user.id,
                user.email.as_deref().unwrap_or(""),
                &user.username,
                credentials,
            )
            .map_err(|e| {
                error!("Failed to generate webauthn challenge: {e:?}");
                CoreError::InternalServerError
            })?;

        let _ = self
            .auth_session_repository
            .save_webauthn_challenge(auth_session.id, WebAuthnChallenge::Registration(pr))
            .await
            .map_err(|_| CoreError::InternalServerError)?;

        Ok(WebAuthnPublicKeyCreateOptionsOutput(ccr))
    }

    async fn webauthn_public_key_create(
        &self,
        identity: Identity,
        input: WebAuthnValidatePublicKeyInput,
    ) -> Result<WebAuthnValidatePublicKeyOutput, CoreError> {
        let user = match identity {
            Identity::User(user) => user,
            _ => return Err(CoreError::Forbidden("is not user".to_string())),
        };

        let fresh_user = self.user_repository.get_by_id(user.id).await?;
        if fresh_user.across_realms().is_locked(Utc::now()) {
            warn!(
                user_id = %user.id,
                "Refused passkey enrolment: the account is locked"
            );
            return Err(CoreError::AccountLocked);
        }

        // Same reasoning as `verify_otp`: this route is reachable with a temporary token
        // obtained from the password alone, so enrolling a passkey must be something the
        // server asked for, not something a caller can decide to do.
        let required_actions = self
            .user_required_action_repository
            .get_required_actions(user.id)
            .await
            .map_err(|_| CoreError::InternalServerError)?;

        if !required_actions.contains(&RequiredAction::ConfigurePasskey) {
            warn!(
                user_id = %user.id,
                "Refused passkey enrolment: user carries no ConfigurePasskey required action"
            );
            return Err(CoreError::Forbidden(
                "passkey enrollment was not requested for this user".to_string(),
            ));
        }

        let session_code =
            Uuid::parse_str(&input.session_code).map_err(|_| CoreError::SessionCreateError)?;

        let webauthn = build_webauthn_client(input.rp_info)?;

        let scope = RealmScope::from_realm(
            self.realm_repository
                .get_by_id(user.realm_id)
                .await?
                .ok_or(CoreError::InvalidRealm)?,
        );

        let mut auth_session = self
            .auth_session_repository
            .get_by_session_code(session_code)
            .await
            .map_err(|_| CoreError::InternalServerError)?
            .in_realm(&scope)
            .map_err(|_| CoreError::SessionNotFound)?
            .into_inner();

        // `webauthn_challenge_issued_at` was already being written on every challenge but
        // never read, so a challenge stayed valid for the whole life of the auth session.
        let issued_at = auth_session
            .webauthn_challenge_issued_at
            .ok_or(CoreError::WebAuthnMissingChallenge)?;

        if Utc::now() - issued_at > Duration::minutes(WEBAUTHN_CHALLENGE_TTL_MINUTES) {
            warn!(user_id = %user.id, "Refused passkey enrolment: registration challenge is stale");
            return Err(CoreError::WebAuthnChallengeFailed);
        }

        let passkey = match auth_session.webauthn_challenge {
            Some(WebAuthnChallenge::Registration(ref pk)) => webauthn
                .finish_passkey_registration(&input.credential, pk)
                .map_err(|e| {
                    debug!("Failed to complete passkey registration: {e:?}");
                    CoreError::Invalid
                }),
            _ => Err(CoreError::Invalid),
        }?;
        let key = AuthenticationFactor::webauthn(
            webauthn_rs::prelude::Credential::from(passkey.clone()).backup_eligible,
        );

        self.credential_repository
            .create_webauthn_credential(user.id, passkey)
            .await
            .map_err(|_| CoreError::InternalServerError)?;

        // Clearing the action is what closes the enrolment window checked above, so a
        // failure here is worth a trace rather than being swallowed outright.
        if let Err(e) = self
            .user_required_action_repository
            .remove_required_action(user.id, RequiredAction::ConfigurePasskey)
            .await
        {
            warn!(
                user_id = %user.id,
                "Failed to remove ConfigurePasskey required action after passkey enrolment: {e:?}"
            );
        }

        self.record_factor(&mut auth_session, user.id, key).await?;

        let progress = self
            .progress_login(
                LoginStep {
                    session_code: &input.session_code,
                    webapp_base_url: &input.webapp_base_url,
                    second_factor_verified: input.second_factor_verified,
                },
                user.id,
                &scope,
                &[RequiredAction::ConfigurePasskey],
            )
            .await?;

        Ok(WebAuthnValidatePublicKeyOutput { progress })
    }

    async fn webauthn_public_key_request_options(
        &self,
        identity: Identity,
        input: WebAuthnPublicKeyRequestOptionsInput,
    ) -> Result<WebAuthnPublicKeyRequestOptionsOutput, CoreError> {
        if !matches!(identity, Identity::User(_)) {
            return Err(CoreError::Forbidden("is not user".to_string()));
        }

        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;

        let user = self
            .user_repository
            .get_by_id(identity.id())
            .await?
            .in_realm(&scope)?;

        if user.get().is_locked(Utc::now()) {
            warn!(
                user_id = %user.get().id,
                "Refused WebAuthn authentication options: the account is locked"
            );
            return Err(CoreError::AccountLocked);
        }

        let session_code =
            Uuid::parse_str(&input.session_code).map_err(|_| CoreError::SessionCreateError)?;

        let auth_session = self
            .auth_session_repository
            .get_by_session_code(session_code)
            .await
            .map_err(|_| CoreError::InternalServerError)?
            .in_realm(&scope)
            .map_err(|_| CoreError::SessionNotFound)?
            .into_inner();

        let webauthn = build_webauthn_client(input.rp_info)?;

        let creds = self
            .credential_repository
            .get_webauthn_public_key_credentials(user.get().id)
            .await
            .map_err(|_| CoreError::InternalServerError)?;

        let creds = creds
            .into_iter()
            .map(|v|
                match v.credential_data {
                    CredentialData::WebAuthn {credential} => {
                        Ok(Passkey::from(*credential))
                    },
                    _ => {
                        error!("A Webauthn credential doesn't hold WebAuthn credential data ! Something went wrong during creation...");
                        Err(CoreError::InternalServerError)
                    }
                }
            )
            .collect::<Result<Vec<Passkey>, CoreError>>()?;

        let (rcr, pa) = webauthn.start_passkey_authentication(&creds).map_err(|e| {
            error!("Failed to generate webauthn challenge: {e:?}");
            CoreError::InternalServerError
        })?;

        let _ = self
            .auth_session_repository
            .save_webauthn_challenge(auth_session.id, WebAuthnChallenge::Authentication(pa))
            .await
            .map_err(|_| CoreError::InternalServerError)?;

        Ok(WebAuthnPublicKeyRequestOptionsOutput(rcr))
    }

    async fn webauthn_public_key_authenticate(
        &self,
        identity: Identity,
        input: WebAuthnPublicKeyAuthenticateInput,
    ) -> Result<WebAuthnPublicKeyAuthenticateOutput, CoreError> {
        if !matches!(identity, Identity::User(_)) {
            return Err(CoreError::Forbidden("is not user".to_string()));
        }

        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;

        let user = self
            .user_repository
            .get_by_id(identity.id())
            .await?
            .in_realm(&scope)?;

        if user.get().is_locked(Utc::now()) {
            warn!(user_id = %user.get().id, "Refused a WebAuthn authentication: the account is locked");
            return Err(CoreError::AccountLocked);
        }

        let session_code =
            Uuid::parse_str(&input.session_code).map_err(|_| CoreError::SessionCreateError)?;

        let mut auth_session = self
            .auth_session_repository
            .get_by_session_code(session_code)
            .await
            .map_err(|_| CoreError::InternalServerError)?
            .in_realm(&scope)
            .map_err(|_| CoreError::SessionNotFound)?
            .into_inner();

        let webauthn = build_webauthn_client(input.rp_info)?;

        let auth_result = match auth_session.webauthn_challenge {
            Some(WebAuthnChallenge::Authentication(ref pa)) => webauthn
                .finish_passkey_authentication(&input.credential, pa)
                .map_err(|e| {
                    error!("Error during webauthn verification: {e:?}");
                    CoreError::WebAuthnChallengeFailed
                }),
            _ => Err(CoreError::WebAuthnMissingChallenge),
        }?;

        if auth_result.needs_update() {
            let _ = self
                .credential_repository
                .update_webauthn_credential(&user, &auth_result)
                .await
                .map_err(|e| {
                    debug!("{e:?}");
                    CoreError::InternalServerError
                })?;
        }

        if !auth_result.user_verified() {
            return Err(CoreError::WebAuthnChallengeFailed);
        }

        self.record_factor(
            &mut auth_session,
            user.get().id,
            AuthenticationFactor::webauthn(auth_result.backup_eligible()),
        )
        .await?;

        let (login_url, sso_session) = self
            .store_auth_code_and_generate_login_url(
                &auth_session,
                user.get().id,
                &scope,
                &[],
                &input.webapp_base_url,
            )
            .await?
            .into_parts();

        Ok(WebAuthnPublicKeyAuthenticateOutput {
            login_url,
            sso_session,
        })
    }

    async fn passkey_request_options(
        &self,
        input: PasskeyRequestOptionsInput,
    ) -> Result<WebAuthnPublicKeyRequestOptionsOutput, CoreError> {
        let session_code =
            Uuid::parse_str(&input.session_code).map_err(|_| CoreError::SessionCreateError)?;

        let webauthn = build_webauthn_client(input.rp_info)?;

        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;

        let auth_session = self
            .auth_session_repository
            .get_by_session_code(session_code)
            .await
            .map_err(|_| CoreError::InternalServerError)?
            .in_realm(&scope)
            .map_err(|_| CoreError::SessionNotFound)?
            .into_inner();

        if let Some(username) = input.username {
            // Non-discoverable: we know the user, fetch their passkeys
            let user = self
                .user_repository
                .get_by_username(username, scope.id())
                .await
                .map_err(|_| CoreError::WebAuthnChallengeFailed)?;

            let creds = self
                .credential_repository
                .get_webauthn_public_key_credentials(user.id)
                .await
                .map_err(|_| CoreError::InternalServerError)?;

            let creds = creds
                .into_iter()
                .map(|v| match v.credential_data {
                    CredentialData::WebAuthn { credential } => Ok(Passkey::from(*credential)),
                    _ => {
                        error!("A WebAuthn credential doesn't hold WebAuthn credential data");
                        Err(CoreError::InternalServerError)
                    }
                })
                .collect::<Result<Vec<Passkey>, CoreError>>()?;

            if creds.is_empty() {
                return Err(CoreError::WebAuthnChallengeFailed);
            }

            let (rcr, pa) = webauthn.start_passkey_authentication(&creds).map_err(|e| {
                error!("Failed to start passkey authentication: {e:?}");
                CoreError::InternalServerError
            })?;

            self.auth_session_repository
                .save_webauthn_challenge(auth_session.id, WebAuthnChallenge::Authentication(pa))
                .await
                .map_err(|_| CoreError::InternalServerError)?;

            Ok(WebAuthnPublicKeyRequestOptionsOutput(rcr))
        } else {
            // Discoverable: no user provided, browser will propose available passkeys
            let (rcr, da) = webauthn.start_discoverable_authentication().map_err(|e| {
                error!("Failed to start discoverable authentication: {e:?}");
                CoreError::InternalServerError
            })?;

            self.auth_session_repository
                .save_webauthn_challenge(
                    auth_session.id,
                    WebAuthnChallenge::DiscoverableAuthentication(da),
                )
                .await
                .map_err(|_| CoreError::InternalServerError)?;

            Ok(WebAuthnPublicKeyRequestOptionsOutput(rcr))
        }
    }

    async fn passkey_authenticate(
        &self,
        input: PasskeyAuthenticateInput,
    ) -> Result<PasskeyAuthenticateOutput, CoreError> {
        let session_code =
            Uuid::parse_str(&input.session_code).map_err(|_| CoreError::SessionCreateError)?;

        let auth_session = self
            .auth_session_repository
            .get_by_session_code(session_code)
            .await
            .map_err(|_| CoreError::InternalServerError)?;

        let webauthn = build_webauthn_client(input.rp_info)?;

        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;

        let mut auth_session = auth_session
            .in_realm(&scope)
            .map_err(|_| CoreError::SessionNotFound)?
            .into_inner();

        let webauthn_challenge = auth_session.webauthn_challenge.take();
        let (auth_result, user) = match webauthn_challenge {
            Some(WebAuthnChallenge::Authentication(ref pa)) => {
                let auth_result = webauthn
                    .finish_passkey_authentication(&input.credential, pa)
                    .map_err(|e| {
                        error!("Error during passkey authentication: {e:?}");
                        CoreError::WebAuthnChallengeFailed
                    })?;

                let user_handle = input
                    .credential
                    .get_user_unique_id()
                    .ok_or(CoreError::WebAuthnChallengeFailed)?;

                let (user, _) = self
                    .resolve_webauthn_credential(
                        auth_result.cred_id().as_slice(),
                        user_handle,
                        &scope,
                    )
                    .await
                    .inspect_err(|e| {
                        warn!(
                            "Refused passkey authentication: the signing credential does not belong to the claimed user handle: {e:?}"
                        )
                    })?;

                (auth_result, user)
            }
            Some(WebAuthnChallenge::DiscoverableAuthentication(da)) => {
                // Discoverable: resolve credential from the assertion response
                let user_handle = input
                    .credential
                    .get_user_unique_id()
                    .ok_or(CoreError::WebAuthnChallengeFailed)?;

                let cred_id_bytes: &[u8] = input.credential.raw_id.as_ref();

                let (user, credential) = self
                    .resolve_webauthn_credential(cred_id_bytes, user_handle, &scope)
                    .await?;

                let passkey = match credential.credential_data {
                    CredentialData::WebAuthn { credential } => Passkey::from(*credential),
                    _ => return Err(CoreError::WebAuthnChallengeFailed),
                };

                let dk: DiscoverableKey = passkey.into();
                let auth_result = webauthn
                    .finish_discoverable_authentication(&input.credential, da, &[dk])
                    .map_err(|e| {
                        error!("Error during discoverable authentication: {e:?}");
                        CoreError::WebAuthnChallengeFailed
                    })?;

                (auth_result, user)
            }
            _ => return Err(CoreError::WebAuthnMissingChallenge),
        };

        if !auth_result.user_verified() {
            return Err(CoreError::WebAuthnChallengeFailed);
        }

        if user.get().is_locked(Utc::now()) {
            warn!(user_id = %user.get().id, "Refused a passkey authentication: the account is locked");
            return Err(CoreError::AccountLocked);
        }

        if auth_result.needs_update() {
            let _ = self
                .credential_repository
                .update_webauthn_credential(&user, &auth_result)
                .await
                .map_err(|e| {
                    debug!("{e:?}");
                    CoreError::InternalServerError
                })?;
        }

        self.record_remember_me(&mut auth_session, input.remember_me)
            .await?;
        self.record_factor(
            &mut auth_session,
            user.get().id,
            AuthenticationFactor::webauthn(auth_result.backup_eligible()),
        )
        .await?;

        // A user-verified passkey is already a second factor, so it answers the
        // OTP challenge. Required actions still block the login.
        if let Some(PendingAuthStep::RequiredActions(actions)) = self
            .pending_auth_step_for(user.get().id, &scope, &[], Some(&auth_session))
            .await?
        {
            warn!(
                user_id = %user.get().id,
                ?actions,
                "refusing to complete a passkey login while a required action is due"
            );
            return Err(CoreError::Forbidden(
                "an authentication step is still due for this user".to_string(),
            ));
        }

        let (login_url, sso_session) = self
            .complete_login(&auth_session, user.get().id, &scope, &input.webapp_base_url)
            .await?
            .into_parts();

        Ok(PasskeyAuthenticateOutput {
            login_url,
            sso_session,
        })
    }

    async fn challenge_otp(
        &self,
        identity: Identity,
        input: ChallengeOtpInput,
    ) -> Result<ChallengeOtpOutput, CoreError> {
        let session_code =
            Uuid::parse_str(&input.session_code).map_err(|_| CoreError::SessionCreateError)?;

        let user = match identity {
            Identity::User(user) => user,
            _ => return Err(CoreError::Forbidden("is not user".to_string())),
        };

        let scope = RealmScope::from_realm(
            self.realm_repository
                .get_by_id(user.realm_id)
                .await?
                .ok_or(CoreError::InvalidRealm)?,
        );

        let mut auth_session = self.login_of(session_code, &scope).await?;

        let user_credentials = self
            .credential_repository
            .get_credentials_by_user_id(user.id)
            .await
            .map_err(|_| CoreError::GetUserCredentialsError)?;

        let otp_credential = user_credentials
            .iter()
            .find(|cred| cred.credential_type == CredentialType::Otp)
            .ok_or_else(|| {
                CoreError::TotpVerificationFailed("user has not OTP configured".to_string())
            })?;

        let user = self
            .user_repository
            .get_by_id(user.id)
            .await?
            .in_realm(&scope)?
            .into_inner();

        let now = Utc::now();
        if user.is_locked(now) {
            warn!(user_id = %user.id, "Refused an OTP challenge: the account is locked");
            return Err(CoreError::AccountLocked);
        }

        let secret = TotpSecret::from_base32(&otp_credential.secret_data);

        let flow_id = auth_session.compass_flow_id.map(FlowId);
        let is_valid = verify(&secret, &input.code)?;

        if !is_valid {
            warn!(user_id = %user.id, "Refused an OTP challenge: invalid code");
            self.flow_recorder.record_step(
                flow_id,
                FlowStepName::MfaChallenge,
                StepOutcome::failure("invalid_otp_code".to_string()),
            );

            let settings = self
                .realm_repository
                .get_realm_settings(scope.id())
                .await
                .ok()
                .flatten();
            let policy = crate::domain::user::entities::LockoutPolicy::from_realm_settings(
                settings.as_ref(),
            );

            if let Err(e) = crate::domain::user::lockout::record_failed_login_and_notify(
                self.user_repository.as_ref(),
                self.security_event_repository.as_ref(),
                self.webhook_repository.as_ref(),
                scope.id(),
                user.id,
                now,
                policy,
            )
            .await
            {
                error!(user_id = %user.id, error = %e, "Failed to count a wrong OTP code toward the lockout");
            }

            return Err(CoreError::TotpVerificationFailed(
                "failed to verify OTP".to_string(),
            ));
        }

        self.flow_recorder.record_step(
            flow_id.clone(),
            FlowStepName::MfaChallenge,
            StepOutcome::success(),
        );

        if user.needs_lockout_reset() {
            self.user_repository
                .reset_failed_login_attempts(user.id)
                .await?;
        }

        self.record_factor(&mut auth_session, user.id, AuthenticationFactor::Otp)
            .await?;

        if let Some(PendingAuthStep::RequiredActions(actions)) = self
            .pending_auth_step_for(user.id, &scope, &[], Some(&auth_session))
            .await?
        {
            return Ok(ChallengeOtpOutput {
                progress: LoginProgress::ActionsPending(actions),
            });
        }

        let (login_url, sso_session) = self
            .complete_login(&auth_session, user.id, &scope, &input.webapp_base_url)
            .await?
            .into_parts();

        self.flow_recorder
            .record_step(flow_id, FlowStepName::Finalize, StepOutcome::success());

        Ok(ChallengeOtpOutput {
            progress: LoginProgress::Completed {
                login_url,
                sso_session,
            },
        })
    }

    async fn setup_otp(
        &self,
        identity: Identity,
        input: SetupOtpInput,
    ) -> Result<SetupOtpOutput, CoreError> {
        let user = match identity {
            Identity::User(user) => user,
            _ => return Err(CoreError::Forbidden("is not user".to_string())),
        };

        let fresh_user = self.user_repository.get_by_id(user.id).await?;
        if fresh_user.across_realms().is_locked(Utc::now()) {
            warn!(user_id = %user.id, "Refused OTP setup: the account is locked");
            return Err(CoreError::AccountLocked);
        }

        let secret = generate_secret()?;
        let otpauth_uri =
            generate_otpauth_uri(&input.issuer, user.email.as_deref().unwrap_or(""), &secret);
        let secret = secret.base32_encoded().to_string();

        // Handing the secret to the user is fine — they must type it into their
        // authenticator. What is not fine is taking it back from them on the next call,
        // so record it here and let `verify_otp` read it from this side of the wire.
        self.otp_enrollment_repository
            .start_enrollment(
                user.id,
                secret.clone(),
                Utc::now() + Duration::minutes(OTP_ENROLLMENT_TTL_MINUTES),
            )
            .await?;

        Ok(SetupOtpOutput {
            otpauth_uri,
            secret,
        })
    }

    async fn update_password(
        &self,
        identity: Identity,
        input: UpdatePasswordInput,
    ) -> Result<UpdatePasswordOutput, CoreError> {
        if !matches!(identity, Identity::User(_)) {
            return Err(CoreError::Forbidden("is not user".to_string()));
        }

        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;

        let scoped_user = self
            .user_repository
            .get_by_id(identity.id())
            .await?
            .in_realm(&scope)?;
        let user = scoped_user.get();

        if user.is_locked(Utc::now()) {
            warn!(
                user_id = %user.id,
                "Refused a password update: the account is locked"
            );
            return Err(CoreError::AccountLocked);
        }

        let session_code =
            Uuid::parse_str(&input.session_code).map_err(|_| CoreError::SessionCreateError)?;
        let step = LoginStep {
            session_code: &input.session_code,
            webapp_base_url: &input.webapp_base_url,
            second_factor_verified: input.second_factor_verified,
        };

        if !self
            .step_requires(user.id, &scope, RequiredAction::UpdatePassword, None)
            .await?
        {
            let auth_session = self.login_of(session_code, &scope).await?;

            if auth_session.password_updated_by != Some(user.id) {
                warn!(user_id = %user.id, "Refused a password update: no password update is due");
                return Err(CoreError::Forbidden(
                    "no password update is due for this login".to_string(),
                ));
            }

            // The first answer may have been lost on the way back. Only a
            // resend of the password already kept moves the login on: a
            // different value must not be reported as updated.
            // Read-only on purpose: a resend writes nothing, so it must not
            // go through the helper that rehashes a stale credential.
            let credential = self
                .credential_repository
                .get_password_credential(user.id)
                .await
                .map_err(|_| CoreError::InternalServerError)?;
            let CredentialData::Hash {
                hash_iterations,
                algorithm,
            } = &credential.credential_data
            else {
                return Err(CoreError::InternalServerError);
            };
            let kept = verify_password_hash(
                self.hasher_repository.as_ref(),
                &credential.secret_data,
                credential.salt.as_deref(),
                *hash_iterations,
                algorithm,
                &input.value,
            )
            .await
            .map_err(|_| CoreError::InternalServerError)?;

            if !kept {
                warn!(
                    user_id = %user.id,
                    "Refused a password update sent again with a different value"
                );
                return Err(CoreError::PasswordAlreadySetInThisLogin);
            }

            // Only hand over the steps still owed. Ending the login here could
            // race the request that did the update and replace the code it
            // returned, so a login with nothing left to do goes back to the
            // application, which starts its own login again.
            let Some(PendingAuthStep::RequiredActions(actions)) = self
                .pending_auth_step_for(user.id, &scope, &[], Some(&auth_session))
                .await?
            else {
                warn!(
                    user_id = %user.id,
                    "Sent a password update back to the application: the login has nothing left but its completion"
                );
                return Ok(UpdatePasswordOutput {
                    progress: LoginProgress::Completed {
                        login_url: consent_error_redirect(
                            &auth_session.redirect_uri,
                            "login_required",
                            auth_session.state.as_deref(),
                            auth_session.issuer.as_deref(),
                        ),
                        sso_session: None,
                    },
                    already_updated: true,
                });
            };

            // Nothing is written or revoked here. The update only stops being
            // due once its revocation went through (see the full path below),
            // so a resend that gets this far has nothing left to clean up.
            info!(
                user_id = %user.id,
                "A password update was sent again after it succeeded in this login: handing over the next step"
            );
            return Ok(UpdatePasswordOutput {
                progress: LoginProgress::ActionsPending(actions),
                already_updated: true,
            });
        }

        let policy = self
            .password_policy_repository
            .find_by_realm_id(scope.id().into())
            .await?
            .unwrap_or_else(|| PasswordPolicy::default(scope.id().into()));

        let email_local_buf = user
            .email
            .as_deref()
            .and_then(|e| e.split('@').next())
            .map(str::to_string);

        validator::validate(
            &input.value,
            &policy,
            Some(user.username.as_str()),
            email_local_buf.as_deref(),
        )
        .map_err(violations_to_core_error)?;

        let hash_result = self
            .hasher_repository
            .hash_password(&input.value)
            .await
            .map_err(|e| {
                error!(user_id = %user.id, error = %e, "update_password: hashing the new password failed");
                CoreError::HashPasswordError(e.to_string())
            })?;

        // Recorded before the write: a step sent again finds it and moves the
        // login on from the real state, which still asks for the update if
        // the write below never happened.
        self.auth_session_repository
            .record_password_update(session_code, user.id)
            .await
            .map_err(|e| {
                error!(user_id = %user.id, error = ?e, "update_password: recording the update on the login failed");
                CoreError::InternalServerError
            })?;

        // The new password goes in still flagged temporary. That flag is what
        // keeps the update due until the old access is gone: a failure before
        // the last write below leaves the step owed, so the retry takes this
        // full path and revokes again.
        self.credential_repository
            .set_password_credential(user.id, hash_result.clone(), true)
            .await
            .map_err(|e| {
                error!(user_id = %user.id, error = ?e, "update_password: storing the password credential failed");
                CoreError::CreateCredentialError
            })?;

        self.token_revocation
            .revoke_all_user_access(user.id, scope.id().into())
            .await
            .map_err(|e| {
                error!(user_id = %user.id, error = ?e, "update_password: revoking the user's sessions failed");
                e
            })?;

        match self
            .user_required_action_repository
            .remove_required_action(user.id, RequiredAction::UpdatePassword)
            .await
        {
            Ok(()) | Err(RequiredActionError::NotFound) => {}
            Err(e) => {
                error!(user_id = %user.id, error = ?e, "update_password: clearing the required action failed");
                return Err(CoreError::InternalServerError);
            }
        }

        // Settle only the credential this request wrote: a password set since
        // (an administrator reset) must not be overwritten by this one.
        let written = hash_result.hash.clone();
        self.credential_repository
            .update_password_credential(user.id, &written, hash_result, false)
            .await
            .map_err(|e| {
                error!(user_id = %user.id, error = ?e, "update_password: settling the password credential failed, or it changed since this request wrote it");
                CoreError::CreateCredentialError
            })?;

        let progress = self
            .progress_login(step, user.id, &scope, &[RequiredAction::UpdatePassword])
            .await
            .map_err(|e| {
                error!(user_id = %user.id, error = %e, "update_password: the password was replaced but the login could not move on");
                e
            })?;

        info!(user_id = %user.id, "update_password: password replaced");

        Ok(UpdatePasswordOutput {
            progress,
            already_updated: false,
        })
    }

    async fn verify_otp(
        &self,
        identity: Identity,
        input: VerifyOtpInput,
    ) -> Result<VerifyOtpOutput, CoreError> {
        if !matches!(identity, Identity::User(_)) {
            return Err(CoreError::Forbidden("is not user".to_string()));
        }

        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;

        let user = self
            .user_repository
            .get_by_id(identity.id())
            .await?
            .in_realm(&scope)?;

        if user.get().is_locked(Utc::now()) {
            warn!(
                user_id = %user.get().id,
                "Refused OTP enrolment verification: the account is locked"
            );
            return Err(CoreError::AccountLocked);
        }

        let existing_credentials = self
            .credential_repository
            .get_credentials_by_user_id(user.get().id)
            .await
            .map_err(|_| CoreError::GetUserCredentialsError)?;

        let existing_otp_credentials = existing_credentials
            .iter()
            .filter(|c| c.credential_type == CredentialType::Otp)
            .collect::<Vec<&Credential>>();

        let persisted_actions = self
            .user_required_action_repository
            .get_required_actions(user.get().id)
            .await
            .map_err(|_| CoreError::InternalServerError)?;

        let session_code =
            Uuid::parse_str(&input.session_code).map_err(|_| CoreError::SessionCreateError)?;
        let mut login = self.login_of(session_code, &scope).await?;

        let configuration_asked = persisted_actions.contains(&RequiredAction::ConfigureOtp)
            || (existing_otp_credentials.is_empty()
                && self
                    .step_requires(
                        user.get().id,
                        &scope,
                        RequiredAction::ConfigureOtp,
                        Some(&login),
                    )
                    .await?);

        if !configuration_asked {
            warn!(
                user_id = %user.get().id,
                "Refused OTP enrolment: the server did not ask this login to configure OTP"
            );
            return Err(CoreError::Forbidden(
                "OTP configuration is not due for this login".to_string(),
            ));
        }

        // Single-use is enforced by the adapter's compare-and-swap, so a lost race or a
        // replay lands here as `None` exactly like an absent or expired enrolment.
        let enrollment = self
            .otp_enrollment_repository
            .consume_enrollment(user.get().id, Utc::now())
            .await?
            .ok_or_else(|| {
                warn!(user_id = %user.get().id, "Refused OTP enrolment: no live enrolment to claim");
                CoreError::TotpVerificationFailed(
                    "no pending OTP enrollment for this user".to_string(),
                )
            })?;

        let secret = TotpSecret::from_base32(&enrollment.secret);

        let is_valid = verify(&secret, &input.code)?;

        if !is_valid {
            error!(user_id = %user.get().id, "invalid OTP code");
            return Err(CoreError::TotpVerificationFailed(
                "failed to verify OTP".to_string(),
            ));
        }

        let credential_data = serde_json::json!({
          "subType": "totp",
          "digits": 6,
          "counter": 0,
          "period": 30,
          "algorithm": "HmacSha256",
        });

        let had_otp = !existing_otp_credentials.is_empty();

        for cred in existing_otp_credentials {
            self.credential_repository
                .delete_by_id(&user, cred.id)
                .await
                .map_err(|e| {
                    error!(
                        user_id = %user.get().id,
                        credential_id = %cred.id,
                        "Failed to delete existing OTP credential before re-enrollment: {e:?}"
                    );
                    CoreError::DeleteCredentialError
                })?;
        }

        self.credential_repository
            .create_custom_credential(
                user.get().id,
                "otp".to_string(),
                secret.base32_encoded().to_string(),
                input.label,
                credential_data,
            )
            .await
            .map_err(|_| CoreError::InternalServerError)?;

        // `NotFound` is the usual case: the realm or a role asked for MFA and
        // no action row was ever stored.
        if let Err(e) = self
            .user_required_action_repository
            .remove_required_action(user.get().id, RequiredAction::ConfigureOtp)
            .await
            && !matches!(e, RequiredActionError::NotFound)
        {
            warn!(
                user_id = %user.get().id,
                "Failed to remove ConfigureOtp required action after OTP setup: {e:?}"
            );
        }

        self.record_factor(&mut login, user.get().id, AuthenticationFactor::Otp)
            .await?;

        let progress = self
            .progress_login(
                LoginStep {
                    session_code: &input.session_code,
                    webapp_base_url: &input.webapp_base_url,
                    second_factor_verified: input.second_factor_verified || !had_otp,
                },
                user.get().id,
                &scope,
                &[RequiredAction::ConfigureOtp],
            )
            .await?;

        Ok(VerifyOtpOutput {
            message: "OTP verified successfully".to_string(),
            user_id: user.get().id,
            progress,
        })
    }

    async fn generate_magic_link(&self, input: MagicLinkInput) -> Result<(), CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;
        let realm = scope.realm();

        let settings = self
            .realm_repository
            .get_realm_settings(realm.id)
            .await
            .map_err(|_| CoreError::InternalServerError)?
            .ok_or(CoreError::MagicLinkNotEnabled)?;

        if !settings.magic_link_enabled {
            return Err(CoreError::MagicLinkNotEnabled);
        }

        let user = match self
            .user_repository
            .get_by_email(&input.email, realm.id)
            .await
        {
            Ok(Some(user)) => user,
            Ok(None) => {
                warn!("User not found for magic link generation");
                return Ok(());
            }
            Err(e) => {
                error!("Failed to look up user during magic link generation: {}", e);
                return Ok(()); // Valid on purpose to avoid leaking email existence
            }
        };

        let magic_token_id = generate_uuid_v7();
        let ttl_minutes = settings.magic_link_ttl;
        let requested_at = Utc::now();
        let expires_at = requested_at + Duration::minutes(ttl_minutes as i64);
        // A vanished auth session cannot be completed by a link, so it counts
        // as none: made-up session codes share a single limit.
        let auth_session_code = match input
            .session_code
            .as_deref()
            .and_then(|s| Uuid::parse_str(s).ok())
        {
            Some(code) => self.login_of(code, &scope).await.ok().map(|s| s.id),
            None => None,
        };

        let active = self
            .magic_link_repository
            .count_active(user.id, auth_session_code)
            .await?;
        if active.for_auth_session >= MAX_ACTIVE_MAGIC_LINKS_PER_AUTH_SESSION
            || active.for_user >= MAX_ACTIVE_MAGIC_LINKS_PER_USER
        {
            warn!("Too many active magic links for user {}", user.id);
            return Ok(());
        }

        // Recorded before the link exists: a failed write could otherwise leave
        // an earlier `true` in place, and the link would open a persistent
        // session the user just declined.
        if let Some(session_code) = auth_session_code {
            self.auth_session_repository
                .set_remember_me(session_code, input.remember_me)
                .await
                .map_err(|e| {
                    error!(error = ?e, "Failed to record the remember-me choice for a magic link");
                    CoreError::InternalServerError
                })?;
        }

        self.magic_link_repository
            .create_magic_link(
                user.id,
                realm.id.into(),
                magic_token_id,
                &pending_token_hash(magic_token_id),
                expires_at,
                auth_session_code,
            )
            .await?;

        let queued = self
            .enqueue_login_mail(&QueuedLoginMail::new(
                LoginMailKind::MagicLink,
                realm.id,
                user.id,
                user.email.clone().unwrap_or_default(),
                magic_token_id,
                input.base_url,
                input.user_agent,
                requested_at,
                expires_at,
            ))
            .await;

        if queued.is_err()
            && let Err(e) = self
                .magic_link_repository
                .delete_by_token_id(magic_token_id)
                .await
        {
            warn!(error = ?e, "Failed to drop a magic link whose mail was not queued");
        }

        Ok(())
    }

    async fn verify_magic_link(
        &self,
        input: VerifyMagicLinkInput,
    ) -> Result<VerifyMagicLinkOutput, CoreError> {
        let magic_link = self
            .magic_link_repository
            .get_by_token_id(input.magic_token_id)
            .await
            .inspect_err(|e| error!("Failed to retrieve magic link: {}", e))?
            .ok_or_else(|| {
                warn!(
                    "Magic link not found for token_id: {}",
                    input.magic_token_id
                );
                CoreError::InvalidMagicLink
            })?;

        // Use the session code stored at send time so that the user is redirected to
        // the correct client (e.g. an external React app) and not to the fallback
        // `security-admin-console` that would be created by the OAuth redirect loop.
        let session_code = magic_link.auth_session_code.ok_or_else(|| {
            warn!("Magic link has no associated auth session code");
            CoreError::SessionNotFound
        })?;

        if input.browser_session != Some(session_code) {
            warn!(
                "Magic link opened by a browser that does not hold the session it was requested from"
            );
            return Err(CoreError::InvalidMagicLink);
        }

        // Fetch the auth session
        let mut auth_session = self
            .auth_session_repository
            .get_by_session_code(session_code)
            .await
            .inspect_err(|_| error!("the sign-in of a magic link could not be loaded"))
            .map_err(|_| CoreError::SessionNotFound)?
            .across_realms();

        let scope = RealmScope::from_realm(
            self.realm_repository
                .get_by_id(auth_session.realm_id)
                .await?
                .ok_or(CoreError::InvalidRealm)?,
        );

        let magic_link = Unscoped::new(magic_link)
            .in_realm(&scope)
            .map_err(|_| CoreError::InvalidMagicLink)?
            .into_inner();

        if magic_link.is_expired() {
            warn!("Magic link has expired");
            self.magic_link_repository
                .delete_by_token_id(magic_link.magic_token_id)
                .await
                .inspect_err(|e| error!("Failed to delete magic link : {}", e))
                .map_err(|_| CoreError::InternalServerError)?;
            return Err(CoreError::MagicLinkExpired);
        }
        if is_pending_token_hash(&magic_link.magic_token_hash) {
            warn!("Magic link opened before its mail was sent");
            return Err(CoreError::InvalidMagicLink);
        }
        let is_valid = self
            .hasher_repository
            .verify_magic_token(&input.magic_token, &magic_link.magic_token_hash)
            .await
            .map_err(|e| {
                error!("Token verification failed: {}", e);
                CoreError::InternalServerError
            })?;
        if !is_valid {
            warn!("Magic token verification failed");
            let _ = self
                .magic_link_repository
                .delete_by_token_id(magic_link.magic_token_id)
                .await
                .inspect_err(|e| {
                    warn!(
                        "Failed to delete magic link after failed verification: {}",
                        e
                    )
                });
            return Err(CoreError::InvalidMagicLink);
        }

        self.record_factor(
            &mut auth_session,
            magic_link.user_id,
            AuthenticationFactor::MagicLink,
        )
        .await?;

        // Generate authorization code and login URL
        let (login_url, sso_session) = self
            .store_auth_code_and_generate_login_url(
                &auth_session,
                magic_link.user_id,
                &scope,
                &[RequiredAction::VerifyEmail],
                &input.webapp_base_url,
            )
            .await
            .inspect_err(|e| error!("Failed to generate login URL: {}", e))?
            .into_parts();

        // TODO: here an email should be sent to the user instead of logging it
        debug!("Magic link verified for user_id: {}", magic_link.user_id);
        // Delete the used magic link
        let _ = self
            .magic_link_repository
            .delete_by_token_id(magic_link.magic_token_id)
            .await
            .inspect_err(|e| warn!("Failed to delete used magic link: {}", e));

        Ok(VerifyMagicLinkOutput {
            login_url,
            sso_session,
        })
    }

    async fn request_password_reset(
        &self,
        input: RequestPasswordResetInput,
    ) -> Result<(), CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;
        let realm = scope.realm();

        let settings = self
            .realm_repository
            .get_realm_settings(realm.id)
            .await
            .map_err(|_| CoreError::InternalServerError)?
            .ok_or(CoreError::NotFound)?;

        if !settings.forgot_password_enabled {
            return Err(CoreError::Forbidden(
                "Password reset is not enabled for this realm".to_string(),
            ));
        }

        let user = match self
            .user_repository
            .get_by_email(&input.email, realm.id)
            .await
        {
            Ok(Some(user)) => user,
            Ok(None) => {
                warn!("User not found for password reset request");
                return Ok(()); // Don't leak email existence
            }
            Err(e) => {
                error!("Failed to look up user during password reset: {}", e);
                return Ok(());
            }
        };

        // Rate limit: max 3 active tokens per user
        let active_count = self
            .password_reset_token_repository
            .count_active_by_user_id(user.id)
            .await?;

        if active_count >= 3 {
            warn!("Too many active password reset tokens for user {}", user.id);
            return Ok(());
        }

        let token_id = generate_uuid_v7();

        let requested_at = Utc::now();
        let expires_at = requested_at + Duration::minutes(30);

        let auth_session_code = input
            .session_code
            .as_deref()
            .and_then(|s| Uuid::parse_str(s).ok());

        let prt = PasswordResetToken {
            id: generate_uuid_v7(),
            user_id: user.id,
            realm_id: realm.id.into(),
            token_id,
            token_hash: pending_token_hash(token_id),
            created_at: Utc::now(),
            expires_at,
            auth_session_code,
        };

        self.password_reset_token_repository.create(&prt).await?;

        let realm_id = scope.id();
        let user_id = user.id;
        let queued = self
            .enqueue_login_mail(&QueuedLoginMail::new(
                LoginMailKind::PasswordReset,
                realm_id,
                user_id,
                user.email.clone().unwrap_or_default(),
                token_id,
                input.base_url,
                input.user_agent,
                requested_at,
                expires_at,
            ))
            .await;

        if queued.is_err()
            && let Err(e) = self
                .password_reset_token_repository
                .delete_by_token_id(token_id)
                .await
        {
            warn!(error = ?e, "Failed to drop a reset token whose mail was not queued");
        }

        // Log SeaWatch event
        let _ = self
            .security_event_repository
            .store_event(
                SecurityEvent::new(
                    realm_id,
                    SecurityEventType::PasswordResetRequested,
                    EventStatus::Success,
                    user_id,
                )
                .with_target("user".to_string(), user_id, None),
            )
            .await
            .inspect_err(|e| warn!("Failed to log password reset requested event: {}", e));

        Ok(())
    }

    async fn complete_password_reset(
        &self,
        input: CompletePasswordResetInput,
    ) -> Result<CompletePasswordResetOutput, CoreError> {
        // 1. Get token by token_id
        let prt = self
            .password_reset_token_repository
            .get_by_token_id(input.token_id)
            .await?
            .ok_or(CoreError::NotFound)?;

        // 2. Verify not expired + Argon2 verify
        if prt.is_expired() {
            self.password_reset_token_repository
                .delete_by_token_id(input.token_id)
                .await?;
            return Err(CoreError::ExpiredToken);
        }

        if is_pending_token_hash(&prt.token_hash) {
            return Err(CoreError::InvalidToken);
        }

        let is_valid = self
            .hasher_repository
            .verify_magic_token(&input.token, &prt.token_hash)
            .await
            .map_err(|e| {
                error!("Token verification failed: {}", e);
                CoreError::InternalServerError
            })?;

        if !is_valid {
            let _ = self
                .password_reset_token_repository
                .delete_by_token_id(input.token_id)
                .await;
            return Err(CoreError::InvalidToken);
        }

        // 3. Enforce password policy before applying the new credential.
        let policy = self
            .password_policy_repository
            .find_by_realm_id(prt.realm_id)
            .await?
            .unwrap_or_else(|| PasswordPolicy::default(prt.realm_id));

        let scope = RealmScope::from_realm(
            self.realm_repository
                .get_by_id(prt.realm_id.into())
                .await?
                .ok_or(CoreError::InvalidRealm)?,
        );

        // Load the fresh user so a database error can never bypass the lockout check
        // or password-policy context.
        let target_user = self
            .user_repository
            .get_by_id(prt.user_id)
            .await?
            .in_realm(&scope)?;

        if target_user.get().is_locked(Utc::now()) {
            warn!(
                user_id = %target_user.get().id,
                "Refused a password reset completion: the account is locked"
            );
            return Err(CoreError::AccountLocked);
        }

        let email_local_buf = target_user
            .get()
            .email
            .as_deref()
            .and_then(|e| e.split('@').next())
            .map(str::to_string);

        validator::validate(
            &input.new_password,
            &policy,
            Some(target_user.get().username.as_str()),
            email_local_buf.as_deref(),
        )
        .map_err(violations_to_core_error)?;

        let hash_result = self
            .hasher_repository
            .hash_password(&input.new_password)
            .await
            .map_err(|e| {
                error!(user_id = %prt.user_id, error = %e, "complete_password_reset: hashing the new password failed");
                CoreError::HashPasswordError(e.to_string())
            })?;

        self.credential_repository
            .set_password_credential(prt.user_id, hash_result, false)
            .await
            .map_err(|e| {
                error!(user_id = %prt.user_id, error = ?e, "complete_password_reset: storing the password credential failed");
                CoreError::CreateCredentialError
            })?;

        let user_id = prt.user_id;
        let realm_id = prt.realm_id;
        let auth_session_code = prt.auth_session_code;

        // 5. Delete all reset tokens for this user
        self.password_reset_token_repository
            .delete_all_by_user_id(user_id)
            .await?;

        // 6. Remove UpdatePassword from required_actions if present
        let _ = self
            .user_required_action_repository
            .remove_required_action(user_id, RequiredAction::UpdatePassword)
            .await
            .inspect_err(|e| warn!("Failed to remove UpdatePassword required action: {}", e));

        self.token_revocation
            .revoke_all_user_access(user_id, realm_id)
            .await?;

        let realm_id_typed: RealmId = realm_id.into();

        // 7. Log SeaWatch PasswordResetCompleted
        let _ = self
            .security_event_repository
            .store_event(
                SecurityEvent::new(
                    realm_id_typed,
                    SecurityEventType::PasswordResetCompleted,
                    EventStatus::Success,
                    user_id,
                )
                .with_target("user".to_string(), user_id, None),
            )
            .await
            .inspect_err(|e| warn!("Failed to log password reset completed event: {}", e));

        // 8. Emit webhook auth.reset_password
        let _ = self
            .webhook_repository
            .notify(
                realm_id_typed,
                WebhookPayload::new(WebhookTrigger::AuthResetPassword, user_id, None::<()>),
            )
            .await
            .inspect_err(|e| warn!("Failed to emit password reset webhook: {}", e));

        let login_url = if let Some(session_code) =
            auth_session_code.filter(|code| input.browser_session == Some(*code))
        {
            match self
                .auth_session_repository
                .get_by_session_code(session_code)
                .await
            {
                Ok(auth_session) => match auth_session.in_realm(&scope) {
                    Ok(auth_session) => {
                        match self
                            .store_auth_code_and_generate_login_url(
                                auth_session.get(),
                                user_id,
                                &scope,
                                &[],
                                &input.webapp_base_url,
                            )
                            .await
                        {
                            Ok(finish) => Some(finish.into_parts()),
                            Err(e) => {
                                warn!(
                                    "Failed to generate login URL after password reset, falling back to console: {}",
                                    e
                                );
                                None
                            }
                        }
                    }
                    Err(_) => None,
                },
                Err(_) => {
                    // Session might have expired or been purged between request and completion.
                    // Falling back to console-login is safer than returning a 500 here.
                    None
                }
            }
        } else {
            None
        };

        let (login_url, sso_session) = match login_url {
            Some((login_url, sso_session)) => (Some(login_url), sso_session),
            None => (None, None),
        };

        Ok(CompletePasswordResetOutput {
            user_id,
            realm_id,
            login_url,
            sso_session,
        })
    }

    async fn verify_reset_token(&self, input: VerifyResetTokenInput) -> Result<(), CoreError> {
        let prt = self
            .password_reset_token_repository
            .get_by_token_id(input.token_id)
            .await?
            .ok_or(CoreError::NotFound)?;

        if prt.is_expired() {
            self.password_reset_token_repository
                .delete_by_token_id(input.token_id)
                .await?;
            return Err(CoreError::ExpiredToken);
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn totp_codes_match_the_rfc_6238_sha1_vectors() {
        let secret = b"12345678901234567890";
        for (time, expected) in [
            (59_u64, 94_287_082_u32),
            (1_111_111_109, 7_081_804),
            (1_111_111_111, 14_050_471),
            (1_234_567_890, 89_005_924),
            (2_000_000_000, 69_279_037),
            (20_000_000_000, 65_353_130),
        ] {
            assert_eq!(generate_totp_code(secret, time / 30, 8).unwrap(), expected);
        }
    }
    use crate::domain::{
        authentication::{
            entities::{AuthProtocol, AuthenticationError},
            ports::{MockAuthSessionRepository, MockLoginAdmissionPort, MockSsoSessionPort},
        },
        common::services::tests::create_test_realm_with_name,
        credential::{entities::CredentialError, ports::MockCredentialRepository},
        password_policy::repository::MockPasswordPolicyRepository,
        realm::ports::MockRealmRepository,
        seawatch::ports::MockSecurityEventRepository,
        session::ports::MockTokenRevocationPort,
        trident::{
            entities::{ActiveMagicLinks, MagicLink},
            ports::{
                MockLoginMailOutbox, MockMagicLinkRepository, MockOtpEnrollmentRepository,
                MockPasswordResetTokenRepository, MockRecoveryCodeRepository, OtpEnrollment,
            },
        },
        user::ports::{
            MockUserRepository, MockUserRequiredActionRepository, MockUserRoleRepository,
        },
        webhook::ports::MockWebhookRepository,
    };
    use base64::prelude::{BASE64_URL_SAFE_NO_PAD, Engine as _};
    use chrono::DateTime;
    use ferriskey_domain::elevation::ports::MockElevationRepository;
    use ferriskey_domain::realm::{Realm, RealmSetting};
    use ferriskey_security::crypto::{entities::HashResult, ports::MockHasherRepository};
    use p256::ecdsa::{Signature, SigningKey};
    use sha2::{Digest, Sha256};
    use signature::Signer;
    use std::sync::Mutex;
    use webauthn_rs::prelude::Credential as WebAuthnCredential;

    type TestTridentService = TridentServiceImpl<
        MockCredentialRepository,
        MockRecoveryCodeRepository,
        MockAuthSessionRepository,
        MockHasherRepository,
        MockUserRequiredActionRepository,
        MockMagicLinkRepository,
        MockUserRepository,
        MockRealmRepository,
        MockLoginMailOutbox,
        MockPasswordResetTokenRepository,
        MockSecurityEventRepository,
        MockWebhookRepository,
        MockPasswordPolicyRepository,
        MockOtpEnrollmentRepository,
        MockUserRoleRepository,
        MockTokenRevocationPort,
        MockSsoSessionPort,
        MockElevationRepository,
        MockLoginAdmissionPort,
    >;

    /// `(user_id, secret, expires_at)` as handed to `start_enrollment`.
    type CapturedEnrollment = Arc<Mutex<Option<(Uuid, String, DateTime<Utc>)>>>;

    struct TridentTestBuilder {
        credential_repo: Arc<MockCredentialRepository>,
        recovery_code_repo: Arc<MockRecoveryCodeRepository>,
        auth_session_repo: Arc<MockAuthSessionRepository>,
        hasher_repo: Arc<MockHasherRepository>,
        user_required_action_repo: Arc<MockUserRequiredActionRepository>,
        magic_link_repo: Arc<MockMagicLinkRepository>,
        user_repo: Arc<MockUserRepository>,
        realm_repo: Arc<MockRealmRepository>,
        login_mail_outbox: Arc<MockLoginMailOutbox>,
        prt_repo: Arc<MockPasswordResetTokenRepository>,
        security_event_repo: Arc<MockSecurityEventRepository>,
        webhook_repo: Arc<MockWebhookRepository>,
        password_policy_repo: Arc<MockPasswordPolicyRepository>,
        otp_enrollment_repo: Arc<MockOtpEnrollmentRepository>,
        user_role_repo: Arc<MockUserRoleRepository>,
        token_revocation: Arc<MockTokenRevocationPort>,
        sso_session: Arc<MockSsoSessionPort>,
        elevation_repo: Arc<MockElevationRepository>,
        admission: Option<MockLoginAdmissionPort>,
        login_realm: Option<Realm>,
    }

    fn proceeding_admission() -> MockLoginAdmissionPort {
        let mut admission = MockLoginAdmissionPort::new();
        admission
            .expect_admit()
            .returning(|_| Box::pin(async { Ok(LoginAdmission::Proceed) }));
        admission
    }

    impl TridentTestBuilder {
        fn new() -> Self {
            Self {
                credential_repo: Arc::new(MockCredentialRepository::new()),
                recovery_code_repo: Arc::new(MockRecoveryCodeRepository::new()),
                auth_session_repo: Arc::new(MockAuthSessionRepository::new()),
                hasher_repo: Arc::new(MockHasherRepository::new()),
                user_required_action_repo: Arc::new(MockUserRequiredActionRepository::new()),
                magic_link_repo: Arc::new(MockMagicLinkRepository::new()),
                user_repo: Arc::new(MockUserRepository::new()),
                realm_repo: Arc::new(MockRealmRepository::new()),
                login_mail_outbox: Arc::new(MockLoginMailOutbox::new()),
                prt_repo: Arc::new(MockPasswordResetTokenRepository::new()),
                security_event_repo: Arc::new(MockSecurityEventRepository::new()),
                webhook_repo: Arc::new(MockWebhookRepository::new()),
                password_policy_repo: Arc::new(MockPasswordPolicyRepository::new()),
                otp_enrollment_repo: Arc::new(MockOtpEnrollmentRepository::new()),
                user_role_repo: Arc::new(MockUserRoleRepository::new()),
                token_revocation: Arc::new(MockTokenRevocationPort::new()),
                sso_session: Arc::new(MockSsoSessionPort::new()),
                elevation_repo: Arc::new(MockElevationRepository::new()),
                admission: None,
                login_realm: None,
            }
        }

        fn with_admission(mut self, admission: MockLoginAdmissionPort) -> Self {
            self.admission = Some(admission);
            self
        }

        fn with_realm_and_user(mut self, realm: &Realm, user: &User) -> Self {
            self.login_realm = Some(realm.clone());
            let resolved = realm.clone();
            Arc::get_mut(&mut self.realm_repo)
                .unwrap()
                .expect_get_by_name()
                .returning(move |_| {
                    let realm = resolved.clone();
                    Box::pin(async move { Ok(Some(realm)) })
                });

            let owner = user.clone();
            Arc::get_mut(&mut self.user_repo)
                .unwrap()
                .expect_get_by_id()
                .returning(move |_| {
                    let user = owner.clone();
                    Box::pin(async move { Ok(Unscoped::new(user)) })
                });

            self
        }

        fn with_user_access_revoked(mut self, times: usize) -> Self {
            Arc::get_mut(&mut self.token_revocation)
                .unwrap()
                .expect_revoke_all_user_access()
                .times(times)
                .returning(|_, _| Box::pin(async { Ok(()) }));
            self
        }

        /// Fallbacks for the login lookups and factor writes most steps make;
        /// a test's own expectations, set earlier, are matched first.
        fn with_login_fallbacks(mut self) -> Self {
            let Some(repo) = Arc::get_mut(&mut self.auth_session_repo) else {
                return self;
            };
            if let Some(realm) = self.login_realm.clone() {
                repo.expect_get_by_session_code().returning(move |code| {
                    let session = auth_session_without_state(&realm, code);
                    Box::pin(async move { Ok(Unscoped::new(session)) })
                });
            }
            repo.expect_record_verified_factor()
                .returning(|_, _| Box::pin(async { Ok(()) }));
            repo.expect_record_password_update()
                .returning(|_, _| Box::pin(async { Ok(()) }));
            self
        }

        fn build(self) -> TestTridentService {
            let builder = self.with_login_fallbacks();
            TridentServiceImpl::new(
                builder.credential_repo,
                builder.recovery_code_repo,
                builder.auth_session_repo,
                builder.hasher_repo,
                builder.user_required_action_repo,
                builder.magic_link_repo,
                builder.user_repo,
                builder.realm_repo,
                builder.login_mail_outbox,
                builder.prt_repo,
                builder.security_event_repo,
                builder.webhook_repo,
                builder.password_policy_repo,
                builder.otp_enrollment_repo,
                builder.user_role_repo,
                builder.token_revocation,
                builder.sso_session,
                builder.elevation_repo,
                Arc::new(builder.admission.unwrap_or_else(proceeding_admission)),
                FlowRecorder::disabled(),
            )
        }
    }

    fn create_test_realm_setting(realm_id: RealmId, forgot_password_enabled: bool) -> RealmSetting {
        let mut settings = RealmSetting::new(realm_id, Some("RS256".to_string()));
        settings.forgot_password_enabled = forgot_password_enabled;
        settings
    }

    fn create_test_user_with_email(
        realm: &crate::domain::realm::entities::Realm,
        email: &str,
    ) -> crate::domain::user::entities::User {
        crate::domain::common::services::tests::create_test_user_with_params_and_realm(
            realm,
            "testuser",
            email.to_string(),
            true,
        )
    }

    // ── generate_magic_link ─────────────────────────────────────────────

    /// A builder that walks `generate_magic_link` up to recording the
    /// remember-me choice on the auth session.
    fn magic_link_send_builder() -> TridentTestBuilder {
        let mut builder = TridentTestBuilder::new();
        let realm = create_test_realm_with_name("test-realm");
        let mut settings = create_test_realm_setting(realm.id, false);
        settings.magic_link_enabled = true;
        let user = create_test_user_with_email(&realm, "user@example.com");
        builder.login_realm = Some(realm.clone());

        Arc::get_mut(&mut builder.realm_repo)
            .unwrap()
            .expect_get_by_name()
            .returning(move |_| {
                let r = realm.clone();
                Box::pin(async move { Ok(Some(r)) })
            });
        Arc::get_mut(&mut builder.realm_repo)
            .unwrap()
            .expect_get_realm_settings()
            .returning(move |_| {
                let s = settings.clone();
                Box::pin(async move { Ok(Some(s)) })
            });
        Arc::get_mut(&mut builder.user_repo)
            .unwrap()
            .expect_get_by_email()
            .returning(move |_, _| {
                let u = user.clone();
                Box::pin(async move { Ok(Some(u)) })
            });
        Arc::get_mut(&mut builder.magic_link_repo)
            .unwrap()
            .expect_count_active()
            .returning(|_, _| Box::pin(async { Ok(ActiveMagicLinks::default()) }));
        Arc::get_mut(&mut builder.hasher_repo)
            .unwrap()
            .expect_hash_magic_token()
            .returning(|_| {
                Box::pin(async {
                    Ok(crate::domain::crypto::HashResult::new(
                        "hash".to_string(),
                        "salt".to_string(),
                        1,
                        "argon2id".to_string(),
                    ))
                })
            });
        builder
    }

    fn magic_link_input(session_code: Uuid) -> MagicLinkInput {
        MagicLinkInput {
            realm_name: "test-realm".to_string(),
            email: "user@example.com".to_string(),
            base_url: "https://auth.example".to_string(),
            session_code: Some(session_code.to_string()),
            remember_me: false,
            user_agent: Some("Mozilla/5.0 (test)".to_string()),
        }
    }

    #[tokio::test]
    async fn no_magic_link_is_created_when_the_remember_me_choice_cannot_be_recorded() {
        let session_code = Uuid::new_v4();
        let mut builder = magic_link_send_builder();
        Arc::get_mut(&mut builder.auth_session_repo)
            .unwrap()
            .expect_set_remember_me()
            .withf(move |code, remember| *code == session_code && !*remember)
            .times(1)
            .returning(|_, _| Box::pin(async { Err(AuthenticationError::Invalid) }));
        Arc::get_mut(&mut builder.magic_link_repo)
            .unwrap()
            .expect_create_magic_link()
            .never();

        let result = builder
            .build()
            .generate_magic_link(magic_link_input(session_code))
            .await;

        assert!(
            result.is_err(),
            "a link that could carry a stale remember-me choice must not be sent"
        );
    }

    #[tokio::test]
    async fn a_vanished_auth_session_does_not_block_the_magic_link() {
        let session_code = Uuid::new_v4();
        let mut builder = magic_link_send_builder();
        Arc::get_mut(&mut builder.auth_session_repo)
            .unwrap()
            .expect_get_by_session_code()
            .withf(move |code| *code == session_code)
            .times(1)
            .returning(|_| Box::pin(async { Err(AuthenticationError::NotFound) }));
        // Stop right after the link is stored: the email path is not under test.
        Arc::get_mut(&mut builder.magic_link_repo)
            .unwrap()
            .expect_create_magic_link()
            .times(1)
            .returning(|_, _, _, _, _, _| Box::pin(async { Err(CoreError::InternalServerError) }));

        let _ = builder
            .build()
            .generate_magic_link(magic_link_input(session_code))
            .await;
    }

    // ── request_password_reset ──────────────────────────────────────────

    type Mails = Arc<Mutex<Vec<QueuedLoginMail>>>;
    type Stored = Arc<Mutex<Vec<SecurityEvent>>>;
    type Calls = Arc<Mutex<Vec<String>>>;

    struct FlowProbe {
        mails: Mails,
        events: Stored,
        calls: Calls,
        stored_hashes: Calls,
    }

    impl FlowProbe {
        fn new() -> Self {
            Self {
                mails: Arc::new(Mutex::new(Vec::new())),
                events: Arc::new(Mutex::new(Vec::new())),
                calls: Arc::new(Mutex::new(Vec::new())),
                stored_hashes: Arc::new(Mutex::new(Vec::new())),
            }
        }

        fn stored_hashes(&self) -> Vec<String> {
            self.stored_hashes
                .lock()
                .map(|g| g.clone())
                .unwrap_or_default()
        }

        fn mails(&self) -> Vec<QueuedLoginMail> {
            self.mails.lock().map(|g| g.clone()).unwrap_or_default()
        }

        fn events(&self) -> Vec<SecurityEvent> {
            self.events.lock().map(|g| g.clone()).unwrap_or_default()
        }

        fn calls(&self) -> Vec<String> {
            self.calls.lock().map(|g| g.clone()).unwrap_or_default()
        }

        fn record(calls: &Calls, entry: String) {
            if let Ok(mut guard) = calls.lock() {
                guard.push(entry);
            }
        }
    }

    fn with_flow_probe(builder: &mut TridentTestBuilder, probe: &FlowProbe, accept: bool) {
        let mails = Arc::clone(&probe.mails);
        let calls = Arc::clone(&probe.calls);
        Arc::get_mut(&mut builder.login_mail_outbox)
            .unwrap()
            .expect_enqueue()
            .returning(move |mail| {
                FlowProbe::record(&calls, "enqueued".to_string());
                if let Ok(mut guard) = mails.lock() {
                    guard.push(mail.clone());
                }
                let outcome = if accept {
                    Ok(())
                } else {
                    Err(CoreError::InternalServerError)
                };
                Box::pin(async move { outcome })
            });

        let events = Arc::clone(&probe.events);
        Arc::get_mut(&mut builder.security_event_repo)
            .unwrap()
            .expect_store_event()
            .returning(move |event| {
                if let Ok(mut guard) = events.lock() {
                    guard.push(event);
                }
                Box::pin(async { Ok(()) })
            });

        let calls = Arc::clone(&probe.calls);
        Arc::get_mut(&mut builder.hasher_repo)
            .unwrap()
            .expect_hash_magic_token()
            .returning(move |token| {
                FlowProbe::record(&calls, format!("hashed:{token}"));
                Box::pin(async {
                    Ok(HashResult::new(
                        "hashed".to_string(),
                        "salt".to_string(),
                        1,
                        "argon2".to_string(),
                    ))
                })
            });
    }

    fn with_realm_and_email_lookup(
        builder: &mut TridentTestBuilder,
        settings: impl Fn(RealmId) -> RealmSetting + Send + Sync + 'static,
        user: Option<User>,
    ) {
        let mut realm = create_test_realm_with_name("test-realm");
        if let Some(user) = user.as_ref() {
            realm.id = user.realm_id;
        }
        let realm_settings = settings(realm.id);
        Arc::get_mut(&mut builder.realm_repo)
            .unwrap()
            .expect_get_by_name()
            .returning(move |_| {
                let r = realm.clone();
                Box::pin(async move { Ok(Some(r)) })
            });
        Arc::get_mut(&mut builder.realm_repo)
            .unwrap()
            .expect_get_realm_settings()
            .returning(move |_| {
                let s = realm_settings.clone();
                Box::pin(async move { Ok(Some(s)) })
            });
        Arc::get_mut(&mut builder.user_repo)
            .unwrap()
            .expect_get_by_email()
            .returning(move |_, _| {
                let u = user.clone();
                Box::pin(async move { Ok(u) })
            });
    }

    fn known_user() -> User {
        let realm = create_test_realm_with_name("test-realm");
        create_test_user_with_email(&realm, "user@example.com")
    }

    fn magic_flow_builder(
        probe: &FlowProbe,
        accept: bool,
        user: Option<User>,
    ) -> TridentTestBuilder {
        magic_flow_builder_with_active_links(probe, accept, user, ActiveMagicLinks::default())
    }

    fn magic_flow_builder_with_active_links(
        probe: &FlowProbe,
        accept: bool,
        user: Option<User>,
        active_links: ActiveMagicLinks,
    ) -> TridentTestBuilder {
        let mut builder = TridentTestBuilder::new();
        Arc::get_mut(&mut builder.magic_link_repo)
            .unwrap()
            .expect_count_active()
            .returning(move |_, _| Box::pin(async move { Ok(active_links) }));
        with_realm_and_email_lookup(
            &mut builder,
            |realm_id| {
                let mut settings = create_test_realm_setting(realm_id, false);
                settings.magic_link_enabled = true;
                settings
            },
            user,
        );
        with_flow_probe(&mut builder, probe, accept);
        let calls = Arc::clone(&probe.calls);
        let hashes = Arc::clone(&probe.stored_hashes);
        Arc::get_mut(&mut builder.magic_link_repo)
            .unwrap()
            .expect_create_magic_link()
            .returning(move |_, _, token_id, hash, _, _| {
                FlowProbe::record(&calls, format!("stored:{token_id}"));
                FlowProbe::record(&hashes, hash.to_string());
                Box::pin(async { Ok(()) })
            });
        let calls = Arc::clone(&probe.calls);
        Arc::get_mut(&mut builder.magic_link_repo)
            .unwrap()
            .expect_delete_by_token_id()
            .returning(move |token_id| {
                FlowProbe::record(&calls, format!("deleted:{token_id}"));
                Box::pin(async { Ok(()) })
            });
        builder
    }

    fn reset_flow_builder(
        probe: &FlowProbe,
        accept: bool,
        user: Option<User>,
    ) -> TridentTestBuilder {
        let mut builder = TridentTestBuilder::new();
        with_realm_and_email_lookup(
            &mut builder,
            |realm_id| create_test_realm_setting(realm_id, true),
            user,
        );
        with_flow_probe(&mut builder, probe, accept);
        Arc::get_mut(&mut builder.prt_repo)
            .unwrap()
            .expect_count_active_by_user_id()
            .returning(|_| Box::pin(async { Ok(0) }));
        let calls = Arc::clone(&probe.calls);
        let hashes = Arc::clone(&probe.stored_hashes);
        Arc::get_mut(&mut builder.prt_repo)
            .unwrap()
            .expect_create()
            .returning(move |token| {
                FlowProbe::record(&calls, format!("stored:{}", token.token_id));
                FlowProbe::record(&hashes, token.token_hash.clone());
                Box::pin(async { Ok(()) })
            });
        let calls = Arc::clone(&probe.calls);
        Arc::get_mut(&mut builder.prt_repo)
            .unwrap()
            .expect_delete_by_token_id()
            .returning(move |token_id| {
                FlowProbe::record(&calls, format!("deleted:{token_id}"));
                Box::pin(async { Ok(()) })
            });
        builder
    }

    fn assert_refused_mail_dropped_its_token(probe: &FlowProbe) {
        let calls = probe.calls();
        let stored = calls
            .iter()
            .find_map(|call| call.strip_prefix("stored:"))
            .expect("a stored token");
        assert_eq!(
            calls.last().map(String::as_str),
            Some(format!("deleted:{stored}").as_str()),
            "{calls:?}"
        );
    }

    fn reset_input() -> RequestPasswordResetInput {
        RequestPasswordResetInput {
            realm_name: "test-realm".to_string(),
            email: "user@example.com".to_string(),
            base_url: "http://localhost:5555".to_string(),
            session_code: None,
            user_agent: Some("Mozilla/5.0 (test)".to_string()),
        }
    }

    fn plain_magic_link_input() -> MagicLinkInput {
        MagicLinkInput {
            realm_name: "test-realm".to_string(),
            email: "user@example.com".to_string(),
            base_url: "https://auth.example".to_string(),
            session_code: None,
            remember_me: false,
            user_agent: Some("Mozilla/5.0 (test)".to_string()),
        }
    }

    fn assert_queued_after_storing(probe: &FlowProbe, token_id: Uuid) {
        assert_eq!(
            probe.calls(),
            vec![format!("stored:{token_id}"), "enqueued".to_string()]
        );
        assert_eq!(probe.stored_hashes(), vec![pending_token_hash(token_id)]);
    }

    fn assert_mail_matches(
        mail: &QueuedLoginMail,
        kind: LoginMailKind,
        user: &User,
        base_url: &str,
        minutes: i64,
    ) {
        assert_eq!(mail.kind, kind);
        assert_eq!(mail.user_id, user.id);
        assert_eq!(Some(mail.email.as_str()), user.email.as_deref());
        assert_eq!(mail.realm_id, user.realm_id);
        assert_eq!(mail.base_url, base_url);
        assert_eq!(mail.user_agent.as_deref(), Some("Mozilla/5.0 (test)"));
        assert_eq!((mail.expires_at - mail.requested_at).num_minutes(), minutes);
        assert_eq!(mail.attempt_count, 0);
    }

    #[tokio::test]
    async fn generate_magic_link_for_a_known_user_stores_the_link_then_enqueues_the_mail() {
        let probe = FlowProbe::new();
        let user = known_user();
        let builder = magic_flow_builder(&probe, true, Some(user.clone()));

        let result = builder
            .build()
            .generate_magic_link(plain_magic_link_input())
            .await;

        assert!(result.is_ok());
        let mails = probe.mails();
        assert_eq!(mails.len(), 1);
        assert_mail_matches(
            &mails[0],
            LoginMailKind::MagicLink,
            &user,
            "https://auth.example",
            15,
        );
        assert_queued_after_storing(&probe, mails[0].token_id);
        assert!(probe.events().is_empty());
    }

    #[tokio::test]
    async fn generate_magic_link_at_a_limit_stores_and_enqueues_nothing() {
        for active in [
            ActiveMagicLinks {
                for_user: 3,
                for_auth_session: 3,
            },
            ActiveMagicLinks {
                for_user: 20,
                for_auth_session: 0,
            },
        ] {
            let probe = FlowProbe::new();
            let builder =
                magic_flow_builder_with_active_links(&probe, true, Some(known_user()), active);

            let result = builder
                .build()
                .generate_magic_link(plain_magic_link_input())
                .await;

            assert!(result.is_ok());
            assert!(probe.mails().is_empty(), "{active:?}");
            assert!(probe.calls().is_empty(), "{active:?}: {:?}", probe.calls());
        }
    }

    #[tokio::test]
    async fn links_requested_from_other_browsers_do_not_block_a_magic_link() {
        let probe = FlowProbe::new();
        let active = ActiveMagicLinks {
            for_user: 19,
            for_auth_session: 2,
        };
        let builder =
            magic_flow_builder_with_active_links(&probe, true, Some(known_user()), active);

        let result = builder
            .build()
            .generate_magic_link(plain_magic_link_input())
            .await;

        assert!(result.is_ok());
        assert_eq!(probe.mails().len(), 1);
    }

    #[tokio::test]
    async fn a_refused_magic_link_request_keeps_the_earlier_remember_me_choice() {
        let session_code = Uuid::new_v4();
        let mut builder = magic_link_send_builder();
        Arc::get_mut(&mut builder.auth_session_repo)
            .unwrap()
            .expect_set_remember_me()
            .never();
        let links = Arc::get_mut(&mut builder.magic_link_repo).unwrap();
        links.checkpoint();
        links
            .expect_count_active()
            .withf(move |_, code| *code == Some(session_code))
            .times(1)
            .returning(|_, _| {
                Box::pin(async {
                    Ok(ActiveMagicLinks {
                        for_user: 3,
                        for_auth_session: 3,
                    })
                })
            });
        links.expect_create_magic_link().never();

        let result = builder
            .build()
            .generate_magic_link(MagicLinkInput {
                remember_me: true,
                ..magic_link_input(session_code)
            })
            .await;

        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn an_unknown_auth_session_shares_the_limit_of_requests_without_one() {
        let mut builder = magic_link_send_builder();
        Arc::get_mut(&mut builder.auth_session_repo)
            .unwrap()
            .expect_get_by_session_code()
            .returning(|_| Box::pin(async { Err(AuthenticationError::NotFound) }));
        let links = Arc::get_mut(&mut builder.magic_link_repo).unwrap();
        links.checkpoint();
        links
            .expect_count_active()
            .withf(|_, auth_session_code| auth_session_code.is_none())
            .times(1)
            .returning(|_, _| {
                Box::pin(async {
                    Ok(ActiveMagicLinks {
                        for_user: 3,
                        for_auth_session: 3,
                    })
                })
            });
        links.expect_create_magic_link().never();

        let result = builder
            .build()
            .generate_magic_link(magic_link_input(Uuid::new_v4()))
            .await;

        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn generate_magic_link_for_an_unknown_email_enqueues_nothing() {
        let probe = FlowProbe::new();
        let builder = magic_flow_builder(&probe, true, None);

        let result = builder
            .build()
            .generate_magic_link(plain_magic_link_input())
            .await;

        assert!(result.is_ok());
        assert!(probe.mails().is_empty());
        assert!(probe.calls().is_empty());
    }

    #[tokio::test]
    async fn generate_magic_link_answers_ok_and_records_the_event_when_the_outbox_is_unavailable() {
        let probe = FlowProbe::new();
        let user = known_user();
        let builder = magic_flow_builder(&probe, false, Some(user.clone()));

        let result = builder
            .build()
            .generate_magic_link(plain_magic_link_input())
            .await;

        assert!(result.is_ok());
        let events = probe.events();
        assert_eq!(events.len(), 1);
        assert!(matches!(
            events[0].event_type,
            SecurityEventType::EmailNotSent
        ));
        let details = events[0].details.clone().unwrap_or_default();
        assert_eq!(details["error_code"], "MAIL_OUTBOX_UNAVAILABLE");
        assert_eq!(details["email_type"], "magic_link");
        assert_eq!(details["user_id"], user.id.to_string());
        assert_refused_mail_dropped_its_token(&probe);
    }

    #[tokio::test]
    async fn request_password_reset_for_a_known_user_stores_the_token_then_enqueues_the_mail() {
        let probe = FlowProbe::new();
        let user = known_user();
        let builder = reset_flow_builder(&probe, true, Some(user.clone()));

        let result = builder.build().request_password_reset(reset_input()).await;

        assert!(result.is_ok());
        let mails = probe.mails();
        assert_eq!(mails.len(), 1);
        assert_mail_matches(
            &mails[0],
            LoginMailKind::PasswordReset,
            &user,
            "http://localhost:5555",
            30,
        );
        assert_queued_after_storing(&probe, mails[0].token_id);
        let events = probe.events();
        assert_eq!(events.len(), 1);
        assert!(matches!(
            events[0].event_type,
            SecurityEventType::PasswordResetRequested
        ));
    }

    #[tokio::test]
    async fn request_password_reset_for_an_unknown_email_enqueues_nothing() {
        let probe = FlowProbe::new();
        let builder = reset_flow_builder(&probe, true, None);

        let result = builder.build().request_password_reset(reset_input()).await;

        assert!(result.is_ok());
        assert!(probe.mails().is_empty());
        assert!(probe.calls().is_empty());
    }

    #[tokio::test]
    async fn request_password_reset_answers_ok_and_records_the_event_when_the_outbox_is_unavailable()
     {
        let probe = FlowProbe::new();
        let user = known_user();
        let builder = reset_flow_builder(&probe, false, Some(user.clone()));

        let result = builder.build().request_password_reset(reset_input()).await;

        assert!(result.is_ok());
        let events = probe.events();
        let refused: Vec<_> = events
            .iter()
            .filter(|event| matches!(event.event_type, SecurityEventType::EmailNotSent))
            .collect();
        assert_eq!(refused.len(), 1);
        let details = refused[0].details.clone().unwrap_or_default();
        assert_eq!(details["error_code"], "MAIL_OUTBOX_UNAVAILABLE");
        assert_eq!(details["email_type"], "reset_password");
        assert_eq!(details["user_id"], user.id.to_string());
        assert_refused_mail_dropped_its_token(&probe);
    }

    #[tokio::test]
    async fn neither_flow_purges_expired_rows_inline() {
        let probe = FlowProbe::new();
        let builder = magic_flow_builder(&probe, true, Some(known_user()));
        assert!(
            builder
                .build()
                .generate_magic_link(plain_magic_link_input())
                .await
                .is_ok()
        );

        let probe = FlowProbe::new();
        let builder = reset_flow_builder(&probe, true, Some(known_user()));
        assert!(
            builder
                .build()
                .request_password_reset(reset_input())
                .await
                .is_ok()
        );
    }

    #[tokio::test]
    async fn request_password_reset_unknown_email_returns_ok() {
        let mut builder = TridentTestBuilder::new();
        let realm = create_test_realm_with_name("test-realm");
        let settings = create_test_realm_setting(realm.id, true);

        let realm_clone = realm.clone();
        Arc::get_mut(&mut builder.realm_repo)
            .unwrap()
            .expect_get_by_name()
            .returning(move |_| {
                let r = realm_clone.clone();
                Box::pin(async move { Ok(Some(r)) })
            });

        let settings_clone = settings.clone();
        Arc::get_mut(&mut builder.realm_repo)
            .unwrap()
            .expect_get_realm_settings()
            .returning(move |_| {
                let s = settings_clone.clone();
                Box::pin(async move { Ok(Some(s)) })
            });

        Arc::get_mut(&mut builder.user_repo)
            .unwrap()
            .expect_get_by_email()
            .returning(|_, _| Box::pin(async { Ok(None) }));

        let service = builder.build();
        let result = service
            .request_password_reset(RequestPasswordResetInput {
                realm_name: "test-realm".to_string(),
                email: "unknown@example.com".to_string(),
                base_url: "http://localhost:5555".to_string(),
                session_code: None,
                user_agent: Some("Mozilla/5.0 (test)".to_string()),
            })
            .await;

        // Must return Ok to avoid leaking email existence
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn request_password_reset_rate_limit_skips_token_creation() {
        let mut builder = TridentTestBuilder::new();
        let realm = create_test_realm_with_name("test-realm");
        let settings = create_test_realm_setting(realm.id, true);
        let user = create_test_user_with_email(&realm, "user@example.com");

        let realm_clone = realm.clone();
        Arc::get_mut(&mut builder.realm_repo)
            .unwrap()
            .expect_get_by_name()
            .returning(move |_| {
                let r = realm_clone.clone();
                Box::pin(async move { Ok(Some(r)) })
            });

        let settings_clone = settings.clone();
        Arc::get_mut(&mut builder.realm_repo)
            .unwrap()
            .expect_get_realm_settings()
            .returning(move |_| {
                let s = settings_clone.clone();
                Box::pin(async move { Ok(Some(s)) })
            });

        let user_clone = user.clone();
        Arc::get_mut(&mut builder.user_repo)
            .unwrap()
            .expect_get_by_email()
            .returning(move |_, _| {
                let u = user_clone.clone();
                Box::pin(async move { Ok(Some(u)) })
            });

        // Already 3 active tokens → rate limited
        Arc::get_mut(&mut builder.prt_repo)
            .unwrap()
            .expect_count_active_by_user_id()
            .returning(|_| Box::pin(async { Ok(3) }));

        // create() should NOT be called
        Arc::get_mut(&mut builder.prt_repo)
            .unwrap()
            .expect_create()
            .never()
            .returning(|_| Box::pin(async { Ok(()) }));

        let service = builder.build();
        let result = service
            .request_password_reset(RequestPasswordResetInput {
                realm_name: "test-realm".to_string(),
                email: "user@example.com".to_string(),
                base_url: "http://localhost:5555".to_string(),
                session_code: None,
                user_agent: Some("Mozilla/5.0 (test)".to_string()),
            })
            .await;

        // Returns Ok even when rate limited (no information leak)
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn request_password_reset_disabled_returns_forbidden() {
        let mut builder = TridentTestBuilder::new();
        let realm = create_test_realm_with_name("test-realm");
        let settings = create_test_realm_setting(realm.id, false);

        let realm_clone = realm.clone();
        Arc::get_mut(&mut builder.realm_repo)
            .unwrap()
            .expect_get_by_name()
            .returning(move |_| {
                let r = realm_clone.clone();
                Box::pin(async move { Ok(Some(r)) })
            });

        let settings_clone = settings.clone();
        Arc::get_mut(&mut builder.realm_repo)
            .unwrap()
            .expect_get_realm_settings()
            .returning(move |_| {
                let s = settings_clone.clone();
                Box::pin(async move { Ok(Some(s)) })
            });

        let service = builder.build();
        let result = service
            .request_password_reset(RequestPasswordResetInput {
                realm_name: "test-realm".to_string(),
                email: "user@example.com".to_string(),
                base_url: "http://localhost:5555".to_string(),
                session_code: None,
                user_agent: Some("Mozilla/5.0 (test)".to_string()),
            })
            .await;

        assert!(matches!(result, Err(CoreError::Forbidden(_))));
    }

    #[tokio::test]
    async fn update_password_refuses_a_login_that_owes_no_password_update() {
        let realm = create_test_realm_with_name("test-realm");
        let user = create_test_user_with_email(&realm, "user@example.com");
        let mut builder = TridentTestBuilder::new().with_realm_and_user(&realm, &user);

        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_get_credentials_by_user_id()
            .returning(|_| Box::pin(async { Ok(Vec::new()) }));
        Arc::get_mut(&mut builder.user_role_repo)
            .unwrap()
            .expect_get_user_roles()
            .returning(|_| Box::pin(async { Ok(Vec::new()) }));
        Arc::get_mut(&mut builder.realm_repo)
            .unwrap()
            .expect_get_realm_settings()
            .returning(|_| Box::pin(async { Ok(None) }));
        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_create_credential()
            .never();

        let result = builder
            .build()
            .update_password(
                Identity::User(user),
                UpdatePasswordInput {
                    realm_name: "test-realm".to_string(),
                    session_code: TEST_SESSION_CODE.to_string(),
                    webapp_base_url: "http://localhost:5555".to_string(),
                    second_factor_verified: true,
                    value: "Str0ng!P@ssword#2024".to_string(),
                },
            )
            .await;

        assert!(
            matches!(result, Err(CoreError::Forbidden(_))),
            "a step token that owes no password update must not change the password: {result:?}"
        );
    }

    /// A login whose password update already went through: no action row
    /// and no temporary credential left, the update recorded on the login.
    fn builder_after_a_password_update(
        realm: &Realm,
        user: &User,
        resent_value_matches: bool,
    ) -> TridentTestBuilder {
        let user_id = user.id;
        let mut builder = TridentTestBuilder::new().with_realm_and_user(realm, user);

        let login_realm = realm.clone();
        Arc::get_mut(&mut builder.auth_session_repo)
            .unwrap()
            .expect_get_by_session_code()
            .returning(move |code| {
                let mut session = auth_session_without_state(&login_realm, code);
                session.password_updated_by = Some(user_id);
                Box::pin(async move { Ok(Unscoped::new(session)) })
            });
        Arc::get_mut(&mut builder.auth_session_repo)
            .unwrap()
            .expect_record_password_update()
            .never();
        Arc::get_mut(&mut builder.auth_session_repo)
            .unwrap()
            .expect_complete_login()
            .never();
        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_get_credentials_by_user_id()
            .returning(|_| Box::pin(async { Ok(Vec::new()) }));
        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_set_password_credential()
            .never();
        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_update_password_credential()
            .never();
        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_get_password_credential()
            .returning(move |_| {
                let credential = password_credential(user_id);
                Box::pin(async move { Ok(credential) })
            });
        Arc::get_mut(&mut builder.hasher_repo)
            .unwrap()
            .expect_verify_password()
            .returning(move |_, _, _, _, _| Box::pin(async move { Ok(resent_value_matches) }));
        Arc::get_mut(&mut builder.hasher_repo)
            .unwrap()
            .expect_needs_rehash()
            .never();
        Arc::get_mut(&mut builder.hasher_repo)
            .unwrap()
            .expect_hash_password()
            .never();
        Arc::get_mut(&mut builder.user_role_repo)
            .unwrap()
            .expect_get_user_roles()
            .returning(|_| Box::pin(async { Ok(Vec::new()) }));
        Arc::get_mut(&mut builder.realm_repo)
            .unwrap()
            .expect_get_realm_settings()
            .returning(|_| Box::pin(async { Ok(None) }));
        builder
    }

    async fn send_password_update_again(
        builder: TridentTestBuilder,
        user: User,
    ) -> Result<UpdatePasswordOutput, CoreError> {
        builder
            .build()
            .update_password(
                Identity::User(user),
                UpdatePasswordInput {
                    realm_name: "test-realm".to_string(),
                    session_code: TEST_SESSION_CODE.to_string(),
                    webapp_base_url: "http://localhost:5555".to_string(),
                    second_factor_verified: true,
                    value: "An0ther!P@ssword#2025".to_string(),
                },
            )
            .await
    }

    #[tokio::test]
    async fn update_password_stops_when_the_credential_changed_before_it_settled() {
        let realm = create_test_realm_with_name("test-realm");
        let user = create_test_user_with_email(&realm, "user@example.com");
        let mut builder =
            builder_owing_a_password_update(&realm, &user).with_user_access_revoked(1);
        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_set_password_credential()
            .once()
            .withf(|_, _, temporary| *temporary)
            .returning(|_, _, _| Box::pin(async { Ok(()) }));
        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_update_password_credential()
            .once()
            .returning(|_, _, _, _| {
                Box::pin(async { Err(CredentialError::UpdateCredentialError) })
            });
        Arc::get_mut(&mut builder.user_required_action_repo)
            .unwrap()
            .expect_remove_required_action()
            .returning(|_, _| Box::pin(async { Ok(()) }));
        Arc::get_mut(&mut builder.auth_session_repo)
            .unwrap()
            .expect_record_password_update()
            .returning(|_, _| Box::pin(async { Ok(()) }));
        Arc::get_mut(&mut builder.auth_session_repo)
            .unwrap()
            .expect_complete_login()
            .never();

        let result = builder
            .build()
            .update_password(
                Identity::User(user),
                UpdatePasswordInput {
                    realm_name: "test-realm".to_string(),
                    session_code: TEST_SESSION_CODE.to_string(),
                    webapp_base_url: "http://localhost:5555".to_string(),
                    second_factor_verified: true,
                    value: "Str0ng!P@ssword#2024".to_string(),
                },
            )
            .await;

        assert!(
            result.is_err(),
            "a password set since this request wrote its own is kept, and the login does not move on: {result:?}"
        );
    }

    #[tokio::test]
    async fn update_password_keeps_the_update_due_when_revoking_access_fails() {
        let realm = create_test_realm_with_name("test-realm");
        let user = create_test_user_with_email(&realm, "user@example.com");
        let mut builder = builder_owing_a_password_update(&realm, &user);
        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_set_password_credential()
            .once()
            .withf(|_, _, temporary| *temporary)
            .returning(|_, _, _| Box::pin(async { Ok(()) }));
        Arc::get_mut(&mut builder.auth_session_repo)
            .unwrap()
            .expect_record_password_update()
            .returning(|_, _| Box::pin(async { Ok(()) }));
        Arc::get_mut(&mut builder.token_revocation)
            .unwrap()
            .expect_revoke_all_user_access()
            .times(1)
            .returning(|_, _| Box::pin(async { Err(CoreError::InternalServerError) }));
        Arc::get_mut(&mut builder.user_required_action_repo)
            .unwrap()
            .expect_remove_required_action()
            .never();

        let result = builder
            .build()
            .update_password(
                Identity::User(user),
                UpdatePasswordInput {
                    realm_name: "test-realm".to_string(),
                    session_code: TEST_SESSION_CODE.to_string(),
                    webapp_base_url: "http://localhost:5555".to_string(),
                    second_factor_verified: true,
                    value: "Str0ng!P@ssword#2024".to_string(),
                },
            )
            .await;

        assert!(
            result.is_err(),
            "a failed revocation fails the request and leaves the credential temporary, so the update stays due: {result:?}"
        );
    }

    #[tokio::test]
    async fn update_password_sent_again_hands_over_the_next_step_without_writing() {
        let realm = create_test_realm_with_name("test-realm");
        let mut user = create_test_user_with_email(&realm, "user@example.com");
        user.required_actions = vec![RequiredAction::ConfigureOtp];
        let builder =
            builder_after_a_password_update(&realm, &user, true).with_user_access_revoked(0);

        let result = send_password_update_again(builder, user)
            .await
            .expect("a login that already replaced the password moves on");

        assert!(result.already_updated);
        assert!(
            matches!(
                &result.progress,
                LoginProgress::ActionsPending(actions) if actions == &vec![RequiredAction::ConfigureOtp]
            ),
            "the next step is handed over: {result:?}"
        );
    }

    #[tokio::test]
    async fn update_password_sent_again_never_completes_the_login_a_second_time() {
        let realm = create_test_realm_with_name("test-realm");
        let user = create_test_user_with_email(&realm, "user@example.com");
        let builder =
            builder_after_a_password_update(&realm, &user, true).with_user_access_revoked(0);

        let result = send_password_update_again(builder, user).await;

        assert!(
            matches!(
                &result,
                Ok(UpdatePasswordOutput {
                    progress: LoginProgress::Completed { login_url, sso_session: None },
                    already_updated: true,
                }) if login_url.contains("error=login_required")
            ),
            "a login with nothing left but its completion goes back to the application: {result:?}"
        );
    }

    #[tokio::test]
    async fn update_password_sent_again_with_another_value_is_refused_and_revokes_nothing() {
        let realm = create_test_realm_with_name("test-realm");
        let mut user = create_test_user_with_email(&realm, "user@example.com");
        user.required_actions = vec![RequiredAction::ConfigureOtp];
        let builder =
            builder_after_a_password_update(&realm, &user, false).with_user_access_revoked(0);

        let result = send_password_update_again(builder, user).await;

        assert!(
            matches!(result, Err(CoreError::PasswordAlreadySetInThisLogin)),
            "a different value must not be reported as updated: {result:?}"
        );
    }

    fn builder_owing_a_password_update(realm: &Realm, user: &User) -> TridentTestBuilder {
        let mut builder = TridentTestBuilder::new().with_realm_and_user(realm, user);
        let user_id = user.id;
        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_get_credentials_by_user_id()
            .returning(move |_| {
                let mut temporary = password_credential(user_id);
                temporary.temporary = true;
                Box::pin(async move { Ok(vec![temporary]) })
            });
        Arc::get_mut(&mut builder.user_role_repo)
            .unwrap()
            .expect_get_user_roles()
            .returning(|_| Box::pin(async { Ok(Vec::new()) }));
        Arc::get_mut(&mut builder.realm_repo)
            .unwrap()
            .expect_get_realm_settings()
            .returning(|_| Box::pin(async { Ok(None) }));
        Arc::get_mut(&mut builder.password_policy_repo)
            .unwrap()
            .expect_find_by_realm_id()
            .returning(|_| Box::pin(async { Ok(None) }));
        Arc::get_mut(&mut builder.hasher_repo)
            .unwrap()
            .expect_hash_password()
            .returning(|_| {
                Box::pin(async {
                    Ok(HashResult::new(
                        "$argon2id$v=19$m=7168,t=5,p=1$new".to_string(),
                        "salt".to_string(),
                        5,
                        "argon2id".to_string(),
                    ))
                })
            });
        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_delete_password_credential()
            .never();
        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_create_credential()
            .never();
        builder
    }

    #[tokio::test]
    async fn update_password_settles_the_credential_after_the_access_is_revoked() {
        let realm = create_test_realm_with_name("test-realm");
        let user = create_test_user_with_email(&realm, "user@example.com");
        let mut builder =
            builder_owing_a_password_update(&realm, &user).with_user_access_revoked(1);
        let mut writes = mockall::Sequence::new();
        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_set_password_credential()
            .once()
            .in_sequence(&mut writes)
            .withf(|_, hash, temporary| hash.hash.ends_with("$new") && *temporary)
            .returning(|_, _, _| Box::pin(async { Ok(()) }));
        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_update_password_credential()
            .once()
            .in_sequence(&mut writes)
            .withf(|_, expected, hash, temporary| {
                expected.ends_with("$new") && hash.hash == expected && !*temporary
            })
            .returning(|_, _, _, _| Box::pin(async { Ok(()) }));
        Arc::get_mut(&mut builder.user_required_action_repo)
            .unwrap()
            .expect_remove_required_action()
            .times(1)
            .returning(|_, _| Box::pin(async { Err(RequiredActionError::NotFound) }));
        let user_id = user.id;
        Arc::get_mut(&mut builder.auth_session_repo)
            .unwrap()
            .expect_record_password_update()
            .times(1)
            .withf(move |code, recorded| {
                code.to_string() == TEST_SESSION_CODE && *recorded == user_id
            })
            .returning(|_, _| Box::pin(async { Ok(()) }));

        let result = builder
            .build()
            .update_password(
                Identity::User(user),
                UpdatePasswordInput {
                    realm_name: "test-realm".to_string(),
                    session_code: TEST_SESSION_CODE.to_string(),
                    webapp_base_url: "http://localhost:5555".to_string(),
                    second_factor_verified: true,
                    value: "Str0ng!P@ssword#2024".to_string(),
                },
            )
            .await;

        assert!(
            result.is_ok(),
            "a password update owed by a temporary credential, with no persisted action row, succeeds: {result:?}"
        );
    }

    #[tokio::test]
    async fn update_password_does_not_end_a_login_whose_otp_was_not_answered() {
        let realm = create_test_realm_with_name("test-realm");
        let mut user = create_test_user_with_email(&realm, "user@example.com");
        user.required_actions = vec![RequiredAction::UpdatePassword];
        let user_id = user.id;
        let mut builder = TridentTestBuilder::new()
            .with_realm_and_user(&realm, &user)
            .with_user_access_revoked(1);
        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_get_credentials_by_user_id()
            .returning(move |_| {
                let credentials = vec![password_credential(user_id), otp_credential(user_id)];
                Box::pin(async move { Ok(credentials) })
            });
        expect_mfa_policy_lookups(&mut builder);
        Arc::get_mut(&mut builder.password_policy_repo)
            .unwrap()
            .expect_find_by_realm_id()
            .returning(|_| Box::pin(async { Ok(None) }));
        Arc::get_mut(&mut builder.hasher_repo)
            .unwrap()
            .expect_hash_password()
            .returning(|_| {
                Box::pin(async {
                    Ok(HashResult::new(
                        "$argon2id$v=19$m=7168,t=5,p=1$new".to_string(),
                        "salt".to_string(),
                        5,
                        "argon2id".to_string(),
                    ))
                })
            });
        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_set_password_credential()
            .returning(|_, _, _| Box::pin(async { Ok(()) }));
        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_update_password_credential()
            .returning(|_, _, _, _| Box::pin(async { Ok(()) }));
        Arc::get_mut(&mut builder.user_required_action_repo)
            .unwrap()
            .expect_remove_required_action()
            .returning(|_, _| Box::pin(async { Ok(()) }));
        expect_no_authorization_code(&mut builder);

        let result = builder
            .build()
            .update_password(
                Identity::User(user),
                UpdatePasswordInput {
                    realm_name: "test-realm".to_string(),
                    session_code: TEST_SESSION_CODE.to_string(),
                    webapp_base_url: "http://localhost:5555".to_string(),
                    second_factor_verified: false,
                    value: "Str0ng!P@ssword#2024".to_string(),
                },
            )
            .await;

        assert!(
            matches!(result, Err(CoreError::Forbidden(_))),
            "an OTP user must answer the OTP before the login ends: {result:?}"
        );
    }

    #[tokio::test]
    async fn a_failed_credential_write_reports_the_error_and_touches_nothing_else() {
        let realm = create_test_realm_with_name("test-realm");
        let user = create_test_user_with_email(&realm, "user@example.com");
        let mut builder =
            builder_owing_a_password_update(&realm, &user).with_user_access_revoked(0);
        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_set_password_credential()
            .times(1)
            .returning(|_, _, _| Box::pin(async { Err(CredentialError::CreateCredentialError) }));
        Arc::get_mut(&mut builder.user_required_action_repo)
            .unwrap()
            .expect_remove_required_action()
            .never();

        let result = builder
            .build()
            .update_password(
                Identity::User(user),
                UpdatePasswordInput {
                    realm_name: "test-realm".to_string(),
                    session_code: TEST_SESSION_CODE.to_string(),
                    webapp_base_url: "http://localhost:5555".to_string(),
                    second_factor_verified: true,
                    value: "Str0ng!P@ssword#2024".to_string(),
                },
            )
            .await;

        assert!(
            matches!(result, Err(CoreError::CreateCredentialError)),
            "the repository failure must surface, not be swallowed: {result:?}"
        );
    }

    #[tokio::test]
    async fn verify_otp_refuses_an_enrolment_nobody_asked_for() {
        let realm = create_test_realm_with_name("test-realm");
        let user = create_test_user_with_email(&realm, "user@example.com");
        let mut builder = TridentTestBuilder::new().with_realm_and_user(&realm, &user);

        Arc::get_mut(&mut builder.user_required_action_repo)
            .unwrap()
            .expect_get_required_actions()
            .returning(|_| Box::pin(async { Ok(vec![RequiredAction::VerifyEmail]) }));
        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_get_credentials_by_user_id()
            .returning(|_| Box::pin(async { Ok(Vec::new()) }));
        Arc::get_mut(&mut builder.user_role_repo)
            .unwrap()
            .expect_get_user_roles()
            .returning(|_| Box::pin(async { Ok(Vec::new()) }));
        Arc::get_mut(&mut builder.realm_repo)
            .unwrap()
            .expect_get_realm_settings()
            .returning(|_| Box::pin(async { Ok(None) }));
        Arc::get_mut(&mut builder.otp_enrollment_repo)
            .unwrap()
            .expect_consume_enrollment()
            .never();

        let result = builder
            .build()
            .verify_otp(
                Identity::User(user),
                VerifyOtpInput {
                    realm_name: realm.name.clone(),
                    session_code: TEST_SESSION_CODE.to_string(),
                    webapp_base_url: "http://localhost:5555".to_string(),
                    second_factor_verified: true,
                    code: current_code_for(SERVER_SECRET),
                    label: None,
                },
            )
            .await;

        assert!(
            matches!(result, Err(CoreError::Forbidden(_))),
            "an OTP enrolment nobody asked for must be refused: {:?}",
            result.err()
        );
    }

    #[tokio::test]
    async fn update_password_revokes_all_user_tokens() {
        let realm = create_test_realm_with_name("test-realm");
        let mut user = create_test_user_with_email(&realm, "user@example.com");
        user.required_actions = vec![
            RequiredAction::UpdatePassword,
            RequiredAction::ConfigurePasskey,
        ];
        let user_id = user.id;

        let mut builder = TridentTestBuilder::new().with_realm_and_user(&realm, &user);

        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_get_credentials_by_user_id()
            .returning(|_| Box::pin(async { Ok(Vec::new()) }));
        Arc::get_mut(&mut builder.user_role_repo)
            .unwrap()
            .expect_get_user_roles()
            .returning(|_| Box::pin(async { Ok(Vec::new()) }));
        Arc::get_mut(&mut builder.realm_repo)
            .unwrap()
            .expect_get_realm_settings()
            .returning(|_| Box::pin(async { Ok(None) }));

        Arc::get_mut(&mut builder.password_policy_repo)
            .unwrap()
            .expect_find_by_realm_id()
            .returning(|_| Box::pin(async { Ok(None) }));

        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_get_password_credential()
            .returning(|_| Box::pin(async { Err(CredentialError::GetPasswordCredentialError) }));

        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_set_password_credential()
            .returning(|_, _, _| Box::pin(async { Ok(()) }));
        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_update_password_credential()
            .returning(|_, _, _, _| Box::pin(async { Ok(()) }));

        Arc::get_mut(&mut builder.hasher_repo)
            .unwrap()
            .expect_hash_password()
            .returning(|_| {
                Box::pin(async {
                    Ok(HashResult::new(
                        "new_hash".to_string(),
                        "salt".to_string(),
                        1,
                        "argon2".to_string(),
                    ))
                })
            });

        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_create_credential()
            .returning(move |_, _, _, _, _| {
                let cred = Credential {
                    id: Uuid::new_v4(),
                    salt: Some("salt".to_string()),
                    credential_type: CredentialType::Password,
                    user_id,
                    user_label: None,
                    secret_data: "new_hash".to_string(),
                    credential_data: CredentialData::new_hash(1, "argon2".to_string()),
                    temporary: false,
                    created_at: Utc::now(),
                    updated_at: Utc::now(),
                    webauthn_credential_id: None,
                };
                Box::pin(async move { Ok(cred) })
            });

        Arc::get_mut(&mut builder.user_required_action_repo)
            .unwrap()
            .expect_remove_required_action()
            .returning(|_, _| Box::pin(async { Ok(()) }));

        let service = builder.with_user_access_revoked(1).build();

        let result = service
            .update_password(
                Identity::User(user),
                UpdatePasswordInput {
                    realm_name: "test-realm".to_string(),
                    session_code: TEST_SESSION_CODE.to_string(),
                    webapp_base_url: "http://localhost:5555".to_string(),
                    second_factor_verified: true,
                    value: "Str0ng!P@ssword#2024".to_string(),
                },
            )
            .await;

        assert!(result.is_ok(), "update_password should succeed: {result:?}");
    }

    #[tokio::test]
    async fn update_password_succeeds_for_a_temporary_password_without_a_stored_required_action() {
        let realm = create_test_realm_with_name("test-realm");
        let user = create_test_user_with_email(&realm, "user@example.com");
        let user_id = user.id;

        let mut builder = TridentTestBuilder::new().with_realm_and_user(&realm, &user);

        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_get_credentials_by_user_id()
            .returning(move |_| {
                let temporary = Credential {
                    id: Uuid::new_v4(),
                    salt: Some("salt".to_string()),
                    credential_type: CredentialType::Password,
                    user_id,
                    user_label: None,
                    secret_data: "temporary_hash".to_string(),
                    credential_data: CredentialData::new_hash(1, "argon2".to_string()),
                    temporary: true,
                    created_at: Utc::now(),
                    updated_at: Utc::now(),
                    webauthn_credential_id: None,
                };
                Box::pin(async move { Ok(vec![temporary]) })
            });
        Arc::get_mut(&mut builder.user_role_repo)
            .unwrap()
            .expect_get_user_roles()
            .returning(|_| Box::pin(async { Ok(Vec::new()) }));
        Arc::get_mut(&mut builder.realm_repo)
            .unwrap()
            .expect_get_realm_settings()
            .returning(|_| Box::pin(async { Ok(None) }));

        Arc::get_mut(&mut builder.password_policy_repo)
            .unwrap()
            .expect_find_by_realm_id()
            .returning(|_| Box::pin(async { Ok(None) }));

        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_get_password_credential()
            .returning(|_| Box::pin(async { Err(CredentialError::GetPasswordCredentialError) }));

        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_set_password_credential()
            .returning(|_, _, _| Box::pin(async { Ok(()) }));
        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_update_password_credential()
            .returning(|_, _, _, _| Box::pin(async { Ok(()) }));

        Arc::get_mut(&mut builder.hasher_repo)
            .unwrap()
            .expect_hash_password()
            .returning(|_| {
                Box::pin(async {
                    Ok(HashResult::new(
                        "new_hash".to_string(),
                        "salt".to_string(),
                        1,
                        "argon2".to_string(),
                    ))
                })
            });

        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_create_credential()
            .returning(move |_, _, _, _, _| {
                let cred = Credential {
                    id: Uuid::new_v4(),
                    salt: Some("salt".to_string()),
                    credential_type: CredentialType::Password,
                    user_id,
                    user_label: None,
                    secret_data: "new_hash".to_string(),
                    credential_data: CredentialData::new_hash(1, "argon2".to_string()),
                    temporary: false,
                    created_at: Utc::now(),
                    updated_at: Utc::now(),
                    webauthn_credential_id: None,
                };
                Box::pin(async move { Ok(cred) })
            });

        Arc::get_mut(&mut builder.user_required_action_repo)
            .unwrap()
            .expect_remove_required_action()
            .returning(|_, _| Box::pin(async { Err(RequiredActionError::NotFound) }));

        let service = builder.with_user_access_revoked(1).build();

        let result = service
            .update_password(
                Identity::User(user),
                UpdatePasswordInput {
                    realm_name: "test-realm".to_string(),
                    session_code: TEST_SESSION_CODE.to_string(),
                    webapp_base_url: "http://localhost:5555".to_string(),
                    second_factor_verified: true,
                    value: "Str0ng!P@ssword#2024".to_string(),
                },
            )
            .await;

        assert!(result.is_ok(), "update_password should succeed: {result:?}");
    }

    #[tokio::test]
    async fn update_password_refuses_a_realm_name_the_subject_does_not_belong_to() {
        let realm = create_test_realm_with_name("test-realm");
        let neighbour = create_test_realm_with_name("neighbour-realm");
        let user = create_test_user_with_email(&realm, "user@example.com");

        let mut builder = TridentTestBuilder::new();

        let resolved = neighbour.clone();
        Arc::get_mut(&mut builder.realm_repo)
            .unwrap()
            .expect_get_by_name()
            .withf(|name| name == "neighbour-realm")
            .returning(move |_| {
                let realm = resolved.clone();
                Box::pin(async move { Ok(Some(realm)) })
            });

        let owner = user.clone();
        Arc::get_mut(&mut builder.user_repo)
            .unwrap()
            .expect_get_by_id()
            .returning(move |_| {
                let user = owner.clone();
                Box::pin(async move { Ok(Unscoped::new(user)) })
            });

        Arc::get_mut(&mut builder.password_policy_repo)
            .unwrap()
            .expect_find_by_realm_id()
            .never()
            .returning(|_| Box::pin(async { Ok(None) }));

        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_create_credential()
            .never()
            .returning(|_, _, _, _, _| {
                Box::pin(async { Err(CredentialError::CreateCredentialError) })
            });

        let service = builder.with_user_access_revoked(0).build();

        let result = service
            .update_password(
                Identity::User(user),
                UpdatePasswordInput {
                    realm_name: "neighbour-realm".to_string(),
                    session_code: TEST_SESSION_CODE.to_string(),
                    webapp_base_url: "http://localhost:5555".to_string(),
                    second_factor_verified: true,
                    value: "Str0ng!P@ssword#2024".to_string(),
                },
            )
            .await;

        assert!(
            matches!(result, Err(CoreError::NotFound)),
            "the realm name on the input must be read and refused when the subject belongs to              another realm, and the matching realm name is accepted by              update_password_revokes_all_user_tokens: {result:?}"
        );
    }

    #[tokio::test]
    async fn complete_password_reset_valid_token_succeeds() {
        let mut builder = TridentTestBuilder::new();
        let realm = create_test_realm_with_name("test-realm");
        let token_id = Uuid::new_v4();

        let prt = PasswordResetToken {
            id: Uuid::new_v4(),
            user_id: Uuid::new_v4(),
            realm_id: realm.id.into(),
            token_id,
            token_hash: "hashed_token".to_string(),
            created_at: Utc::now(),
            expires_at: Utc::now() + Duration::minutes(30),
            auth_session_code: None,
        };
        let prt_user_id = prt.user_id;

        let resolved = realm.clone();
        Arc::get_mut(&mut builder.realm_repo)
            .unwrap()
            .expect_get_by_id()
            .returning(move |_| {
                let r = resolved.clone();
                Box::pin(async move { Ok(Some(r)) })
            });

        let prt_clone = prt.clone();
        Arc::get_mut(&mut builder.prt_repo)
            .unwrap()
            .expect_get_by_token_id()
            .returning(move |_| {
                let t = prt_clone.clone();
                Box::pin(async move { Ok(Some(t)) })
            });

        Arc::get_mut(&mut builder.hasher_repo)
            .unwrap()
            .expect_verify_magic_token()
            .returning(|_, _| Box::pin(async { Ok(true) }));

        // Policy lookup: no stored policy → use CNIL defaults
        Arc::get_mut(&mut builder.password_policy_repo)
            .unwrap()
            .expect_find_by_realm_id()
            .returning(|_| Box::pin(async { Ok(None) }));

        let mut target_user = create_test_user_with_email(&realm, "reset@example.com");
        target_user.id = prt_user_id;
        // User lookup for lockout check and username/email context
        let lookup_user = target_user.clone();
        Arc::get_mut(&mut builder.user_repo)
            .unwrap()
            .expect_get_by_id()
            .returning(move |_| {
                let u = lookup_user.clone();
                Box::pin(async move { Ok(Unscoped::new(u)) })
            });

        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_delete_password_credential()
            .returning(|_| Box::pin(async { Ok(()) }));

        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_set_password_credential()
            .returning(|_, _, _| Box::pin(async { Ok(()) }));

        Arc::get_mut(&mut builder.hasher_repo)
            .unwrap()
            .expect_hash_password()
            .returning(|_| {
                Box::pin(async {
                    Ok(HashResult::new(
                        "new_hash".to_string(),
                        "salt".to_string(),
                        1,
                        "argon2".to_string(),
                    ))
                })
            });

        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_create_credential()
            .returning(move |_, _, _, _, _| {
                let cred = crate::domain::credential::entities::Credential {
                    id: Uuid::new_v4(),
                    salt: Some("salt".to_string()),
                    credential_type: CredentialType::Password,
                    user_id: prt_user_id,
                    user_label: None,
                    secret_data: "new_hash".to_string(),
                    credential_data: CredentialData::new_hash(1, "argon2".to_string()),
                    temporary: false,
                    created_at: Utc::now(),
                    updated_at: Utc::now(),
                    webauthn_credential_id: None,
                };
                Box::pin(async move { Ok(cred) })
            });

        Arc::get_mut(&mut builder.prt_repo)
            .unwrap()
            .expect_delete_all_by_user_id()
            .returning(|_| Box::pin(async { Ok(()) }));

        Arc::get_mut(&mut builder.user_required_action_repo)
            .unwrap()
            .expect_remove_required_action()
            .returning(|_, _| Box::pin(async { Ok(()) }));

        Arc::get_mut(&mut builder.security_event_repo)
            .unwrap()
            .expect_store_event()
            .returning(|_| Box::pin(async { Ok(()) }));

        Arc::get_mut(&mut builder.webhook_repo)
            .unwrap()
            .expect_notify()
            .returning(|_, _: WebhookPayload<()>| Box::pin(async { Ok(()) }));

        let service = builder.with_user_access_revoked(1).build();
        // Strong password satisfying CNIL defaults (≥12 chars, all classes, ≥80 bits entropy)
        let result = service
            .complete_password_reset(CompletePasswordResetInput {
                webapp_base_url: TEST_WEBAPP_URL.to_string(),
                browser_session: None,
                token_id,
                token: "raw_token".to_string(),
                new_password: "Str0ng!P@ssword#2024".to_string(),
            })
            .await;

        assert!(result.is_ok(), "expected Ok, got Err");
    }

    #[tokio::test]
    async fn complete_password_reset_expired_token_returns_error() {
        let mut builder = TridentTestBuilder::new();
        let realm = create_test_realm_with_name("test-realm");
        let token_id = Uuid::new_v4();

        let prt = PasswordResetToken {
            id: Uuid::new_v4(),
            user_id: Uuid::new_v4(),
            realm_id: realm.id.into(),
            token_id,
            token_hash: "hashed_token".to_string(),
            created_at: Utc::now() - Duration::hours(1),
            expires_at: Utc::now() - Duration::minutes(30), // expired
            auth_session_code: None,
        };

        let prt_clone = prt.clone();
        Arc::get_mut(&mut builder.prt_repo)
            .unwrap()
            .expect_get_by_token_id()
            .returning(move |_| {
                let t = prt_clone.clone();
                Box::pin(async move { Ok(Some(t)) })
            });

        Arc::get_mut(&mut builder.prt_repo)
            .unwrap()
            .expect_delete_by_token_id()
            .returning(|_| Box::pin(async { Ok(()) }));

        let service = builder.build();
        let result = service
            .complete_password_reset(CompletePasswordResetInput {
                webapp_base_url: TEST_WEBAPP_URL.to_string(),
                browser_session: None,
                token_id,
                token: "raw_token".to_string(),
                new_password: "newpassword123".to_string(),
            })
            .await;

        assert!(matches!(result, Err(CoreError::ExpiredToken)));
    }

    #[tokio::test]
    async fn complete_password_reset_invalid_token_returns_error() {
        let mut builder = TridentTestBuilder::new();
        let realm = create_test_realm_with_name("test-realm");
        let token_id = Uuid::new_v4();

        let prt = PasswordResetToken {
            id: Uuid::new_v4(),
            user_id: Uuid::new_v4(),
            realm_id: realm.id.into(),
            token_id,
            token_hash: "hashed_token".to_string(),
            created_at: Utc::now(),
            expires_at: Utc::now() + Duration::minutes(30),
            auth_session_code: None,
        };

        let prt_clone = prt.clone();
        Arc::get_mut(&mut builder.prt_repo)
            .unwrap()
            .expect_get_by_token_id()
            .returning(move |_| {
                let t = prt_clone.clone();
                Box::pin(async move { Ok(Some(t)) })
            });

        // Token verification fails
        Arc::get_mut(&mut builder.hasher_repo)
            .unwrap()
            .expect_verify_magic_token()
            .returning(|_, _| Box::pin(async { Ok(false) }));

        Arc::get_mut(&mut builder.prt_repo)
            .unwrap()
            .expect_delete_by_token_id()
            .returning(|_| Box::pin(async { Ok(()) }));

        let service = builder.build();
        let result = service
            .complete_password_reset(CompletePasswordResetInput {
                webapp_base_url: TEST_WEBAPP_URL.to_string(),
                browser_session: None,
                token_id,
                token: "wrong_token".to_string(),
                new_password: "newpassword123".to_string(),
            })
            .await;

        assert!(matches!(result, Err(CoreError::InvalidToken)));
    }

    #[tokio::test]
    async fn complete_password_reset_refuses_a_token_whose_mail_is_still_queued() {
        let mut builder = TridentTestBuilder::new();
        let realm = create_test_realm_with_name("test-realm");
        let token_id = Uuid::new_v4();
        let prt = PasswordResetToken {
            id: Uuid::new_v4(),
            user_id: Uuid::new_v4(),
            realm_id: realm.id.into(),
            token_id,
            token_hash: pending_token_hash(token_id),
            created_at: Utc::now(),
            expires_at: Utc::now() + Duration::minutes(30),
            auth_session_code: None,
        };
        Arc::get_mut(&mut builder.prt_repo)
            .unwrap()
            .expect_get_by_token_id()
            .returning(move |_| {
                let token = prt.clone();
                Box::pin(async move { Ok(Some(token)) })
            });

        let result = builder
            .build()
            .complete_password_reset(CompletePasswordResetInput {
                webapp_base_url: TEST_WEBAPP_URL.to_string(),
                browser_session: None,
                token_id,
                token: "any_token".to_string(),
                new_password: "newpassword123".to_string(),
            })
            .await;

        assert!(matches!(result, Err(CoreError::InvalidToken)));
    }

    #[tokio::test]
    async fn complete_password_reset_not_found_token_returns_error() {
        let mut builder = TridentTestBuilder::new();
        let token_id = Uuid::new_v4();

        Arc::get_mut(&mut builder.prt_repo)
            .unwrap()
            .expect_get_by_token_id()
            .returning(|_| Box::pin(async { Ok(None) }));

        let service = builder.build();
        let result = service
            .complete_password_reset(CompletePasswordResetInput {
                webapp_base_url: TEST_WEBAPP_URL.to_string(),
                browser_session: None,
                token_id,
                token: "raw_token".to_string(),
                new_password: "newpassword123".to_string(),
            })
            .await;

        assert!(matches!(result, Err(CoreError::NotFound)));
    }

    // ── OTP enrolment (FK-003) ──────────────────────────────────────────

    /// 20 raw bytes encoded as base32/RFC4648 without padding — the only shape
    /// `TotpSecret::to_bytes` accepts.
    const TEST_SESSION_CODE: &str = "0192a6f0-0000-7000-8000-000000000001";

    const SERVER_SECRET: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    /// A second, different well-formed secret, standing in for one an attacker
    /// picked themselves instead of using the one the server issued.
    const ATTACKER_SECRET: &str = "BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB";

    fn current_code_for(secret_b32: &str) -> String {
        let bytes = TotpSecret::from_base32(secret_b32)
            .to_bytes()
            .expect("test secret must decode to 20 bytes");

        let counter = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time before UNIX_EPOCH")
            .as_secs()
            / 30;

        let code = generate_totp_code(&bytes, counter, 6).expect("code generation must succeed");
        format!("{code:06}")
    }

    fn enrollment_for(user_id: Uuid, secret: &str, expires_at: DateTime<Utc>) -> OtpEnrollment {
        OtpEnrollment {
            id: Uuid::new_v4(),
            user_id,
            secret: secret.to_string(),
            expires_at,
            created_at: Utc::now(),
        }
    }

    fn otp_credential(user_id: Uuid) -> Credential {
        Credential {
            id: Uuid::new_v4(),
            salt: None,
            credential_type: CredentialType::Otp,
            user_id,
            user_label: Some("victim phone".to_string()),
            secret_data: SERVER_SECRET.to_string(),
            credential_data: CredentialData::new_hash(1, "argon2".to_string()),
            temporary: false,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            webauthn_credential_id: None,
        }
    }

    fn created_otp_credential(user_id: Uuid, secret_data: String) -> Credential {
        Credential {
            id: Uuid::new_v4(),
            salt: None,
            credential_type: CredentialType::Otp,
            user_id,
            user_label: None,
            secret_data,
            credential_data: CredentialData::new_hash(1, "argon2".to_string()),
            temporary: false,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            webauthn_credential_id: None,
        }
    }

    #[tokio::test]
    async fn setup_otp_persists_candidate_secret_server_side() {
        let mut builder = TridentTestBuilder::new();
        let realm = create_test_realm_with_name("test-realm");
        let user = create_test_user_with_email(&realm, "user@example.com");

        let fresh_user = user.clone();
        Arc::get_mut(&mut builder.user_repo)
            .unwrap()
            .expect_get_by_id()
            .returning(move |_| {
                let u = fresh_user.clone();
                Box::pin(async move { Ok(Unscoped::new(u)) })
            });

        let recorded: CapturedEnrollment = Arc::new(Mutex::new(None));
        let sink = Arc::clone(&recorded);

        Arc::get_mut(&mut builder.otp_enrollment_repo)
            .unwrap()
            .expect_start_enrollment()
            .times(1)
            .returning(move |user_id, secret, expires_at| {
                *sink.lock().expect("mutex poisoned") = Some((user_id, secret.clone(), expires_at));
                Box::pin(async move {
                    Ok(OtpEnrollment {
                        id: Uuid::new_v4(),
                        user_id,
                        secret,
                        expires_at,
                        created_at: Utc::now(),
                    })
                })
            });

        let service = builder.build();
        let before = Utc::now();
        let result = service
            .setup_otp(
                Identity::User(user.clone()),
                SetupOtpInput {
                    issuer: "https://idp.example".to_string(),
                },
            )
            .await
            .expect("setup_otp must succeed");

        let (persisted_user, persisted_secret, expires_at) = recorded
            .lock()
            .expect("mutex poisoned")
            .clone()
            .expect("setup_otp must persist the candidate secret server-side");

        assert_eq!(persisted_user, user.id);
        assert_eq!(
            persisted_secret, result.secret,
            "the persisted candidate must be the very secret handed to the user"
        );
        assert!(
            expires_at > before + Duration::minutes(OTP_ENROLLMENT_TTL_MINUTES - 1)
                && expires_at < before + Duration::minutes(OTP_ENROLLMENT_TTL_MINUTES + 1),
            "enrolment must expire after the configured TTL, got {expires_at}"
        );
    }

    #[tokio::test]
    async fn verify_otp_rejects_code_computed_from_caller_chosen_secret() {
        let realm = create_test_realm_with_name("test-realm");
        let user = create_test_user_with_email(&realm, "user@example.com");
        let mut builder = TridentTestBuilder::new().with_realm_and_user(&realm, &user);

        Arc::get_mut(&mut builder.user_required_action_repo)
            .unwrap()
            .expect_get_required_actions()
            .returning(|_| Box::pin(async { Ok(vec![RequiredAction::ConfigureOtp]) }));

        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_get_credentials_by_user_id()
            .returning(|_| Box::pin(async { Ok(Vec::new()) }));

        // The server did issue an enrolment — for a secret the caller does not use.
        let user_id = user.id;
        Arc::get_mut(&mut builder.otp_enrollment_repo)
            .unwrap()
            .expect_consume_enrollment()
            .returning(move |_, _| {
                let enrollment = enrollment_for(
                    user_id,
                    SERVER_SECRET,
                    Utc::now() + Duration::minutes(OTP_ENROLLMENT_TTL_MINUTES),
                );
                Box::pin(async move { Ok(Some(enrollment)) })
            });

        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_create_custom_credential()
            .never()
            .returning(move |uid, _, secret, _, _| {
                let cred = created_otp_credential(uid, secret);
                Box::pin(async move { Ok(cred) })
            });

        let service = builder.build();
        let result = service
            .verify_otp(
                Identity::User(user),
                VerifyOtpInput {
                    realm_name: realm.name.clone(),
                    session_code: TEST_SESSION_CODE.to_string(),
                    webapp_base_url: "http://localhost:5555".to_string(),
                    second_factor_verified: true,
                    code: current_code_for(ATTACKER_SECRET),
                    label: Some("attacker device".to_string()),
                },
            )
            .await;

        assert!(
            result.is_err(),
            "a code valid only against a caller-chosen secret must not enrol anything"
        );
    }

    #[tokio::test]
    async fn verify_otp_without_pending_enrollment_is_rejected() {
        let realm = create_test_realm_with_name("test-realm");
        let user = create_test_user_with_email(&realm, "user@example.com");
        let mut builder = TridentTestBuilder::new().with_realm_and_user(&realm, &user);

        Arc::get_mut(&mut builder.user_required_action_repo)
            .unwrap()
            .expect_get_required_actions()
            .returning(|_| Box::pin(async { Ok(vec![RequiredAction::ConfigureOtp]) }));

        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_get_credentials_by_user_id()
            .returning(|_| Box::pin(async { Ok(Vec::new()) }));

        Arc::get_mut(&mut builder.otp_enrollment_repo)
            .unwrap()
            .expect_consume_enrollment()
            .returning(|_, _| Box::pin(async { Ok(None) }));

        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_create_custom_credential()
            .never()
            .returning(move |uid, _, secret, _, _| {
                let cred = created_otp_credential(uid, secret);
                Box::pin(async move { Ok(cred) })
            });

        let service = builder.build();
        let result = service
            .verify_otp(
                Identity::User(user),
                VerifyOtpInput {
                    realm_name: realm.name.clone(),
                    session_code: TEST_SESSION_CODE.to_string(),
                    webapp_base_url: "http://localhost:5555".to_string(),
                    second_factor_verified: true,
                    code: current_code_for(SERVER_SECRET),
                    label: None,
                },
            )
            .await;

        assert!(
            result.is_err(),
            "verify_otp must refuse when setup_otp never ran"
        );
    }

    #[tokio::test]
    async fn a_wrong_otp_code_is_refused_even_when_the_lockout_counter_cannot_be_written() {
        let realm = create_test_realm_with_name("test-realm");
        let user = create_test_user_with_email(&realm, "user@example.com");
        let session_code = Uuid::new_v4();
        let mut builder = TridentTestBuilder::new();

        let resolved = realm.clone();
        Arc::get_mut(&mut builder.realm_repo)
            .unwrap()
            .expect_get_by_id()
            .returning(move |_| {
                let realm = resolved.clone();
                Box::pin(async move { Ok(Some(realm)) })
            });
        Arc::get_mut(&mut builder.realm_repo)
            .unwrap()
            .expect_get_realm_settings()
            .returning(|_| Box::pin(async { Err(CoreError::InternalServerError) }));

        let session = auth_session_without_state(&realm, session_code);
        Arc::get_mut(&mut builder.auth_session_repo)
            .unwrap()
            .expect_get_by_session_code()
            .returning(move |_| {
                let session = session.clone();
                Box::pin(async move { Ok(Unscoped::new(session)) })
            });

        let credential = otp_credential(user.id);
        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_get_credentials_by_user_id()
            .returning(move |_| {
                let credential = credential.clone();
                Box::pin(async move { Ok(vec![credential]) })
            });

        let stored = user.clone();
        Arc::get_mut(&mut builder.user_repo)
            .unwrap()
            .expect_get_by_id()
            .returning(move |_| {
                let stored = stored.clone();
                Box::pin(async move { Ok(Unscoped::new(stored)) })
            });
        Arc::get_mut(&mut builder.user_repo)
            .unwrap()
            .expect_increment_failed_login_attempts()
            .returning(|_, _, _| Box::pin(async { Err(CoreError::InternalServerError) }));

        let service = builder.build();
        let result = service
            .challenge_otp(
                Identity::User(user),
                ChallengeOtpInput {
                    webapp_base_url: TEST_WEBAPP_URL.to_string(),
                    session_code: session_code.to_string(),
                    code: "000000".to_string(),
                },
            )
            .await;

        assert!(
            matches!(result.err(), Some(CoreError::TotpVerificationFailed(_))),
            "a wrong code must be reported as such, not as a storage failure"
        );
    }

    #[tokio::test]
    async fn the_right_otp_code_is_refused_once_the_store_holds_a_lock_the_caller_has_not_seen() {
        let realm = create_test_realm_with_name("test-realm");
        let user = create_test_user_with_email(&realm, "user@example.com");
        let session_code = Uuid::new_v4();
        let mut builder = TridentTestBuilder::new();

        let resolved = realm.clone();
        Arc::get_mut(&mut builder.realm_repo)
            .unwrap()
            .expect_get_by_id()
            .returning(move |_| {
                let realm = resolved.clone();
                Box::pin(async move { Ok(Some(realm)) })
            });

        let session = auth_session_without_state(&realm, session_code);
        Arc::get_mut(&mut builder.auth_session_repo)
            .unwrap()
            .expect_get_by_session_code()
            .returning(move |_| {
                let session = session.clone();
                Box::pin(async move { Ok(Unscoped::new(session)) })
            });

        let credential = otp_credential(user.id);
        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_get_credentials_by_user_id()
            .returning(move |_| {
                let credential = credential.clone();
                Box::pin(async move { Ok(vec![credential]) })
            });

        let mut locked = user.clone();
        locked.locked_until = Some(Utc::now() + Duration::minutes(15));
        Arc::get_mut(&mut builder.user_repo)
            .unwrap()
            .expect_get_by_id()
            .times(1)
            .returning(move |_| {
                let locked = locked.clone();
                Box::pin(async move { Ok(Unscoped::new(locked)) })
            });
        Arc::get_mut(&mut builder.user_repo)
            .unwrap()
            .expect_increment_failed_login_attempts()
            .never();

        assert!(
            !user.is_locked(Utc::now()),
            "the caller's copy of the user predates the lock"
        );

        let result = builder
            .build()
            .challenge_otp(
                Identity::User(user),
                ChallengeOtpInput {
                    webapp_base_url: TEST_WEBAPP_URL.to_string(),
                    session_code: session_code.to_string(),
                    code: current_code_for(SERVER_SECRET),
                },
            )
            .await;

        assert!(
            matches!(result.err(), Some(CoreError::AccountLocked)),
            "the lock in the store decides, not the copy the caller carries"
        );
    }

    #[tokio::test]
    async fn verify_otp_rejects_expired_enrollment() {
        let realm = create_test_realm_with_name("test-realm");
        let user = create_test_user_with_email(&realm, "user@example.com");
        let mut builder = TridentTestBuilder::new().with_realm_and_user(&realm, &user);

        Arc::get_mut(&mut builder.user_required_action_repo)
            .unwrap()
            .expect_get_required_actions()
            .returning(|_| Box::pin(async { Ok(vec![RequiredAction::ConfigureOtp]) }));

        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_get_credentials_by_user_id()
            .returning(|_| Box::pin(async { Ok(Vec::new()) }));

        // Stands in for the adapter: only hands back the enrolment while the
        // `now` the service passes is still before `expires_at`.
        let user_id = user.id;
        let expires_at = Utc::now() - Duration::minutes(1);
        Arc::get_mut(&mut builder.otp_enrollment_repo)
            .unwrap()
            .expect_consume_enrollment()
            .returning(move |_, now| {
                let enrollment = enrollment_for(user_id, SERVER_SECRET, expires_at);
                Box::pin(async move {
                    Ok(if enrollment.expires_at > now {
                        Some(enrollment)
                    } else {
                        None
                    })
                })
            });

        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_create_custom_credential()
            .never()
            .returning(move |uid, _, secret, _, _| {
                let cred = created_otp_credential(uid, secret);
                Box::pin(async move { Ok(cred) })
            });

        let service = builder.build();
        let result = service
            .verify_otp(
                Identity::User(user),
                VerifyOtpInput {
                    realm_name: realm.name.clone(),
                    session_code: TEST_SESSION_CODE.to_string(),
                    webapp_base_url: "http://localhost:5555".to_string(),
                    second_factor_verified: true,
                    code: current_code_for(SERVER_SECRET),
                    label: None,
                },
            )
            .await;

        assert!(
            result.is_err(),
            "an enrolment past its TTL must not be usable"
        );
    }

    #[tokio::test]
    async fn verify_otp_rejects_second_use_of_same_enrollment() {
        let realm = create_test_realm_with_name("test-realm");
        let mut user = create_test_user_with_email(&realm, "user@example.com");
        user.required_actions = vec![RequiredAction::ConfigurePasskey];
        let mut builder = TridentTestBuilder::new().with_realm_and_user(&realm, &user);
        expect_mfa_policy_lookups(&mut builder);

        Arc::get_mut(&mut builder.user_required_action_repo)
            .unwrap()
            .expect_get_required_actions()
            .returning(|_| Box::pin(async { Ok(vec![RequiredAction::ConfigureOtp]) }));

        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_get_credentials_by_user_id()
            .returning(|_| Box::pin(async { Ok(Vec::new()) }));

        // Stands in for the adapter's compare-and-swap: claimable exactly once.
        let user_id = user.id;
        let claimed = Arc::new(Mutex::new(false));
        Arc::get_mut(&mut builder.otp_enrollment_repo)
            .unwrap()
            .expect_consume_enrollment()
            .returning(move |_, _| {
                let already_claimed = {
                    let mut guard = claimed.lock().expect("mutex poisoned");
                    let seen = *guard;
                    *guard = true;
                    seen
                };
                let enrollment = enrollment_for(
                    user_id,
                    SERVER_SECRET,
                    Utc::now() + Duration::minutes(OTP_ENROLLMENT_TTL_MINUTES),
                );
                Box::pin(async move {
                    Ok(if already_claimed {
                        None
                    } else {
                        Some(enrollment)
                    })
                })
            });

        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_create_custom_credential()
            .times(1)
            .returning(move |uid, _, secret, _, _| {
                let cred = created_otp_credential(uid, secret);
                Box::pin(async move { Ok(cred) })
            });

        Arc::get_mut(&mut builder.user_required_action_repo)
            .unwrap()
            .expect_remove_required_action()
            .returning(|_, _| Box::pin(async { Ok(()) }));

        let service = builder.build();
        let first = service
            .verify_otp(
                Identity::User(user.clone()),
                VerifyOtpInput {
                    realm_name: realm.name.clone(),
                    session_code: TEST_SESSION_CODE.to_string(),
                    webapp_base_url: "http://localhost:5555".to_string(),
                    second_factor_verified: true,
                    code: current_code_for(SERVER_SECRET),
                    label: None,
                },
            )
            .await;
        assert!(first.is_ok(), "the first enrolment must succeed");

        let second = service
            .verify_otp(
                Identity::User(user),
                VerifyOtpInput {
                    realm_name: realm.name.clone(),
                    session_code: TEST_SESSION_CODE.to_string(),
                    webapp_base_url: "http://localhost:5555".to_string(),
                    second_factor_verified: true,
                    code: current_code_for(SERVER_SECRET),
                    label: None,
                },
            )
            .await;

        assert!(
            second.is_err(),
            "an enrolment already claimed must not be replayable"
        );
    }

    #[tokio::test]
    async fn verify_otp_rejects_reenrollment_without_configure_otp_and_keeps_existing_credential() {
        let realm = create_test_realm_with_name("test-realm");
        let user = create_test_user_with_email(&realm, "victim@example.com");
        let mut builder = TridentTestBuilder::new().with_realm_and_user(&realm, &user);

        let victim_credential = otp_credential(user.id);
        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_get_credentials_by_user_id()
            .returning(move |_| {
                let cred = victim_credential.clone();
                Box::pin(async move { Ok(vec![cred]) })
            });

        // The victim was never asked to (re)configure OTP.
        Arc::get_mut(&mut builder.user_required_action_repo)
            .unwrap()
            .expect_get_required_actions()
            .returning(|_| Box::pin(async { Ok(Vec::new()) }));

        // The victim's second factor must survive untouched…
        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_delete_by_id()
            .never()
            .returning(|_, _| Box::pin(async { Ok(()) }));

        // …and nothing of the attacker's must be written.
        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_create_custom_credential()
            .never()
            .returning(move |uid, _, secret, _, _| {
                let cred = created_otp_credential(uid, secret);
                Box::pin(async move { Ok(cred) })
            });

        // The rejection must happen before any pending enrolment is burnt.
        Arc::get_mut(&mut builder.otp_enrollment_repo)
            .unwrap()
            .expect_consume_enrollment()
            .never()
            .returning(|_, _| Box::pin(async { Ok(None) }));

        let service = builder.build();
        let result = service
            .verify_otp(
                Identity::User(user),
                VerifyOtpInput {
                    realm_name: realm.name.clone(),
                    session_code: TEST_SESSION_CODE.to_string(),
                    webapp_base_url: "http://localhost:5555".to_string(),
                    second_factor_verified: true,
                    code: current_code_for(SERVER_SECRET),
                    label: Some("attacker device".to_string()),
                },
            )
            .await;

        assert!(
            matches!(result, Err(CoreError::Forbidden(_))),
            "re-enrolment without a ConfigureOtp required action must be forbidden"
        );
    }

    #[tokio::test]
    async fn verify_otp_allows_reenrollment_when_configure_otp_is_required() {
        let realm = create_test_realm_with_name("test-realm");
        let mut user = create_test_user_with_email(&realm, "user@example.com");
        user.required_actions = vec![RequiredAction::ConfigurePasskey];
        let mut builder = TridentTestBuilder::new().with_realm_and_user(&realm, &user);
        expect_mfa_policy_lookups(&mut builder);

        let stale_credential = otp_credential(user.id);
        let stale_credential_id = stale_credential.id;
        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_get_credentials_by_user_id()
            .returning(move |_| {
                let cred = stale_credential.clone();
                Box::pin(async move { Ok(vec![cred]) })
            });

        Arc::get_mut(&mut builder.user_required_action_repo)
            .unwrap()
            .expect_get_required_actions()
            .returning(|_| Box::pin(async { Ok(vec![RequiredAction::ConfigureOtp]) }));

        let user_id = user.id;
        Arc::get_mut(&mut builder.otp_enrollment_repo)
            .unwrap()
            .expect_consume_enrollment()
            .returning(move |_, _| {
                let enrollment = enrollment_for(
                    user_id,
                    SERVER_SECRET,
                    Utc::now() + Duration::minutes(OTP_ENROLLMENT_TTL_MINUTES),
                );
                Box::pin(async move { Ok(Some(enrollment)) })
            });

        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_delete_by_id()
            .times(1)
            .withf(move |_, id| *id == stale_credential_id)
            .returning(|_, _| Box::pin(async { Ok(()) }));

        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_create_custom_credential()
            .times(1)
            .withf(|_, _, secret, _, _| secret == SERVER_SECRET)
            .returning(move |uid, _, secret, _, _| {
                let cred = created_otp_credential(uid, secret);
                Box::pin(async move { Ok(cred) })
            });

        Arc::get_mut(&mut builder.user_required_action_repo)
            .unwrap()
            .expect_remove_required_action()
            .returning(|_, _| Box::pin(async { Ok(()) }));

        let service = builder.build();
        let result = service
            .verify_otp(
                Identity::User(user),
                VerifyOtpInput {
                    realm_name: realm.name.clone(),
                    session_code: TEST_SESSION_CODE.to_string(),
                    webapp_base_url: "http://localhost:5555".to_string(),
                    second_factor_verified: true,
                    code: current_code_for(SERVER_SECRET),
                    label: Some("new phone".to_string()),
                },
            )
            .await;

        let output = result.expect("a user carrying ConfigureOtp must be able to re-enrol");
        assert!(
            matches!(
                output.progress,
                LoginProgress::ActionsPending(ref actions)
                    if actions == &vec![RequiredAction::ConfigurePasskey]
            ),
            "the next required action must follow the OTP enrolment: {:?}",
            output.progress
        );
    }

    #[tokio::test]
    async fn verify_otp_completes_the_login_when_nothing_else_is_due() {
        let realm = create_test_realm_with_name("test-realm");
        let user = create_test_user_with_email(&realm, "user@example.com");
        let mut builder = TridentTestBuilder::new().with_realm_and_user(&realm, &user);
        expect_mfa_policy_lookups(&mut builder);

        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_get_credentials_by_user_id()
            .returning(|_| Box::pin(async { Ok(Vec::new()) }));
        Arc::get_mut(&mut builder.user_required_action_repo)
            .unwrap()
            .expect_get_required_actions()
            .returning(|_| Box::pin(async { Ok(vec![RequiredAction::ConfigureOtp]) }));
        Arc::get_mut(&mut builder.user_required_action_repo)
            .unwrap()
            .expect_remove_required_action()
            .returning(|_, _| Box::pin(async { Ok(()) }));

        let user_id = user.id;
        Arc::get_mut(&mut builder.otp_enrollment_repo)
            .unwrap()
            .expect_consume_enrollment()
            .returning(move |_, _| {
                let enrollment = enrollment_for(
                    user_id,
                    SERVER_SECRET,
                    Utc::now() + Duration::minutes(OTP_ENROLLMENT_TTL_MINUTES),
                );
                Box::pin(async move { Ok(Some(enrollment)) })
            });
        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_create_custom_credential()
            .times(1)
            .returning(move |uid, _, secret, _, _| {
                let cred = created_otp_credential(uid, secret);
                Box::pin(async move { Ok(cred) })
            });

        let session_code = Uuid::parse_str(TEST_SESSION_CODE).expect("static fixture");
        let session = auth_session_with_challenge_issued_at(&realm, session_code, None);
        let session_clone = session.clone();
        Arc::get_mut(&mut builder.auth_session_repo)
            .unwrap()
            .expect_get_by_session_code()
            .returning(move |_| {
                let s = session_clone.clone();
                Box::pin(async move { Ok(Unscoped::new(s)) })
            });
        expect_authorization_code(&mut builder, session);

        let output = builder
            .build()
            .verify_otp(
                Identity::User(user),
                VerifyOtpInput {
                    realm_name: realm.name.clone(),
                    session_code: TEST_SESSION_CODE.to_string(),
                    webapp_base_url: TEST_WEBAPP_URL.to_string(),
                    second_factor_verified: true,
                    code: current_code_for(SERVER_SECRET),
                    label: None,
                },
            )
            .await
            .expect("the enrolment must succeed");

        match output.progress {
            LoginProgress::Completed { login_url, .. } => assert!(
                login_url.contains("code="),
                "expected an authorization code in {login_url}"
            ),
            other => panic!("the login must end once nothing else is due: {other:?}"),
        }
    }

    fn expect_mfa_policy_lookups(builder: &mut TridentTestBuilder) {
        Arc::get_mut(&mut builder.user_role_repo)
            .unwrap()
            .expect_get_user_roles()
            .returning(|_| Box::pin(async { Ok(Vec::new()) }));
        Arc::get_mut(&mut builder.realm_repo)
            .unwrap()
            .expect_get_realm_settings()
            .returning(|_| Box::pin(async { Ok(None) }));
    }

    // ── Passkey enrolment (FK-003, WebAuthn side) ───────────────────────

    fn dummy_register_credential() -> RegisterPublicKeyCredential {
        serde_json::from_value(serde_json::json!({
            "id": "AAAA",
            "rawId": "AAAA",
            "response": {
                "attestationObject": "AAAA",
                "clientDataJSON": "AAAA",
            },
            "type": "public-key",
        }))
        .expect("static fixture must deserialize")
    }

    fn auth_session_with_challenge_issued_at(
        realm: &crate::domain::realm::entities::Realm,
        session_code: Uuid,
        issued_at: Option<DateTime<Utc>>,
    ) -> AuthSession {
        AuthSession {
            id: session_code,
            realm_id: realm.id,
            client_id: Uuid::new_v4(),
            protocol: AuthProtocol::OpenIdConnect,
            redirect_uri: "https://app.example/callback".to_string(),
            response_type: Some("code".to_string()),
            scope: Some("openid".to_string()),
            state: Some("state".to_string()),
            nonce: None,
            user_id: None,
            code: None,
            authenticated: false,
            created_at: Utc::now(),
            expires_at: Utc::now() + Duration::minutes(10),
            webauthn_challenge: None,
            webauthn_challenge_issued_at: issued_at,
            compass_flow_id: None,
            code_challenge: None,
            code_challenge_method: None,
            user_session_id: None,
            remember_me: false,
            reauth_session_id: None,
            consent_token_hash: None,
            prompt_consent: false,
            issuer: None,
            resource: None,
            max_age: None,
            acr_values: None,
            acr_essential: false,
            verified_factors: Vec::new(),
            password_updated_by: None,
        }
    }

    fn auth_session_without_state(
        realm: &crate::domain::realm::entities::Realm,
        session_code: Uuid,
    ) -> AuthSession {
        AuthSession {
            state: None,
            ..auth_session_with_challenge_issued_at(realm, session_code, None)
        }
    }

    fn webauthn_create_input(session_code: Uuid) -> WebAuthnValidatePublicKeyInput {
        WebAuthnValidatePublicKeyInput {
            rp_info: WebAuthnRpInfo {
                rp_id: "localhost".to_string(),
                allowed_origin: "http://localhost:5555".to_string(),
            },
            session_code: session_code.to_string(),
            webapp_base_url: "http://localhost:5555".to_string(),
            second_factor_verified: true,
            credential: dummy_register_credential(),
        }
    }

    #[tokio::test]
    async fn webauthn_public_key_create_rejects_when_configure_passkey_not_required() {
        let mut builder = TridentTestBuilder::new();
        let realm = create_test_realm_with_name("test-realm");
        let user = create_test_user_with_email(&realm, "victim@example.com");

        let fresh_user = user.clone();
        Arc::get_mut(&mut builder.user_repo)
            .unwrap()
            .expect_get_by_id()
            .returning(move |_| {
                let u = fresh_user.clone();
                Box::pin(async move { Ok(Unscoped::new(u)) })
            });

        Arc::get_mut(&mut builder.user_required_action_repo)
            .unwrap()
            .expect_get_required_actions()
            .returning(|_| Box::pin(async { Ok(Vec::new()) }));

        Arc::get_mut(&mut builder.auth_session_repo)
            .unwrap()
            .expect_get_by_session_code()
            .never()
            .returning(|_| Box::pin(async { Err(AuthenticationError::NotFound) }));

        let service = builder.build();
        let result = service
            .webauthn_public_key_create(Identity::User(user), webauthn_create_input(Uuid::new_v4()))
            .await;

        assert!(
            matches!(result, Err(CoreError::Forbidden(_))),
            "enrolling a passkey requires a pending ConfigurePasskey required action"
        );
    }

    #[tokio::test]
    async fn webauthn_public_key_create_rejects_stale_challenge() {
        let mut builder = TridentTestBuilder::new();
        let realm = create_test_realm_with_name("test-realm");
        let user = create_test_user_with_email(&realm, "user@example.com");
        let session_code = Uuid::new_v4();

        let fresh_user = user.clone();
        Arc::get_mut(&mut builder.user_repo)
            .unwrap()
            .expect_get_by_id()
            .returning(move |_| {
                let u = fresh_user.clone();
                Box::pin(async move { Ok(Unscoped::new(u)) })
            });

        Arc::get_mut(&mut builder.user_required_action_repo)
            .unwrap()
            .expect_get_required_actions()
            .returning(|_| Box::pin(async { Ok(vec![RequiredAction::ConfigurePasskey]) }));

        let owning_realm = realm.clone();
        Arc::get_mut(&mut builder.realm_repo)
            .unwrap()
            .expect_get_by_id()
            .returning(move |_| {
                let realm = owning_realm.clone();
                Box::pin(async move { Ok(Some(realm)) })
            });

        let stale = auth_session_with_challenge_issued_at(
            &realm,
            session_code,
            Some(Utc::now() - Duration::minutes(WEBAUTHN_CHALLENGE_TTL_MINUTES + 5)),
        );
        Arc::get_mut(&mut builder.auth_session_repo)
            .unwrap()
            .expect_get_by_session_code()
            .returning(move |_| {
                let session = stale.clone();
                Box::pin(async move { Ok(Unscoped::new(session)) })
            });

        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_create_webauthn_credential()
            .never()
            .returning(|_, _| Box::pin(async { Err(CredentialError::CreateCredentialError) }));

        let service = builder.build();
        let result = service
            .webauthn_public_key_create(Identity::User(user), webauthn_create_input(session_code))
            .await;

        assert!(
            matches!(result, Err(CoreError::WebAuthnChallengeFailed)),
            "a challenge older than its TTL must be refused"
        );
    }

    fn password_credential(user_id: Uuid) -> Credential {
        Credential {
            id: Uuid::new_v4(),
            salt: Some("salt".to_string()),
            credential_type: CredentialType::Password,
            user_id,
            user_label: None,
            secret_data: "new_hash".to_string(),
            credential_data: CredentialData::new_hash(1, "argon2".to_string()),
            temporary: false,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            webauthn_credential_id: None,
        }
    }

    fn magic_link_for(user_id: Uuid, realm_id: Uuid, session_code: Uuid) -> MagicLink {
        MagicLink {
            id: Uuid::new_v4(),
            user_id,
            realm_id,
            magic_token_id: Uuid::new_v4(),
            magic_token_hash: "hashed".to_string(),
            created_at: Utc::now(),
            expires_at: Utc::now() + Duration::minutes(10),
            auth_session_code: Some(session_code),
        }
    }

    fn expect_pending_step_lookups(
        builder: &mut TridentTestBuilder,
        user: crate::domain::user::entities::User,
        credentials: Vec<Credential>,
        settings: RealmSetting,
    ) {
        Arc::get_mut(&mut builder.user_repo)
            .unwrap()
            .expect_get_by_id()
            .returning(move |_| {
                let u = user.clone();
                Box::pin(async move { Ok(Unscoped::new(u)) })
            });

        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_get_credentials_by_user_id()
            .returning(move |_| {
                let c = credentials.clone();
                Box::pin(async move { Ok(c) })
            });

        Arc::get_mut(&mut builder.user_role_repo)
            .unwrap()
            .expect_get_user_roles()
            .returning(|_| Box::pin(async { Ok(Vec::new()) }));

        Arc::get_mut(&mut builder.realm_repo)
            .unwrap()
            .expect_get_realm_settings()
            .returning(move |_| {
                let s = settings.clone();
                Box::pin(async move { Ok(Some(s)) })
            });
    }

    fn expect_no_authorization_code(builder: &mut TridentTestBuilder) {
        Arc::get_mut(&mut builder.auth_session_repo)
            .unwrap()
            .expect_complete_login()
            .never()
            .returning(|_, _, _, _| Box::pin(async { Err(AuthenticationError::NotFound) }));
        Arc::get_mut(&mut builder.sso_session)
            .unwrap()
            .expect_open_for_login()
            .never();
    }

    const TEST_SSO_COOKIE: &str = "sso-cookie-secret";
    const TEST_WEBAPP_URL: &str = "https://app.example.com";

    /// A login that ends must mint a code, open an SSO session, and bind the
    /// auth session to that very session.
    fn expect_authorization_code(builder: &mut TridentTestBuilder, session: AuthSession) {
        let sso_session_id = Uuid::new_v4();
        let auth_session_id = session.id;
        let client_id = session.client_id;

        Arc::get_mut(&mut builder.sso_session)
            .unwrap()
            .expect_open_for_login()
            .withf(move |_, _, client, _, _, _| *client == client_id)
            .times(1)
            .returning(move |_, _, _, _, _, _| {
                Box::pin(async move {
                    Ok(OpenedSsoSession {
                        session_id: sso_session_id,
                        cookie: TEST_SSO_COOKIE.to_string(),
                        max_age_secs: Some(3600),
                    })
                })
            });
        Arc::get_mut(&mut builder.auth_session_repo)
            .unwrap()
            .expect_complete_login()
            .withf(move |auth, _, _, sso| *auth == auth_session_id && *sso == sso_session_id)
            .times(1)
            .returning(|_, _, _, _| Box::pin(async { Ok(()) }));
    }

    struct MagicLinkFixture {
        builder: TridentTestBuilder,
        token_id: Uuid,
        session: AuthSession,
    }

    fn magic_link_fixture(
        realm: &crate::domain::realm::entities::Realm,
        user: &crate::domain::user::entities::User,
    ) -> MagicLinkFixture {
        let mut fixture = magic_link_fixture_storing(realm, user, |_| "hashed".to_string());
        Arc::get_mut(&mut fixture.builder.hasher_repo)
            .unwrap()
            .expect_verify_magic_token()
            .returning(|_, _| Box::pin(async { Ok(true) }));
        fixture
    }

    fn magic_link_fixture_storing(
        realm: &crate::domain::realm::entities::Realm,
        user: &crate::domain::user::entities::User,
        token_hash: impl Fn(Uuid) -> String,
    ) -> MagicLinkFixture {
        let mut builder = TridentTestBuilder::new();
        let session_code = Uuid::new_v4();
        let session = auth_session_with_challenge_issued_at(realm, session_code, None);

        let mut magic_link = magic_link_for(user.id, Uuid::from(realm.id), session_code);
        let token_id = magic_link.magic_token_id;
        magic_link.magic_token_hash = token_hash(token_id);

        let resolved = realm.clone();
        Arc::get_mut(&mut builder.realm_repo)
            .unwrap()
            .expect_get_by_id()
            .returning(move |_| {
                let r = resolved.clone();
                Box::pin(async move { Ok(Some(r)) })
            });

        Arc::get_mut(&mut builder.magic_link_repo)
            .unwrap()
            .expect_get_by_token_id()
            .returning(move |_| {
                let ml = magic_link.clone();
                Box::pin(async move { Ok(Some(ml)) })
            });

        let session_clone = session.clone();
        Arc::get_mut(&mut builder.auth_session_repo)
            .unwrap()
            .expect_get_by_session_code()
            .returning(move |_| {
                let s = session_clone.clone();
                Box::pin(async move { Ok(Unscoped::new(s)) })
            });

        MagicLinkFixture {
            builder,
            token_id,
            session,
        }
    }

    #[tokio::test]
    async fn verify_magic_link_refuses_a_link_whose_mail_is_still_queued() {
        let realm = create_test_realm_with_name("test-realm");
        let user = create_test_user_with_email(&realm, "user@example.com");
        let MagicLinkFixture {
            builder,
            token_id,
            session,
        } = magic_link_fixture_storing(&realm, &user, pending_token_hash);

        let result = builder
            .build()
            .verify_magic_link(VerifyMagicLinkInput {
                webapp_base_url: TEST_WEBAPP_URL.to_string(),
                browser_session: Some(session.id),
                magic_token_id: token_id,
                magic_token: "raw_token".to_string(),
            })
            .await;

        assert!(
            matches!(result, Err(CoreError::InvalidMagicLink)),
            "{result:?}"
        );
    }

    #[tokio::test]
    async fn verify_magic_link_withholds_the_code_while_otp_enrolment_is_pending() {
        let realm = create_test_realm_with_name("test-realm");
        let mut user = create_test_user_with_email(&realm, "user@example.com");
        user.required_actions = vec![RequiredAction::ConfigureOtp];

        let MagicLinkFixture {
            mut builder,
            token_id,
            session,
        } = magic_link_fixture(&realm, &user);
        let browser_session = Some(session.id);

        expect_pending_step_lookups(
            &mut builder,
            user,
            Vec::new(),
            create_test_realm_setting(realm.id, false),
        );
        expect_no_authorization_code(&mut builder);

        let service = builder.build();
        let result = service
            .verify_magic_link(VerifyMagicLinkInput {
                webapp_base_url: TEST_WEBAPP_URL.to_string(),
                browser_session,
                magic_token_id: token_id,
                magic_token: "raw_token".to_string(),
            })
            .await;

        assert!(
            matches!(result, Err(CoreError::Forbidden(_))),
            "a magic link must not log in a user who still owes ConfigureOtp: {result:?}"
        );
    }

    #[tokio::test]
    async fn verify_magic_link_withholds_the_code_from_an_otp_credential_holder() {
        let realm = create_test_realm_with_name("test-realm");
        let user = create_test_user_with_email(&realm, "user@example.com");

        let MagicLinkFixture {
            mut builder,
            token_id,
            session,
        } = magic_link_fixture(&realm, &user);
        let browser_session = Some(session.id);

        let credentials = vec![otp_credential(user.id)];
        expect_pending_step_lookups(
            &mut builder,
            user,
            credentials,
            create_test_realm_setting(realm.id, false),
        );
        expect_no_authorization_code(&mut builder);

        let service = builder.build();
        let result = service
            .verify_magic_link(VerifyMagicLinkInput {
                webapp_base_url: TEST_WEBAPP_URL.to_string(),
                browser_session,
                magic_token_id: token_id,
                magic_token: "raw_token".to_string(),
            })
            .await;

        assert!(
            matches!(result, Err(CoreError::Forbidden(_))),
            "an OTP credential still demands a challenge before any code is minted: {result:?}"
        );
    }

    #[tokio::test]
    async fn verify_magic_link_does_not_stall_on_a_pending_email_verification() {
        let realm = create_test_realm_with_name("test-realm");
        let mut user = create_test_user_with_email(&realm, "user@example.com");
        user.required_actions = vec![RequiredAction::VerifyEmail];

        let MagicLinkFixture {
            mut builder,
            token_id,
            session,
        } = magic_link_fixture(&realm, &user);
        let browser_session = Some(session.id);

        expect_pending_step_lookups(
            &mut builder,
            user,
            Vec::new(),
            create_test_realm_setting(realm.id, false),
        );
        expect_authorization_code(&mut builder, session);

        Arc::get_mut(&mut builder.magic_link_repo)
            .unwrap()
            .expect_delete_by_token_id()
            .returning(|_| Box::pin(async { Ok(()) }));

        let service = builder.build();
        let result = service
            .verify_magic_link(VerifyMagicLinkInput {
                webapp_base_url: TEST_WEBAPP_URL.to_string(),
                browser_session,
                magic_token_id: token_id,
                magic_token: "raw_token".to_string(),
            })
            .await;

        let output = result.expect("clicking the link already proves mailbox control");
        assert!(
            output.login_url.contains("code="),
            "expected an authorization code in {}",
            output.login_url
        );
        assert_eq!(
            output
                .sso_session
                .expect("a completed login opens a session")
                .cookie,
            TEST_SSO_COOKIE,
            "the browser completing the login must get the SSO cookie"
        );
    }

    #[tokio::test]
    async fn verify_magic_link_still_logs_in_a_user_owing_nothing() {
        let realm = create_test_realm_with_name("test-realm");
        let user = create_test_user_with_email(&realm, "user@example.com");

        let MagicLinkFixture {
            mut builder,
            token_id,
            session,
        } = magic_link_fixture(&realm, &user);
        let browser_session = Some(session.id);

        expect_pending_step_lookups(
            &mut builder,
            user,
            Vec::new(),
            create_test_realm_setting(realm.id, false),
        );
        expect_authorization_code(&mut builder, session);

        Arc::get_mut(&mut builder.magic_link_repo)
            .unwrap()
            .expect_delete_by_token_id()
            .returning(|_| Box::pin(async { Ok(()) }));

        let service = builder.build();
        let result = service
            .verify_magic_link(VerifyMagicLinkInput {
                webapp_base_url: TEST_WEBAPP_URL.to_string(),
                browser_session,
                magic_token_id: token_id,
                magic_token: "raw_token".to_string(),
            })
            .await;

        let output = result.expect("a user owing no step must still be logged in");
        assert!(
            output.login_url.contains("code="),
            "expected an authorization code in {}",
            output.login_url
        );
    }

    struct PasswordResetFixture {
        builder: TridentTestBuilder,
        token_id: Uuid,
        session: AuthSession,
    }

    fn password_reset_fixture(
        realm: &crate::domain::realm::entities::Realm,
        user: &crate::domain::user::entities::User,
    ) -> PasswordResetFixture {
        let mut builder = TridentTestBuilder::new();
        let token_id = Uuid::new_v4();
        let session_code = Uuid::new_v4();
        let session = auth_session_with_challenge_issued_at(realm, session_code, None);
        let user_id = user.id;

        let prt = PasswordResetToken {
            id: Uuid::new_v4(),
            user_id,
            realm_id: Uuid::from(realm.id),
            token_id,
            token_hash: "hashed_token".to_string(),
            created_at: Utc::now(),
            expires_at: Utc::now() + Duration::minutes(30),
            auth_session_code: Some(session_code),
        };

        let resolved = realm.clone();
        Arc::get_mut(&mut builder.realm_repo)
            .unwrap()
            .expect_get_by_id()
            .returning(move |_| {
                let r = resolved.clone();
                Box::pin(async move { Ok(Some(r)) })
            });

        Arc::get_mut(&mut builder.prt_repo)
            .unwrap()
            .expect_get_by_token_id()
            .returning(move |_| {
                let t = prt.clone();
                Box::pin(async move { Ok(Some(t)) })
            });

        Arc::get_mut(&mut builder.hasher_repo)
            .unwrap()
            .expect_verify_magic_token()
            .returning(|_, _| Box::pin(async { Ok(true) }));

        Arc::get_mut(&mut builder.password_policy_repo)
            .unwrap()
            .expect_find_by_realm_id()
            .returning(|_| Box::pin(async { Ok(None) }));

        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_delete_password_credential()
            .returning(|_| Box::pin(async { Ok(()) }));

        Arc::get_mut(&mut builder.hasher_repo)
            .unwrap()
            .expect_hash_password()
            .returning(|_| {
                Box::pin(async {
                    Ok(HashResult::new(
                        "new_hash".to_string(),
                        "salt".to_string(),
                        1,
                        "argon2".to_string(),
                    ))
                })
            });

        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_set_password_credential()
            .times(1)
            .returning(|_, _, _| Box::pin(async { Ok(()) }));

        Arc::get_mut(&mut builder.prt_repo)
            .unwrap()
            .expect_delete_all_by_user_id()
            .returning(|_| Box::pin(async { Ok(()) }));

        Arc::get_mut(&mut builder.user_required_action_repo)
            .unwrap()
            .expect_remove_required_action()
            .returning(|_, _| Box::pin(async { Ok(()) }));

        Arc::get_mut(&mut builder.security_event_repo)
            .unwrap()
            .expect_store_event()
            .returning(|_| Box::pin(async { Ok(()) }));

        Arc::get_mut(&mut builder.webhook_repo)
            .unwrap()
            .expect_notify()
            .returning(|_, _: WebhookPayload<()>| Box::pin(async { Ok(()) }));

        let session_clone = session.clone();
        Arc::get_mut(&mut builder.auth_session_repo)
            .unwrap()
            .expect_get_by_session_code()
            .returning(move |_| {
                let s = session_clone.clone();
                Box::pin(async move { Ok(Unscoped::new(s)) })
            });

        PasswordResetFixture {
            builder,
            token_id,
            session,
        }
    }

    #[tokio::test]
    async fn complete_password_reset_withholds_auto_login_while_an_action_is_pending() {
        let realm = create_test_realm_with_name("test-realm");
        let mut user = create_test_user_with_email(&realm, "user@example.com");
        user.required_actions = vec![RequiredAction::ConfigureOtp];

        let PasswordResetFixture {
            mut builder,
            token_id,
            ..
        } = password_reset_fixture(&realm, &user);

        expect_pending_step_lookups(
            &mut builder,
            user,
            Vec::new(),
            create_test_realm_setting(realm.id, false),
        );
        expect_no_authorization_code(&mut builder);

        let service = builder.with_user_access_revoked(1).build();
        let output = service
            .complete_password_reset(CompletePasswordResetInput {
                webapp_base_url: TEST_WEBAPP_URL.to_string(),
                browser_session: None,
                token_id,
                token: "raw_token".to_string(),
                new_password: "Str0ng!P@ssword#2024".to_string(),
            })
            .await
            .expect("the password change itself must still go through");

        assert!(
            output.login_url.is_none(),
            "a residual required action must not be skipped by the reset auto-login"
        );
    }

    #[tokio::test]
    async fn complete_password_reset_still_logs_in_a_user_owing_nothing() {
        let realm = create_test_realm_with_name("test-realm");
        let user = create_test_user_with_email(&realm, "user@example.com");

        let PasswordResetFixture {
            mut builder,
            token_id,
            session,
        } = password_reset_fixture(&realm, &user);
        let browser_session = Some(session.id);

        expect_pending_step_lookups(
            &mut builder,
            user,
            Vec::new(),
            create_test_realm_setting(realm.id, false),
        );
        expect_authorization_code(&mut builder, session);

        let service = builder.with_user_access_revoked(1).build();
        let output = service
            .complete_password_reset(CompletePasswordResetInput {
                webapp_base_url: TEST_WEBAPP_URL.to_string(),
                browser_session,
                token_id,
                token: "raw_token".to_string(),
                new_password: "Str0ng!P@ssword#2024".to_string(),
            })
            .await
            .expect("password reset must succeed");

        let url = output
            .login_url
            .expect("a user owing no step keeps the auto-login");
        assert!(
            url.contains("code="),
            "expected an authorization code in {url}"
        );
    }

    #[tokio::test]
    async fn the_shared_gate_refuses_an_otp_holder_for_passkey_and_webauthn_callers() {
        let mut builder = TridentTestBuilder::new();
        let realm = create_test_realm_with_name("test-realm");
        let user = create_test_user_with_email(&realm, "user@example.com");
        let session = auth_session_with_challenge_issued_at(&realm, Uuid::new_v4(), None);

        let credentials = vec![otp_credential(user.id)];
        let user_id = user.id;
        expect_pending_step_lookups(
            &mut builder,
            user,
            credentials,
            create_test_realm_setting(realm.id, false),
        );
        expect_no_authorization_code(&mut builder);

        let service = builder.build();
        let result = service
            .store_auth_code_and_generate_login_url(
                &session,
                user_id,
                &RealmScope::from_realm(realm.clone()),
                &[],
                TEST_WEBAPP_URL,
            )
            .await;

        assert!(
            matches!(result, Err(CoreError::Forbidden(_))),
            "passkey and webauthn waive nothing, so an OTP credential must block: {result:?}"
        );
    }

    #[tokio::test]
    async fn only_the_magic_link_path_waives_the_email_verification_step() {
        let mut builder = TridentTestBuilder::new();
        let realm = create_test_realm_with_name("test-realm");
        let mut user = create_test_user_with_email(&realm, "user@example.com");
        user.required_actions = vec![RequiredAction::VerifyEmail];
        let session = auth_session_with_challenge_issued_at(&realm, Uuid::new_v4(), None);

        let user_id = user.id;
        expect_pending_step_lookups(
            &mut builder,
            user,
            Vec::new(),
            create_test_realm_setting(realm.id, false),
        );
        expect_no_authorization_code(&mut builder);

        let service = builder.build();
        let result = service
            .store_auth_code_and_generate_login_url(
                &session,
                user_id,
                &RealmScope::from_realm(realm.clone()),
                &[],
                TEST_WEBAPP_URL,
            )
            .await;

        assert!(
            matches!(result, Err(CoreError::Forbidden(_))),
            "the VerifyEmail waiver belongs to the magic link path only: {result:?}"
        );
    }

    #[tokio::test]
    async fn no_code_is_minted_when_the_sso_session_cannot_be_opened() {
        let mut builder = TridentTestBuilder::new();
        let realm = create_test_realm_with_name("test-realm");
        let user = create_test_user_with_email(&realm, "user@example.com");
        let session = auth_session_without_state(&realm, Uuid::new_v4());

        let user_id = user.id;
        expect_pending_step_lookups(
            &mut builder,
            user,
            Vec::new(),
            create_test_realm_setting(realm.id, false),
        );
        Arc::get_mut(&mut builder.sso_session)
            .unwrap()
            .expect_open_for_login()
            .times(1)
            .returning(|_, _, _, _, _, _| Box::pin(async { Err(CoreError::SessionCreateError) }));
        Arc::get_mut(&mut builder.auth_session_repo)
            .unwrap()
            .expect_complete_login()
            .never();

        let service = builder.build();
        let result = service
            .store_auth_code_and_generate_login_url(
                &session,
                user_id,
                &RealmScope::from_realm(realm.clone()),
                &[],
                TEST_WEBAPP_URL,
            )
            .await;

        assert!(
            matches!(result, Err(CoreError::SessionCreateError)),
            "a login that cannot open its session must not hand out a code: {result:?}"
        );
    }

    #[tokio::test]
    async fn no_code_is_minted_for_a_disabled_user() {
        let mut builder = TridentTestBuilder::new();
        let realm = create_test_realm_with_name("test-realm");
        let mut user = create_test_user_with_email(&realm, "user@example.com");
        user.enabled = false;
        let session = auth_session_without_state(&realm, Uuid::new_v4());

        let user_id = user.id;
        expect_pending_step_lookups(
            &mut builder,
            user,
            Vec::new(),
            create_test_realm_setting(realm.id, false),
        );
        expect_no_authorization_code(&mut builder);

        let result = builder
            .build()
            .store_auth_code_and_generate_login_url(
                &session,
                user_id,
                &RealmScope::from_realm(realm.clone()),
                &[],
                TEST_WEBAPP_URL,
            )
            .await;

        assert!(
            matches!(result, Err(CoreError::UserDisabled)),
            "a disabled user must not get a code: {result:?}"
        );
    }

    #[tokio::test]
    async fn no_code_is_minted_for_a_locked_user() {
        let mut builder = TridentTestBuilder::new();
        let realm = create_test_realm_with_name("test-realm");
        let mut user = create_test_user_with_email(&realm, "user@example.com");
        user.locked_until = Some(Utc::now() + Duration::hours(1));
        let session = auth_session_without_state(&realm, Uuid::new_v4());

        let user_id = user.id;
        expect_pending_step_lookups(
            &mut builder,
            user,
            Vec::new(),
            create_test_realm_setting(realm.id, false),
        );
        expect_no_authorization_code(&mut builder);

        let result = builder
            .build()
            .store_auth_code_and_generate_login_url(
                &session,
                user_id,
                &RealmScope::from_realm(realm.clone()),
                &[],
                TEST_WEBAPP_URL,
            )
            .await;

        assert!(
            matches!(result, Err(CoreError::AccountLocked)),
            "a locked user must not get a code: {result:?}"
        );
    }

    #[tokio::test]
    async fn an_authorization_code_is_issued_when_the_session_carries_no_state() {
        let mut builder = TridentTestBuilder::new();
        let realm = create_test_realm_with_name("test-realm");
        let user = create_test_user_with_email(&realm, "user@example.com");
        let session = auth_session_without_state(&realm, Uuid::new_v4());

        let user_id = user.id;
        expect_pending_step_lookups(
            &mut builder,
            user,
            Vec::new(),
            create_test_realm_setting(realm.id, false),
        );
        expect_authorization_code(&mut builder, session.clone());

        let service = builder.build();
        let (login_url, _) = service
            .store_auth_code_and_generate_login_url(
                &session,
                user_id,
                &RealmScope::from_realm(realm.clone()),
                &[],
                TEST_WEBAPP_URL,
            )
            .await
            .expect("an absent state must not block the authorization code")
            .into_parts();

        assert!(
            login_url.contains("code="),
            "expected an authorization code in {login_url}"
        );
        assert!(
            !login_url.contains("state="),
            "nothing was requested to be relayed back, so no state may be echoed: {login_url}"
        );
    }

    #[tokio::test]
    async fn the_mfa_path_hands_back_the_same_url_the_password_path_would() {
        let mut builder = TridentTestBuilder::new();
        let realm = create_test_realm_with_name("test-realm");
        let user = create_test_user_with_email(&realm, "user@example.com");
        let session = AuthSession {
            redirect_uri: "https://app.example/callback?tenant=acme".to_string(),
            state: Some("a b&next=https://evil.example".to_string()),
            ..auth_session_with_challenge_issued_at(&realm, Uuid::new_v4(), None)
        };

        let user_id = user.id;
        expect_pending_step_lookups(
            &mut builder,
            user,
            Vec::new(),
            create_test_realm_setting(realm.id, false),
        );
        expect_authorization_code(&mut builder, session.clone());

        let service = builder.build();
        let (login_url, _) = service
            .store_auth_code_and_generate_login_url(
                &session,
                user_id,
                &RealmScope::from_realm(realm.clone()),
                &[],
                TEST_WEBAPP_URL,
            )
            .await
            .expect("a user owing nothing must get an authorization code")
            .into_parts();

        assert!(
            login_url.starts_with("https://app.example/callback?tenant=acme&code="),
            "an existing query string must be extended, not clobbered: {login_url}"
        );
        assert!(
            login_url.ends_with("&state=a%20b%26next%3Dhttps%3A%2F%2Fevil.example"),
            "state must be echoed back percent-encoded: {login_url}"
        );
    }

    fn passkey_rp_info() -> WebAuthnRpInfo {
        WebAuthnRpInfo {
            rp_id: "localhost".to_string(),
            allowed_origin: "http://localhost:5555".to_string(),
        }
    }

    fn passkey_signing_key() -> SigningKey {
        SigningKey::from_slice(&[0x42; 32]).expect("the fixed scalar is a valid p256 secret")
    }

    fn webauthn_credential_for(credential_id: &[u8], key: &SigningKey) -> WebAuthnCredential {
        let point = key.verifying_key().to_sec1_point(false);

        WebAuthnCredential {
            cred_id: credential_id.to_vec().into(),
            cred: COSEKey {
                type_: COSEAlgorithm::ES256,
                key: COSEKeyType::EC_EC2(COSEEC2Key {
                    curve: ECDSACurve::SECP256R1,
                    x: point
                        .x()
                        .expect("an uncompressed point carries x")
                        .to_vec()
                        .into(),
                    y: point
                        .y()
                        .expect("an uncompressed point carries y")
                        .to_vec()
                        .into(),
                }),
            },
            counter: 0,
            transports: None,
            user_verified: true,
            backup_eligible: false,
            backup_state: false,
            registration_policy: Default::default(),
            extensions: Default::default(),
            attestation: ParsedAttestation::default(),
            attestation_format: AttestationFormat::None,
        }
    }

    fn stored_passkey_credential(user_id: Uuid, credential: WebAuthnCredential) -> Credential {
        let credential_id = credential.cred_id.to_vec();

        Credential {
            id: Uuid::new_v4(),
            salt: None,
            credential_type: CredentialType::WebAuthnPublicKeyCredential,
            user_id,
            user_label: None,
            secret_data: String::new(),
            credential_data: CredentialData::WebAuthn {
                credential: Box::new(credential),
            },
            temporary: false,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            webauthn_credential_id: Some(credential_id.into()),
        }
    }

    fn signed_passkey_assertion(
        challenge: &[u8],
        credential_id: &[u8],
        key: &SigningKey,
        claimed_user_handle: Uuid,
    ) -> PublicKeyCredential {
        let rp_info = passkey_rp_info();

        let client_data = serde_json::json!({
            "type": "webauthn.get",
            "challenge": BASE64_URL_SAFE_NO_PAD.encode(challenge),
            "origin": rp_info.allowed_origin,
            "crossOrigin": false,
        })
        .to_string();

        let mut authenticator_data = Sha256::digest(rp_info.rp_id.as_bytes()).to_vec();
        authenticator_data.push(0x05);
        authenticator_data.extend_from_slice(&0u32.to_be_bytes());

        let mut signed_payload = authenticator_data.clone();
        signed_payload.extend_from_slice(&Sha256::digest(client_data.as_bytes()));

        let signature: Signature = key.sign(&signed_payload);

        serde_json::from_value(serde_json::json!({
            "id": BASE64_URL_SAFE_NO_PAD.encode(credential_id),
            "rawId": BASE64_URL_SAFE_NO_PAD.encode(credential_id),
            "response": {
                "authenticatorData": BASE64_URL_SAFE_NO_PAD.encode(&authenticator_data),
                "clientDataJSON": BASE64_URL_SAFE_NO_PAD.encode(client_data.as_bytes()),
                "signature": BASE64_URL_SAFE_NO_PAD.encode(signature.to_der().as_bytes()),
                "userHandle": BASE64_URL_SAFE_NO_PAD.encode(claimed_user_handle.as_bytes()),
            },
            "type": "public-key",
        }))
        .expect("the assertion fixture must deserialize")
    }

    struct PasskeyAssertionFixture {
        builder: TridentTestBuilder,
        session_code: Uuid,
        session: AuthSession,
        credential_id: Vec<u8>,
        credential: WebAuthnCredential,
        assertion: PublicKeyCredential,
    }

    fn passkey_assertion_fixture(
        realm: &crate::domain::realm::entities::Realm,
        claimed_user_handle: Uuid,
    ) -> PasskeyAssertionFixture {
        let key = passkey_signing_key();
        let credential_id = b"passkey-credential-id".to_vec();
        let credential = webauthn_credential_for(&credential_id, &key);

        let webauthn =
            build_webauthn_client(passkey_rp_info()).expect("the fixture rp info is valid");
        let (request, state) = webauthn
            .start_passkey_authentication(&[Passkey::from(credential.clone())])
            .expect("a challenge must be issued for an enrolled passkey");

        let session_code = Uuid::new_v4();
        let session = AuthSession {
            webauthn_challenge: Some(WebAuthnChallenge::Authentication(state)),
            ..auth_session_with_challenge_issued_at(realm, session_code, Some(Utc::now()))
        };

        let assertion = signed_passkey_assertion(
            request.public_key.challenge.as_slice(),
            &credential_id,
            &key,
            claimed_user_handle,
        );

        let mut builder = TridentTestBuilder::new();

        let realm_clone = realm.clone();
        Arc::get_mut(&mut builder.realm_repo)
            .unwrap()
            .expect_get_by_name()
            .returning(move |_| {
                let r = realm_clone.clone();
                Box::pin(async move { Ok(Some(r)) })
            });

        let session_clone = session.clone();
        Arc::get_mut(&mut builder.auth_session_repo)
            .unwrap()
            .expect_get_by_session_code()
            .returning(move |_| {
                let s = session_clone.clone();
                Box::pin(async move { Ok(Unscoped::new(s)) })
            });

        PasskeyAssertionFixture {
            builder,
            session_code,
            session,
            credential_id,
            credential,
            assertion,
        }
    }

    #[tokio::test]
    async fn passkey_authenticate_refuses_a_user_handle_the_signing_passkey_does_not_belong_to() {
        let realm = create_test_realm_with_name("passkey-realm");
        let victim = create_test_user_with_email(&realm, "victim@example.com");

        let PasskeyAssertionFixture {
            mut builder,
            session_code,
            credential_id,
            assertion,
            ..
        } = passkey_assertion_fixture(&realm, victim.id);

        let victim_id = victim.id;
        let expected_credential_id = credential_id.clone();
        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_get_webauthn_credential_by_credential_id_and_user()
            .withf(move |credential_id, user| {
                credential_id == expected_credential_id.as_slice() && user.get().id == victim_id
            })
            .returning(|_, _| Box::pin(async { Ok(None) }));

        expect_pending_step_lookups(
            &mut builder,
            victim.clone(),
            Vec::new(),
            create_test_realm_setting(realm.id, false),
        );
        expect_no_authorization_code(&mut builder);

        let service = builder.build();

        let result = service
            .passkey_authenticate(PasskeyAuthenticateInput {
                webapp_base_url: TEST_WEBAPP_URL.to_string(),
                realm_name: realm.name.clone(),
                session_code: session_code.to_string(),
                rp_info: passkey_rp_info(),
                credential: assertion,
                remember_me: false,
            })
            .await;

        let error = match result {
            Ok(output) => panic!(
                "a user handle the signing passkey does not belong to must not yield a code, got {}",
                output.login_url
            ),
            Err(error) => error,
        };

        assert!(
            matches!(error, CoreError::WebAuthnChallengeFailed),
            "the claimed user handle must be rejected as a failed challenge: {error:?}"
        );
    }

    #[tokio::test]
    async fn passkey_authenticate_refuses_an_authentication_session_of_another_realm() {
        let url_realm = create_test_realm_with_name("passkey-realm");
        let session_realm = create_test_realm_with_name("neighbour-passkey-realm");
        let owner = create_test_user_with_email(&url_realm, "owner@example.com");

        let PasskeyAssertionFixture {
            session_code,
            session,
            credential_id,
            credential,
            assertion,
            ..
        } = passkey_assertion_fixture(&session_realm, owner.id);

        let mut builder = TridentTestBuilder::new();

        let resolved = url_realm.clone();
        Arc::get_mut(&mut builder.realm_repo)
            .unwrap()
            .expect_get_by_name()
            .returning(move |_| {
                let realm = resolved.clone();
                Box::pin(async move { Ok(Some(realm)) })
            });

        let foreign_session = session.clone();
        Arc::get_mut(&mut builder.auth_session_repo)
            .unwrap()
            .expect_get_by_session_code()
            .returning(move |_| {
                let s = foreign_session.clone();
                Box::pin(async move { Ok(Unscoped::new(s)) })
            });

        let owner_id = owner.id;
        let expected_credential_id = credential_id.clone();
        let stored = stored_passkey_credential(owner_id, credential);
        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_get_webauthn_credential_by_credential_id_and_user()
            .withf(move |credential_id, user| {
                credential_id == expected_credential_id.as_slice() && user.get().id == owner_id
            })
            .returning(move |_, _| {
                let c = stored.clone();
                Box::pin(async move { Ok(Some(c)) })
            });

        expect_pending_step_lookups(
            &mut builder,
            owner.clone(),
            Vec::new(),
            create_test_realm_setting(url_realm.id, false),
        );
        expect_no_authorization_code(&mut builder);

        let service = builder.build();

        let result = service
            .passkey_authenticate(PasskeyAuthenticateInput {
                webapp_base_url: TEST_WEBAPP_URL.to_string(),
                realm_name: url_realm.name.clone(),
                session_code: session_code.to_string(),
                rp_info: passkey_rp_info(),
                credential: assertion,
                remember_me: false,
            })
            .await;

        let error = match result {
            Ok(output) => panic!(
                "a validly signed assertion must not complete an authentication session of \
                 another realm, got {}",
                output.login_url
            ),
            Err(error) => error,
        };

        assert!(
            matches!(error, CoreError::SessionNotFound),
            "the session must be refused for belonging to another realm, and the same assertion \
             on a session of the url realm is accepted by \
             passkey_authenticate_issues_the_code_for_the_owner_of_the_signing_passkey: {error:?}"
        );
    }

    async fn passkey_login_of(
        realm: &Realm,
        owner: crate::domain::user::entities::User,
        credentials: Vec<Credential>,
        code_expected: bool,
    ) -> Result<PasskeyAuthenticateOutput, CoreError> {
        let PasskeyAssertionFixture {
            mut builder,
            session_code,
            session,
            credential_id,
            credential,
            assertion,
        } = passkey_assertion_fixture(realm, owner.id);

        let owner_id = owner.id;
        let expected_credential_id = credential_id.clone();
        let stored = stored_passkey_credential(owner_id, credential);
        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_get_webauthn_credential_by_credential_id_and_user()
            .withf(move |credential_id, user| {
                credential_id == expected_credential_id.as_slice() && user.get().id == owner_id
            })
            .returning(move |_, _| {
                let c = stored.clone();
                Box::pin(async move { Ok(Some(c)) })
            });

        expect_pending_step_lookups(
            &mut builder,
            owner,
            credentials,
            create_test_realm_setting(realm.id, false),
        );
        if code_expected {
            expect_authorization_code(&mut builder, session.clone());
        } else {
            expect_no_authorization_code(&mut builder);
        }

        builder
            .build()
            .passkey_authenticate(PasskeyAuthenticateInput {
                webapp_base_url: TEST_WEBAPP_URL.to_string(),
                realm_name: realm.name.clone(),
                session_code: session_code.to_string(),
                rp_info: passkey_rp_info(),
                credential: assertion,
                remember_me: false,
            })
            .await
    }

    #[tokio::test]
    async fn passkey_authenticate_issues_the_code_for_the_owner_of_the_signing_passkey() {
        let realm = create_test_realm_with_name("passkey-realm");
        let owner = create_test_user_with_email(&realm, "owner@example.com");

        let output = passkey_login_of(&realm, owner, Vec::new(), true)
            .await
            .expect("the owner of the signing passkey must complete authentication");

        assert!(
            output
                .login_url
                .starts_with("https://app.example/callback?code="),
            "the owner must be redirected with an authorization code: {}",
            output.login_url
        );
    }

    #[tokio::test]
    async fn passkey_authenticate_answers_the_otp_challenge_of_an_account_with_totp() {
        let realm = create_test_realm_with_name("passkey-realm");
        let owner = create_test_user_with_email(&realm, "owner@example.com");
        let credentials = vec![otp_credential(owner.id)];

        let output = passkey_login_of(&realm, owner, credentials, true)
            .await
            .expect("a user-verified passkey must not be asked for the TOTP code on top");

        assert!(
            output
                .login_url
                .starts_with("https://app.example/callback?code="),
            "the owner must be redirected with an authorization code: {}",
            output.login_url
        );
    }

    #[tokio::test]
    async fn passkey_authenticate_refuses_a_login_that_still_owes_a_required_action() {
        let realm = create_test_realm_with_name("passkey-realm");
        let mut owner = create_test_user_with_email(&realm, "owner@example.com");
        owner.required_actions = vec![RequiredAction::UpdatePassword];

        let result = passkey_login_of(&realm, owner, Vec::new(), false).await;

        assert!(
            matches!(result, Err(CoreError::Forbidden(_))),
            "a passkey must not skip a required action"
        );
    }

    fn expect_one_enrolled_passkey(builder: &mut TridentTestBuilder, user_id: Uuid, label: &[u8]) {
        let credential = webauthn_credential_for(label, &passkey_signing_key());
        let stored = stored_passkey_credential(user_id, credential);

        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_get_webauthn_public_key_credentials()
            .returning(move |_| {
                let credentials = vec![stored.clone()];
                Box::pin(async move { Ok(credentials) })
            });
    }

    fn expect_session_of(builder: &mut TridentTestBuilder, realm: &Realm, session_code: Uuid) {
        let session = auth_session_with_challenge_issued_at(realm, session_code, None);

        Arc::get_mut(&mut builder.auth_session_repo)
            .unwrap()
            .expect_get_by_session_code()
            .returning(move |_| {
                let session = session.clone();
                Box::pin(async move { Ok(Unscoped::new(session)) })
            });
    }

    #[tokio::test]
    async fn webauthn_request_options_refuses_an_authentication_session_of_another_realm() {
        let url_realm = create_test_realm_with_name("webauthn-options-realm");
        let session_realm = create_test_realm_with_name("neighbour-webauthn-options-realm");
        let caller = create_test_user_with_email(&url_realm, "caller@example.com");
        let session_code = Uuid::new_v4();

        let mut builder = TridentTestBuilder::new().with_realm_and_user(&url_realm, &caller);
        expect_one_enrolled_passkey(&mut builder, caller.id, b"request-options-credential");
        expect_session_of(&mut builder, &session_realm, session_code);

        let service = builder.build();

        let result = service
            .webauthn_public_key_request_options(
                Identity::User(caller),
                WebAuthnPublicKeyRequestOptionsInput {
                    realm_name: url_realm.name.clone(),
                    session_code: session_code.to_string(),
                    rp_info: passkey_rp_info(),
                },
            )
            .await;

        let error = match result {
            Ok(_) => {
                panic!("a challenge was issued through an authentication session of another realm")
            }
            Err(error) => error,
        };

        assert!(
            matches!(error, CoreError::SessionNotFound),
            "the challenge must not be issued for an authentication session of another realm, \
             and the auth session mock carries no save expectation so reaching the write fails \
             this test at the write itself: {error:?}"
        );
    }

    #[tokio::test]
    async fn webauthn_request_options_issues_the_challenge_on_a_session_of_the_url_realm() {
        let realm = create_test_realm_with_name("webauthn-options-realm");
        let caller = create_test_user_with_email(&realm, "caller@example.com");
        let session_code = Uuid::new_v4();

        let mut builder = TridentTestBuilder::new().with_realm_and_user(&realm, &caller);
        expect_one_enrolled_passkey(&mut builder, caller.id, b"request-options-credential");
        expect_session_of(&mut builder, &realm, session_code);

        let saved = auth_session_with_challenge_issued_at(&realm, session_code, None);
        Arc::get_mut(&mut builder.auth_session_repo)
            .unwrap()
            .expect_save_webauthn_challenge()
            .withf(move |code, challenge| {
                *code == session_code && matches!(challenge, WebAuthnChallenge::Authentication(_))
            })
            .times(1)
            .returning(move |_, _| {
                let session = saved.clone();
                Box::pin(async move { Ok(session) })
            });

        let service = builder.build();

        let output = service
            .webauthn_public_key_request_options(
                Identity::User(caller),
                WebAuthnPublicKeyRequestOptionsInput {
                    realm_name: realm.name.clone(),
                    session_code: session_code.to_string(),
                    rp_info: passkey_rp_info(),
                },
            )
            .await
            .expect("a session of the url realm must still receive its challenge");

        assert!(
            output
                .0
                .public_key
                .allow_credentials
                .iter()
                .any(|credential| !credential.id.is_empty()),
            "the accepted call must list the enrolled passkey, otherwise the refusal above \
             would be satisfied by an empty challenge"
        );
    }

    #[tokio::test]
    async fn passkey_request_options_refuses_an_authentication_session_of_another_realm() {
        let url_realm = create_test_realm_with_name("passkey-options-realm");
        let session_realm = create_test_realm_with_name("neighbour-passkey-options-realm");
        let caller = create_test_user_with_email(&url_realm, "caller@example.com");
        let session_code = Uuid::new_v4();

        let mut builder = TridentTestBuilder::new();

        let resolved = url_realm.clone();
        Arc::get_mut(&mut builder.realm_repo)
            .unwrap()
            .expect_get_by_name()
            .returning(move |_| {
                let realm = resolved.clone();
                Box::pin(async move { Ok(Some(realm)) })
            });

        let named = caller.clone();
        Arc::get_mut(&mut builder.user_repo)
            .unwrap()
            .expect_get_by_username()
            .returning(move |_, _| {
                let user = named.clone();
                Box::pin(async move { Ok(user) })
            });

        expect_one_enrolled_passkey(&mut builder, caller.id, b"passkey-options-credential");
        expect_session_of(&mut builder, &session_realm, session_code);

        let service = builder.build();

        let result = service
            .passkey_request_options(PasskeyRequestOptionsInput {
                realm_name: url_realm.name.clone(),
                session_code: session_code.to_string(),
                username: Some(caller.username.clone()),
                rp_info: passkey_rp_info(),
            })
            .await;

        let error = match result {
            Ok(_) => panic!("a tokenless call planted a challenge on another realm's session"),
            Err(error) => error,
        };

        assert!(
            matches!(error, CoreError::SessionNotFound),
            "this route takes no token at all, so an authentication session of another realm \
             must be refused before the challenge is written: {error:?}"
        );
    }

    #[tokio::test]
    async fn discoverable_passkey_request_options_refuses_a_session_of_another_realm() {
        let url_realm = create_test_realm_with_name("passkey-options-realm");
        let session_realm = create_test_realm_with_name("neighbour-passkey-options-realm");
        let session_code = Uuid::new_v4();

        let mut builder = TridentTestBuilder::new();

        let resolved = url_realm.clone();
        Arc::get_mut(&mut builder.realm_repo)
            .unwrap()
            .expect_get_by_name()
            .returning(move |_| {
                let realm = resolved.clone();
                Box::pin(async move { Ok(Some(realm)) })
            });

        expect_session_of(&mut builder, &session_realm, session_code);

        let service = builder.build();

        let result = service
            .passkey_request_options(PasskeyRequestOptionsInput {
                realm_name: url_realm.name.clone(),
                session_code: session_code.to_string(),
                username: None,
                rp_info: passkey_rp_info(),
            })
            .await;

        let error = match result {
            Ok(_) => panic!("a discoverable challenge landed on another realm's session"),
            Err(error) => error,
        };

        assert!(
            matches!(error, CoreError::SessionNotFound),
            "the discoverable branch names no user at all, so the session realm is the only \
             thing standing between an anonymous caller and a neighbour's session: {error:?}"
        );
    }

    #[tokio::test]
    async fn webauthn_create_options_refuses_an_authentication_session_of_another_realm() {
        let owner_realm = create_test_realm_with_name("webauthn-create-options-realm");
        let session_realm = create_test_realm_with_name("neighbour-webauthn-create-realm");
        let caller = create_test_user_with_email(&owner_realm, "caller@example.com");
        let session_code = Uuid::new_v4();

        let mut builder = TridentTestBuilder::new();

        let owning = owner_realm.clone();
        Arc::get_mut(&mut builder.realm_repo)
            .unwrap()
            .expect_get_by_id()
            .returning(move |_| {
                let realm = owning.clone();
                Box::pin(async move { Ok(Some(realm)) })
            });

        let fresh_caller = caller.clone();
        Arc::get_mut(&mut builder.user_repo)
            .unwrap()
            .expect_get_by_id()
            .returning(move |_| {
                let u = fresh_caller.clone();
                Box::pin(async move { Ok(Unscoped::new(u)) })
            });

        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_get_webauthn_public_key_credentials()
            .returning(|_| Box::pin(async { Ok(Vec::new()) }));

        expect_session_of(&mut builder, &session_realm, session_code);

        let service = builder.build();

        let result = service
            .webauthn_public_key_create_options(
                Identity::User(caller),
                WebAuthnPublicKeyCreateOptionsInput {
                    session_code: session_code.to_string(),
                    rp_info: passkey_rp_info(),
                },
            )
            .await;

        let error = match result {
            Ok(_) => panic!("an enrolment challenge landed on another realm's session"),
            Err(error) => error,
        };

        assert!(
            matches!(error, CoreError::SessionNotFound),
            "this route reads no realm from its url, so the subject's own realm is what the \
             session must belong to: {error:?}"
        );
    }

    fn consent_admission(url: &str) -> MockLoginAdmissionPort {
        let url = url.to_string();
        let mut admission = MockLoginAdmissionPort::new();
        admission.expect_admit().times(1).returning(move |_| {
            let redirect_url = url.clone();
            Box::pin(async move { Ok(LoginAdmission::ConsentRequired { redirect_url }) })
        });
        admission
    }

    fn refusing_admission() -> MockLoginAdmissionPort {
        let mut admission = MockLoginAdmissionPort::new();
        admission.expect_admit().times(1).returning(|_| {
            Box::pin(async { Err(CoreError::Forbidden("maintenance".to_string())) })
        });
        admission
    }

    const CONSENT_URL: &str =
        "https://app.example.com/realms/test-realm/authentication/consent?consent_token=abc";

    #[tokio::test]
    async fn a_login_that_needs_consent_gets_the_consent_page_and_no_code() {
        let mut builder = TridentTestBuilder::new();
        let realm = create_test_realm_with_name("test-realm");
        let user = create_test_user_with_email(&realm, "user@example.com");
        let session = auth_session_with_challenge_issued_at(&realm, Uuid::new_v4(), None);

        let user_id = user.id;
        expect_pending_step_lookups(
            &mut builder,
            user,
            Vec::new(),
            create_test_realm_setting(realm.id, false),
        );
        expect_no_authorization_code(&mut builder);

        let service = builder
            .with_admission(consent_admission(CONSENT_URL))
            .build();
        let finish = service
            .store_auth_code_and_generate_login_url(
                &session,
                user_id,
                &RealmScope::from_realm(realm.clone()),
                &[],
                TEST_WEBAPP_URL,
            )
            .await
            .expect("a login owing only consent is not an error");

        let (url, sso_session) = finish.into_parts();
        assert_eq!(url, CONSENT_URL);
        assert!(
            sso_session.is_none(),
            "no SSO session is opened before the user has consented"
        );
    }

    #[tokio::test]
    async fn a_login_refused_by_the_admission_gets_no_code_and_no_session() {
        let mut builder = TridentTestBuilder::new();
        let realm = create_test_realm_with_name("test-realm");
        let user = create_test_user_with_email(&realm, "user@example.com");
        let session = auth_session_with_challenge_issued_at(&realm, Uuid::new_v4(), None);

        let user_id = user.id;
        expect_pending_step_lookups(
            &mut builder,
            user,
            Vec::new(),
            create_test_realm_setting(realm.id, false),
        );
        expect_no_authorization_code(&mut builder);

        let service = builder.with_admission(refusing_admission()).build();
        let result = service
            .store_auth_code_and_generate_login_url(
                &session,
                user_id,
                &RealmScope::from_realm(realm.clone()),
                &[],
                TEST_WEBAPP_URL,
            )
            .await;

        assert!(
            matches!(result, Err(CoreError::Forbidden(_))),
            "an admission refusal must stop the login: {result:?}"
        );
    }

    #[tokio::test]
    async fn the_admission_sees_the_user_the_session_and_the_webapp_url_of_the_login() {
        let mut builder = TridentTestBuilder::new();
        let realm = create_test_realm_with_name("test-realm");
        let user = create_test_user_with_email(&realm, "user@example.com");
        let session = auth_session_with_challenge_issued_at(&realm, Uuid::new_v4(), None);

        let user_id = user.id;
        let session_id = session.id;
        expect_pending_step_lookups(
            &mut builder,
            user,
            Vec::new(),
            create_test_realm_setting(realm.id, false),
        );
        expect_authorization_code(&mut builder, session.clone());

        let mut admission = MockLoginAdmissionPort::new();
        admission
            .expect_admit()
            .withf(move |input| {
                input.user_id == user_id
                    && input.auth_session.id == session_id
                    && input.webapp_base_url == TEST_WEBAPP_URL
            })
            .times(1)
            .returning(|_| Box::pin(async { Ok(LoginAdmission::Proceed) }));

        let service = builder.with_admission(admission).build();
        service
            .store_auth_code_and_generate_login_url(
                &session,
                user_id,
                &RealmScope::from_realm(realm.clone()),
                &[],
                TEST_WEBAPP_URL,
            )
            .await
            .expect("an admitted login completes");
    }

    #[tokio::test]
    async fn verify_magic_link_hands_back_the_consent_page_when_consent_is_due() {
        let realm = create_test_realm_with_name("test-realm");
        let user = create_test_user_with_email(&realm, "user@example.com");

        let MagicLinkFixture {
            mut builder,
            token_id,
            session,
        } = magic_link_fixture(&realm, &user);
        let browser_session = Some(session.id);

        expect_pending_step_lookups(
            &mut builder,
            user,
            Vec::new(),
            create_test_realm_setting(realm.id, false),
        );
        expect_no_authorization_code(&mut builder);
        Arc::get_mut(&mut builder.magic_link_repo)
            .unwrap()
            .expect_delete_by_token_id()
            .returning(|_| Box::pin(async { Ok(()) }));

        let service = builder
            .with_admission(consent_admission(CONSENT_URL))
            .build();
        let output = service
            .verify_magic_link(VerifyMagicLinkInput {
                webapp_base_url: TEST_WEBAPP_URL.to_string(),
                browser_session,
                magic_token_id: token_id,
                magic_token: "raw_token".to_string(),
            })
            .await
            .expect("the link itself is valid");

        assert_eq!(output.login_url, CONSENT_URL);
        assert!(output.sso_session.is_none());
    }

    #[tokio::test]
    async fn complete_password_reset_hands_back_the_consent_page_when_consent_is_due() {
        let realm = create_test_realm_with_name("test-realm");
        let user = create_test_user_with_email(&realm, "user@example.com");

        let PasswordResetFixture {
            mut builder,
            token_id,
            session,
        } = password_reset_fixture(&realm, &user);
        let browser_session = Some(session.id);

        expect_pending_step_lookups(
            &mut builder,
            user,
            Vec::new(),
            create_test_realm_setting(realm.id, false),
        );
        expect_no_authorization_code(&mut builder);

        let service = builder
            .with_user_access_revoked(1)
            .with_admission(consent_admission(CONSENT_URL))
            .build();
        let output = service
            .complete_password_reset(CompletePasswordResetInput {
                webapp_base_url: TEST_WEBAPP_URL.to_string(),
                browser_session,
                token_id,
                token: "raw_token".to_string(),
                new_password: "Str0ng!P@ssword#2024".to_string(),
            })
            .await
            .expect("the password reset itself succeeds");

        assert_eq!(output.login_url.as_deref(), Some(CONSENT_URL));
        assert!(output.sso_session.is_none());
    }

    #[tokio::test]
    async fn verify_magic_link_refuses_a_browser_that_does_not_hold_the_stored_session() {
        for browser_session in [None, Some(Uuid::new_v4())] {
            let realm = create_test_realm_with_name("test-realm");
            let user = create_test_user_with_email(&realm, "user@example.com");

            let MagicLinkFixture {
                mut builder,
                token_id,
                ..
            } = magic_link_fixture(&realm, &user);

            expect_pending_step_lookups(
                &mut builder,
                user,
                Vec::new(),
                create_test_realm_setting(realm.id, false),
            );
            expect_no_authorization_code(&mut builder);

            let service = builder.build();
            let result = service
                .verify_magic_link(VerifyMagicLinkInput {
                    webapp_base_url: TEST_WEBAPP_URL.to_string(),
                    browser_session,
                    magic_token_id: token_id,
                    magic_token: "raw_token".to_string(),
                })
                .await;

            assert!(
                matches!(result, Err(CoreError::InvalidMagicLink)),
                "a link opened by a browser that did not request it must not log in: {result:?}"
            );
        }
    }

    #[tokio::test]
    async fn complete_password_reset_mints_no_code_for_a_browser_that_did_not_request_it() {
        for browser_session in [None, Some(Uuid::new_v4())] {
            let realm = create_test_realm_with_name("test-realm");
            let user = create_test_user_with_email(&realm, "user@example.com");

            let PasswordResetFixture {
                mut builder,
                token_id,
                ..
            } = password_reset_fixture(&realm, &user);

            expect_pending_step_lookups(
                &mut builder,
                user,
                Vec::new(),
                create_test_realm_setting(realm.id, false),
            );
            expect_no_authorization_code(&mut builder);

            let service = builder.with_user_access_revoked(1).build();
            let output = service
                .complete_password_reset(CompletePasswordResetInput {
                    webapp_base_url: TEST_WEBAPP_URL.to_string(),
                    browser_session,
                    token_id,
                    token: "raw_token".to_string(),
                    new_password: "Str0ng!P@ssword#2024".to_string(),
                })
                .await
                .expect("the password itself is still reset");

            assert!(
                output.login_url.is_none(),
                "no code may be minted on a session this browser does not hold"
            );
            assert!(output.sso_session.is_none());
        }
    }

    #[tokio::test]
    async fn challenge_otp_refuses_a_permanently_locked_account_identically_to_a_temporary_lock() {
        let realm = create_test_realm_with_name("test-realm");
        let user = create_test_user_with_email(&realm, "user@example.com");
        let session_code = Uuid::new_v4();
        let mut builder = TridentTestBuilder::new();

        let resolved = realm.clone();
        Arc::get_mut(&mut builder.realm_repo)
            .unwrap()
            .expect_get_by_id()
            .returning(move |_| {
                let realm = resolved.clone();
                Box::pin(async move { Ok(Some(realm)) })
            });

        let session = auth_session_without_state(&realm, session_code);
        Arc::get_mut(&mut builder.auth_session_repo)
            .unwrap()
            .expect_get_by_session_code()
            .returning(move |_| {
                let session = session.clone();
                Box::pin(async move { Ok(Unscoped::new(session)) })
            });

        let credential = otp_credential(user.id);
        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_get_credentials_by_user_id()
            .returning(move |_| {
                let credential = credential.clone();
                Box::pin(async move { Ok(vec![credential]) })
            });

        let mut locked = user.clone();
        locked.permanently_locked = true;
        locked.permanently_locked_at = Some(Utc::now());
        Arc::get_mut(&mut builder.user_repo)
            .unwrap()
            .expect_get_by_id()
            .times(1)
            .returning(move |_| {
                let locked = locked.clone();
                Box::pin(async move { Ok(Unscoped::new(locked)) })
            });
        Arc::get_mut(&mut builder.user_repo)
            .unwrap()
            .expect_increment_failed_login_attempts()
            .never();

        let result = builder
            .build()
            .challenge_otp(
                Identity::User(user),
                ChallengeOtpInput {
                    webapp_base_url: TEST_WEBAPP_URL.to_string(),
                    session_code: session_code.to_string(),
                    code: current_code_for(SERVER_SECRET),
                },
            )
            .await;

        assert!(
            matches!(result.err(), Some(CoreError::AccountLocked)),
            "a permanently locked account must receive the exact same AccountLocked error"
        );
    }

    #[tokio::test]
    async fn verify_magic_link_refuses_temporary_and_permanent_locks_identically() {
        for permanent in [false, true] {
            let realm = create_test_realm_with_name("test-realm");
            let mut user = create_test_user_with_email(&realm, "user@example.com");
            if permanent {
                user.permanently_locked = true;
                user.permanently_locked_at = Some(Utc::now());
            } else {
                user.locked_until = Some(Utc::now() + Duration::minutes(10));
            }

            let MagicLinkFixture {
                mut builder,
                token_id,
                session,
            } = magic_link_fixture(&realm, &user);

            expect_pending_step_lookups(
                &mut builder,
                user,
                Vec::new(),
                create_test_realm_setting(realm.id, false),
            );
            expect_no_authorization_code(&mut builder);

            let result = builder
                .build()
                .verify_magic_link(VerifyMagicLinkInput {
                    webapp_base_url: TEST_WEBAPP_URL.to_string(),
                    browser_session: Some(session.id),
                    magic_token_id: token_id,
                    magic_token: "raw_token".to_string(),
                })
                .await;

            assert!(
                matches!(result, Err(CoreError::AccountLocked)),
                "permanent={permanent}: expected AccountLocked, got {result:?}"
            );
        }
    }

    #[tokio::test]
    async fn complete_password_reset_refuses_locked_accounts_without_changing_password_or_sessions()
    {
        for permanent in [false, true] {
            let realm = create_test_realm_with_name("test-realm");
            let mut user = create_test_user_with_email(&realm, "user@example.com");
            if permanent {
                user.permanently_locked = true;
                user.permanently_locked_at = Some(Utc::now());
            } else {
                user.locked_until = Some(Utc::now() + Duration::minutes(10));
            }

            let mut builder = TridentTestBuilder::new();
            let token_id = Uuid::new_v4();
            let session_code = Uuid::new_v4();
            let prt = PasswordResetToken {
                id: Uuid::new_v4(),
                user_id: user.id,
                realm_id: Uuid::from(realm.id),
                token_id,
                token_hash: "hashed_token".to_string(),
                created_at: Utc::now(),
                expires_at: Utc::now() + Duration::minutes(30),
                auth_session_code: Some(session_code),
            };

            let resolved = realm.clone();
            Arc::get_mut(&mut builder.realm_repo)
                .unwrap()
                .expect_get_by_id()
                .returning(move |_| {
                    let r = resolved.clone();
                    Box::pin(async move { Ok(Some(r)) })
                });
            Arc::get_mut(&mut builder.prt_repo)
                .unwrap()
                .expect_get_by_token_id()
                .returning(move |_| {
                    let t = prt.clone();
                    Box::pin(async move { Ok(Some(t)) })
                });
            Arc::get_mut(&mut builder.hasher_repo)
                .unwrap()
                .expect_verify_magic_token()
                .returning(|_, _| Box::pin(async { Ok(true) }));
            Arc::get_mut(&mut builder.password_policy_repo)
                .unwrap()
                .expect_find_by_realm_id()
                .returning(|_| Box::pin(async { Ok(None) }));

            let stored_user = user.clone();
            Arc::get_mut(&mut builder.user_repo)
                .unwrap()
                .expect_get_by_id()
                .returning(move |_| {
                    let stored_user = stored_user.clone();
                    Box::pin(async move { Ok(Unscoped::new(stored_user)) })
                });
            Arc::get_mut(&mut builder.credential_repo)
                .unwrap()
                .expect_set_password_credential()
                .never();
            Arc::get_mut(&mut builder.credential_repo)
                .unwrap()
                .expect_create_credential()
                .never();
            Arc::get_mut(&mut builder.credential_repo)
                .unwrap()
                .expect_update_password_credential()
                .never();
            Arc::get_mut(&mut builder.token_revocation)
                .unwrap()
                .expect_revoke_all_user_access()
                .never();

            let result = builder
                .build()
                .complete_password_reset(CompletePasswordResetInput {
                    webapp_base_url: TEST_WEBAPP_URL.to_string(),
                    browser_session: Some(session_code),
                    token_id,
                    token: "raw_token".to_string(),
                    new_password: "Str0ng!P@ssword#2024".to_string(),
                })
                .await;

            assert!(
                matches!(result, Err(CoreError::AccountLocked)),
                "permanent={permanent}: expected AccountLocked"
            );
        }
    }

    #[tokio::test]
    async fn complete_password_reset_propagates_user_lookup_error_without_changing_password() {
        let realm = create_test_realm_with_name("test-realm");
        let mut builder = TridentTestBuilder::new();
        let token_id = Uuid::new_v4();
        let prt = PasswordResetToken {
            id: Uuid::new_v4(),
            user_id: Uuid::new_v4(),
            realm_id: Uuid::from(realm.id),
            token_id,
            token_hash: "hashed_token".to_string(),
            created_at: Utc::now(),
            expires_at: Utc::now() + Duration::minutes(30),
            auth_session_code: None,
        };

        let resolved = realm.clone();
        Arc::get_mut(&mut builder.realm_repo)
            .unwrap()
            .expect_get_by_id()
            .returning(move |_| {
                let r = resolved.clone();
                Box::pin(async move { Ok(Some(r)) })
            });
        Arc::get_mut(&mut builder.prt_repo)
            .unwrap()
            .expect_get_by_token_id()
            .returning(move |_| {
                let t = prt.clone();
                Box::pin(async move { Ok(Some(t)) })
            });
        Arc::get_mut(&mut builder.hasher_repo)
            .unwrap()
            .expect_verify_magic_token()
            .returning(|_, _| Box::pin(async { Ok(true) }));
        Arc::get_mut(&mut builder.password_policy_repo)
            .unwrap()
            .expect_find_by_realm_id()
            .returning(|_| Box::pin(async { Ok(None) }));
        Arc::get_mut(&mut builder.user_repo)
            .unwrap()
            .expect_get_by_id()
            .returning(|_| Box::pin(async { Err(CoreError::InternalServerError) }));
        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_set_password_credential()
            .never();
        Arc::get_mut(&mut builder.token_revocation)
            .unwrap()
            .expect_revoke_all_user_access()
            .never();

        let result = builder
            .build()
            .complete_password_reset(CompletePasswordResetInput {
                webapp_base_url: TEST_WEBAPP_URL.to_string(),
                browser_session: None,
                token_id,
                token: "raw_token".to_string(),
                new_password: "Str0ng!P@ssword#2024".to_string(),
            })
            .await;

        assert!(
            matches!(result, Err(CoreError::InternalServerError)),
            "a database error while reading the user must propagate instead of bypassing lockout checks"
        );
    }

    #[tokio::test]
    async fn burn_recovery_code_wrong_code_counts_toward_lockout() {
        let realm = create_test_realm_with_name("test-realm");
        let user = create_test_user_with_email(&realm, "user@example.com");
        let session_code = Uuid::new_v4();
        let mut session = auth_session_with_challenge_issued_at(&realm, session_code, None);
        session.user_id = Some(user.id);
        session.authenticated = true;

        let mut builder = TridentTestBuilder::new();
        let resolved_realm = realm.clone();
        Arc::get_mut(&mut builder.realm_repo)
            .unwrap()
            .expect_get_by_name()
            .returning(move |_| {
                let r = resolved_realm.clone();
                Box::pin(async move { Ok(Some(r)) })
            });
        let settings = create_test_realm_setting(realm.id, false);
        Arc::get_mut(&mut builder.realm_repo)
            .unwrap()
            .expect_get_realm_settings()
            .times(1)
            .returning(move |_| {
                let s = settings.clone();
                Box::pin(async move { Ok(Some(s)) })
            });
        Arc::get_mut(&mut builder.auth_session_repo)
            .unwrap()
            .expect_get_by_session_code()
            .returning(move |_| {
                let s = session.clone();
                Box::pin(async move { Ok(Unscoped::new(s)) })
            });
        let user_id = user.id;
        let stored_user = user.clone();
        Arc::get_mut(&mut builder.user_repo)
            .unwrap()
            .expect_get_by_id()
            .returning(move |_| {
                let u = stored_user.clone();
                Box::pin(async move { Ok(Unscoped::new(u)) })
            });
        Arc::get_mut(&mut builder.user_repo)
            .unwrap()
            .expect_increment_failed_login_attempts()
            .withf(move |uid, _, _| *uid == user_id)
            .times(1)
            .returning(|_, _, _| {
                Box::pin(async {
                    Ok(
                        crate::domain::user::entities::FailedLoginOutcome::Recorded {
                            failed_login_attempts: 1,
                        },
                    )
                })
            });

        let otp_cred = Credential {
            id: Uuid::new_v4(),
            salt: None,
            credential_type: CredentialType::Otp,
            user_id: user.id,
            user_label: None,
            secret_data: "JBSWY3DPEHPK3PXP".to_string(),
            credential_data: CredentialData::Federated {
                provider_id: "otp".to_string(),
                provider_type: "otp".to_string(),
            },
            temporary: false,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            webauthn_credential_id: None,
        };
        let rec_cred = Credential {
            id: Uuid::new_v4(),
            salt: Some("salt".to_string()),
            credential_type: CredentialType::RecoveryCode,
            user_id: user.id,
            user_label: None,
            secret_data: "hashed-recovery".to_string(),
            credential_data: CredentialData::new_hash(1, "argon2".to_string()),
            temporary: false,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            webauthn_credential_id: None,
        };
        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_get_credentials_by_user_id()
            .returning(move |_| {
                let creds = vec![otp_cred.clone(), rec_cred.clone()];
                Box::pin(async move { Ok(creds) })
            });
        Arc::get_mut(&mut builder.recovery_code_repo)
            .unwrap()
            .expect_verify()
            .times(1)
            .returning(|_, _, _, _, _| Box::pin(async { Ok(false) }));

        let result = builder
            .build()
            .burn_recovery_code(
                Identity::User(user),
                BurnRecoveryCodeInput {
                    realm_name: realm.name.clone(),
                    session_code: session_code.to_string(),
                    webapp_base_url: TEST_WEBAPP_URL.to_string(),
                    format: "b32-split-4".to_string(),
                    code: "yyyy-yyyy-yyyy-yyyy".to_string(),
                },
            )
            .await;

        assert!(
            matches!(result, Err(CoreError::RecoveryCodeBurnError(_))),
            "an invalid recovery code must return RecoveryCodeBurnError while counting toward lockout"
        );
    }

    #[tokio::test]
    async fn burn_recovery_code_resets_lockout_counters_on_success() {
        let realm = create_test_realm_with_name("test-realm");
        let mut user = create_test_user_with_email(&realm, "user@example.com");
        user.failed_login_attempts = 2;
        user.consecutive_lockouts = 1;
        let session_code = Uuid::new_v4();
        let mut session = auth_session_with_challenge_issued_at(&realm, session_code, None);
        session.user_id = Some(user.id);
        session.authenticated = true;

        let mut builder = TridentTestBuilder::new();
        let resolved_realm = realm.clone();
        Arc::get_mut(&mut builder.realm_repo)
            .unwrap()
            .expect_get_by_name()
            .returning(move |_| {
                let r = resolved_realm.clone();
                Box::pin(async move { Ok(Some(r)) })
            });
        let settings = create_test_realm_setting(realm.id, false);
        Arc::get_mut(&mut builder.realm_repo)
            .unwrap()
            .expect_get_realm_settings()
            .returning(move |_| {
                let s = settings.clone();
                Box::pin(async move { Ok(Some(s)) })
            });
        let session_for_lookup = session.clone();
        Arc::get_mut(&mut builder.auth_session_repo)
            .unwrap()
            .expect_get_by_session_code()
            .returning(move |_| {
                let s = session_for_lookup.clone();
                Box::pin(async move { Ok(Unscoped::new(s)) })
            });
        Arc::get_mut(&mut builder.auth_session_repo)
            .unwrap()
            .expect_record_verified_factor()
            .returning(|_, _| Box::pin(async { Ok(()) }));

        let user_id = user.id;
        let reset_user = create_test_user_with_email(&realm, "user@example.com");
        let mut clean_user = reset_user;
        clean_user.id = user_id;
        let dirty_user = user.clone();
        let calls = Arc::new(Mutex::new(0usize));
        let calls_ref = Arc::clone(&calls);
        Arc::get_mut(&mut builder.user_repo)
            .unwrap()
            .expect_get_by_id()
            .returning(move |_| {
                let mut count = calls_ref.lock().unwrap();
                *count += 1;
                let returned = if *count == 1 {
                    dirty_user.clone()
                } else {
                    clean_user.clone()
                };
                Box::pin(async move { Ok(Unscoped::new(returned)) })
            });
        Arc::get_mut(&mut builder.user_repo)
            .unwrap()
            .expect_reset_failed_login_attempts()
            .withf(move |uid| *uid == user_id)
            .times(1)
            .returning(|_| Box::pin(async { Ok(()) }));

        let otp_cred = Credential {
            id: Uuid::new_v4(),
            salt: None,
            credential_type: CredentialType::Otp,
            user_id: user.id,
            user_label: None,
            secret_data: "JBSWY3DPEHPK3PXP".to_string(),
            credential_data: CredentialData::Federated {
                provider_id: "otp".to_string(),
                provider_type: "otp".to_string(),
            },
            temporary: false,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            webauthn_credential_id: None,
        };
        let rec_cred = Credential {
            id: Uuid::new_v4(),
            salt: Some("salt".to_string()),
            credential_type: CredentialType::RecoveryCode,
            user_id: user.id,
            user_label: None,
            secret_data: "hashed-recovery".to_string(),
            credential_data: CredentialData::new_hash(1, "argon2".to_string()),
            temporary: false,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            webauthn_credential_id: None,
        };
        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_get_credentials_by_user_id()
            .returning(move |_| {
                let creds = vec![otp_cred.clone(), rec_cred.clone()];
                Box::pin(async move { Ok(creds) })
            });
        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_delete_by_id()
            .times(1)
            .returning(|_, _| Box::pin(async { Ok(()) }));
        Arc::get_mut(&mut builder.recovery_code_repo)
            .unwrap()
            .expect_verify()
            .times(1)
            .returning(|_, _, _, _, _| Box::pin(async { Ok(true) }));
        Arc::get_mut(&mut builder.user_required_action_repo)
            .unwrap()
            .expect_get_required_actions()
            .returning(|_| Box::pin(async { Ok(Vec::new()) }));
        Arc::get_mut(&mut builder.user_role_repo)
            .unwrap()
            .expect_get_user_roles()
            .returning(|_| Box::pin(async { Ok(Vec::new()) }));
        expect_authorization_code(&mut builder, session.clone());

        let result = builder
            .build()
            .burn_recovery_code(
                Identity::User(user),
                BurnRecoveryCodeInput {
                    realm_name: realm.name.clone(),
                    session_code: session_code.to_string(),
                    webapp_base_url: TEST_WEBAPP_URL.to_string(),
                    format: "b32-split-4".to_string(),
                    code: "yyyy-yyyy-yyyy-yyyy".to_string(),
                },
            )
            .await;

        assert!(
            result.is_ok(),
            "burning a valid recovery code must succeed and reset lockout counters"
        );
    }

    #[tokio::test]
    async fn burn_recovery_code_skips_lockout_increment_when_realm_settings_fail() {
        let realm = create_test_realm_with_name("test-realm");
        let user = create_test_user_with_email(&realm, "user@example.com");
        let session_code = Uuid::new_v4();
        let mut session = auth_session_with_challenge_issued_at(&realm, session_code, None);
        session.user_id = Some(user.id);
        session.authenticated = true;

        let mut builder = TridentTestBuilder::new();
        let resolved_realm = realm.clone();
        Arc::get_mut(&mut builder.realm_repo)
            .unwrap()
            .expect_get_by_name()
            .returning(move |_| {
                let r = resolved_realm.clone();
                Box::pin(async move { Ok(Some(r)) })
            });
        Arc::get_mut(&mut builder.realm_repo)
            .unwrap()
            .expect_get_realm_settings()
            .times(1)
            .returning(|_| Box::pin(async { Err(CoreError::InternalServerError) }));
        Arc::get_mut(&mut builder.auth_session_repo)
            .unwrap()
            .expect_get_by_session_code()
            .returning(move |_| {
                let s = session.clone();
                Box::pin(async move { Ok(Unscoped::new(s)) })
            });
        let stored_user = user.clone();
        Arc::get_mut(&mut builder.user_repo)
            .unwrap()
            .expect_get_by_id()
            .returning(move |_| {
                let u = stored_user.clone();
                Box::pin(async move { Ok(Unscoped::new(u)) })
            });
        Arc::get_mut(&mut builder.user_repo)
            .unwrap()
            .expect_increment_failed_login_attempts()
            .times(0);

        let otp_cred = Credential {
            id: Uuid::new_v4(),
            salt: None,
            credential_type: CredentialType::Otp,
            user_id: user.id,
            user_label: None,
            secret_data: "JBSWY3DPEHPK3PXP".to_string(),
            credential_data: CredentialData::Federated {
                provider_id: "otp".to_string(),
                provider_type: "otp".to_string(),
            },
            temporary: false,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            webauthn_credential_id: None,
        };
        let rec_cred = Credential {
            id: Uuid::new_v4(),
            salt: Some("salt".to_string()),
            credential_type: CredentialType::RecoveryCode,
            user_id: user.id,
            user_label: None,
            secret_data: "hashed-recovery".to_string(),
            credential_data: CredentialData::new_hash(1, "argon2".to_string()),
            temporary: false,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            webauthn_credential_id: None,
        };
        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_get_credentials_by_user_id()
            .returning(move |_| {
                let creds = vec![otp_cred.clone(), rec_cred.clone()];
                Box::pin(async move { Ok(creds) })
            });
        Arc::get_mut(&mut builder.recovery_code_repo)
            .unwrap()
            .expect_verify()
            .times(1)
            .returning(|_, _, _, _, _| Box::pin(async { Ok(false) }));

        let result = builder
            .build()
            .burn_recovery_code(
                Identity::User(user),
                BurnRecoveryCodeInput {
                    realm_name: realm.name.clone(),
                    session_code: session_code.to_string(),
                    webapp_base_url: TEST_WEBAPP_URL.to_string(),
                    format: "b32-split-4".to_string(),
                    code: "yyyy-yyyy-yyyy-yyyy".to_string(),
                },
            )
            .await;

        assert!(
            matches!(result, Err(CoreError::RecoveryCodeBurnError(_))),
            "a settings lookup failure must not fall back to default lockout increments"
        );
    }

    #[tokio::test]
    async fn burn_recovery_code_completes_when_lockout_reset_fails_after_burning_code() {
        let realm = create_test_realm_with_name("test-realm");
        let mut user = create_test_user_with_email(&realm, "user@example.com");
        user.failed_login_attempts = 2;
        user.consecutive_lockouts = 1;
        let session_code = Uuid::new_v4();
        let mut session = auth_session_with_challenge_issued_at(&realm, session_code, None);
        session.user_id = Some(user.id);
        session.authenticated = true;

        let mut builder = TridentTestBuilder::new();
        let resolved_realm = realm.clone();
        Arc::get_mut(&mut builder.realm_repo)
            .unwrap()
            .expect_get_by_name()
            .returning(move |_| {
                let r = resolved_realm.clone();
                Box::pin(async move { Ok(Some(r)) })
            });
        let settings = create_test_realm_setting(realm.id, false);
        Arc::get_mut(&mut builder.realm_repo)
            .unwrap()
            .expect_get_realm_settings()
            .returning(move |_| {
                let s = settings.clone();
                Box::pin(async move { Ok(Some(s)) })
            });
        let session_for_lookup = session.clone();
        Arc::get_mut(&mut builder.auth_session_repo)
            .unwrap()
            .expect_get_by_session_code()
            .returning(move |_| {
                let s = session_for_lookup.clone();
                Box::pin(async move { Ok(Unscoped::new(s)) })
            });
        Arc::get_mut(&mut builder.auth_session_repo)
            .unwrap()
            .expect_record_verified_factor()
            .returning(|_, _| Box::pin(async { Ok(()) }));

        let user_id = user.id;
        let stored_user = user.clone();
        Arc::get_mut(&mut builder.user_repo)
            .unwrap()
            .expect_get_by_id()
            .returning(move |_| {
                let u = stored_user.clone();
                Box::pin(async move { Ok(Unscoped::new(u)) })
            });
        Arc::get_mut(&mut builder.user_repo)
            .unwrap()
            .expect_reset_failed_login_attempts()
            .withf(move |uid| *uid == user_id)
            .times(2)
            .returning(|_| Box::pin(async { Err(CoreError::InternalServerError) }));

        let otp_cred = Credential {
            id: Uuid::new_v4(),
            salt: None,
            credential_type: CredentialType::Otp,
            user_id: user.id,
            user_label: None,
            secret_data: "JBSWY3DPEHPK3PXP".to_string(),
            credential_data: CredentialData::Federated {
                provider_id: "otp".to_string(),
                provider_type: "otp".to_string(),
            },
            temporary: false,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            webauthn_credential_id: None,
        };
        let rec_cred = Credential {
            id: Uuid::new_v4(),
            salt: Some("salt".to_string()),
            credential_type: CredentialType::RecoveryCode,
            user_id: user.id,
            user_label: None,
            secret_data: "hashed-recovery".to_string(),
            credential_data: CredentialData::new_hash(1, "argon2".to_string()),
            temporary: false,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            webauthn_credential_id: None,
        };
        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_get_credentials_by_user_id()
            .returning(move |_| {
                let creds = vec![otp_cred.clone(), rec_cred.clone()];
                Box::pin(async move { Ok(creds) })
            });
        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_delete_by_id()
            .times(1)
            .returning(|_, _| Box::pin(async { Ok(()) }));
        Arc::get_mut(&mut builder.recovery_code_repo)
            .unwrap()
            .expect_verify()
            .times(1)
            .returning(|_, _, _, _, _| Box::pin(async { Ok(true) }));
        Arc::get_mut(&mut builder.user_required_action_repo)
            .unwrap()
            .expect_get_required_actions()
            .returning(|_| Box::pin(async { Ok(Vec::new()) }));
        Arc::get_mut(&mut builder.user_role_repo)
            .unwrap()
            .expect_get_user_roles()
            .returning(|_| Box::pin(async { Ok(Vec::new()) }));
        expect_authorization_code(&mut builder, session.clone());

        let result = builder
            .build()
            .burn_recovery_code(
                Identity::User(user),
                BurnRecoveryCodeInput {
                    realm_name: realm.name.clone(),
                    session_code: session_code.to_string(),
                    webapp_base_url: TEST_WEBAPP_URL.to_string(),
                    format: "b32-split-4".to_string(),
                    code: "yyyy-yyyy-yyyy-yyyy".to_string(),
                },
            )
            .await;

        assert!(
            result.is_ok(),
            "burning a valid recovery code must still complete login when lockout reset fails"
        );
    }

    #[tokio::test]
    async fn login_actions_refuse_locked_accounts_before_mutating_state() {
        let realm = create_test_realm_with_name("test-realm");
        let mut locked = create_test_user_with_email(&realm, "locked@example.com");
        locked.locked_until = Some(Utc::now() + Duration::minutes(10));

        // 1. update_password must not hash, write credentials, or revoke sessions
        {
            let mut builder = TridentTestBuilder::new();
            let r = realm.clone();
            Arc::get_mut(&mut builder.realm_repo)
                .unwrap()
                .expect_get_by_name()
                .returning(move |_| {
                    let r = r.clone();
                    Box::pin(async move { Ok(Some(r)) })
                });
            let u = locked.clone();
            Arc::get_mut(&mut builder.user_repo)
                .unwrap()
                .expect_get_by_id()
                .returning(move |_| {
                    let u = u.clone();
                    Box::pin(async move { Ok(Unscoped::new(u)) })
                });
            Arc::get_mut(&mut builder.credential_repo)
                .unwrap()
                .expect_set_password_credential()
                .never();
            Arc::get_mut(&mut builder.token_revocation)
                .unwrap()
                .expect_revoke_all_user_access()
                .never();

            let err = builder
                .build()
                .update_password(
                    Identity::User(locked.clone()),
                    UpdatePasswordInput {
                        realm_name: realm.name.clone(),
                        session_code: Uuid::new_v4().to_string(),
                        webapp_base_url: TEST_WEBAPP_URL.to_string(),
                        value: "Str0ng!P@ssword#2024".to_string(),
                        second_factor_verified: false,
                    },
                )
                .await
                .unwrap_err();
            assert!(matches!(err, CoreError::AccountLocked));
        }

        // 2. setup_otp must not start enrollment
        {
            let mut builder = TridentTestBuilder::new();
            let u = locked.clone();
            Arc::get_mut(&mut builder.user_repo)
                .unwrap()
                .expect_get_by_id()
                .returning(move |_| {
                    let u = u.clone();
                    Box::pin(async move { Ok(Unscoped::new(u)) })
                });
            Arc::get_mut(&mut builder.otp_enrollment_repo)
                .unwrap()
                .expect_start_enrollment()
                .never();

            let result = builder
                .build()
                .setup_otp(
                    Identity::User(locked.clone()),
                    SetupOtpInput {
                        issuer: "https://idp.example".to_string(),
                    },
                )
                .await;
            assert!(matches!(result, Err(CoreError::AccountLocked)));
        }

        // 3. verify_otp must not consume enrollment or mutate OTP credentials
        {
            let mut builder = TridentTestBuilder::new();
            let r = realm.clone();
            Arc::get_mut(&mut builder.realm_repo)
                .unwrap()
                .expect_get_by_name()
                .returning(move |_| {
                    let r = r.clone();
                    Box::pin(async move { Ok(Some(r)) })
                });
            let u = locked.clone();
            Arc::get_mut(&mut builder.user_repo)
                .unwrap()
                .expect_get_by_id()
                .returning(move |_| {
                    let u = u.clone();
                    Box::pin(async move { Ok(Unscoped::new(u)) })
                });
            Arc::get_mut(&mut builder.otp_enrollment_repo)
                .unwrap()
                .expect_consume_enrollment()
                .never();
            Arc::get_mut(&mut builder.credential_repo)
                .unwrap()
                .expect_create_custom_credential()
                .never();

            let result = builder
                .build()
                .verify_otp(
                    Identity::User(locked.clone()),
                    VerifyOtpInput {
                        realm_name: realm.name.clone(),
                        session_code: Uuid::new_v4().to_string(),
                        webapp_base_url: TEST_WEBAPP_URL.to_string(),
                        code: "123456".to_string(),
                        label: Some("phone".to_string()),
                        second_factor_verified: false,
                    },
                )
                .await;
            assert!(matches!(result, Err(CoreError::AccountLocked)));
        }

        // 4. webauthn_public_key_create must not mutate credentials or required actions
        {
            let mut builder = TridentTestBuilder::new();
            let u = locked.clone();
            Arc::get_mut(&mut builder.user_repo)
                .unwrap()
                .expect_get_by_id()
                .returning(move |_| {
                    let u = u.clone();
                    Box::pin(async move { Ok(Unscoped::new(u)) })
                });
            Arc::get_mut(&mut builder.credential_repo)
                .unwrap()
                .expect_create_webauthn_credential()
                .never();
            Arc::get_mut(&mut builder.user_required_action_repo)
                .unwrap()
                .expect_remove_required_action()
                .never();

            let result = builder
                .build()
                .webauthn_public_key_create(
                    Identity::User(locked.clone()),
                    webauthn_create_input(Uuid::new_v4()),
                )
                .await;
            assert!(matches!(result, Err(CoreError::AccountLocked)));
        }
    }

    #[tokio::test]
    async fn verify_magic_link_and_passkey_reset_lockout_counters_on_success() {
        // 1. Magic link login resets non-zero failure/lockout counters
        {
            let realm = create_test_realm_with_name("test-realm");
            let mut user = create_test_user_with_email(&realm, "magic@example.com");
            user.failed_login_attempts = 2;
            user.consecutive_lockouts = 1;
            let user_id = user.id;

            let MagicLinkFixture {
                mut builder,
                token_id,
                session,
            } = magic_link_fixture(&realm, &user);

            expect_pending_step_lookups(
                &mut builder,
                user,
                Vec::new(),
                create_test_realm_setting(realm.id, false),
            );
            Arc::get_mut(&mut builder.user_repo)
                .unwrap()
                .expect_reset_failed_login_attempts()
                .withf(move |uid| *uid == user_id)
                .times(1)
                .returning(|_| Box::pin(async { Ok(()) }));
            Arc::get_mut(&mut builder.magic_link_repo)
                .unwrap()
                .expect_delete_by_token_id()
                .times(1)
                .returning(|_| Box::pin(async { Ok(()) }));
            expect_authorization_code(&mut builder, session.clone());

            let result = builder
                .build()
                .verify_magic_link(VerifyMagicLinkInput {
                    webapp_base_url: TEST_WEBAPP_URL.to_string(),
                    browser_session: Some(session.id),
                    magic_token_id: token_id,
                    magic_token: "raw_token".to_string(),
                })
                .await;
            assert!(result.is_ok(), "magic link login must succeed: {result:?}");
        }

        // 2. Passkey login resets non-zero failure/lockout counters
        {
            let realm = create_test_realm_with_name("passkey-reset-realm");
            let mut owner = create_test_user_with_email(&realm, "passkey@example.com");
            owner.failed_login_attempts = 3;
            owner.consecutive_lockouts = 1;
            let owner_id = owner.id;

            let PasskeyAssertionFixture {
                mut builder,
                session_code,
                session,
                credential_id,
                credential,
                assertion,
            } = passkey_assertion_fixture(&realm, owner_id);

            let expected_credential_id = credential_id.clone();
            let stored = stored_passkey_credential(owner_id, credential);
            Arc::get_mut(&mut builder.credential_repo)
                .unwrap()
                .expect_get_webauthn_credential_by_credential_id_and_user()
                .withf(move |cid, u| {
                    cid == expected_credential_id.as_slice() && u.get().id == owner_id
                })
                .returning(move |_, _| {
                    let c = stored.clone();
                    Box::pin(async move { Ok(Some(c)) })
                });
            expect_pending_step_lookups(
                &mut builder,
                owner,
                Vec::new(),
                create_test_realm_setting(realm.id, false),
            );
            Arc::get_mut(&mut builder.user_repo)
                .unwrap()
                .expect_reset_failed_login_attempts()
                .withf(move |uid| *uid == owner_id)
                .times(1)
                .returning(|_| Box::pin(async { Ok(()) }));
            expect_authorization_code(&mut builder, session.clone());

            let result = builder
                .build()
                .passkey_authenticate(PasskeyAuthenticateInput {
                    webapp_base_url: TEST_WEBAPP_URL.to_string(),
                    realm_name: realm.name.clone(),
                    session_code: session_code.to_string(),
                    rp_info: passkey_rp_info(),
                    credential: assertion,
                    remember_me: false,
                })
                .await;
            assert!(result.is_ok(), "passkey login must succeed");
        }
    }
}
