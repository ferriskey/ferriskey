use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use reqwest::Url;
use tokio::sync::Semaphore;
use tokio::time::{MissedTickBehavior, interval};
use tracing::{error, info, warn};

use ferriskey_seawatch::ports::SecurityEventRepository;
use ferriskey_webhook::endpoint::PrivateEndpoints;

use crate::domain::common::maintenance::MaintenanceLane;
use crate::domain::webhook::ports::{WebhookDeliveryRepository, WebhookRepository};

use crate::domain::common::entities::app_errors::CoreError;
use crate::domain::webhook::entities::webhook_delivery::{DeliveryErrorCode, WebhookDelivery};

use super::delivery::{AttemptContext, DeliveryJob, deliver_once, record_failed_attempt};

const MAX_CONCURRENT_PER_HOST: usize = 2;
const TICK_INTERVAL: Duration = Duration::from_secs(5);
const CLAIM_BATCH: u32 = 8;
const LEASE: Duration = Duration::from_secs(600);
const SWEEP_INTERVAL: Duration = Duration::from_secs(60 * 60);
const RETENTION_DAYS: i64 = 30;

pub async fn webhook_delivery_worker_task<D, W, S>(
    deliveries: D,
    webhooks: W,
    security_events: S,
    private_endpoints: PrivateEndpoints,
) where
    D: WebhookDeliveryRepository,
    W: WebhookRepository,
    S: SecurityEventRepository,
{
    let mut ticker = interval(TICK_INTERVAL);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);

    loop {
        ticker.tick().await;

        match deliveries.reclaim_expired(Utc::now()).await {
            Ok(0) => {}
            Ok(count) => info!(count, "Reclaimed webhook deliveries with an expired lease"),
            Err(error) => {
                error!(error = ?error, "Failed to reclaim expired webhook delivery leases")
            }
        }

        let claimed = match deliveries.claim_due(CLAIM_BATCH, LEASE).await {
            Ok(claimed) => claimed,
            Err(error) => {
                error!(error = ?error, "Failed to claim due webhook deliveries");
                continue;
            }
        };

        let mut jobs = Vec::with_capacity(claimed.len());
        for delivery in claimed {
            if let Some(job) = prepare_job(
                delivery,
                &deliveries,
                &webhooks,
                &security_events,
                private_endpoints,
            )
            .await
            {
                jobs.push(job);
            }
        }

        deliver_concurrently(jobs, MAX_CONCURRENT_PER_HOST, |job| {
            deliver_once(job, &deliveries, &security_events)
        })
        .await;
    }
}

async fn prepare_job<D, W, S>(
    delivery: WebhookDelivery,
    deliveries: &D,
    webhooks: &W,
    security_events: &S,
    private_endpoints: PrivateEndpoints,
) -> Option<DeliveryJob>
where
    D: WebhookDeliveryRepository,
    W: WebhookRepository,
    S: SecurityEventRepository,
{
    let webhook = match webhooks
        .get_deliverable_webhook(delivery.webhook_id, delivery.realm_id)
        .await
    {
        Ok(Some(webhook)) => webhook,
        Ok(None) => {
            warn!(
                webhook_id = %delivery.webhook_id,
                delivery_id = %delivery.id,
                "skipping a delivery whose webhook no longer exists"
            );
            return None;
        }
        Err(CoreError::Configuration(reason)) => {
            error!(
                webhook_id = %delivery.webhook_id,
                delivery_id = %delivery.id,
                %reason,
                "cannot open the webhook signing secret; counting a failed attempt without sending"
            );
            settle_unreadable_secret(&delivery, deliveries, security_events).await;
            return None;
        }
        Err(error) => {
            error!(
                webhook_id = %delivery.webhook_id,
                error = ?error,
                "Failed to reload the webhook for a claimed delivery"
            );
            return None;
        }
    };

    let body = match serde_json::to_vec(&delivery.payload) {
        Ok(body) => body,
        Err(error) => {
            error!(
                delivery_id = %delivery.id,
                error = %error,
                "Failed to serialize a stored webhook payload"
            );
            return None;
        }
    };

    let policy = match deliveries
        .resolve_retry_policy(delivery.realm_id, delivery.webhook_id)
        .await
    {
        Ok(policy) => policy,
        Err(error) => {
            error!(
                webhook_id = %delivery.webhook_id,
                error = ?error,
                "Failed to resolve the retry policy for a claimed delivery"
            );
            return None;
        }
    };

    Some(DeliveryJob {
        delivery_id: delivery.id,
        realm_id: delivery.realm_id,
        webhook_id: delivery.webhook_id,
        event: delivery.event,
        endpoint: webhook.endpoint,
        headers: webhook.headers,
        secret: webhook.secret,
        body: Arc::new(body),
        attempt_count: delivery.attempt_count,
        created_at: delivery.created_at,
        policy,
        private_endpoints,
    })
}

