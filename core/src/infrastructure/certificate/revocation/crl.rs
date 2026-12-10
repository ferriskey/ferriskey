use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Duration, Utc};
use der::Decode;
use webpki::{CertRevocationList, OwnedCertRevocationList};
use x509_cert::crl::CertificateList;

use super::transport::RevocationTransport;

pub(crate) const MAX_CRL_BYTES: usize = 5 * 1024 * 1024;
const REFRESH_AFTER_MINUTES: i64 = 60;

pub(crate) type SharedCrl = Arc<CertRevocationList<'static>>;

#[derive(Debug, Clone)]
struct CachedCrl {
    crl: SharedCrl,
    refresh_at: DateTime<Utc>,
    expires_at: Option<DateTime<Utc>>,
}

impl CachedCrl {
    fn read(der: &[u8], at: DateTime<Utc>) -> Option<Self> {
        let list = CertificateList::from_der(der).ok()?;
        let expires_at = match list.tbs_cert_list.next_update {
            Some(next_update) => {
                let seconds = i64::try_from(next_update.to_unix_duration().as_secs()).ok()?;
                Some(DateTime::from_timestamp(seconds, 0)?)
            }
            None => None,
        };
        let crl = OwnedCertRevocationList::from_der(der).ok()?;
        let refresh_after = at + Duration::minutes(REFRESH_AFTER_MINUTES);

        Some(Self {
            crl: Arc::new(CertRevocationList::from(crl)),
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

#[derive(Debug, Default)]
pub(crate) struct CrlCache {
    entries: Mutex<HashMap<String, CachedCrl>>,
}

impl CrlCache {
    fn cached(&self, url: &str) -> Option<CachedCrl> {
        self.entries.lock().ok()?.get(url).cloned()
    }

    fn store(&self, url: &str, entry: CachedCrl) {
        if let Ok(mut entries) = self.entries.lock() {
            entries.insert(url.to_string(), entry);
        }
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

        match fetched {
            Some(entry) => {
                let crl = Arc::clone(&entry.crl);
                self.store(url, entry);
                Some(crl)
            }
            None => cached
                .filter(|entry| entry.is_usable(at))
                .map(|entry| entry.crl),
        }
    }
}
