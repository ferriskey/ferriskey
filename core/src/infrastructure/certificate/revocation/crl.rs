use std::cmp::Reverse;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Duration, Utc};
use der::Decode;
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

    fn age_order(&self) -> (DateTime<Utc>, DateTime<Utc>) {
        (self.published_at, self.refresh_at)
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
    realm_id: RealmId,
    issuer: String,
    url: String,
}

impl Published {
    fn has_the_source_of(&self, other: &Self) -> bool {
        self.issuer == other.issuer && self.url == other.url
    }
}

fn bytes_of(entries: &HashMap<Published, CachedCrl>) -> usize {
    entries.values().map(|entry| entry.bytes).sum()
}

/// Drops one list of the realm that weighs the most, the one due for refresh
/// first.
fn drop_one_of_the_heaviest_realm<W>(entries: &mut HashMap<Published, CachedCrl>, weight: W) -> bool
where
    W: Fn(&CachedCrl) -> usize,
{
    let mut held: HashMap<RealmId, usize> = HashMap::new();
    for (published, entry) in entries.iter() {
        *held.entry(published.realm_id).or_default() += weight(entry);
    }

    let dropped = entries
        .iter()
        .max_by_key(|(published, entry)| (held.get(&published.realm_id), Reverse(entry.refresh_at)))
        .map(|(published, _)| published.clone());
    dropped.is_some_and(|published| entries.remove(&published).is_some())
}

#[derive(Debug)]
enum Observed {
    Settled(Option<SharedCrl>),
    Due(Option<SharedCrl>),
}

#[derive(Debug)]
pub(crate) struct CrlCache {
    entries: Mutex<HashMap<Published, CachedCrl>>,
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

    /// The newest list read from a source, whichever realm read it: `published`
    /// gets its own copy, so that it never goes back to an older one.
    fn newest_of(
        &self,
        entries: &mut HashMap<Published, CachedCrl>,
        published: &Published,
        at: DateTime<Utc>,
    ) -> Option<CachedCrl> {
        let newest = entries
            .iter()
            .filter(|(other, _)| other.has_the_source_of(published))
            .max_by_key(|(_, entry)| entry.age_order())
            .map(|(_, entry)| entry.clone())?;
        let has_it = entries
            .get(published)
            .is_some_and(|own| own.age_order() == newest.age_order());

        if !has_it {
            entries.insert(published.clone(), newest.clone());
            self.trim(entries, at);
        }
        Some(newest)
    }

    fn observed(&self, published: &Published, at: DateTime<Utc>) -> Observed {
        let (fresh, in_force) = match self.entries.lock() {
            Ok(mut entries) => {
                let entry = self.newest_of(&mut entries, published, at);
                (
                    entry.as_ref().is_some_and(|entry| entry.is_fresh(at)),
                    entry
                        .filter(|entry| entry.is_usable(at))
                        .map(|entry| entry.crl),
                )
            }
            Err(_) => (false, None),
        };

        match fresh || self.failures.holds(published, at) {
            true => Observed::Settled(in_force),
            false => Observed::Due(in_force),
        }
    }

    fn is_over(&self, entries: &HashMap<Published, CachedCrl>) -> bool {
        entries.len() > self.capacity || bytes_of(entries) > self.budget
    }

    fn trim(&self, entries: &mut HashMap<Published, CachedCrl>, at: DateTime<Utc>) {
        if self.is_over(entries) {
            entries.retain(|_, entry| entry.is_usable(at));
        }
        while entries.len() > self.capacity && drop_one_of_the_heaviest_realm(entries, |_| 1) {}
        while bytes_of(entries) > self.budget
            && drop_one_of_the_heaviest_realm(entries, |entry| entry.bytes)
        {}
    }

    fn settle(
        &self,
        published: Published,
        candidate: Option<CachedCrl>,
        at: DateTime<Utc>,
    ) -> Option<CachedCrl> {
        let Ok(mut entries) = self.entries.lock() else {
            return candidate.filter(|candidate| candidate.is_usable(at));
        };

        let live = self.newest_of(&mut entries, &published, at);
        let newest = candidate.filter(|candidate| {
            live.as_ref()
                .is_none_or(|live| live.published_at <= candidate.published_at)
        });
        if let Some(newest) = newest {
            entries.insert(published, newest.clone());
            self.trim(&mut entries, at);
            return Some(newest);
        }

        self.failures.remember(published, at);
        live.filter(|live| live.is_usable(at))
    }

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
        P: Fn(&CertRevocationList<'static>) -> bool,
    {
        let published = Published {
            realm_id: issuer.realm_id,
            issuer: issuer.thumbprint.as_str().to_string(),
            url: url.to_string(),
        };
        let in_force = match self.observed(&published, clock.now()) {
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
        if let Observed::Settled(crl) = self.observed(&published, now) {
            return crl;
        }
        if let Some(fetched) = handed_over.as_ref().filter(|crl| crl.is_fresh(now)) {
            return Some(Arc::clone(&fetched.crl));
        }

        let fetched = transport.get(url, MAX_CRL_BYTES).await;
        let now = clock.now();
        let candidate = match fetched {
            Ok(der) => CachedCrl::read(&der, now)
                .filter(|candidate| candidate.is_in_force(now) && answers(&candidate.crl))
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

        *handed_over = self.settle(published, candidate, now);
        handed_over.as_ref().map(|served| Arc::clone(&served.crl))
    }
}
