use std::{collections::HashMap, fmt, sync::Arc};

use chrono::Utc;
use tracing::{debug, warn};
use uuid::Uuid;

use crate::domain::{
    common::{email::EmailPort, entities::app_errors::CoreError},
    email_template::{
        entities::{insert_request_variables, interpolate_variables},
        ports::{EmailTemplateRepository, TemplateRenderer},
    },
    realm::{
        entities::{RealmScope, SmtpConfig, UnscopedOption},
        ports::SmtpConfigRepository,
    },
    seawatch::{
        entities::{EventStatus, SecurityEvent, SecurityEventType},
        ports::SecurityEventRepository,
    },
    user::entities::User,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoginMailKind {
    MagicLink,
    PasswordReset,
}

impl LoginMailKind {
    pub(crate) fn subject(self) -> &'static str {
        match self {
            Self::MagicLink => "Your magic link",
            Self::PasswordReset => "Reset your password",
        }
    }

    pub(crate) fn email_type(self) -> &'static str {
        match self {
            Self::MagicLink => "magic_link",
            Self::PasswordReset => "reset_password",
        }
    }

    pub(crate) fn link_variable(self) -> &'static str {
        match self {
            Self::MagicLink => "magic_link",
            Self::PasswordReset => "reset_link",
        }
    }

    fn template_label(self) -> &'static str {
        match self {
            Self::MagicLink => "magic link",
            Self::PasswordReset => "reset password",
        }
    }

    fn send_label(self) -> &'static str {
        match self {
            Self::MagicLink => "magic link",
            Self::PasswordReset => "password reset",
        }
    }

    fn fallback_label(self) -> &'static str {
        match self {
            Self::MagicLink => "magic link",
            Self::PasswordReset => "password reset token",
        }
    }

    fn fallback_debug_label(self) -> &'static str {
        match self {
            Self::MagicLink => "Magic link URL",
            Self::PasswordReset => "Password reset link",
        }
    }

    pub(crate) fn template_id(self, scope: &RealmScope) -> Option<Uuid> {
        let settings = scope.settings()?;
        match self {
            Self::MagicLink => settings.magic_link_template_id,
            Self::PasswordReset => settings.reset_password_template_id,
        }
    }

    pub(crate) fn text_body(self, link: &str, ttl_minutes: i64) -> String {
        match self {
            Self::MagicLink => format!(
                "Click the link below to sign in:\n{link}\n\nThis link expires in {ttl_minutes} minutes.\n\nIf you did not request this, please ignore this email.",
            ),
            Self::PasswordReset => format!(
                "A password reset was requested for your account.\n\nClick the link below to reset your password:\n{link}\n\nThis link expires in {ttl_minutes} minutes.\n\nIf you did not request this, please ignore this email.",
            ),
        }
    }
}

#[derive(Clone)]
pub struct LoginMail {
    pub kind: LoginMailKind,
    pub scope: RealmScope,
    pub user: User,
    pub link: String,
    pub ttl_minutes: i64,
    pub user_agent: Option<String>,
}

impl fmt::Debug for LoginMail {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LoginMail")
            .field("kind", &self.kind)
            .field("realm_id", &self.scope.id())
            .field("user_id", &self.user.id)
            .finish()
    }
}

#[derive(Debug, thiserror::Error)]
#[error("the login mail queue refused the mail")]
pub struct LoginMailRejected;

pub struct LoginMailer<ES, SC, SE, ETR, TR>
where
    ES: EmailPort,
    SC: SmtpConfigRepository,
    SE: SecurityEventRepository,
    ETR: EmailTemplateRepository,
    TR: TemplateRenderer,
{
    email_port: Arc<ES>,
    smtp_config_repository: Arc<SC>,
    security_event_repository: Arc<SE>,
    email_template_repository: Arc<ETR>,
    template_renderer: Arc<TR>,
}

