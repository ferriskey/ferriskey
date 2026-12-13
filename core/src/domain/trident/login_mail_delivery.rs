use std::sync::Arc;

use chrono::{Duration, Utc};
use tracing::warn;

use crate::domain::{
    common::{email::EmailPort, entities::app_errors::CoreError, generate_random_token},
    crypto::HasherRepository,
    email_template::ports::{EmailTemplateRepository, TemplateRenderer},
    realm::{
        entities::RealmScope,
        ports::{RealmRepository, SmtpConfigRepository},
    },
    seawatch::ports::SecurityEventRepository,
    trident::{
        login_mail::{Delivery, LoginMail, LoginMailKind, LoginMailer, QueuedLoginMail},
        ports::{LoginMailOutbox, MagicLinkRepository, PasswordResetTokenRepository},
    },
    user::ports::UserRepository,
};

pub const MAX_IN_FLIGHT: u32 = 4;
pub const LEASE_SECONDS: i64 = 120;

pub struct LoginMailDelivery<O, RR, UR, H, ML, PRT, ES, SC, SE, ETR, TR>
where
    O: LoginMailOutbox,
    RR: RealmRepository,
    UR: UserRepository,
    H: HasherRepository,
    ML: MagicLinkRepository,
    PRT: PasswordResetTokenRepository,
    ES: EmailPort,
    SC: SmtpConfigRepository,
    SE: SecurityEventRepository,
    ETR: EmailTemplateRepository,
    TR: TemplateRenderer,
{
    outbox: Arc<O>,
    realm_repository: Arc<RR>,
    user_repository: Arc<UR>,
    hasher_repository: Arc<H>,
    magic_link_repository: Arc<ML>,
    password_reset_token_repository: Arc<PRT>,
    mailer: LoginMailer<ES, SC, SE, ETR, TR>,
}

impl<O, RR, UR, H, ML, PRT, ES, SC, SE, ETR, TR>
    LoginMailDelivery<O, RR, UR, H, ML, PRT, ES, SC, SE, ETR, TR>
