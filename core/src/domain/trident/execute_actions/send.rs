use std::collections::HashSet;

use chrono::{Duration, Utc};
use ferriskey_domain::client::redirect_uri_matching::redirect_uri_matches_any;
use ferriskey_domain::generate_uuid_v7;
use tracing::warn;

use crate::domain::authentication::ports::SsoSessionPort;
use crate::domain::authentication::value_objects::Identity;
use crate::domain::client::ports::{ClientRepository, RedirectUriRepository};
use crate::domain::common::entities::app_errors::CoreError;
use crate::domain::common::policies::ensure_policy;
use crate::domain::credential::ports::CredentialRepository;
use crate::domain::crypto::HasherRepository;
use crate::domain::password_policy::repository::PasswordPolicyRepository;
use crate::domain::realm::entities::{RealmScope, RealmSetting};
use crate::domain::realm::ports::RealmRepository;
use crate::domain::seawatch::entities::{ActorType, EventStatus, SecurityEvent, SecurityEventType};
use crate::domain::seawatch::ports::SecurityEventRepository;
use crate::domain::session::ports::TokenRevocationPort;
use crate::domain::trident::entities::ActionToken;
use crate::domain::trident::login_mail::{LoginMailKind, QueuedLoginMail, pending_token_hash};
use crate::domain::trident::ports::{
    ActionTokenRepository, LoginMailOutbox, OtpEnrollmentRepository, PasswordResetTokenRepository,
};
use crate::domain::user::entities::RequiredAction;
use crate::domain::user::ports::{UserPolicy, UserRepository, UserRequiredActionRepository};

use super::{
    ExecuteActionsServiceImpl, MIN_ACTION_TOKEN_LIFESPAN_SECONDS, SendExecuteActionsEmailInput,
};

