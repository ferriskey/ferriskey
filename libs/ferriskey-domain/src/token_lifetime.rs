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

    /// When `session` ends if it is used at `now`, `None` when a use does not
    /// move its expiry.
    pub fn expiry_after_use(
        &self,
        session: &UserSession,
        now: DateTime<Utc>,
    ) -> Option<DateTime<Utc>> {
        let bounds = if session.offline {
            &self.offline
        } else {
            &self.sso
        };

        bounds.expiry(session.authenticated_at, now)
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
        assert_eq!(lifetimes.expiry_after_use(&session(false, now), now), None);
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
        let session = session(false, login);

        assert_eq!(
            idle_only.expiry_after_use(&session, now),
            Some(now + Duration::seconds(600))
        );
        assert_eq!(
            max_only.expiry_after_use(&session, now),
            Some(login + Duration::seconds(7_200))
        );
        assert_eq!(
            roomy.expiry_after_use(&session, now),
            Some(now + Duration::seconds(600))
        );
        assert_eq!(
            capped.expiry_after_use(&session, now),
            Some(login + Duration::seconds(5_100))
        );
    }

    #[test]
    fn an_offline_session_goes_unused_for_thirty_days_by_default() {
        let lifetimes = lifetimes(|realm| realm.sso_session_max_lifespan = Some(60));
        let now = Utc::now();
        let login = now - Duration::days(400);

        assert_eq!(lifetimes.offline_lifetime(), 2_592_000);
        assert_eq!(
            lifetimes.expiry_after_use(&session(true, login), now),
            Some(now + Duration::days(30))
        );
    }

    #[test]
    fn an_offline_maximum_alone_leaves_the_idle_timeout_unbounded() {
        let lifetimes = lifetimes(|realm| realm.offline_session_max_lifespan = Some(5_184_000));
        let now = Utc::now();

        assert_eq!(lifetimes.offline_lifetime(), 5_184_000);
        assert_eq!(
            lifetimes.expiry_after_use(&session(true, now), now),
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

        assert_eq!(endless.expiry_after_use(&session, now), None);
        assert_eq!(
            capped.expiry_after_use(&session, now),
            Some(now + Duration::seconds(60))
        );
    }
}
