use std::sync::Arc;
use std::time::Duration;

use sqlx::PgPool;
use sqlx::postgres::{PgListener, PgPoolOptions};
use tokio::time::{Instant, interval, sleep, timeout};
use tracing::warn;
use uuid::Uuid;

use super::change::{self, Change};
use super::state::{ChangeFeed, TokenState};

const CHANNEL: &str = "ferriskey_token_state";
const HEARTBEAT_PREFIX: &str = "ping:";
const CHANGES_MARK: char = '|';
const HEARTBEAT_EVERY: Duration = Duration::from_secs(15);
const SILENCE_LIMIT: Duration = Duration::from_secs(45);
const ANNOUNCE_TIMEOUT: Duration = Duration::from_secs(5);
const FIRST_RETRY: Duration = Duration::from_secs(1);
const LONGEST_RETRY: Duration = Duration::from_secs(30);
const MAX_IDENTIFIER_BYTES: usize = 63;

/// The spaces PostgreSQL skips around a listed name.
/// Unicode spaces stay in the name.
const SEARCH_PATH_SPACES: [char; 6] = [' ', '\t', '\n', '\r', '\x0b', '\x0c'];

/// Keeps `state` in step with replicas of its schema.
///
/// NOTIFY reaches every session of the database.
/// An announcement names its replica, then its schema: `<replica>/<schema>`.
/// A schema list names no schema.
/// Nor does a name PostgreSQL would cut at 63 bytes.
/// Nor does `$user`, the schema of the role.
/// Nor does a name with a backslash.
/// A schema can start with `ping:`, like a heartbeat.
/// So the replica comes first.
/// No change can then look like a heartbeat.
/// The schema is named as PostgreSQL resolves it.
/// A replica ignores announcements of another named schema.
pub fn spawn_token_state_sync(
    pool: &PgPool,
    schema: &str,
    state: Arc<TokenState>,
    feed: ChangeFeed,
) {
    let options = pool.connect_options().as_ref().clone();
    let announcing = PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(ANNOUNCE_TIMEOUT)
        .connect_lazy_with(options.clone());
    let listening = PgPoolOptions::new()
        .max_connections(1)
        .connect_lazy_with(options);
    let origin = new_origin(schema);

    tokio::spawn(publish(announcing, origin.clone(), feed));
    tokio::spawn(listen(listening, origin, state));
}

async fn publish(pool: PgPool, origin: String, mut feed: ChangeFeed) {
    let mut heartbeat = interval(HEARTBEAT_EVERY);

    loop {
        tokio::select! {
            changes = feed.next() => {
                let Some(changes) = changes else {
                    return;
                };
                announce_until_sent(&pool, &announcement(&origin, &changes)).await;
            }
            _ = heartbeat.tick() => {
                let _ = announce(&pool, &format!("{HEARTBEAT_PREFIX}{origin}")).await;
            }
        }
    }
}

async fn announce_until_sent(pool: &PgPool, payload: &str) {
    let mut retry = FIRST_RETRY;

    while !announce(pool, payload).await {
        sleep(retry).await;
        retry = (retry * 2).min(LONGEST_RETRY);
    }
}

async fn announce(pool: &PgPool, payload: &str) -> bool {
    let sent = timeout(
        ANNOUNCE_TIMEOUT,
        sqlx::query("SELECT pg_notify($1, $2)")
            .bind(CHANNEL)
            .bind(payload)
            .execute(pool),
    )
    .await;

    match sent {
        Ok(Ok(_)) => true,
        Ok(Err(error)) => {
            warn!(%error, "could not tell the other replicas that tokens or sessions changed");
            false
        }
        Err(_) => {
            warn!("timed out telling the other replicas that tokens or sessions changed");
            false
        }
    }
}

