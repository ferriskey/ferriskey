use std::collections::HashMap;
use std::fmt::Write as _;
use std::hash::Hash;
use std::net::{IpAddr, Ipv6Addr};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use uuid::Uuid;

pub const DEFAULT_REQUESTS_PER_MINUTE: u32 = 10;
pub const CIMD_FETCHES_PER_MINUTE: u32 = 30;
pub const REALM_REGISTRATIONS_PER_HOUR: u32 = 60;
pub const CLIENT_AUTH_FAILURES_PER_MINUTE: u32 = 10;
pub const LOGIN_THROTTLE_FAILURE_THRESHOLD: u32 = 5;
pub const LOGIN_THROTTLE_BASE_DELAY_SECONDS: u64 = 2;
pub const LOGIN_THROTTLE_MAX_DELAY_SECONDS: u64 = 300;
pub const LOGIN_THROTTLE_MAX_DELAY_LIMIT_SECONDS: u64 = 86_400;
pub const LOGIN_THROTTLE_WINDOW_SECONDS: u64 = 900;
pub const LOGIN_THROTTLE_MAX_WINDOW_SECONDS: u64 = 604_800;
pub const MAX_TRACKED_ADDRESSES: usize = 10_000;
pub const MAX_TRACKED_REALMS: usize = 10_000;
const REALM_BUDGET_WINDOW: Duration = Duration::from_secs(60 * 60);
const SATURATION_SWEEP_COOLDOWN: Duration = Duration::from_secs(1);

fn rate_limit_key(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V4(v4) => IpAddr::V4(v4),
        IpAddr::V6(v6) => {
            let mut octets = v6.octets();
            octets[8..].fill(0);
            IpAddr::V6(Ipv6Addr::from(octets))
        }
    }
}

/// Returns the lowercase hex SHA-256 hash of the canonical source IP bucket
/// (exact IPv4 after unmapping IPv4-mapped IPv6, or `/64` prefix for IPv6).
pub fn canonical_ip_hash(raw: &str) -> Option<String> {
    let ip: IpAddr = raw.parse().ok()?;
    let key = rate_limit_key(ip);
    let digest = Sha256::digest(key.to_string().as_bytes());
    let mut out = String::with_capacity(64);
    for byte in digest {
        let _ = write!(out, "{byte:02x}");
    }
    Some(out)
}

/// Rounds a cooldown duration up to whole seconds for the HTTP `Retry-After`
/// header, never returning zero.
pub fn retry_after_seconds(delay: Duration) -> u32 {
    let secs = delay
        .as_secs()
        .saturating_add(u64::from(delay.subsec_nanos() > 0));
    u32::try_from(secs.max(1)).unwrap_or(u32::MAX)
}

#[derive(Debug, Clone, Copy)]
struct Bucket {
    tokens: f64,
    refilled_at: Instant,
}

#[derive(Debug)]
pub struct KeyedRateLimiter<K> {
    capacity: f64,
    refill_per_second: f64,
    max_tracked: usize,
    buckets: Mutex<HashMap<K, Bucket>>,
}

impl<K: Eq + Hash + Clone> KeyedRateLimiter<K> {
    pub fn with_limits(requests_per_minute: u32, max_tracked: usize) -> Self {
        let capacity = f64::from(requests_per_minute.max(1));
        Self {
            capacity,
            refill_per_second: capacity / 60.0,
            max_tracked: max_tracked.max(1),
            buckets: Mutex::new(HashMap::new()),
        }
    }

    pub fn spend_at(&self, key: K, now: Instant) -> bool {
        let Ok(mut buckets) = self.buckets.lock() else {
            return false;
        };

        if !buckets.contains_key(&key)
            && buckets.len() >= self.max_tracked
            && !self.make_room(&mut buckets, now)
        {
            return true;
        }

        let bucket = buckets.entry(key).or_insert(Bucket {
            tokens: self.capacity,
            refilled_at: now,
        });
        self.refill(bucket, now);

        if bucket.tokens < 1.0 {
            return false;
        }

        bucket.tokens -= 1.0;
        true
    }

    pub fn has_budget_at(&self, key: &K, now: Instant) -> bool {
        let Ok(buckets) = self.buckets.lock() else {
            return false;
        };
        let Some(bucket) = buckets.get(key) else {
            return true;
        };

        self.has_token(bucket, now)
    }

    fn has_token(&self, bucket: &Bucket, now: Instant) -> bool {
        let mut bucket = *bucket;
        self.refill(&mut bucket, now);
        bucket.tokens >= 1.0
    }

    fn refill(&self, bucket: &mut Bucket, now: Instant) {
        let elapsed = now.saturating_duration_since(bucket.refilled_at);
        bucket.tokens =
            (bucket.tokens + elapsed.as_secs_f64() * self.refill_per_second).min(self.capacity);
        bucket.refilled_at = now;
    }

    fn make_room(&self, buckets: &mut HashMap<K, Bucket>, now: Instant) -> bool {
        let full_again = Duration::from_secs_f64(self.capacity / self.refill_per_second);
        buckets.retain(|_, bucket| now.saturating_duration_since(bucket.refilled_at) < full_again);

        if buckets.len() < self.max_tracked {
            return true;
        }

        let stalest = buckets
            .iter()
            .filter(|(_, bucket)| self.has_token(bucket, now))
            .min_by_key(|(_, bucket)| bucket.refilled_at)
            .map(|(key, _)| key.clone());

        match stalest {
            Some(key) => {
                buckets.remove(&key);
                true
            }
            None => false,
        }
    }

    #[cfg(test)]
    fn tracked(&self) -> usize {
        self.buckets.lock().map(|b| b.len()).unwrap_or(0)
    }
}

#[derive(Debug)]
pub struct IpRateLimiter {
    inner: KeyedRateLimiter<IpAddr>,
}

impl IpRateLimiter {
    pub fn per_minute(requests: u32) -> Self {
        Self::with_limits(requests, MAX_TRACKED_ADDRESSES)
    }

    pub fn with_limits(requests_per_minute: u32, max_tracked: usize) -> Self {
        Self {
            inner: KeyedRateLimiter::with_limits(requests_per_minute, max_tracked),
        }
    }

    pub fn allow(&self, ip: IpAddr) -> bool {
        self.allow_at(ip, Instant::now())
    }

    fn allow_at(&self, ip: IpAddr, now: Instant) -> bool {
        self.inner.spend_at(rate_limit_key(ip), now)
    }

    #[cfg(test)]
    fn tracked(&self) -> usize {
        self.inner.tracked()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ThrottleKey {
    ip: IpAddr,
    identity: [u8; 32],
}

impl ThrottleKey {
    pub fn new(ip: IpAddr, realm: &str, client_id: &str) -> Self {
        let mut digest = Sha256::new();
        for part in [realm, client_id] {
            digest.update((part.len() as u64).to_be_bytes());
            digest.update(part.as_bytes());
        }

        Self {
            ip: rate_limit_key(ip),
            identity: digest.finalize().into(),
        }
    }
}

#[derive(Debug)]
pub struct ClientAuthThrottle {
    failures: KeyedRateLimiter<ThrottleKey>,
}

impl ClientAuthThrottle {
    pub fn per_minute(failures: u32) -> Self {
        Self::with_limits(failures, MAX_TRACKED_ADDRESSES)
    }

    pub fn with_limits(failures_per_minute: u32, max_tracked: usize) -> Self {
        Self {
            failures: KeyedRateLimiter::with_limits(failures_per_minute, max_tracked),
        }
    }

    pub fn reserve(&self, key: ThrottleKey) -> Option<ClientAuthAttempt<'_>> {
        self.reserve_at(key, Instant::now())
    }

    fn reserve_at(&self, key: ThrottleKey, now: Instant) -> Option<ClientAuthAttempt<'_>> {
        self.failures
            .has_budget_at(&key, now)
            .then_some(ClientAuthAttempt {
                throttle: self,
                key,
            })
    }