fn host_key(endpoint: &str) -> String {
    let Ok(url) = Url::parse(endpoint) else {
        return endpoint.to_string();
    };
    let Some(host) = url.host_str() else {
        return endpoint.to_string();
    };
    match url.port_or_known_default() {
        Some(port) => format!("{}:{port}", host.to_ascii_lowercase()),
        None => host.to_ascii_lowercase(),
    }
}

async fn deliver_concurrently<F, Fut>(jobs: Vec<DeliveryJob>, per_host: usize, deliver: F)
where
    F: Fn(DeliveryJob) -> Fut,
    Fut: Future<Output = ()>,
{
    let mut permits: HashMap<String, Arc<Semaphore>> = HashMap::new();
    let deliver = &deliver;

    let sends = jobs.into_iter().map(|job| {
        let semaphore = Arc::clone(
            permits
                .entry(host_key(&job.endpoint))
                .or_insert_with(|| Arc::new(Semaphore::new(per_host))),
        );
        async move {
            let _permit = semaphore.acquire_owned().await;
            deliver(job).await;
        }
    });

    futures::future::join_all(sends).await;
}

pub(crate) async fn settle_unreadable_secret<D, S>(
    delivery: &WebhookDelivery,
    deliveries: &D,
    security_events: &S,
) where
    D: WebhookDeliveryRepository,
    S: SecurityEventRepository,
{
    let policy = match deliveries
        .resolve_retry_policy(delivery.realm_id, delivery.webhook_id)
        .await
    {
        Ok(policy) => policy,
        Err(error) => {
            error!(
                webhook_id = %delivery.webhook_id,
                error = ?error,
                "Failed to resolve the retry policy for a claimed delivery"
            );
            return;
        }
    };

    let context = AttemptContext {
        delivery_id: delivery.id,
        realm_id: delivery.realm_id,
        webhook_id: delivery.webhook_id,
        event: delivery.event.clone(),
        attempt_count: delivery.attempt_count,
        created_at: delivery.created_at,
        policy,
    };

    record_failed_attempt(
        &context,
        DeliveryErrorCode::SecretUnavailable,
        deliveries,
        security_events,
    )
    .await;
}

