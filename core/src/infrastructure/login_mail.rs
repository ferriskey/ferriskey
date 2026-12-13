use std::sync::Arc;

use tokio::sync::{Semaphore, mpsc};

use crate::domain::{
    common::email::EmailPort,
    email_template::ports::{EmailTemplateRepository, TemplateRenderer},
    realm::ports::SmtpConfigRepository,
    seawatch::ports::SecurityEventRepository,
    trident::{
        login_mail::{LoginMail, LoginMailRejected, LoginMailer},
        ports::LoginMailQueue,
    },
};

const QUEUE_CAPACITY: usize = 1024;
const MAX_CONCURRENT_SENDS: usize = 4;

#[derive(Clone, Debug)]
pub struct TokioLoginMailQueue {
    sender: mpsc::Sender<LoginMail>,
}

impl LoginMailQueue for TokioLoginMailQueue {
    fn enqueue(&self, mail: LoginMail) -> Result<(), LoginMailRejected> {
        self.sender.try_send(mail).map_err(|_| LoginMailRejected)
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
    spawn_with_limits(mailer, QUEUE_CAPACITY, MAX_CONCURRENT_SENDS)
}

fn spawn_with_limits<ES, SC, SE, ETR, TR>(
    mailer: LoginMailer<ES, SC, SE, ETR, TR>,
    capacity: usize,
    concurrency: usize,
) -> TokioLoginMailQueue
where
    ES: EmailPort + 'static,
    SC: SmtpConfigRepository + 'static,
    SE: SecurityEventRepository + 'static,
    ETR: EmailTemplateRepository + 'static,
    TR: TemplateRenderer + 'static,
{
    let (sender, mut receiver) = mpsc::channel::<LoginMail>(capacity);
    let mailer = Arc::new(mailer);

    tokio::spawn(async move {
        let semaphore = Arc::new(Semaphore::new(concurrency));

        while let Some(mail) = receiver.recv().await {
            let permit = match Arc::clone(&semaphore).acquire_owned().await {
                Ok(permit) => permit,
                Err(_) => break,
            };

            let mailer = Arc::clone(&mailer);
            tokio::spawn(async move {
                mailer.deliver(mail).await;
                drop(permit);
            });
        }
    });

    TokioLoginMailQueue { sender }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use chrono::Utc;
    use ferriskey_domain::realm::RealmSetting;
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

    fn sample_mail() -> LoginMail {
        let mut realm = create_test_realm_with_name("test-realm");
        let mut settings = RealmSetting::new(realm.id, Some("RS256".to_string()));
        settings.magic_link_template_id = Some(Uuid::new_v4());
        realm.settings = Some(settings);
        let user = crate::domain::common::services::tests::create_test_user_with_params_and_realm(
            &realm,
            "testuser",
            "user@example.com".to_string(),
            true,
        );
        LoginMail {
            kind: LoginMailKind::MagicLink,
            scope: RealmScope::from_realm(realm),
            user,
            link: "https://auth.example/x".to_string(),
            requested_at: chrono::Utc::now(),
            expires_at: chrono::Utc::now() + chrono::Duration::minutes(15),
            user_agent: None,
        }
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
    async fn a_queue_at_capacity_refuses_the_mail() {
        let sent = Arc::new(AtomicUsize::new(0));
        let queue = spawn_with_limits(slow_mailer(Arc::clone(&sent)), 1, 1);

        let first = queue.enqueue(sample_mail());
        let second = queue.enqueue(sample_mail());

        assert!(first.is_ok());
        assert!(matches!(second, Err(LoginMailRejected)));
    }
}