    #[cfg(test)]
    fn tracked(&self) -> usize {
        self.failures.tracked()
    }
}

#[must_use]
#[derive(Debug)]
pub struct ClientAuthAttempt<'a> {
    throttle: &'a ClientAuthThrottle,
    key: ThrottleKey,
}

impl ClientAuthAttempt<'_> {
    pub fn failed(self) {
        self.failed_at(Instant::now());
    }

    fn failed_at(self, now: Instant) {
        self.throttle.failures.spend_at(self.key, now);
    }
}

/// Configuration for [`LoginThrottle`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoginThrottleConfig {
    /// Failed authentication attempts from a single IP (or IPv6 `/64`) before
    /// progressive cooldowns begin.
    pub failure_threshold: u32,
    /// Initial cooldown applied on the `failure_threshold`-th failure. Each
    /// subsequent failure within [`Self::window`] doubles the delay up to
    /// [`Self::max_delay`].
    pub base_delay: Duration,
    /// Upper bound on the progressive cooldown between attempts from one IP.
    pub max_delay: Duration,
    /// Quiet period after the last failure after which an IP's failure counter
    /// expires and resets to zero.
    pub window: Duration,
    /// Upper bound on concurrently tracked IP entries.
    pub max_tracked: usize,
}

impl Default for LoginThrottleConfig {
    fn default() -> Self {
        Self {
            failure_threshold: LOGIN_THROTTLE_FAILURE_THRESHOLD,
            base_delay: Duration::from_secs(LOGIN_THROTTLE_BASE_DELAY_SECONDS),
            max_delay: Duration::from_secs(LOGIN_THROTTLE_MAX_DELAY_SECONDS),
            window: Duration::from_secs(LOGIN_THROTTLE_WINDOW_SECONDS),
            max_tracked: MAX_TRACKED_ADDRESSES,
        }
    }
}

/// Result returned when a [`LoginAttempt`] records a failed authentication.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoginFailureOutcome {
    /// `Some(delay)` when this failure engaged or extended a progressive
    /// cooldown for the source IP.
    pub cooldown: Option<Duration>,
    /// `true` when the source IP had already reached the per-IP failure
    /// threshold before this failure. Callers use this to avoid letting an
    /// already-throttled IP keep incrementing a victim user's lockout counter.
    pub already_throttled: bool,
}

#[derive(Debug, Clone, Copy, Default)]
struct LoginFailureEntry {
    failures: u32,
    in_flight: u32,
    last_failure_at: Option<Instant>,
    blocked_until: Option<Instant>,
}

impl LoginFailureEntry {
    fn is_blocked(&self, now: Instant) -> bool {
        self.blocked_until.is_some_and(|until| until > now)
    }

    fn is_expired(&self, now: Instant, window: Duration) -> bool {
        self.last_failure_at
            .is_some_and(|last| now.saturating_duration_since(last) >= window)
    }

    fn clear_history(&mut self) {
        self.failures = 0;
        self.last_failure_at = None;
        self.blocked_until = None;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AttemptTarget {
    Entry(IpAddr),
    Overflow(IpAddr),
}

#[derive(Debug)]
struct LoginThrottleState {
    entries: HashMap<IpAddr, LoginFailureEntry>,
    overflow: LoginFailureEntry,
    overflow_in_flight: HashMap<IpAddr, u32>,
    overflow_cooldowns: HashMap<IpAddr, Instant>,
    overflow_cooldowns_dropped_until: Option<Instant>,
    last_sweep_at: Option<Instant>,
    #[cfg(test)]
    sweep_count: usize,
}

/// Per-IP progressive login failure throttle placed in front of per-user
/// account lockout.
///
/// Counts both known-user and unknown-username failures per IP (exact IPv4,
/// `/64` prefix for IPv6, canonicalizing IPv4-mapped IPv6 addresses). Each
/// request atomically reserves an in-flight slot before credential verification
/// starts, capping concurrent attempts at `failure_threshold` before cooldown
/// engages and at a single in-flight probe after each cooldown expires.
///
/// Once an IP reaches `failure_threshold` failures within `window`, subsequent
/// attempts are rejected with a progressive exponential cooldown
/// (`base_delay * 2^n`, capped at `max_delay`) before password verification or
/// per-user lockout updates run. When the bounded address table is saturated
/// with active/blocked entries, new addresses fail closed through a bounded
/// overflow bucket and full table sweeps are amortized.
///
/// Successful logins never clear an IP's failure history so an attacker holding
/// a low-privilege account cannot reset their own throttle between guesses.
#[derive(Debug)]
pub struct LoginThrottle {
    config: LoginThrottleConfig,
    state: Mutex<LoginThrottleState>,
}

impl Default for LoginThrottle {
    fn default() -> Self {
        Self::new(LoginThrottleConfig::default())
    }
}

impl LoginThrottle {
    pub fn new(config: LoginThrottleConfig) -> Self {
        let max_delay_limit = Duration::from_secs(LOGIN_THROTTLE_MAX_DELAY_LIMIT_SECONDS);
        let max_window_limit = Duration::from_secs(LOGIN_THROTTLE_MAX_WINDOW_SECONDS);
        let base_delay = config
            .base_delay
            .clamp(Duration::from_millis(1), max_delay_limit);
        let max_delay = config.max_delay.clamp(base_delay, max_delay_limit);
        let window = config.window.clamp(max_delay, max_window_limit);
        Self {
            config: LoginThrottleConfig {
                failure_threshold: config.failure_threshold.max(1),
                base_delay,
                max_delay,
                window,
                max_tracked: config.max_tracked.max(1),
            },
            state: Mutex::new(LoginThrottleState {
                entries: HashMap::new(),
                overflow: LoginFailureEntry::default(),
                overflow_in_flight: HashMap::new(),
                overflow_cooldowns: HashMap::new(),
                overflow_cooldowns_dropped_until: None,
                last_sweep_at: None,
                #[cfg(test)]
                sweep_count: 0,
            }),
        }
    }

    pub fn config(&self) -> LoginThrottleConfig {
        self.config
    }

    /// Maximum per-user lockout increments a single source IP may contribute in
    /// one lockout cycle. Always strictly less than `lockout_threshold` so a
    /// single source IP can never lock an account out on its own, even across
    /// IP-throttle windows, restarts, or replicas, while two distinct IPs can
    /// still reach default lockout thresholds (`5 + 5 = 10`).
    ///
    /// Returns `0` when `lockout_threshold <= 1` (requiring at least two
    /// distinct source IPs to trigger a lock).
    pub fn max_lockout_attempts_per_source(&self, lockout_threshold: i32) -> i32 {
        if lockout_threshold <= 1 {
            return 0;
        }
        let ip_cap = i32::try_from(self.config.failure_threshold).unwrap_or(i32::MAX);
        (lockout_threshold - 1).min(ip_cap)
    }

    pub fn failed_login_source(
        &self,
        ip_address: Option<&str>,
        lockout_threshold: i32,
    ) -> Option<crate::domain::user::ports::FailedLoginSource> {
        let ip_hash = ip_address.and_then(canonical_ip_hash)?;
        Some(crate::domain::user::ports::FailedLoginSource {
            ip_hash,
            max_attempts_per_source: self.max_lockout_attempts_per_source(lockout_threshold),
        })
    }

    /// Read-only check used to reject already-throttled requests early before
    /// opening audit/observability flows or touching the database.
    ///
    /// When `ip` is `None` or cannot be parsed as an IP address, returns
    /// `Ok(())` so in-process callers without peer metadata are not pooled into
    /// a single global bucket.
    pub fn check_str(&self, ip: Option<&str>) -> Result<(), Duration> {
        let Some(ip) = ip.and_then(|raw| raw.parse::<IpAddr>().ok()) else {
            return Ok(());
        };
        self.check_at(ip, Instant::now())
    }

    pub fn check(&self, ip: IpAddr) -> Result<(), Duration> {
        self.check_at(ip, Instant::now())
    }

    fn check_at(&self, ip: IpAddr, now: Instant) -> Result<(), Duration> {
        let key = rate_limit_key(ip);
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        if let Some(entry) = state.entries.get(&key) {
            return self.check_entry(entry, now);
        }
        if state.overflow_in_flight.contains_key(&key) {
            return self.check_entry(&state.overflow, now);
        }
        if let Some(&until) = state.overflow_cooldowns.get(&key)
            && until > now
        {
            return Err(until.saturating_duration_since(now));
        }
        if let Some(until) = state.overflow_cooldowns_dropped_until
            && until > now
        {
            return Err(until.saturating_duration_since(now));
        }
        if state.entries.len() >= self.config.max_tracked {
            let sweep_allowed = state
                .last_sweep_at
                .is_none_or(|t| now.saturating_duration_since(t) >= SATURATION_SWEEP_COOLDOWN);
            if sweep_allowed {
                if self.has_reclaimable_entry(&state.entries, now) {
                    return Ok(());
                }
                state.last_sweep_at = Some(now);
            }
            return self.check_entry(&state.overflow, now);
        }
        Ok(())
    }

    /// Reserves a login attempt for a parsed IP string, or returns `Ok(None)`
    /// when no valid IP address is available.
    pub fn reserve_str(&self, ip: Option<&str>) -> Result<Option<LoginAttempt<'_>>, Duration> {
        let Some(ip) = ip.and_then(|raw| raw.parse::<IpAddr>().ok()) else {
            return Ok(None);
        };
        self.reserve(ip).map(Some)
    }

    /// Admits an authentication attempt from `ip` or returns the remaining
    /// cooldown duration when `ip` is currently throttled.
    pub fn reserve(&self, ip: IpAddr) -> Result<LoginAttempt<'_>, Duration> {
        self.reserve_at(ip, Instant::now())
    }

