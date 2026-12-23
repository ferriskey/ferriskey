use std::panic::resume_unwind;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use ferriskey_domain::realm::scope::Unscoped;
use ferriskey_domain::session::entities::UserSession;
use tokio::sync::{mpsc, watch};
use uuid::Uuid;

use super::change::{Change, MOST_TARGETED_CHANGES, widened};
use super::subject::SubjectCaches;
use crate::infrastructure::common::TtlCache;

pub const LONGEST_TOKEN_STATE_TTL: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct TokenVerdict {
    pub(super) revoked: bool,
    pub(super) user_id: Uuid,
    pub(super) session_id: Option<Uuid>,
}

#[derive(Debug, Clone)]
pub(super) struct CachedSession {
    pub(super) owner: Option<Uuid>,
    pub(super) session: Option<Unscoped<UserSession>>,
}

impl CachedSession {
    pub(super) fn new(session: Option<Unscoped<UserSession>>) -> Self {
        let owner = session
            .clone()
            .map(|session| session.across_realms().user_id);

        Self { owner, session }
    }
}

#[derive(Debug)]
pub struct TokenState {
    sessions: TtlCache<Uuid, CachedSession>,
    unrevoked: TtlCache<String, TokenVerdict>,
    subject: SubjectCaches,
    generation: watch::Sender<u64>,
    token_generation: AtomicU64,
    subject_generation: AtomicU64,
    key_generation: AtomicU64,
    outbox: mpsc::UnboundedSender<Change>,
    synced: AtomicBool,
}

#[derive(Debug)]
pub struct ChangeFeed(mpsc::UnboundedReceiver<Change>);

impl ChangeFeed {
    pub async fn next(&mut self) -> Option<Vec<Change>> {
        let first = self.0.recv().await?;
        let mut changes = vec![first];
        while let Ok(change) = self.0.try_recv() {
            if changes.len() <= MOST_TARGETED_CHANGES && !changes.contains(&change) {
                changes.push(change);
            }
        }

        Some(widened(changes))
    }
}

impl TokenState {
    pub fn new(ttl: Duration) -> (Arc<Self>, ChangeFeed) {
        let ttl = ttl.min(LONGEST_TOKEN_STATE_TTL);
        let (outbox, feed) = mpsc::unbounded_channel();
        let state = Self {
            sessions: TtlCache::selectively_invalidated(ttl),
            unrevoked: TtlCache::selectively_invalidated(ttl),
            subject: SubjectCaches::new(ttl),
            generation: watch::channel(0).0,
            token_generation: AtomicU64::new(0),
            subject_generation: AtomicU64::new(0),
            key_generation: AtomicU64::new(0),
            outbox,
            synced: AtomicBool::new(false),
        };

        (Arc::new(state), ChangeFeed(feed))
    }

    pub(super) fn sessions(&self) -> &TtlCache<Uuid, CachedSession> {
        &self.sessions
    }

    pub(super) fn unrevoked(&self) -> &TtlCache<String, TokenVerdict> {
        &self.unrevoked
    }

    pub(super) fn subject(&self) -> &SubjectCaches {
        &self.subject
    }

    pub fn generation(&self) -> u64 {
        *self.generation.borrow()
    }

    pub(super) fn token_generation(&self) -> u64 {
        self.token_generation.load(Ordering::SeqCst)
    }

    pub(super) fn subject_generation(&self) -> u64 {
        self.subject_generation.load(Ordering::SeqCst)
    }