async fn listen(pool: PgPool, origin: String, state: Arc<TokenState>) {
    let mut retry = FIRST_RETRY;

    loop {
        match subscribe(&pool).await {
            Ok(mut listener) => {
                retry = FIRST_RETRY;
                state.changed_elsewhere(&Change::Everything).await;
                state.set_synced(true);
                relay(&mut listener, &origin, &state, SILENCE_LIMIT).await;
                state.set_synced(false);
            }
            Err(error) => warn!(%error, "could not listen for token and session changes"),
        }

        sleep(retry).await;
        retry = (retry * 2).min(LONGEST_RETRY);
    }
}

async fn subscribe(pool: &PgPool) -> Result<PgListener, sqlx::Error> {
    let mut listener = PgListener::connect_with(pool).await?;
    listener.listen(CHANNEL).await?;

    Ok(listener)
}

async fn relay(listener: &mut PgListener, origin: &str, state: &TokenState, silence: Duration) {
    let quiet = sleep(silence);
    tokio::pin!(quiet);

    loop {
        tokio::select! {
            received = listener.try_recv() => match received {
                Ok(Some(notification)) => react(notification.payload(), origin, state).await,
                Ok(None) => state.changed_elsewhere(&Change::Everything).await,
                Err(error) => {
                    warn!(%error, "the token and session change listener stopped");
                    return;
                }
            },
            _ = &mut quiet => {
                warn!("the token and session change listener heard nothing, reconnecting");
                return;
            }
        }
        quiet.as_mut().reset(Instant::now() + silence);
    }
}

async fn react(payload: &str, origin: &str, state: &TokenState) {
    if payload.starts_with(HEARTBEAT_PREFIX) || replica_of(payload) == replica_of(origin) {
        return;
    }

    // A replica announces no schema when legacy or unnameable.
    // Its announcement empties every cache.
    // It empties its own on every announcement.
    // Ignoring either serves revoked sessions until expiry.
    if let (Some(theirs), Some(ours)) = (schema_of(payload), schema_of(origin))
        && theirs != ours
    {
        return;
    }

    for change in changes_of(payload) {
        state.changed_elsewhere(&change).await;
    }
}

fn announcement(origin: &str, changes: &[Change]) -> String {
    let (replica, schema) = match origin.split_once('/') {
        Some((replica, _)) => (replica, &origin[replica.len()..]),
        None => (origin, ""),
    };

    format!("{replica}{CHANGES_MARK}{}{schema}", change::encode(changes))
}

fn head_of(announcement: &str) -> &str {
    announcement
        .split_once('/')
        .map_or(announcement, |(head, _)| head)
}

fn replica_of(announcement: &str) -> &str {
    let head = head_of(announcement);
    head.split_once(CHANGES_MARK)
        .map_or(head, |(replica, _)| replica)
}

fn changes_of(announcement: &str) -> Vec<Change> {
    head_of(announcement).split_once(CHANGES_MARK).map_or_else(
        || vec![Change::Everything],
        |(_, changes)| change::decode(changes),
    )
}

/// A comma marks a `search_path` list.
/// A quoted name holding one counts too, to be safe.
/// A list or an overlong name names no schema.
/// So do a backslash and `$user`.
fn new_origin(schema: &str) -> String {
    let replica = Uuid::new_v4();
    let canonical = canonical_schema(schema);

    // PostgreSQL reads a backslash as an escape.
    // So `pub\lic` can reach `public`.
    let marked = schema.contains([',', '\\']);

    // PostgreSQL cuts a name at 63 bytes.
    // So a longer name can reach a 63-byte schema.
    let unnameable = marked || canonical.len() > MAX_IDENTIFIER_BYTES;

    // `$user` names the schema of the role.
    // Another replica may spell that name out.
    if unnameable || canonical == "$user" {
        return replica.to_string();
    }

    format!("{replica}/{canonical}")
}

/// The schema an announcement names, if any.
fn schema_of(announcement: &str) -> Option<&str> {
    announcement.split_once('/').map(|(_, schema)| schema)
}

