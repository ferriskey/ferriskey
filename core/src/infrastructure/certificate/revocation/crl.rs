use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Duration, Utc};
use der::Decode;
use webpki::{CertRevocationList, OwnedCertRevocationList};
use x509_cert::crl::CertificateList;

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
        let refresh_after = at + Duration::minutes(REFRESH_AFTER_MINUTES);

        Some(Self {
            crl: Arc::new(CertRevocationList::from(crl)),
            published_at,
            refresh_at: expires_at
                .map_or(refresh_after, |expires_at| expires_at.min(refresh_after)),
            expires_at,
        })
    }

    fn is_fresh(&self, at: DateTime<Utc>) -> bool {
        at < self.refresh_at
    }

    fn is_usable(&self, at: DateTime<Utc>) -> bool {
        self.expires_at.is_none_or(|expires_at| at < expires_at)
    }
}

#[derive(Debug)]
pub(crate) struct CrlCache {
    entries: Mutex<HashMap<String, CachedCrl>>,
    capacity: usize,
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
        }
    }

    fn cached(&self, url: &str) -> Option<CachedCrl> {
        self.entries.lock().ok()?.get(url).cloned()
    }

    fn store(&self, url: &str, entry: CachedCrl) {
        let Ok(mut entries) = self.entries.lock() else {
            return;
        };

        if !entries.contains_key(url) && entries.len() >= self.capacity {
            let stalest = entries
                .iter()
                .min_by_key(|(_, cached)| cached.refresh_at)
                .map(|(url, _)| url.clone());
            if let Some(stalest) = stalest {
                entries.remove(&stalest);
            }
        }
        entries.insert(url.to_string(), entry);
    }

    pub(crate) async fn current<H: RevocationTransport>(
        &self,
        transport: &H,
        url: &str,
        at: DateTime<Utc>,
    ) -> Option<SharedCrl> {
        let cached = self.cached(url);
        if let Some(entry) = cached.as_ref().filter(|entry| entry.is_fresh(at)) {
            return Some(Arc::clone(&entry.crl));
        }

        let fetched = transport
            .get(url, MAX_CRL_BYTES)
            .await
            .ok()
            .and_then(|der| CachedCrl::read(&der, at));

        let current = match (fetched, cached) {
            (Some(fetched), Some(cached)) if fetched.published_at < cached.published_at => {
                CachedCrl {
                    refresh_at: fetched.refresh_at,
                    ..cached
                }
            }
            (Some(fetched), _) => fetched,
            (None, cached) => {
                return cached
                    .filter(|entry| entry.is_usable(at))
                    .map(|entry| entry.crl);
            }
        };
        if !current.is_usable(at) {
            return None;
        }

        let crl = Arc::clone(&current.crl);
        self.store(url, current);
        Some(crl)
    }
}
