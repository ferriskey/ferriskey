use chrono::{DateTime, Duration, Utc};
use ferriskey_domain::client::redirect_uri_matching::redirect_uri_matches_any;
use ferriskey_domain::realm::scope::Scoped;
use tracing::{debug, error, warn};
use uuid::Uuid;

use crate::domain::authentication::assurance::{AuthenticationFactor, FactorUse};
use crate::domain::authentication::entities::WebAuthnChallenge;
use crate::domain::authentication::ports::SsoSessionPort;
use crate::domain::client::ports::{ClientRepository, RedirectUriRepository};
use crate::domain::common::entities::app_errors::CoreError;
use crate::domain::common::generate_random_token;
use crate::domain::credential::entities::{Credential, CredentialType};
use crate::domain::credential::ports::CredentialRepository;
use crate::domain::crypto::HasherRepository;
use crate::domain::password_policy::entity::PasswordPolicy;
use crate::domain::password_policy::repository::PasswordPolicyRepository;
use crate::domain::password_policy::service::violations_to_core_error;
use crate::domain::password_policy::validator;
use crate::domain::realm::entities::RealmScope;
use crate::domain::realm::ports::RealmRepository;
use crate::domain::seawatch::entities::{ActorType, EventStatus, SecurityEvent, SecurityEventType};
use crate::domain::seawatch::ports::SecurityEventRepository;
use crate::domain::session::ports::TokenRevocationPort;
use crate::domain::trident::entities::{ActionToken, TotpSecret};
use crate::domain::trident::login_mail::is_pending_token_hash;
use crate::domain::trident::ports::{
    ActionTokenRepository, LoginMailOutbox, OtpEnrollmentRepository, PasswordResetTokenRepository,
    SetupOtpOutput, WebAuthnPublicKeyCreateOptionsOutput,
};
use crate::domain::trident::services::{
    build_webauthn_client, generate_otpauth_uri, generate_secret, verify as verify_totp,
};
use crate::domain::user::entities::{RequiredAction, RequiredActionError, User};
use crate::domain::user::ports::{UserPolicy, UserRepository, UserRequiredActionRepository};
use crate::domain::user::value_objects::EmailReconciliation;

use super::{
    ExecuteActionSetupOtpInput, ExecuteActionUpdatePasswordInput, ExecuteActionVerifyOtpInput,
    ExecuteActionWebAuthnCreateInput, ExecuteActionWebAuthnOptionsInput, ExecuteActionsProgress,
    ExecuteActionsServiceImpl, ExecuteActionsStatus, ExecuteActionsStatusInput,
    OTP_ENROLLMENT_TTL_MINUTES, StartExecuteActionsInput, WEBAUTHN_CHALLENGE_TTL_MINUTES,
};

const MAX_OTP_LABEL_CHARS: usize = 255;

fn completed_actions_for(
    requested: &[RequiredAction],
    remaining: &[RequiredAction],
) -> Vec<RequiredAction> {
    requested
        .iter()
        .filter(|action| !remaining.contains(action))
        .cloned()
        .collect()
}