fn deduplicate_preserving_order(actions: Vec<RequiredAction>) -> Vec<RequiredAction> {
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(actions.len());
    for action in actions {
        if seen.insert(action.clone()) {
            out.push(action);
        }
    }
    out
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
    pub(super) async fn send_execute_actions_email(
        &self,
        identity: Identity,
        input: SendExecuteActionsEmailInput,
    ) -> Result<(), CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;
        let realm = scope.realm().clone();

        ensure_policy(
            self.policy.can_update_user(&identity, &realm).await,
            "insufficient permissions",
        )?;

        let actions = deduplicate_preserving_order(input.actions);
        if actions.is_empty() {
            return Err(CoreError::InvalidActionEmailRequest(
                "actions must contain at least one required action".to_string(),
            ));
        }

        let target_user = self
            .user_repository
            .get_by_id(input.user_id)
            .await?
            .in_realm(&scope)?
            .into_inner();

        if !self
            .policy
            .can_manage_user(&identity, &realm, &target_user)
            .await?
        {
            warn!(
                user_id = %target_user.id,
                "Refused execute-actions email for a user holding permissions the subject does not hold"
            );
            return Err(CoreError::Forbidden(
                "cannot change a user holding permissions you do not hold".to_string(),
            ));
        }

        if !target_user.enabled {
            return Err(CoreError::UserDisabledForActionEmail);
        }

        if target_user.federation_provider_id.is_some()
            && actions.contains(&RequiredAction::UpdatePassword)
        {
            return Err(CoreError::InvalidActionEmailRequest(
                "cannot send update_password action for a federated user".to_string(),
            ));
        }

        let email = target_user
            .email
            .as_deref()
            .map(str::trim)
            .filter(|e| !e.is_empty())
            .ok_or(CoreError::UserHasNoEmail)?
            .to_string();

        let settings = match scope.settings() {
            Some(s) => s.clone(),
            None => self
                .realm_repository
                .get_realm_settings(scope.id())
                .await?
                .unwrap_or_else(|| RealmSetting::new(scope.id(), None)),
        };

        let lifespan_seconds = input
            .lifespan_seconds
            .unwrap_or(settings.action_token_default_lifespan_seconds);

        if lifespan_seconds < MIN_ACTION_TOKEN_LIFESPAN_SECONDS
            || lifespan_seconds > settings.action_token_max_lifespan_seconds
        {
            return Err(CoreError::InvalidActionEmailRequest(format!(
                "lifespan_seconds must be between {MIN_ACTION_TOKEN_LIFESPAN_SECONDS} and {}",
                settings.action_token_max_lifespan_seconds
            )));
        }

        let (resolved_client_uuid, resolved_client_name, resolved_redirect_uri) =
            match (input.client_id, input.redirect_uri) {
                (None, None) => (None, None, None),
                (Some(_), None) | (None, Some(_)) => {
                    return Err(CoreError::InvalidActionEmailRequest(
                        "client_id and redirect_uri must both be provided or both omitted"
                            .to_string(),
                    ));
                }
                (Some(client_id_str), Some(redirect_uri)) => {
                    let client = self
                        .client_repository
                        .get_by_client_id(client_id_str.clone(), scope.id())
                        .await
                        .map_err(|err| match err {
                            CoreError::NotFound => CoreError::InvalidActionEmailRequest(format!(
                                "unknown client_id '{client_id_str}'"
                            )),
                            other => other,
                        })?
                        .in_realm(&scope)?
                        .into_inner();

                    if !client.enabled {
                        return Err(CoreError::InvalidActionEmailRequest(format!(
                            "client '{client_id_str}' is disabled"
                        )));
                    }

                    let enabled_uris = self
                        .redirect_uri_repository
                        .get_enabled_by_client_id(client.id)
                        .await?;

                    if !redirect_uri_matches_any(
                        enabled_uris.iter().map(|uri| uri.value.as_str()),
                        &redirect_uri,
                    ) {
                        return Err(CoreError::InvalidRedirectUri);
                    }

                    (Some(client.id), Some(client.client_id), Some(redirect_uri))
                }
            };

        // Invalidate any previous active execute-actions link for this user.
        self.action_token_repository
            .delete_all_by_user_id(target_user.id)
            .await?;

        let now = Utc::now();
        let expires_at = now + Duration::seconds(lifespan_seconds as i64);
        let token_id = generate_uuid_v7();
        let action_token = ActionToken {
            id: generate_uuid_v7(),
            user_id: target_user.id,
            realm_id: scope.id().into(),
            email: email.clone(),
            token_id,
            token_hash: pending_token_hash(token_id),
            actions: actions.clone(),
            remaining_actions: actions.clone(),
            client_id: resolved_client_uuid,
            redirect_uri: resolved_redirect_uri.clone(),
            execution_token_hash: None,
            webauthn_challenge: None,
            webauthn_challenge_issued_at: None,
            created_at: now,
            expires_at,
            consumed_at: None,
            completed_at: None,
        };

        self.action_token_repository.create(&action_token).await?;

        let queued = QueuedLoginMail::new(
            LoginMailKind::RequiredActions,
            scope.id(),
            target_user.id,
            email,
            token_id,
            input.base_url,
            input.user_agent,
            now,
            expires_at,
        )
        .with_actions(actions.clone());

        if let Err(err) = self.login_mail_outbox.enqueue(&queued).await {
            let _ = self
                .action_token_repository
                .delete_by_token_id(token_id)
                .await;
            return Err(err);
        }

        let actor_type = match identity {
            Identity::User(_) => ActorType::Admin,
            Identity::Client(_) => ActorType::ServiceAccount,
        };
        let event = SecurityEvent::new(
            scope.id(),
            SecurityEventType::RequiredActionsEmailSent,
            EventStatus::Success,
            identity.id(),
        )
        .with_actor(identity.id(), actor_type)
        .with_target(
            "user".to_string(),
            target_user.id,
            Some(target_user.username.clone()),
        )
        .with_details(serde_json::json!({
            "actions": actions,
            "lifespan_seconds": lifespan_seconds,
            "client_id": resolved_client_name,
            "redirect_uri": resolved_redirect_uri,
            "target_user_id": target_user.id.to_string(),
        }));

        if let Err(err) = self.security_event_repository.store_event(event).await {
            warn!(
                user_id = %target_user.id,
                "Failed to record required_actions_email_sent event: {err:?}"
            );
        }

        Ok(())
    }
}
