use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tokio::sync::{Semaphore, mpsc};

use crate::domain::{
    common::email::EmailPort,
    email_template::ports::{EmailTemplateRepository, TemplateRenderer},
    realm::{entities::RealmId, ports::SmtpConfigRepository},
    seawatch::ports::SecurityEventRepository,
    trident::{
        login_mail::{LoginMail, LoginMailRejected, LoginMailer},
        ports::LoginMailQueue,
    },
};

const QUEUE_CAPACITY: usize = 1024;
const QUEUE_CAPACITY_PER_REALM: usize = 64;
const MAX_CONCURRENT_SENDS: usize = 4;
const MAX_CONCURRENT_SENDS_PER_REALM: usize = 2;

#[derive(Debug, Clone, Copy)]
struct Limits {
    queued: usize,
    queued_per_realm: usize,
    sends: usize,
    sends_per_realm: usize,
}

const LIMITS: Limits = Limits {
    queued: QUEUE_CAPACITY,
    queued_per_realm: QUEUE_CAPACITY_PER_REALM,
    sends: MAX_CONCURRENT_SENDS,
    sends_per_realm: MAX_CONCURRENT_SENDS_PER_REALM,
};

#[derive(Debug)]
struct Lane {
    queued: usize,
    sends: Arc<Semaphore>,
}

#[derive(Debug, Default)]
struct Lanes {
    queued: usize,
    by_realm: BTreeMap<RealmId, Lane>,
}

impl Lanes {
    fn has_room(&self, realm_id: RealmId, limits: Limits) -> bool {
        let queued_in_realm = self.by_realm.get(&realm_id).map_or(0, |lane| lane.queued);

        self.queued < limits.queued && queued_in_realm < limits.queued_per_realm
    }

    fn admit(&mut self, realm_id: RealmId, limits: Limits) {
        self.queued += 1;
        self.by_realm
            .entry(realm_id)
            .or_insert_with(|| Lane {
                queued: 0,
                sends: Arc::new(Semaphore::new(limits.sends_per_realm)),
            })
            .queued += 1;
    }

    fn sends_of(&self, realm_id: RealmId) -> Option<Arc<Semaphore>> {
        self.by_realm
            .get(&realm_id)
            .map(|lane| Arc::clone(&lane.sends))
    }

    fn release(&mut self, realm_id: RealmId) {
        self.queued = self.queued.saturating_sub(1);
        if let Some(lane) = self.by_realm.get_mut(&realm_id) {
            lane.queued = lane.queued.saturating_sub(1);
            if lane.queued == 0 {
                self.by_realm.remove(&realm_id);
            }
        }
    }
}

fn locked(lanes: &Mutex<Lanes>) -> MutexGuard<'_, Lanes> {
    lanes.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Admitted {
    lanes: Arc<Mutex<Lanes>>,
    realm_id: RealmId,
}

impl Drop for Admitted {
    fn drop(&mut self) {
        locked(&self.lanes).release(self.realm_id);
    }
}

#[derive(Clone, Debug)]
pub struct TokioLoginMailQueue {
    sender: mpsc::Sender<LoginMail>,
    lanes: Arc<Mutex<Lanes>>,
    limits: Limits,
}

impl LoginMailQueue for TokioLoginMailQueue {
    fn enqueue(&self, mail: LoginMail) -> Result<(), LoginMailRejected> {
        let realm_id = mail.scope.id();
        let mut lanes = locked(&self.lanes);

        if !lanes.has_room(realm_id, self.limits) {
            return Err(LoginMailRejected);
        }
        self.sender.try_send(mail).map_err(|_| LoginMailRejected)?;
        lanes.admit(realm_id, self.limits);

        Ok(())
    }
}

pub fn spawn_login_mail_queue<ES, SC, SE, ETR, TR>(
    mailer: LoginMailer<ES, SC, SE, ETR, TR>,
) -> TokioLoginMailQueue
where
    ES: EmailPort + 'static,
    SC: SmtpConfigRepository + 'static,
    SE: SecurityEventRepository + 'static,
    ETR: EmailTemplateRepository + 'static,
    TR: TemplateRenderer + 'static,
{
    spawn_with_limits(mailer, LIMITS)
}

