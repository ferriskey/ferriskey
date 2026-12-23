use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

use crate::client::entities::Client;
use crate::realm::RealmSetting;
use crate::session::entities::UserSession;

/// How long an offline session may go unused when neither the client nor the
/// realm bounds it: 30 days.
pub const DEFAULT_OFFLINE_SESSION_IDLE_TIMEOUT: i64 = 2_592_000;

pub struct TokenLifetimes {
    pub access_token: i64,
    pub refresh_token: i64,
    pub id_token: i64,
    pub temporary_token: i64,
}

impl TokenLifetimes {
    /// Resolve lifetimes: client override > realm default.
    pub fn resolve(realm: &RealmSetting, client: &Client) -> Self {
        Self {
            access_token: client
                .access_token_lifetime
                .unwrap_or(realm.access_token_lifetime),
            refresh_token: client
                .refresh_token_lifetime
                .unwrap_or(realm.refresh_token_lifetime),
            id_token: client.id_token_lifetime.unwrap_or(realm.id_token_lifetime),
            temporary_token: client
                .temporary_token_lifetime
                .unwrap_or(realm.temporary_token_lifetime),
        }
    }

    /// Use realm defaults only (no client override).
    pub fn from_realm(realm: &RealmSetting) -> Self {
        Self {
            access_token: realm.access_token_lifetime,
            refresh_token: realm.refresh_token_lifetime,
            id_token: realm.id_token_lifetime,
            temporary_token: realm.temporary_token_lifetime,
        }
    }
}

/// What bounds a session, in seconds: how long it may go unused, and how long
/// it may last after the login that opened it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct SessionBounds {
    idle_timeout: Option<i64>,
    max_lifespan: Option<i64>,
}

impl SessionBounds {
    /// How long a session opened now lasts if nothing uses it, `None` when it
    /// is unbounded.
    fn initial_lifetime(&self) -> Option<i64> {
        [self.idle_timeout, self.max_lifespan]
            .into_iter()
            .flatten()
            .min()
    }

    /// When a session last authenticated at `authenticated_at` ends if it is
    /// used at `now`, `None` when it is unbounded. A bound too far away to be a
    /// date is no bound.
    fn expiry(&self, authenticated_at: DateTime<Utc>, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        let idle = self.idle_timeout.and_then(|idle| after(now, idle));
        let max = self
            .max_lifespan
            .and_then(|max| after(authenticated_at, max));

        [idle, max].into_iter().flatten().min()
    }
}

fn after(instant: DateTime<Utc>, seconds: i64) -> Option<DateTime<Utc>> {
    instant.checked_add_signed(Duration::try_seconds(seconds)?)
}

/// Where a use of a session moves its expiry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionSlide {
    /// When the session ends as far as the client using it is concerned.
    pub expires_at: DateTime<Utc>,
    /// The end no client may take the session past, `None` when it has none.
    pub no_later_than: Option<DateTime<Utc>>,
}

impl SessionSlide {
    /// The expiry of a session that was to end at `current`. A client with
    /// shorter lifetimes than the others sharing the session never brings it
    /// forward: only the maximum lifespan of the session does.
    pub fn applied_to(&self, current: DateTime<Utc>) -> DateTime<Utc> {
        let latest = current.max(self.expires_at);
        self.no_later_than.map_or(latest, |end| latest.min(end))
    }
}

/// What a client gets when it uses a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionUse {
    /// The session is over for this client, though maybe not for others.
    Refused,
    /// Nothing bounds the session: a use does not move its expiry.
    Unbounded,
    Slides(SessionSlide),
}

/// The bounds of the sessions a client opens, apart from the lifetime of the
/// refresh tokens they back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionLifetimes {
    sso: SessionBounds,
    offline: SessionBounds,
}

impl SessionLifetimes {
    /// Resolve each bound: client override > realm setting.
    pub fn resolve(realm: &RealmSetting, client: &Client) -> Self {
        Self::layered(Some(realm), Some(client))
    }

    /// Use the realm settings only (no client override).
    pub fn from_realm(realm: &RealmSetting) -> Self {
        Self::layered(Some(realm), None)
    }

