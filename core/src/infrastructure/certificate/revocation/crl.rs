use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Duration, Utc};
use der::Decode;
use tracing::warn;
use webpki::{CertRevocationList, OwnedCertRevocationList};
use x509_cert::crl::CertificateList;

use super::CLOCK_SKEW_MINUTES;
use super::attempts::{Failures, Turns};
use super::transport::RevocationTransport;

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

        Some(
            Self {
                crl: Arc::new(CertRevocationList::from(crl)),
                published_at,
                refresh_at: at,
                expires_at,
            }
            .refreshed_no_later_than(at + Duration::minutes(REFRESH_AFTER_MINUTES)),
        )
    }

    fn refreshed_no_later_than(self, refresh_at: DateTime<Utc>) -> Self {
        Self {
            refresh_at: self
                .expires_at
                .map_or(refresh_at, |expires_at| expires_at.min(refresh_at)),
            ..self
        }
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

    fn usable(&self, published: &Published, at: DateTime<Utc>) -> Option<SharedCrl> {
        self.entries
            .lock()
            .ok()?
            .get(published)
            .filter(|entry| entry.is_usable(at))
            .map(|entry| Arc::clone(&entry.crl))
    }

    fn is_due(&self, published: &Published, at: DateTime<Utc>) -> bool {
        let fresh = self.entries.lock().is_ok_and(|entries| {
            entries
                .get(published)
                .is_some_and(|entry| entry.is_fresh(at))
        });

        !fresh && !self.failures.holds(published, at)
    }

    fn settle(
        &self,
        published: Published,
        candidate: Option<CachedCrl>,
        at: DateTime<Utc>,
    ) -> Option<SharedCrl> {
        let Ok(mut entries) = self.entries.lock() else {
            return candidate.map(|candidate| candidate.crl);
        };

        let kept = match (candidate, entries.get(&published)) {
            (Some(candidate), Some(live)) if candidate.published_at < live.published_at => {
                live.clone().refreshed_no_later_than(candidate.refresh_at)
            }
            (Some(candidate), _) => candidate,
            (None, live) => {
                return live
                    .filter(|live| live.is_usable(at))
                    .map(|live| Arc::clone(&live.crl));
            }
        };

        if !entries.contains_key(&published) && entries.len() >= self.capacity {
            let stalest = entries
                .iter()
                .min_by_key(|(_, cached)| cached.refresh_at)
                .map(|(published, _)| published.clone());
            if let Some(stalest) = stalest {
                entries.remove(&stalest);
            }
        }
        let crl = kept.is_usable(at).then(|| Arc::clone(&kept.crl));
        entries.insert(published, kept);
        crl
    }

    pub(crate) async fn current<H, P>(
        &self,
        transport: &H,
        issuer: &str,
        url: &str,
        at: DateTime<Utc>,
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
        if !self.is_due(&published, at) {
            return self.usable(&published, at);
        }

        let turn = self.fetches.of(&published);
        let _alone = match turn.try_lock() {
            Ok(alone) => alone,
            Err(_) => match self.usable(&published, at) {
                Some(crl) => return Some(crl),
                None => turn.lock().await,
            },
        };
        if !self.is_due(&published, at) {
            return self.usable(&published, at);
        }

        let candidate = match transport.get(url, MAX_CRL_BYTES).await {
            Ok(der) => CachedCrl::read(&der, at)
                .filter(|candidate| candidate.is_in_force(at) && answers(&candidate.crl))
                .or_else(|| {
                    warn!(crl.url = url, "the fetched crl could not be used");
                    None
                }),
            Err(error) => {
                warn!(crl.url = url, %error, "the crl could not be fetched");
                None
            }
        };
        if candidate.is_none() {
            self.failures.remember(published.clone(), at);
        }

        self.settle(published, candidate, at)
    }
}