    fn reserve_at(&self, ip: IpAddr, now: Instant) -> Result<LoginAttempt<'_>, Duration> {
        let key = rate_limit_key(ip);
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        if let Some(entry) = state.entries.get_mut(&key) {
            self.reserve_entry(entry, now)?;
            return Ok(LoginAttempt {
                throttle: self,
                target: AttemptTarget::Entry(key),
                completed: false,
            });
        }

        // Keep an IP that already holds an active overflow reservation on the
        // overflow bucket until that reservation completes, even if a table
        // slot opens concurrently, so the IP cannot create a duplicate fresh
        // entry in `entries`.
        if state.overflow_in_flight.contains_key(&key) {
            self.reserve_entry(&mut state.overflow, now)?;
            let count = state.overflow_in_flight.entry(key).or_insert(0);
            *count = count.saturating_add(1);
            return Ok(LoginAttempt {
                throttle: self,
                target: AttemptTarget::Overflow(key),
                completed: false,
            });
        }

        if let Some(&until) = state.overflow_cooldowns.get(&key) {
            if until > now {
                return Err(until.saturating_duration_since(now));
            }
            state.overflow_cooldowns.remove(&key);
        }

        if let Some(until) = state.overflow_cooldowns_dropped_until {
            if until > now {
                return Err(until.saturating_duration_since(now));
            }
            state.overflow_cooldowns_dropped_until = None;
        }

        let has_slot = if state.entries.len() < self.config.max_tracked {
            true
        } else {
            let sweep_allowed = state
                .last_sweep_at
                .is_none_or(|t| now.saturating_duration_since(t) >= SATURATION_SWEEP_COOLDOWN);
            if sweep_allowed {
                state.last_sweep_at = Some(now);
                #[cfg(test)]
                {
                    state.sweep_count += 1;
                }
                self.make_room(&mut state.entries, now)
            } else {
                false
            }
        };

        if has_slot {
            state.entries.insert(
                key,
                LoginFailureEntry {
                    failures: 0,
                    in_flight: 1,
                    last_failure_at: None,
                    blocked_until: None,
                },
            );
            return Ok(LoginAttempt {
                throttle: self,
                target: AttemptTarget::Entry(key),
                completed: false,
            });
        }