    /// Same as [`Self::resolve`], for a realm without settings or for no client
    /// in particular.
    pub fn layered(realm: Option<&RealmSetting>, client: Option<&Client>) -> Self {
        let pick = |of_client: fn(&Client) -> Option<i64>,
                    of_realm: fn(&RealmSetting) -> Option<i64>| {
            client.and_then(of_client).or(realm.and_then(of_realm))
        };

        let sso = SessionBounds {
            idle_timeout: pick(
                |c| c.sso_session_idle_timeout,
                |r| r.sso_session_idle_timeout,
            ),
            max_lifespan: pick(
                |c| c.sso_session_max_lifespan,
                |r| r.sso_session_max_lifespan,
            ),
        };
        let mut offline = SessionBounds {
            idle_timeout: pick(
                |c| c.offline_session_idle_timeout,
                |r| r.offline_session_idle_timeout,
            ),
            max_lifespan: pick(
                |c| c.offline_session_max_lifespan,
                |r| r.offline_session_max_lifespan,
            ),
        };
        if offline == SessionBounds::default() {
            offline.idle_timeout = Some(DEFAULT_OFFLINE_SESSION_IDLE_TIMEOUT);
        }

        Self { sso, offline }
    }

    /// How long a new SSO session lasts, in seconds: one refresh token lifetime
    /// while no SSO bound is set.
    pub fn sso_lifetime(&self, refresh_token_lifetime: i64) -> i64 {
        self.sso
            .initial_lifetime()
            .unwrap_or(refresh_token_lifetime)
    }

    /// How long a new offline session lasts, in seconds.
    pub fn offline_lifetime(&self) -> i64 {
        self.offline
            .initial_lifetime()
            .unwrap_or(DEFAULT_OFFLINE_SESSION_IDLE_TIMEOUT)
    }

    /// Whether anything bounds the SSO sessions, which then slide.
    pub fn bounds_sso_sessions(&self) -> bool {
        self.sso != SessionBounds::default()
    }

    /// Whether the client may still use `session` at `now`. An SSO session is
    /// shared, so its own expiry does not tell: another client may have kept it
    /// alive past the lifetimes of this one.
    pub fn admits(&self, session: &UserSession, now: DateTime<Utc>) -> bool {
        let over = |start, seconds: Option<i64>| seconds.and_then(|s| after(start, s));

        if over(
            session.authenticated_at,
            self.bounds_of(session).max_lifespan,
        )
        .is_some_and(|end| now >= end)
        {
            return false;
        }

        // A login is a use, and may be the latest one.
        let last_use = session
            .last_seen_at
            .map_or(session.authenticated_at, |seen| {
                seen.max(session.authenticated_at)
            });
        over(last_use, self.bounds_of(session).idle_timeout).is_none_or(|end| now <= end)
    }

    /// What using `session` at `now` does to it.
    pub fn use_at(&self, session: &UserSession, now: DateTime<Utc>) -> SessionUse {
        if !self.admits(session, now) {
            return SessionUse::Refused;
        }

        let bounds = self.bounds_of(session);
        let Some(expires_at) = bounds.expiry(session.authenticated_at, now) else {
            return SessionUse::Unbounded;
        };

        // Shared SSO sessions only move forward on write (`admits` enforces each
        // client's own maximum, including a lowered realm maximum, without
        // shortening a session opened by a client with a longer override).
        // Offline sessions belong to a single grant, so lowering either offline
        // bound brings their stored expiry forward too.
        let no_later_than = session.offline.then_some(expires_at);

        SessionUse::Slides(SessionSlide {
            expires_at,
            no_later_than,
        })
    }

    fn bounds_of(&self, session: &UserSession) -> &SessionBounds {
        if session.offline {
            &self.offline
        } else {
            &self.sso
        }
    }
}