impl<ES, SC, SE, ETR, TR> LoginMailer<ES, SC, SE, ETR, TR>
where
    ES: EmailPort,
    SC: SmtpConfigRepository,
    SE: SecurityEventRepository,
    ETR: EmailTemplateRepository,
    TR: TemplateRenderer,
{
    pub fn new(
        email_port: Arc<ES>,
        smtp_config_repository: Arc<SC>,
        security_event_repository: Arc<SE>,
        email_template_repository: Arc<ETR>,
        template_renderer: Arc<TR>,
    ) -> Self {
        Self {
            email_port,
            smtp_config_repository,
            security_event_repository,
            email_template_repository,
            template_renderer,
        }
    }

    pub async fn deliver(&self, mail: LoginMail) {
        let kind = mail.kind;
        let realm = mail.scope.realm();

        match (
            kind.template_id(&mail.scope),
            self.smtp_config_repository.get_by_realm_id(realm.id).await,
        ) {
            (Some(template_id), Ok(Some(smtp_config))) => {
                self.send(&mail, template_id, &smtp_config).await;
            }
            (None, _) => {
                warn!(
                    "No {} email template configured for realm {}",
                    kind.template_label(),
                    realm.name
                );
                self.record_not_sent(
                    &mail,
                    "TEMPLATE_NOT_CONFIGURED",
                    format!(
                        "No {} email template configured for realm {}",
                        kind.email_type(),
                        realm.name
                    ),
                    None,
                )
                .await;
            }
            (_, _) => {
                warn!(
                    "SMTP not configured for realm, logging {} instead",
                    kind.fallback_label()
                );
                debug!("{}: {}", kind.fallback_debug_label(), mail.link);
                self.record_not_sent(
                    &mail,
                    "SMTP_NOT_CONFIGURED",
                    format!("SMTP not configured for realm {}", realm.name),
                    None,
                )
                .await;
            }
        }
    }

    async fn send(&self, mail: &LoginMail, template_id: Uuid, smtp_config: &SmtpConfig) {
        let kind = mail.kind;
        let realm = mail.scope.realm();
        let body = kind.text_body(&mail.link, mail.ttl_minutes);

        let html_body = self
            .render_email_template(
                &mail.scope,
                template_id,
                &mail.user,
                mail.user_agent.as_deref(),
                &[
                    (kind.link_variable(), mail.link.as_str()),
                    ("expiration", &format!("{} minutes", mail.ttl_minutes)),
                ],
            )
            .await
            .ok();

        match self
            .email_port
            .send_email(
                smtp_config,
                mail.user.email.as_deref().unwrap_or(""),
                kind.subject(),
                &body,
                html_body,
            )
            .await
        {
            Ok(()) => {
                let _ = self
                    .security_event_repository
                    .store_event(
                        SecurityEvent::new(
                            realm.id,
                            SecurityEventType::EmailSent,
                            EventStatus::Success,
                            mail.user.id,
                        )
                        .with_details(serde_json::json!({
                            "template_id": template_id.to_string(),
                            "email_type": kind.email_type(),
                            "user_id": mail.user.id.to_string(),
                        })),
                    )
                    .await
                    .inspect_err(|e| warn!("Failed to log email sent event: {}", e));
            }
            Err(e) => {
                warn!("Failed to send {} email: {}", kind.send_label(), e);
                self.record_not_sent(
                    mail,
                    "SMTP_SEND_FAILED",
                    format!("Failed to send {} email: {}", kind.send_label(), e),
                    Some(template_id),
                )
                .await;
            }
        }
    }

    async fn record_not_sent(
        &self,
        mail: &LoginMail,
        error_code: &str,
        reason: String,
        template_id: Option<Uuid>,
    ) {
        let mut details = serde_json::json!({
            "reason": reason,
            "email_type": mail.kind.email_type(),
            "error_code": error_code,
            "user_id": mail.user.id.to_string(),
        });
        if let (Some(template_id), Some(map)) = (template_id, details.as_object_mut()) {
            map.insert(
                "template_id".to_string(),
                serde_json::Value::String(template_id.to_string()),
            );
        }

        let _ = self
            .security_event_repository
            .store_event(
                SecurityEvent::new(
                    mail.scope.id(),
                    SecurityEventType::EmailNotSent,
                    EventStatus::Failure,
                    mail.user.id,
                )
                .with_details(details),
            )
            .await
            .inspect_err(|e| warn!("Failed to log email not sent event: {}", e));
    }

    async fn render_email_template(
        &self,
        scope: &RealmScope,
        template_id: Uuid,
        user: &User,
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

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;

    #[derive(Debug, Clone)]
    pub(crate) struct NoopTemplateRenderer;

    impl TemplateRenderer for NoopTemplateRenderer {
        fn render_to_intermediate(
            &self,
            _structure: &serde_json::Value,
        ) -> Result<String, CoreError> {
            Ok(String::new())
        }

        fn sanitize_structure(
            &self,
            structure: &serde_json::Value,
        ) -> Result<serde_json::Value, CoreError> {
            Ok(structure.clone())
        }

        fn render_to_html(&self, _intermediate: &str) -> Result<String, CoreError> {
            Ok(String::new())
        }

        fn parse_intermediate(&self, _intermediate: &str) -> Result<serde_json::Value, CoreError> {
            Ok(serde_json::json!({"children": []}))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use chrono::Utc;
    use ferriskey_domain::realm::{Realm, RealmSetting};
    use uuid::Uuid;

    use super::test_support::NoopTemplateRenderer;
    use super::*;
    use crate::domain::{
        common::{email::MockEmailPort, services::tests::create_test_realm_with_name},
        email_template::ports::MockEmailTemplateRepository,
        realm::{entities::SmtpEncryption, ports::MockSmtpConfigRepository},
        seawatch::ports::MockSecurityEventRepository,
    };

    type TestMailer = LoginMailer<
        MockEmailPort,
        MockSmtpConfigRepository,
        MockSecurityEventRepository,
        MockEmailTemplateRepository,
        NoopTemplateRenderer,
    >;

    type Sent = Arc<Mutex<Vec<(String, String, String)>>>;
    type Events = Arc<Mutex<Vec<SecurityEvent>>>;

    struct Harness {
        email_port: MockEmailPort,
        smtp: MockSmtpConfigRepository,
        events: MockSecurityEventRepository,
        templates: MockEmailTemplateRepository,
        sent: Sent,
        stored: Events,
    }

    impl Harness {
        fn new() -> Self {
            let stored: Events = Arc::new(Mutex::new(Vec::new()));
            let recorded = Arc::clone(&stored);
            let mut events = MockSecurityEventRepository::new();
            events.expect_store_event().returning(move |event| {
                if let Ok(mut guard) = recorded.lock() {
                    guard.push(event);
                }
                Box::pin(async { Ok(()) })
            });
            let mut templates = MockEmailTemplateRepository::new();
            templates
                .expect_get_by_id()
                .returning(|_, _| Box::pin(async { Ok(None) }));
            Self {
                email_port: MockEmailPort::new(),
                smtp: MockSmtpConfigRepository::new(),
                events,
                templates,
                sent: Arc::new(Mutex::new(Vec::new())),
                stored,
            }
        }

        fn with_smtp(mut self) -> Self {
            self.smtp.expect_get_by_realm_id().returning(|realm_id| {
                let config = SmtpConfig {
                    id: Uuid::new_v4(),
                    realm_id: realm_id.into(),
                    host: "smtp.example".to_string(),
                    port: 25,
                    username: "u".to_string(),
                    password: "p".to_string(),
                    from_email: "from@example.com".to_string(),
                    from_name: "From".to_string(),
                    encryption: SmtpEncryption::None,
                    created_at: Utc::now(),
                    updated_at: Utc::now(),
                };
                Box::pin(async move { Ok(Some(config)) })
            });
            self
        }

        fn without_smtp(mut self) -> Self {
            self.smtp
                .expect_get_by_realm_id()
                .returning(|_| Box::pin(async { Ok(None) }));
            self
        }

        fn sending(mut self, result: fn() -> Result<(), CoreError>) -> Self {
            let sent = Arc::clone(&self.sent);
            self.email_port
                .expect_send_email()
                .returning(move |_, to, subject, body, _| {
                    if let Ok(mut guard) = sent.lock() {
                        guard.push((to.to_string(), subject.to_string(), body.to_string()));
                    }
                    let outcome = result();
                    Box::pin(async move { outcome })
                });
            self
        }

        fn mailer(self) -> (TestMailer, Sent, Events) {
            (
                LoginMailer::new(
                    Arc::new(self.email_port),
                    Arc::new(self.smtp),
                    Arc::new(self.events),
                    Arc::new(self.templates),
                    Arc::new(NoopTemplateRenderer),
                ),
                self.sent,
                self.stored,
            )
        }
    }

    fn realm_with_templates(template: Option<Uuid>) -> Realm {
        let mut realm = create_test_realm_with_name("test-realm");
        let mut settings = RealmSetting::new(realm.id, Some("RS256".to_string()));
        settings.magic_link_template_id = template;
        settings.reset_password_template_id = template;
        realm.settings = Some(settings);
        realm
    }

    fn mail(kind: LoginMailKind, template: Option<Uuid>) -> LoginMail {
        let realm = realm_with_templates(template);
        let user = crate::domain::common::services::tests::create_test_user_with_params_and_realm(
            &realm,
            "testuser",
            "user@example.com".to_string(),
            true,
        );
        LoginMail {
            kind,
            scope: RealmScope::from_realm(realm),
            user,
            link: "https://auth.example/realms/test-realm/x?token=SECRET-TOKEN".to_string(),
            ttl_minutes: 15,
            user_agent: Some("Mozilla/5.0 (test)".to_string()),
        }
    }

    fn details(event: &SecurityEvent) -> serde_json::Value {
        event.details.clone().unwrap_or_default()
    }

    const KINDS: [(LoginMailKind, &str, &str); 2] = [
        (LoginMailKind::MagicLink, "magic_link", "Your magic link"),
        (
            LoginMailKind::PasswordReset,
            "reset_password",
            "Reset your password",
        ),
    ];

    #[tokio::test]
    async fn a_mail_with_a_template_and_smtp_is_sent_and_recorded() {
        for (kind, email_type, subject) in KINDS {
            let template = Uuid::new_v4();
            let (mailer, sent, stored) = Harness::new().with_smtp().sending(|| Ok(())).mailer();
            let mail = mail(kind, Some(template));
            let body = kind.text_body(&mail.link, mail.ttl_minutes);

            mailer.deliver(mail).await;

            let sent = sent.lock().map(|g| g.clone()).unwrap_or_default();
            assert_eq!(
                sent,
                vec![("user@example.com".to_string(), subject.to_string(), body)]
            );
            let stored = stored.lock().map(|g| g.clone()).unwrap_or_default();
            assert_eq!(stored.len(), 1);
            assert!(matches!(stored[0].event_type, SecurityEventType::EmailSent));
            let details = details(&stored[0]);
            assert_eq!(details["template_id"], template.to_string());
            assert_eq!(details["email_type"], email_type);
        }
    }

    #[tokio::test]
    async fn a_failed_send_is_recorded_as_not_sent() {
        for (kind, email_type, _) in KINDS {
            let template = Uuid::new_v4();
            let (mailer, sent, stored) = Harness::new()
                .with_smtp()
                .sending(|| Err(CoreError::InternalServerError))
                .mailer();

            mailer.deliver(mail(kind, Some(template))).await;

            assert_eq!(sent.lock().map(|g| g.len()).unwrap_or_default(), 1);
            let stored = stored.lock().map(|g| g.clone()).unwrap_or_default();
            assert_eq!(stored.len(), 1);
            assert!(matches!(
                stored[0].event_type,
                SecurityEventType::EmailNotSent
            ));
            let details = details(&stored[0]);
            assert_eq!(details["error_code"], "SMTP_SEND_FAILED");
            assert_eq!(details["email_type"], email_type);
            assert_eq!(details["template_id"], template.to_string());
        }
    }

    #[tokio::test]
    async fn a_realm_without_a_template_sends_nothing() {
        for (kind, email_type, _) in KINDS {
            let (mailer, sent, stored) = Harness::new().with_smtp().mailer();

            mailer.deliver(mail(kind, None)).await;

            assert!(sent.lock().map(|g| g.is_empty()).unwrap_or(false));
            let stored = stored.lock().map(|g| g.clone()).unwrap_or_default();
            assert_eq!(stored.len(), 1);
            assert!(matches!(
                stored[0].event_type,
                SecurityEventType::EmailNotSent
            ));
            let details = details(&stored[0]);
            assert_eq!(details["error_code"], "TEMPLATE_NOT_CONFIGURED");
            assert_eq!(details["email_type"], email_type);
        }
    }

    #[tokio::test]
    async fn a_realm_without_smtp_sends_nothing() {
        for (kind, email_type, _) in KINDS {
            let (mailer, sent, stored) = Harness::new().without_smtp().mailer();

            mailer.deliver(mail(kind, Some(Uuid::new_v4()))).await;

            assert!(sent.lock().map(|g| g.is_empty()).unwrap_or(false));
            let stored = stored.lock().map(|g| g.clone()).unwrap_or_default();
            assert_eq!(stored.len(), 1);
            assert!(matches!(
                stored[0].event_type,
                SecurityEventType::EmailNotSent
            ));
            let details = details(&stored[0]);
            assert_eq!(details["error_code"], "SMTP_NOT_CONFIGURED");
            assert_eq!(details["email_type"], email_type);
        }
    }

    #[test]
    fn the_debug_output_of_a_mail_omits_the_link() {
        for (kind, _, _) in KINDS {
            let mail = mail(kind, None);

            let printed = format!("{mail:?}");

            assert!(!printed.contains("SECRET-TOKEN"), "{printed}");
            assert!(!printed.contains("auth.example"), "{printed}");
            assert!(printed.contains("LoginMail"), "{printed}");
        }
    }
}
