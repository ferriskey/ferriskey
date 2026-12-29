use std::sync::Arc;
use std::time::Duration as StdDuration;

use chrono::{DateTime, Duration, Utc};
use tokio::time::timeout;
use tracing::warn;
use uuid::Uuid;

use crate::domain::{
    common::{
        email::EmailPort, entities::app_errors::CoreError, generate_random_token, generate_uuid_v7,
    },
    crypto::HasherRepository,
    email_template::ports::{EmailTemplateRepository, TemplateRenderer},
    realm::{
        entities::{RealmId, RealmScope},
        ports::{RealmRepository, SmtpConfigRepository},
    },
    seawatch::ports::SecurityEventRepository,
    trident::{
        login_mail::{Attempted, Delivery, LoginMail, LoginMailKind, LoginMailer, QueuedLoginMail},
        ports::LoginMailOutbox,
    },
    user::ports::UserRepository,
};

pub const MAX_IN_FLIGHT: usize = 4;
pub const MAX_IN_FLIGHT_PER_REALM: usize = 2;
pub const LEASE_SECONDS: i64 = 120;

const ATTEMPT_BUDGET: StdDuration = StdDuration::from_secs(90);
const SETTLE_BUDGET: StdDuration = StdDuration::from_secs(10);
const AUDIT_BUDGET: StdDuration = StdDuration::from_secs(5);
const SETTLE_RETRY_PAUSE: StdDuration = StdDuration::from_secs(1);

const _: () = assert!(ATTEMPT_BUDGET.as_secs() + SETTLE_BUDGET.as_secs() < LEASE_SECONDS as u64);

pub struct LoginMailDelivery<O, RR, UR, H, ES, SC, SE, ETR, TR>
where
    O: LoginMailOutbox,
    RR: RealmRepository,
    UR: UserRepository,
    H: HasherRepository,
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
    mailer: LoginMailer<ES, SC, SE, ETR, TR>,
}

