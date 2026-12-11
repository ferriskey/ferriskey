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

pub(crate) const MAX_CRL_BYTES: usize = 5 * 1024 * 1024;
const REFRESH_AFTER_MINUTES: i64 = 60;
const MAX_CACHED_CRLS: usize = 256;

pub(crate) type SharedCrl = Arc<CertRevocationList<'static>>;

#[derive(Debug, Clone)]
struct CachedCrl {
    crl: SharedCrl,
    published_at: DateTime<Utc>,
    refresh_at: DateTime<Utc>,
    expires_at: Option<DateTime<Utc>>,
}

fn instant(time: x509_cert::time::Time) -> Option<DateTime<Utc>> {
    let seconds = i64::try_from(time.to_unix_duration().as_secs()).ok()?;
    DateTime::from_timestamp(seconds, 0)
}

impl CachedCrl {
    fn read(der: &[u8], at: DateTime<Utc>) -> Option<Self> {
        let list = CertificateList::from_der(der).ok()?;
        let published_at = instant(list.tbs_cert_list.this_update)?;
        let expires_at = match list.tbs_cert_list.next_update {
            Some(next_update) => Some(instant(next_update)?),
            None => None,
        };
        let crl = OwnedCertRevocationList::from_der(der).ok()?;
        let an_hour_later = at + Duration::minutes(REFRESH_AFTER_MINUTES);

        Some(Self {
            crl: Arc::new(CertRevocationList::from(crl)),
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

#[derive(Debug)]
enum Observed {
    Settled(Option<SharedCrl>),
    Due(Option<SharedCrl>),
}

#[derive(Debug)]
pub(crate) struct CrlCache {
    entries: Mutex<HashMap<Published, CachedCrl>>,
    capacity: usize,
    failures: Failures<Published>,
    fetches: Turns<Published>,
}

impl Default for CrlCache {
    fn default() -> Self {
        Self::holding(MAX_CACHED_CRLS)
    }
}

impl CrlCache {
    pub(crate) fn holding(capacity: usize) -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
            capacity,
            failures: Failures::default(),
            fetches: Turns::default(),
        }
    }

    fn observed(&self, published: &Published, at: DateTime<Utc>) -> Observed {
        let (fresh, in_force) = match self.entries.lock() {
            Ok(entries) => {
                let entry = entries.get(published);
                (
                    entry.is_some_and(|entry| entry.is_fresh(at)),
                    entry
                        .filter(|entry| entry.is_usable(at))
                        .map(|entry| Arc::clone(&entry.crl)),
                )
            }
            Err(_) => (false, None),
        };

        match fresh || self.failures.holds(published, at) {
            true => Observed::Settled(in_force),
            false => Observed::Due(in_force),
        }
    }

    fn settle(
        &self,
        published: Published,
        candidate: Option<CachedCrl>,
        at: DateTime<Utc>,
    ) -> Option<SharedCrl> {
        let Ok(mut entries) = self.entries.lock() else {
            return candidate
                .filter(|candidate| candidate.is_usable(at))
                .map(|candidate| candidate.crl);
        };

        let newest = candidate.filter(|candidate| {
            entries
                .get(&published)
                .is_none_or(|live| live.published_at <= candidate.published_at)
        });
        match newest {
            Some(newest) => {
                if !entries.contains_key(&published) && entries.len() >= self.capacity {
                    let stalest = entries
                        .iter()
                        .min_by_key(|(_, cached)| cached.refresh_at)
                        .map(|(published, _)| published.clone());
                    if let Some(stalest) = stalest {
                        entries.remove(&stalest);
                    }
                }
                entries.insert(published.clone(), newest);
            }
            None => self.failures.remember(published.clone(), at),
        }

        entries
            .get(&published)
            .filter(|live| live.is_usable(at))
            .map(|live| Arc::clone(&live.crl))
    }

    pub(crate) async fn current<H, P>(
        &self,
        transport: &H,
        issuer: &str,
        url: &str,
        clock: Clock,
        answers: P,
    ) -> Option<SharedCrl>
    where
        H: RevocationTransport,
        P: Fn(&CertRevocationList<'static>) -> bool,
    {
        let published = Published {
            issuer: issuer.to_string(),
            url: url.to_string(),
        };
        let in_force = match self.observed(&published, clock.now()) {
            Observed::Settled(crl) => return crl,
            Observed::Due(in_force) => in_force,
        };

        let turn = self.fetches.of(&published);
        let _alone = match (turn.try_lock(), in_force) {
            (Ok(alone), _) => alone,
            (Err(_), Some(crl)) => return Some(crl),
            (Err(_), None) => turn.lock().await,
        };
        if let Observed::Settled(crl) = self.observed(&published, clock.now()) {
            return crl;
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

        self.settle(published, candidate, now)
    }
}
