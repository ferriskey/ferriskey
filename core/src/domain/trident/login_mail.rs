use std::{collections::HashMap, fmt, sync::Arc};

use chrono::{DateTime, Duration, Utc};
use tracing::{debug, warn};
use uuid::Uuid;

use crate::domain::{
    common::{email::EmailPort, entities::app_errors::CoreError, generate_uuid_v7},
    email_template::{
        entities::{insert_request_variables, interpolate_variables},
        ports::{EmailTemplateRepository, TemplateRenderer},
    },
    realm::{
        entities::{RealmId, RealmScope, SmtpConfig, UnscopedOption},
        ports::SmtpConfigRepository,
    },
    seawatch::{
        entities::{EventStatus, SecurityEvent, SecurityEventType},
        ports::SecurityEventRepository,
    },
    user::entities::{RequiredAction, User},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoginMailKind {
    MagicLink,
    PasswordReset,
    RequiredActions,
}

impl LoginMailKind {
    pub(crate) const ALL: [Self; 3] = [Self::MagicLink, Self::PasswordReset, Self::RequiredActions];

    pub(crate) fn subject(self) -> &'static str {
        match self {
            Self::MagicLink => "Your magic link",
            Self::PasswordReset => "Reset your password",
            Self::RequiredActions => "Set up your account",
        }
    }

    pub(crate) fn email_type(self) -> &'static str {
        match self {
            Self::MagicLink => "magic_link",
            Self::PasswordReset => "reset_password",
            Self::RequiredActions => "required_actions",
        }
    }

    pub(crate) fn from_email_type(email_type: &str) -> Option<Self> {
        match email_type {
            "magic_link" => Some(Self::MagicLink),
            "reset_password" => Some(Self::PasswordReset),
            "required_actions" => Some(Self::RequiredActions),
            _ => None,
        }
    }

    pub(crate) fn link_variable(self) -> &'static str {
        match self {
            Self::MagicLink => "magic_link",
            Self::PasswordReset => "reset_link",
            Self::RequiredActions => "action_link",
        }
    }

    fn template_label(self) -> &'static str {
        match self {
            Self::MagicLink => "magic link",
            Self::PasswordReset => "reset password",
            Self::RequiredActions => "required actions",
        }
    }

    fn send_label(self) -> &'static str {
        match self {
            Self::MagicLink => "magic link",
            Self::PasswordReset => "password reset",
            Self::RequiredActions => "required actions",
        }
    }

    fn fallback_label(self) -> &'static str {
        match self {
            Self::MagicLink => "magic link",
            Self::PasswordReset => "password reset token",
            Self::RequiredActions => "execute actions link",
        }
    }

    fn fallback_debug_label(self) -> &'static str {
        match self {
            Self::MagicLink => "Magic link URL",
            Self::PasswordReset => "Password reset link",
            Self::RequiredActions => "Execute actions link",
        }
    }

    pub(crate) fn has_builtin_default_template(self) -> bool {
        matches!(self, Self::RequiredActions)
    }

    pub(crate) fn template_id(self, scope: &RealmScope) -> Option<Uuid> {
        let settings = scope.settings()?;
        match self {
            Self::MagicLink => settings.magic_link_template_id,
            Self::PasswordReset => settings.reset_password_template_id,
            Self::RequiredActions => settings.required_actions_template_id,
        }
    }

    pub(crate) fn text_body(self, link: &str, minutes_left: i64) -> String {
        match self {
            Self::MagicLink => format!(
                "Click the link below to sign in:\n{link}\n\nThis link expires in {minutes_left} minutes.\n\nIf you did not request this, please ignore this email.",
            ),
            Self::PasswordReset => format!(
                "A password reset was requested for your account.\n\nClick the link below to reset your password:\n{link}\n\nThis link expires in {minutes_left} minutes.\n\nIf you did not request this, please ignore this email.",
            ),
            Self::RequiredActions => format!(
                "An administrator has invited you to complete your account setup.\n\nOpen the link below to continue:\n{link}\n\nThis link expires in {minutes_left} minutes.\n\nIf you did not expect this message, please contact your administrator.",
            ),
        }
    }
}