/// A change to the session lifetimes of a realm or a client. For each of them,
/// `None` keeps the stored value and `Some(None)` clears it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionLifetimesUpdate {
    pub sso_session_idle_timeout: Option<Option<i64>>,
    pub sso_session_max_lifespan: Option<Option<i64>>,
    pub offline_session_idle_timeout: Option<Option<i64>>,
    pub offline_session_max_lifespan: Option<Option<i64>>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    use crate::client::entities::{Client, ClientConfig, ClientType};
    use crate::realm::{RealmId, RealmSetting};

    fn test_realm_setting() -> RealmSetting {
        RealmSetting::new(RealmId::default(), Some("RS256".to_string()))
    }

    fn test_client_config(realm_id: RealmId) -> ClientConfig {
        ClientConfig {
            realm_id,
            name: "test".to_string(),
            client_id: "test-client".to_string(),
            secret: None,
            enabled: true,
            protocol: crate::authentication::entities::AuthProtocol::OpenIdConnect,
            public_client: true,
            service_account_enabled: false,
            client_type: ClientType::Public,
            direct_access_grants_enabled: None,
            oauth_device_code_grant_enabled: None,
            token_exchange_enabled: None,
            access_token_lifetime: None,
            refresh_token_lifetime: None,
            id_token_lifetime: None,
            temporary_token_lifetime: None,
        }
    }

    #[test]
    fn from_realm_uses_realm_defaults() {
        let realm = test_realm_setting();
        let lifetimes = TokenLifetimes::from_realm(&realm);

        assert_eq!(lifetimes.access_token, 300);
        assert_eq!(lifetimes.refresh_token, 86400);
        assert_eq!(lifetimes.id_token, 300);
        assert_eq!(lifetimes.temporary_token, 300);
    }

    #[test]
    fn resolve_uses_realm_when_client_has_no_override() {
        let realm = test_realm_setting();
        let client = Client::new(test_client_config(realm.realm_id));
        let lifetimes = TokenLifetimes::resolve(&realm, &client);

        assert_eq!(lifetimes.access_token, 300);
        assert_eq!(lifetimes.refresh_token, 86400);
    }

    #[test]
    fn resolve_uses_client_override() {
        let realm = test_realm_setting();
        let mut client = Client::new(test_client_config(realm.realm_id));
        client.access_token_lifetime = Some(600);
        client.refresh_token_lifetime = Some(3600);

        let lifetimes = TokenLifetimes::resolve(&realm, &client);

        assert_eq!(lifetimes.access_token, 600);
        assert_eq!(lifetimes.refresh_token, 3600);
        assert_eq!(lifetimes.id_token, 300);
        assert_eq!(lifetimes.temporary_token, 300);
    }

    fn session(offline: bool, authenticated_at: DateTime<Utc>) -> UserSession {
        let mut session = UserSession::new(
            Uuid::new_v4(),
            Uuid::new_v4(),
            None,
            None,
            Duration::hours(1),
            None,
        );
        session.offline = offline;
        session.authenticated_at = authenticated_at;
        session
    }

    fn slide(
        lifetimes: &SessionLifetimes,
        session: &UserSession,
        now: DateTime<Utc>,
    ) -> SessionSlide {
        match lifetimes.use_at(session, now) {
            SessionUse::Slides(slide) => slide,
            other => panic!("{other:?}"),
        }
    }

    fn expiry(
        lifetimes: &SessionLifetimes,
        session: &UserSession,
        now: DateTime<Utc>,
    ) -> Option<DateTime<Utc>> {
        match lifetimes.use_at(session, now) {
            SessionUse::Slides(slide) => Some(slide.expires_at),
            SessionUse::Unbounded => None,
            SessionUse::Refused => panic!("refused"),
        }
    }

    fn lifetimes(realm: impl FnOnce(&mut RealmSetting)) -> SessionLifetimes {
        let mut settings = test_realm_setting();
        realm(&mut settings);
        SessionLifetimes::from_realm(&settings)
    }

    #[test]
    fn unset_sso_bounds_keep_the_refresh_token_lifetime_and_never_slide() {
        let lifetimes = lifetimes(|_| {});
        let now = Utc::now();

        assert_eq!(lifetimes.sso_lifetime(86_400), 86_400);
        assert_eq!(expiry(&lifetimes, &session(false, now), now), None);
    }

    #[test]
    fn a_new_sso_session_lasts_the_shortest_of_its_bounds() {
        let idle_only = lifetimes(|realm| realm.sso_session_idle_timeout = Some(600));
        let max_only = lifetimes(|realm| realm.sso_session_max_lifespan = Some(7_200));
        let both = lifetimes(|realm| {
            realm.sso_session_idle_timeout = Some(600);
            realm.sso_session_max_lifespan = Some(300);
        });

        assert_eq!(idle_only.sso_lifetime(86_400), 600);
        assert_eq!(max_only.sso_lifetime(86_400), 7_200);
        assert_eq!(both.sso_lifetime(86_400), 300);
    }

    #[test]
    fn a_use_slides_the_idle_timeout_up_to_the_maximum_lifespan() {
        let now = Utc::now();
        let login = now - Duration::seconds(5_000);
        let idle_only = lifetimes(|realm| realm.sso_session_idle_timeout = Some(600));
        let max_only = lifetimes(|realm| realm.sso_session_max_lifespan = Some(7_200));
        let roomy = lifetimes(|realm| {
            realm.sso_session_idle_timeout = Some(600);
            realm.sso_session_max_lifespan = Some(7_200);
        });
        let capped = lifetimes(|realm| {
            realm.sso_session_idle_timeout = Some(600);
            realm.sso_session_max_lifespan = Some(5_100);
        });
        let mut session = session(false, login);
        session.last_seen_at = Some(now - Duration::seconds(100));

        assert_eq!(
            expiry(&idle_only, &session, now),
            Some(now + Duration::seconds(600))
        );
        assert_eq!(
            expiry(&max_only, &session, now),
            Some(login + Duration::seconds(7_200))
        );
        assert_eq!(
            expiry(&roomy, &session, now),
            Some(now + Duration::seconds(600))
        );
        assert_eq!(
            expiry(&capped, &session, now),
            Some(login + Duration::seconds(5_100))
        );
    }

    #[test]
    fn an_offline_session_goes_unused_for_thirty_days_by_default() {
        let lifetimes = lifetimes(|realm| realm.sso_session_max_lifespan = Some(60));
        let now = Utc::now();
        let login = now - Duration::days(400);
        let mut offline = session(true, login);
        offline.last_seen_at = Some(now - Duration::days(10));

        assert_eq!(lifetimes.offline_lifetime(), 2_592_000);
        assert_eq!(
            expiry(&lifetimes, &offline, now),
            Some(now + Duration::days(30))
        );
    }

    #[test]
    fn an_offline_maximum_alone_leaves_the_idle_timeout_unbounded() {
        let lifetimes = lifetimes(|realm| realm.offline_session_max_lifespan = Some(5_184_000));
        let now = Utc::now();

        assert_eq!(lifetimes.offline_lifetime(), 5_184_000);
        assert_eq!(
            expiry(&lifetimes, &session(true, now), now),
            Some(now + Duration::days(60))
        );
    }

    #[test]
    fn a_client_overrides_each_bound_on_its_own() {
        let mut realm = test_realm_setting();
        realm.sso_session_idle_timeout = Some(600);
        realm.sso_session_max_lifespan = Some(7_200);
        realm.offline_session_idle_timeout = Some(1_000);
        let mut client = Client::new(test_client_config(realm.realm_id));
        client.sso_session_idle_timeout = Some(9_000);
        client.offline_session_max_lifespan = Some(900);

        let lifetimes = SessionLifetimes::resolve(&realm, &client);

        assert_eq!(
            lifetimes.sso,
            SessionBounds {
                idle_timeout: Some(9_000),
                max_lifespan: Some(7_200),
            }
        );
        assert_eq!(
            lifetimes.offline,
            SessionBounds {
                idle_timeout: Some(1_000),
                max_lifespan: Some(900),
            }
        );
    }

    #[test]
    fn a_bound_beyond_any_date_does_not_overflow() {
        let now = Utc::now();
        let session = session(false, now);
        let endless = lifetimes(|realm| realm.sso_session_idle_timeout = Some(i64::MAX));
        let capped = lifetimes(|realm| {
            realm.sso_session_idle_timeout = Some(i64::MAX);
            realm.sso_session_max_lifespan = Some(60);
        });

        assert_eq!(expiry(&endless, &session, now), None);
        assert_eq!(
            expiry(&capped, &session, now),
            Some(now + Duration::seconds(60))
        );
    }

    /// The lifetimes of a client in a realm, from their SSO idle timeout and
    /// maximum lifespan.
    fn sso(realm: [Option<i64>; 2], client: [Option<i64>; 2]) -> SessionLifetimes {
        let mut settings = test_realm_setting();
        [
            settings.sso_session_idle_timeout,
            settings.sso_session_max_lifespan,
        ] = realm;
        let mut overrides = Client::new(test_client_config(settings.realm_id));
        [
            overrides.sso_session_idle_timeout,
            overrides.sso_session_max_lifespan,
        ] = client;
        SessionLifetimes::resolve(&settings, &overrides)
    }

    #[test]
    fn a_client_with_a_shorter_idle_timeout_leaves_a_shared_session_as_long() {
        let now = Utc::now();
        let session = session(false, now);
        let strict = sso([Some(3_600), None], [Some(600), None]);
        let current = now + Duration::seconds(3_000);

        let slide = slide(&strict, &session, now);

        assert_eq!(slide.expires_at, now + Duration::seconds(600));
        assert_eq!(slide.applied_to(current), current);
    }

    #[test]
    fn a_client_is_refused_past_its_own_lifetimes_only() {
        let now = Utc::now();
        let mut session = session(false, now - Duration::seconds(1_000));
        let idle = sso([None, None], [Some(600), None]);
        let max = sso([Some(3_600), Some(7_200)], [None, Some(900)]);
        let plain = sso([Some(3_600), Some(7_200)], [None, None]);

        assert_eq!(idle.use_at(&session, now), SessionUse::Refused);
        assert_eq!(max.use_at(&session, now), SessionUse::Refused);
        assert!(plain.admits(&session, now));

        session.last_seen_at = Some(now - Duration::seconds(600));
        assert!(idle.admits(&session, now), "the timeout has just run out");
        assert!(!idle.admits(&session, now + Duration::seconds(1)));
        assert!(
            !max.admits(&session, now),
            "a use does not restart a maximum"
        );
    }

    #[test]
    fn a_new_login_restarts_the_idle_timeout_of_a_client() {
        let now = Utc::now();
        let mut session = session(false, now);
        session.last_seen_at = Some(now - Duration::seconds(5_000));

        assert!(sso([None, None], [Some(600), None]).admits(&session, now));
    }

    #[test]
    fn a_realm_idle_timeout_also_refuses_clients_without_an_override() {
        let now = Utc::now();
        let mut session = session(false, now - Duration::seconds(1_000));
        session.last_seen_at = Some(now - Duration::seconds(700));
        let inherited = sso([Some(600), None], [None, None]);
        let longer = sso([Some(600), None], [Some(3_600), None]);

        assert_eq!(inherited.use_at(&session, now), SessionUse::Refused);
        assert!(longer.admits(&session, now));
    }

    #[test]
    fn shared_sso_slides_never_pull_the_expiry_backwards() {
        let login = Utc::now();
        let session = session(false, login);
        let end = |lifetimes: SessionLifetimes| slide(&lifetimes, &session, login).no_later_than;

        assert_eq!(end(sso([None, None], [Some(600), Some(900)])), None);
        assert_eq!(end(sso([None, Some(3_600)], [None, None])), None);
        assert_eq!(end(sso([None, Some(3_600)], [None, Some(900)])), None);
        assert_eq!(end(sso([None, Some(3_600)], [None, Some(7_200)])), None);
    }

    #[test]
    fn a_lowered_offline_maximum_brings_the_expiry_forward() {
        let now = Utc::now();
        let session = session(true, now - Duration::seconds(1_000));
        let lowered = lifetimes(|realm| realm.offline_session_max_lifespan = Some(3_600));

        assert_eq!(
            slide(&lowered, &session, now).applied_to(now + Duration::days(1)),
            now + Duration::seconds(2_600)
        );
    }

    #[test]
    fn an_idle_timeout_of_a_client_is_not_one_of_its_offline_sessions() {
        let now = Utc::now();
        let offline = session(true, now - Duration::days(2));

        assert!(sso([None, None], [Some(600), Some(900)]).admits(&offline, now));
    }

    #[test]
    fn a_lowered_offline_idle_timeout_refuses_an_idle_offline_session() {
        let now = Utc::now();
        let mut offline = session(true, now - Duration::hours(2));
        offline.last_seen_at = Some(now - Duration::hours(1));
        let tightened = lifetimes(|realm| realm.offline_session_idle_timeout = Some(60));

        assert_eq!(tightened.use_at(&offline, now), SessionUse::Refused);
    }

    #[test]
    fn a_lowered_offline_idle_timeout_brings_the_expiry_forward() {
        let now = Utc::now();
        let mut offline = session(true, now - Duration::hours(2));
        offline.last_seen_at = Some(now - Duration::seconds(30));
        let tightened = lifetimes(|realm| realm.offline_session_idle_timeout = Some(3_600));

        assert_eq!(
            slide(&tightened, &offline, now).applied_to(now + Duration::days(30)),
            now + Duration::seconds(3_600)
        );
    }
}
