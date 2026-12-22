use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::json;
use tracing::warn;
use uuid::Uuid;

use crate::domain::{
    common::entities::app_errors::CoreError,
    realm::entities::RealmId,
    seawatch::{
        entities::{EventStatus, SecurityEvent, SecurityEventType},
        ports::SecurityEventRepository,
    },
    user::{
        entities::{FailedLoginOutcome, LockoutPolicy},
        ports::UserRepository,
    },
    webhook::{
        entities::{webhook_payload::WebhookPayload, webhook_trigger::WebhookTrigger},
        ports::WebhookRepository,
    },
};

#[derive(Debug, Clone, Serialize)]
pub struct UserLockedWebhookPayload {
    pub user_id: Uuid,
    pub permanent: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub locked_until: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_seconds: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permanently_locked_at: Option<DateTime<Utc>>,
    pub consecutive_lockouts: i32,
}

#[derive(Debug, Clone, Serialize)]
pub struct UserUnlockedWebhookPayload {
    pub user_id: Uuid,
    pub username: String,
    pub was_permanently_locked: bool,
    pub was_temporarily_locked: bool,
    pub previous_consecutive_lockouts: i32,
}

/// Atomically records a failed authentication attempt against `user_id` and,
/// when that failure transitions the account into a temporary or permanent
/// lock, records the corresponding SeaWatch audit event and dispatches the
/// `user.locked` webhook.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn record_failed_login_and_notify<U, SE, W>(
    user_repository: &U,
    security_event_repository: &SE,
    webhook_repository: &W,
    realm_id: RealmId,
    user_id: Uuid,
    now: DateTime<Utc>,
    policy: LockoutPolicy,
) -> Result<FailedLoginOutcome, CoreError>
where
    U: UserRepository,
    SE: SecurityEventRepository,
    W: WebhookRepository,
{
    let outcome = user_repository
        .increment_failed_login_attempts(user_id, now, policy)
        .await?;

    match &outcome {
        FailedLoginOutcome::TemporaryLockStarted {
            locked_until,
            duration_seconds,
            consecutive_lockouts,
        } => {
            let event = SecurityEvent::without_actor(
                realm_id,
                SecurityEventType::AccountLockStarted,
                EventStatus::Success,
            )
            .with_target("user".to_string(), user_id, None)
            .with_details(json!({
                "locked_until": locked_until.to_rfc3339(),
                "duration_seconds": duration_seconds,
                "consecutive_lockouts": consecutive_lockouts,
            }));

            if let Err(e) = security_event_repository.store_event(event).await {
                warn!(
                    user_id = %user_id,
                    error = ?e,
                    "Failed to record account_lock_started security event"
                );
            }

            let payload = WebhookPayload::new(
                WebhookTrigger::UserLocked,
                user_id,
                Some(UserLockedWebhookPayload {
                    user_id,
                    permanent: false,
                    locked_until: Some(*locked_until),
                    duration_seconds: Some(*duration_seconds),
                    permanently_locked_at: None,
                    consecutive_lockouts: *consecutive_lockouts,
                }),
            );

            if let Err(e) = webhook_repository.notify(realm_id, payload).await {
                warn!(
                    user_id = %user_id,
                    error = ?e,
                    "Failed to emit user.locked webhook"
                );
            }
        }
        FailedLoginOutcome::PermanentLockTriggered {
            permanently_locked_at,
            consecutive_lockouts,
        } => {
            let event = SecurityEvent::without_actor(
                realm_id,
                SecurityEventType::AccountLockPermanent,
                EventStatus::Success,
            )
            .with_target("user".to_string(), user_id, None)
            .with_details(json!({
                "permanently_locked_at": permanently_locked_at.to_rfc3339(),
                "consecutive_lockouts": consecutive_lockouts,
            }));

            if let Err(e) = security_event_repository.store_event(event).await {
                warn!(
                    user_id = %user_id,
                    error = ?e,
                    "Failed to record account_lock_permanent security event"
                );
            }

            let payload = WebhookPayload::new(
                WebhookTrigger::UserLocked,
                user_id,
                Some(UserLockedWebhookPayload {
                    user_id,
                    permanent: true,
                    locked_until: None,
                    duration_seconds: None,
                    permanently_locked_at: Some(*permanently_locked_at),
                    consecutive_lockouts: *consecutive_lockouts,
                }),
            );

            if let Err(e) = webhook_repository.notify(realm_id, payload).await {
                warn!(
                    user_id = %user_id,
                    error = ?e,
                    "Failed to emit user.locked webhook"
                );
            }
        }
        FailedLoginOutcome::Recorded { .. }
        | FailedLoginOutcome::AlreadyTemporarilyLocked
        | FailedLoginOutcome::AlreadyPermanentlyLocked => {}
    }

    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use chrono::Duration;

    use super::*;
    use crate::domain::{
        seawatch::ports::MockSecurityEventRepository, user::ports::MockUserRepository,
        webhook::ports::MockWebhookRepository,
    };

    #[tokio::test]
    async fn recorded_failure_emits_no_lock_event_or_webhook() {
        let mut users = MockUserRepository::new();
        let mut events = MockSecurityEventRepository::new();
        let mut webhooks = MockWebhookRepository::new();

        users
            .expect_increment_failed_login_attempts()
            .times(1)
            .returning(|_, _, _| {
                Box::pin(async {
                    Ok(FailedLoginOutcome::Recorded {
                        failed_login_attempts: 1,
                    })
                })
            });
        events.expect_store_event().never();
        webhooks.expect_notify::<UserLockedWebhookPayload>().never();

        let outcome = record_failed_login_and_notify(
            &users,
            &events,
            &webhooks,
            RealmId::default(),
            Uuid::new_v4(),
            Utc::now(),
            LockoutPolicy::default(),
        )
        .await
        .expect("recorded");

        assert_eq!(
            outcome,
            FailedLoginOutcome::Recorded {
                failed_login_attempts: 1
            }
        );
    }

    #[tokio::test]
    async fn temporary_lock_emits_account_lock_started_and_user_locked_webhook() {
        let now = Utc::now();
        let locked_until = now + Duration::seconds(120);
        let user_id = Uuid::new_v4();
        let realm_id = RealmId::default();

        let mut users = MockUserRepository::new();
        let mut events = MockSecurityEventRepository::new();
        let mut webhooks = MockWebhookRepository::new();

        users
            .expect_increment_failed_login_attempts()
            .times(1)
            .returning(move |_, _, _| {
                Box::pin(async move {
                    Ok(FailedLoginOutcome::TemporaryLockStarted {
                        locked_until,
                        duration_seconds: 120,
                        consecutive_lockouts: 2,
                    })
                })
            });

        events
            .expect_store_event()
            .times(1)
            .withf(move |event| {
                event.event_type == SecurityEventType::AccountLockStarted
                    && event.target_id == Some(user_id)
                    && event
                        .details
                        .as_ref()
                        .and_then(|d| d.get("duration_seconds"))
                        == Some(&json!(120))
                    && event.details.as_ref().and_then(|d| d.get("locked_until"))
                        == Some(&json!(locked_until.to_rfc3339()))
            })
            .returning(|_| Box::pin(async { Ok(()) }));

        webhooks
            .expect_notify::<UserLockedWebhookPayload>()
            .times(1)
            .withf(move |rid, payload| {
                *rid == realm_id
                    && payload.event == WebhookTrigger::UserLocked
                    && payload.resource_id == user_id
                    && payload.data.as_ref().is_some_and(|d| {
                        !d.permanent
                            && d.duration_seconds == Some(120)
                            && d.locked_until == Some(locked_until)
                            && d.consecutive_lockouts == 2
                    })
            })
            .returning(|_, _| Box::pin(async { Ok(()) }));

        let outcome = record_failed_login_and_notify(
            &users,
            &events,
            &webhooks,
            realm_id,
            user_id,
            now,
            LockoutPolicy::default(),
        )
        .await
        .expect("temporary lock");

        assert!(matches!(
            outcome,
            FailedLoginOutcome::TemporaryLockStarted { .. }
        ));
    }

    #[tokio::test]
    async fn permanent_lock_emits_account_lock_permanent_and_user_locked_webhook() {
        let now = Utc::now();
        let user_id = Uuid::new_v4();
        let realm_id = RealmId::default();

        let mut users = MockUserRepository::new();
        let mut events = MockSecurityEventRepository::new();
        let mut webhooks = MockWebhookRepository::new();

        users
            .expect_increment_failed_login_attempts()
            .times(1)
            .returning(move |_, _, _| {
                Box::pin(async move {
                    Ok(FailedLoginOutcome::PermanentLockTriggered {
                        permanently_locked_at: now,
                        consecutive_lockouts: 4,
                    })
                })
            });

        events
            .expect_store_event()
            .times(1)
            .withf(move |event| {
                event.event_type == SecurityEventType::AccountLockPermanent
                    && event.target_id == Some(user_id)
                    && event
                        .details
                        .as_ref()
                        .and_then(|d| d.get("consecutive_lockouts"))
                        == Some(&json!(4))
            })
            .returning(|_| Box::pin(async { Ok(()) }));

        webhooks
            .expect_notify::<UserLockedWebhookPayload>()
            .times(1)
            .withf(move |rid, payload| {
                *rid == realm_id
                    && payload.event == WebhookTrigger::UserLocked
                    && payload.resource_id == user_id
                    && payload.data.as_ref().is_some_and(|d| {
                        d.permanent
                            && d.locked_until.is_none()
                            && d.permanently_locked_at == Some(now)
                            && d.consecutive_lockouts == 4
                    })
            })
            .returning(|_, _| Box::pin(async { Ok(()) }));

        let outcome = record_failed_login_and_notify(
            &users,
            &events,
            &webhooks,
            realm_id,
            user_id,
            now,
            LockoutPolicy::default(),
        )
        .await
        .expect("permanent lock");

        assert!(matches!(
            outcome,
            FailedLoginOutcome::PermanentLockTriggered { .. }
        ));
    }
}
