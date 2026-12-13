use std::sync::Arc;
use std::time::Duration as StdDuration;

use chrono::{DateTime, Duration, Utc};
use futures::stream::{FuturesUnordered, StreamExt};
use sea_orm::{ConnectionTrait, DatabaseBackend, DatabaseConnection, FromQueryResult, Statement};
use tokio::sync::Notify;
use tokio::time::{Instant, MissedTickBehavior, interval_at};
use tracing::{error, warn};
use uuid::Uuid;

use crate::domain::{
    common::{email::EmailPort, entities::app_errors::CoreError},
    crypto::HasherRepository,
    email_template::ports::{EmailTemplateRepository, TemplateRenderer},
    realm::ports::{RealmRepository, SmtpConfigRepository},
    seawatch::ports::SecurityEventRepository,
    trident::{
        login_mail::{LoginMailKind, QueuedLoginMail},
        login_mail_delivery::{LEASE_SECONDS, LoginMailDelivery, MAX_IN_FLIGHT},
        ports::{LoginMailOutbox, MagicLinkRepository, PasswordResetTokenRepository},
    },
    user::ports::UserRepository,
};

const POLL_PERIOD: StdDuration = StdDuration::from_secs(5);
const ATTEMPT_DEADLINE: StdDuration = StdDuration::from_secs(90);

const _: () = assert!(ATTEMPT_DEADLINE.as_secs() < LEASE_SECONDS as u64);

const INSERT_SQL: &str = r#"
INSERT INTO login_mail_outbox (
    id, realm_id, user_id, kind, token_id, base_url, user_agent,
    requested_at, expires_at, attempt_count, next_attempt_at
)
VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
"#;

const CLAIM_DUE_SQL: &str = r#"
UPDATE login_mail_outbox
SET leased_until = $1, attempt_count = attempt_count + 1
WHERE id IN (
    SELECT id FROM login_mail_outbox
    WHERE next_attempt_at <= $2 AND (leased_until IS NULL OR leased_until <= $2)
        AND kind = ANY(string_to_array($4, ','))
    ORDER BY next_attempt_at
    LIMIT $3
    FOR UPDATE SKIP LOCKED
)
RETURNING *
"#;

const RETRY_SQL: &str = r#"
UPDATE login_mail_outbox
SET next_attempt_at = $2, leased_until = NULL
WHERE id = $1 AND leased_until IS NOT DISTINCT FROM $3
"#;

const COMPLETE_SQL: &str =
    "DELETE FROM login_mail_outbox WHERE id = $1 AND leased_until IS NOT DISTINCT FROM $2";

#[derive(Debug, Clone)]
pub struct PostgresLoginMailOutbox {
    db: DatabaseConnection,
    wake: Arc<Notify>,
}

impl PostgresLoginMailOutbox {
    pub fn new(db: DatabaseConnection, wake: Arc<Notify>) -> Self {
        Self { db, wake }
    }
}

#[derive(Debug, FromQueryResult)]
struct OutboxRow {
    id: Uuid,
    realm_id: Uuid,
    user_id: Uuid,
    kind: String,
    token_id: Uuid,
    base_url: String,
    user_agent: Option<String>,
    requested_at: DateTime<Utc>,
    expires_at: DateTime<Utc>,
    attempt_count: i32,
    leased_until: Option<DateTime<Utc>>,
}

impl TryFrom<OutboxRow> for QueuedLoginMail {
    type Error = CoreError;

    fn try_from(row: OutboxRow) -> Result<Self, Self::Error> {
        let kind = LoginMailKind::from_email_type(&row.kind).ok_or_else(|| {
            error!(kind = %row.kind, "A queued login mail has an unknown kind");
            CoreError::InternalServerError
        })?;

        Ok(Self {
            id: row.id,
            kind,
            realm_id: row.realm_id.into(),
            user_id: row.user_id,
            token_id: row.token_id,
            base_url: row.base_url,
            user_agent: row.user_agent,
            requested_at: row.requested_at,
            expires_at: row.expires_at,
            attempt_count: u32::try_from(row.attempt_count).unwrap_or_default(),
            leased_until: row.leased_until,
        })
    }
}

