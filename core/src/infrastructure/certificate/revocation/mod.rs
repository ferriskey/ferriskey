pub(crate) mod attempts;
pub mod crl;
pub mod ocsp;
pub mod transport;

use chrono::{DateTime, TimeDelta, Utc};
use tokio::time::Instant;

pub(crate) const CLOCK_SKEW_MINUTES: i64 = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RevocationStatus {
    Good,
    Revoked,
    Unknown,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Clock {
    started_at: DateTime<Utc>,
    started: Instant,
}

impl Clock {
    pub(crate) fn starting_at(at: DateTime<Utc>) -> Self {
        Self {
            started_at: at,
            started: Instant::now(),
        }
    }

    pub(crate) fn now(&self) -> DateTime<Utc> {
        TimeDelta::from_std(self.started.elapsed())
            .ok()
            .and_then(|waited| self.started_at.checked_add_signed(waited))
            .unwrap_or(self.started_at)
    }
}

pub(crate) fn without_query(url: &str) -> &str {
    url.split(['?', '#']).next().unwrap_or(url)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use chrono::TimeZone;

    use super::*;

    #[test]
    fn a_logged_address_carries_no_query_and_no_fragment() {
        for (url, logged) in [
            ("http://pki.example/ca.crl", "http://pki.example/ca.crl"),
            (
                "https://pki.example/ca.crl?token=secret",
                "https://pki.example/ca.crl",
            ),
            (
                "https://ocsp.example/?key=secret#fragment",
                "https://ocsp.example/",
            ),
            ("https://ocsp.example/#key=secret", "https://ocsp.example/"),
        ] {
            assert_eq!(without_query(url), logged);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_clock_tells_the_time_that_passed_since_it_started() {
        let noon = Utc
            .with_ymd_and_hms(2026, 12, 10, 12, 0, 0)
            .single()
            .expect("date");
        let clock = Clock::starting_at(noon);
        assert_eq!(clock.now(), noon);

        tokio::time::sleep(Duration::from_secs(10)).await;

        assert_eq!(clock.now(), noon + TimeDelta::seconds(10));
    }
}
