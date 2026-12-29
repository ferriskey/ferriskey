use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration as StdDuration;

use chrono::{DateTime, Duration, Utc};
use futures::stream::{FuturesUnordered, StreamExt};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, DatabaseBackend,
    DatabaseConnection, EntityTrait, FromQueryResult, QueryFilter, Statement, TransactionTrait,
};
use tokio::sync::Notify;
use tokio::time::{Instant, MissedTickBehavior, interval_at};
use tracing::error;
use uuid::Uuid;

use crate::domain::{
    common::{email::EmailPort, entities::app_errors::CoreError},
    crypto::HasherRepository,
    email_template::ports::{EmailTemplateRepository, TemplateRenderer},
    realm::{
        entities::RealmId,
        ports::{RealmRepository, SmtpConfigRepository},
    },
    seawatch::ports::SecurityEventRepository,
    trident::{
        entities::ActionToken,
        login_mail::{LoginMailKind, QueuedLoginMail, pending_token_hash_pattern},
        login_mail_delivery::{LoginMailDelivery, MAX_IN_FLIGHT, MAX_IN_FLIGHT_PER_REALM},
        ports::LoginMailOutbox,
    },
    user::{entities::RequiredAction, ports::UserRepository},
};
use crate::entity::action_tokens::{
    ActiveModel as ActionTokenActiveModel, Column as ActionTokenColumn, Entity as ActionTokenEntity,
};

const POLL_PERIOD: StdDuration = StdDuration::from_secs(5);

const INSERT_SQL: &str = r#"
INSERT INTO login_mail_outbox (
    id, realm_id, user_id, email, kind, token_id, base_url, user_agent,
    requested_at, expires_at, attempt_count, next_attempt_at, metadata
)
VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)
"#;

const CLAIM_NEXT_SQL: &str = r#"
UPDATE login_mail_outbox
SET leased_until = $1, attempt_count = attempt_count + 1
WHERE id = (
    SELECT id FROM login_mail_outbox
    WHERE next_attempt_at <= $2 AND (leased_until IS NULL OR leased_until <= $2)
        AND kind = ANY(string_to_array($3, ','))
        AND NOT (realm_id::text = ANY(string_to_array($4, ',')))
    ORDER BY next_attempt_at
    LIMIT 1
    FOR UPDATE SKIP LOCKED
)
RETURNING *
"#;

const ISSUE_MAGIC_LINK_SQL: &str = r#"
WITH held AS (
    UPDATE login_mail_outbox
    SET token_id = $1
    WHERE id = $2 AND token_id = $3 AND leased_until IS NOT DISTINCT FROM $4
    RETURNING id
)
UPDATE magic_links
SET token_id = $1, token = $5
WHERE token_id = $3 AND user_id = $6 AND realm_id = $7 AND EXISTS (SELECT 1 FROM held)
"#;

const ISSUE_RESET_TOKEN_SQL: &str = r#"
WITH held AS (
    UPDATE login_mail_outbox
    SET token_id = $1
    WHERE id = $2 AND token_id = $3 AND leased_until IS NOT DISTINCT FROM $4
    RETURNING id
)
UPDATE password_reset_tokens
SET token_id = $1, token_hash = $5
WHERE token_id = $3 AND user_id = $6 AND realm_id = $7 AND EXISTS (SELECT 1 FROM held)
"#;

const ISSUE_ACTION_TOKEN_SQL: &str = r#"
WITH held AS (
    UPDATE login_mail_outbox
    SET token_id = $1
    WHERE id = $2 AND token_id = $3 AND leased_until IS NOT DISTINCT FROM $4
    RETURNING id
)
UPDATE action_tokens
SET token_id = $1, token_hash = $5
WHERE token_id = $3
  AND user_id = $6
  AND realm_id = $7
  AND consumed_at IS NULL
  AND completed_at IS NULL
  AND EXISTS (SELECT 1 FROM held)
"#;

const RETRY_SQL: &str = r#"
UPDATE login_mail_outbox
SET next_attempt_at = $2, leased_until = NULL
WHERE id = $1 AND leased_until IS NOT DISTINCT FROM $3
"#;

const DISCARD_MAGIC_LINK_SQL: &str = r#"
WITH held AS (
    DELETE FROM login_mail_outbox
    WHERE id = $1 AND leased_until IS NOT DISTINCT FROM $2
    RETURNING token_id
)
DELETE FROM magic_links
WHERE token_id = (SELECT token_id FROM held) AND user_id = $3 AND realm_id = $4 AND token LIKE $5
"#;

const DISCARD_RESET_TOKEN_SQL: &str = r#"
WITH held AS (
    DELETE FROM login_mail_outbox
    WHERE id = $1 AND leased_until IS NOT DISTINCT FROM $2
    RETURNING token_id
)
DELETE FROM password_reset_tokens
WHERE token_id = (SELECT token_id FROM held) AND user_id = $3 AND realm_id = $4 AND token_hash LIKE $5
"#;

const DISCARD_ACTION_TOKEN_SQL: &str = r#"
WITH held AS (
    DELETE FROM login_mail_outbox
    WHERE id = $1 AND leased_until IS NOT DISTINCT FROM $2
    RETURNING token_id
)
DELETE FROM action_tokens
WHERE token_id = (SELECT token_id FROM held) AND user_id = $3 AND realm_id = $4 AND token_hash LIKE $5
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
    email: String,
    kind: String,
    token_id: Uuid,
    base_url: String,
    user_agent: Option<String>,
    requested_at: DateTime<Utc>,
    expires_at: DateTime<Utc>,
    attempt_count: i32,
    leased_until: Option<DateTime<Utc>>,
    metadata: Option<serde_json::Value>,
}