    pub fn key_generation(&self) -> u64 {
        self.key_generation.load(Ordering::SeqCst)
    }

    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.generation.subscribe()
    }

    pub fn synced(&self) -> bool {
        self.synced.load(Ordering::SeqCst)
    }

    pub fn set_synced(&self, synced: bool) {
        self.synced.store(synced, Ordering::SeqCst);
    }

    pub async fn changed(self: &Arc<Self>, change: Change) {
        self.changed_together([change]).await;
    }

    pub async fn changed_together<C>(self: &Arc<Self>, changes: C)
    where
        C: IntoIterator<Item = Change> + Send + 'static,
        C::IntoIter: Send,
    {
        let state = Arc::clone(self);
        run_to_completion(async move {
            for change in changes {
                state.changed_elsewhere(&change).await;
                let _ = state.outbox.send(change);
            }
        })
        .await;
    }

    pub async fn changed_elsewhere(&self, change: &Change) {
        self.generation.send_modify(|generation| *generation += 1);
        match *change {
            Change::Token(ref hash) => {
                moved(&self.token_generation);
                self.unrevoked.invalidate(hash.as_str()).await;
            }
            Change::Session(session_id) => {
                moved(&self.token_generation);
                self.sessions.invalidate(&session_id).await;
                self.unrevoked
                    .invalidate_where(move |_, verdict| verdict.session_id == Some(session_id));
            }
            Change::UserSessions(user_id) => {
                moved(&self.token_generation);
                self.sessions.invalidate_where(move |_, cached| {
                    cached.owner.is_none_or(|owner| owner == user_id)
                });
                self.unrevoked
                    .invalidate_where(move |_, verdict| verdict.user_id == user_id);
            }
            Change::User(user_id) => {
                moved(&self.subject_generation);
                self.subject.forget_user(user_id).await;
            }
            Change::Subjects => {
                moved(&self.subject_generation);
                self.subject.clear();
            }
            Change::Everything => {
                moved(&self.token_generation);
                moved(&self.subject_generation);
                moved(&self.key_generation);
                self.sessions.clear();
                self.unrevoked.clear();
                self.subject.clear();
            }
        }
    }
}

fn moved(generation: &AtomicU64) {
    generation.fetch_add(1, Ordering::SeqCst);
}

