use std::collections::HashMap;
use std::hash::Hash;
use std::sync::{Arc, Mutex, Weak};

use chrono::{DateTime, Duration, Utc};

const RETRY_AFTER_SECONDS: i64 = 30;
const MAX_REMEMBERED_FAILURES: usize = 10_000;

pub(crate) type Turn = tokio::sync::Mutex<()>;

#[derive(Debug)]
pub(crate) struct Failures<K> {
    retry_at: Mutex<HashMap<K, DateTime<Utc>>>,
    capacity: usize,
}

impl<K> Default for Failures<K> {
    fn default() -> Self {
        Self::holding(MAX_REMEMBERED_FAILURES)
    }
}

impl<K> Failures<K> {
    pub(crate) fn holding(capacity: usize) -> Self {
        Self {
            retry_at: Mutex::new(HashMap::new()),
            capacity,
        }
    }
}

impl<K: Eq + Hash + Clone> Failures<K> {
    pub(crate) fn remember(&self, source: K, at: DateTime<Utc>) {
        let Ok(mut retry_at) = self.retry_at.lock() else {
            return;
        };

        if !retry_at.contains_key(&source) && retry_at.len() >= self.capacity {
            retry_at.retain(|_, retry_at| at < *retry_at);
        }
        if !retry_at.contains_key(&source) && retry_at.len() >= self.capacity {
            let soonest_over = retry_at
                .iter()
                .min_by_key(|(_, retry_at)| **retry_at)
                .map(|(source, _)| source.clone());
            if let Some(soonest_over) = soonest_over {
                retry_at.remove(&soonest_over);
            }
        }
        retry_at.insert(source, at + Duration::seconds(RETRY_AFTER_SECONDS));
    }

    pub(crate) fn holds(&self, source: &K, at: DateTime<Utc>) -> bool {
        self.retry_at
            .lock()
            .is_ok_and(|retry_at| retry_at.get(source).is_some_and(|retry_at| at < *retry_at))
    }
}

#[derive(Debug)]
pub(crate) struct Turns<K> {
    taken: Mutex<HashMap<K, Weak<Turn>>>,
}

impl<K> Default for Turns<K> {
    fn default() -> Self {
        Self {
            taken: Mutex::new(HashMap::new()),
        }
    }
}

impl<K: Eq + Hash + Clone> Turns<K> {
    pub(crate) fn of(&self, source: &K) -> Arc<Turn> {
        let Ok(mut taken) = self.taken.lock() else {
            return Arc::default();
        };
        if let Some(turn) = taken.get(source).and_then(Weak::upgrade) {
            return turn;
        }

        taken.retain(|_, turn| turn.strong_count() > 0);
        let turn = Arc::<Turn>::default();
        taken.insert(source.clone(), Arc::downgrade(&turn));
        turn
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    fn noon() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 10, 12, 0, 0)
            .single()
            .expect("date")
    }

    fn held(failures: &Failures<&'static str>, at: DateTime<Utc>) -> Vec<&'static str> {
        ["a", "b", "c"]
            .into_iter()
            .filter(|source| failures.holds(source, at))
            .collect()
    }

    #[test]
    fn a_full_memory_gives_up_the_failure_that_ends_first() {
        let failures = Failures::holding(2);
        failures.remember("a", noon());
        failures.remember("b", noon() + Duration::seconds(5));

        failures.remember("c", noon() + Duration::seconds(10));

        assert_eq!(held(&failures, noon() + Duration::seconds(11)), ["b", "c"]);
    }

    #[test]
    fn a_failure_already_remembered_takes_no_place_from_another() {
        let failures = Failures::holding(2);
        failures.remember("a", noon());
        failures.remember("b", noon() + Duration::seconds(5));

        failures.remember("a", noon() + Duration::seconds(10));

        assert_eq!(held(&failures, noon() + Duration::seconds(11)), ["a", "b"]);
        assert_eq!(held(&failures, noon() + Duration::seconds(36)), ["a"]);
    }
}
