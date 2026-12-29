use std::sync::Arc;

use chrono::{DateTime, Utc};
use ferriskey_domain::common::pagination::{Page, PageRequest};
use ferriskey_domain::realm::scope::{Scoped, Unscoped};
use ferriskey_domain::session::entities::{
    SessionError, SessionFilter, SessionSortField, UserSession,
};
use ferriskey_domain::session::ports::UserSessionRepository;
use ferriskey_domain::token_lifetime::SessionSlide;
use ferriskey_domain::user::entities::User;
use uuid::Uuid;

use super::change::Change;
use super::state::{CachedSession, TokenState};
use crate::infrastructure::common::Retention;

#[derive(Debug, Clone)]
pub struct CachedUserSessionRepository<R> {
    inner: Arc<R>,
    state: Arc<TokenState>,
}

impl<R> CachedUserSessionRepository<R> {
    pub fn new(inner: Arc<R>, state: Arc<TokenState>) -> Self {
        Self { inner, state }
    }
}

impl<R: UserSessionRepository> UserSessionRepository for CachedUserSessionRepository<R> {
    async fn create(&self, session: &UserSession) -> Result<(), SessionError> {
        self.inner.create(session).await
    }

    async fn find_by_user_id(&self, user_id: &Uuid) -> Result<Unscoped<UserSession>, SessionError> {
        self.inner.find_by_user_id(user_id).await
    }

    async fn find_all_by_user_and_realm(
        &self,
        user_id: Uuid,
        realm_id: Uuid,
    ) -> Result<Vec<UserSession>, SessionError> {
        self.inner
            .find_all_by_user_and_realm(user_id, realm_id)
            .await
    }

    async fn list(
        &self,
        user: &Scoped<User>,
        request: &PageRequest<SessionFilter, SessionSortField>,
    ) -> Result<Page<UserSession>, SessionError> {
        self.inner.list(user, request).await
    }

    async fn find_by_id(
        &self,
        session_id: Uuid,
    ) -> Result<Option<Unscoped<UserSession>>, SessionError> {
        if !self.state.synced() {
            return self.inner.find_by_id(session_id).await;
        }

        let read_at = self.state.token_generation();
        self.state
            .sessions()
            .load_while(
                &session_id,
                || self.state.token_generation() == read_at,
                || async {
                    let session = self.inner.find_by_id(session_id).await?;
                    let retention = if session.is_some() && self.state.token_generation() == read_at
                    {
                        Retention::Keep
                    } else {
                        Retention::Own
                    };

                    Ok((CachedSession::new(session), retention))
                },
            )
            .await
            .map(|cached| cached.session)
    }

    async fn find_by_sso_token_hash(
        &self,
        sso_token_hash: &str,
    ) -> Result<Option<Unscoped<UserSession>>, SessionError> {
        self.inner.find_by_sso_token_hash(sso_token_hash).await
    }

    async fn delete(&self, session: &Scoped<UserSession>) -> Result<(), SessionError> {
        let deleted = self.inner.delete(session).await;
        self.state.changed(Change::Session(session.get().id)).await;
        deleted
    }

    async fn delete_all_by_user(&self, user_id: Uuid, realm_id: Uuid) -> Result<u64, SessionError> {
        let deleted = self.inner.delete_all_by_user(user_id, realm_id).await;
        self.state.changed(Change::UserSessions(user_id)).await;
        deleted
    }

    async fn delete_expired(&self, before: DateTime<Utc>, limit: u64) -> Result<u64, SessionError> {
        self.inner.delete_expired(before, limit).await
    }

    async fn update_last_seen(
        &self,
        session: &Scoped<UserSession>,
        slide: Option<SessionSlide>,
    ) -> Result<(), SessionError> {
        let updated = self.inner.update_last_seen(session, slide).await;
        if updated.is_ok() || matches!(updated, Err(SessionError::NotFound)) {
            self.state.changed(Change::Session(session.get().id)).await;
        }
        updated
    }

    async fn set_sso_token_hash(
        &self,
        session: &Scoped<UserSession>,
        sso_token_hash: &str,
    ) -> Result<(), SessionError> {
        self.inner.set_sso_token_hash(session, sso_token_hash).await
    }

    async fn reauthenticate(
        &self,
        session: &Scoped<UserSession>,
        keeps_later_expiry: bool,
    ) -> Result<(), SessionError> {
        let reauthenticated = self.inner.reauthenticate(session, keeps_later_expiry).await;
        self.state.changed(Change::Session(session.get().id)).await;
        reauthenticated
    }

    async fn clear_sso_token_hash(
        &self,
        session: &Scoped<UserSession>,
    ) -> Result<(), SessionError> {
        let cleared = self.inner.clear_sso_token_hash(session).await;
        self.state.changed(Change::Session(session.get().id)).await;
        cleared
    }