fn is_action_already_satisfied(
    action: &RequiredAction,
    user: &User,
    credentials: &[Credential],
    user_required_actions: &[RequiredAction],
    token_created_at: DateTime<Utc>,
) -> bool {
    match action {
        RequiredAction::VerifyEmail => {
            user.email_verified && !user_required_actions.contains(&RequiredAction::VerifyEmail)
        }
        RequiredAction::UpdatePassword => {
            !user_required_actions.contains(&RequiredAction::UpdatePassword)
                && credentials.iter().any(|cred| {
                    cred.credential_type == CredentialType::Password
                        && !cred.temporary
                        && cred.updated_at > token_created_at
                })
        }
        RequiredAction::ConfigureOtp => {
            !user_required_actions.contains(&RequiredAction::ConfigureOtp)
                && credentials
                    .iter()
                    .any(|cred| cred.credential_type == CredentialType::Otp)
        }
        RequiredAction::ConfigurePasskey => {
            !user_required_actions.contains(&RequiredAction::ConfigurePasskey)
                && credentials
                    .iter()
                    .any(|cred| cred.credential_type == CredentialType::WebAuthnPublicKeyCredential)
        }
    }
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
    async fn load_active_execution(
        &self,
        realm_name: &str,
        token_id: Uuid,
        execution_token: &str,
    ) -> Result<(RealmScope, ActionToken, Scoped<User>), CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), realm_name).await?;

        let action_token = self
            .action_token_repository
            .get_by_token_id(token_id)
            .await?
            .filter(|tok| tok.realm_id == Uuid::from(scope.id()))
            .ok_or(CoreError::ActionTokenExpired)?;

        if action_token.is_expired() || !action_token.is_consumed() || action_token.is_completed() {
            return Err(CoreError::ActionTokenExpired);
        }

        let Some(execution_hash) = action_token.execution_token_hash.as_deref() else {
            return Err(CoreError::ActionTokenExpired);
        };

        let valid = self
            .hasher_repository
            .verify_magic_token(execution_token, execution_hash)
            .await
            .map_err(|_| CoreError::InternalServerError)?;
        if !valid {
            return Err(CoreError::InvalidActionToken);
        }

        let user = self
            .user_repository
            .get_by_id(action_token.user_id)
            .await?
            .in_realm(&scope)?;

        if !user.get().enabled || user.get().email.as_deref() != Some(action_token.email.as_str()) {
            return Err(CoreError::ActionTokenExpired);
        }

        Ok((scope, action_token, user))
    }

    async fn remove_required_action_if_present(
        &self,
        user_id: Uuid,
        action: RequiredAction,
    ) -> Result<(), CoreError> {
        match self
            .user_required_action_repository
            .remove_required_action(user_id, action.clone())
            .await
        {
            Ok(()) | Err(RequiredActionError::NotFound) => Ok(()),
            Err(err) => {
                error!(
                    user_id = %user_id,
                    action = %action,
                    error = ?err,
                    "Failed to remove required action after execute-actions step"
                );
                Err(CoreError::InternalServerError)
            }
        }
    }

    async fn resolve_completion_redirect_url(
        &self,
        scope: &RealmScope,
        action_token: &ActionToken,
        webapp_base_url: &str,
    ) -> String {
        let account_url = format!(
            "{}/realms/{}/account",
            webapp_base_url.trim_end_matches('/'),
            scope.name()
        );

        let (Some(client_uuid), Some(redirect_uri)) =
            (action_token.client_id, action_token.redirect_uri.as_deref())
        else {
            return account_url;
        };

        let client_ok = self
            .client_repository
            .get_by_id(scope.id(), client_uuid)
            .await
            .ok()
            .and_then(|c| c.in_realm(scope).ok())
            .map(|c| c.into_inner())
            .is_some_and(|c| c.enabled);

        if !client_ok {
            return account_url;
        }

        let enabled_uris = match self
            .redirect_uri_repository
            .get_enabled_by_client_id(client_uuid)
            .await
        {
            Ok(uris) => uris,
            Err(_) => return account_url,
        };

        if redirect_uri_matches_any(enabled_uris.iter().map(|u| u.value.as_str()), redirect_uri) {
            redirect_uri.to_string()
        } else {
            account_url
        }
    }

    async fn fulfill_verify_email_step(
        &self,
        scope: &RealmScope,
        user_scoped: &Scoped<User>,
        expected_email: &str,
    ) -> Result<User, CoreError> {
        let user = if !user_scoped.get().email_verified {
            let updated = self
                .user_repository
                .reconcile_email(
                    user_scoped,
                    EmailReconciliation::VerifyEnabledMatching {
                        email: expected_email.to_string(),
                    },
                )
                .await?;

            if !updated.enabled
                || !updated
                    .email
                    .as_deref()
                    .is_some_and(|e| e.eq_ignore_ascii_case(expected_email))
                || !updated.email_verified
            {
                return Err(CoreError::ActionTokenExpired);
            }

            let verified_event = SecurityEvent::new(
                scope.id(),
                SecurityEventType::UserEmailVerified,
                EventStatus::Success,
                updated.id,
            )
            .with_actor(updated.id, ActorType::User)
            .with_target(
                "user".to_string(),
                updated.id,
                Some(updated.username.clone()),
            );
            let _ = self
                .security_event_repository
                .store_event(verified_event)
                .await;
            updated
        } else {
            user_scoped.get().clone()
        };

        self.remove_required_action_if_present(user.id, RequiredAction::VerifyEmail)
            .await?;

        Ok(user)
    }

    async fn finish_completed_action_flow(
        &self,
        scope: &RealmScope,
        action_token: &ActionToken,
        user: &User,
        webapp_base_url: &str,
    ) -> Result<ExecuteActionsProgress, CoreError> {
        // Open an SSO session explicitly tagged with the email-link factor so
        // its `acr` stays at LevelOfAssurance::EmailLink ("0") and `amr` records
        // `email_link`. Applications requiring higher assurance will step up
        // instead of treating the email link as a full interactive login.
        let sso_session = self
            .sso_session
            .open_for_action_link(
                scope,
                user.id,
                action_token.client_id,
                vec![FactorUse::now(AuthenticationFactor::EmailLink)],
            )
            .await?;

        let redirect_url = self
            .resolve_completion_redirect_url(scope, action_token, webapp_base_url)
            .await;

        let event = SecurityEvent::new(
            scope.id(),
            SecurityEventType::RequiredActionsCompleted,
            EventStatus::Success,
            user.id,
        )
        .with_actor(user.id, ActorType::User)
        .with_target("user".to_string(), user.id, Some(user.username.clone()))
        .with_details(serde_json::json!({
            "actions": action_token.actions,
            "redirect_uri": redirect_url,
            "client_id": action_token.client_id.map(|id| id.to_string()),
        }));

        if let Err(err) = self.security_event_repository.store_event(event).await {
            warn!(user_id = %user.id, "Failed to record required_actions_completed event: {err:?}");
        }

        Ok(ExecuteActionsProgress::Completed {
            redirect_url,
            completed_actions: action_token.actions.clone(),
            sso_session,
        })
    }

    async fn complete_action_flow(
        &self,
        scope: &RealmScope,
        action_token: &ActionToken,
        user: &User,
        webapp_base_url: &str,
    ) -> Result<ExecuteActionsProgress, CoreError> {
        let now = Utc::now();
        let completed = self
            .action_token_repository
            .complete_execution(action_token.token_id, now)
            .await?;

        if !completed {
            return Err(CoreError::ActionTokenExpired);
        }

        self.finish_completed_action_flow(scope, action_token, user, webapp_base_url)
            .await
    }

    async fn advance_after_step(
        &self,
        scope: &RealmScope,
        action_token: &ActionToken,
        user_scoped: &Scoped<User>,
        webapp_base_url: &str,
    ) -> Result<ExecuteActionsProgress, CoreError> {
        let mut next_remaining: Vec<RequiredAction> = action_token
            .remaining_actions
            .iter()
            .skip(1)
            .cloned()
            .collect();

        let mut verify_email_due = false;
        while next_remaining.first() == Some(&RequiredAction::VerifyEmail) {
            next_remaining.remove(0);
            verify_email_due = true;
        }

        let user = if verify_email_due {
            self.fulfill_verify_email_step(scope, user_scoped, &action_token.email)
                .await?
        } else {
            user_scoped.get().clone()
        };

        if next_remaining.is_empty() {
            let now = Utc::now();
            let completed = self
                .action_token_repository
                .complete_execution(action_token.token_id, now)
                .await?;
            if !completed {
                return Err(CoreError::ActionTokenExpired);
            }

            return self
                .finish_completed_action_flow(scope, action_token, &user, webapp_base_url)
                .await;
        }

        let updated = self
            .action_token_repository
            .update_remaining_actions(
                action_token.token_id,
                &action_token.remaining_actions,
                &next_remaining,
            )
            .await?;
        if !updated {
            return Err(CoreError::ActionTokenExpired);
        }

        let completed_actions = completed_actions_for(&action_token.actions, &next_remaining);

        Ok(ExecuteActionsProgress::Pending {
            token_id: action_token.token_id,
            execution_token: None,
            email: action_token.email.clone(),
            current_action: next_remaining[0].clone(),
            remaining_actions: next_remaining,
            completed_actions,
            expires_at: action_token.expires_at,
        })
    }

    pub(super) async fn start_execute_actions_flow(
        &self,
        input: StartExecuteActionsInput,
    ) -> Result<ExecuteActionsProgress, CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;
        let now = Utc::now();

        let action_token = self
            .action_token_repository
            .get_by_token_id(input.token_id)
            .await?
            .filter(|tok| tok.realm_id == Uuid::from(scope.id()))
            .ok_or(CoreError::ActionTokenExpired)?;

        if action_token.is_expired()
            || is_pending_token_hash(&action_token.token_hash)
            || action_token.is_consumed()
            || action_token.is_completed()
        {
            return Err(CoreError::ActionTokenExpired);
        }

        let valid = self
            .hasher_repository
            .verify_magic_token(&input.token, &action_token.token_hash)
            .await
            .map_err(|_| CoreError::InternalServerError)?;
        if !valid {
            return Err(CoreError::InvalidActionToken);
        }

        let user_scoped = self
            .user_repository
            .get_by_id(action_token.user_id)
            .await?
            .in_realm(&scope)?;

        if !user_scoped.get().enabled
            || user_scoped.get().email.as_deref() != Some(action_token.email.as_str())
        {
            return Err(CoreError::ActionTokenExpired);
        }

        let credentials = self
            .credential_repository
            .get_credentials_by_user_id(user_scoped.get().id)
            .await
            .map_err(|_| CoreError::GetUserCredentialsError)?;

        let user_required_actions = self
            .user_required_action_repository
            .get_required_actions(user_scoped.get().id)
            .await
            .map_err(|_| CoreError::InternalServerError)?;

        let mut should_verify_email = false;
        let mut remaining_actions = Vec::new();
        for action in &action_token.actions {
            if is_action_already_satisfied(
                action,
                user_scoped.get(),
                &credentials,
                &user_required_actions,
                action_token.created_at,
            ) {
                continue;
            }

            // Only auto-complete VerifyEmail during `start` when it is at the
            // front of the remaining queue so earlier actions (e.g.
            // `["update_password", "verify_email"]`) run before verification.
            if *action == RequiredAction::VerifyEmail && remaining_actions.is_empty() {
                should_verify_email = true;
                continue;
            }

            remaining_actions.push(action.clone());
        }

        let (execution_token, execution_token_hash) = if remaining_actions.is_empty() {
            (None, None)
        } else {
            let raw = generate_random_token();
            let hashed = self
                .hasher_repository
                .hash_magic_token(&raw)
                .await
                .map_err(|_| CoreError::InternalServerError)?;
            (Some(raw), Some(hashed.hash))
        };

        // Atomically claim the single-use email link BEFORE mutating any user state.
        let consumed = self
            .action_token_repository
            .consume_link(
                action_token.token_id,
                now,
                &remaining_actions,
                execution_token_hash,
            )
            .await?;
        if !consumed {
            return Err(CoreError::ActionTokenExpired);
        }

        let user = if should_verify_email {
            self.fulfill_verify_email_step(&scope, &user_scoped, &action_token.email)
                .await?
        } else {
            user_scoped.into_inner()
        };

        if remaining_actions.is_empty() {
            return self
                .complete_action_flow(&scope, &action_token, &user, &input.webapp_base_url)
                .await;
        }

        let completed_actions = completed_actions_for(&action_token.actions, &remaining_actions);

        Ok(ExecuteActionsProgress::Pending {
            token_id: action_token.token_id,
            execution_token,
            email: action_token.email,
            current_action: remaining_actions[0].clone(),
            remaining_actions,
            completed_actions,
            expires_at: action_token.expires_at,
        })
    }

    pub(super) async fn get_execute_actions_status_flow(
        &self,
        input: ExecuteActionsStatusInput,
    ) -> Result<ExecuteActionsStatus, CoreError> {
        let (_scope, action_token, _user) = self
            .load_active_execution(&input.realm_name, input.token_id, &input.execution_token)
            .await?;

        let current_action = action_token
            .remaining_actions
            .first()
            .cloned()
            .ok_or(CoreError::ActionTokenExpired)?;
        let completed_actions =
            completed_actions_for(&action_token.actions, &action_token.remaining_actions);

        Ok(ExecuteActionsStatus {
            email: action_token.email,
            current_action,
            remaining_actions: action_token.remaining_actions,
            completed_actions,
            expires_at: action_token.expires_at,
        })
    }

    pub(super) async fn execute_action_update_password_flow(
        &self,
        input: ExecuteActionUpdatePasswordInput,
    ) -> Result<ExecuteActionsProgress, CoreError> {
        let (scope, action_token, user) = self
            .load_active_execution(&input.realm_name, input.token_id, &input.execution_token)
            .await?;

        if action_token.remaining_actions.first() != Some(&RequiredAction::UpdatePassword) {
            return Err(CoreError::InvalidActionEmailRequest(
                "update_password is not the current pending action".to_string(),
            ));
        }

        let policy = self
            .password_policy_repository
            .find_by_realm_id(scope.id().into())
            .await?
            .unwrap_or_else(|| PasswordPolicy::default(scope.id().into()));

        let email_local = user
            .get()
            .email
            .as_deref()
            .and_then(|e| e.split('@').next())
            .map(str::to_string);

        validator::validate(
            &input.new_password,
            &policy,
            Some(user.get().username.as_str()),
            email_local.as_deref(),
        )
        .map_err(violations_to_core_error)?;

        let hash_result = self
            .hasher_repository
            .hash_password(&input.new_password)
            .await
            .map_err(|_| CoreError::InternalServerError)?;

        // Store the new password flagged temporary until old sessions and reset
        // tokens have been cleared; if revocation fails, retrying repeats the
        // full path instead of silently leaving old sessions active.
        self.credential_repository
            .set_password_credential(user.get().id, hash_result.clone(), true)
            .await
            .map_err(|_| CoreError::CreateCredentialError)?;

        self.token_revocation
            .revoke_all_user_access(user.get().id, scope.id().into())
            .await
            .map_err(|err| {
                error!(
                    user_id = %user.get().id,
                    error = ?err,
                    "execute_action_update_password: revoking the user's sessions failed"
                );
                err
            })?;

        self.password_reset_token_repository
            .delete_all_by_user_id(user.get().id)
            .await?;

        match self
            .user_required_action_repository
            .remove_required_action(user.get().id, RequiredAction::UpdatePassword)
            .await
        {
            Ok(()) | Err(RequiredActionError::NotFound) => {}
            Err(err) => {
                error!(
                    user_id = %user.get().id,
                    error = ?err,
                    "execute_action_update_password: clearing the required action failed"
                );
                return Err(CoreError::InternalServerError);
            }
        }

        let written = hash_result.hash.clone();
        self.credential_repository
            .update_password_credential(user.get().id, &written, hash_result, false)
            .await
            .map_err(|_| CoreError::CreateCredentialError)?;

        self.advance_after_step(&scope, &action_token, &user, &input.webapp_base_url)
            .await
    }

    pub(super) async fn execute_action_setup_otp_flow(
        &self,
        input: ExecuteActionSetupOtpInput,
    ) -> Result<SetupOtpOutput, CoreError> {
        let (_scope, action_token, user) = self
            .load_active_execution(&input.realm_name, input.token_id, &input.execution_token)
            .await?;

        if action_token.remaining_actions.first() != Some(&RequiredAction::ConfigureOtp) {
            return Err(CoreError::InvalidActionEmailRequest(
                "configure_otp is not the current pending action".to_string(),
            ));
        }

        let secret = generate_secret()?;
        let expires_at = Utc::now() + Duration::minutes(OTP_ENROLLMENT_TTL_MINUTES);

        self.otp_enrollment_repository
            .start_enrollment(
                user.get().id,
                secret.base32_encoded().to_string(),
                expires_at,
            )
            .await?;

        let otpauth_uri = generate_otpauth_uri(&input.issuer, &action_token.email, &secret);

        Ok(SetupOtpOutput {
            secret: secret.base32_encoded().to_string(),
            otpauth_uri,
        })
    }

    pub(super) async fn execute_action_verify_otp_flow(
        &self,
        input: ExecuteActionVerifyOtpInput,
    ) -> Result<ExecuteActionsProgress, CoreError> {
        let (scope, action_token, user) = self
            .load_active_execution(&input.realm_name, input.token_id, &input.execution_token)
            .await?;

        if action_token.remaining_actions.first() != Some(&RequiredAction::ConfigureOtp) {
            return Err(CoreError::InvalidActionEmailRequest(
                "configure_otp is not the current pending action".to_string(),
            ));
        }

        if input.label.chars().count() > MAX_OTP_LABEL_CHARS || input.label.contains('\0') {
            return Err(CoreError::InvalidActionEmailRequest(format!(
                "label must be at most {MAX_OTP_LABEL_CHARS} characters and must not contain NUL bytes"
            )));
        }

        let now = Utc::now();
        let enrollment = self
            .otp_enrollment_repository
            .get_live_enrollment(user.get().id, now)
            .await?
            .ok_or_else(|| {
                CoreError::TotpVerificationFailed(
                    "no pending OTP enrollment for this user".to_string(),
                )
            })?;

        let secret = TotpSecret::from_base32(&enrollment.secret);
        let is_valid = verify_totp(&secret, &input.code)?;
        if !is_valid {
            return Err(CoreError::TotpVerificationFailed(
                "failed to verify OTP".to_string(),
            ));
        }

        let claimed = self
            .otp_enrollment_repository
            .consume_enrollment_by_id(enrollment.id, now)
            .await?;
        if !claimed {
            return Err(CoreError::TotpVerificationFailed(
                "no pending OTP enrollment for this user".to_string(),
            ));
        }

        let existing_otp_credentials: Vec<Credential> = self
            .credential_repository
            .get_credentials_by_user_id(user.get().id)
            .await
            .map_err(|_| CoreError::GetUserCredentialsError)?
            .into_iter()
            .filter(|cred| cred.credential_type == CredentialType::Otp)
            .collect();

        let credential_data = serde_json::json!({
            "subType": "totp",
            "digits": 6,
            "counter": 0,
            "period": 30,
            "algorithm": "HmacSha256",
        });

        self.credential_repository
            .create_custom_credential(
                user.get().id,
                CredentialType::Otp.to_string(),
                secret.base32_encoded().to_string(),
                Some(input.label),
                credential_data,
            )
            .await
            .map_err(|_| CoreError::CreateCredentialError)?;

        for cred in existing_otp_credentials {
            if let Err(e) = self
                .credential_repository
                .delete_by_id(&user, cred.id)
                .await
            {
                warn!(
                    user_id = %user.get().id,
                    credential_id = %cred.id,
                    "Failed to delete replaced OTP credential after re-enrollment: {e:?}"
                );
            }
        }

        self.remove_required_action_if_present(user.get().id, RequiredAction::ConfigureOtp)
            .await?;

        self.advance_after_step(&scope, &action_token, &user, &input.webapp_base_url)
            .await
    }

    pub(super) async fn execute_action_webauthn_create_options_flow(
        &self,
        input: ExecuteActionWebAuthnOptionsInput,
    ) -> Result<WebAuthnPublicKeyCreateOptionsOutput, CoreError> {
        let (_scope, action_token, user) = self
            .load_active_execution(&input.realm_name, input.token_id, &input.execution_token)
            .await?;

        if action_token.remaining_actions.first() != Some(&RequiredAction::ConfigurePasskey) {
            return Err(CoreError::InvalidActionEmailRequest(
                "configure_passkey is not the current pending action".to_string(),
            ));
        }

        let webauthn = build_webauthn_client(input.rp_info)?;

        let existing = self
            .credential_repository
            .get_webauthn_public_key_credentials(user.get().id)
            .await
            .map_err(|_| CoreError::InternalServerError)?;

        let exclude = {
            let ids = existing
                .into_iter()
                .filter_map(|v| v.webauthn_credential_id)
                .collect::<Vec<_>>();
            if ids.is_empty() { None } else { Some(ids) }
        };

        let (ccr, pr) = webauthn
            .start_passkey_registration(
                user.get().id,
                user.get().email.as_deref().unwrap_or(""),
                &user.get().username,
                exclude,
            )
            .map_err(|e| {
                error!("Failed to generate execute-actions webauthn challenge: {e:?}");
                CoreError::InternalServerError
            })?;

        self.action_token_repository
            .set_webauthn_challenge(
                action_token.token_id,
                Some(WebAuthnChallenge::Registration(pr)),
                Some(Utc::now()),
            )
            .await?;

        Ok(WebAuthnPublicKeyCreateOptionsOutput(ccr))
    }

    pub(super) async fn execute_action_webauthn_create_flow(
        &self,
        input: ExecuteActionWebAuthnCreateInput,
    ) -> Result<ExecuteActionsProgress, CoreError> {
        let (scope, action_token, user) = self
            .load_active_execution(&input.realm_name, input.token_id, &input.execution_token)
            .await?;

        if action_token.remaining_actions.first() != Some(&RequiredAction::ConfigurePasskey) {
            return Err(CoreError::InvalidActionEmailRequest(
                "configure_passkey is not the current pending action".to_string(),
            ));
        }

        let (challenge, issued_at) = self
            .action_token_repository
            .consume_webauthn_challenge(action_token.token_id)
            .await?
            .ok_or(CoreError::WebAuthnMissingChallenge)?;

        if Utc::now() - issued_at > Duration::minutes(WEBAUTHN_CHALLENGE_TTL_MINUTES) {
            return Err(CoreError::WebAuthnChallengeFailed);
        }

        let webauthn = build_webauthn_client(input.rp_info)?;

        let passkey = match challenge {
            WebAuthnChallenge::Registration(ref pr) => webauthn
                .finish_passkey_registration(&input.credential, pr)
                .map_err(|e| {
                    debug!("Failed to complete execute-actions passkey registration: {e:?}");
                    CoreError::Invalid
                }),
            _ => Err(CoreError::Invalid),
        }?;

        self.credential_repository
            .create_webauthn_credential(user.get().id, passkey)
            .await
            .map_err(|_| CoreError::InternalServerError)?;

        self.remove_required_action_if_present(user.get().id, RequiredAction::ConfigurePasskey)
            .await?;

        self.advance_after_step(&scope, &action_token, &user, &input.webapp_base_url)
            .await
    }
}
