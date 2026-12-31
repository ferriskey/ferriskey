use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration as StdDuration;

use chrono::{Duration, Utc};
use sha2::{Digest, Sha256};
use tokio::time::timeout;
use tracing::warn;
use uuid::Uuid;

use crate::email_template::entities::{insert_request_variables, interpolate_variables};
use crate::email_template::ports::{EmailTemplateRepository, TemplateRenderer};
use ferriskey_domain::common::app_errors::CoreError;
use ferriskey_domain::common::email::EmailPort;
use ferriskey_domain::realm::ports::{RealmRepository, SmtpConfigRepository};
use ferriskey_domain::realm::scope::{RealmScope, UnscopedOption};
use ferriskey_domain::user::entities::{RequiredAction, RequiredActionError};
use ferriskey_domain::user::ports::{UserRepository, UserRequiredActionRepository};
use ferriskey_seawatch::{EventStatus, SecurityEvent, SecurityEventRepository, SecurityEventType};
use ferriskey_webhook::entities::webhook_payload::WebhookPayload;
use ferriskey_webhook::entities::webhook_trigger::WebhookTrigger;
use ferriskey_webhook::ports::WebhookRepository;

use super::ports::*;

fn generate_token_hash(token: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(token.as_bytes());
    hex::encode(hasher.finalize())
}

#[cfg(not(test))]
const EMAIL_DELIVERY_TIMEOUT: StdDuration = StdDuration::from_secs(10);
#[cfg(test)]
const EMAIL_DELIVERY_TIMEOUT: StdDuration = StdDuration::from_millis(10);

#[derive(Debug)]
pub struct EmailVerificationServiceImpl<EVRT, UR, RR, URA, ES, SC, ETR, TR, WR, SER>
where
    EVRT: EmailVerificationTokenRepository,
    UR: UserRepository,
    RR: RealmRepository,
    URA: UserRequiredActionRepository,
    ES: EmailPort,
    SC: SmtpConfigRepository,
    ETR: EmailTemplateRepository,
    TR: TemplateRenderer,
    WR: WebhookRepository,
    SER: SecurityEventRepository,
{
    pub(crate) email_verification_token_repository: Arc<EVRT>,
    pub(crate) user_repository: Arc<UR>,
    pub(crate) realm_repository: Arc<RR>,
    pub(crate) user_required_action_repository: Arc<URA>,
    pub(crate) email_port: Arc<ES>,
    pub(crate) smtp_config_repository: Arc<SC>,
    pub(crate) email_template_repository: Arc<ETR>,
    pub(crate) template_renderer: Arc<TR>,
    pub(crate) webhook_repository: Arc<WR>,
    pub(crate) security_event_repository: Arc<SER>,
}

impl<EVRT, UR, RR, URA, ES, SC, ETR, TR, WR, SER> Clone
    for EmailVerificationServiceImpl<EVRT, UR, RR, URA, ES, SC, ETR, TR, WR, SER>
where
    EVRT: EmailVerificationTokenRepository,
    UR: UserRepository,
    RR: RealmRepository,
    URA: UserRequiredActionRepository,
    ES: EmailPort,
    SC: SmtpConfigRepository,
    ETR: EmailTemplateRepository,
    TR: TemplateRenderer,
    WR: WebhookRepository,
    SER: SecurityEventRepository,
{
    fn clone(&self) -> Self {
        Self {
            email_verification_token_repository: self.email_verification_token_repository.clone(),
            user_repository: self.user_repository.clone(),
            realm_repository: self.realm_repository.clone(),
            user_required_action_repository: self.user_required_action_repository.clone(),
            email_port: self.email_port.clone(),
            smtp_config_repository: self.smtp_config_repository.clone(),
            email_template_repository: self.email_template_repository.clone(),
            template_renderer: self.template_renderer.clone(),
            webhook_repository: self.webhook_repository.clone(),
            security_event_repository: self.security_event_repository.clone(),
        }
    }
}

impl<EVRT, UR, RR, URA, ES, SC, ETR, TR, WR, SER>
    EmailVerificationServiceImpl<EVRT, UR, RR, URA, ES, SC, ETR, TR, WR, SER>
where
    EVRT: EmailVerificationTokenRepository,
    UR: UserRepository,
    RR: RealmRepository,
    URA: UserRequiredActionRepository,
    ES: EmailPort,
    SC: SmtpConfigRepository,
    ETR: EmailTemplateRepository,
    TR: TemplateRenderer,
    WR: WebhookRepository,
    SER: SecurityEventRepository,
{
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        email_verification_token_repository: Arc<EVRT>,
        user_repository: Arc<UR>,
        realm_repository: Arc<RR>,
        user_required_action_repository: Arc<URA>,
        email_port: Arc<ES>,
        smtp_config_repository: Arc<SC>,
        email_template_repository: Arc<ETR>,
        template_renderer: Arc<TR>,
        webhook_repository: Arc<WR>,
        security_event_repository: Arc<SER>,
    ) -> Self {
        Self {
            email_verification_token_repository,
            user_repository,
            realm_repository,
            user_required_action_repository,
            email_port,
            smtp_config_repository,
            email_template_repository,
            template_renderer,
            webhook_repository,
            security_event_repository,
        }
    }

    async fn render_email_template(
        &self,
        scope: &RealmScope,
        template_id: Uuid,
        user: &ferriskey_domain::user::entities::User,
        user_agent: Option<&str>,
        extra_vars: &[(&str, &str)],
    ) -> Result<String, CoreError> {
        let template = self
            .email_template_repository
            .get_by_id(scope.id().into(), template_id)
            .await?
            .in_realm(scope)?
            .ok_or(CoreError::EmailTemplateNotFound)?;

        let structure = self
            .template_renderer
            .sanitize_structure(&template.get().structure)?;
        let mjml = self.template_renderer.render_to_intermediate(&structure)?;
        let html = self.template_renderer.render_to_html(&mjml)?;

        let mut variables = HashMap::new();
        variables.insert(
            "user.first_name".to_string(),
            user.firstname.clone().unwrap_or_default(),
        );
        variables.insert(
            "user.last_name".to_string(),
            user.lastname.clone().unwrap_or_default(),
        );
        variables.insert(
            "user.email".to_string(),
            user.email.clone().unwrap_or_default(),
        );
        insert_request_variables(&mut variables, Utc::now(), user_agent);
        for (key, value) in extra_vars {
            variables.insert(key.to_string(), value.to_string());
        }

        Ok(interpolate_variables(&html, &variables))
    }
}