    async fn attach_device(
        &self,
        session: &Scoped<UserSession>,
        device_session_id: Uuid,
    ) -> Result<(), SessionError> {
        let attached = self.inner.attach_device(session, device_session_id).await;
        if attached.is_ok() {
            self.state.changed(Change::Session(session.get().id)).await;
        }
        attached
    }

    async fn detach_device(&self, session: &Scoped<UserSession>) -> Result<(), SessionError> {
        let detached = self.inner.detach_device(session).await;
        if detached.is_ok() {
            self.state.changed(Change::Session(session.get().id)).await;
        }
        detached
    }

    async fn rotate_sso_token_hash(
        &self,
        session: &Scoped<UserSession>,
        expected_sso_token_hash: &str,
        expected_device_session_id: Uuid,
        new_sso_token_hash: &str,
    ) -> Result<(), SessionError> {
        let rotated = self
            .inner
            .rotate_sso_token_hash(
                session,
                expected_sso_token_hash,
                expected_device_session_id,
                new_sso_token_hash,
            )
            .await;
        if rotated.is_ok() {
            self.state.changed(Change::Session(session.get().id)).await;
        }
        rotated
    }

    async fn detach_from_device(
        &self,
        session: &Scoped<UserSession>,
        expected_device_session_id: Uuid,
    ) -> Result<(), SessionError> {
        let detached = self
            .inner
            .detach_from_device(session, expected_device_session_id)
            .await;
        if detached.is_ok() {
            self.state.changed(Change::Session(session.get().id)).await;
        }
        detached
    }