where
    O: LoginMailOutbox,
    RR: RealmRepository,
    UR: UserRepository,
    H: HasherRepository,
    ML: MagicLinkRepository,
    PRT: PasswordResetTokenRepository,
    ES: EmailPort,
    SC: SmtpConfigRepository,
    SE: SecurityEventRepository,
    ETR: EmailTemplateRepository,
    TR: TemplateRenderer,
{
    pub fn new(
        outbox: Arc<O>,
        realm_repository: Arc<RR>,
        user_repository: Arc<UR>,
        hasher_repository: Arc<H>,
        magic_link_repository: Arc<ML>,
        password_reset_token_repository: Arc<PRT>,
        mailer: LoginMailer<ES, SC, SE, ETR, TR>,
    ) -> Self {
        Self {
            outbox,
            realm_repository,
            user_repository,
            hasher_repository,
            magic_link_repository,
            password_reset_token_repository,
            mailer,
        }
    }

    pub async fn claim(&self, limit: u32) -> Vec<QueuedLoginMail> {
        match self
            .outbox
            .claim_due(limit, Duration::seconds(LEASE_SECONDS))
            .await
        {
            Ok(claimed) => claimed,
            Err(e) => {
                warn!(error = ?e, "Failed to claim the login mails that are due");
                Vec::new()
            }
        }
    }

    pub async fn process(&self, queued: &QueuedLoginMail) {
        let settled = match self.attempt(queued).await {
            Ok(Delivery::Sent | Delivery::Dropped) => self.outbox.complete(queued).await,
            Ok(Delivery::Failed) => self.retry_later(queued).await,
            Err(e) => {
                warn!(
                    mail_id = %queued.id,
                    email_type = queued.kind.email_type(),
                    error = ?e,
                    "Failed to prepare a login mail, it will be retried"
                );
                self.retry_later(queued).await
            }
        };

        if let Err(e) = settled {
            warn!(mail_id = %queued.id, error = ?e, "Failed to settle a login mail in the outbox");
        }
    }

    pub async fn postpone(&self, queued: &QueuedLoginMail) {
        if let Err(e) = self.retry_later(queued).await {
            warn!(mail_id = %queued.id, error = ?e, "Failed to postpone a login mail in the outbox");
        }
    }

    async fn retry_later(&self, queued: &QueuedLoginMail) -> Result<(), CoreError> {
        self.outbox
            .retry_at(queued, Utc::now() + queued.retry_delay())
            .await
    }

    async fn attempt(&self, queued: &QueuedLoginMail) -> Result<Delivery, CoreError> {
        let Some(mut realm) = self.realm_repository.get_by_id(queued.realm_id).await? else {
            return Ok(Delivery::Dropped);
        };
        realm.settings = self
            .realm_repository
            .get_realm_settings(queued.realm_id)
            .await?;
        let scope = RealmScope::from_realm(realm);

        let user = match self.user_repository.get_by_id(queued.user_id).await {
            Ok(user) => user,
            Err(CoreError::NotFound) => return Ok(Delivery::Dropped),
            Err(e) => return Err(e),
        };
        let Ok(user) = user.in_realm(&scope) else {
            return Ok(Delivery::Dropped);
        };

        let link = if queued.is_expired(Utc::now()) {
            String::new()
        } else {
            let Some(link) = self.mint_link(queued, &scope).await? else {
                return Ok(Delivery::Dropped);
            };
            link
        };

        Ok(self
            .mailer
            .deliver(LoginMail {
                kind: queued.kind,
                scope,
                user: user.into_inner(),
                link,
                requested_at: queued.requested_at,
                expires_at: queued.expires_at,
                user_agent: queued.user_agent.clone(),
            })
            .await)
    }

    async fn mint_link(
        &self,
        queued: &QueuedLoginMail,
        scope: &RealmScope,
    ) -> Result<Option<String>, CoreError> {
        let token = generate_random_token();
        let hash = self
            .hasher_repository
            .hash_magic_token(&token)
            .await
            .map_err(|_| CoreError::InternalServerError)?;

        let replaced = match queued.kind {
            LoginMailKind::MagicLink => {
                self.magic_link_repository
                    .replace_token_hash(
                        queued.token_id,
                        queued.user_id,
                        queued.realm_id.into(),
                        &hash,
                    )
                    .await?
            }
            LoginMailKind::PasswordReset => {
                self.password_reset_token_repository
                    .replace_token_hash(
                        queued.token_id,
                        queued.user_id,
                        queued.realm_id.into(),
                        &hash.hash,
                    )
                    .await?
            }
        };
        if !replaced {
            return Ok(None);
        }

        Ok(Some(match queued.kind {
            LoginMailKind::MagicLink => format!(
                "{}/realms/{}/authentication/magic-link?token_id={}&magic_token={}",
                queued.base_url,
                scope.name(),
                queued.token_id,
                token
            ),
            LoginMailKind::PasswordReset => format!(
                "{}/realms/{}/authentication/reset-password?token_id={}&token={}",
                queued.base_url,
                scope.name(),
                queued.token_id,
                token
            ),
        }))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use futures::future::join_all;

    use chrono::{DateTime, Utc};
    use ferriskey_domain::realm::{Realm, RealmSetting};
    use uuid::Uuid;

    use super::*;
    use crate::domain::{
        common::{email::MockEmailPort, services::tests::create_test_realm_with_name},
        crypto::HashResult,
        email_template::ports::MockEmailTemplateRepository,
        realm::{
            entities::{SmtpConfig, SmtpEncryption, Unscoped},
            ports::{MockRealmRepository, MockSmtpConfigRepository},
        },
        seawatch::{
            entities::{SecurityEvent, SecurityEventType},
            ports::MockSecurityEventRepository,
        },
        trident::{
            login_mail::test_support::NoopTemplateRenderer,
            ports::{
                MockLoginMailOutbox, MockMagicLinkRepository, MockPasswordResetTokenRepository,
            },
        },
        user::{entities::User, ports::MockUserRepository},
    };
    use ferriskey_security::crypto::ports::MockHasherRepository;

    type TestDelivery = LoginMailDelivery<
        MockLoginMailOutbox,
        MockRealmRepository,
        MockUserRepository,
        MockHasherRepository,
        MockMagicLinkRepository,
        MockPasswordResetTokenRepository,
        MockEmailPort,
        MockSmtpConfigRepository,
        MockSecurityEventRepository,
        MockEmailTemplateRepository,
        NoopTemplateRenderer,
    >;

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum RealmLookup {
        Found,
        Missing,
        Failing,
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum UserLookup {
        Found,
        Missing,
        Failing,
    }

    #[derive(Clone, Copy)]
    enum SendOutcome {
        Accepted,
        Refused,
    }

    struct Scenario {
        realm: RealmLookup,
        user: UserLookup,
        replaced: bool,
        template: Option<Uuid>,
        smtp: bool,
        smtp_lookup_fails: bool,
        send: SendOutcome,
    }

    impl Scenario {
        fn sendable() -> Self {
            Self {
                realm: RealmLookup::Found,
                user: UserLookup::Found,
                replaced: true,
                template: Some(Uuid::new_v4()),
                smtp: true,
                smtp_lookup_fails: false,
                send: SendOutcome::Accepted,
            }
        }
    }

    #[derive(Default)]
    struct Probe {
        completed: Mutex<Vec<Uuid>>,
        retried: Mutex<Vec<(Uuid, DateTime<Utc>)>>,
        replaced: Mutex<Vec<(&'static str, Uuid, String)>>,
        owners: Mutex<Vec<(Uuid, Uuid, Uuid)>>,
        sent: Mutex<Vec<(String, String)>>,
        events: Mutex<Vec<SecurityEvent>>,
        claims: Mutex<Vec<(u32, Duration)>>,
    }

    impl Probe {
        fn completed(&self) -> Vec<Uuid> {
            self.completed.lock().map(|g| g.clone()).unwrap_or_default()
        }

        fn retried(&self) -> Vec<(Uuid, DateTime<Utc>)> {
            self.retried.lock().map(|g| g.clone()).unwrap_or_default()
        }

        fn replaced(&self) -> Vec<(&'static str, Uuid, String)> {
            self.replaced.lock().map(|g| g.clone()).unwrap_or_default()
        }

        fn owners(&self) -> Vec<(Uuid, Uuid, Uuid)> {
            self.owners.lock().map(|g| g.clone()).unwrap_or_default()
        }

        fn sent(&self) -> Vec<(String, String)> {
            self.sent.lock().map(|g| g.clone()).unwrap_or_default()
        }

        fn events(&self) -> Vec<SecurityEvent> {
            self.events.lock().map(|g| g.clone()).unwrap_or_default()
        }

        fn claims(&self) -> Vec<(u32, Duration)> {
            self.claims.lock().map(|g| g.clone()).unwrap_or_default()
        }

        fn error_codes(&self) -> Vec<String> {
            self.events()
                .iter()
                .map(|event| {
                    event.details.clone().unwrap_or_default()["error_code"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string()
                })
                .collect()
        }
    }

    fn realm_without_settings() -> Realm {
        create_test_realm_with_name("test-realm")
    }

    fn settings_for(realm: &Realm, template: Option<Uuid>) -> RealmSetting {
        let mut settings = RealmSetting::new(realm.id, Some("RS256".to_string()));
        settings.magic_link_template_id = template;
        settings.reset_password_template_id = template;
        settings
    }

    fn user_of(realm: &Realm) -> User {
        crate::domain::common::services::tests::create_test_user_with_params_and_realm(
            realm,
            "testuser",
            "user@example.com".to_string(),
            true,
        )
    }

    fn queued(
        realm: &Realm,
        user: &User,
        kind: LoginMailKind,
        attempts: u32,
        minutes_left: i64,
    ) -> QueuedLoginMail {
        let mut mail = QueuedLoginMail::new(
            kind,
            realm.id,
            user.id,
            Uuid::new_v4(),
            "https://auth.example".to_string(),
            Some("Mozilla/5.0 (test)".to_string()),
            Utc::now() - Duration::minutes(1),
            Utc::now() + Duration::minutes(minutes_left),
        );
        mail.attempt_count = attempts;
        mail
    }

    fn build(scenario: &Scenario, mails: Vec<QueuedLoginMail>) -> (TestDelivery, Arc<Probe>) {
        let probe = Arc::new(Probe::default());
        let realm = realm_without_settings();
        let user = user_of(&realm);

        let mut outbox = MockLoginMailOutbox::new();
        let claims = Arc::clone(&probe);
        outbox.expect_claim_due().returning(move |limit, lease| {
            if let Ok(mut guard) = claims.claims.lock() {
                guard.push((limit, lease));
            }
            let mails = mails.clone();
            Box::pin(async move { Ok(mails) })
        });
        let done = Arc::clone(&probe);
        outbox.expect_complete().returning(move |mail| {
            if let Ok(mut guard) = done.completed.lock() {
                guard.push(mail.id);
            }
            Box::pin(async { Ok(()) })
        });
        let later = Arc::clone(&probe);
        outbox.expect_retry_at().returning(move |mail, at| {
            if let Ok(mut guard) = later.retried.lock() {
                guard.push((mail.id, at));
            }
            Box::pin(async { Ok(()) })
        });

        let mut realms = MockRealmRepository::new();
        let lookup = scenario.realm;
        let found = realm.clone();
        realms.expect_get_by_id().returning(move |_| {
            let found = found.clone();
            Box::pin(async move {
                match lookup {
                    RealmLookup::Found => Ok(Some(found)),
                    RealmLookup::Missing => Ok(None),
                    RealmLookup::Failing => Err(CoreError::InternalServerError),
                }
            })
        });
        let settings = settings_for(&realm, scenario.template);
        realms.expect_get_realm_settings().returning(move |_| {
            let settings = settings.clone();
            Box::pin(async move { Ok(Some(settings)) })
        });

        let mut users = MockUserRepository::new();
        let lookup = scenario.user;
        users.expect_get_by_id().returning(move |_| {
            let user = user.clone();
            Box::pin(async move {
                match lookup {
                    UserLookup::Found => Ok(Unscoped::new(user)),
                    UserLookup::Missing => Err(CoreError::NotFound),
                    UserLookup::Failing => Err(CoreError::InternalServerError),
                }
            })
        });

        let mut hasher = MockHasherRepository::new();
        hasher.expect_hash_magic_token().returning(|token| {
            let hash = HashResult::new(
                format!("hash-of-{token}"),
                "salt".to_string(),
                1,
                "argon2".to_string(),
            );
            Box::pin(async move { Ok(hash) })
        });

        let replaced = scenario.replaced;
        let mut magic_links = MockMagicLinkRepository::new();
        let seen = Arc::clone(&probe);
        magic_links
            .expect_replace_token_hash()
            .returning(move |id, user_id, realm_id, hash| {
                if let Ok(mut guard) = seen.owners.lock() {
                    guard.push((id, user_id, realm_id));
                }
                if let Ok(mut guard) = seen.replaced.lock() {
                    guard.push(("magic_link", id, hash.hash.clone()));
                }
                Box::pin(async move { Ok(replaced) })
            });
        let mut resets = MockPasswordResetTokenRepository::new();
        let seen = Arc::clone(&probe);
        resets
            .expect_replace_token_hash()
            .returning(move |id, user_id, realm_id, hash| {
                if let Ok(mut guard) = seen.owners.lock() {
                    guard.push((id, user_id, realm_id));
                }
                if let Ok(mut guard) = seen.replaced.lock() {
                    guard.push(("reset_password", id, hash.to_string()));
                }
                Box::pin(async move { Ok(replaced) })
            });

        let mut email_port = MockEmailPort::new();
        let outcome = scenario.send;
        let sent = Arc::clone(&probe);
        email_port
            .expect_send_email()
            .returning(move |_, to, _, body, _| {
                if let Ok(mut guard) = sent.sent.lock() {
                    guard.push((to.to_string(), body.to_string()));
                }
                let result = match outcome {
                    SendOutcome::Accepted => Ok(()),
                    SendOutcome::Refused => Err(CoreError::InternalServerError),
                };
                Box::pin(async move { result })
            });
        let mut smtp = MockSmtpConfigRepository::new();
        let configured = scenario.smtp;
        let lookup_fails = scenario.smtp_lookup_fails;
        smtp.expect_get_by_realm_id().returning(move |realm_id| {
            if lookup_fails {
                return Box::pin(async { Err(CoreError::InternalServerError) });
            }
            let config = configured.then(|| SmtpConfig {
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
            });
            Box::pin(async move { Ok(config) })
        });
        let mut events = MockSecurityEventRepository::new();
        let stored = Arc::clone(&probe);
        events.expect_store_event().returning(move |event| {
            if let Ok(mut guard) = stored.events.lock() {
                guard.push(event);
            }
            Box::pin(async { Ok(()) })
        });
        let mut templates = MockEmailTemplateRepository::new();
        templates
            .expect_get_by_id()
            .returning(|_, _| Box::pin(async { Ok(None) }));

        let delivery = LoginMailDelivery::new(
            Arc::new(outbox),
            Arc::new(realms),
            Arc::new(users),
            Arc::new(hasher),
            Arc::new(magic_links),
            Arc::new(resets),
            LoginMailer::new(
                Arc::new(email_port),
                Arc::new(smtp),
                Arc::new(events),
                Arc::new(templates),
                Arc::new(NoopTemplateRenderer),
            ),
        );

        (delivery, probe)
    }

    async fn deliver_due(delivery: &TestDelivery) -> usize {
        let claimed = delivery.claim(MAX_IN_FLIGHT).await;
        join_all(claimed.iter().map(|queued| delivery.process(queued))).await;
        claimed.len()
    }

    fn fixtures() -> (Realm, User) {
        let realm = realm_without_settings();
        let user = user_of(&realm);
        (realm, user)
    }

    fn link_in(body: &str) -> &str {
        body.lines()
            .find(|line| line.starts_with("https://"))
            .unwrap_or_default()
    }

    fn query_value<'a>(link: &'a str, name: &str) -> &'a str {
        let marker = format!("{name}=");
        let start = link.find(&marker).map_or(link.len(), |i| i + marker.len());
        link[start..].split('&').next().unwrap_or_default()
    }

    const KINDS: [LoginMailKind; 2] = [LoginMailKind::MagicLink, LoginMailKind::PasswordReset];

    #[tokio::test]
    async fn a_due_mail_stores_the_hash_of_the_token_it_sends_then_completes() {
        for kind in KINDS {
            let (realm, user) = fixtures();
            let mail = queued(&realm, &user, kind, 1, 15);
            let (delivery, probe) = build(&Scenario::sendable(), vec![mail.clone()]);

            let claimed = deliver_due(&delivery).await;

            assert_eq!(claimed, 1);
            let sent = probe.sent();
            assert_eq!(sent.len(), 1);
            assert_eq!(sent[0].0, "user@example.com");
            let link = link_in(&sent[0].1);
            let (path, id_name, token_name, repo) = match kind {
                LoginMailKind::MagicLink => ("magic-link", "token_id", "magic_token", "magic_link"),
                LoginMailKind::PasswordReset => {
                    ("reset-password", "token_id", "token", "reset_password")
                }
            };
            assert!(
                link.starts_with(&format!(
                    "https://auth.example/realms/test-realm/authentication/{path}?token_id={}&{token_name}=",
                    mail.token_id
                )),
                "{link}"
            );
            let token = query_value(link, token_name);
            assert_eq!(query_value(link, id_name), mail.token_id.to_string());
            assert_eq!(token.len(), 43);
            assert_eq!(
                probe.replaced(),
                vec![(repo, mail.token_id, format!("hash-of-{token}"))]
            );
            assert_eq!(
                probe.owners(),
                vec![(mail.token_id, mail.user_id, mail.realm_id.into())]
            );
            assert_eq!(probe.completed(), vec![mail.id]);
            assert!(probe.retried().is_empty());
        }
    }

    #[tokio::test]
    async fn the_hash_is_stored_before_the_mail_is_sent() {
        let (realm, user) = fixtures();
        let mail = queued(&realm, &user, LoginMailKind::MagicLink, 1, 15);
        let (delivery, probe) = build(&Scenario::sendable(), vec![mail]);

        deliver_due(&delivery).await;

        assert_eq!(probe.replaced().len(), 1);
        assert_eq!(probe.sent().len(), 1);
    }

    #[tokio::test]
    async fn a_failed_send_retries_later_with_the_growing_delay_and_does_not_complete() {
        for kind in KINDS {
            let (realm, user) = fixtures();
            let mail = queued(&realm, &user, kind, 3, 15);
            let scenario = Scenario {
                send: SendOutcome::Refused,
                ..Scenario::sendable()
            };
            let (delivery, probe) = build(&scenario, vec![mail.clone()]);
            let before = Utc::now();

            deliver_due(&delivery).await;

            let after = Utc::now();
            assert_eq!(probe.sent().len(), 1);
            assert!(probe.completed().is_empty());
            let retried = probe.retried();
            assert_eq!(retried.len(), 1);
            assert_eq!(retried[0].0, mail.id);
            assert!(retried[0].1 >= before + mail.retry_delay());
            assert!(retried[0].1 <= after + mail.retry_delay());
            assert_eq!(probe.error_codes(), vec!["SMTP_SEND_FAILED".to_string()]);
        }
    }

    #[test]
    fn the_retry_delay_grows_with_the_attempts_and_stops_at_five_minutes() {
        let (realm, user) = fixtures();
        let delays: Vec<i64> = [0, 1, 2, 3, 4, 5, 6, 7, 40, u32::MAX]
            .into_iter()
            .map(|attempts| {
                queued(&realm, &user, LoginMailKind::MagicLink, attempts, 15)
                    .retry_delay()
                    .num_seconds()
            })
            .collect();

        assert_eq!(delays, vec![15, 15, 30, 60, 120, 240, 300, 300, 300, 300]);
    }

    #[tokio::test]
    async fn a_token_row_that_is_gone_sends_nothing_and_completes() {
        for kind in KINDS {
            let (realm, user) = fixtures();
            let mail = queued(&realm, &user, kind, 1, 15);
            let scenario = Scenario {
                replaced: false,
                ..Scenario::sendable()
            };
            let (delivery, probe) = build(&scenario, vec![mail.clone()]);

            deliver_due(&delivery).await;

            assert!(probe.sent().is_empty());
            assert_eq!(probe.completed(), vec![mail.id]);
            assert!(probe.retried().is_empty());
        }
    }

    #[tokio::test]
    async fn an_expired_mail_mints_no_token_sends_nothing_and_completes() {
        for kind in KINDS {
            let (realm, user) = fixtures();
            let mail = queued(&realm, &user, kind, 1, -1);
            let (delivery, probe) = build(&Scenario::sendable(), vec![mail.clone()]);

            deliver_due(&delivery).await;

            assert!(probe.replaced().is_empty());
            assert!(probe.sent().is_empty());
            assert_eq!(probe.error_codes(), vec!["LINK_EXPIRED".to_string()]);
            assert!(matches!(
                probe.events()[0].event_type,
                SecurityEventType::EmailNotSent
            ));
            assert_eq!(probe.completed(), vec![mail.id]);
            assert!(probe.retried().is_empty());
        }
    }

    #[tokio::test]
    async fn a_realm_without_template_or_smtp_sends_nothing_and_completes() {
        for (template, smtp, code) in [
            (None, true, "TEMPLATE_NOT_CONFIGURED"),
            (Some(Uuid::new_v4()), false, "SMTP_NOT_CONFIGURED"),
        ] {
            for kind in KINDS {
                let (realm, user) = fixtures();
                let mail = queued(&realm, &user, kind, 1, 15);
                let scenario = Scenario {
                    template,
                    smtp,
                    ..Scenario::sendable()
                };
                let (delivery, probe) = build(&scenario, vec![mail.clone()]);

                deliver_due(&delivery).await;

                assert!(probe.sent().is_empty());
                assert_eq!(probe.error_codes(), vec![code.to_string()]);
                assert_eq!(probe.completed(), vec![mail.id]);
                assert!(probe.retried().is_empty());
            }
        }
    }

    #[tokio::test]
    async fn a_failed_smtp_lookup_retries_and_does_not_complete() {
        let (realm, user) = fixtures();
        let mail = queued(&realm, &user, LoginMailKind::MagicLink, 1, 15);
        let scenario = Scenario {
            smtp_lookup_fails: true,
            ..Scenario::sendable()
        };
        let (delivery, probe) = build(&scenario, vec![mail.clone()]);

        deliver_due(&delivery).await;

        assert!(probe.sent().is_empty());
        assert!(probe.events().is_empty());
        assert!(probe.completed().is_empty());
        let retried = probe.retried();
        assert_eq!(retried.len(), 1);
        assert_eq!(retried[0].0, mail.id);
    }

    #[tokio::test]
    async fn a_realm_or_user_that_is_gone_sends_nothing_and_completes() {
        for (realm_lookup, user_lookup) in [
            (RealmLookup::Missing, UserLookup::Found),
            (RealmLookup::Found, UserLookup::Missing),
        ] {
            let (realm, user) = fixtures();
            let mail = queued(&realm, &user, LoginMailKind::MagicLink, 1, 15);
            let scenario = Scenario {
                realm: realm_lookup,
                user: user_lookup,
                ..Scenario::sendable()
            };
            let (delivery, probe) = build(&scenario, vec![mail.clone()]);

            deliver_due(&delivery).await;

            assert!(probe.replaced().is_empty());
            assert!(probe.sent().is_empty());
            assert_eq!(probe.completed(), vec![mail.id]);
            assert!(probe.retried().is_empty());
        }
    }

    #[tokio::test]
    async fn a_repository_error_while_preparing_retries_and_does_not_complete() {
        for (realm_lookup, user_lookup) in [
            (RealmLookup::Failing, UserLookup::Found),
            (RealmLookup::Found, UserLookup::Failing),
        ] {
            let (realm, user) = fixtures();
            let mail = queued(&realm, &user, LoginMailKind::PasswordReset, 2, 15);
            let scenario = Scenario {
                realm: realm_lookup,
                user: user_lookup,
                ..Scenario::sendable()
            };
            let (delivery, probe) = build(&scenario, vec![mail.clone()]);

            deliver_due(&delivery).await;

            assert!(probe.sent().is_empty());
            assert!(probe.completed().is_empty());
            let retried = probe.retried();
            assert_eq!(retried.len(), 1);
            assert_eq!(retried[0].0, mail.id);
        }
    }

    #[tokio::test]
    async fn the_realm_settings_reach_the_scope_the_mail_is_rendered_with() {
        let (realm, user) = fixtures();
        let mail = queued(&realm, &user, LoginMailKind::MagicLink, 1, 15);
        let scenario = Scenario {
            template: None,
            ..Scenario::sendable()
        };
        let (delivery, probe) = build(&scenario, vec![mail]);

        deliver_due(&delivery).await;

        assert_eq!(
            probe.error_codes(),
            vec!["TEMPLATE_NOT_CONFIGURED".to_string()]
        );
    }

    #[tokio::test]
    async fn deliver_due_counts_the_claimed_mails_and_asks_for_at_most_four() {
        let (realm, user) = fixtures();
        let mails: Vec<QueuedLoginMail> = (0..3)
            .map(|_| queued(&realm, &user, LoginMailKind::MagicLink, 1, 15))
            .collect();
        let (delivery, probe) = build(&Scenario::sendable(), mails.clone());

        let claimed = deliver_due(&delivery).await;

        assert_eq!(claimed, 3);
        assert_eq!(probe.claims(), vec![(4, Duration::seconds(120))]);
        assert_eq!(probe.completed().len(), 3);
        for mail in &mails {
            assert!(probe.completed().contains(&mail.id));
        }
    }
}