impl TryFrom<OutboxRow> for QueuedLoginMail {
    type Error = CoreError;

    fn try_from(row: OutboxRow) -> Result<Self, Self::Error> {
        let kind = LoginMailKind::from_email_type(&row.kind).ok_or_else(|| {
            error!(kind = %row.kind, "A queued login mail has an unknown kind");
            CoreError::InternalServerError
        })?;

        let actions = row
            .metadata
            .as_ref()
            .and_then(|meta| meta.get("actions"))
            .and_then(|value| serde_json::from_value::<Vec<RequiredAction>>(value.clone()).ok())
            .unwrap_or_default();

        Ok(Self {
            id: row.id,
            kind,
            realm_id: row.realm_id.into(),
            user_id: row.user_id,
            email: row.email,
            token_id: row.token_id,
            base_url: row.base_url,
            user_agent: row.user_agent,
            requested_at: row.requested_at,
            expires_at: row.expires_at,
            attempt_count: u32::try_from(row.attempt_count).unwrap_or_default(),
            leased_until: row.leased_until,
            actions,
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
        let metadata = if mail.actions.is_empty() {
            None
        } else {
            Some(serde_json::json!({ "actions": mail.actions }))
        };

        self.db
            .execute_raw(Statement::from_sql_and_values(
                DatabaseBackend::Postgres,
                INSERT_SQL,
                [
                    mail.id.into(),
                    Uuid::from(mail.realm_id).into(),
                    mail.user_id.into(),
                    mail.email.clone().into(),
                    mail.kind.email_type().into(),
                    mail.token_id.into(),
                    mail.base_url.clone().into(),
                    mail.user_agent.clone().into(),
                    mail.requested_at.into(),
                    mail.expires_at.into(),
                    attempt_count.into(),
                    mail.requested_at.into(),
                    metadata.into(),
                ],
            ))
            .await
            .map_err(internal("enqueue a login mail"))?;

        self.wake.notify_one();

        Ok(())
    }

    async fn enqueue_action_email(
        &self,
        token: &ActionToken,
        mail: &QueuedLoginMail,
    ) -> Result<(), CoreError> {
        let actions = serde_json::to_value(&token.actions).map_err(|e| {
            error!("Failed to serialize action_tokens.actions: {e}");
            CoreError::InternalServerError
        })?;
        let remaining_actions = serde_json::to_value(&token.remaining_actions).map_err(|e| {
            error!("Failed to serialize action_tokens.remaining_actions: {e}");
            CoreError::InternalServerError
        })?;
        let webauthn_challenge = token
            .webauthn_challenge
            .as_ref()
            .map(serde_json::to_value)
            .transpose()
            .map_err(|e| {
                error!("Failed to serialize action_tokens.webauthn_challenge: {e}");
                CoreError::InternalServerError
            })?;
        let attempt_count =
            i32::try_from(mail.attempt_count).map_err(|_| CoreError::InternalServerError)?;
        let metadata = if mail.actions.is_empty() {
            None
        } else {
            Some(serde_json::json!({ "actions": mail.actions }))
        };

        let txn = self
            .db
            .begin()
            .await
            .map_err(internal("begin execute-actions mail transaction"))?;

        ActionTokenEntity::delete_many()
            .filter(ActionTokenColumn::UserId.eq(token.user_id))
            .exec(&txn)
            .await
            .map_err(internal("delete prior action tokens for user"))?;

        let active_model = ActionTokenActiveModel {
            id: Set(token.id),
            user_id: Set(token.user_id),
            realm_id: Set(token.realm_id),
            email: Set(token.email.clone()),
            token_id: Set(token.token_id),
            token_hash: Set(token.token_hash.clone()),
            actions: Set(actions),
            remaining_actions: Set(remaining_actions),
            client_id: Set(token.client_id),
            redirect_uri: Set(token.redirect_uri.clone()),
            execution_token_hash: Set(token.execution_token_hash.clone()),
            webauthn_challenge: Set(webauthn_challenge),
            webauthn_challenge_issued_at: Set(token
                .webauthn_challenge_issued_at
                .map(|dt| dt.fixed_offset())),
            created_at: Set(token.created_at.fixed_offset()),
            expires_at: Set(token.expires_at.fixed_offset()),
            consumed_at: Set(token.consumed_at.map(|dt| dt.fixed_offset())),
            completed_at: Set(token.completed_at.map(|dt| dt.fixed_offset())),
        };

        active_model
            .insert(&txn)
            .await
            .map_err(internal("insert replacement action token"))?;

        txn.execute_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            INSERT_SQL,
            [
                mail.id.into(),
                Uuid::from(mail.realm_id).into(),
                mail.user_id.into(),
                mail.email.clone().into(),
                mail.kind.email_type().into(),
                mail.token_id.into(),
                mail.base_url.clone().into(),
                mail.user_agent.clone().into(),
                mail.requested_at.into(),
                mail.expires_at.into(),
                attempt_count.into(),
                mail.requested_at.into(),
                metadata.into(),
            ],
        ))
        .await
        .map_err(internal("enqueue execute-actions mail"))?;

        txn.commit()
            .await
            .map_err(internal("commit execute-actions mail transaction"))?;

        self.wake.notify_one();

        Ok(())
    }