    async fn find_resumable_by_device(
        &self,
        device_session_id: Uuid,
        realm_id: Uuid,
        active_sso_token_hash: Option<&str>,
        limit: u64,
    ) -> Result<Vec<UserSession>, SessionError> {
        self.inner
            .find_resumable_by_device(device_session_id, realm_id, active_sso_token_hash, limit)
            .await
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use chrono::{Duration as Span, Utc};
    use ferriskey_domain::realm::scope::{RealmScope, Unscoped};
    use ferriskey_domain::realm::{Realm, RealmId};
    use ferriskey_domain::session::entities::UserSession;
    use ferriskey_domain::session::ports::{MockUserSessionRepository, UserSessionRepository};
    use std::sync::Arc;
    use uuid::Uuid;

    use super::CachedUserSessionRepository;
    use crate::infrastructure::token_state::{Change, TokenState};

    const TTL: Duration = Duration::from_secs(60);

    fn session(realm_id: Uuid) -> UserSession {
        UserSession {
            id: Uuid::new_v4(),
            user_id: Uuid::new_v4(),
            realm_id,
            user_agent: None,
            ip_address: None,
            created_at: Utc::now(),
            expires_at: Utc::now() + Span::hours(1),
            last_seen_at: None,
            soft_expiry_duration: None,
            sso_token_hash: None,
            persistent: false,
            offline: false,
            authenticated_at: Utc::now(),
            device_session_id: None,
            authentication_factors: Vec::new(),
        }
    }

    fn cached(
        inner: MockUserSessionRepository,
    ) -> CachedUserSessionRepository<MockUserSessionRepository> {
        let (state, _feed) = TokenState::new(TTL);
        state.set_synced(true);

        CachedUserSessionRepository::new(Arc::new(inner), state)
    }

    fn finding(stored: Option<UserSession>, calls: usize) -> MockUserSessionRepository {
        let mut inner = MockUserSessionRepository::new();
        inner.expect_find_by_id().times(calls).returning(move |_| {
            let stored = stored.clone();
            Box::pin(async move { Ok(stored.map(Unscoped::new)) })
        });
        inner
    }

    fn scoped(session: UserSession) -> ferriskey_domain::realm::scope::Scoped<UserSession> {
        let mut realm = Realm::new("sessions".to_string());
        realm.id = RealmId::new(session.realm_id);
        Unscoped::new(session)
            .in_realm(&RealmScope::from_realm(realm))
            .expect("a session of its own realm")
    }

    #[tokio::test]
    async fn a_live_session_is_served_from_memory() {
        let live = session(Uuid::new_v4());
        let repository = cached(finding(Some(live.clone()), 1));

        let first = repository.find_by_id(live.id).await.expect("first");
        let second = repository.find_by_id(live.id).await.expect("second");

        assert_eq!(first.map(|s| s.across_realms().id), Some(live.id));
        assert_eq!(second.map(|s| s.across_realms().id), Some(live.id));
    }

    #[tokio::test]
    async fn a_missing_session_is_asked_about_every_time() {
        let repository = cached(finding(None, 2));
        let id = Uuid::new_v4();

        assert!(repository.find_by_id(id).await.expect("first").is_none());
        assert!(repository.find_by_id(id).await.expect("second").is_none());
    }

    #[tokio::test]
    async fn deleting_a_session_makes_the_next_read_go_to_the_store() {
        let live = session(Uuid::new_v4());
        let mut inner = finding(Some(live.clone()), 2);
        inner
            .expect_delete()
            .times(1)
            .returning(|_| Box::pin(async { Ok(()) }));
        let repository = cached(inner);
        repository.find_by_id(live.id).await.expect("warm");

        repository
            .delete(&scoped(live.clone()))
            .await
            .expect("delete");

        repository.find_by_id(live.id).await.expect("read again");
    }

    #[tokio::test]
    async fn ending_every_session_of_a_user_empties_the_cache() {
        let live = session(Uuid::new_v4());
        let mut inner = finding(Some(live.clone()), 2);
        inner
            .expect_delete_all_by_user()
            .times(1)
            .returning(|_, _| Box::pin(async { Ok(1) }));
        let repository = cached(inner);
        repository.find_by_id(live.id).await.expect("warm");

        repository
            .delete_all_by_user(live.user_id, live.realm_id)
            .await
            .expect("delete all");

        repository.find_by_id(live.id).await.expect("read again");
    }

    #[tokio::test]
    async fn a_read_overtaken_by_a_deletion_is_not_kept() {
        let live = session(Uuid::new_v4());
        let (state, _feed) = TokenState::new(TTL);
        state.set_synced(true);
        let racing = Arc::clone(&state);
        let stored = live.clone();
        let mut inner = MockUserSessionRepository::new();
        inner.expect_find_by_id().times(2).returning(move |_| {
            let racing = Arc::clone(&racing);
            let stored = stored.clone();
            Box::pin(async move {
                racing.changed(Change::Everything).await;
                Ok(Some(Unscoped::new(stored)))
            })
        });
        let repository = CachedUserSessionRepository::new(Arc::new(inner), state);

        repository.find_by_id(live.id).await.expect("first");
        repository.find_by_id(live.id).await.expect("second");
    }

    #[tokio::test]
    async fn a_read_overtaken_by_a_change_to_a_user_is_kept() {
        let live = session(Uuid::new_v4());
        let (state, _feed) = TokenState::new(TTL);
        state.set_synced(true);
        let racing = Arc::clone(&state);
        let stored = live.clone();
        let mut inner = MockUserSessionRepository::new();
        inner.expect_find_by_id().times(1).returning(move |_| {
            let racing = Arc::clone(&racing);
            let stored = stored.clone();
            Box::pin(async move {
                racing.changed(Change::User(Uuid::new_v4())).await;
                Ok(Some(Unscoped::new(stored)))
            })
        });
        let repository = CachedUserSessionRepository::new(Arc::new(inner), state);

        repository.find_by_id(live.id).await.expect("first");
        repository.find_by_id(live.id).await.expect("second");
    }

    #[tokio::test]
    async fn cutting_the_sso_secret_makes_the_next_read_go_to_the_store() {
        let live = session(Uuid::new_v4());
        let mut inner = finding(Some(live.clone()), 2);
        inner
            .expect_clear_sso_token_hash()
            .times(1)
            .returning(|_| Box::pin(async { Ok(()) }));
        let repository = cached(inner);
        repository.find_by_id(live.id).await.expect("warm");

        repository
            .clear_sso_token_hash(&scoped(live.clone()))
            .await
            .expect("clear");

        repository.find_by_id(live.id).await.expect("read again");
    }

    #[tokio::test]
    async fn attaching_a_session_to_a_device_makes_the_next_read_go_to_the_store() {
        let live = session(Uuid::new_v4());
        let mut inner = finding(Some(live.clone()), 2);
        inner
            .expect_attach_device()
            .times(1)
            .returning(|_, _| Box::pin(async { Ok(()) }));
        let repository = cached(inner);
        repository.find_by_id(live.id).await.expect("warm");

        repository
            .attach_device(&scoped(live.clone()), Uuid::new_v4())
            .await
            .expect("attach");

        repository.find_by_id(live.id).await.expect("read again");
    }

    #[tokio::test]
    async fn a_failed_attach_keeps_the_cache() {
        let live = session(Uuid::new_v4());
        let mut inner = finding(Some(live.clone()), 1);
        inner
            .expect_attach_device()
            .times(1)
            .returning(|_, _| Box::pin(async { Err(super::SessionError::UpdateError) }));
        let repository = cached(inner);
        repository.find_by_id(live.id).await.expect("warm");

        let attached = repository
            .attach_device(&scoped(live.clone()), Uuid::new_v4())
            .await;

        assert!(attached.is_err());
        repository.find_by_id(live.id).await.expect("still cached");
    }

    #[tokio::test]
    async fn rotating_the_sso_secret_makes_the_next_read_go_to_the_store() {
        let live = session(Uuid::new_v4());
        let mut inner = finding(Some(live.clone()), 2);
        inner
            .expect_rotate_sso_token_hash()
            .times(1)
            .returning(|_, _, _, _| Box::pin(async { Ok(()) }));
        let repository = cached(inner);
        repository.find_by_id(live.id).await.expect("warm");

        repository
            .rotate_sso_token_hash(&scoped(live.clone()), "old", Uuid::new_v4(), "new")
            .await
            .expect("rotated");

        repository.find_by_id(live.id).await.expect("read again");
    }

    #[tokio::test]
    async fn a_failed_rotation_keeps_the_cache() {
        let live = session(Uuid::new_v4());
        let mut inner = finding(Some(live.clone()), 1);
        inner
            .expect_rotate_sso_token_hash()
            .times(1)
            .returning(|_, _, _, _| Box::pin(async { Err(super::SessionError::NotFound) }));
        let repository = cached(inner);
        repository.find_by_id(live.id).await.expect("warm");

        let rotated = repository
            .rotate_sso_token_hash(&scoped(live.clone()), "old", Uuid::new_v4(), "new")
            .await;

        assert!(rotated.is_err());
        repository.find_by_id(live.id).await.expect("still cached");
    }

    #[tokio::test]
    async fn detaching_a_session_from_a_device_makes_the_next_read_go_to_the_store() {
        let live = session(Uuid::new_v4());
        let mut inner = finding(Some(live.clone()), 3);
        inner
            .expect_detach_device()
            .times(1)
            .returning(|_| Box::pin(async { Ok(()) }));
        inner
            .expect_detach_from_device()
            .times(1)
            .returning(|_, _| Box::pin(async { Ok(()) }));
        let repository = cached(inner);
        repository.find_by_id(live.id).await.expect("warm");

        repository
            .detach_device(&scoped(live.clone()))
            .await
            .expect("detach");
        repository.find_by_id(live.id).await.expect("read again");

        repository
            .detach_from_device(&scoped(live.clone()), Uuid::new_v4())
            .await
            .expect("detach from device");
        repository.find_by_id(live.id).await.expect("read again");
    }

    #[tokio::test]
    async fn a_failed_detach_keeps_the_cache() {
        let live = session(Uuid::new_v4());
        let mut inner = finding(Some(live.clone()), 1);
        inner
            .expect_detach_device()
            .times(1)
            .returning(|_| Box::pin(async { Err(super::SessionError::UpdateError) }));
        let repository = cached(inner);
        repository.find_by_id(live.id).await.expect("warm");

        assert!(
            repository
                .detach_device(&scoped(live.clone()))
                .await
                .is_err()
        );
        repository.find_by_id(live.id).await.expect("still cached");
    }

    #[tokio::test]
    async fn reauthenticating_a_session_makes_the_next_read_go_to_the_store() {
        let live = session(Uuid::new_v4());
        let mut inner = finding(Some(live.clone()), 2);
        inner
            .expect_reauthenticate()
            .times(1)
            .returning(|_, _| Box::pin(async { Ok(()) }));
        let repository = cached(inner);
        repository.find_by_id(live.id).await.expect("warm");

        repository
            .reauthenticate(&scoped(live.clone()), false)
            .await
            .expect("reauthenticate");

        repository.find_by_id(live.id).await.expect("read again");
    }

    #[tokio::test]
    async fn updating_last_seen_without_a_slide_invalidates_the_cached_session() {
        let live = session(Uuid::new_v4());
        let mut inner = finding(Some(live.clone()), 2);
        inner
            .expect_update_last_seen()
            .times(1)
            .returning(|_, slide| {
                assert!(slide.is_none());
                Box::pin(async { Ok(()) })
            });
        let repository = cached(inner);
        repository.find_by_id(live.id).await.expect("warm");

        repository
            .update_last_seen(&scoped(live.clone()), None)
            .await
            .expect("update_last_seen");

        repository.find_by_id(live.id).await.expect("read again");
    }

    #[tokio::test]
    async fn while_the_state_is_not_in_sync_every_read_goes_to_the_store() {
        let live = session(Uuid::new_v4());
        let (state, _feed) = TokenState::new(TTL);
        let repository =
            CachedUserSessionRepository::new(Arc::new(finding(Some(live.clone()), 3)), state);

        for _ in 0..3 {
            repository.find_by_id(live.id).await.expect("read");
        }
    }
}