impl<EVRT, UR, RR, URA, ES, SC, ETR, TR, WR, SER> EmailVerificationService
    for EmailVerificationServiceImpl<EVRT, UR, RR, URA, ES, SC, ETR, TR, WR, SER>
where
    EVRT: EmailVerificationTokenRepository,
    UR: UserRepository,
    RR: RealmRepository,
    URA: UserRequiredActionRepository,
    ES: EmailPort,
    SC: SmtpConfigRepository,
    ETR: EmailTemplateRepository,
    TR: TemplateRenderer,
    WR: WebhookRepository,
    SER: SecurityEventRepository,
{
    async fn send_verification_email(
        &self,
        user_id: Uuid,
        realm_name: String,
        base_url: String,
        user_agent: Option<String>,
    ) -> Result<(), CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &realm_name).await?;
        let realm = scope.realm().clone();

        let user = self
            .user_repository
            .get_by_id(user_id)
            .await?
            .in_realm(&scope)?
            .into_inner();
        let user_email = user.email.as_deref().ok_or(CoreError::InvalidUser)?;

        let template_id = realm
            .settings
            .as_ref()
            .and_then(|s| s.email_verification_template_id);

        let smtp_config = self
            .smtp_config_repository
            .get_by_realm_id(realm.id)
            .await?
            .ok_or_else(|| {
                warn!("SMTP not configured for realm {}", realm.name);
                CoreError::ServiceUnavailable(
                    "Email delivery is not configured for this realm".to_string(),
                )
            })?;

        // Generate token (UUID v4 as raw token, SHA-256 hash for storage)
        let raw_token = Uuid::new_v4().to_string();
        let token_hash = generate_token_hash(&raw_token);
        let ttl_hours = realm
            .settings
            .as_ref()
            .map(|s| s.email_verification_ttl_hours)
            .unwrap_or(24);
        let expires_at = Utc::now() + Duration::hours(ttl_hours);

        self.email_verification_token_repository
            .create(CreateEmailVerificationTokenInput {
                user_id,
                realm_id: realm.id.into(),
                token_hash,
                email: user_email.to_owned(),
                expires_at,
            })
            .await?;

        // Build verification link (points to frontend page, which calls the API)
        let verification_link = format!(
            "{}/realms/{}/authentication/verify-email?token={}",
            base_url, realm_name, raw_token
        );

        let expiration_label = if ttl_hours == 1 {
            "1 hour".to_string()
        } else {
            format!("{} hours", ttl_hours)
        };

        let body = format!(
            "Click the link below to verify your email address:\n{}\n\nThis link expires in {}.\n\nIf you did not register for this account, please ignore this email.",
            verification_link, expiration_label
        );

        let html_body = match template_id {
            Some(template_id) => self
                .render_email_template(
                    &scope,
                    template_id,
                    &user,
                    user_agent.as_deref(),
                    &[
                        ("verification_link", verification_link.as_str()),
                        ("expiration", expiration_label.as_str()),
                    ],
                )
                .await
                .ok(),
            None => None,
        };

        let delivery = timeout(
            EMAIL_DELIVERY_TIMEOUT,
            self.email_port.send_email(
                &smtp_config,
                user_email,
                "Verify your email address",
                &body,
                html_body,
            ),
        )
        .await;

        match delivery {
            Ok(result) => {
                result.inspect_err(|e| warn!("Failed to send verification email: {}", e))?
            }
            Err(_) => {
                warn!(user_id = %user.id, "Verification email delivery timed out");
                return Err(CoreError::ServiceUnavailable(
                    "Verification email delivery timed out".to_string(),
                ));
            }
        }

        tracing::info!(
            "Verification email sent to {} for user {}",
            user_email,
            user.id
        );

        Ok(())
    }

    async fn verify_email(
        &self,
        realm_name: String,
        token: String,
    ) -> Result<VerifyEmailResult, CoreError> {
        let token_hash = generate_token_hash(&token);

        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &realm_name).await?;
        let realm = scope.realm().clone();

        let token_record = self
            .email_verification_token_repository
            .find_valid_by_hash(&token_hash, scope.id().into())
            .await?
            .in_realm(&scope)?;

        // If no valid token found, check if it was already used (idempotency)
        let token_record = match token_record {
            Some(t) => t,
            None => {
                // Check if token exists but was already used
                if let Some(used_token) = self
                    .email_verification_token_repository
                    .find_by_hash(&token_hash, scope.id().into())
                    .await?
                    .in_realm(&scope)?
                {
                    // Token was found but already used - check if user's email is verified
                    let user = self
                        .user_repository
                        .get_by_id(used_token.get().user_id)
                        .await?
                        .in_realm(&scope)?
                        .into_inner();
                    if user.email_verified && used_token.get().was_sent_to(user.email.as_deref()) {
                        // Email already verified, return success (idempotent)
                        tracing::info!(
                            user_id = %user.id,
                            "Email verification token already used, user email already verified"
                        );
                        return Ok(VerifyEmailResult {
                            user_id: user.id,
                            verified: true,
                        });
                    }
                }
                return Err(CoreError::InvalidOrExpiredToken);
            }
        };

        if !token_record.get().is_valid() {
            return Err(CoreError::InvalidOrExpiredToken);
        }

        // Update user BEFORE marking token as used, so the token remains retryable
        // if the user update fails.
        let user = self
            .user_repository
            .get_by_id(token_record.get().user_id)
            .await?
            .in_realm(&scope)?;

        if !token_record.get().was_sent_to(user.get().email.as_deref()) {
            warn!(
                user_id = %user.get().id,
                "Email verification token was sent to another address than the account holds"
            );
            return Err(CoreError::InvalidOrExpiredToken);
        }

        let updated_user = self
            .user_repository
            .update_user(
                &user,
                ferriskey_domain::user::value_objects::UpdateUserRequest {
                    username: None,
                    firstname: user.get().firstname.clone(),
                    lastname: user.get().lastname.clone(),
                    email: user.get().email.clone(),
                    email_verified: true,
                    enabled: user.get().enabled,
                    required_actions: None,
                },
            )
            .await?;

        // Remove verify_email required action (best-effort, user is already verified)
        // NotFound is OK - it means the action wasn't there in the first place
        if let Err(e) = self
            .user_required_action_repository
            .remove_required_action(token_record.get().user_id, RequiredAction::VerifyEmail)
            .await
            && !matches!(e, RequiredActionError::NotFound)
        {
            warn!("Failed to remove VerifyEmail required action: {}", e);
        }

        // Mark token as used (best-effort, user is already verified)
        // We keep tokens marked as used for idempotency - if the client retries,
        // we can check that the token was already used and the email is verified.
        if let Err(e) = self
            .email_verification_token_repository
            .mark_used(&token_record)
            .await
        {
            warn!("Failed to mark verification token as used: {}", e);
        }

        // Audit + webhook emission is best-effort: the email is already verified at
        // this point and we don't want a downstream failure to break verification.
        if let Err(e) = self
            .security_event_repository
            .store_event(
                SecurityEvent::new(
                    realm.id,
                    SecurityEventType::UserEmailVerified,
                    EventStatus::Success,
                    updated_user.id,
                )
                .with_target("user".to_string(), updated_user.id, None),
            )
            .await
        {
            warn!("Failed to store UserEmailVerified security event: {}", e);
        }

        if let Err(e) = self
            .webhook_repository
            .notify(
                realm.id,
                WebhookPayload::new(
                    WebhookTrigger::UserEmailVerified,
                    realm.id.into(),
                    Some(updated_user),
                ),
            )
            .await
        {
            warn!("Failed to notify UserEmailVerified webhook: {}", e);
        }

        Ok(VerifyEmailResult {
            user_id: token_record.get().user_id,
            verified: true,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::{future, time::Duration as StdDuration};

    use super::*;
    use crate::email_template::entities::{EmailTemplate, EmailType};
    use crate::email_template::ports::{MockEmailTemplateRepository, TemplateRenderer};
    use crate::email_verification::entities::EmailVerificationToken;
    use ferriskey_domain::common::app_errors::CoreError;
    use ferriskey_domain::common::email::MockEmailPort;
    use ferriskey_domain::realm::ports::{MockRealmRepository, MockSmtpConfigRepository};
    use ferriskey_domain::realm::scope::Unscoped;
    use ferriskey_domain::realm::{Realm, RealmId, RealmSetting, SmtpConfig, SmtpEncryption};
    use ferriskey_domain::user::entities::{User, UserConfig};
    use ferriskey_domain::user::ports::{MockUserRepository, MockUserRequiredActionRepository};
    use ferriskey_seawatch::ports::MockSecurityEventRepository;
    use ferriskey_webhook::ports::MockWebhookRepository;
    use mockall::predicate::*;
    use std::sync::Mutex;

    struct TestRenderer;

    impl TemplateRenderer for TestRenderer {
        fn render_to_intermediate(
            &self,
            _structure: &serde_json::Value,
        ) -> Result<String, CoreError> {
            Ok("<mjml><mj-body>Test</mjml>".to_string())
        }

        fn sanitize_structure(
            &self,
            structure: &serde_json::Value,
        ) -> Result<serde_json::Value, CoreError> {
            Ok(structure.clone())
        }

        fn render_to_html(&self, _intermediate: &str) -> Result<String, CoreError> {
            Ok(
                "<html><body>Test, requested at {{requested_at}} from {{user_agent}}</body></html>"
                    .to_string(),
            )
        }

        fn parse_intermediate(&self, _intermediate: &str) -> Result<serde_json::Value, CoreError> {
            Ok(serde_json::json!({"children": []}))
        }
    }

    fn test_realm() -> Realm {
        Realm {
            id: RealmId::new(Uuid::new_v4()),
            name: "test-realm".to_string(),
            display_name: None,
            settings: Some(RealmSetting::new(
                RealmId::new(Uuid::new_v4()),
                Some("RS256".to_string()),
            )),
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    fn test_user(realm: &Realm) -> User {
        User::new(UserConfig {
            id: None,
            realm_id: realm.id,
            client_id: None,
            username: "testuser".to_string(),
            firstname: Some("Test".to_string()),
            lastname: Some("User".to_string()),
            email: Some("test@example.com".to_string()),
            email_verified: false,
            enabled: true,
        })
    }

    fn test_smtp_config(realm: &Realm) -> SmtpConfig {
        SmtpConfig {
            id: Uuid::new_v4(),
            realm_id: realm.id.into(),
            host: "smtp.example.com".to_string(),
            port: 587,
            username: "smtp_user".to_string(),
            password: "smtp_pass".to_string(),
            from_email: "noreply@example.com".to_string(),
            from_name: "Test".to_string(),
            encryption: SmtpEncryption::Tls,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    fn test_template(realm: &Realm) -> EmailTemplate {
        EmailTemplate {
            id: Uuid::new_v4(),
            realm_id: realm.id.into(),
            name: "Verify Email".to_string(),
            email_type: EmailType::EmailVerification,
            structure: serde_json::json!({"type": "root", "children": []}),
            mjml: "<mjml></mjml>".to_string(),
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    fn test_token(user_id: Uuid, realm_id: RealmId, token_hash: String) -> EmailVerificationToken {
        EmailVerificationToken {
            id: Uuid::new_v4(),
            user_id,
            realm_id: realm_id.into(),
            token_hash,
            email: "test@example.com".to_string(),
            expires_at: Utc::now() + Duration::hours(24),
            created_at: Utc::now(),
            used_at: None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn build_service(
        evrt: MockEmailVerificationTokenRepository,
        user_repo: MockUserRepository,
        realm_repo: MockRealmRepository,
        ura_repo: MockUserRequiredActionRepository,
        email_port: MockEmailPort,
        smtp_repo: MockSmtpConfigRepository,
        et_repo: MockEmailTemplateRepository,
        webhook_repo: MockWebhookRepository,
        security_event_repo: MockSecurityEventRepository,
    ) -> EmailVerificationServiceImpl<
        MockEmailVerificationTokenRepository,
        MockUserRepository,
        MockRealmRepository,
        MockUserRequiredActionRepository,
        MockEmailPort,
        MockSmtpConfigRepository,
        MockEmailTemplateRepository,
        TestRenderer,
        MockWebhookRepository,
        MockSecurityEventRepository,
    > {
        EmailVerificationServiceImpl::new(
            Arc::new(evrt),
            Arc::new(user_repo),
            Arc::new(realm_repo),
            Arc::new(ura_repo),
            Arc::new(email_port),
            Arc::new(smtp_repo),
            Arc::new(et_repo),
            Arc::new(TestRenderer),
            Arc::new(webhook_repo),
            Arc::new(security_event_repo),
        )
    }

    #[test]
    fn test_generate_token_hash_deterministic() {
        let token = "test-token-value";
        let hash1 = generate_token_hash(token);
        let hash2 = generate_token_hash(token);
        assert_eq!(hash1, hash2);
        assert_eq!(hash1.len(), 64); // SHA-256 hex = 64 chars
    }

    #[test]
    fn test_generate_token_hash_different_inputs() {
        let hash1 = generate_token_hash("token-a");
        let hash2 = generate_token_hash("token-b");
        assert_ne!(hash1, hash2);
    }

    #[test]
    fn test_generate_token_hash_is_lowercase_sha256_hex() {
        assert_eq!(
            generate_token_hash("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[tokio::test]
    async fn test_verify_email_success() {
        let realm = test_realm();
        let user = test_user(&realm);
        let user_id = user.id;
        let raw_token = "valid-token-123";
        let token_hash = generate_token_hash(raw_token);
        let token_record = test_token(user_id, realm.id, token_hash.clone());

        let mut evrt = MockEmailVerificationTokenRepository::new();
        let tc = token_record.clone();
        evrt.expect_find_valid_by_hash()
            .return_once(move |_, _| Box::pin(async move { Ok(Some(Unscoped::new(tc))) }));
        evrt.expect_mark_used()
            .return_once(|_| Box::pin(async move { Ok(()) }));
        evrt.expect_delete_by_user_id()
            .return_once(|_| Box::pin(async move { Ok(0) }));

        let user_clone = user.clone();
        let mut user_repo = MockUserRepository::new();
        user_repo
            .expect_get_by_id()
            .return_once(move |_| Box::pin(async move { Ok(Unscoped::new(user_clone)) }));
        user_repo
            .expect_update_user()
            .returning(|_, _| Box::pin(async move { Ok(test_user(&test_realm())) }));

        let mut ura_repo = MockUserRequiredActionRepository::new();
        ura_repo
            .expect_remove_required_action()
            .returning(|_, _| Box::pin(async move { Ok(()) }));

        let realm_clone = realm.clone();
        let mut realm_repo = MockRealmRepository::new();
        realm_repo.expect_get_by_name().returning(move |_| {
            let r = realm_clone.clone();
            Box::pin(async move { Ok(Some(r)) })
        });

        let mut security_event_repo = MockSecurityEventRepository::new();
        security_event_repo
            .expect_store_event()
            .times(1)
            .returning(|_| Box::pin(async move { Ok(()) }));

        let mut webhook_repo = MockWebhookRepository::new();
        webhook_repo
            .expect_notify::<User>()
            .times(1)
            .returning(|_, _: WebhookPayload<User>| Box::pin(async move { Ok(()) }));

        let service = build_service(
            evrt,
            user_repo,
            realm_repo,
            ura_repo,
            MockEmailPort::new(),
            MockSmtpConfigRepository::new(),
            MockEmailTemplateRepository::new(),
            webhook_repo,
            security_event_repo,
        );

        let result = service
            .verify_email("test-realm".to_string(), raw_token.to_string())
            .await;
        assert!(result.is_ok());
        let res = result.unwrap();
        assert_eq!(res.user_id, user_id);
        assert!(res.verified);
    }

    #[tokio::test]
    async fn test_verify_email_invalid_token() {
        let realm = test_realm();
        let mut evrt = MockEmailVerificationTokenRepository::new();
        evrt.expect_find_valid_by_hash()
            .return_once(|_, _| Box::pin(async move { Ok(None) }));
        evrt.expect_find_by_hash()
            .return_once(|_, _| Box::pin(async move { Ok(None) }));

        let mut realm_repo = MockRealmRepository::new();
        realm_repo.expect_get_by_name().returning(move |_| {
            let r = realm.clone();
            Box::pin(async move { Ok(Some(r)) })
        });

        let service = build_service(
            evrt,
            MockUserRepository::new(),
            realm_repo,
            MockUserRequiredActionRepository::new(),
            MockEmailPort::new(),
            MockSmtpConfigRepository::new(),
            MockEmailTemplateRepository::new(),
            MockWebhookRepository::new(),
            MockSecurityEventRepository::new(),
        );

        let result = service
            .verify_email("test-realm".to_string(), "invalid-token".to_string())
            .await;
        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            CoreError::InvalidOrExpiredToken
        ));
    }

    #[tokio::test]
    async fn test_verify_email_expired_token() {
        let realm = test_realm();
        let user = test_user(&realm);
        let raw_token = "expired-token";
        let token_hash = generate_token_hash(raw_token);

        let expired_token = EmailVerificationToken {
            id: Uuid::new_v4(),
            user_id: user.id,
            realm_id: realm.id.into(),
            token_hash: token_hash.clone(),
            email: "test@example.com".to_string(),
            expires_at: Utc::now() - Duration::hours(1),
            created_at: Utc::now() - Duration::hours(25),
            used_at: None,
        };

        let mut evrt = MockEmailVerificationTokenRepository::new();
        evrt.expect_find_valid_by_hash()
            .return_once(move |_, _| Box::pin(async move { Ok(None) }));
        let et = expired_token.clone();
        evrt.expect_find_by_hash()
            .return_once(move |_, _| Box::pin(async move { Ok(Some(Unscoped::new(et))) }));

        let unverified = user.clone();
        let mut user_repo = MockUserRepository::new();
        user_repo
            .expect_get_by_id()
            .return_once(move |_| Box::pin(async move { Ok(Unscoped::new(unverified)) }));

        let mut realm_repo = MockRealmRepository::new();
        let r = realm.clone();
        realm_repo.expect_get_by_name().returning(move |_| {
            let r = r.clone();
            Box::pin(async move { Ok(Some(r)) })
        });

        let service = build_service(
            evrt,
            user_repo,
            realm_repo,
            MockUserRequiredActionRepository::new(),
            MockEmailPort::new(),
            MockSmtpConfigRepository::new(),
            MockEmailTemplateRepository::new(),
            MockWebhookRepository::new(),
            MockSecurityEventRepository::new(),
        );

        let result = service
            .verify_email("test-realm".to_string(), raw_token.to_string())
            .await;
        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            CoreError::InvalidOrExpiredToken
        ));
    }

    #[tokio::test]
    async fn test_verify_email_already_used_token() {
        let realm = test_realm();
        let user = test_user(&realm);
        let raw_token = "used-token";
        let token_hash = generate_token_hash(raw_token);

        let used_token = EmailVerificationToken {
            id: Uuid::new_v4(),
            user_id: user.id,
            realm_id: realm.id.into(),
            token_hash: token_hash.clone(),
            email: "test@example.com".to_string(),
            expires_at: Utc::now() + Duration::hours(1),
            created_at: Utc::now(),
            used_at: Some(Utc::now() - Duration::minutes(5)),
        };

        let mut evrt = MockEmailVerificationTokenRepository::new();
        evrt.expect_find_valid_by_hash()
            .return_once(move |_, _| Box::pin(async move { Ok(None) }));
        let ut = used_token.clone();
        evrt.expect_find_by_hash()
            .return_once(move |_, _| Box::pin(async move { Ok(Some(Unscoped::new(ut))) }));

        let mut verified_user = user.clone();
        verified_user.email_verified = true;
        let mut user_repo = MockUserRepository::new();
        user_repo
            .expect_get_by_id()
            .return_once(move |_| Box::pin(async move { Ok(Unscoped::new(verified_user)) }));

        let mut realm_repo = MockRealmRepository::new();
        let r = realm.clone();
        realm_repo.expect_get_by_name().returning(move |_| {
            let r = r.clone();
            Box::pin(async move { Ok(Some(r)) })
        });

        let service = build_service(
            evrt,
            user_repo,
            realm_repo,
            MockUserRequiredActionRepository::new(),
            MockEmailPort::new(),
            MockSmtpConfigRepository::new(),
            MockEmailTemplateRepository::new(),
            MockWebhookRepository::new(),
            MockSecurityEventRepository::new(),
        );

        let result = service
            .verify_email("test-realm".to_string(), raw_token.to_string())
            .await;
        let res = result.expect("replaying a spent token on a verified account is idempotent");
        assert_eq!(res.user_id, user.id);
        assert!(res.verified);
    }

    fn realm_repo_for(realm: &Realm) -> MockRealmRepository {
        let realm = realm.clone();
        let mut realm_repo = MockRealmRepository::new();
        realm_repo.expect_get_by_name().returning(move |_| {
            let r = realm.clone();
            Box::pin(async move { Ok(Some(r)) })
        });
        realm_repo
    }

    fn user_repo_returning(user: User) -> MockUserRepository {
        let mut user_repo = MockUserRepository::new();
        user_repo
            .expect_get_by_id()
            .return_once(move |_| Box::pin(async move { Ok(Unscoped::new(user)) }));
        user_repo
    }

    #[tokio::test]
    async fn ghsa_38xv_qq5f_vjx9_a_token_sent_to_one_address_does_not_verify_another() {
        let realm = test_realm();
        let mut user = test_user(&realm);
        let raw_token = "token-sent-to-the-first-address";
        let token = test_token(user.id, realm.id, generate_token_hash(raw_token));
        user.email = Some("someone-else@example.com".to_string());

        let mut evrt = MockEmailVerificationTokenRepository::new();
        evrt.expect_find_valid_by_hash()
            .return_once(move |_, _| Box::pin(async move { Ok(Some(Unscoped::new(token))) }));

        let service = build_service(
            evrt,
            user_repo_returning(user),
            realm_repo_for(&realm),
            MockUserRequiredActionRepository::new(),
            MockEmailPort::new(),
            MockSmtpConfigRepository::new(),
            MockEmailTemplateRepository::new(),
            MockWebhookRepository::new(),
            MockSecurityEventRepository::new(),
        );

        let result = service
            .verify_email("test-realm".to_string(), raw_token.to_string())
            .await;

        assert!(matches!(result, Err(CoreError::InvalidOrExpiredToken)));
    }

    #[tokio::test]
    async fn ghsa_38xv_qq5f_vjx9_a_spent_token_does_not_vouch_for_another_address() {
        let realm = test_realm();
        let mut user = test_user(&realm);
        let raw_token = "spent-token-of-the-first-address";
        let mut token = test_token(user.id, realm.id, generate_token_hash(raw_token));
        token.used_at = Some(Utc::now() - Duration::minutes(5));
        user.email = Some("someone-else@example.com".to_string());
        user.email_verified = true;

        let mut evrt = MockEmailVerificationTokenRepository::new();
        evrt.expect_find_valid_by_hash()
            .return_once(|_, _| Box::pin(async move { Ok(None) }));
        evrt.expect_find_by_hash()
            .return_once(move |_, _| Box::pin(async move { Ok(Some(Unscoped::new(token))) }));

        let service = build_service(
            evrt,
            user_repo_returning(user),
            realm_repo_for(&realm),
            MockUserRequiredActionRepository::new(),
            MockEmailPort::new(),
            MockSmtpConfigRepository::new(),
            MockEmailTemplateRepository::new(),
            MockWebhookRepository::new(),
            MockSecurityEventRepository::new(),
        );

        let result = service
            .verify_email("test-realm".to_string(), raw_token.to_string())
            .await;

        assert!(matches!(result, Err(CoreError::InvalidOrExpiredToken)));
    }

    #[tokio::test]
    async fn a_token_verifies_its_address_whatever_the_case() {
        let realm = test_realm();
        let mut user = test_user(&realm);
        let raw_token = "token-for-a-recased-address";
        let token = test_token(user.id, realm.id, generate_token_hash(raw_token));
        user.email = Some("Test@Example.COM".to_string());

        let mut evrt = MockEmailVerificationTokenRepository::new();
        evrt.expect_find_valid_by_hash()
            .return_once(move |_, _| Box::pin(async move { Ok(Some(Unscoped::new(token))) }));
        evrt.expect_mark_used()
            .return_once(|_| Box::pin(async move { Ok(()) }));

        let mut user_repo = user_repo_returning(user);
        user_repo
            .expect_update_user()
            .times(1)
            .returning(|_, _| Box::pin(async move { Ok(test_user(&test_realm())) }));
        let mut ura_repo = MockUserRequiredActionRepository::new();
        ura_repo
            .expect_remove_required_action()
            .returning(|_, _| Box::pin(async move { Ok(()) }));
        let mut security_event_repo = MockSecurityEventRepository::new();
        security_event_repo
            .expect_store_event()
            .returning(|_| Box::pin(async move { Ok(()) }));
        let mut webhook_repo = MockWebhookRepository::new();
        webhook_repo
            .expect_notify::<User>()
            .returning(|_, _: WebhookPayload<User>| Box::pin(async move { Ok(()) }));

        let service = build_service(
            evrt,
            user_repo,
            realm_repo_for(&realm),
            ura_repo,
            MockEmailPort::new(),
            MockSmtpConfigRepository::new(),
            MockEmailTemplateRepository::new(),
            webhook_repo,
            security_event_repo,
        );

        let result = service
            .verify_email("test-realm".to_string(), raw_token.to_string())
            .await;

        assert!(result.is_ok_and(|verified| verified.verified));
    }

    #[tokio::test]
    async fn test_send_verification_email_realm_not_found() {
        let mut realm_repo = MockRealmRepository::new();
        realm_repo
            .expect_get_by_name()
            .return_once(|_| Box::pin(async move { Ok(None) }));

        let service = build_service(
            MockEmailVerificationTokenRepository::new(),
            MockUserRepository::new(),
            realm_repo,
            MockUserRequiredActionRepository::new(),
            MockEmailPort::new(),
            MockSmtpConfigRepository::new(),
            MockEmailTemplateRepository::new(),
            MockWebhookRepository::new(),
            MockSecurityEventRepository::new(),
        );

        let result = service
            .send_verification_email(
                Uuid::new_v4(),
                "nonexistent-realm".to_string(),
                "http://localhost".to_string(),
                None,
            )
            .await;

        assert!(result.is_err());
        assert!(matches!(result.unwrap_err(), CoreError::InvalidRealm));
    }

    #[tokio::test]
    async fn test_send_verification_email_success_with_template() {
        let mut realm = test_realm();
        let template = test_template(&realm);
        let smtp_config = test_smtp_config(&realm);

        // Configure realm settings with template
        let mut settings = RealmSetting::new(realm.id, Some("RS256".to_string()));
        settings.email_verification_template_id = Some(template.id);
        settings.email_verification_ttl_hours = 24;
        realm.settings = Some(settings);

        let user = test_user(&realm);
        let realm_clone = realm.clone();
        let user_clone = user.clone();
        let template_clone = template.clone();
        let smtp_clone = smtp_config.clone();

        let mut realm_repo = MockRealmRepository::new();
        realm_repo.expect_get_by_name().returning(move |_| {
            let r = realm_clone.clone();
            Box::pin(async move { Ok(Some(r)) })
        });

        let mut user_repo = MockUserRepository::new();
        user_repo.expect_get_by_id().returning(move |_| {
            let u = user_clone.clone();
            Box::pin(async move { Ok(Unscoped::new(u)) })
        });

        let mut evrt = MockEmailVerificationTokenRepository::new();
        evrt.expect_create().returning(|_| {
            let token = EmailVerificationToken {
                id: Uuid::new_v4(),
                user_id: Uuid::new_v4(),
                realm_id: Uuid::new_v4(),
                token_hash: "hash".to_string(),
                email: "test@example.com".to_string(),
                expires_at: Utc::now() + Duration::hours(24),
                created_at: Utc::now(),
                used_at: None,
            };
            Box::pin(async move { Ok(token) })
        });

        let mut et_repo = MockEmailTemplateRepository::new();
        et_repo.expect_get_by_id().returning(move |_, _| {
            let t = template_clone.clone();
            Box::pin(async move { Ok(Some(Unscoped::new(t))) })
        });

        let mut smtp_repo = MockSmtpConfigRepository::new();
        smtp_repo.expect_get_by_realm_id().returning(move |_| {
            let s = smtp_clone.clone();
            Box::pin(async move { Ok(Some(s)) })
        });

        let mut email_port = MockEmailPort::new();
        email_port
            .expect_send_email()
            .returning(|_, _, _, _, _| Box::pin(async move { Ok(()) }));

        let service = build_service(
            evrt,
            user_repo,
            realm_repo,
            MockUserRequiredActionRepository::new(),
            email_port,
            smtp_repo,
            et_repo,
            MockWebhookRepository::new(),
            MockSecurityEventRepository::new(),
        );

        let result = service
            .send_verification_email(
                user.id,
                "test-realm".to_string(),
                "http://localhost".to_string(),
                None,
            )
            .await;

        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn the_verification_email_reports_when_and_from_what_it_was_requested() {
        let mut realm = test_realm();
        let template = test_template(&realm);
        let smtp_config = test_smtp_config(&realm);

        let mut settings = RealmSetting::new(realm.id, Some("RS256".to_string()));
        settings.email_verification_template_id = Some(template.id);
        settings.email_verification_ttl_hours = 24;
        realm.settings = Some(settings);

        let user = test_user(&realm);
        let realm_clone = realm.clone();
        let user_clone = user.clone();
        let template_clone = template.clone();
        let smtp_clone = smtp_config.clone();

        let mut realm_repo = MockRealmRepository::new();
        realm_repo.expect_get_by_name().returning(move |_| {
            let r = realm_clone.clone();
            Box::pin(async move { Ok(Some(r)) })
        });

        let mut user_repo = MockUserRepository::new();
        user_repo.expect_get_by_id().returning(move |_| {
            let u = user_clone.clone();
            Box::pin(async move { Ok(Unscoped::new(u)) })
        });

        let mut evrt = MockEmailVerificationTokenRepository::new();
        evrt.expect_create().returning(|_| {
            let token = EmailVerificationToken {
                id: Uuid::new_v4(),
                user_id: Uuid::new_v4(),
                realm_id: Uuid::new_v4(),
                token_hash: "hash".to_string(),
                email: "test@example.com".to_string(),
                expires_at: Utc::now() + Duration::hours(24),
                created_at: Utc::now(),
                used_at: None,
            };
            Box::pin(async move { Ok(token) })
        });

        let mut et_repo = MockEmailTemplateRepository::new();
        et_repo.expect_get_by_id().returning(move |_, _| {
            let t = template_clone.clone();
            Box::pin(async move { Ok(Some(Unscoped::new(t))) })
        });

        let mut smtp_repo = MockSmtpConfigRepository::new();
        smtp_repo.expect_get_by_realm_id().returning(move |_| {
            let s = smtp_clone.clone();
            Box::pin(async move { Ok(Some(s)) })
        });

        let delivered_html: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let sink = Arc::clone(&delivered_html);
        let mut email_port = MockEmailPort::new();
        email_port
            .expect_send_email()
            .returning(move |_, _, _, _, html_body| {
                *sink.lock().expect("the capture lock") = html_body;
                Box::pin(async move { Ok(()) })
            });

        let service = build_service(
            evrt,
            user_repo,
            realm_repo,
            MockUserRequiredActionRepository::new(),
            email_port,
            smtp_repo,
            et_repo,
            MockWebhookRepository::new(),
            MockSecurityEventRepository::new(),
        );

        let result = service
            .send_verification_email(
                user.id,
                "test-realm".to_string(),
                "http://localhost".to_string(),
                Some("Mozilla/5.0 (X11; Linux x86_64)".to_string()),
            )
            .await;

        assert!(result.is_ok());

        let html = delivered_html
            .lock()
            .expect("the capture lock")
            .clone()
            .expect("an html body");

        assert!(
            html.contains("Mozilla/5.0 (X11; Linux x86_64)"),
            "the user agent is missing from {html}"
        );
        assert!(
            !html.contains("{{requested_at}}") && !html.contains("{{user_agent}}"),
            "a placeholder survived interpolation in {html}"
        );
    }

    #[tokio::test]
    async fn a_realm_without_a_template_sends_the_plain_text_verification_email() {
        let mut realm = test_realm();
        let smtp_config = test_smtp_config(&realm);
        realm.settings = Some(RealmSetting::new(realm.id, Some("RS256".to_string())));

        let user = test_user(&realm);
        let user_id = user.id;

        let mut realm_repo = MockRealmRepository::new();
        realm_repo.expect_get_by_name().returning(move |_| {
            let r = realm.clone();
            Box::pin(async move { Ok(Some(r)) })
        });

        let mut user_repo = MockUserRepository::new();
        user_repo.expect_get_by_id().returning(move |_| {
            let u = user.clone();
            Box::pin(async move { Ok(Unscoped::new(u)) })
        });

        let mut evrt = MockEmailVerificationTokenRepository::new();
        evrt.expect_create().times(1).returning(|input| {
            let token = EmailVerificationToken {
                id: Uuid::new_v4(),
                user_id: input.user_id,
                realm_id: input.realm_id,
                token_hash: input.token_hash,
                email: input.email,
                expires_at: input.expires_at,
                created_at: Utc::now(),
                used_at: None,
            };
            Box::pin(async move { Ok(token) })
        });

        let mut smtp_repo = MockSmtpConfigRepository::new();
        smtp_repo.expect_get_by_realm_id().returning(move |_| {
            let s = smtp_config.clone();
            Box::pin(async move { Ok(Some(s)) })
        });

        let mut email_port = MockEmailPort::new();
        email_port
            .expect_send_email()
            .withf(|_, _, _, body, html_body| {
                body.contains(
                    "http://localhost/realms/test-realm/authentication/verify-email?token=",
                ) && html_body.is_none()
            })
            .times(1)
            .returning(|_, _, _, _, _| Box::pin(async { Ok(()) }));

        let service = build_service(
            evrt,
            user_repo,
            realm_repo,
            MockUserRequiredActionRepository::new(),
            email_port,
            smtp_repo,
            MockEmailTemplateRepository::new(),
            MockWebhookRepository::new(),
            MockSecurityEventRepository::new(),
        );

        let result = service
            .send_verification_email(
                user_id,
                "test-realm".to_string(),
                "http://localhost".to_string(),
                None,
            )
            .await;

        assert!(result.is_ok(), "{result:?}");
    }

    #[tokio::test]
    async fn test_send_verification_email_no_smtp() {
        let mut realm = test_realm();
        let template = test_template(&realm);

        let mut settings = RealmSetting::new(realm.id, Some("RS256".to_string()));
        settings.email_verification_template_id = Some(template.id);
        realm.settings = Some(settings);

        let user = test_user(&realm);
        let realm_clone = realm.clone();

        let mut realm_repo = MockRealmRepository::new();
        realm_repo.expect_get_by_name().returning(move |_| {
            let r = realm_clone.clone();
            Box::pin(async move { Ok(Some(r)) })
        });

        let mut user_repo = MockUserRepository::new();
        user_repo.expect_get_by_id().returning(move |_| {
            let u = user.clone();
            Box::pin(async move { Ok(Unscoped::new(u)) })
        });

        let mut smtp_repo = MockSmtpConfigRepository::new();
        smtp_repo
            .expect_get_by_realm_id()
            .returning(|_| Box::pin(async move { Ok(None) }));

        let service = build_service(
            MockEmailVerificationTokenRepository::new(),
            user_repo,
            realm_repo,
            MockUserRequiredActionRepository::new(),
            MockEmailPort::new(),
            smtp_repo,
            MockEmailTemplateRepository::new(),
            MockWebhookRepository::new(),
            MockSecurityEventRepository::new(),
        );

        let result = service
            .send_verification_email(
                Uuid::new_v4(),
                "test-realm".to_string(),
                "http://localhost".to_string(),
                None,
            )
            .await;

        assert!(matches!(result, Err(CoreError::ServiceUnavailable(_))));
    }

    #[tokio::test]
    async fn test_send_verification_email_custom_ttl() {
        let mut realm = test_realm();
        let template = test_template(&realm);
        let smtp_config = test_smtp_config(&realm);

        let mut settings = RealmSetting::new(realm.id, Some("RS256".to_string()));
        settings.email_verification_template_id = Some(template.id);
        settings.email_verification_ttl_hours = 1; // 1 hour TTL
        realm.settings = Some(settings);

        let user = test_user(&realm);
        let realm_clone = realm.clone();
        let template_clone = template.clone();
        let smtp_clone = smtp_config.clone();

        let mut realm_repo = MockRealmRepository::new();
        realm_repo.expect_get_by_name().returning(move |_| {
            let r = realm_clone.clone();
            Box::pin(async move { Ok(Some(r)) })
        });

        let mut user_repo = MockUserRepository::new();
        user_repo.expect_get_by_id().returning(move |_| {
            let u = user.clone();
            Box::pin(async move { Ok(Unscoped::new(u)) })
        });

        let mut evrt = MockEmailVerificationTokenRepository::new();
        evrt.expect_create()
            .returning(|input: CreateEmailVerificationTokenInput| {
                // Verify TTL is approximately 1 hour
                let expected_expiry = Utc::now() + Duration::hours(1);
                let diff = (input.expires_at - expected_expiry).num_seconds().abs();
                assert!(diff < 5, "TTL should be approximately 1 hour");
                assert_eq!(input.email, "test@example.com");
                Box::pin(async move {
                    Ok(EmailVerificationToken {
                        id: Uuid::new_v4(),
                        user_id: input.user_id,
                        realm_id: input.realm_id,
                        token_hash: input.token_hash,
                        email: input.email,
                        expires_at: input.expires_at,
                        created_at: Utc::now(),
                        used_at: None,
                    })
                })
            });

        let mut et_repo = MockEmailTemplateRepository::new();
        et_repo.expect_get_by_id().returning(move |_, _| {
            let t = template_clone.clone();
            Box::pin(async move { Ok(Some(Unscoped::new(t))) })
        });

        let mut smtp_repo = MockSmtpConfigRepository::new();
        smtp_repo.expect_get_by_realm_id().returning(move |_| {
            let s = smtp_clone.clone();
            Box::pin(async move { Ok(Some(s)) })
        });

        let mut email_port = MockEmailPort::new();
        email_port
            .expect_send_email()
            .returning(|_, _, subject, body, _| {
                // Verify "1 hour" singular form in the body
                assert_eq!(subject, "Verify your email address");
                assert!(
                    body.contains("1 hour"),
                    "Body should contain '1 hour' singular form"
                );
                assert!(
                    !body.contains("hours"),
                    "Body should not contain 'hours' for 1 hour TTL"
                );
                Box::pin(async move { Ok(()) })
            });

        let service = build_service(
            evrt,
            user_repo,
            realm_repo,
            MockUserRequiredActionRepository::new(),
            email_port,
            smtp_repo,
            et_repo,
            MockWebhookRepository::new(),
            MockSecurityEventRepository::new(),
        );

        let result = service
            .send_verification_email(
                Uuid::new_v4(),
                "test-realm".to_string(),
                "http://localhost".to_string(),
                None,
            )
            .await;

        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn test_send_verification_email_send_failure_propagates() {
        let mut realm = test_realm();
        let template = test_template(&realm);
        let smtp_config = test_smtp_config(&realm);

        let mut settings = RealmSetting::new(realm.id, Some("RS256".to_string()));
        settings.email_verification_template_id = Some(template.id);
        realm.settings = Some(settings);

        let user = test_user(&realm);
        let realm_clone = realm.clone();
        let template_clone = template.clone();
        let smtp_clone = smtp_config.clone();

        let mut realm_repo = MockRealmRepository::new();
        realm_repo.expect_get_by_name().returning(move |_| {
            let r = realm_clone.clone();
            Box::pin(async move { Ok(Some(r)) })
        });

        let mut user_repo = MockUserRepository::new();
        user_repo.expect_get_by_id().returning(move |_| {
            let u = user.clone();
            Box::pin(async move { Ok(Unscoped::new(u)) })
        });

        let mut evrt = MockEmailVerificationTokenRepository::new();
        evrt.expect_create().returning(|_| {
            Box::pin(async move {
                Ok(EmailVerificationToken {
                    id: Uuid::new_v4(),
                    user_id: Uuid::new_v4(),
                    realm_id: Uuid::new_v4(),
                    token_hash: "hash".to_string(),
                    email: "test@example.com".to_string(),
                    expires_at: Utc::now() + Duration::hours(24),
                    created_at: Utc::now(),
                    used_at: None,
                })
            })
        });

        let mut et_repo = MockEmailTemplateRepository::new();
        et_repo.expect_get_by_id().returning(move |_, _| {
            let t = template_clone.clone();
            Box::pin(async move { Ok(Some(Unscoped::new(t))) })
        });

        let mut smtp_repo = MockSmtpConfigRepository::new();
        smtp_repo.expect_get_by_realm_id().returning(move |_| {
            let s = smtp_clone.clone();
            Box::pin(async move { Ok(Some(s)) })
        });

        let mut email_port = MockEmailPort::new();
        email_port.expect_send_email().returning(|_, _, _, _, _| {
            Box::pin(async move { Err(CoreError::InternalServerError) })
        });

        let service = build_service(
            evrt,
            user_repo,
            realm_repo,
            MockUserRequiredActionRepository::new(),
            email_port,
            smtp_repo,
            et_repo,
            MockWebhookRepository::new(),
            MockSecurityEventRepository::new(),
        );

        let result = service
            .send_verification_email(
                Uuid::new_v4(),
                "test-realm".to_string(),
                "http://localhost".to_string(),
                None,
            )
            .await;

        assert!(matches!(result, Err(CoreError::InternalServerError)));
    }

    #[tokio::test]
    async fn test_send_verification_email_times_out_when_email_port_hangs() {
        let mut realm = test_realm();
        let template = test_template(&realm);
        let smtp_config = test_smtp_config(&realm);

        let mut settings = RealmSetting::new(realm.id, Some("RS256".to_string()));
        settings.email_verification_template_id = Some(template.id);
        realm.settings = Some(settings);

        let user = test_user(&realm);
        let realm_clone = realm.clone();
        let template_clone = template.clone();
        let smtp_clone = smtp_config.clone();

        let mut realm_repo = MockRealmRepository::new();
        realm_repo.expect_get_by_name().returning(move |_| {
            let r = realm_clone.clone();
            Box::pin(async move { Ok(Some(r)) })
        });

        let mut user_repo = MockUserRepository::new();
        user_repo.expect_get_by_id().returning(move |_| {
            let u = user.clone();
            Box::pin(async move { Ok(Unscoped::new(u)) })
        });

        let mut evrt = MockEmailVerificationTokenRepository::new();
        evrt.expect_create().returning(|_| {
            Box::pin(async move {
                Ok(EmailVerificationToken {
                    id: Uuid::new_v4(),
                    user_id: Uuid::new_v4(),
                    realm_id: Uuid::new_v4(),
                    token_hash: "hash".to_string(),
                    email: "test@example.com".to_string(),
                    expires_at: Utc::now() + Duration::hours(24),
                    created_at: Utc::now(),
                    used_at: None,
                })
            })
        });

        let mut et_repo = MockEmailTemplateRepository::new();
        et_repo.expect_get_by_id().returning(move |_, _| {
            let t = template_clone.clone();
            Box::pin(async move { Ok(Some(Unscoped::new(t))) })
        });

        let mut smtp_repo = MockSmtpConfigRepository::new();
        smtp_repo.expect_get_by_realm_id().returning(move |_| {
            let s = smtp_clone.clone();
            Box::pin(async move { Ok(Some(s)) })
        });

        let mut email_port = MockEmailPort::new();
        email_port
            .expect_send_email()
            .returning(|_, _, _, _, _| Box::pin(future::pending()));

        let service = build_service(
            evrt,
            user_repo,
            realm_repo,
            MockUserRequiredActionRepository::new(),
            email_port,
            smtp_repo,
            et_repo,
            MockWebhookRepository::new(),
            MockSecurityEventRepository::new(),
        );

        let result = tokio::time::timeout(
            StdDuration::from_millis(50),
            service.send_verification_email(
                Uuid::new_v4(),
                "test-realm".to_string(),
                "http://localhost".to_string(),
                None,
            ),
        )
        .await;

        assert!(matches!(
            result,
            Ok(Err(CoreError::ServiceUnavailable(message)))
                if message.contains("Verification email delivery timed out")
        ));
    }
}