    async fn claim_next(
        &self,
        lease: Duration,
        busy_realms: &[RealmId],
    ) -> Result<Option<QueuedLoginMail>, CoreError> {
        let now = Utc::now();
        let kinds = LoginMailKind::ALL.map(LoginMailKind::email_type).join(",");
        let busy_realms = busy_realms
            .iter()
            .map(|realm_id| Uuid::from(*realm_id).to_string())
            .collect::<Vec<_>>()
            .join(",");

        OutboxRow::find_by_statement(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            CLAIM_NEXT_SQL,
            [
                (now + lease).into(),
                now.into(),
                kinds.into(),
                busy_realms.into(),
            ],
        ))
        .one(&self.db)
        .await
        .map_err(internal("claim the next login mail that is due"))?
        .map(QueuedLoginMail::try_from)
        .transpose()
    }

    async fn issue_token(
        &self,
        mail: &QueuedLoginMail,
        token_id: Uuid,
        token_hash: &str,
    ) -> Result<bool, CoreError> {
        let sql = match mail.kind {
            LoginMailKind::MagicLink => ISSUE_MAGIC_LINK_SQL,
            LoginMailKind::PasswordReset => ISSUE_RESET_TOKEN_SQL,
            LoginMailKind::RequiredActions => ISSUE_ACTION_TOKEN_SQL,
        };

        let issued = self
            .db
            .execute_raw(Statement::from_sql_and_values(
                DatabaseBackend::Postgres,
                sql,
                [
                    token_id.into(),
                    mail.id.into(),
                    mail.token_id.into(),
                    mail.leased_until.into(),
                    token_hash.into(),
                    mail.user_id.into(),
                    Uuid::from(mail.realm_id).into(),
                ],
            ))
            .await
            .map_err(internal("issue the token of a login mail"))?;

        Ok(issued.rows_affected() > 0)
    }

    async fn complete(&self, mail: &QueuedLoginMail) -> Result<(), CoreError> {
        self.db
            .execute_raw(Statement::from_sql_and_values(
                DatabaseBackend::Postgres,
                COMPLETE_SQL,
                [mail.id.into(), mail.leased_until.into()],
            ))
            .await
            .map_err(internal("complete a login mail"))?;

        Ok(())
    }

    async fn discard(&self, mail: &QueuedLoginMail) -> Result<(), CoreError> {
        let sql = match mail.kind {
            LoginMailKind::MagicLink => DISCARD_MAGIC_LINK_SQL,
            LoginMailKind::PasswordReset => DISCARD_RESET_TOKEN_SQL,
            LoginMailKind::RequiredActions => DISCARD_ACTION_TOKEN_SQL,
        };

        self.db
            .execute_raw(Statement::from_sql_and_values(
                DatabaseBackend::Postgres,
                sql,
                [
                    mail.id.into(),
                    mail.leased_until.into(),
                    mail.user_id.into(),
                    Uuid::from(mail.realm_id).into(),
                    pending_token_hash_pattern().into(),
                ],
            ))
            .await
            .map_err(internal("discard a login mail and its pending token"))?;

        Ok(())
    }

    async fn retry_at(
        &self,
        mail: &QueuedLoginMail,
        next_attempt_at: DateTime<Utc>,
    ) -> Result<(), CoreError> {
        self.db
            .execute_raw(Statement::from_sql_and_values(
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

pub async fn login_mail_worker_task<O, RR, UR, H, ES, SC, SE, ETR, TR>(
    delivery: LoginMailDelivery<O, RR, UR, H, ES, SC, SE, ETR, TR>,
    wake: Arc<Notify>,
) where
    O: LoginMailOutbox + 'static,
    RR: RealmRepository + 'static,
    UR: UserRepository + 'static,
    H: HasherRepository + 'static,
    ES: EmailPort + 'static,
    SC: SmtpConfigRepository + 'static,
    SE: SecurityEventRepository + 'static,
    ETR: EmailTemplateRepository + 'static,
    TR: TemplateRenderer + 'static,
{
    let delivery = Arc::new(delivery);
    let mut ticker = interval_at(Instant::now() + POLL_PERIOD, POLL_PERIOD);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut in_flight = FuturesUnordered::new();
    let mut in_flight_by_realm: BTreeMap<RealmId, usize> = BTreeMap::new();

    loop {
        while in_flight.len() < MAX_IN_FLIGHT {
            let busy_realms: Vec<RealmId> = in_flight_by_realm
                .iter()
                .filter(|(_, count)| **count >= MAX_IN_FLIGHT_PER_REALM)
                .map(|(realm_id, _)| *realm_id)
                .collect();
            let Some(queued) = delivery.claim_next(&busy_realms).await else {
                break;
            };

            let (mail_id, realm_id) = (queued.id, queued.realm_id);
            *in_flight_by_realm.entry(realm_id).or_default() += 1;
            let delivery = Arc::clone(&delivery);
            let attempt = tokio::spawn(async move { delivery.process(&queued).await });
            in_flight.push(async move { (mail_id, realm_id, attempt.await) });
        }

        tokio::select! {
            Some((mail_id, realm_id, joined)) = in_flight.next(), if !in_flight.is_empty() => {
                if let Some(count) = in_flight_by_realm.get_mut(&realm_id) {
                    *count = count.saturating_sub(1);
                    if *count == 0 {
                        in_flight_by_realm.remove(&realm_id);
                    }
                }
                if let Err(e) = joined {
                    error!(
                        mail_id = %mail_id,
                        error = %e,
                        "A login mail attempt stopped before it settled, its lease will release the mail"
                    );
                }
            }
            _ = wake.notified() => {}
            _ = ticker.tick() => {}
        }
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
        trident::login_mail::{LoginMailer, test_support::NoopTemplateRenderer},
        user::ports::MockUserRepository,
    };

    #[derive(Default)]
    struct FakeOutbox {
        pending: Mutex<Vec<QueuedLoginMail>>,
        completed: Mutex<Vec<Uuid>>,
        postponed: Mutex<Vec<Uuid>>,
        in_flight: Mutex<BTreeMap<RealmId, usize>>,
        peak: AtomicUsize,
        peak_in_a_realm: AtomicUsize,
        claims: AtomicUsize,
        stuck_claim: Mutex<Option<usize>>,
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

        fn peak_in_a_realm(&self) -> usize {
            self.peak_in_a_realm.load(Ordering::SeqCst)
        }

        fn stick_claim(&self, number: usize) {
            if let Ok(mut guard) = self.stuck_claim.lock() {
                *guard = Some(number);
            }
        }

        fn take(&self, busy_realms: &[RealmId]) -> Option<QueuedLoginMail> {
            let mut pending = self.pending.lock().ok()?;
            let position = pending
                .iter()
                .position(|mail| !busy_realms.contains(&mail.realm_id))?;
            let claimed = pending.remove(position);

            let mut in_flight = self.in_flight.lock().ok()?;
            let in_realm = in_flight.entry(claimed.realm_id).or_default();
            *in_realm += 1;
            self.peak_in_a_realm.fetch_max(*in_realm, Ordering::SeqCst);
            self.peak
                .fetch_max(in_flight.values().sum(), Ordering::SeqCst);

            Some(claimed)
        }

        fn settle(&self, mail: &QueuedLoginMail, settled: &Mutex<Vec<Uuid>>) {
            if let Ok(mut in_flight) = self.in_flight.lock()
                && let Some(in_realm) = in_flight.get_mut(&mail.realm_id)
            {
                *in_realm = in_realm.saturating_sub(1);
            }
            if let Ok(mut guard) = settled.lock() {
                guard.push(mail.id);
            }
        }
    }

    impl LoginMailOutbox for FakeOutbox {
        async fn enqueue(&self, mail: &QueuedLoginMail) -> Result<(), CoreError> {
            self.push(mail.clone());
            Ok(())
        }

        async fn enqueue_action_email(
            &self,
            _token: &ActionToken,
            mail: &QueuedLoginMail,
        ) -> Result<(), CoreError> {
            self.push(mail.clone());
            Ok(())
        }

        async fn claim_next(
            &self,
            _lease: Duration,
            busy_realms: &[RealmId],
        ) -> Result<Option<QueuedLoginMail>, CoreError> {
            let number = self.claims.fetch_add(1, Ordering::SeqCst) + 1;
            let stuck = self.stuck_claim.lock().map(|g| *g).unwrap_or_default();
            if stuck == Some(number) {
                tokio::time::sleep(StdDuration::from_secs(20)).await;
            }

            Ok(self.take(busy_realms))
        }

        async fn issue_token(
            &self,
            _mail: &QueuedLoginMail,
            _token_id: Uuid,
            _token_hash: &str,
        ) -> Result<bool, CoreError> {
            Ok(true)
        }

        async fn complete(&self, mail: &QueuedLoginMail) -> Result<(), CoreError> {
            self.settle(mail, &self.completed);
            Ok(())
        }

        async fn discard(&self, mail: &QueuedLoginMail) -> Result<(), CoreError> {
            self.settle(mail, &self.completed);
            Ok(())
        }

        async fn retry_at(
            &self,
            mail: &QueuedLoginMail,
            _next_attempt_at: DateTime<Utc>,
        ) -> Result<(), CoreError> {
            self.settle(mail, &self.postponed);
            Ok(())
        }
    }

    type FakeDelivery = LoginMailDelivery<
        FakeOutbox,
        MockRealmRepository,
        MockUserRepository,
        MockHasherRepository,
        MockEmailPort,
        MockSmtpConfigRepository,
        MockSecurityEventRepository,
        MockEmailTemplateRepository,
        NoopTemplateRenderer,
    >;

    #[derive(Clone, Copy)]
    enum Attempt {
        Lasts(StdDuration),
        Panics,
    }

    fn fake_delivery(
        outbox: &Arc<FakeOutbox>,
        attempt: impl Fn(usize, RealmId) -> Attempt + Send + Sync + 'static,
    ) -> FakeDelivery {
        let mut realms = MockRealmRepository::new();
        let calls = AtomicUsize::new(0);
        realms.expect_get_by_id().returning(move |realm_id| {
            let attempt = attempt(calls.fetch_add(1, Ordering::SeqCst), realm_id);
            Box::pin(async move {
                match attempt {
                    Attempt::Lasts(duration) => tokio::time::sleep(duration).await,
                    Attempt::Panics => panic!("the attempt panics"),
                }
                Ok(None)
            })
        });

        LoginMailDelivery::new(
            Arc::clone(outbox),
            Arc::new(realms),
            Arc::new(MockUserRepository::new()),
            Arc::new(MockHasherRepository::new()),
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
        pending_mail_in(Uuid::new_v4().into())
    }

    fn pending_mail_in(realm_id: RealmId) -> QueuedLoginMail {
        QueuedLoginMail::new(
            LoginMailKind::MagicLink,
            realm_id,
            Uuid::new_v4(),
            "user@example.com".to_string(),
            Uuid::new_v4(),
            "https://auth.example".to_string(),
            None,
            Utc::now(),
            Utc::now() + Duration::minutes(15),
        )
    }

    fn start_worker(outbox: &Arc<FakeOutbox>) -> (Arc<Notify>, tokio::task::JoinHandle<()>) {
        start_worker_with(outbox, |_, _| Attempt::Lasts(StdDuration::ZERO))
    }

    fn start_worker_lasting(
        outbox: &Arc<FakeOutbox>,
        durations: Vec<StdDuration>,
    ) -> (Arc<Notify>, tokio::task::JoinHandle<()>) {
        start_worker_with(outbox, move |call, _| {
            Attempt::Lasts(durations.get(call).copied().unwrap_or_default())
        })
    }

    fn start_worker_with(
        outbox: &Arc<FakeOutbox>,
        attempt: impl Fn(usize, RealmId) -> Attempt + Send + Sync + 'static,
    ) -> (Arc<Notify>, tokio::task::JoinHandle<()>) {
        let wake = Arc::new(Notify::new());
        let task = tokio::spawn(login_mail_worker_task(
            fake_delivery(outbox, attempt),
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
    async fn every_due_mail_is_claimed_before_the_next_tick() {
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
        let mut durations = vec![StdDuration::from_secs(30)];
        durations.extend(std::iter::repeat_n(StdDuration::from_secs(1), 6));

        let (_wake, task) = start_worker_lasting(&outbox, durations);
        tokio::time::sleep(StdDuration::from_secs(4)).await;

        assert_eq!(outbox.completed().len(), 6);
        assert!(outbox.peak() <= MAX_IN_FLIGHT);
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

        let (_wake, task) = start_worker_lasting(&outbox, vec![StdDuration::from_secs(1000)]);
        tokio::time::sleep(StdDuration::from_secs(89)).await;
        assert!(outbox.postponed().is_empty());

        tokio::time::sleep(StdDuration::from_secs(2)).await;
        assert_eq!(outbox.postponed(), vec![mail.id]);
        assert!(outbox.completed().is_empty());
        task.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn a_panicking_attempt_does_not_stop_the_worker() {
        let outbox = Arc::new(FakeOutbox::default());
        outbox.push(pending_mail());
        let (wake, task) = start_worker_with(&outbox, |call, _| match call {
            0 => Attempt::Panics,
            _ => Attempt::Lasts(StdDuration::ZERO),
        });
        tokio::time::sleep(StdDuration::from_millis(10)).await;
        let mail = pending_mail();
        outbox.push(mail.clone());

        wake.notify_one();
        tokio::time::sleep(StdDuration::from_millis(10)).await;

        assert!(!task.is_finished());
        assert_eq!(outbox.completed(), vec![mail.id]);
        task.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn a_realm_with_slow_attempts_leaves_slots_to_the_other_realms() {
        let outbox = Arc::new(FakeOutbox::default());
        let slow: RealmId = Uuid::new_v4().into();
        for _ in 0..MAX_IN_FLIGHT {
            outbox.push(pending_mail_in(slow));
        }
        let mail = pending_mail();
        outbox.push(mail.clone());

        let (_wake, task) = start_worker_with(&outbox, move |_, realm_id| {
            Attempt::Lasts(if realm_id == slow {
                StdDuration::from_secs(30)
            } else {
                StdDuration::ZERO
            })
        });
        tokio::time::sleep(StdDuration::from_secs(1)).await;

        assert_eq!(outbox.completed(), vec![mail.id]);
        assert_eq!(outbox.peak_in_a_realm(), MAX_IN_FLIGHT_PER_REALM);

        tokio::time::sleep(StdDuration::from_secs(60)).await;
        assert_eq!(outbox.completed().len(), MAX_IN_FLIGHT + 1);
        assert_eq!(outbox.peak_in_a_realm(), MAX_IN_FLIGHT_PER_REALM);
        task.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn a_running_attempt_settles_while_a_claim_is_stuck() {
        let outbox = Arc::new(FakeOutbox::default());
        outbox.stick_claim(2);
        let mail = pending_mail();
        outbox.push(mail.clone());

        let (_wake, task) = start_worker_lasting(&outbox, vec![StdDuration::from_secs(1)]);
        tokio::time::sleep(StdDuration::from_secs(2)).await;

        assert_eq!(outbox.completed(), vec![mail.id]);
        task.abort();
    }

    fn row(kind: &str) -> OutboxRow {
        OutboxRow {
            id: Uuid::new_v4(),
            realm_id: Uuid::new_v4(),
            user_id: Uuid::new_v4(),
            email: "user@example.com".to_string(),
            kind: kind.to_string(),
            token_id: Uuid::new_v4(),
            base_url: "https://auth.example".to_string(),
            user_agent: None,
            requested_at: Utc::now(),
            expires_at: Utc::now(),
            attempt_count: 2,
            leased_until: None,
            metadata: None,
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
            .execute(sqlx::query(sqlx::AssertSqlSafe(format!(
                r#"CREATE SCHEMA "{}""#,
                schema
            ))))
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

    async fn insert_realm(pool: &sqlx::PgPool) -> Uuid {
        let realm_id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO realms (id, name, created_at, updated_at) VALUES ($1, $2, NOW(), NOW())",
        )
        .bind(realm_id)
        .bind(format!("realm-{}", realm_id.simple()))
        .execute(pool)
        .await
        .expect("insert realm");
        realm_id
    }

    fn micros(at: DateTime<Utc>) -> DateTime<Utc> {
        DateTime::from_timestamp_micros(at.timestamp_micros()).expect("representable")
    }

    fn stored_mail(fixture: &Fixture, requested_at: DateTime<Utc>) -> QueuedLoginMail {
        stored_mail_of(
            fixture,
            LoginMailKind::PasswordReset,
            Uuid::new_v4(),
            requested_at,
        )
    }

    fn stored_mail_of(
        fixture: &Fixture,
        kind: LoginMailKind,
        token_id: Uuid,
        requested_at: DateTime<Utc>,
    ) -> QueuedLoginMail {
        QueuedLoginMail::new(
            kind,
            fixture.realm_id.into(),
            fixture.user_id,
            "user@example.com".to_string(),
            token_id,
            "https://auth.example".to_string(),
            Some("Mozilla/5.0 (test)".to_string()),
            micros(requested_at),
            micros(requested_at + Duration::minutes(30)),
        )
    }

    const LEASE: Duration = Duration::seconds(120);

    async fn claim(outbox: &PostgresLoginMailOutbox) -> Option<QueuedLoginMail> {
        outbox.claim_next(LEASE, &[]).await.expect("claim")
    }

    async fn another_instance(fixture: &Fixture) -> PostgresLoginMailOutbox {
        PostgresLoginMailOutbox::new(
            SeaOrmDatabase::connect(&fixture.schema_url)
                .await
                .expect("new connection"),
            Arc::new(Notify::new()),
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

    async fn store_token(fixture: &Fixture, kind: LoginMailKind, user_id: Uuid) -> Uuid {
        let token_id = Uuid::new_v4();
        let sql = match kind {
            LoginMailKind::MagicLink => {
                "INSERT INTO magic_links (id, user_id, realm_id, token_id, token, expires_at) \
                 VALUES ($1, $2, $3, $4, $5, NOW() + INTERVAL '15 minutes')"
            }
            LoginMailKind::PasswordReset => {
                "INSERT INTO password_reset_tokens (id, user_id, realm_id, token_id, token_hash, expires_at) \
                 VALUES ($1, $2, $3, $4, $5, NOW() + INTERVAL '15 minutes')"
            }
            LoginMailKind::RequiredActions => {
                "INSERT INTO action_tokens (id, user_id, realm_id, email, token_id, token_hash, actions, remaining_actions, expires_at) \
                 VALUES ($1, $2, $3, 'user@example.com', $4, $5, '[\"update_password\"]'::jsonb, '[\"update_password\"]'::jsonb, NOW() + INTERVAL '15 minutes')"
            }
        };
        sqlx::query(sql)
            .bind(Uuid::new_v4())
            .bind(user_id)
            .bind(fixture.realm_id)
            .bind(token_id)
            .bind(format!("pending:{token_id}"))
            .execute(&fixture.pool)
            .await
            .expect("store token");
        token_id
    }

    async fn stored_tokens(fixture: &Fixture, kind: LoginMailKind) -> Vec<(Uuid, String)> {
        let sql = match kind {
            LoginMailKind::MagicLink => "SELECT token_id, token::text FROM magic_links",
            LoginMailKind::PasswordReset => {
                "SELECT token_id, token_hash FROM password_reset_tokens"
            }
            LoginMailKind::RequiredActions => "SELECT token_id, token_hash FROM action_tokens",
        };
        sqlx::query_as(sql)
            .fetch_all(&fixture.pool)
            .await
            .expect("read tokens")
    }

    async fn queued_token_id(fixture: &Fixture, mail_id: Uuid) -> Uuid {
        sqlx::query_scalar("SELECT token_id FROM login_mail_outbox WHERE id = $1")
            .bind(mail_id)
            .fetch_one(&fixture.pool)
            .await
            .expect("read the queued token id")
    }

    const KINDS: [LoginMailKind; 3] = [
        LoginMailKind::MagicLink,
        LoginMailKind::PasswordReset,
        LoginMailKind::RequiredActions,
    ];

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn an_enqueued_mail_is_claimed_once_with_every_field() {
        let fixture = setup().await;
        let mail = stored_mail(&fixture, Utc::now() - Duration::seconds(5));
        fixture.outbox.enqueue(&mail).await.expect("enqueue");

        let claimed = claim(&fixture.outbox).await;
        let again = claim(&fixture.outbox).await;

        let leased_until = claimed.as_ref().and_then(|claimed| claimed.leased_until);
        assert!(leased_until.is_some());
        assert_eq!(
            claimed,
            Some(QueuedLoginMail {
                attempt_count: 1,
                leased_until,
                ..mail
            })
        );
        assert_eq!(again, None);
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_mail_whose_lease_ran_out_is_claimed_by_another_instance() {
        let fixture = setup().await;
        let mail = stored_mail(&fixture, Utc::now() - Duration::seconds(5));
        fixture.outbox.enqueue(&mail).await.expect("enqueue");
        claim(&fixture.outbox).await;
        expire_lease(&fixture.pool, mail.id).await;

        let claimed = claim(&another_instance(&fixture).await).await;

        assert_eq!(
            claimed.map(|claimed| (claimed.id, claimed.attempt_count)),
            Some((mail.id, 2))
        );
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn retry_at_hides_the_mail_until_that_time() {
        let fixture = setup().await;
        let mail = stored_mail(&fixture, Utc::now() - Duration::seconds(5));
        fixture.outbox.enqueue(&mail).await.expect("enqueue");
        let claimed = claim(&fixture.outbox).await.expect("claimed");

        fixture
            .outbox
            .retry_at(&claimed, Utc::now() + Duration::hours(1))
            .await
            .expect("retry later");
        let hidden = claim(&fixture.outbox).await;
        fixture
            .outbox
            .retry_at(&mail, Utc::now() - Duration::seconds(1))
            .await
            .expect("retry now");
        let due = claim(&fixture.outbox).await;

        assert_eq!(hidden, None);
        assert_eq!(due.map(|due| due.attempt_count), Some(2));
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
    async fn mails_are_claimed_one_at_a_time_oldest_first() {
        let fixture = setup().await;
        let now = Utc::now();
        let latest = stored_mail(&fixture, now - Duration::seconds(10));
        let earliest = stored_mail(&fixture, now - Duration::seconds(30));
        let middle = stored_mail(&fixture, now - Duration::seconds(20));
        for mail in [&latest, &earliest, &middle] {
            fixture.outbox.enqueue(mail).await.expect("enqueue");
        }

        let mut claimed = Vec::new();
        while let Some(mail) = claim(&fixture.outbox).await {
            claimed.push(mail.id);
        }

        assert_eq!(claimed, vec![earliest.id, middle.id, latest.id]);
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_claim_skips_the_mails_of_a_busy_realm() {
        let fixture = setup().await;
        let other_realm = insert_realm(&fixture.pool).await;
        let other_user = insert_user(&fixture.pool, other_realm).await;
        let now = Utc::now();
        let busy = stored_mail(&fixture, now - Duration::seconds(30));
        let mut free = stored_mail(&fixture, now - Duration::seconds(10));
        free.realm_id = other_realm.into();
        free.user_id = other_user;
        for mail in [&busy, &free] {
            fixture.outbox.enqueue(mail).await.expect("enqueue");
        }
        let busy_realms = [RealmId::from(fixture.realm_id), Uuid::new_v4().into()];

        let first = fixture
            .outbox
            .claim_next(LEASE, &busy_realms)
            .await
            .expect("claim");
        let second = fixture
            .outbox
            .claim_next(LEASE, &busy_realms)
            .await
            .expect("claim");
        let third = claim(&fixture.outbox).await;

        assert_eq!(first.map(|mail| mail.id), Some(free.id));
        assert_eq!(second, None);
        assert_eq!(third.map(|mail| mail.id), Some(busy.id));
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_mail_that_is_not_due_yet_is_not_claimed() {
        let fixture = setup().await;
        let mail = stored_mail(&fixture, Utc::now() + Duration::hours(1));
        fixture.outbox.enqueue(&mail).await.expect("enqueue");

        assert_eq!(claim(&fixture.outbox).await, None);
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
                "email",
                "expires_at",
                "id",
                "kind",
                "leased_until",
                "metadata",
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

        let claimed = claim(&fixture.outbox).await;
        let again = claim(&fixture.outbox).await;

        assert_eq!(claimed.map(|mail| mail.id), Some(known.id));
        assert_eq!(again, None);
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
        let first = claim(&fixture.outbox).await.expect("first claim");
        expire_lease(&fixture.pool, mail.id).await;
        let other = another_instance(&fixture).await;
        let second = claim(&other).await.expect("second claim");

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

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn issuing_a_token_moves_it_to_a_new_id_with_its_hash() {
        for kind in KINDS {
            let fixture = setup().await;
            let requested = store_token(&fixture, kind, fixture.user_id).await;
            let mail = stored_mail_of(&fixture, kind, requested, Utc::now() - Duration::seconds(5));
            fixture.outbox.enqueue(&mail).await.expect("enqueue");
            let claimed = claim(&fixture.outbox).await.expect("claimed");
            let issued_id = Uuid::new_v4();

            let issued = fixture
                .outbox
                .issue_token(&claimed, issued_id, "fresh-hash")
                .await
                .expect("issue");

            assert!(issued);
            assert_eq!(
                stored_tokens(&fixture, kind).await,
                vec![(issued_id, "fresh-hash".to_string())]
            );
            assert_eq!(queued_token_id(&fixture, mail.id).await, issued_id);
        }
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_second_issue_leaves_the_first_id_unknown_and_the_second_usable() {
        for kind in KINDS {
            let fixture = setup().await;
            let requested = store_token(&fixture, kind, fixture.user_id).await;
            let mail = stored_mail_of(&fixture, kind, requested, Utc::now() - Duration::seconds(5));
            fixture.outbox.enqueue(&mail).await.expect("enqueue");
            let first = claim(&fixture.outbox).await.expect("first claim");
            let (first_id, second_id) = (Uuid::new_v4(), Uuid::new_v4());
            fixture
                .outbox
                .issue_token(&first, first_id, "first-hash")
                .await
                .expect("first issue");
            expire_lease(&fixture.pool, mail.id).await;
            let second = claim(&fixture.outbox).await.expect("second claim");

            let issued = fixture
                .outbox
                .issue_token(&second, second_id, "second-hash")
                .await
                .expect("second issue");

            assert!(issued);
            assert_eq!(second.token_id, first_id);
            assert_eq!(
                stored_tokens(&fixture, kind).await,
                vec![(second_id, "second-hash".to_string())]
            );
        }
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_claim_that_was_taken_over_issues_no_token() {
        for kind in KINDS {
            let fixture = setup().await;
            let requested = store_token(&fixture, kind, fixture.user_id).await;
            let mail = stored_mail_of(&fixture, kind, requested, Utc::now() - Duration::seconds(5));
            fixture.outbox.enqueue(&mail).await.expect("enqueue");
            let stale = claim(&fixture.outbox).await.expect("first claim");
            expire_lease(&fixture.pool, mail.id).await;
            claim(&another_instance(&fixture).await)
                .await
                .expect("second claim");

            let issued = fixture
                .outbox
                .issue_token(&stale, Uuid::new_v4(), "stale-hash")
                .await
                .expect("issue");

            assert!(!issued);
            assert_eq!(
                stored_tokens(&fixture, kind).await,
                vec![(requested, format!("pending:{requested}"))]
            );
            assert_eq!(queued_token_id(&fixture, mail.id).await, requested);
        }
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_token_of_another_user_is_not_issued() {
        for kind in KINDS {
            let fixture = setup().await;
            let other_user = insert_user(&fixture.pool, fixture.realm_id).await;
            let foreign = store_token(&fixture, kind, other_user).await;
            let mail = stored_mail_of(&fixture, kind, foreign, Utc::now() - Duration::seconds(5));
            fixture.outbox.enqueue(&mail).await.expect("enqueue");
            let claimed = claim(&fixture.outbox).await.expect("claimed");

            let issued = fixture
                .outbox
                .issue_token(&claimed, Uuid::new_v4(), "fresh-hash")
                .await
                .expect("issue");

            assert!(!issued);
            assert_eq!(
                stored_tokens(&fixture, kind).await,
                vec![(foreign, format!("pending:{foreign}"))]
            );
        }
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn discarding_a_mail_deletes_it_with_its_pending_token() {
        for kind in KINDS {
            let fixture = setup().await;
            let requested = store_token(&fixture, kind, fixture.user_id).await;
            let kept = store_token(&fixture, kind, fixture.user_id).await;
            let mail = stored_mail_of(&fixture, kind, requested, Utc::now() - Duration::seconds(5));
            fixture.outbox.enqueue(&mail).await.expect("enqueue");
            let claimed = claim(&fixture.outbox).await.expect("claimed");

            fixture.outbox.discard(&claimed).await.expect("discard");

            assert_eq!(count(&fixture.pool).await, 0);
            assert_eq!(
                stored_tokens(&fixture, kind).await,
                vec![(kept, format!("pending:{kept}"))]
            );
        }
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn discarding_a_mail_keeps_a_token_that_was_already_issued() {
        for kind in KINDS {
            let fixture = setup().await;
            let requested = store_token(&fixture, kind, fixture.user_id).await;
            let mail = stored_mail_of(&fixture, kind, requested, Utc::now() - Duration::seconds(5));
            fixture.outbox.enqueue(&mail).await.expect("enqueue");
            let claimed = claim(&fixture.outbox).await.expect("claimed");
            let issued_id = Uuid::new_v4();
            fixture
                .outbox
                .issue_token(&claimed, issued_id, "issued-hash")
                .await
                .expect("issue");

            fixture.outbox.discard(&claimed).await.expect("discard");

            assert_eq!(count(&fixture.pool).await, 0);
            assert_eq!(
                stored_tokens(&fixture, kind).await,
                vec![(issued_id, "issued-hash".to_string())]
            );
        }
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_claim_that_was_taken_over_discards_nothing() {
        for kind in KINDS {
            let fixture = setup().await;
            let requested = store_token(&fixture, kind, fixture.user_id).await;
            let mail = stored_mail_of(&fixture, kind, requested, Utc::now() - Duration::seconds(5));
            fixture.outbox.enqueue(&mail).await.expect("enqueue");
            let stale = claim(&fixture.outbox).await.expect("first claim");
            expire_lease(&fixture.pool, mail.id).await;
            claim(&another_instance(&fixture).await)
                .await
                .expect("second claim");

            fixture.outbox.discard(&stale).await.expect("discard");

            assert_eq!(count(&fixture.pool).await, 1);
            assert_eq!(
                stored_tokens(&fixture, kind).await,
                vec![(requested, format!("pending:{requested}"))]
            );
        }
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn required_actions_mail_round_trips_actions_metadata_through_outbox() {
        use crate::domain::user::entities::RequiredAction;

        let fixture = setup().await;
        let requested =
            store_token(&fixture, LoginMailKind::RequiredActions, fixture.user_id).await;
        let mail = stored_mail_of(
            &fixture,
            LoginMailKind::RequiredActions,
            requested,
            Utc::now() - Duration::seconds(5),
        )
        .with_actions(vec![
            RequiredAction::UpdatePassword,
            RequiredAction::ConfigureOtp,
        ]);

        fixture.outbox.enqueue(&mail).await.expect("enqueue");
        let claimed = claim(&fixture.outbox).await.expect("claimed");

        assert_eq!(claimed.kind, LoginMailKind::RequiredActions);
        assert_eq!(
            claimed.actions,
            vec![RequiredAction::UpdatePassword, RequiredAction::ConfigureOtp]
        );
    }
}