        // Table is saturated with active/blocked entries (or within the sweep
        // cooldown window): fail closed through the bounded overflow bucket so
        // untracked IPs cannot bypass throttling.
        self.reserve_entry(&mut state.overflow, now)?;
        let count = state.overflow_in_flight.entry(key).or_insert(0);
        *count = count.saturating_add(1);
        Ok(LoginAttempt {
            throttle: self,
            target: AttemptTarget::Overflow(key),
            completed: false,
        })
    }

    fn check_entry(&self, entry: &LoginFailureEntry, now: Instant) -> Result<(), Duration> {
        if entry.is_expired(now, self.config.window) {
            return Ok(());
        }
        if let Some(until) = entry.blocked_until
            && until > now
        {
            return Err(until.saturating_duration_since(now));
        }
        if entry.failures >= self.config.failure_threshold {
            if entry.in_flight > 0 {
                return Err(self
                    .delay_for_failures(entry.failures)
                    .unwrap_or(self.config.base_delay));
            }
        } else if entry.failures.saturating_add(entry.in_flight) >= self.config.failure_threshold {
            return Err(self.config.base_delay);
        }
        Ok(())
    }

    fn reserve_entry(&self, entry: &mut LoginFailureEntry, now: Instant) -> Result<(), Duration> {
        if entry.is_expired(now, self.config.window) {
            entry.clear_history();
        }
        self.check_entry(entry, now)?;
        entry.in_flight = entry.in_flight.saturating_add(1);
        Ok(())
    }

    fn fail_entry(&self, entry: &mut LoginFailureEntry, now: Instant) -> LoginFailureOutcome {
        entry.in_flight = entry.in_flight.saturating_sub(1);
        if entry.is_expired(now, self.config.window) {
            entry.clear_history();
        }

        let already_throttled = entry.failures >= self.config.failure_threshold;
        entry.failures = entry.failures.saturating_add(1);
        entry.last_failure_at = Some(now);
        let cooldown = self.delay_for_failures(entry.failures);
        if let Some(delay) = cooldown {
            entry.blocked_until = now.checked_add(delay);
        }

        LoginFailureOutcome {
            cooldown,
            already_throttled,
        }
    }

    fn record_failure_at(&self, target: AttemptTarget, now: Instant) -> LoginFailureOutcome {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        match target {
            AttemptTarget::Entry(key) => {
                if let Some(entry) = state.entries.get_mut(&key) {
                    self.fail_entry(entry, now)
                } else {
                    self.fail_entry(&mut state.overflow, now)
                }
            }
            AttemptTarget::Overflow(key) => {
                Self::release_overflow_key(&mut state.overflow_in_flight, key);
                let outcome = self.fail_entry(&mut state.overflow, now);
                if let Some(until) = state.overflow.blocked_until
                    && until > now
                {
                    Self::record_overflow_cooldown(
                        &mut state,
                        self.config.max_tracked,
                        key,
                        until,
                        now,
                    );
                }
                outcome
            }
        }
    }

    fn release_in_flight(&self, target: AttemptTarget) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        match target {
            AttemptTarget::Entry(key) => {
                if let Some(entry) = state.entries.get_mut(&key) {
                    entry.in_flight = entry.in_flight.saturating_sub(1);
                    if entry.in_flight == 0 && entry.failures == 0 {
                        state.entries.remove(&key);
                    }
                }
            }
            AttemptTarget::Overflow(key) => {
                Self::release_overflow_key(&mut state.overflow_in_flight, key);
                state.overflow.in_flight = state.overflow.in_flight.saturating_sub(1);
            }
        }
    }

    fn release_overflow_key(overflow_in_flight: &mut HashMap<IpAddr, u32>, key: IpAddr) {
        if let Some(count) = overflow_in_flight.get_mut(&key) {
            if *count <= 1 {
                overflow_in_flight.remove(&key);
            } else {
                *count -= 1;
            }
        }
    }

    fn delay_for_failures(&self, failures: u32) -> Option<Duration> {
        let excess = failures.checked_sub(self.config.failure_threshold)?;
        let shift = excess.min(30);
        let multiplier = 1u64 << shift;
        let base_ms = u64::try_from(self.config.base_delay.as_millis()).unwrap_or(u64::MAX);
        let max_ms = u64::try_from(self.config.max_delay.as_millis()).unwrap_or(u64::MAX);
        let delay_ms = base_ms.saturating_mul(multiplier).min(max_ms);
        Some(Duration::from_millis(delay_ms))
    }

    fn record_overflow_cooldown(
        state: &mut LoginThrottleState,
        max_tracked: usize,
        key: IpAddr,
        until: Instant,
        now: Instant,
    ) {
        if let Some(existing) = state.overflow_cooldowns.get_mut(&key) {
            if until > *existing {
                *existing = until;
            }
            return;
        }
        if state.overflow_cooldowns.len() >= max_tracked {
            state
                .overflow_cooldowns
                .retain(|_, existing| *existing > now);
        }
        if state.overflow_cooldowns.len() < max_tracked {
            state.overflow_cooldowns.insert(key, until);
        } else {
            let next_until = state
                .overflow_cooldowns_dropped_until
                .map_or(until, |existing| existing.max(until));
            state.overflow_cooldowns_dropped_until = Some(next_until);
        }
    }

    fn has_reclaimable_entry(
        &self,
        entries: &HashMap<IpAddr, LoginFailureEntry>,
        now: Instant,
    ) -> bool {
        let window = self.config.window;
        entries.values().any(|entry| {
            entry.in_flight == 0 && (entry.is_expired(now, window) || !entry.is_blocked(now))
        })
    }

    fn make_room(&self, entries: &mut HashMap<IpAddr, LoginFailureEntry>, now: Instant) -> bool {
        let window = self.config.window;
        entries.retain(|_, entry| entry.in_flight > 0 || !entry.is_expired(now, window));

        if entries.len() < self.config.max_tracked {
            return true;
        }

        let threshold = self.config.failure_threshold;
        let victim = entries
            .iter()
            .filter(|(_, entry)| entry.in_flight == 0 && !entry.is_blocked(now))
            .min_by_key(|(_, entry)| (entry.failures >= threshold, entry.last_failure_at))
            .map(|(key, _)| *key);

        match victim {
            Some(key) => {
                entries.remove(&key);
                true
            }
            None => false,
        }
    }

    #[cfg(test)]
    fn tracked(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .entries
            .len()
    }

    #[cfg(test)]
    fn sweep_count(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .sweep_count
    }

    #[cfg(test)]
    fn overflow_in_flight_count(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .overflow_in_flight
            .len()
    }
}

#[must_use]
#[derive(Debug)]
pub struct LoginAttempt<'a> {
    throttle: &'a LoginThrottle,
    target: AttemptTarget,
    completed: bool,
}

impl LoginAttempt<'_> {
    pub fn failed(self) -> LoginFailureOutcome {
        self.failed_at(Instant::now())
    }

    fn failed_at(mut self, now: Instant) -> LoginFailureOutcome {
        self.completed = true;
        self.throttle.record_failure_at(self.target, now)
    }
}

impl Drop for LoginAttempt<'_> {
    fn drop(&mut self) {
        if !self.completed {
            self.throttle.release_in_flight(self.target);
        }
    }
}

#[derive(Debug)]
pub struct RealmBudget {
    limit: u32,
    window: Duration,
    max_tracked: usize,
    windows: Mutex<HashMap<Uuid, (Instant, u32)>>,
}

impl RealmBudget {
    pub fn per_hour(limit: u32) -> Self {
        Self::with_limits(limit, REALM_BUDGET_WINDOW, MAX_TRACKED_REALMS)
    }

    pub fn with_limits(limit: u32, window: Duration, max_tracked: usize) -> Self {
        Self {
            limit: limit.max(1),
            window,
            max_tracked: max_tracked.max(1),
            windows: Mutex::new(HashMap::new()),
        }
    }

    pub fn allow(&self, realm: Uuid) -> bool {
        self.allow_at(realm, Instant::now())
    }