pub async fn webhook_delivery_retention_task<D>(deliveries: D, lane: MaintenanceLane)
where
    D: WebhookDeliveryRepository,
{
    let mut ticker = interval(SWEEP_INTERVAL);

    loop {
        ticker.tick().await;
        let _turn = lane.turn().await;

        let cutoff = Utc::now() - chrono::Duration::days(RETENTION_DAYS);

        match deliveries.purge_older_than(cutoff).await {
            Ok(0) => {}
            Ok(count) => info!(
                count,
                retention_days = RETENTION_DAYS,
                "Purged webhook deliveries past the retention window"
            ),
            Err(error) => error!(error = ?error, "Failed to purge old webhook deliveries"),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use ferriskey_domain::realm::RealmId;
    use ferriskey_webhook::entities::retry_policy::RetryPolicy;
    use ferriskey_webhook::entities::webhook_delivery::WebhookDeliveryId;
    use ferriskey_webhook::entities::webhook_trigger::WebhookTrigger;
    use tokio::time::Instant;
    use uuid::Uuid;

    use super::*;

    fn job(endpoint: &str) -> DeliveryJob {
        DeliveryJob {
            delivery_id: WebhookDeliveryId::new(),
            realm_id: RealmId::default(),
            webhook_id: Uuid::nil(),
            event: WebhookTrigger::UserCreated,
            endpoint: endpoint.to_string(),
            headers: HashMap::new(),
            secret: String::new(),
            body: Arc::new(Vec::new()),
            attempt_count: 0,
            created_at: chrono::Utc::now(),
            policy: RetryPolicy::SYSTEM_DEFAULT,
            private_endpoints: PrivateEndpoints::default(),
        }
    }

    #[test]
    fn two_paths_of_one_host_share_a_key() {
        assert_eq!(
            host_key("https://hooks.example.com/a"),
            host_key("https://hooks.example.com/b?x=1")
        );
    }

    #[test]
    fn the_host_is_compared_case_insensitively() {
        assert_eq!(
            host_key("https://Hooks.Example.COM/a"),
            host_key("https://hooks.example.com/a")
        );
    }

    #[test]
    fn two_ports_of_one_host_have_different_keys() {
        assert_ne!(
            host_key("https://hooks.example.com:8443/a"),
            host_key("https://hooks.example.com:9443/a")
        );
    }

    #[test]
    fn an_unparseable_endpoint_keeps_its_raw_string() {
        assert_eq!(host_key("not a url"), "not a url");
    }

    #[tokio::test(start_paused = true)]
    async fn jobs_to_different_hosts_run_together() {
        let start = Instant::now();
        let finished = Mutex::new(Vec::new());
        let finished = &finished;
        let jobs = (0..4)
            .map(|index| job(&format!("https://host{index}.example.com/hook")))
            .collect();

        deliver_concurrently(jobs, 2, move |_job| async move {
            tokio::time::sleep(Duration::from_secs(10)).await;
            finished.lock().unwrap().push(start.elapsed());
        })
        .await;

        let finished = finished.lock().unwrap();
        assert_eq!(finished.len(), 4);
        assert!(finished.iter().all(|at| *at == Duration::from_secs(10)));
    }

    #[tokio::test(start_paused = true)]
    async fn jobs_to_one_host_are_capped_by_the_limit() {
        let start = Instant::now();
        let running = AtomicUsize::new(0);
        let peak = AtomicUsize::new(0);
        let (running, peak) = (&running, &peak);
        let jobs = (0..4)
            .map(|index| job(&format!("https://hooks.example.com/{index}")))
            .collect();

        deliver_concurrently(jobs, 2, move |_job| async move {
            let now = running.fetch_add(1, Ordering::SeqCst) + 1;
            peak.fetch_max(now, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_secs(10)).await;
            running.fetch_sub(1, Ordering::SeqCst);
        })
        .await;

        assert_eq!(start.elapsed(), Duration::from_secs(20));
        assert_eq!(peak.load(Ordering::SeqCst), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn a_slow_host_does_not_delay_a_fast_one() {
        let start = Instant::now();
        let fast_done = Mutex::new(None);
        let fast_done = &fast_done;
        let mut jobs: Vec<DeliveryJob> = (0..3)
            .map(|index| job(&format!("https://slow.example.com/{index}")))
            .collect();
        jobs.push(job("https://fast.example.com/hook"));

        deliver_concurrently(jobs, 2, move |job| async move {
            if job.endpoint.contains("fast") {
                tokio::time::sleep(Duration::from_secs(1)).await;
                *fast_done.lock().unwrap() = Some(start.elapsed());
            } else {
                tokio::time::sleep(Duration::from_secs(30)).await;
            }
        })
        .await;

        assert_eq!(*fast_done.lock().unwrap(), Some(Duration::from_secs(1)));
    }

    #[tokio::test(start_paused = true)]
    async fn an_empty_batch_returns_immediately() {
        let start = Instant::now();

        deliver_concurrently(Vec::new(), 2, |_job| async {}).await;

        assert_eq!(start.elapsed(), Duration::ZERO);
    }
}