fn action_label(action: &RequiredAction) -> &'static str {
    match action {
        RequiredAction::UpdatePassword => "Update password",
        RequiredAction::ConfigureOtp => "Configure authenticator app (OTP)",
        RequiredAction::ConfigurePasskey => "Configure passkey",
        RequiredAction::VerifyEmail => "Verify email address",
    }
}

fn escape_html(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn format_expiration(minutes_left: i64) -> String {
    if minutes_left >= 60 && minutes_left % 60 == 0 {
        let hours = minutes_left / 60;
        if hours == 1 {
            "1 hour".to_string()
        } else {
            format!("{hours} hours")
        }
    } else if minutes_left == 1 {
        "1 minute".to_string()
    } else {
        format!("{minutes_left} minutes")
    }
}

#[derive(Clone)]
pub struct LoginMail {
    pub kind: LoginMailKind,
    pub scope: RealmScope,
    pub user: User,
    pub link: String,
    pub requested_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub user_agent: Option<String>,
    pub actions: Vec<RequiredAction>,
}

impl LoginMail {
    fn minutes_left(&self, now: DateTime<Utc>) -> Option<i64> {
        let seconds = (self.expires_at - now).num_seconds();

        (seconds > 0).then_some((seconds + 59) / 60)
    }

    fn user_display_name(&self) -> String {
        let full = [
            self.user.firstname.as_deref().unwrap_or_default().trim(),
            self.user.lastname.as_deref().unwrap_or_default().trim(),
        ]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ");

        if !full.is_empty() {
            full
        } else if !self.user.username.trim().is_empty() {
            self.user.username.clone()
        } else {
            self.user.email.clone().unwrap_or_default()
        }
    }

    fn formatted_actions_list(&self) -> String {
        self.actions
            .iter()
            .map(action_label)
            .collect::<Vec<_>>()
            .join(", ")
    }

    fn text_body(&self, minutes_left: i64) -> String {
        if self.kind != LoginMailKind::RequiredActions {
            return self.kind.text_body(&self.link, minutes_left);
        }

        let name = self.user_display_name();
        let greeting = if name.is_empty() {
            "Hello,".to_string()
        } else {
            format!("Hello {name},")
        };
        let actions_section = if self.actions.is_empty() {
            String::new()
        } else {
            let items = self
                .actions
                .iter()
                .map(|a| format!("- {}", action_label(a)))
                .collect::<Vec<_>>()
                .join("\n");
            format!("\n\nRequired steps:\n{items}")
        };
        let expiry = format_expiration(minutes_left);

        format!(
            "{greeting}\n\nAn administrator has invited you to finish setting up your account.{actions_section}\n\nContinue here:\n{}\n\nThis link expires in {expiry}.\n\nIf you did not expect this message, please contact your administrator.",
            self.link,
        )
    }

    fn default_html_body(&self, minutes_left: i64) -> Option<String> {
        if self.kind != LoginMailKind::RequiredActions {
            return None;
        }

        let name = escape_html(&self.user_display_name());
        let greeting = if name.is_empty() {
            "Hello,".to_string()
        } else {
            format!("Hello {name},")
        };
        let actions_html = if self.actions.is_empty() {
            String::new()
        } else {
            let items = self
                .actions
                .iter()
                .map(|a| format!("<li>{}</li>", escape_html(action_label(a))))
                .collect::<Vec<_>>()
                .join("");
            format!("<p>Complete the following steps:</p><ul>{items}</ul>")
        };
        let link = escape_html(&self.link);
        let expiry = escape_html(&format_expiration(minutes_left));

        Some(format!(
            "<!doctype html><html><body style=\"font-family:sans-serif;line-height:1.5;color:#111827;\">\
<h2>Set up your account</h2>\
<p>{greeting}</p>\
<p>An administrator has invited you to finish setting up your account.</p>\
{actions_html}\
<p style=\"margin:24px 0;\"><a href=\"{link}\" style=\"display:inline-block;padding:12px 20px;background:#111827;color:#ffffff;text-decoration:none;border-radius:6px;\">Set up your account</a></p>\
<p>This link expires in {expiry}.</p>\
<p style=\"color:#6b7280;font-size:12px;\">If the button does not work, copy and paste this link into your browser: {link}</p>\
</body></html>"
        ))
    }

    fn template_variables(&self, minutes_left: i64) -> HashMap<String, String> {
        let mut variables = HashMap::new();
        variables.insert(
            "user.first_name".to_string(),
            self.user.firstname.clone().unwrap_or_default(),
        );
        variables.insert(
            "user.last_name".to_string(),
            self.user.lastname.clone().unwrap_or_default(),
        );
        variables.insert("user.name".to_string(), self.user_display_name());
        variables.insert(
            "user.email".to_string(),
            self.user.email.clone().unwrap_or_default(),
        );
        insert_request_variables(
            &mut variables,
            self.requested_at,
            self.user_agent.as_deref(),
        );
        variables.insert(self.kind.link_variable().to_string(), self.link.clone());
        let expiration = if self.kind == LoginMailKind::RequiredActions {
            format_expiration(minutes_left)
        } else {
            format!("{minutes_left} minutes")
        };
        variables.insert("expiration".to_string(), expiration);
        if self.kind == LoginMailKind::RequiredActions {
            variables.insert("actions".to_string(), self.formatted_actions_list());
        }
        variables
    }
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

const PENDING_TOKEN_HASH_PREFIX: &str = "pending:";

pub(crate) fn pending_token_hash(token_id: Uuid) -> String {
    format!("{PENDING_TOKEN_HASH_PREFIX}{token_id}")
}

pub(crate) fn is_pending_token_hash(hash: &str) -> bool {
    hash.starts_with(PENDING_TOKEN_HASH_PREFIX)
}

pub(crate) fn pending_token_hash_pattern() -> String {
    format!("{PENDING_TOKEN_HASH_PREFIX}%")
}

const RETRY_BASE_SECONDS: i64 = 15;
const RETRY_CAP_SECONDS: i64 = 300;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedLoginMail {
    pub id: Uuid,
    pub kind: LoginMailKind,
    pub realm_id: RealmId,
    pub user_id: Uuid,
    pub email: String,
    pub token_id: Uuid,
    pub base_url: String,
    pub user_agent: Option<String>,
    pub requested_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub attempt_count: u32,
    pub leased_until: Option<DateTime<Utc>>,
    pub actions: Vec<RequiredAction>,
}

impl QueuedLoginMail {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        kind: LoginMailKind,
        realm_id: RealmId,
        user_id: Uuid,
        email: String,
        token_id: Uuid,
        base_url: String,
        user_agent: Option<String>,
        requested_at: DateTime<Utc>,
        expires_at: DateTime<Utc>,
    ) -> Self {
        Self {
            id: generate_uuid_v7(),
            kind,
            realm_id,
            user_id,
            email,
            token_id,
            base_url,
            user_agent,
            requested_at,
            expires_at,
            attempt_count: 0,
            leased_until: None,
            actions: Vec::new(),
        }
    }

    pub fn with_actions(mut self, actions: Vec<RequiredAction>) -> Self {
        self.actions = actions;
        self
    }

    pub fn retry_delay(&self) -> Duration {
        let doublings = self.attempt_count.saturating_sub(1).min(16);
        let seconds = RETRY_BASE_SECONDS
            .saturating_mul(1_i64 << doublings)
            .min(RETRY_CAP_SECONDS);

        Duration::seconds(seconds)
    }

    pub(crate) fn is_expired(&self, now: DateTime<Utc>) -> bool {
        self.expires_at <= now
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    Sent,
    Dropped,
    Discarded,
    Failed,
}

#[derive(Debug, Clone)]
pub struct Attempted {
    pub delivery: Delivery,
    pub event: Option<SecurityEvent>,
}

impl Attempted {
    pub(crate) fn dropped() -> Self {
        Self {
            delivery: Delivery::Dropped,
            event: None,
        }
    }

    pub(crate) fn discarded() -> Self {
        Self {
            delivery: Delivery::Discarded,
            event: None,
        }
    }

    pub(crate) fn failed() -> Self {
        Self {
            delivery: Delivery::Failed,
            event: None,
        }
    }
}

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

    pub async fn record(&self, event: SecurityEvent) {
        let _ = self
            .security_event_repository
            .store_event(event)
            .await
            .inspect_err(|e| warn!("Failed to log a login mail event: {}", e));
    }

    pub async fn lookup_smtp_config(
        &self,
        realm_id: RealmId,
    ) -> Result<Option<SmtpConfig>, CoreError> {
        self.smtp_config_repository.get_by_realm_id(realm_id).await
    }

    pub async fn deliver(&self, mail: LoginMail) -> Attempted {
        let smtp = self.lookup_smtp_config(mail.scope.realm().id).await;
        self.deliver_with_smtp(mail, smtp).await
    }

    pub async fn deliver_with_smtp(
        &self,
        mail: LoginMail,
        smtp: Result<Option<SmtpConfig>, CoreError>,
    ) -> Attempted {
        let kind = mail.kind;
        let realm = mail.scope.realm();

        let Some(minutes_left) = mail.minutes_left(Utc::now()) else {
            warn!(
                user_id = %mail.user.id,
                email_type = kind.email_type(),
                "The link expired before its mail could be sent"
            );
            return not_sent(
                Delivery::Dropped,
                &mail,
                "LINK_EXPIRED",
                "The link expired before its mail could be sent".to_string(),
                None,
            );
        };

        match (
            kind.template_id(&mail.scope),
            kind.has_builtin_default_template(),
            smtp,
        ) {
            (Some(template_id), _, Ok(Some(smtp_config))) => {
                self.send(&mail, minutes_left, Some(template_id), &smtp_config)
                    .await
            }
            (None, true, Ok(Some(smtp_config))) => {
                self.send(&mail, minutes_left, None, &smtp_config).await
            }
            (None, false, _) => {
                warn!(
                    "No {} email template configured for realm {}",
                    kind.template_label(),
                    realm.name
                );
                not_sent(
                    Delivery::Dropped,
                    &mail,
                    "TEMPLATE_NOT_CONFIGURED",
                    format!(
                        "No {} email template configured for realm {}",
                        kind.email_type(),
                        realm.name
                    ),
                    None,
                )
            }
            (_, _, Err(e)) => {
                warn!(
                    error = ?e,
                    "Failed to read the SMTP configuration of realm {}, the mail will be retried",
                    realm.name
                );
                Attempted::failed()
            }
            (_, _, Ok(None)) => {
                if kind == LoginMailKind::RequiredActions {
                    warn!(
                        user_id = %mail.user.id,
                        realm = %realm.name,
                        "SMTP not configured for realm, dropping execute-actions mail without logging the link"
                    );
                } else {
                    warn!(
                        "SMTP not configured for realm, logging {} instead",
                        kind.fallback_label()
                    );
                    debug!("{}: {}", kind.fallback_debug_label(), mail.link);
                }
                not_sent(
                    Delivery::Dropped,
                    &mail,
                    "SMTP_NOT_CONFIGURED",
                    format!("SMTP not configured for realm {}", realm.name),
                    None,
                )
            }
        }
    }

    async fn send(
        &self,
        mail: &LoginMail,
        minutes_left: i64,
        template_id: Option<Uuid>,
        smtp_config: &SmtpConfig,
    ) -> Attempted {
        let kind = mail.kind;
        let realm = mail.scope.realm();
        let body = mail.text_body(minutes_left);

        let html_body = match template_id {
            Some(id) => self
                .render_email_template(&mail.scope, id, &mail.template_variables(minutes_left))
                .await
                .ok()
                .or_else(|| mail.default_html_body(minutes_left)),
            None => mail.default_html_body(minutes_left),
        };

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
                let mut details = serde_json::json!({
                    "email_type": kind.email_type(),
                    "user_id": mail.user.id.to_string(),
                });
                if let (Some(template_id), Some(map)) = (template_id, details.as_object_mut()) {
                    map.insert(
                        "template_id".to_string(),
                        serde_json::Value::String(template_id.to_string()),
                    );
                }
                Attempted {
                    delivery: Delivery::Sent,
                    event: Some(
                        SecurityEvent::new(
                            realm.id,
                            SecurityEventType::EmailSent,
                            EventStatus::Success,
                            mail.user.id,
                        )
                        .with_details(details),
                    ),
                }
            }
            Err(e) => {
                warn!("Failed to send {} email: {}", kind.send_label(), e);
                not_sent(
                    Delivery::Failed,
                    mail,
                    "SMTP_SEND_FAILED",
                    format!("Failed to send {} email: {}", kind.send_label(), e),
                    template_id,
                )
            }
        }
    }

    async fn render_email_template(
        &self,
        scope: &RealmScope,
        template_id: Uuid,
        variables: &HashMap<String, String>,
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

        Ok(interpolate_variables(&html, variables))
    }
}