fn internal(context: &'static str) -> impl FnOnce(sea_orm::DbErr) -> CoreError {
    move |e| {
        error!("{context}: {e}");
        CoreError::InternalServerError
    }
}

impl LoginMailOutbox for PostgresLoginMailOutbox {
    async fn enqueue(&self, mail: &QueuedLoginMail) -> Result<(), CoreError> {
        let attempt_count =
            i32::try_from(mail.attempt_count).map_err(|_| CoreError::InternalServerError)?;

        self.db
            .execute(Statement::from_sql_and_values(
                DatabaseBackend::Postgres,
                INSERT_SQL,
                [
                    mail.id.into(),
                    Uuid::from(mail.realm_id).into(),
                    mail.user_id.into(),
                    mail.kind.email_type().into(),
                    mail.token_id.into(),
                    mail.base_url.clone().into(),
                    mail.user_agent.clone().into(),
                    mail.requested_at.into(),
                    mail.expires_at.into(),
                    attempt_count.into(),
                    mail.requested_at.into(),
                ],
            ))
            .await
            .map_err(internal("enqueue a login mail"))?;

        self.wake.notify_one();

        Ok(())
    }

    async fn claim_due(
        &self,
        limit: u32,
        lease: Duration,
    ) -> Result<Vec<QueuedLoginMail>, CoreError> {
        let now = Utc::now();
        let kinds = LoginMailKind::ALL.map(LoginMailKind::email_type).join(",");

        OutboxRow::find_by_statement(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            CLAIM_DUE_SQL,
            [
                (now + lease).into(),
                now.into(),
                i64::from(limit).into(),
                kinds.into(),
            ],
        ))
        .all(&self.db)
        .await
        .map_err(internal("claim the login mails that are due"))?
        .into_iter()
        .map(QueuedLoginMail::try_from)
        .collect()
    }

    async fn complete(&self, mail: &QueuedLoginMail) -> Result<(), CoreError> {
        self.db
            .execute(Statement::from_sql_and_values(
                DatabaseBackend::Postgres,
                COMPLETE_SQL,
                [mail.id.into(), mail.leased_until.into()],
            ))
            .await
            .map_err(internal("complete a login mail"))?;

        Ok(())
    }

    async fn retry_at(
        &self,
        mail: &QueuedLoginMail,
        next_attempt_at: DateTime<Utc>,
    ) -> Result<(), CoreError> {
        self.db
            .execute(Statement::from_sql_and_values(
                DatabaseBackend::Postgres,
                RETRY_SQL,
                [
                    mail.id.into(),
                    next_attempt_at.into(),
                    mail.leased_until.into(),
                ],
            ))
            .await
            .map_err(internal("reschedule a login mail"))?;

        Ok(())
    }
}

pub async fn login_mail_worker_task<O, RR, UR, H, ML, PRT, ES, SC, SE, ETR, TR>(
    delivery: LoginMailDelivery<O, RR, UR, H, ML, PRT, ES, SC, SE, ETR, TR>,
    wake: Arc<Notify>,
) where
    O: LoginMailOutbox + 'static,
    RR: RealmRepository + 'static,
    UR: UserRepository + 'static,
    H: HasherRepository + 'static,
    ML: MagicLinkRepository + 'static,
    PRT: PasswordResetTokenRepository + 'static,
    ES: EmailPort + 'static,
    SC: SmtpConfigRepository + 'static,
    SE: SecurityEventRepository + 'static,
    ETR: EmailTemplateRepository + 'static,
    TR: TemplateRenderer + 'static,
{
    let mut ticker = interval_at(Instant::now() + POLL_PERIOD, POLL_PERIOD);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let capacity = usize::try_from(MAX_IN_FLIGHT).unwrap_or(usize::MAX);
    let mut in_flight = FuturesUnordered::new();

    loop {
        let free = capacity.saturating_sub(in_flight.len());
        if free > 0 {
            let limit = u32::try_from(free).unwrap_or(MAX_IN_FLIGHT);
            for queued in delivery.claim(limit).await {
                in_flight.push(attempt_within_deadline(&delivery, queued));
            }
        }

        tokio::select! {
            _ = in_flight.next(), if !in_flight.is_empty() => {}
            _ = wake.notified() => {}
            _ = ticker.tick() => {}
        }
    }
}