impl<O, RR, UR, H, ES, SC, SE, ETR, TR> LoginMailDelivery<O, RR, UR, H, ES, SC, SE, ETR, TR>
where
    O: LoginMailOutbox,
    RR: RealmRepository,
    UR: UserRepository,
    H: HasherRepository,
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
        mailer: LoginMailer<ES, SC, SE, ETR, TR>,
    ) -> Self {
        Self {
            outbox,
            realm_repository,
            user_repository,
            hasher_repository,
            mailer,
        }
    }

    pub async fn claim_next(&self, busy_realms: &[RealmId]) -> Option<QueuedLoginMail> {
        match self
            .outbox
            .claim_next(Duration::seconds(LEASE_SECONDS), busy_realms)
            .await
        {
            Ok(claimed) => claimed,
            Err(e) => {
                warn!(error = ?e, "Failed to claim the next login mail that is due");
                None
            }
        }
    }

    pub async fn process(&self, queued: &QueuedLoginMail) {
        let budget = attempt_budget(queued.leased_until, Utc::now());
        let attempted = match timeout(budget, self.attempt(queued)).await {
            Ok(Ok(attempted)) => attempted,
            Ok(Err(e)) => {
                warn!(
                    mail_id = %queued.id,
                    email_type = queued.kind.email_type(),
                    error = ?e,
                    "Failed to prepare a login mail, it will be retried"
                );
                Attempted::failed()
            }
            Err(_) => {
                warn!(
                    mail_id = %queued.id,
                    "A login mail attempt ran past its deadline and was abandoned"
                );
                Attempted::failed()
            }
        };

        let budget = settle_budget(queued.leased_until, Utc::now());
        if timeout(budget, self.settle_until_done(queued, attempted.delivery))
            .await
            .is_err()
        {
            warn!(
                mail_id = %queued.id,
                "A login mail could not be settled in the outbox, its lease will release it"
            );
        }

        if let Some(event) = attempted.event
            && timeout(AUDIT_BUDGET, self.mailer.record(event))
                .await
                .is_err()
        {
            warn!(mail_id = %queued.id, "Recording a login mail event took too long");
        }
    }

    async fn settle_until_done(&self, queued: &QueuedLoginMail, delivery: Delivery) {
        while let Err(e) = self.settle(queued, delivery).await {
            warn!(
                mail_id = %queued.id,
                error = ?e,
                "Failed to settle a login mail in the outbox, trying again"
            );
            tokio::time::sleep(SETTLE_RETRY_PAUSE).await;
        }
    }

    async fn settle(&self, queued: &QueuedLoginMail, delivery: Delivery) -> Result<(), CoreError> {
        let now = Utc::now();
        match delivery {
            Delivery::Discarded => self.outbox.discard(queued).await,
            Delivery::Dropped if queued.kind == LoginMailKind::RequiredActions => {
                self.outbox.discard(queued).await
            }
            Delivery::Failed if !queued.is_expired(now) => {
                self.outbox
                    .retry_at(queued, now + queued.retry_delay())
                    .await
            }
            Delivery::Sent | Delivery::Dropped | Delivery::Failed => {
                self.outbox.complete(queued).await
            }
        }
    }

    async fn attempt(&self, queued: &QueuedLoginMail) -> Result<Attempted, CoreError> {
        let Some(mut realm) = self.realm_repository.get_by_id(queued.realm_id).await? else {
            return Ok(Attempted::dropped());
        };
        realm.settings = self
            .realm_repository
            .get_realm_settings(queued.realm_id)
            .await?;
        let scope = RealmScope::from_realm(realm);

        let user = match self.user_repository.get_by_id(queued.user_id).await {
            Ok(user) => user,
            Err(CoreError::NotFound) => return Ok(Attempted::dropped()),
            Err(e) => return Err(e),
        };
        let Ok(user) = user.in_realm(&scope) else {
            return Ok(Attempted::dropped());
        };
        let user = user.into_inner();
        if user.email.as_deref() != Some(queued.email.as_str()) {
            warn!(
                mail_id = %queued.id,
                "The address of the account changed since the login mail was requested, it is discarded"
            );
            return Ok(Attempted::discarded());
        }
        if queued.kind == LoginMailKind::RequiredActions && !user.enabled {
            warn!(
                mail_id = %queued.id,
                "The account was disabled since the execute-actions mail was requested, it is discarded"
            );
            return Ok(Attempted::discarded());
        }

        if queued.kind == LoginMailKind::RequiredActions {
            if queued.is_expired(Utc::now()) {
                return Ok(self
                    .mailer
                    .deliver_with_smtp(
                        LoginMail {
                            kind: queued.kind,
                            scope,
                            user,
                            link: String::new(),
                            requested_at: queued.requested_at,
                            expires_at: queued.expires_at,
                            user_agent: queued.user_agent.clone(),
                            actions: queued.actions.clone(),
                        },
                        Ok(None),
                    )
                    .await);
            }

            // Look up SMTP before minting an action token so that an unconfigured
            // realm never activates a live action token (and never logs its link).
            let smtp = self.mailer.lookup_smtp_config(scope.id()).await;
            let link = match &smtp {
                Ok(Some(_)) => {
                    let Some(link) = self.mint_link(queued, &scope).await? else {
                        return Ok(Attempted::dropped());
                    };
                    link
                }
                Ok(None) | Err(_) => String::new(),
            };

            return Ok(self
                .mailer
                .deliver_with_smtp(
                    LoginMail {
                        kind: queued.kind,
                        scope,
                        user,
                        link,
                        requested_at: queued.requested_at,
                        expires_at: queued.expires_at,
                        user_agent: queued.user_agent.clone(),
                        actions: queued.actions.clone(),
                    },
                    smtp,
                )
                .await);
        }

        let link = if queued.is_expired(Utc::now()) {
            String::new()
        } else {
            let Some(link) = self.mint_link(queued, &scope).await? else {
                return Ok(Attempted::dropped());
            };
            link
        };

        Ok(self
            .mailer
            .deliver(LoginMail {
                kind: queued.kind,
                scope,
                user,
                link,
                requested_at: queued.requested_at,
                expires_at: queued.expires_at,
                user_agent: queued.user_agent.clone(),
                actions: queued.actions.clone(),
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
        let token_id = generate_uuid_v7();

        if !self
            .outbox
            .issue_token(queued, token_id, &hash.hash)
            .await?
        {
            return Ok(None);
        }

        Ok(Some(link_to(queued, scope, token_id, &token)))
    }
}

fn attempt_budget(leased_until: Option<DateTime<Utc>>, now: DateTime<Utc>) -> StdDuration {
    let Some(leased_until) = leased_until else {
        return ATTEMPT_BUDGET;
    };
    let left = (leased_until - now)
        .to_std()
        .unwrap_or_default()
        .saturating_sub(SETTLE_BUDGET);

    left.min(ATTEMPT_BUDGET)
}

fn settle_budget(leased_until: Option<DateTime<Utc>>, now: DateTime<Utc>) -> StdDuration {
    leased_until
        .and_then(|leased_until| (leased_until - now).to_std().ok())
        .unwrap_or_default()
        .max(SETTLE_BUDGET)
}

fn link_to(queued: &QueuedLoginMail, scope: &RealmScope, token_id: Uuid, token: &str) -> String {
    match queued.kind {
        LoginMailKind::MagicLink => format!(
            "{}/realms/{}/authentication/magic-link?token_id={}&magic_token={}",
            queued.base_url,
            scope.name(),
            token_id,
            token
        ),
        LoginMailKind::PasswordReset => format!(
            "{}/realms/{}/authentication/reset-password?token_id={}&token={}",
            queued.base_url,
            scope.name(),
            token_id,
            token
        ),
        LoginMailKind::RequiredActions => format!(
            "{}/realms/{}/authentication/execute-actions?token_id={}&token={}",
            queued.base_url,
            scope.name(),
            token_id,
            token
        ),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use chrono::{DateTime, Utc};
    use ferriskey_domain::realm::{Realm, RealmSetting};
    use tokio::time::Instant;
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
        trident::{login_mail::test_support::NoopTemplateRenderer, ports::MockLoginMailOutbox},
        user::{entities::User, ports::MockUserRepository},
    };
    use ferriskey_security::crypto::ports::MockHasherRepository;

    type TestDelivery = LoginMailDelivery<
        MockLoginMailOutbox,
        MockRealmRepository,
        MockUserRepository,
        MockHasherRepository,
        MockEmailPort,
        MockSmtpConfigRepository,
        MockSecurityEventRepository,
        MockEmailTemplateRepository,
        NoopTemplateRenderer,
    >;

    const STUCK: StdDuration = StdDuration::from_secs(1_000);

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum RealmLookup {
        Found,
        Missing,
        Failing,
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum UserLookup {
        Found,
        Disabled,
        Missing,
        Failing,
        Stuck,
    }

    #[derive(Clone, Copy)]
    enum SendOutcome {
        Accepted,
        Refused,
    }

    struct Scenario {
        realm: RealmLookup,
        user: UserLookup,
        issued: bool,
        template: Option<Uuid>,
        smtp: bool,
        smtp_lookup_fails: bool,
        send: SendOutcome,
        audit_stuck: bool,
        settle_stuck: bool,
        settle_failures: usize,
    }

    impl Scenario {
        fn sendable() -> Self {
            Self {
                realm: RealmLookup::Found,
                user: UserLookup::Found,
                issued: true,
                template: Some(Uuid::new_v4()),
                smtp: true,
                smtp_lookup_fails: false,
                send: SendOutcome::Accepted,
                audit_stuck: false,
                settle_stuck: false,
                settle_failures: 0,
            }
        }
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct Issued {
        mail_id: Uuid,
        previous_token_id: Uuid,
        token_id: Uuid,
        hash: String,
    }

    #[derive(Default)]
    struct Probe {
        completed: Mutex<Vec<Uuid>>,
        discarded: Mutex<Vec<Uuid>>,
        settle_calls: Mutex<usize>,
        retried: Mutex<Vec<(Uuid, DateTime<Utc>)>>,
        issued: Mutex<Vec<Issued>>,
        sent: Mutex<Vec<(String, String)>>,
        events: Mutex<Vec<SecurityEvent>>,
        claims: Mutex<Vec<(Duration, Vec<RealmId>)>>,
    }

    impl Probe {
        fn completed(&self) -> Vec<Uuid> {
            self.completed.lock().map(|g| g.clone()).unwrap_or_default()
        }

        fn discarded(&self) -> Vec<Uuid> {
            self.discarded.lock().map(|g| g.clone()).unwrap_or_default()
        }

        fn settle_calls(&self) -> usize {
            self.settle_calls.lock().map(|g| *g).unwrap_or_default()
        }

        fn settle_fails(&self, failures: usize) -> bool {
            let Ok(mut calls) = self.settle_calls.lock() else {
                return false;
            };
            *calls += 1;
            *calls <= failures
        }

        fn retried(&self) -> Vec<(Uuid, DateTime<Utc>)> {
            self.retried.lock().map(|g| g.clone()).unwrap_or_default()
        }

        fn issued(&self) -> Vec<Issued> {
            self.issued.lock().map(|g| g.clone()).unwrap_or_default()
        }

        fn sent(&self) -> Vec<(String, String)> {
            self.sent.lock().map(|g| g.clone()).unwrap_or_default()
        }

        fn events(&self) -> Vec<SecurityEvent> {
            self.events.lock().map(|g| g.clone()).unwrap_or_default()
        }

        fn claims(&self) -> Vec<(Duration, Vec<RealmId>)> {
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
        settings.required_actions_template_id = template;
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
            "user@example.com".to_string(),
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
        let due = Mutex::new(VecDeque::from(mails));
        outbox.expect_claim_next().returning(move |lease, busy| {
            if let Ok(mut guard) = claims.claims.lock() {
                guard.push((lease, busy.to_vec()));
            }
            let next = due.lock().ok().and_then(|mut guard| guard.pop_front());
            Box::pin(async move { Ok(next) })
        });
        let issued = scenario.issued;
        let seen = Arc::clone(&probe);
        outbox
            .expect_issue_token()
            .returning(move |mail, token_id, hash| {
                if let Ok(mut guard) = seen.issued.lock() {
                    guard.push(Issued {
                        mail_id: mail.id,
                        previous_token_id: mail.token_id,
                        token_id,
                        hash: hash.to_string(),
                    });
                }
                Box::pin(async move { Ok(issued) })
            });
        let settle_stuck = scenario.settle_stuck;
        let settle_failures = scenario.settle_failures;
        let done = Arc::clone(&probe);
        outbox.expect_complete().returning(move |mail| {
            let done = Arc::clone(&done);
            let mail_id = mail.id;
            Box::pin(async move {
                if settle_stuck {
                    tokio::time::sleep(STUCK).await;
                }
                if done.settle_fails(settle_failures) {
                    return Err(CoreError::InternalServerError);
                }
                if let Ok(mut guard) = done.completed.lock() {
                    guard.push(mail_id);
                }
                Ok(())
            })
        });
        let dropped = Arc::clone(&probe);
        outbox.expect_discard().returning(move |mail| {
            if let Ok(mut guard) = dropped.discarded.lock() {
                guard.push(mail.id);
            }
            Box::pin(async { Ok(()) })
        });
        let later = Arc::clone(&probe);
        outbox.expect_retry_at().returning(move |mail, at| {
            let later = Arc::clone(&later);
            let mail_id = mail.id;
            Box::pin(async move {
                if settle_stuck {
                    tokio::time::sleep(STUCK).await;
                }
                if let Ok(mut guard) = later.retried.lock() {
                    guard.push((mail_id, at));
                }
                Ok(())
            })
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
            let mut user = user.clone();
            Box::pin(async move {
                match lookup {
                    UserLookup::Found => Ok(Unscoped::new(user)),
                    UserLookup::Disabled => {
                        user.enabled = false;
                        Ok(Unscoped::new(user))
                    }
                    UserLookup::Missing => Err(CoreError::NotFound),
                    UserLookup::Failing => Err(CoreError::InternalServerError),
                    UserLookup::Stuck => {
                        tokio::time::sleep(STUCK).await;
                        Ok(Unscoped::new(user))
                    }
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
        let audit_stuck = scenario.audit_stuck;
        let stored = Arc::clone(&probe);
        events.expect_store_event().returning(move |event| {
            let stored = Arc::clone(&stored);
            Box::pin(async move {
                if audit_stuck {
                    tokio::time::sleep(STUCK).await;
                }
                if let Ok(mut guard) = stored.events.lock() {
                    guard.push(event);
                }
                Ok(())
            })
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
        let mut claimed = 0;
        while let Some(queued) = delivery.claim_next(&[]).await {
            delivery.process(&queued).await;
            claimed += 1;
        }
        claimed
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

    const KINDS: [LoginMailKind; 3] = [
        LoginMailKind::MagicLink,
        LoginMailKind::PasswordReset,
        LoginMailKind::RequiredActions,
    ];

    #[tokio::test]
    async fn a_due_mail_issues_the_token_it_sends_under_a_new_id_then_completes() {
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
            let (path, token_name) = match kind {
                LoginMailKind::MagicLink => ("magic-link", "magic_token"),
                LoginMailKind::PasswordReset => ("reset-password", "token"),
                LoginMailKind::RequiredActions => ("execute-actions", "token"),
            };
            assert!(
                link.starts_with(&format!(
                    "https://auth.example/realms/test-realm/authentication/{path}?token_id="
                )),
                "{link}"
            );
            let token = query_value(link, token_name);
            assert_eq!(token.len(), 43);
            let issued = probe.issued();
            assert_eq!(issued.len(), 1);
            assert_eq!(issued[0].mail_id, mail.id);
            assert_eq!(issued[0].previous_token_id, mail.token_id);
            assert_ne!(issued[0].token_id, mail.token_id);
            assert_eq!(issued[0].hash, format!("hash-of-{token}"));
            assert_eq!(
                query_value(link, "token_id"),
                issued[0].token_id.to_string()
            );
            assert_eq!(probe.completed(), vec![mail.id]);
            assert!(probe.retried().is_empty());
        }
    }

    #[tokio::test]
    async fn two_attempts_of_one_mail_issue_two_token_ids() {
        let (realm, user) = fixtures();
        let mail = queued(&realm, &user, LoginMailKind::MagicLink, 1, 15);
        let (delivery, probe) = build(&Scenario::sendable(), vec![mail.clone(), mail]);

        deliver_due(&delivery).await;

        let issued = probe.issued();
        assert_eq!(issued.len(), 2);
        assert_ne!(issued[0].token_id, issued[1].token_id);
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
    async fn a_token_that_cannot_be_issued_sends_nothing_and_completes() {
        for kind in KINDS {
            let (realm, user) = fixtures();
            let mail = queued(&realm, &user, kind, 1, 15);
            let scenario = Scenario {
                issued: false,
                ..Scenario::sendable()
            };
            let (delivery, probe) = build(&scenario, vec![mail.clone()]);

            deliver_due(&delivery).await;

            assert!(probe.sent().is_empty());
            if kind == LoginMailKind::RequiredActions {
                assert_eq!(probe.discarded(), vec![mail.id]);
                assert!(probe.completed().is_empty());
            } else {
                assert_eq!(probe.completed(), vec![mail.id]);
            }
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

            assert!(probe.issued().is_empty());
            assert!(probe.sent().is_empty());
            assert_eq!(probe.error_codes(), vec!["LINK_EXPIRED".to_string()]);
            assert!(matches!(
                probe.events()[0].event_type,
                SecurityEventType::EmailNotSent
            ));
            if kind == LoginMailKind::RequiredActions {
                assert_eq!(probe.discarded(), vec![mail.id]);
                assert!(probe.completed().is_empty());
            } else {
                assert_eq!(probe.completed(), vec![mail.id]);
            }
            assert!(probe.retried().is_empty());
        }
    }

    #[tokio::test]
    async fn an_expired_mail_that_cannot_be_prepared_completes_instead_of_retrying() {
        let (realm, user) = fixtures();
        let mail = queued(&realm, &user, LoginMailKind::MagicLink, 4, -1);
        let scenario = Scenario {
            realm: RealmLookup::Failing,
            ..Scenario::sendable()
        };
        let (delivery, probe) = build(&scenario, vec![mail.clone()]);

        deliver_due(&delivery).await;

        assert_eq!(probe.completed(), vec![mail.id]);
        assert!(probe.retried().is_empty());
    }

    #[tokio::test]
    async fn a_mail_queued_for_an_address_the_account_no_longer_has_is_discarded() {
        for kind in KINDS {
            let (realm, user) = fixtures();
            let mut mail = queued(&realm, &user, kind, 1, 15);
            mail.email = "before@example.com".to_string();
            let (delivery, probe) = build(&Scenario::sendable(), vec![mail.clone()]);

            deliver_due(&delivery).await;

            assert!(probe.issued().is_empty());
            assert!(probe.sent().is_empty());
            assert_eq!(probe.discarded(), vec![mail.id]);
            assert!(probe.completed().is_empty());
            assert!(probe.retried().is_empty());
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_completion_that_fails_is_tried_again_and_the_mail_is_not_sent_twice() {
        let (realm, user) = fixtures();
        let mail = queued(&realm, &user, LoginMailKind::MagicLink, 1, 15);
        let scenario = Scenario {
            settle_failures: 3,
            ..Scenario::sendable()
        };
        let (delivery, probe) = build(&scenario, vec![mail.clone()]);

        delivery.process(&mail).await;

        assert_eq!(probe.sent().len(), 1);
        assert_eq!(probe.settle_calls(), 4);
        assert_eq!(probe.completed(), vec![mail.id]);
        assert!(probe.retried().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn a_completion_that_keeps_failing_is_given_up_when_the_lease_ends() {
        let (realm, user) = fixtures();
        let mut mail = queued(&realm, &user, LoginMailKind::MagicLink, 1, 15);
        mail.leased_until = Some(Utc::now() + Duration::seconds(60));
        let scenario = Scenario {
            settle_failures: usize::MAX,
            ..Scenario::sendable()
        };
        let (delivery, probe) = build(&scenario, vec![mail.clone()]);
        let started = Instant::now();

        delivery.process(&mail).await;

        let elapsed = started.elapsed();
        assert!(elapsed > SETTLE_BUDGET, "{elapsed:?}");
        assert!(elapsed <= StdDuration::from_secs(60), "{elapsed:?}");
        assert!(probe.settle_calls() > 10, "{}", probe.settle_calls());
        assert!(probe.completed().is_empty());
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

                if template.is_none() && smtp && kind.has_builtin_default_template() {
                    assert_eq!(probe.sent().len(), 1);
                    assert_eq!(probe.completed(), vec![mail.id]);
                    assert!(probe.retried().is_empty());
                } else {
                    assert!(probe.sent().is_empty());
                    assert_eq!(probe.error_codes(), vec![code.to_string()]);
                    if kind == LoginMailKind::RequiredActions {
                        assert!(probe.issued().is_empty());
                        assert_eq!(probe.discarded(), vec![mail.id]);
                        assert!(probe.completed().is_empty());
                    } else {
                        assert_eq!(probe.completed(), vec![mail.id]);
                    }
                    assert!(probe.retried().is_empty());
                }
            }
        }
    }

    #[tokio::test]
    async fn a_required_actions_mail_without_smtp_mints_no_token_and_discards_it() {
        let (realm, user) = fixtures();
        let mail = queued(&realm, &user, LoginMailKind::RequiredActions, 1, 15);
        let scenario = Scenario {
            smtp: false,
            ..Scenario::sendable()
        };
        let (delivery, probe) = build(&scenario, vec![mail.clone()]);

        deliver_due(&delivery).await;

        assert!(probe.issued().is_empty());
        assert!(probe.sent().is_empty());
        assert_eq!(probe.error_codes(), vec!["SMTP_NOT_CONFIGURED".to_string()]);
        assert_eq!(probe.discarded(), vec![mail.id]);
        assert!(probe.completed().is_empty());
        assert!(probe.retried().is_empty());
    }

    #[tokio::test]
    async fn a_required_actions_mail_for_a_disabled_account_is_discarded() {
        let (realm, user) = fixtures();
        let mail = queued(&realm, &user, LoginMailKind::RequiredActions, 1, 15);
        let scenario = Scenario {
            user: UserLookup::Disabled,
            ..Scenario::sendable()
        };
        let (delivery, probe) = build(&scenario, vec![mail.clone()]);

        deliver_due(&delivery).await;

        assert!(probe.issued().is_empty());
        assert!(probe.sent().is_empty());
        assert_eq!(probe.discarded(), vec![mail.id]);
        assert!(probe.completed().is_empty());
        assert!(probe.retried().is_empty());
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

            assert!(probe.issued().is_empty());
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
    async fn a_claim_asks_for_the_lease_and_leaves_out_the_busy_realms() {
        let (realm, user) = fixtures();
        let mail = queued(&realm, &user, LoginMailKind::MagicLink, 1, 15);
        let (delivery, probe) = build(&Scenario::sendable(), vec![mail.clone()]);
        let busy = [RealmId::from(Uuid::new_v4())];

        let claimed = delivery.claim_next(&busy).await;

        assert_eq!(claimed.map(|claimed| claimed.id), Some(mail.id));
        assert_eq!(
            probe.claims(),
            vec![(Duration::seconds(120), busy.to_vec())]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn an_attempt_past_its_budget_is_abandoned_and_retried_later() {
        let (realm, user) = fixtures();
        let mail = queued(&realm, &user, LoginMailKind::MagicLink, 1, 15);
        let scenario = Scenario {
            user: UserLookup::Stuck,
            ..Scenario::sendable()
        };
        let (delivery, probe) = build(&scenario, vec![mail.clone()]);
        let started = Instant::now();

        delivery.process(&mail).await;

        assert_eq!(started.elapsed(), ATTEMPT_BUDGET);
        assert!(probe.sent().is_empty());
        assert!(probe.completed().is_empty());
        assert_eq!(probe.retried().len(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn an_accepted_send_completes_even_when_its_audit_record_is_stuck() {
        let (realm, user) = fixtures();
        let mail = queued(&realm, &user, LoginMailKind::MagicLink, 1, 15);
        let scenario = Scenario {
            audit_stuck: true,
            ..Scenario::sendable()
        };
        let (delivery, probe) = build(&scenario, vec![mail.clone()]);
        let started = Instant::now();

        delivery.process(&mail).await;

        assert_eq!(started.elapsed(), AUDIT_BUDGET);
        assert_eq!(probe.sent().len(), 1);
        assert_eq!(probe.completed(), vec![mail.id]);
        assert!(probe.retried().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn a_stuck_outbox_releases_the_attempt_after_the_settle_budget() {
        for send in [SendOutcome::Accepted, SendOutcome::Refused] {
            let (realm, user) = fixtures();
            let mail = queued(&realm, &user, LoginMailKind::MagicLink, 1, 15);
            let scenario = Scenario {
                send,
                settle_stuck: true,
                ..Scenario::sendable()
            };
            let (delivery, probe) = build(&scenario, vec![mail.clone()]);
            let started = Instant::now();

            delivery.process(&mail).await;

            assert_eq!(started.elapsed(), SETTLE_BUDGET);
            assert!(probe.completed().is_empty());
            assert!(probe.retried().is_empty());
        }
    }

    #[test]
    fn the_settle_budget_lasts_as_long_as_the_lease_and_at_least_ten_seconds() {
        let now = Utc::now();
        let budgets: Vec<u64> = [None, Some(120), Some(40), Some(3), Some(-5)]
            .into_iter()
            .map(|left| {
                settle_budget(left.map(|left| now + Duration::seconds(left)), now).as_secs()
            })
            .collect();

        assert_eq!(budgets, vec![10, 120, 40, 10, 10]);
    }

    #[test]
    fn the_attempt_budget_never_outlives_the_lease() {
        let now = Utc::now();
        let budgets: Vec<u64> = [None, Some(120), Some(50), Some(10), Some(-5)]
            .into_iter()
            .map(|left| {
                attempt_budget(left.map(|left| now + Duration::seconds(left)), now).as_secs()
            })
            .collect();

        assert_eq!(budgets, vec![90, 90, 40, 0, 0]);
    }
}
