use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Duration, Utc};
use der::Decode;
use tokio::task::spawn_blocking;
use tracing::warn;
use webpki::{CertRevocationList, OwnedCertRevocationList};
use x509_cert::crl::CertificateList;

use super::attempts::{Failures, Turns};
use super::transport::RevocationTransport;
use super::{CLOCK_SKEW_MINUTES, Clock, without_query};
use crate::domain::certificate::TrustAnchor;
use crate::domain::realm::entities::RealmId;

pub(crate) const MAX_CRL_BYTES: usize = 5 * 1024 * 1024;
const REFRESH_AFTER_MINUTES: i64 = 60;
const MAX_CACHED_CRLS: usize = 256;
pub(crate) const MAX_CACHED_BYTES: usize = 128 * 1024 * 1024;

pub(crate) type SharedCrl = Arc<CertRevocationList<'static>>;

#[derive(Debug, Clone)]
struct CachedCrl {
    crl: SharedCrl,
    bytes: usize,
    published_at: DateTime<Utc>,
    refresh_at: DateTime<Utc>,
    expires_at: Option<DateTime<Utc>>,
}

fn instant(time: x509_cert::time::Time) -> Option<DateTime<Utc>> {
    let seconds = i64::try_from(time.to_unix_duration().as_secs()).ok()?;
    DateTime::from_timestamp(seconds, 0)
}

/// The memory a parsed list takes, rounded up: webpki keeps the DER, copies
/// every serial number twice and indexes the entries.
pub(crate) fn bytes_in_memory(der_bytes: usize, revoked: usize) -> usize {
    const COPIES: usize = 3;
    const INDEX_BYTES_PER_ENTRY: usize = 128;

    COPIES * der_bytes + INDEX_BYTES_PER_ENTRY * revoked
}

impl CachedCrl {
    fn read(der: &[u8], at: DateTime<Utc>) -> Option<Self> {
        let list = CertificateList::from_der(der).ok()?;
        let revoked = list
            .tbs_cert_list
            .revoked_certificates
            .as_ref()
            .map_or(0, Vec::len);
        let published_at = instant(list.tbs_cert_list.this_update)?;
        let expires_at = match list.tbs_cert_list.next_update {
            Some(next_update) => Some(instant(next_update)?),
            None => None,
        };
        let crl = OwnedCertRevocationList::from_der(der).ok()?;
        let an_hour_later = at + Duration::minutes(REFRESH_AFTER_MINUTES);

        Some(Self {
            crl: Arc::new(CertRevocationList::from(crl)),
            bytes: bytes_in_memory(der.len(), revoked),
            published_at,
            refresh_at: expires_at
                .map_or(an_hour_later, |expires_at| expires_at.min(an_hour_later)),
            expires_at,
        })
    }

    fn is_fresh(&self, at: DateTime<Utc>) -> bool {
        at < self.refresh_at
    }

    fn is_usable(&self, at: DateTime<Utc>) -> bool {
        self.expires_at.is_none_or(|expires_at| at < expires_at)
    }

    fn is_in_force(&self, at: DateTime<Utc>) -> bool {
        self.published_at <= at + Duration::minutes(CLOCK_SKEW_MINUTES) && self.is_usable(at)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Published {
    issuer: String,
    url: String,
}

/// A list and the realms that use it. It leaves the cache with the last of them.
#[derive(Debug)]
struct Kept {
    list: CachedCrl,
    realms: BTreeSet<RealmId>,
}

fn bytes_of(entries: &HashMap<Published, Kept>) -> usize {
    entries.values().map(|kept| kept.list.bytes).sum()
}

/// While `is_over` holds, the realm that weighs the most lets go of a list: the
/// one the fewest realms use, then the one due for refresh first. Returns the
/// lists that left.
fn lighten<O, W>(entries: &mut HashMap<Published, Kept>, is_over: O, weight: W) -> Vec<Published>
where
    O: Fn(&HashMap<Published, Kept>) -> bool,
    W: Fn(&CachedCrl) -> usize,
{
    let mut left = Vec::new();
    if !is_over(entries) {
        return left;
    }

    let mut held: BTreeMap<RealmId, usize> = BTreeMap::new();
    for kept in entries.values() {
        for realm_id in &kept.realms {
            *held.entry(*realm_id).or_default() += weight(&kept.list);
        }
    }

    while is_over(entries) {
        let Some((heaviest, weighs)) = held.iter_mut().max_by_key(|(_, weighs)| **weighs) else {
            break;
        };
        let let_go = entries
            .iter_mut()
            .filter(|(_, kept)| kept.realms.contains(heaviest))
            .min_by_key(|(_, kept)| (kept.realms.len(), kept.list.refresh_at));
        let Some((published, kept)) = let_go else {
            break;
        };

        kept.realms.remove(heaviest);
        *weighs = weighs.saturating_sub(weight(&kept.list));
        if kept.realms.is_empty() {
            let published = published.clone();
            entries.remove(&published);
            left.push(published);
        }
    }
    left
}

#[derive(Debug)]
enum Observed {
    Settled(Option<SharedCrl>),
    Due(Option<SharedCrl>),
}

#[derive(Debug)]
pub(crate) struct CrlCache {
    entries: Mutex<HashMap<Published, Kept>>,
    capacity: usize,
    budget: usize,
    failures: Failures<Published>,
    fetches: Turns<Published, Option<CachedCrl>>,
}

impl Default for CrlCache {
    fn default() -> Self {
        Self::holding(MAX_CACHED_CRLS, MAX_CACHED_BYTES)
    }
}

impl CrlCache {
    pub(crate) fn holding(capacity: usize, budget: usize) -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
            capacity,
            budget,
            failures: Failures::default(),
            fetches: Turns::default(),
        }
    }