async fn attempt_within_deadline<O, RR, UR, H, ML, PRT, ES, SC, SE, ETR, TR>(
    delivery: &LoginMailDelivery<O, RR, UR, H, ML, PRT, ES, SC, SE, ETR, TR>,
    queued: QueuedLoginMail,
) where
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
    if tokio::time::timeout(ATTEMPT_DEADLINE, delivery.process(&queued))
        .await
        .is_err()
    {
        warn!(mail_id = %queued.id, "A login mail attempt ran past its deadline and was abandoned");
        delivery.postpone(&queued).await;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    };

    use ferriskey_security::crypto::ports::MockHasherRepository;
    use sea_orm::Database as SeaOrmDatabase;
    use sqlx::Executor as _;

    use super::*;
    use crate::domain::{
        common::email::MockEmailPort,
        email_template::ports::MockEmailTemplateRepository,
        realm::ports::{MockRealmRepository, MockSmtpConfigRepository},
        seawatch::ports::MockSecurityEventRepository,
        trident::{
            login_mail::{LoginMailer, test_support::NoopTemplateRenderer},
            ports::{MockMagicLinkRepository, MockPasswordResetTokenRepository},
        },
        user::ports::MockUserRepository,
    };

    #[derive(Default)]
    struct FakeOutbox {
        pending: Mutex<Vec<QueuedLoginMail>>,
        completed: Mutex<Vec<Uuid>>,
        postponed: Mutex<Vec<Uuid>>,
        in_flight: AtomicUsize,
        peak: AtomicUsize,
    }

    impl FakeOutbox {
        fn push(&self, mail: QueuedLoginMail) {
            if let Ok(mut guard) = self.pending.lock() {
                guard.push(mail);
            }
        }

        fn completed(&self) -> Vec<Uuid> {
            self.completed.lock().map(|g| g.clone()).unwrap_or_default()
        }

        fn postponed(&self) -> Vec<Uuid> {
            self.postponed.lock().map(|g| g.clone()).unwrap_or_default()
        }

        fn peak(&self) -> usize {
            self.peak.load(Ordering::SeqCst)
        }
    }

    impl LoginMailOutbox for FakeOutbox {
        async fn enqueue(&self, mail: &QueuedLoginMail) -> Result<(), CoreError> {
            self.push(mail.clone());
            Ok(())
        }

        async fn claim_due(
            &self,
            limit: u32,
            _lease: Duration,
        ) -> Result<Vec<QueuedLoginMail>, CoreError> {
            let mut guard = self
                .pending
                .lock()
                .map_err(|_| CoreError::InternalServerError)?;
            let take = guard.len().min(limit as usize);
            let claimed: Vec<QueuedLoginMail> = guard.drain(..take).collect();
            let now = self.in_flight.fetch_add(claimed.len(), Ordering::SeqCst) + claimed.len();
            self.peak.fetch_max(now, Ordering::SeqCst);
            Ok(claimed)
        }

        async fn complete(&self, mail: &QueuedLoginMail) -> Result<(), CoreError> {
            self.in_flight.fetch_sub(1, Ordering::SeqCst);
            if let Ok(mut guard) = self.completed.lock() {
                guard.push(mail.id);
            }
            Ok(())
        }

        async fn retry_at(
            &self,
            mail: &QueuedLoginMail,
            _next_attempt_at: DateTime<Utc>,
        ) -> Result<(), CoreError> {
            self.in_flight.fetch_sub(1, Ordering::SeqCst);
            if let Ok(mut guard) = self.postponed.lock() {
                guard.push(mail.id);
            }
            Ok(())
        }
    }

    type FakeDelivery = LoginMailDelivery<
        FakeOutbox,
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

    fn fake_delivery(outbox: &Arc<FakeOutbox>, delays: Vec<StdDuration>) -> FakeDelivery {
        let mut realms = MockRealmRepository::new();
        let calls = AtomicUsize::new(0);
        realms.expect_get_by_id().returning(move |_| {
            let delay = delays.get(calls.fetch_add(1, Ordering::SeqCst)).copied();
            Box::pin(async move {
                if let Some(delay) = delay {
                    tokio::time::sleep(delay).await;
                }
                Ok(None)
            })
        });

        LoginMailDelivery::new(
            Arc::clone(outbox),
            Arc::new(realms),
            Arc::new(MockUserRepository::new()),
            Arc::new(MockHasherRepository::new()),
            Arc::new(MockMagicLinkRepository::new()),
            Arc::new(MockPasswordResetTokenRepository::new()),
            LoginMailer::new(
                Arc::new(MockEmailPort::new()),
                Arc::new(MockSmtpConfigRepository::new()),
                Arc::new(MockSecurityEventRepository::new()),
                Arc::new(MockEmailTemplateRepository::new()),
                Arc::new(NoopTemplateRenderer),
            ),
        )
    }

    fn pending_mail() -> QueuedLoginMail {
        QueuedLoginMail::new(
            LoginMailKind::MagicLink,
            Uuid::new_v4().into(),
            Uuid::new_v4(),
            Uuid::new_v4(),
            "https://auth.example".to_string(),
            None,
            Utc::now(),
            Utc::now() + Duration::minutes(15),
        )
    }

    fn start_worker(outbox: &Arc<FakeOutbox>) -> (Arc<Notify>, tokio::task::JoinHandle<()>) {
        start_worker_with(outbox, Vec::new())
    }

    fn start_worker_with(
        outbox: &Arc<FakeOutbox>,
        delays: Vec<StdDuration>,
    ) -> (Arc<Notify>, tokio::task::JoinHandle<()>) {
        let wake = Arc::new(Notify::new());
        let task = tokio::spawn(login_mail_worker_task(
            fake_delivery(outbox, delays),
            Arc::clone(&wake),
        ));
        (wake, task)
    }

    #[tokio::test(start_paused = true)]
    async fn a_wake_up_delivers_the_mail_without_waiting_for_the_tick() {
        let outbox = Arc::new(FakeOutbox::default());
        let (wake, task) = start_worker(&outbox);
        tokio::time::sleep(StdDuration::from_millis(10)).await;
        let mail = pending_mail();
        outbox.push(mail.clone());
        let started = Instant::now();

        wake.notify_one();
        tokio::time::sleep(StdDuration::from_millis(10)).await;

        assert_eq!(outbox.completed(), vec![mail.id]);
        assert!(started.elapsed() < POLL_PERIOD);
        task.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn a_mail_without_a_wake_up_is_delivered_at_the_next_tick() {
        let outbox = Arc::new(FakeOutbox::default());
        let (_wake, task) = start_worker(&outbox);
        tokio::time::sleep(StdDuration::from_millis(10)).await;
        let mail = pending_mail();
        outbox.push(mail.clone());

        tokio::time::sleep(StdDuration::from_secs(4)).await;
        assert!(outbox.completed().is_empty());

        tokio::time::sleep(StdDuration::from_secs(2)).await;
        assert_eq!(outbox.completed(), vec![mail.id]);
        task.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn a_mail_left_before_the_worker_started_is_delivered_at_once() {
        let outbox = Arc::new(FakeOutbox::default());
        let mail = pending_mail();
        outbox.push(mail.clone());

        let (_wake, task) = start_worker(&outbox);
        tokio::time::sleep(StdDuration::from_millis(10)).await;

        assert_eq!(outbox.completed(), vec![mail.id]);
        task.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn a_full_batch_is_followed_by_another_claim_before_the_next_tick() {
        let outbox = Arc::new(FakeOutbox::default());
        let (wake, task) = start_worker(&outbox);
        tokio::time::sleep(StdDuration::from_millis(10)).await;
        for _ in 0..9 {
            outbox.push(pending_mail());
        }

        wake.notify_one();
        tokio::time::sleep(StdDuration::from_millis(10)).await;

        assert_eq!(outbox.completed().len(), 9);
        task.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn a_finished_attempt_frees_its_slot_while_a_slow_one_is_still_running() {
        let outbox = Arc::new(FakeOutbox::default());
        for _ in 0..7 {
            outbox.push(pending_mail());
        }
        let mut delays = vec![StdDuration::from_secs(30)];
        delays.extend(std::iter::repeat_n(StdDuration::from_secs(1), 6));

        let (_wake, task) = start_worker_with(&outbox, delays);
        tokio::time::sleep(StdDuration::from_secs(4)).await;

        assert_eq!(outbox.completed().len(), 6);
        assert!(outbox.peak() <= MAX_IN_FLIGHT as usize);
        assert!(outbox.peak() >= 2);

        tokio::time::sleep(StdDuration::from_secs(30)).await;
        assert_eq!(outbox.completed().len(), 7);
        task.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn an_attempt_still_running_at_the_deadline_is_abandoned_and_postponed() {
        let outbox = Arc::new(FakeOutbox::default());
        let mail = pending_mail();
        outbox.push(mail.clone());

        let (_wake, task) = start_worker_with(&outbox, vec![StdDuration::from_secs(1000)]);
        tokio::time::sleep(StdDuration::from_secs(89)).await;
        assert!(outbox.postponed().is_empty());

        tokio::time::sleep(StdDuration::from_secs(2)).await;
        assert_eq!(outbox.postponed(), vec![mail.id]);
        assert!(outbox.completed().is_empty());
        task.abort();
    }

    fn row(kind: &str) -> OutboxRow {
        OutboxRow {
            id: Uuid::new_v4(),
            realm_id: Uuid::new_v4(),
            user_id: Uuid::new_v4(),
            kind: kind.to_string(),
            token_id: Uuid::new_v4(),
            base_url: "https://auth.example".to_string(),
            user_agent: None,
            requested_at: Utc::now(),
            expires_at: Utc::now(),
            attempt_count: 2,
            leased_until: None,
        }
    }

    #[test]
    fn a_row_converts_to_a_queued_mail_for_both_kinds() {
        for (stored, kind) in [
            ("magic_link", LoginMailKind::MagicLink),
            ("reset_password", LoginMailKind::PasswordReset),
        ] {
            let converted = QueuedLoginMail::try_from(row(stored));

            assert!(
                matches!(converted, Ok(ref mail) if mail.kind == kind && mail.attempt_count == 2)
            );
        }
    }

    #[test]
    fn a_row_with_an_unknown_kind_is_an_internal_error() {
        let converted = QueuedLoginMail::try_from(row("carrier_pigeon"));

        assert!(matches!(converted, Err(CoreError::InternalServerError)));
    }

    struct Fixture {
        outbox: PostgresLoginMailOutbox,
        schema_url: String,
        pool: sqlx::PgPool,
        realm_id: Uuid,
        user_id: Uuid,
    }

    async fn setup() -> Fixture {
        let base_url = std::env::var("DATABASE_URL").unwrap_or_else(|_| {
            "postgres://ferriskey:ferriskey@localhost:5432/ferriskey".to_string()
        });
        let schema = format!("login_mail_outbox_test_{}", Uuid::new_v4().simple());

        let admin_pool = sqlx::PgPool::connect(&base_url)
            .await
            .expect("connect admin pool");
        admin_pool
            .execute(sqlx::query(&format!(r#"CREATE SCHEMA "{}""#, schema)))
            .await
            .expect("create test schema");

        let separator = if base_url.contains('?') { '&' } else { '?' };
        let schema_url = format!("{base_url}{separator}options=-c search_path={schema}");
        let pool = sqlx::PgPool::connect(&schema_url)
            .await
            .expect("connect schema pool");
        sqlx::migrate!("./migrations")
            .run(&pool)
            .await
            .expect("run migrations");

        let realm_id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO realms (id, name, created_at, updated_at) VALUES ($1, $2, NOW(), NOW())",
        )
        .bind(realm_id)
        .bind(format!("realm-{}", realm_id.simple()))
        .execute(&pool)
        .await
        .expect("insert realm");
        let user_id = insert_user(&pool, realm_id).await;

        let db = SeaOrmDatabase::connect(&schema_url)
            .await
            .expect("sea-orm connect");

        Fixture {
            outbox: PostgresLoginMailOutbox::new(db, Arc::new(Notify::new())),
            schema_url,
            pool,
            realm_id,
            user_id,
        }
    }

    async fn insert_user(pool: &sqlx::PgPool, realm_id: Uuid) -> Uuid {
        let user_id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO users (id, realm_id, username, email_verified, enabled, created_at, updated_at) \
             VALUES ($1, $2, $3, TRUE, TRUE, NOW(), NOW())",
        )
        .bind(user_id)
        .bind(realm_id)
        .bind(format!("user-{}", user_id.simple()))
        .execute(pool)
        .await
        .expect("insert user");
        user_id
    }

    fn micros(at: DateTime<Utc>) -> DateTime<Utc> {
        DateTime::from_timestamp_micros(at.timestamp_micros()).expect("representable")
    }

    fn stored_mail(fixture: &Fixture, requested_at: DateTime<Utc>) -> QueuedLoginMail {
        QueuedLoginMail::new(
            LoginMailKind::PasswordReset,
            fixture.realm_id.into(),
            fixture.user_id,
            Uuid::new_v4(),
            "https://auth.example".to_string(),
            Some("Mozilla/5.0 (test)".to_string()),
            micros(requested_at),
            micros(requested_at + Duration::minutes(30)),
        )
    }

    async fn expire_lease(pool: &sqlx::PgPool, id: Uuid) {
        sqlx::query(
            "UPDATE login_mail_outbox SET leased_until = NOW() - INTERVAL '1 second' WHERE id = $1",
        )
        .bind(id)
        .execute(pool)
        .await
        .expect("expire lease");
    }

    async fn count(pool: &sqlx::PgPool) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM login_mail_outbox")
            .fetch_one(pool)
            .await
            .expect("count")
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn an_enqueued_mail_is_claimed_once_with_every_field() {
        let fixture = setup().await;
        let mail = stored_mail(&fixture, Utc::now() - Duration::seconds(5));
        fixture.outbox.enqueue(&mail).await.expect("enqueue");

        let claimed = fixture
            .outbox
            .claim_due(4, Duration::seconds(120))
            .await
            .expect("claim");
        let again = fixture
            .outbox
            .claim_due(4, Duration::seconds(120))
            .await
            .expect("claim again");

        let leased_until = claimed.first().and_then(|claimed| claimed.leased_until);
        assert!(leased_until.is_some());
        assert_eq!(
            claimed,
            vec![QueuedLoginMail {
                attempt_count: 1,
                leased_until,
                ..mail
            }]
        );
        assert!(again.is_empty());
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_mail_whose_lease_ran_out_is_claimed_by_another_instance() {
        let fixture = setup().await;
        let mail = stored_mail(&fixture, Utc::now() - Duration::seconds(5));
        fixture.outbox.enqueue(&mail).await.expect("enqueue");
        fixture
            .outbox
            .claim_due(4, Duration::seconds(120))
            .await
            .expect("claim");
        expire_lease(&fixture.pool, mail.id).await;
        let restarted = PostgresLoginMailOutbox::new(
            SeaOrmDatabase::connect(&fixture.schema_url)
                .await
                .expect("new connection"),
            Arc::new(Notify::new()),
        );

        let claimed = restarted
            .claim_due(4, Duration::seconds(120))
            .await
            .expect("claim");

        assert_eq!(claimed.len(), 1);
        assert_eq!(claimed[0].id, mail.id);
        assert_eq!(claimed[0].attempt_count, 2);
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn retry_at_hides_the_mail_until_that_time() {
        let fixture = setup().await;
        let mail = stored_mail(&fixture, Utc::now() - Duration::seconds(5));
        fixture.outbox.enqueue(&mail).await.expect("enqueue");
        let claimed = fixture
            .outbox
            .claim_due(4, Duration::seconds(120))
            .await
            .expect("claim");

        fixture
            .outbox
            .retry_at(&claimed[0], Utc::now() + Duration::hours(1))
            .await
            .expect("retry later");
        let hidden = fixture
            .outbox
            .claim_due(4, Duration::seconds(120))
            .await
            .expect("claim hidden");
        fixture
            .outbox
            .retry_at(&mail, Utc::now() - Duration::seconds(1))
            .await
            .expect("retry now");
        let due = fixture
            .outbox
            .claim_due(4, Duration::seconds(120))
            .await
            .expect("claim due");

        assert!(hidden.is_empty());
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].attempt_count, 2);
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn complete_deletes_the_mail() {
        let fixture = setup().await;
        let mail = stored_mail(&fixture, Utc::now() - Duration::seconds(5));
        fixture.outbox.enqueue(&mail).await.expect("enqueue");

        fixture.outbox.complete(&mail).await.expect("complete");

        assert_eq!(count(&fixture.pool).await, 0);
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn the_limit_and_the_due_order_are_respected() {
        let fixture = setup().await;
        let now = Utc::now();
        let latest = stored_mail(&fixture, now - Duration::seconds(10));
        let earliest = stored_mail(&fixture, now - Duration::seconds(30));
        let middle = stored_mail(&fixture, now - Duration::seconds(20));
        for mail in [&latest, &earliest, &middle] {
            fixture.outbox.enqueue(mail).await.expect("enqueue");
        }

        let mut first = fixture
            .outbox
            .claim_due(2, Duration::seconds(120))
            .await
            .expect("first claim");
        first.sort_by_key(|mail| mail.requested_at);
        let second = fixture
            .outbox
            .claim_due(2, Duration::seconds(120))
            .await
            .expect("second claim");

        assert_eq!(
            first.iter().map(|mail| mail.id).collect::<Vec<_>>(),
            vec![earliest.id, middle.id]
        );
        assert_eq!(
            second.iter().map(|mail| mail.id).collect::<Vec<_>>(),
            vec![latest.id]
        );
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_mail_that_is_not_due_yet_is_not_claimed() {
        let fixture = setup().await;
        let mail = stored_mail(&fixture, Utc::now() + Duration::hours(1));
        fixture.outbox.enqueue(&mail).await.expect("enqueue");

        let claimed = fixture
            .outbox
            .claim_due(4, Duration::seconds(120))
            .await
            .expect("claim");

        assert!(claimed.is_empty());
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn deleting_the_user_deletes_its_queued_mail() {
        let fixture = setup().await;
        let other_user = insert_user(&fixture.pool, fixture.realm_id).await;
        let mail = stored_mail(&fixture, Utc::now());
        let mut kept = stored_mail(&fixture, Utc::now());
        kept.user_id = other_user;
        fixture.outbox.enqueue(&mail).await.expect("enqueue");
        fixture.outbox.enqueue(&kept).await.expect("enqueue other");

        sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(fixture.user_id)
            .execute(&fixture.pool)
            .await
            .expect("delete user");

        assert_eq!(count(&fixture.pool).await, 1);
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn the_table_holds_no_token_and_no_link() {
        let fixture = setup().await;

        let mut columns: Vec<String> = sqlx::query_scalar(
            "SELECT column_name::text FROM information_schema.columns \
             WHERE table_schema = current_schema() AND table_name = 'login_mail_outbox'",
        )
        .fetch_all(&fixture.pool)
        .await
        .expect("columns");
        columns.sort();

        assert_eq!(
            columns,
            vec![
                "attempt_count",
                "base_url",
                "expires_at",
                "id",
                "kind",
                "leased_until",
                "next_attempt_at",
                "realm_id",
                "requested_at",
                "token_id",
                "user_agent",
                "user_id",
            ]
        );
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_row_of_an_unknown_kind_is_never_claimed_and_blocks_nobody() {
        let fixture = setup().await;
        let known = stored_mail(&fixture, Utc::now() - Duration::seconds(5));
        fixture.outbox.enqueue(&known).await.expect("enqueue");
        let unknown = stored_mail(&fixture, Utc::now() - Duration::seconds(10));
        fixture.outbox.enqueue(&unknown).await.expect("enqueue");
        sqlx::query("UPDATE login_mail_outbox SET kind = 'carrier_pigeon' WHERE id = $1")
            .bind(unknown.id)
            .execute(&fixture.pool)
            .await
            .expect("set unknown kind");

        let claimed = fixture
            .outbox
            .claim_due(4, Duration::seconds(120))
            .await
            .expect("claim");

        assert_eq!(
            claimed.iter().map(|mail| mail.id).collect::<Vec<_>>(),
            vec![known.id]
        );
        let (leased, attempts): (Option<DateTime<Utc>>, i32) = sqlx::query_as(
            "SELECT leased_until, attempt_count FROM login_mail_outbox WHERE id = $1",
        )
        .bind(unknown.id)
        .fetch_one(&fixture.pool)
        .await
        .expect("read unknown row");
        assert!(leased.is_none());
        assert_eq!(attempts, 0);
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_settlement_from_a_claim_that_was_taken_over_changes_nothing() {
        let fixture = setup().await;
        let mail = stored_mail(&fixture, Utc::now() - Duration::seconds(5));
        fixture.outbox.enqueue(&mail).await.expect("enqueue");
        let first = fixture
            .outbox
            .claim_due(4, Duration::seconds(120))
            .await
            .expect("first claim")
            .remove(0);
        expire_lease(&fixture.pool, mail.id).await;
        let other = PostgresLoginMailOutbox::new(
            SeaOrmDatabase::connect(&fixture.schema_url)
                .await
                .expect("new connection"),
            Arc::new(Notify::new()),
        );
        let second = other
            .claim_due(4, Duration::seconds(120))
            .await
            .expect("second claim")
            .remove(0);

        fixture
            .outbox
            .complete(&first)
            .await
            .expect("stale complete");
        fixture
            .outbox
            .retry_at(&first, Utc::now() + Duration::hours(1))
            .await
            .expect("stale retry");

        let (leased, next): (Option<DateTime<Utc>>, DateTime<Utc>) = sqlx::query_as(
            "SELECT leased_until, next_attempt_at FROM login_mail_outbox WHERE id = $1",
        )
        .bind(mail.id)
        .fetch_one(&fixture.pool)
        .await
        .expect("row survives");
        assert_eq!(leased, second.leased_until);
        assert_eq!(next, mail.requested_at);

        other.complete(&second).await.expect("holder completes");
        assert_eq!(count(&fixture.pool).await, 0);
    }
}