/// The schema as PostgreSQL resolves it.
///
/// ASCII spaces around a name are ignored.
/// An unquoted name is lowercased.
/// A quoted name keeps its case.
/// Inside, `""` is one quote.
fn canonical_schema(schema: &str) -> String {
    let schema = schema.trim_matches(SEARCH_PATH_SPACES);

    match schema
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
    {
        Some(quoted) => quoted.replace("\"\"", "\""),
        None => schema.to_ascii_lowercase(),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use sqlx::PgPool;
    use tokio::sync::watch;

    use super::*;

    const LISTENING_AT_LAST: Duration = Duration::from_secs(20);

    #[test]
    fn spec_2027_7_an_announcement_names_its_replica_then_its_changes_then_its_schema() {
        let session = Uuid::new_v4();
        let origin = new_origin("public");
        let replica = replica_of(&origin).to_owned();

        let sent = announcement(&origin, &[Change::Session(session)]);

        assert_eq!(sent, format!("{replica}|s:{session}/public"));
        assert_eq!(replica_of(&sent), replica);
        assert_eq!(changes_of(&sent), vec![Change::Session(session)]);
        assert_eq!(schema_of(&sent), schema_of(&origin));
    }

    #[test]
    fn spec_2027_7_a_replica_without_a_schema_still_names_its_changes() {
        let user = Uuid::new_v4();
        let origin = new_origin("public,public");

        let sent = announcement(&origin, &[Change::User(user)]);

        assert_eq!(schema_of(&sent), None);
        assert_eq!(changes_of(&sent), vec![Change::User(user)]);
    }

    #[test]
    fn spec_2027_8_an_announcement_of_an_older_replica_empties_everything() {
        assert_eq!(
            changes_of("another-replica/public"),
            vec![Change::Everything]
        );
        assert_eq!(changes_of("another-replica"), vec![Change::Everything]);
    }

    #[test]
    fn spec_2027_8_an_older_replica_reads_the_schema_of_a_new_announcement() {
        let origin = new_origin("public");

        let sent = announcement(&origin, &[Change::Session(Uuid::new_v4())]);

        assert_eq!(
            sent.split_once('/').map(|(_, schema)| schema),
            Some("public")
        );
    }

    #[tokio::test]
    async fn spec_2027_9_a_replica_ignores_its_own_targeted_announcement() {
        let (state, _feed) = TokenState::new(Duration::from_secs(60));
        let origin = new_origin("public");

        react(
            &announcement(&origin, &[Change::Session(Uuid::new_v4())]),
            &origin,
            &state,
        )
        .await;

        assert_eq!(state.generation(), 0);
    }

    #[tokio::test]
    async fn spec_2027_9_a_targeted_announcement_of_another_replica_is_applied_once_per_change() {
        let (state, _feed) = TokenState::new(Duration::from_secs(60));
        let changes = [Change::Session(Uuid::new_v4()), Change::Subjects];

        react(
            &announcement(&new_origin("public"), &changes),
            &new_origin("public"),
            &state,
        )
        .await;

        assert_eq!(state.generation(), 2);
    }

    #[tokio::test]
    async fn a_foreign_announcement_empties_the_caches() {
        let (state, _feed) = TokenState::new(Duration::from_secs(60));

        react("another-replica", "this-replica", &state).await;

        assert_eq!(state.generation(), 1);
    }

    #[tokio::test]
    async fn a_replica_ignores_its_own_announcement_and_every_heartbeat() {
        let (state, _feed) = TokenState::new(Duration::from_secs(60));

        react("this-replica", "this-replica", &state).await;
        react("ping:another-replica", "this-replica", &state).await;
        react("ping:this-replica", "this-replica", &state).await;

        assert_eq!(state.generation(), 0);
    }

    #[tokio::test]
    async fn an_announcement_of_another_schema_leaves_the_caches_alone() {
        let (state, _feed) = TokenState::new(Duration::from_secs(60));

        react(
            "another-replica/oidc_other",
            "this-replica/oidc_mine",
            &state,
        )
        .await;

        assert_eq!(state.generation(), 0);
    }

    #[tokio::test]
    async fn an_announcement_of_the_same_schema_or_without_one_empties_the_caches() {
        let (state, _feed) = TokenState::new(Duration::from_secs(60));

        react(
            "another-replica/oidc_mine",
            "this-replica/oidc_mine",
            &state,
        )
        .await;
        react("another-replica", "this-replica/oidc_mine", &state).await;

        assert_eq!(state.generation(), 2);
    }

    #[test]
    fn an_unquoted_schema_is_folded_to_lowercase_as_postgresql_does() {
        assert_eq!(canonical_schema("PUBLIC"), canonical_schema("public"));
        assert_eq!(canonical_schema("Oidc_Mine"), "oidc_mine");
    }

    #[test]
    fn a_quoted_schema_keeps_its_case() {
        assert_eq!(canonical_schema("\"Public\""), "Public");
        assert_ne!(canonical_schema("\"Public\""), canonical_schema("public"));
        assert_eq!(canonical_schema("\"a\"\"B\""), "a\"B");
        assert_eq!(canonical_schema("\"public\""), canonical_schema("PUBLIC"));
    }

    #[tokio::test]
    async fn announcements_of_two_spellings_of_one_schema_empty_the_caches() {
        let (state, _feed) = TokenState::new(Duration::from_secs(60));

        react(&new_origin("PUBLIC"), &new_origin("public"), &state).await;

        assert_eq!(state.generation(), 1);
    }

    #[tokio::test]
    async fn a_change_from_a_schema_named_like_a_heartbeat_empties_the_caches() {
        let (state, _feed) = TokenState::new(Duration::from_secs(60));

        react(
            &new_origin("\"ping:tenant\""),
            &new_origin("\"ping:tenant\""),
            &state,
        )
        .await;

        assert_eq!(state.generation(), 1);
    }

    #[tokio::test]
    async fn a_heartbeat_is_ignored_whatever_the_schema_of_its_replica() {
        let schemas = ["public", "other", "\"ping:tenant\"", "public,public"];

        let mut emptied = Vec::new();
        for schema in schemas {
            let (state, _feed) = TokenState::new(Duration::from_secs(60));
            react(
                &format!("{HEARTBEAT_PREFIX}{}", new_origin(schema)),
                &new_origin(schema),
                &state,
            )
            .await;
            if state.generation() > 0 {
                emptied.push(schema);
            }
        }

        assert!(
            emptied.is_empty(),
            "a heartbeat emptied the caches: {emptied:?}"
        );
    }

    #[tokio::test]
    async fn a_schema_with_a_slash_is_compared_whole() {
        let (state, _feed) = TokenState::new(Duration::from_secs(60));

        react(&new_origin("\"a/b\""), &new_origin("\"a\""), &state).await;
        assert_eq!(state.generation(), 0);

        react(&new_origin("\"a/b\""), &new_origin("\"a/b\""), &state).await;
        assert_eq!(state.generation(), 1);
    }

    #[tokio::test]
    async fn a_schema_list_and_a_single_schema_empty_each_other() {
        let (state, _feed) = TokenState::new(Duration::from_secs(60));

        react(&new_origin("public,public"), &new_origin("public"), &state).await;
        react(&new_origin("public"), &new_origin("public,public"), &state).await;
        react(
            &new_origin("public,public"),
            &new_origin("public,public"),
            &state,
        )
        .await;

        assert_eq!(state.generation(), 3);
    }

    #[tokio::test]
    async fn a_quoted_name_holding_a_comma_is_taken_for_a_list() {
        let (state, _feed) = TokenState::new(Duration::from_secs(60));

        react(&new_origin("\"a,b\""), &new_origin("other"), &state).await;

        assert_eq!(state.generation(), 1);
    }

    #[test]
    fn a_name_over_63_bytes_names_no_schema() {
        assert!(schema_of(&new_origin(&"a".repeat(64))).is_none());
        assert!(schema_of(&new_origin(&"é".repeat(32))).is_none());
    }

    #[test]
    fn a_name_of_63_bytes_keeps_its_schema() {
        let quoted_63 = format!("\"{}\"", "a".repeat(63));
        let multibyte_63 = format!("{}a", "é".repeat(31));

        assert!(schema_of(&new_origin(&"a".repeat(63))).is_some());
        assert!(schema_of(&new_origin(&quoted_63)).is_some());
        assert!(schema_of(&new_origin(&multibyte_63)).is_some());
    }

    #[test]
    fn spaces_around_a_name_are_ignored() {
        assert_eq!(canonical_schema(" public "), "public");
        assert_eq!(canonical_schema("  PUBLIC "), canonical_schema("public"));
        assert_eq!(canonical_schema(" \"Public\" "), "Public");
        assert_eq!(canonical_schema(" \" a \" "), " a ");

        for space in [' ', '\t', '\n', '\r', '\x0b', '\x0c'] {
            assert_eq!(canonical_schema(&format!("{space}public{space}")), "public");
        }
    }

    #[test]
    fn a_name_with_a_backslash_names_no_schema() {
        assert!(schema_of(&new_origin("pub\\lic")).is_none());
        assert!(schema_of(&new_origin("public")).is_some());
    }

    #[test]
    fn the_user_placeholder_names_no_schema() {
        assert!(schema_of(&new_origin("$user")).is_none());
        assert!(schema_of(&new_origin("\"$user\"")).is_none());
    }

    #[tokio::test]
    async fn a_unicode_space_stays_part_of_the_name() {
        for space in ['\u{a0}', '\u{85}', '\u{3000}'] {
            let (state, _feed) = TokenState::new(Duration::from_secs(60));

            react(
                &new_origin(&format!("public{space}")),
                &new_origin(&format!("\"public{space}\"")),
                &state,
            )
            .await;

            assert_eq!(state.generation(), 1, "U+{:04X} was trimmed", space as u32);
        }
    }

    #[tokio::test]
    async fn two_spellings_of_one_overlong_name_empty_the_caches() {
        let (state, _feed) = TokenState::new(Duration::from_secs(60));
        let kept = "a".repeat(63);
        let spelled_longer = format!("{kept}b");

        react(&new_origin(&spelled_longer), &new_origin(&kept), &state).await;
        react(&new_origin(&kept), &new_origin(&spelled_longer), &state).await;

        assert_eq!(state.generation(), 2);
    }

    // A schema-less announcement empties every replica of the database.
    // A database test sending one would empty its neighbours' caches.
    async fn replica(pool: &PgPool, schema: &str) -> Arc<TokenState> {
        let (state, feed) = TokenState::new(Duration::from_secs(60));
        let mut ready = state.subscribe();
        spawn_token_state_sync(pool, schema, Arc::clone(&state), feed);

        wait_past(&mut ready, 0).await;
        state
    }

    async fn wait_past(generation: &mut watch::Receiver<u64>, seen: u64) {
        tokio::time::timeout(LISTENING_AT_LAST, generation.wait_for(|now| *now > seen))
            .await
            .expect("the generation moved in time")
            .expect("the state is alive");
    }

    async fn pool() -> PgPool {
        let url = std::env::var("DATABASE_URL").unwrap_or_else(|_| {
            "postgres://ferriskey:ferriskey@localhost:5432/ferriskey".to_string()
        });

        PgPool::connect(&url).await.expect("connect")
    }

    async fn checked_against_the_store(state: &TokenState, session_id: Uuid) -> bool {
        use std::sync::atomic::{AtomicBool, Ordering};

        use crate::infrastructure::common::Retention;
        use crate::infrastructure::token_state::state::TokenVerdict;

        let loaded = AtomicBool::new(false);
        state
            .unrevoked()
            .load(session_id.to_string().as_str(), || async {
                loaded.store(true, Ordering::SeqCst);
                let verdict = TokenVerdict {
                    revoked: false,
                    user_id: Uuid::nil(),
                    session_id: Some(session_id),
                };
                Ok::<_, String>((verdict, Retention::Keep))
            })
            .await
            .expect("load");
        loaded.load(Ordering::SeqCst)
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn spec_2027_10_a_logout_on_one_replica_drops_only_that_session_on_the_other() {
        let pool = pool().await;
        let schema = format!("token_state_{}", Uuid::new_v4().simple());
        let first = replica(&pool, &schema).await;
        let second = replica(&pool, &schema).await;
        let (logged_out, untouched) = (Uuid::new_v4(), Uuid::new_v4());
        checked_against_the_store(&second, logged_out).await;
        checked_against_the_store(&second, untouched).await;
        let mut watching = second.subscribe();
        let seen = second.generation();

        first.changed(Change::Session(logged_out)).await;

        wait_past(&mut watching, seen).await;
        assert!(checked_against_the_store(&second, logged_out).await);
        assert!(!checked_against_the_store(&second, untouched).await);
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_change_on_one_replica_empties_the_other() {
        let pool = pool().await;
        let first = replica(&pool, "public").await;
        let second = replica(&pool, "public").await;
        let mut watching = second.subscribe();
        let seen = second.generation();

        first.changed(Change::Everything).await;

        wait_past(&mut watching, seen).await;
        assert!(second.synced());
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_change_reaches_a_replica_whose_schema_is_spelled_in_another_case() {
        let pool = pool().await;
        let schema = format!("token_state_{}", Uuid::new_v4().simple());
        let first = replica(&pool, &schema).await;
        let second = replica(&pool, &schema.to_uppercase()).await;
        let mut watching = second.subscribe();
        let seen = second.generation();

        first.changed(Change::Everything).await;

        wait_past(&mut watching, seen).await;
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_change_reaches_a_replica_whose_schema_is_named_like_a_heartbeat() {
        let pool = pool().await;
        let schema = format!("\"ping:tenant_{}\"", Uuid::new_v4().simple());
        let first = replica(&pool, &schema).await;
        let second = replica(&pool, &schema).await;
        let mut watching = second.subscribe();
        let seen = second.generation();

        first.changed(Change::Everything).await;

        wait_past(&mut watching, seen).await;
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_change_in_one_schema_leaves_the_replicas_of_another_schema_alone() {
        let pool = pool().await;
        let mine = format!("token_state_{}", Uuid::new_v4().simple());
        let theirs = format!("token_state_{}", Uuid::new_v4().simple());
        let first = replica(&pool, &mine).await;
        let sibling = replica(&pool, &mine).await;
        let stranger = replica(&pool, &theirs).await;
        let (mut sibling_moves, sibling_seen) = (sibling.subscribe(), sibling.generation());
        let (mut stranger_moves, stranger_seen) = (stranger.subscribe(), stranger.generation());

        first.changed(Change::Everything).await;

        // The sibling hearing the change proves it was sent.
        // The stranger shares the channel, so it heard it too.
        wait_past(&mut sibling_moves, sibling_seen).await;
        let stranger_moved = tokio::time::timeout(
            Duration::from_secs(1),
            stranger_moves.wait_for(|now| *now > stranger_seen),
        )
        .await
        .is_ok();
        assert!(
            !stranger_moved,
            "a change in another schema emptied the caches"
        );
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_listener_that_hears_nothing_gives_up_instead_of_waiting_forever() {
        let pool = pool().await;
        let (state, _feed) = TokenState::new(Duration::from_secs(60));
        let mut listener = subscribe(&pool).await.expect("subscribe");

        let returned = tokio::time::timeout(
            LISTENING_AT_LAST,
            relay(&mut listener, "origin", &state, Duration::from_millis(300)),
        )
        .await;

        assert!(returned.is_ok(), "the relay never gave up");
    }
}