fn spawn_with_limits<ES, SC, SE, ETR, TR>(
    mailer: LoginMailer<ES, SC, SE, ETR, TR>,
    limits: Limits,
) -> TokioLoginMailQueue
where
    ES: EmailPort + 'static,
    SC: SmtpConfigRepository + 'static,
    SE: SecurityEventRepository + 'static,
    ETR: EmailTemplateRepository + 'static,
    TR: TemplateRenderer + 'static,
{
    let (sender, mut receiver) = mpsc::channel::<LoginMail>(limits.queued);
    let mailer = Arc::new(mailer);
    let lanes = Arc::new(Mutex::new(Lanes::default()));
    let queue = TokioLoginMailQueue {
        sender,
        lanes: Arc::clone(&lanes),
        limits,
    };

    tokio::spawn(async move {
        let sends = Arc::new(Semaphore::new(limits.sends));

        while let Some(mail) = receiver.recv().await {
            let realm_id = mail.scope.id();
            let admitted = Admitted {
                lanes: Arc::clone(&lanes),
                realm_id,
            };
            let Some(sends_of_realm) = locked(&lanes).sends_of(realm_id) else {
                continue;
            };
            let sends = Arc::clone(&sends);
            let mailer = Arc::clone(&mailer);

            tokio::spawn(async move {
                let _admitted = admitted;
                let Ok(_send_of_realm) = sends_of_realm.acquire_owned().await else {
                    return;
                };
                let Ok(_send) = sends.acquire_owned().await else {
                    return;
                };
                mailer.deliver(mail).await;
            });
        }
    });

    queue
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use chrono::Utc;
    use ferriskey_domain::realm::{Realm, RealmSetting};
    use uuid::Uuid;

    use super::*;
    use crate::domain::{
        common::{email::MockEmailPort, services::tests::create_test_realm_with_name},
        email_template::ports::MockEmailTemplateRepository,
        realm::{
            entities::{RealmScope, SmtpConfig, SmtpEncryption},
            ports::MockSmtpConfigRepository,
        },
        seawatch::ports::MockSecurityEventRepository,
        trident::login_mail::{LoginMailKind, test_support::NoopTemplateRenderer},
    };

    fn realm_named(name: &str) -> Realm {
        let mut realm = create_test_realm_with_name(name);
        let mut settings = RealmSetting::new(realm.id, Some("RS256".to_string()));
        settings.magic_link_template_id = Some(Uuid::new_v4());
        realm.settings = Some(settings);
        realm
    }

    fn sample_mail() -> LoginMail {
        mail_in(&realm_named("test-realm"))
    }

    fn mail_in(realm: &Realm) -> LoginMail {
        let user = crate::domain::common::services::tests::create_test_user_with_params_and_realm(
            realm,
            "testuser",
            "user@example.com".to_string(),
            true,
        );
        LoginMail {
            kind: LoginMailKind::MagicLink,
            scope: RealmScope::from_realm(realm.clone()),
            user,
            link: "https://auth.example/x".to_string(),
            requested_at: chrono::Utc::now(),
            expires_at: chrono::Utc::now() + chrono::Duration::minutes(15),
            user_agent: None,
        }
    }

    type Sent = Arc<std::sync::Mutex<Vec<Uuid>>>;

    fn sent_to(sent: &Sent) -> Vec<Uuid> {
        sent.lock().map(|guard| guard.clone()).unwrap_or_default()
    }

    fn mailer_slow_for(
        slow: &Realm,
        sent: Sent,
    ) -> LoginMailer<
        MockEmailPort,
        MockSmtpConfigRepository,
        MockSecurityEventRepository,
        MockEmailTemplateRepository,
        NoopTemplateRenderer,
    > {
        let slow = Uuid::from(slow.id);
        let mut email_port = MockEmailPort::new();
        email_port
            .expect_send_email()
            .returning(move |config, _, _, _, _| {
                let sent = Arc::clone(&sent);
                let realm_id = config.realm_id;
                Box::pin(async move {
                    if realm_id == slow {
                        tokio::time::sleep(Duration::from_secs(30)).await;
                    }
                    if let Ok(mut guard) = sent.lock() {
                        guard.push(realm_id);
                    }
                    Ok(())
                })
            });
        mailer_over(email_port)
    }

    fn slow_mailer(
        sent: Arc<AtomicUsize>,
    ) -> LoginMailer<
        MockEmailPort,
        MockSmtpConfigRepository,
        MockSecurityEventRepository,
        MockEmailTemplateRepository,
        NoopTemplateRenderer,
    > {
        let mut email_port = MockEmailPort::new();
        email_port
            .expect_send_email()
            .returning(move |_, _, _, _, _| {
                let sent = Arc::clone(&sent);
                Box::pin(async move {
                    tokio::time::sleep(Duration::from_secs(30)).await;
                    sent.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                })
            });
        mailer_over(email_port)
    }

    fn mailer_over(
        email_port: MockEmailPort,
    ) -> LoginMailer<
        MockEmailPort,
        MockSmtpConfigRepository,
        MockSecurityEventRepository,
        MockEmailTemplateRepository,
        NoopTemplateRenderer,
    > {
        let mut smtp = MockSmtpConfigRepository::new();
        smtp.expect_get_by_realm_id().returning(|realm_id| {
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
        let mut events = MockSecurityEventRepository::new();
        events
            .expect_store_event()
            .returning(|_| Box::pin(async { Ok(()) }));
        let mut templates = MockEmailTemplateRepository::new();
        templates
            .expect_get_by_id()
            .returning(|_, _| Box::pin(async { Ok(None) }));
        LoginMailer::new(
            Arc::new(email_port),
            Arc::new(smtp),
            Arc::new(events),
            Arc::new(templates),
            Arc::new(NoopTemplateRenderer),
        )
    }

    #[tokio::test(start_paused = true)]
    async fn enqueue_returns_before_the_slow_send_completes() {
        let sent = Arc::new(AtomicUsize::new(0));
        let queue = spawn_login_mail_queue(slow_mailer(Arc::clone(&sent)));

        let accepted = queue.enqueue(sample_mail());

        assert!(accepted.is_ok());
        assert_eq!(sent.load(Ordering::SeqCst), 0);
        tokio::time::sleep(Duration::from_secs(31)).await;
        assert_eq!(sent.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_realm_with_a_slow_server_leaves_send_slots_to_the_others() {
        let slow = realm_named("slow");
        let fast = realm_named("fast");
        let sent = Sent::default();
        let queue = spawn_login_mail_queue(mailer_slow_for(&slow, Arc::clone(&sent)));

        for _ in 0..MAX_CONCURRENT_SENDS {
            assert!(queue.enqueue(mail_in(&slow)).is_ok());
        }
        assert!(queue.enqueue(mail_in(&fast)).is_ok());
        tokio::time::sleep(Duration::from_secs(1)).await;

        assert_eq!(sent_to(&sent), vec![Uuid::from(fast.id)]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_realm_cannot_fill_the_queue_of_the_others() {
        let slow = realm_named("slow");
        let fast = realm_named("fast");
        let queue = spawn_login_mail_queue(mailer_slow_for(&slow, Sent::default()));

        for _ in 0..QUEUE_CAPACITY_PER_REALM {
            assert!(queue.enqueue(mail_in(&slow)).is_ok());
        }

        assert!(matches!(
            queue.enqueue(mail_in(&slow)),
            Err(LoginMailRejected)
        ));
        assert!(queue.enqueue(mail_in(&fast)).is_ok());
    }

    #[tokio::test(start_paused = true)]
    async fn a_delivered_mail_frees_its_place_in_the_queue_of_its_realm() {
        let slow = realm_named("slow");
        let queue = spawn_login_mail_queue(mailer_slow_for(&slow, Sent::default()));

        for _ in 0..QUEUE_CAPACITY_PER_REALM {
            assert!(queue.enqueue(mail_in(&slow)).is_ok());
        }
        tokio::time::sleep(Duration::from_secs(31)).await;

        assert!(queue.enqueue(mail_in(&slow)).is_ok());
    }

    #[tokio::test(start_paused = true)]
    async fn a_queue_at_capacity_refuses_the_mail() {
        let sent = Arc::new(AtomicUsize::new(0));
        let queue = spawn_with_limits(
            slow_mailer(Arc::clone(&sent)),
            Limits {
                queued: 1,
                ..LIMITS
            },
        );

        let first = queue.enqueue(sample_mail());
        let second = queue.enqueue(sample_mail());

        assert!(first.is_ok());
        assert!(matches!(second, Err(LoginMailRejected)));
    }
}