    fn allow_at(&self, realm: Uuid, now: Instant) -> bool {
        let Ok(mut windows) = self.windows.lock() else {
            return false;
        };

        if !windows.contains_key(&realm) && windows.len() >= self.max_tracked {
            let window = self.window;
            windows.retain(|_, (started, _)| now.saturating_duration_since(*started) < window);
            if windows.len() >= self.max_tracked {
                return false;
            }
        }

        let entry = windows.entry(realm).or_insert((now, 0));
        if now.saturating_duration_since(entry.0) >= self.window {
            *entry = (now, 0);
        }

        if entry.1 >= self.limit {
            return false;
        }

        entry.1 += 1;
        true
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::*;

    fn ip(last: u8) -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(203, 0, 113, last))
    }

    #[test]
    fn requests_beyond_the_burst_are_refused() {
        let limiter = IpRateLimiter::per_minute(10);
        let now = Instant::now();

        for _ in 0..10 {
            assert!(limiter.allow_at(ip(1), now));
        }
        assert!(!limiter.allow_at(ip(1), now));
    }

    #[test]
    fn each_address_has_its_own_bucket() {
        let limiter = IpRateLimiter::per_minute(1);
        let now = Instant::now();

        assert!(limiter.allow_at(ip(1), now));
        assert!(!limiter.allow_at(ip(1), now));
        assert!(limiter.allow_at(ip(2), now));
    }

    #[test]
    fn tokens_come_back_over_time() {
        let limiter = IpRateLimiter::per_minute(6);
        let now = Instant::now();

        for _ in 0..6 {
            assert!(limiter.allow_at(ip(1), now));
        }
        assert!(!limiter.allow_at(ip(1), now));
        assert!(limiter.allow_at(ip(1), now + Duration::from_secs(10)));
    }

    #[test]
    fn the_table_never_outgrows_its_bound() {
        let limiter = IpRateLimiter::with_limits(10, 3);
        let now = Instant::now();

        for last in 1..=20 {
            limiter.allow_at(ip(last), now);
        }

        assert!(limiter.tracked() <= 3);
    }

    #[test]
    fn ipv6_addresses_share_a_bucket_per_64() {
        let limiter = IpRateLimiter::per_minute(1);
        let now = Instant::now();
        let first: IpAddr = "2001:4860:4860:1:aaaa::1".parse().expect("must parse");
        let same_64: IpAddr = "2001:4860:4860:1:bbbb::2".parse().expect("must parse");
        let other_64: IpAddr = "2001:4860:4860:2::1".parse().expect("must parse");

        assert!(limiter.allow_at(first, now));
        assert!(!limiter.allow_at(same_64, now));
        assert!(limiter.allow_at(other_64, now));
        assert_eq!(limiter.tracked(), 2);
    }

    #[test]
    fn ipv4_addresses_are_not_merged() {
        let limiter = IpRateLimiter::per_minute(1);
        let now = Instant::now();

        assert!(limiter.allow_at(ip(1), now));
        assert!(limiter.allow_at(ip(2), now));
    }

    #[test]
    fn a_realm_budget_is_spent_across_all_callers() {
        let budget = RealmBudget::per_hour(3);
        let realm = Uuid::new_v4();
        let now = Instant::now();

        for _ in 0..3 {
            assert!(budget.allow_at(realm, now));
        }
        assert!(!budget.allow_at(realm, now));
        assert!(budget.allow_at(Uuid::new_v4(), now));
    }

    #[test]
    fn a_realm_budget_resets_after_its_window() {
        let budget = RealmBudget::per_hour(1);
        let realm = Uuid::new_v4();
        let now = Instant::now();

        assert!(budget.allow_at(realm, now));
        assert!(!budget.allow_at(realm, now + Duration::from_secs(60)));
        assert!(budget.allow_at(realm, now + REALM_BUDGET_WINDOW));
    }

    #[test]
    fn the_realm_table_never_outgrows_its_bound() {
        let budget = RealmBudget::with_limits(5, Duration::from_secs(60), 2);
        let now = Instant::now();

        assert!(budget.allow_at(Uuid::new_v4(), now));
        assert!(budget.allow_at(Uuid::new_v4(), now));
        assert!(!budget.allow_at(Uuid::new_v4(), now));
        assert!(budget.allow_at(Uuid::new_v4(), now + Duration::from_secs(61)));
    }

    fn key(ip: IpAddr, realm: &str, client_id: &str) -> ThrottleKey {
        ThrottleKey::new(ip, realm, client_id)
    }

    #[test]
    fn requests_that_do_not_fail_leave_no_trace() {
        let throttle = ClientAuthThrottle::per_minute(3);
        let now = Instant::now();

        for host in 1..=50u8 {
            let attempt = throttle
                .reserve_at(key(ip(host), "master", "console"), now)
                .expect("a fresh address may try");
            drop(attempt);
        }

        assert_eq!(throttle.tracked(), 0);
    }

    #[test]
    fn requests_in_flight_never_exhaust_the_budget() {
        let throttle = ClientAuthThrottle::per_minute(3);
        let now = Instant::now();

        let in_flight: Vec<_> = (0..50)
            .map(|_| {
                throttle
                    .reserve_at(key(ip(10), "master", "console"), now)
                    .expect("requests that have not failed are not throttled")
            })
            .collect();

        assert_eq!(in_flight.len(), 50);
        assert_eq!(throttle.tracked(), 0);
    }

    #[test]
    fn failed_attempts_block_the_client_until_the_window_refills() {
        let throttle = ClientAuthThrottle::per_minute(3);
        let now = Instant::now();
        let blocked = key(ip(8), "master", "console");

        for _ in 0..3 {
            throttle
                .reserve_at(blocked.clone(), now)
                .expect("under the budget")
                .failed_at(now);
        }

        assert!(throttle.reserve_at(blocked.clone(), now).is_none());
        assert!(
            throttle
                .reserve_at(blocked.clone(), now + Duration::from_secs(10))
                .is_none()
        );
        assert!(
            throttle
                .reserve_at(blocked, now + Duration::from_secs(21))
                .is_some()
        );
        assert_eq!(throttle.tracked(), 1, "only keys with failures are tracked");
    }

    #[test]
    fn failures_of_one_client_do_not_throttle_another_client_behind_the_same_address() {
        let throttle = ClientAuthThrottle::per_minute(2);
        let now = Instant::now();
        let shared = ip(20);

        for _ in 0..2 {
            throttle
                .reserve_at(key(shared, "master", "guessed"), now)
                .expect("under the budget")
                .failed_at(now);
        }

        assert!(
            throttle
                .reserve_at(key(shared, "master", "guessed"), now)
                .is_none()
        );
        assert!(
            throttle
                .reserve_at(key(shared, "master", "console"), now)
                .is_some()
        );
        assert!(
            throttle
                .reserve_at(key(shared, "other", "guessed"), now)
                .is_some()
        );
        assert!(
            throttle
                .reserve_at(key(ip(21), "master", "guessed"), now)
                .is_some()
        );
    }

    #[test]
    fn a_blocked_key_is_not_evicted_to_make_room_for_new_keys() {
        let limiter = KeyedRateLimiter::with_limits(2, 3);
        let now = Instant::now();

        assert!(limiter.spend_at("blocked", now));
        assert!(limiter.spend_at("blocked", now));
        assert!(!limiter.has_budget_at(&"blocked", now));

        for (second, name) in ["a", "b", "c", "d", "e"].into_iter().enumerate() {
            limiter.spend_at(name, now + Duration::from_secs(second as u64 + 1));
        }

        let later = now + Duration::from_secs(6);
        assert!(!limiter.has_budget_at(&"blocked", later));
        assert!(!limiter.spend_at("blocked", later));
        assert!(limiter.tracked() <= 3);
    }

    #[test]
    fn a_new_key_is_admitted_untracked_while_every_tracked_key_is_blocked() {
        let limiter = KeyedRateLimiter::with_limits(1, 2);
        let now = Instant::now();

        assert!(limiter.spend_at("a", now));
        assert!(limiter.spend_at("b", now));

        assert!(limiter.has_budget_at(&"c", now));
        assert!(limiter.spend_at("c", now));
        assert_eq!(limiter.tracked(), 2);
        assert!(!limiter.has_budget_at(&"a", now));
        assert!(!limiter.has_budget_at(&"b", now));
    }

    #[test]
    fn blocked_identities_never_deny_admission_to_independent_clients() {
        let throttle = ClientAuthThrottle::with_limits(1, 3);
        let now = Instant::now();
        let junk = |n: usize| key(ip(40), "master", &format!("junk-{n}"));

        for n in 0..3 {
            throttle
                .reserve_at(junk(n), now)
                .expect("a fresh key may try")
                .failed_at(now);
        }
        assert_eq!(throttle.tracked(), 3);

        let independent = key(ip(41), "master", "console");
        throttle
            .reserve_at(independent.clone(), now)
            .expect("an independent client is not denied by someone else's failures")
            .failed_at(now);

        assert_eq!(throttle.tracked(), 3);
        for n in 0..3 {
            assert!(throttle.reserve_at(junk(n), now).is_none());
        }
        assert!(throttle.reserve_at(independent, now).is_some());
    }

    #[test]
    fn a_new_key_is_accepted_once_a_tracked_key_has_a_token_again() {
        let limiter = KeyedRateLimiter::with_limits(1, 2);
        let now = Instant::now();

        assert!(limiter.spend_at("a", now));
        assert!(limiter.spend_at("b", now + Duration::from_secs(30)));

        let later = now + Duration::from_secs(61);
        assert!(limiter.has_budget_at(&"c", later));
        assert!(limiter.spend_at("c", later));
        assert_eq!(limiter.tracked(), 2);
    }

    #[test]
    fn client_ids_sharing_a_long_prefix_keep_separate_budgets() {
        let throttle = ClientAuthThrottle::per_minute(1);
        let now = Instant::now();
        let prefix = "a".repeat(200);
        let guessed = key(ip(30), "master", &format!("{prefix}x"));
        let other = key(ip(30), "master", &format!("{prefix}y"));

        assert_ne!(guessed, other);
        throttle
            .reserve_at(guessed.clone(), now)
            .expect("under the budget")
            .failed_at(now);

        assert!(throttle.reserve_at(guessed, now).is_none());
        assert!(throttle.reserve_at(other, now).is_some());
    }

    #[test]
    fn the_same_identifiers_always_give_the_same_key() {
        let long = "a".repeat(10_000);

        assert_eq!(
            key(ip(31), "master", &long),
            key(ip(31), "master", &long.clone())
        );
    }

    #[test]
    fn the_boundary_between_realm_and_client_id_is_part_of_the_key() {
        assert_ne!(key(ip(32), "ab", "c"), key(ip(32), "a", "bc"));
    }

    fn login_throttle_with(
        failure_threshold: u32,
        base_delay_secs: u64,
        max_delay_secs: u64,
        window_secs: u64,
        max_tracked: usize,
    ) -> LoginThrottle {
        LoginThrottle::new(LoginThrottleConfig {
            failure_threshold,
            base_delay: Duration::from_secs(base_delay_secs),
            max_delay: Duration::from_secs(max_delay_secs),
            window: Duration::from_secs(window_secs),
            max_tracked,
        })
    }

    #[test]
    fn ipv4_mapped_ipv6_addresses_do_not_collide_in_one_bucket() {
        let limiter = IpRateLimiter::per_minute(1);
        let now = Instant::now();
        let first: IpAddr = "::ffff:203.0.113.1".parse().expect("must parse");
        let second: IpAddr = "::ffff:203.0.113.2".parse().expect("must parse");
        let plain_first: IpAddr = "203.0.113.1".parse().expect("must parse");

        assert!(limiter.allow_at(first, now));
        assert!(!limiter.allow_at(plain_first, now));
        assert!(limiter.allow_at(second, now));
        assert_eq!(limiter.tracked(), 2);
    }

    #[test]
    fn retry_after_rounds_subsecond_delays_up_to_at_least_one_second() {
        assert_eq!(retry_after_seconds(Duration::ZERO), 1);
        assert_eq!(retry_after_seconds(Duration::from_millis(1)), 1);
        assert_eq!(retry_after_seconds(Duration::from_millis(1000)), 1);
        assert_eq!(retry_after_seconds(Duration::from_millis(1001)), 2);
        assert_eq!(retry_after_seconds(Duration::from_secs(300)), 300);
    }

    #[test]
    fn login_throttle_successful_attempts_leave_no_trace() {
        let throttle = LoginThrottle::default();
        let now = Instant::now();

        for host in 1..=50u8 {
            let attempt = throttle.reserve_at(ip(host), now).expect("clean address");
            drop(attempt);
        }

        assert_eq!(throttle.tracked(), 0);
    }

    #[test]
    fn login_throttle_applies_progressive_exponential_backoff() {
        let throttle = login_throttle_with(3, 2, 10, 60, 100);
        let mut now = Instant::now();
        let addr = ip(10);

        for i in 0..2 {
            let outcome = throttle
                .reserve_at(addr, now)
                .unwrap_or_else(|e| panic!("attempt {i} should be allowed: {e:?}"))
                .failed_at(now);
            assert_eq!(outcome.cooldown, None);
            assert!(!outcome.already_throttled);
        }

        // 3rd failure hits threshold -> 2s cooldown.
        let outcome = throttle
            .reserve_at(addr, now)
            .expect("threshold attempt allowed")
            .failed_at(now);
        assert_eq!(outcome.cooldown, Some(Duration::from_secs(2)));
        assert!(!outcome.already_throttled);

        // Immediately rejected during cooldown.
        assert_eq!(
            throttle
                .reserve_at(addr, now + Duration::from_secs(1))
                .unwrap_err(),
            Duration::from_secs(1)
        );
        assert_eq!(
            throttle
                .check_at(addr, now + Duration::from_secs(1))
                .unwrap_err(),
            Duration::from_secs(1)
        );

        // 4th failure after cooldown -> 4s cooldown and already_throttled=true.
        now += Duration::from_secs(2);
        let outcome = throttle
            .reserve_at(addr, now)
            .expect("allowed after 2s cooldown")
            .failed_at(now);
        assert_eq!(outcome.cooldown, Some(Duration::from_secs(4)));
        assert!(outcome.already_throttled);

        // 5th failure -> 8s cooldown.
        now += Duration::from_secs(4);
        let outcome = throttle
            .reserve_at(addr, now)
            .expect("allowed after 4s cooldown")
            .failed_at(now);
        assert_eq!(outcome.cooldown, Some(Duration::from_secs(8)));
        assert!(outcome.already_throttled);

        // 6th failure -> capped at max_delay (10s).
        now += Duration::from_secs(8);
        let outcome = throttle
            .reserve_at(addr, now)
            .expect("allowed after 8s cooldown")
            .failed_at(now);
        assert_eq!(outcome.cooldown, Some(Duration::from_secs(10)));
        assert!(outcome.already_throttled);
    }

    #[test]
    fn login_throttle_isolates_addresses_and_groups_ipv6_by_64() {
        let throttle = login_throttle_with(2, 5, 60, 120, 100);
        let now = Instant::now();
        let attacker_v4 = ip(1);
        let victim_v4 = ip(2);

        for _ in 0..2 {
            throttle
                .reserve_at(attacker_v4, now)
                .expect("allowed")
                .failed_at(now);
        }

        assert!(throttle.reserve_at(attacker_v4, now).is_err());
        assert!(throttle.reserve_at(victim_v4, now).is_ok());

        let v6_a: IpAddr = "2001:db8:abcd:1::1".parse().expect("parse v6");
        let v6_b: IpAddr = "2001:db8:abcd:1:ffff::2".parse().expect("parse v6");
        let v6_other: IpAddr = "2001:db8:abcd:2::1".parse().expect("parse v6");

        throttle.reserve_at(v6_a, now).expect("v6 a").failed_at(now);
        throttle.reserve_at(v6_b, now).expect("v6 b").failed_at(now);
        assert!(throttle.reserve_at(v6_a, now).is_err());
        assert!(throttle.reserve_at(v6_b, now).is_err());
        assert!(throttle.reserve_at(v6_other, now).is_ok());
    }

    #[test]
    fn login_throttle_allows_only_one_probe_in_flight_after_cooldown_expires() {
        let throttle = login_throttle_with(2, 5, 60, 120, 100);
        let now = Instant::now();
        let addr = ip(15);

        for _ in 0..2 {
            throttle
                .reserve_at(addr, now)
                .expect("allowed")
                .failed_at(now);
        }

        let after_cooldown = now + Duration::from_secs(5);
        let probe = throttle
            .reserve_at(addr, after_cooldown)
            .expect("single probe allowed after cooldown");

        // Second concurrent request while probe is still running is rejected.
        assert_eq!(
            throttle.reserve_at(addr, after_cooldown).unwrap_err(),
            Duration::from_secs(5)
        );
        assert!(throttle.check_at(addr, after_cooldown).is_err());

        // Dropping probe (simulating a successful login) releases the in-flight slot
        // without resetting the failure count (prevents valid-account reset bypass).
        drop(probe);
        let next_probe = throttle
            .reserve_at(addr, after_cooldown)
            .expect("slot released after probe completes");
        let outcome = next_probe.failed_at(after_cooldown);
        assert!(outcome.already_throttled);
        assert_eq!(outcome.cooldown, Some(Duration::from_secs(10)));
    }

    #[test]
    fn login_throttle_concurrent_burst_rejects_excess_attempts_immediately() {
        let throttle = login_throttle_with(3, 2, 60, 120, 100);
        let now = Instant::now();
        let addr = ip(22);

        let attempts: Vec<_> = (0..3)
            .map(|i| {
                throttle
                    .reserve_at(addr, now)
                    .unwrap_or_else(|e| panic!("in-flight slot {i} should be admitted: {e:?}"))
            })
            .collect();

        // 4th concurrent attempt from the same IP is rejected atomically before
        // credential verification begins.
        assert_eq!(
            throttle.reserve_at(addr, now).unwrap_err(),
            Duration::from_secs(2)
        );
        assert_eq!(
            throttle.check_at(addr, now).unwrap_err(),
            Duration::from_secs(2)
        );

        // If all 3 fail, the 3rd failure engages the cooldown and further calls
        // remain blocked.
        let outcomes: Vec<_> = attempts.into_iter().map(|a| a.failed_at(now)).collect();
        assert_eq!(outcomes[0].cooldown, None);
        assert_eq!(outcomes[1].cooldown, None);
        assert_eq!(outcomes[2].cooldown, Some(Duration::from_secs(2)));
        assert!(throttle.reserve_at(addr, now).is_err());
    }

    #[test]
    fn login_throttle_alternating_successes_do_not_reset_failure_counter() {
        let throttle = login_throttle_with(3, 5, 60, 120, 100);
        let now = Instant::now();
        let addr = ip(25);

        // Fail twice, then succeed (drop attempt without calling failed), then fail once more.
        throttle
            .reserve_at(addr, now)
            .expect("fail 1")
            .failed_at(now);
        drop(
            throttle
                .reserve_at(addr, now)
                .expect("interleaved success 1"),
        );
        throttle
            .reserve_at(addr, now)
            .expect("fail 2")
            .failed_at(now);
        drop(
            throttle
                .reserve_at(addr, now)
                .expect("interleaved success 2"),
        );

        let outcome = throttle
            .reserve_at(addr, now)
            .expect("fail 3 hits threshold despite interleaved successes")
            .failed_at(now);
        assert_eq!(outcome.cooldown, Some(Duration::from_secs(5)));
        assert!(throttle.reserve_at(addr, now).is_err());
    }

    #[test]
    fn login_throttle_expires_entries_after_quiet_window() {
        let throttle = login_throttle_with(2, 5, 60, 120, 100);
        let now = Instant::now();
        let addr = ip(33);

        for _ in 0..2 {
            throttle
                .reserve_at(addr, now)
                .expect("allowed")
                .failed_at(now);
        }
        assert!(throttle.reserve_at(addr, now).is_err());

        let after_window = now + Duration::from_secs(120);
        assert!(throttle.check_at(addr, after_window).is_ok());
        let outcome = throttle
            .reserve_at(addr, after_window)
            .expect("expired entry resets cleanly")
            .failed_at(after_window);
        assert_eq!(outcome.cooldown, None);
        assert!(!outcome.already_throttled);
    }

    #[test]
    fn login_throttle_bounds_memory_and_never_evicts_blocked_entries() {
        let throttle = login_throttle_with(2, 60, 120, 240, 3);
        let now = Instant::now();
        let attacker = ip(1);

        for _ in 0..2 {
            throttle
                .reserve_at(attacker, now)
                .expect("allowed")
                .failed_at(now);
        }
        assert!(throttle.reserve_at(attacker, now).is_err());

        // Flood with single failures from many other IPs across distinct seconds
        // so sweeps run repeatedly while the attacker stays within its 60s block.
        for host in 2..=30u8 {
            let t = now + Duration::from_secs(u64::from(host));
            throttle
                .reserve_at(ip(host), t)
                .expect("clean ip admitted")
                .failed_at(t);
        }

        assert!(throttle.tracked() <= 3);
        assert!(
            throttle
                .reserve_at(attacker, now + Duration::from_secs(35))
                .is_err(),
            "blocked attacker IP must not be evicted by new IPs"
        );
    }

    #[test]
    fn login_throttle_amortizes_all_sweeps_when_saturated() {
        let throttle = login_throttle_with(5, 30, 60, 120, 3);
        let now = Instant::now();

        // Fill table with evictable (unblocked) entries.
        for host in 1..=3u8 {
            throttle
                .reserve_at(ip(host), now)
                .expect("initial fill")
                .failed_at(now);
        }
        assert_eq!(throttle.tracked(), 3);
        assert_eq!(throttle.sweep_count(), 0);

        // Within the same second, a flood of new random IPs must perform at most
        // one O(N) sweep (never resetting the sweep cooldown on individual evictions).
        for host in 4..=25u8 {
            if let Ok(attempt) = throttle.reserve_at(ip(host), now) {
                attempt.failed_at(now);
            }
        }
        assert_eq!(throttle.sweep_count(), 1);
        assert!(throttle.tracked() <= 3);

        // Once the sweep cooldown elapses, the next new IP is allowed to run
        // another single sweep.
        let later = now + SATURATION_SWEEP_COOLDOWN;
        let _ = throttle.reserve_at(ip(40), later);
        assert_eq!(throttle.sweep_count(), 2);
    }

    #[test]
    fn login_throttle_keeps_active_overflow_ip_out_of_main_table_until_released() {
        let throttle = login_throttle_with(2, 30, 60, 120, 2);
        let now = Instant::now();

        // Fill table: ip(1) holds an active clean in-flight slot; ip(2) is blocked.
        let slot_holder = throttle.reserve_at(ip(1), now).expect("slot 1");
        for _ in 0..2 {
            throttle
                .reserve_at(ip(2), now)
                .expect("slot 2")
                .failed_at(now);
        }
        assert_eq!(throttle.tracked(), 2);

        // Table is full of non-evictable entries: ip(3) enters overflow.
        let overflow_1 = throttle.reserve_at(ip(3), now).expect("overflow attempt 1");
        assert_eq!(throttle.tracked(), 2);
        assert_eq!(throttle.overflow_in_flight_count(), 1);

        // Slot 1 now frees up while ip(3) still has an active overflow reservation.
        drop(slot_holder);
        assert_eq!(throttle.tracked(), 1);

        // Concurrent 2nd request from ip(3) must remain on overflow rather than
        // creating a duplicate fresh entry in the main table.
        let overflow_2 = throttle.reserve_at(ip(3), now).expect("overflow attempt 2");
        assert_eq!(
            throttle.tracked(),
            1,
            "active overflow IP must not spawn a parallel main-table entry"
        );

        // A 3rd concurrent attempt from ip(3) hits overflow's threshold (2) and is
        // rejected instead of slipping into the free main-table slot.
        assert!(
            throttle.reserve_at(ip(3), now).is_err(),
            "overflow concurrency limit must hold for active overflow IP"
        );
        assert!(throttle.check_at(ip(3), now).is_err());

        // Releasing both overflow attempts clears overflow tracking so ip(3) can
        // take the open main-table slot cleanly afterward.
        drop(overflow_1);
        drop(overflow_2);
        assert_eq!(throttle.overflow_in_flight_count(), 0);
        let main_slot = throttle
            .reserve_at(ip(3), now)
            .expect("ip(3) admitted to main table once overflow is released");
        assert_eq!(throttle.tracked(), 2);
        drop(main_slot);
    }

    #[test]
    fn login_throttle_fails_closed_via_overflow_when_table_is_saturated() {
        let throttle = login_throttle_with(1, 30, 60, 120, 2);
        let now = Instant::now();

        throttle
            .reserve_at(ip(1), now)
            .expect("first")
            .failed_at(now);
        throttle
            .reserve_at(ip(2), now)
            .expect("second")
            .failed_at(now);
        assert_eq!(throttle.tracked(), 2);

        // Table is full of actively blocked entries: untracked IPs route through
        // the bounded overflow bucket and fail closed once its threshold is hit.
        let overflow_attempt = throttle
            .reserve_at(ip(3), now)
            .expect("first overflow attempt admitted");
        let outcome = overflow_attempt.failed_at(now);
        assert_eq!(outcome.cooldown, Some(Duration::from_secs(30)));
        assert_eq!(throttle.tracked(), 2);

        assert!(
            throttle.reserve_at(ip(4), now).is_err(),
            "saturated overflow bucket must throttle subsequent untracked IPs"
        );
        assert!(throttle.check_at(ip(4), now).is_err());
        assert!(throttle.reserve_at(ip(1), now).is_err());
        assert!(throttle.reserve_at(ip(2), now).is_err());

        // Once the blocked entries cool down and sweep cooldown elapses, normal
        // eviction recovers tracked capacity.
        let recovered = now + Duration::from_secs(31);
        assert!(throttle.reserve_at(ip(5), recovered).is_ok());
    }

    #[test]
    fn login_throttle_clamps_extreme_durations_and_caps_per_source_lockout() {
        let throttle = LoginThrottle::new(LoginThrottleConfig {
            failure_threshold: 5,
            base_delay: Duration::from_secs(u64::MAX / 2),
            max_delay: Duration::from_secs(u64::MAX),
            window: Duration::from_secs(u64::MAX),
            max_tracked: 10,
        });

        let cfg = throttle.config();
        assert_eq!(
            cfg.base_delay,
            Duration::from_secs(LOGIN_THROTTLE_MAX_DELAY_LIMIT_SECONDS)
        );
        assert_eq!(
            cfg.max_delay,
            Duration::from_secs(LOGIN_THROTTLE_MAX_DELAY_LIMIT_SECONDS)
        );
        assert_eq!(
            cfg.window,
            Duration::from_secs(LOGIN_THROTTLE_MAX_WINDOW_SECONDS)
        );

        assert_eq!(throttle.max_lockout_attempts_per_source(1), 0);
        assert_eq!(throttle.max_lockout_attempts_per_source(2), 1);
        assert_eq!(throttle.max_lockout_attempts_per_source(5), 4);
        assert_eq!(throttle.max_lockout_attempts_per_source(10), 5);

        let hash_v4 = canonical_ip_hash("203.0.113.7").expect("v4 hash");
        let hash_mapped = canonical_ip_hash("::ffff:203.0.113.7").expect("mapped hash");
        assert_eq!(hash_v4, hash_mapped);
        assert_eq!(hash_v4.len(), 64);
        assert_eq!(
            canonical_ip_hash("2001:db8:abcd:1::1"),
            canonical_ip_hash("2001:db8:abcd:1:ffff::2")
        );
        assert!(canonical_ip_hash("not-an-ip").is_none());
    }

    #[test]
    fn login_throttle_handles_missing_or_invalid_ip_as_noop() {
        let throttle = login_throttle_with(1, 30, 60, 120, 10);

        assert!(throttle.check_str(None).is_ok());
        assert!(throttle.check_str(Some("not-an-ip")).is_ok());
        assert!(throttle.reserve_str(None).expect("none").is_none());
        assert!(
            throttle
                .reserve_str(Some("not-an-ip"))
                .expect("invalid")
                .is_none()
        );
        assert_eq!(throttle.tracked(), 0);
    }

    #[test]
    fn login_throttle_early_check_accounts_for_reclaimable_capacity() {
        let throttle = login_throttle_with(1, 30, 60, 120, 1);
        let t0 = Instant::now();

        // Main entry fails at t=0 -> blocked until t=30.
        throttle.reserve_at(ip(1), t0).expect("main").failed_at(t0);
        // Overflow entry fails at t=10 -> overflow blocked until t=40.
        let t10 = t0 + Duration::from_secs(10);
        throttle
            .reserve_at(ip(2), t10)
            .expect("overflow")
            .failed_at(t10);

        // At t=31, ip(1) has cooled down and is reclaimable; a fresh IP should
        // pass both check_at and reserve_at instead of inheriting overflow's block.
        let t31 = t0 + Duration::from_secs(31);
        assert!(throttle.check_at(ip(3), t31).is_ok());
        let attempt = throttle
            .reserve_at(ip(3), t31)
            .expect("fresh IP evicts cooled main entry");
        drop(attempt);
    }

    #[test]
    fn login_throttle_preserves_overflow_cooldown_when_main_slot_opens() {
        let throttle = login_throttle_with(1, 30, 60, 120, 1);
        let now = Instant::now();

        // Fill the single main slot with a clean in-flight request.
        let slot_holder = throttle.reserve_at(ip(1), now).expect("slot 1");

        // ip(2) hits overflow and fails, engaging a 30s cooldown.
        throttle
            .reserve_at(ip(2), now)
            .expect("overflow attempt")
            .failed_at(now);

        // Main slot finishes cleanly and frees the table.
        drop(slot_holder);
        assert_eq!(throttle.tracked(), 0);

        // ip(2) must stay blocked until its overflow cooldown expires.
        assert!(throttle.check_at(ip(2), now).is_err());
        assert!(throttle.reserve_at(ip(2), now).is_err());

        // Once cooldown expires, ip(2) can be admitted normally.
        let after_cooldown = now + Duration::from_secs(31);
        assert!(throttle.check_at(ip(2), after_cooldown).is_ok());
        let admitted = throttle
            .reserve_at(ip(2), after_cooldown)
            .expect("admitted after cooldown");
        drop(admitted);
    }

    #[test]
    fn login_throttle_overflow_cooldown_saturation_tracks_max_dropped_deadline() {
        let throttle = login_throttle_with(1, 30, 60, 120, 1);
        let t0 = Instant::now();

        // Directly saturate the overflow_cooldowns map at capacity with ip(10)
        // at t0+30s, then record a second overflow cooldown for ip(11) at t0+50s
        // which cannot fit and must advance `overflow_cooldowns_dropped_until`.
        {
            let mut state = throttle.state.lock().unwrap();
            state
                .overflow_cooldowns
                .insert(rate_limit_key(ip(10)), t0 + Duration::from_secs(30));
            LoginThrottle::record_overflow_cooldown(
                &mut state,
                throttle.config.max_tracked,
                rate_limit_key(ip(11)),
                t0 + Duration::from_secs(50),
                t0,
            );
            // A shorter dropped deadline must not lower the recorded maximum.
            LoginThrottle::record_overflow_cooldown(
                &mut state,
                throttle.config.max_tracked,
                rate_limit_key(ip(12)),
                t0 + Duration::from_secs(20),
                t0,
            );
            assert_eq!(
                state.overflow_cooldowns_dropped_until,
                Some(t0 + Duration::from_secs(50))
            );
        }

        // Before t0+50s, dropped overflow deadline keeps unknown overflow keys blocked.
        assert!(
            throttle
                .check_at(ip(11), t0 + Duration::from_secs(40))
                .is_err()
        );
        // After t0+50s, the dropped deadline expires and the IP is admitted again.
        assert!(
            throttle
                .check_at(ip(11), t0 + Duration::from_secs(51))
                .is_ok()
        );
    }
}