async fn run_to_completion<F>(work: F)
where
    F: Future<Output = ()> + Send + 'static,
{
    if let Err(failure) = tokio::spawn(work).await
        && failure.is_panic()
    {
        resume_unwind(failure.into_panic());
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use chrono::Utc;
    use ferriskey_domain::realm::scope::Unscoped;
    use ferriskey_domain::session::entities::UserSession;
    use uuid::Uuid;

    use tokio::sync::oneshot;
    use tokio::task::yield_now;

    use super::{
        CachedSession, MOST_TARGETED_CHANGES, TokenState, TokenVerdict, run_to_completion,
    };
    use crate::infrastructure::common::Retention;
    use crate::infrastructure::token_state::Change;
    use crate::infrastructure::token_state::test_support::abandoned_after_one_poll;

    const TTL: Duration = Duration::from_secs(60);

    struct Token {
        hash: String,
        user_id: Uuid,
        session_id: Uuid,
    }

    impl Token {
        fn of(user_id: Uuid) -> Self {
            Self {
                hash: Uuid::new_v4().simple().to_string(),
                user_id,
                session_id: Uuid::new_v4(),
            }
        }
    }

    fn synced() -> std::sync::Arc<TokenState> {
        let (state, _feed) = TokenState::new(TTL);
        state.set_synced(true);
        state
    }

    async fn check_token(state: &TokenState, token: &Token) -> bool {
        let loaded = AtomicUsize::new(0);
        state
            .unrevoked()
            .load(token.hash.as_str(), || async {
                loaded.fetch_add(1, Ordering::SeqCst);
                let verdict = TokenVerdict {
                    revoked: false,
                    user_id: token.user_id,
                    session_id: Some(token.session_id),
                };
                Ok::<_, String>((verdict, Retention::Keep))
            })
            .await
            .expect("load");
        loaded.load(Ordering::SeqCst) == 1
    }

    async fn find_session(state: &TokenState, token: &Token) -> bool {
        let loaded = AtomicUsize::new(0);
        state
            .sessions()
            .load(&token.session_id, || async {
                loaded.fetch_add(1, Ordering::SeqCst);
                let now = Utc::now();
                let session = UserSession {
                    id: token.session_id,
                    user_id: token.user_id,
                    realm_id: Uuid::new_v4(),
                    user_agent: None,
                    ip_address: None,
                    created_at: now,
                    expires_at: now + chrono::Duration::hours(1),
                    last_seen_at: None,
                    soft_expiry_duration: None,
                    sso_token_hash: None,
                    persistent: false,
                    offline: false,
                    authenticated_at: now,
                    device_session_id: None,
                    authentication_factors: Vec::new(),
                };
                let cached = CachedSession::new(Some(Unscoped::new(session)));
                Ok::<_, String>((cached, Retention::Keep))
            })
            .await
            .expect("load");
        loaded.load(Ordering::SeqCst) == 1
    }

    async fn read_user(state: &TokenState, user_id: Uuid) -> bool {
        let loaded = AtomicUsize::new(0);
        state
            .read_subject(
                &state.subject().user_roles,
                &user_id,
                |_| true,
                || async {
                    loaded.fetch_add(1, Ordering::SeqCst);
                    Ok::<_, String>(Vec::new())
                },
            )
            .await
            .expect("read");
        loaded.load(Ordering::SeqCst) == 1
    }

    async fn warm(state: &TokenState, tokens: &[&Token]) {
        for token in tokens {
            reloads(state, token).await;
        }
    }

    async fn reloads(state: &TokenState, token: &Token) -> (bool, bool, bool) {
        (
            check_token(state, token).await,
            find_session(state, token).await,
            read_user(state, token.user_id).await,
        )
    }

    #[tokio::test]
    async fn spec_2027_1_a_logout_drops_that_session_and_nothing_else() {
        let state = synced();
        let user = Uuid::new_v4();
        let (logged_out, sibling, stranger) =
            (Token::of(user), Token::of(user), Token::of(Uuid::new_v4()));
        warm(&state, &[&logged_out, &sibling, &stranger]).await;

        state.changed(Change::Session(logged_out.session_id)).await;

        assert_eq!(reloads(&state, &logged_out).await, (true, true, false));
        assert_eq!(reloads(&state, &sibling).await, (false, false, false));
        assert_eq!(reloads(&state, &stranger).await, (false, false, false));
    }

    #[tokio::test]
    async fn spec_2027_2_signing_a_user_out_everywhere_drops_only_that_user() {
        let state = synced();
        let user = Uuid::new_v4();
        let (first, second, stranger) =
            (Token::of(user), Token::of(user), Token::of(Uuid::new_v4()));
        warm(&state, &[&first, &second, &stranger]).await;

        state.changed(Change::UserSessions(user)).await;

        assert_eq!(reloads(&state, &first).await, (true, true, false));
        assert_eq!(reloads(&state, &second).await, (true, true, false));
        assert_eq!(reloads(&state, &stranger).await, (false, false, false));
    }

    #[tokio::test]
    async fn spec_2027_3_a_change_to_a_user_drops_only_what_is_read_about_that_user() {
        let state = synced();
        let (changed, stranger) = (Token::of(Uuid::new_v4()), Token::of(Uuid::new_v4()));
        warm(&state, &[&changed, &stranger]).await;

        state.changed(Change::User(changed.user_id)).await;

        assert_eq!(reloads(&state, &changed).await, (false, false, true));
        assert_eq!(reloads(&state, &stranger).await, (false, false, false));
    }

    #[tokio::test]
    async fn spec_2027_4_revoking_one_token_drops_only_that_token() {
        let state = synced();
        let user = Uuid::new_v4();
        let (revoked, sibling) = (Token::of(user), Token::of(user));
        warm(&state, &[&revoked, &sibling]).await;

        state.changed(Change::Token(revoked.hash.clone())).await;

        assert_eq!(reloads(&state, &revoked).await, (true, false, false));
        assert_eq!(reloads(&state, &sibling).await, (false, false, false));
    }

    #[tokio::test]
    async fn spec_2027_5_a_role_group_or_organization_change_keeps_sessions_and_tokens() {
        let state = synced();
        let token = Token::of(Uuid::new_v4());
        warm(&state, &[&token]).await;

        state.changed(Change::Subjects).await;

        assert_eq!(reloads(&state, &token).await, (false, false, true));
    }

    #[tokio::test]
    async fn spec_2027_6_everything_still_empties_every_cache() {
        let state = synced();
        let token = Token::of(Uuid::new_v4());
        warm(&state, &[&token]).await;

        state.changed_elsewhere(&Change::Everything).await;

        assert_eq!(reloads(&state, &token).await, (true, true, true));
    }

    #[tokio::test]
    async fn a_local_change_bumps_the_generation_and_is_published_once_per_kind() {
        let (state, mut feed) = TokenState::new(TTL);
        let session = Uuid::new_v4();

        state.changed(Change::Session(session)).await;
        state.changed(Change::Session(session)).await;
        state.changed(Change::Subjects).await;

        assert_eq!(state.generation(), 3);
        assert_eq!(
            feed.next().await,
            Some(vec![Change::Session(session), Change::Subjects])
        );
        drop(state);
        assert_eq!(feed.next().await, None);
    }

    #[tokio::test]
    async fn spec_2027_11_a_burst_of_changes_is_published_as_everything() {
        let (state, mut feed) = TokenState::new(TTL);

        for _ in 0..=MOST_TARGETED_CHANGES {
            state.changed(Change::Session(Uuid::new_v4())).await;
        }

        assert_eq!(feed.next().await, Some(vec![Change::Everything]));
    }

    #[tokio::test]
    async fn an_entry_loaded_after_a_change_is_kept() {
        let state = synced();
        let token = Token::of(Uuid::new_v4());
        warm(&state, &[&token]).await;

        state.changed(Change::Session(token.session_id)).await;
        reloads(&state, &token).await;

        assert_eq!(reloads(&state, &token).await, (false, false, false));
    }

    #[tokio::test]
    async fn each_change_moves_only_the_generations_of_the_caches_it_can_alter() {
        let id = Uuid::new_v4();
        let cases = [
            (Change::Token("hash".to_owned()), (1, 0, 0)),
            (Change::Session(id), (1, 0, 0)),
            (Change::UserSessions(id), (1, 0, 0)),
            (Change::User(id), (0, 1, 0)),
            (Change::Subjects, (0, 1, 0)),
            (Change::Everything, (1, 1, 1)),
        ];

        for (change, moved) in cases {
            let state = synced();

            state.changed_elsewhere(&change).await;

            assert_eq!(
                (
                    state.token_generation(),
                    state.subject_generation(),
                    state.key_generation()
                ),
                moved,
                "{change:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_change_seen_elsewhere_bumps_the_generation_without_publishing() {
        let (state, mut feed) = TokenState::new(TTL);

        state.changed_elsewhere(&Change::Everything).await;

        assert_eq!(state.generation(), 1);
        drop(state);
        assert_eq!(feed.next().await, None);
    }

    #[tokio::test]
    async fn a_change_is_announced_after_its_caller_gives_up() {
        let (state, mut feed) = TokenState::new(TTL);
        let logged_out = Uuid::new_v4();

        abandoned_after_one_poll(state.changed(Change::Session(logged_out))).await;
        drop(state);

        assert_eq!(feed.next().await, Some(vec![Change::Session(logged_out)]));
    }

    #[tokio::test]
    async fn work_goes_on_after_its_caller_gives_up() {
        let (finished, done) = oneshot::channel();
        let work = run_to_completion(async move {
            yield_now().await;
            let _ = finished.send(());
        });

        abandoned_after_one_poll(work).await;

        assert_eq!(done.await, Ok(()));
    }

    #[tokio::test]
    #[should_panic(expected = "the work failed")]
    async fn a_panic_in_the_work_reaches_its_caller() {
        run_to_completion(async { panic!("the work failed") }).await;
    }

    #[test]
    fn a_state_is_not_in_sync_until_the_listener_says_so() {
        let (state, _feed) = TokenState::new(TTL);
        assert!(!state.synced());

        state.set_synced(true);
        assert!(state.synced());

        state.set_synced(false);
        assert!(!state.synced());
    }
}