fn not_sent(
    delivery: Delivery,
    mail: &LoginMail,
    error_code: &str,
    reason: String,
    template_id: Option<Uuid>,
) -> Attempted {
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

    Attempted {
        delivery,
        event: Some(
            SecurityEvent::new(
                mail.scope.id(),
                SecurityEventType::EmailNotSent,
                EventStatus::Failure,
                mail.user.id,
            )
            .with_details(details),
        ),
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

    async fn deliver(mailer: &TestMailer, mail: LoginMail) -> Delivery {
        let attempted = mailer.deliver(mail).await;
        if let Some(event) = attempted.event {
            mailer.record(event).await;
        }
        attempted.delivery
    }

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

        fn with_failing_smtp_lookup(mut self) -> Self {
            self.smtp
                .expect_get_by_realm_id()
                .returning(|_| Box::pin(async { Err(CoreError::InternalServerError) }));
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
        settings.required_actions_template_id = template;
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
            requested_at: Utc::now(),
            expires_at: Utc::now() + chrono::Duration::minutes(15),
            user_agent: Some("Mozilla/5.0 (test)".to_string()),
            actions: Vec::new(),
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
            let body = kind.text_body(&mail.link, 15);

            deliver(&mailer, mail).await;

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

            deliver(&mailer, mail(kind, Some(template))).await;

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

            deliver(&mailer, mail(kind, None)).await;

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
    async fn a_failed_smtp_lookup_is_a_failure_that_sends_and_records_nothing() {
        for (kind, _, _) in KINDS {
            let (mailer, sent, stored) = Harness::new().with_failing_smtp_lookup().mailer();

            let outcome = deliver(&mailer, mail(kind, Some(Uuid::new_v4()))).await;

            assert_eq!(outcome, Delivery::Failed);
            assert!(sent.lock().map(|g| g.is_empty()).unwrap_or(false));
            assert!(stored.lock().map(|g| g.is_empty()).unwrap_or(false));
        }
    }

    #[tokio::test]
    async fn a_realm_without_a_template_stays_dropped_when_the_smtp_lookup_fails() {
        for (kind, _, _) in KINDS {
            let (mailer, _, stored) = Harness::new().with_failing_smtp_lookup().mailer();

            let outcome = deliver(&mailer, mail(kind, None)).await;

            assert_eq!(outcome, Delivery::Dropped);
            let stored = stored.lock().map(|g| g.clone()).unwrap_or_default();
            assert_eq!(stored.len(), 1);
            assert_eq!(details(&stored[0])["error_code"], "TEMPLATE_NOT_CONFIGURED");
        }
    }

    #[tokio::test]
    async fn a_realm_without_smtp_sends_nothing() {
        for (kind, email_type, _) in KINDS {
            let (mailer, sent, stored) = Harness::new().without_smtp().mailer();

            deliver(&mailer, mail(kind, Some(Uuid::new_v4()))).await;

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

    fn queued_for(kind: LoginMailKind, waited: i64, left: i64) -> LoginMail {
        let mut mail = mail(kind, Some(Uuid::new_v4()));
        mail.requested_at = Utc::now() - chrono::Duration::minutes(waited);
        mail.expires_at = Utc::now() + chrono::Duration::minutes(left);
        mail
    }

    #[tokio::test]
    async fn the_body_states_the_time_left_when_the_mail_is_sent() {
        for (kind, _, _) in KINDS {
            let (mailer, sent, _) = Harness::new().with_smtp().sending(|| Ok(())).mailer();

            deliver(&mailer, queued_for(kind, 20, 10)).await;

            let sent = sent.lock().map(|g| g.clone()).unwrap_or_default();
            assert_eq!(sent.len(), 1);
            assert!(sent[0].2.contains("expires in 10 minutes"), "{}", sent[0].2);
        }
    }

    #[tokio::test]
    async fn a_mail_whose_link_expired_in_the_queue_is_not_sent() {
        for (kind, email_type, _) in KINDS {
            let (mailer, sent, stored) = Harness::new().with_smtp().sending(|| Ok(())).mailer();

            deliver(&mailer, queued_for(kind, 31, -1)).await;

            assert!(sent.lock().map(|g| g.is_empty()).unwrap_or(false));
            let stored = stored.lock().map(|g| g.clone()).unwrap_or_default();
            assert_eq!(stored.len(), 1);
            assert!(matches!(
                stored[0].event_type,
                SecurityEventType::EmailNotSent
            ));
            let details = details(&stored[0]);
            assert_eq!(details["error_code"], "LINK_EXPIRED");
            assert_eq!(details["email_type"], email_type);
        }
    }

    #[test]
    fn the_template_carries_the_time_of_the_request_and_the_time_left() {
        for (kind, _, _) in KINDS {
            let mail = queued_for(kind, 20, 10);

            let variables = mail.template_variables(10);

            assert_eq!(
                variables["requested_at"],
                mail.requested_at
                    .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
            );
            assert_eq!(variables["expiration"], "10 minutes");
            assert_eq!(variables["user_agent"], "Mozilla/5.0 (test)");
            assert_eq!(variables[kind.link_variable()], mail.link);
        }
    }

    #[test]
    fn the_time_left_rounds_up_to_the_minute_and_ends_at_expiry() {
        let now = Utc::now();
        let mut mail = mail(LoginMailKind::MagicLink, None);

        mail.expires_at = now + chrono::Duration::seconds(15 * 60 - 2);
        assert_eq!(mail.minutes_left(now), Some(15));
        mail.expires_at = now + chrono::Duration::seconds(1);
        assert_eq!(mail.minutes_left(now), Some(1));
        mail.expires_at = now;
        assert_eq!(mail.minutes_left(now), None);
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

    #[tokio::test]
    async fn required_actions_uses_builtin_setup_template_when_none_configured() {
        let (mailer, sent, stored) = Harness::new().with_smtp().sending(|| Ok(())).mailer();
        let mut action_mail = mail(LoginMailKind::RequiredActions, None);
        action_mail.user.firstname = Some("Ada".to_string());
        action_mail.user.lastname = Some("Lovelace".to_string());
        action_mail.actions = vec![RequiredAction::UpdatePassword, RequiredAction::ConfigureOtp];
        action_mail.expires_at = Utc::now() + chrono::Duration::hours(12);

        let outcome = deliver(&mailer, action_mail).await;

        assert_eq!(outcome, Delivery::Sent);
        let sent = sent.lock().map(|g| g.clone()).unwrap_or_default();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].0, "user@example.com");
        assert_eq!(sent[0].1, "Set up your account");
        assert!(sent[0].2.contains("Hello Ada Lovelace,"), "{}", sent[0].2);
        assert!(sent[0].2.contains("Update password"), "{}", sent[0].2);
        assert!(
            sent[0].2.contains("Configure authenticator app (OTP)"),
            "{}",
            sent[0].2
        );
        assert!(sent[0].2.contains("12 hours"), "{}", sent[0].2);
        assert!(!sent[0].2.contains("password reset was requested"));

        let stored = stored.lock().map(|g| g.clone()).unwrap_or_default();
        assert_eq!(stored.len(), 1);
        assert!(matches!(stored[0].event_type, SecurityEventType::EmailSent));
        assert_eq!(details(&stored[0])["email_type"], "required_actions");
    }

    #[test]
    fn required_actions_template_variables_include_actions_link_expiry_and_user_name() {
        let mut action_mail = mail(LoginMailKind::RequiredActions, Some(Uuid::new_v4()));
        action_mail.user.firstname = Some("Ada".to_string());
        action_mail.user.lastname = Some("Lovelace".to_string());
        action_mail.actions = vec![RequiredAction::UpdatePassword, RequiredAction::VerifyEmail];

        let vars = action_mail.template_variables(720);

        assert_eq!(vars["user.name"], "Ada Lovelace");
        assert_eq!(vars["action_link"], action_mail.link);
        assert_eq!(vars["actions"], "Update password, Verify email address");
        assert_eq!(vars["expiration"], "12 hours");
    }
}
