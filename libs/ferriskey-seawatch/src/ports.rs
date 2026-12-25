use std::future::Future;
use uuid::Uuid;

use ferriskey_domain::auth::Identity;
use ferriskey_domain::common::app_errors::CoreError;
use ferriskey_domain::common::pagination::{Page, PageRequest};
use ferriskey_domain::realm::scope::{RealmScope, Unscoped};
use ferriskey_domain::realm::{Realm, RealmId};

use super::entities::SecurityEvent;
use super::hashing::VerifyResult;
use super::value_objects::{ChainCursor, ChainPage, SecurityEventFilter, SecurityEventSortField};

pub trait SecurityEventService: Send + Sync {
    fn list_events(
        &self,
        identity: Identity,
        realm_name: String,
        request: PageRequest<SecurityEventFilter, SecurityEventSortField>,
    ) -> impl Future<Output = Result<Page<SecurityEvent>, CoreError>> + Send;

    fn verify_realm_chain(
        &self,
        identity: Identity,
        realm_name: String,
    ) -> impl Future<Output = Result<VerifyResult, CoreError>> + Send;
}

#[cfg_attr(any(test, feature = "mock"), mockall::automock)]
pub trait SecurityEventRepository: Send + Sync {
    /// Store an event, atomically linking it into the realm's tamper-evident
    /// hash chain: the implementation computes `event_hash`/`prev_hash` from
    /// the realm's current chain head and advances that head with a
    /// compare-and-swap in the same statement as the insert, so concurrent
    /// writers always chain linearly and a stale head is retried, never forked.
    /// There is deliberately only one write path — a non-chained `store_event`
    /// invites a caller to bypass the chain and leave `event_hash`/`prev_hash`
    /// NULL, which is exactly how the chain went unbuilt before.
    fn store_event(
        &self,
        event: SecurityEvent,
    ) -> impl Future<Output = Result<(), CoreError>> + Send;

    fn store_events(
        &self,
        events: Vec<SecurityEvent>,
    ) -> impl Future<Output = Result<(), CoreError>> + Send {
        async move {
            for event in events {
                self.store_event(event).await?;
            }
            Ok(())
        }
    }

    fn list(
        &self,
        scope: &RealmScope,
        request: &PageRequest<SecurityEventFilter, SecurityEventSortField>,
    ) -> impl Future<Output = Result<Page<SecurityEvent>, CoreError>> + Send;

    fn get_by_id(
        &self,
        id: Uuid,
    ) -> impl Future<Output = Result<Unscoped<SecurityEvent>, CoreError>> + Send;

    fn chain_page(
        &self,
        realm_id: RealmId,
        after: Option<ChainCursor>,
        limit: u64,
    ) -> impl Future<Output = Result<ChainPage, CoreError>> + Send;

    /// Compute the realm-scoped keyed HMAC-SHA256 digest of a typed login
    /// identifier that did not match any account (`user_not_found`).
    ///
    /// Under `AuditPiiMode::Pseudonymise`, this uses the realm's configured
    /// pseudonymisation key; under `Off` and `Mask`, it uses a dedicated
    /// persistent per-realm audit key so hashes remain deterministic across
    /// restarts and replicas.
    fn hash_unknown_identifier(
        &self,
        realm_id: RealmId,
        identifier: String,
    ) -> impl Future<Output = Result<String, CoreError>> + Send;
}

pub trait SecurityEventPolicy: Send + Sync {
    fn can_view_events(
        &self,
        identity: &Identity,
        realm: &Realm,
    ) -> impl Future<Output = Result<bool, CoreError>> + Send;
    fn can_export_events(
        &self,
        identity: &Identity,
        realm: &Realm,
    ) -> impl Future<Output = Result<bool, CoreError>> + Send;
}
