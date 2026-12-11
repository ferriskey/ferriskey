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
}

impl<K> Default for Failures<K> {
    fn default() -> Self {
        Self {
            retry_at: Mutex::new(HashMap::new()),
        }
    }
}

impl<K: Eq + Hash> Failures<K> {
    pub(crate) fn remember(&self, source: K, at: DateTime<Utc>) {
        let Ok(mut retry_at) = self.retry_at.lock() else {
            return;
        };

        retry_at.retain(|_, retry_at| at < *retry_at);
        if retry_at.len() >= MAX_REMEMBERED_FAILURES {
            retry_at.clear();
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