    fn observed(&self, published: &Published, realm_id: RealmId, at: DateTime<Utc>) -> Observed {
        let (fresh, in_force) = match self.entries.lock() {
            Ok(mut entries) => match entries.get_mut(published) {
                Some(kept) => {
                    kept.realms.insert(realm_id);
                    (
                        kept.list.is_fresh(at),
                        kept.list.is_usable(at).then(|| Arc::clone(&kept.list.crl)),
                    )
                }
                None => (false, None),
            },
            Err(_) => (false, None),
        };

        match fresh || self.failures.holds(published, at) {
            true => Observed::Settled(in_force),
            false => Observed::Due(in_force),
        }
    }

    fn trim(&self, entries: &mut HashMap<Published, Kept>, at: DateTime<Utc>) {
        let has_too_many = |entries: &HashMap<_, _>| entries.len() > self.capacity;
        let weighs_too_much = |entries: &HashMap<_, _>| bytes_of(entries) > self.budget;

        if has_too_many(entries) || weighs_too_much(entries) {
            entries.retain(|_, kept| kept.list.is_usable(at));
        }
        let mut left = lighten(entries, has_too_many, |_| 1);
        left.extend(lighten(entries, weighs_too_much, |list| list.bytes));
        for published in &left {
            self.failures.forget(published);
        }
    }

    fn settle(
        &self,
        published: Published,
        realm_id: RealmId,
        candidate: Option<CachedCrl>,
        at: DateTime<Utc>,
    ) -> Option<CachedCrl> {
        let Ok(mut entries) = self.entries.lock() else {
            return candidate.filter(|candidate| candidate.is_usable(at));
        };

        let newest = candidate.filter(|candidate| {
            entries
                .get(&published)
                .is_none_or(|kept| kept.list.published_at <= candidate.published_at)
        });
        if let Some(newest) = newest {
            let mut realms = entries
                .remove(&published)
                .map(|kept| kept.realms)
                .unwrap_or_default();
            realms.insert(realm_id);
            let list = newest.clone();
            entries.insert(published, Kept { list, realms });
            self.trim(&mut entries, at);
            return Some(newest);
        }

        self.failures.remember(published.clone(), at);
        entries
            .get(&published)
            .filter(|kept| kept.list.is_usable(at))
            .map(|kept| kept.list.clone())
    }

    /// The list in force. `answers` checks a fetched one, its signature included,
    /// away from the async runtime: a list has up to five megabytes.
    pub(crate) async fn current<H, P>(
        &self,
        transport: &H,
        issuer: &TrustAnchor,
        url: &str,
        clock: Clock,
        answers: P,
    ) -> Option<SharedCrl>
    where
        H: RevocationTransport,
        P: FnOnce(&CertRevocationList<'static>) -> bool + Send + 'static,
    {
        let published = Published {
            issuer: issuer.thumbprint.as_str().to_string(),
            url: url.to_string(),
        };
        let in_force = match self.observed(&published, issuer.realm_id, clock.now()) {
            Observed::Settled(crl) => return crl,
            Observed::Due(in_force) => in_force,
        };

        let turn = self.fetches.of(&published);
        let mut handed_over = match (turn.try_lock(), in_force) {
            (Ok(alone), _) => alone,
            (Err(_), Some(crl)) => return Some(crl),
            (Err(_), None) => turn.lock().await,
        };
        let now = clock.now();
        if let Observed::Settled(crl) = self.observed(&published, issuer.realm_id, now) {
            return crl;
        }
        if let Some(fetched) = handed_over.as_ref().filter(|crl| crl.is_fresh(now)) {
            return Some(Arc::clone(&fetched.crl));
        }

        let fetched = transport.get(url, MAX_CRL_BYTES).await;
        let fetched_at = clock.now();
        let candidate = match fetched {
            Ok(der) => spawn_blocking(move || {
                CachedCrl::read(&der, fetched_at).filter(|candidate| {
                    candidate.is_in_force(fetched_at) && answers(&candidate.crl)
                })
            })
            .await
            .ok()
            .flatten()
            .filter(|candidate| candidate.is_in_force(clock.now()))
            .or_else(|| {
                warn!(
                    crl.url = without_query(url),
                    "the fetched crl could not be used"
                );
                None
            }),
            Err(error) => {
                warn!(crl.url = without_query(url), %error, "the crl could not be fetched");
                None
            }
        };

        *handed_over = self.settle(published, issuer.realm_id, candidate, clock.now());
        handed_over.as_ref().map(|served| Arc::clone(&served.crl))
    }
}
