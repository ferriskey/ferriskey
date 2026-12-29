use chrono::{TimeZone, Utc};
use sea_orm::sea_query::{CaseStatement, Func, SimpleExpr};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, Condition, DatabaseConnection, EntityTrait,
    QueryFilter, QueryTrait, Select, prelude::Expr,
};
use tracing::error;
use uuid::Uuid;

use crate::domain::common::pagination::{Page, PageRequest};
use crate::domain::realm::entities::{Scoped, Unscoped};
use crate::domain::session::{
    entities::{SessionError, SessionFilter, SessionSortField, UserSession},
    ports::UserSessionRepository,
};
use crate::domain::user::entities::User;
use crate::entity::user_sessions;
use crate::infrastructure::pagination::{SortColumn, contains, paginate, within_naive};
use ferriskey_domain::token_lifetime::SessionSlide;

impl SortColumn<user_sessions::Entity> for SessionSortField {
    fn column(&self) -> user_sessions::Column {
        match self {
            SessionSortField::LastSeenAt => user_sessions::Column::LastSeenAt,
            SessionSortField::ExpiresAt => user_sessions::Column::ExpiresAt,
            SessionSortField::CreatedAt => user_sessions::Column::CreatedAt,
        }
    }
}

fn listing_select(
    user_id: Uuid,
    realm_id: Uuid,
    filter: &SessionFilter,
) -> Select<user_sessions::Entity> {
    use user_sessions::Column;

    user_sessions::Entity::find()
        .filter(Column::UserId.eq(user_id))
        .filter(Column::RealmId.eq(realm_id))
        .filter(within_naive(Column::CreatedAt, &filter.created))
        .apply_if(filter.search.as_deref(), |select, value| {
            select.filter(
                Condition::any()
                    .add(contains(Column::IpAddress, value))
                    .add(contains(Column::UserAgent, value)),
            )
        })
        .apply_if(filter.ip_address.as_deref(), |select, value| {
            select.filter(contains(Column::IpAddress, value))
        })
        .apply_if(filter.user_agent.as_deref(), |select, value| {
            select.filter(contains(Column::UserAgent, value))
        })
        .apply_if(filter.persistent, |select, value| {
            select.filter(Column::Persistent.eq(value))
        })
        .apply_if(filter.active_only.then(Utc::now), |select, now| {
            select.filter(Column::ExpiresAt.gt(now.naive_utc()))
        })
}

fn factors_json(session: &UserSession) -> Result<serde_json::Value, SessionError> {
    serde_json::to_value(&session.authentication_factors).map_err(|e| {
        error!("Error serializing authentication factors: {:?}", e);
        SessionError::UpdateError
    })
}

impl From<crate::entity::user_sessions::Model> for UserSession {
    fn from(model: crate::entity::user_sessions::Model) -> Self {
        let created_at = Utc.from_utc_datetime(&model.created_at);
        let expires_at = Utc.from_utc_datetime(&model.expires_at);
        let last_seen_at = model.last_seen_at.map(|ref dt| Utc.from_utc_datetime(dt));

        UserSession {
            id: model.id,
            user_id: model.user_id,
            realm_id: model.realm_id,
            user_agent: model.user_agent,
            ip_address: model.ip_address,
            created_at,
            expires_at,
            last_seen_at,
            soft_expiry_duration: None,
            sso_token_hash: model.sso_token_hash,
            persistent: model.persistent,
            offline: model.offline,
            authenticated_at: model.authenticated_at.with_timezone(&Utc),
            device_session_id: model.device_session_id,
            authentication_factors: serde_json::from_value(model.authentication_factors)
                .unwrap_or_else(|e| {
                    error!(session_id = %model.id, error = %e, "Ignoring unreadable authentication factors");
                    Vec::new()
                }),
        }
    }
}

#[derive(Clone, Debug)]
pub struct PostgresUserSessionRepository {
    pub db: DatabaseConnection,
}

impl PostgresUserSessionRepository {
    pub fn new(db: DatabaseConnection) -> Self {
        Self { db }
    }
}

impl UserSessionRepository for PostgresUserSessionRepository {
    async fn create(&self, session: &UserSession) -> Result<(), SessionError> {
        let model = crate::entity::user_sessions::ActiveModel {
            id: Set(session.id),
            user_id: Set(session.user_id),
            realm_id: Set(session.realm_id),
            user_agent: Set(session.user_agent.clone()),
            ip_address: Set(session.ip_address.clone()),
            created_at: Set(session.created_at.naive_utc()),
            expires_at: Set(session.expires_at.naive_utc()),
            last_seen_at: Set(session.last_seen_at.map(|dt| dt.naive_utc())),
            sso_token_hash: Set(session.sso_token_hash.clone()),
            persistent: Set(session.persistent),
            offline: Set(session.offline),
            authenticated_at: Set(session.authenticated_at.fixed_offset()),
            device_session_id: Set(session.device_session_id),
            authentication_factors: Set(factors_json(session)?),
        };

        model.insert(&self.db).await.map_err(|e| {
            error!("Error creating user session: {:?}", e);
            SessionError::CreateError
        })?;

        Ok(())
    }

    async fn find_by_user_id(&self, user_id: &Uuid) -> Result<Unscoped<UserSession>, SessionError> {
        let session = crate::entity::user_sessions::Entity::find()
            .filter(crate::entity::user_sessions::Column::UserId.eq(*user_id))
            .one(&self.db)
            .await
            .map_err(|e| {
                error!("Error finding user session: {:?}", e);
                SessionError::NotFound
            })?
            .ok_or(SessionError::NotFound)?;

        Ok(Unscoped::new(session.into()))
    }

    async fn find_all_by_user_and_realm(
        &self,
        user_id: Uuid,
        realm_id: Uuid,
    ) -> Result<Vec<UserSession>, SessionError> {
        let sessions = crate::entity::user_sessions::Entity::find()
            .filter(crate::entity::user_sessions::Column::UserId.eq(user_id))
            .filter(crate::entity::user_sessions::Column::RealmId.eq(realm_id))
            .all(&self.db)
            .await
            .map_err(|e| {
                error!("Error listing user sessions: {:?}", e);
                SessionError::NotFound
            })?;

        Ok(sessions.into_iter().map(|m| m.into()).collect())
    }

    async fn list(
        &self,
        user: &Scoped<User>,
        request: &PageRequest<SessionFilter, SessionSortField>,
    ) -> Result<Page<UserSession>, SessionError> {
        let user = user.get();
        let select = listing_select(user.id, user.realm_id.into(), &request.filter);
        let (models, total) = paginate(&self.db, select, request).await.map_err(|e| {
            error!("Error listing user sessions: {:?}", e);
            SessionError::NotFound
        })?;

        Ok(Page::new(
            models.into_iter().map(UserSession::from).collect(),
            total,
            request.page,
            request.limit,
        ))
    }

    async fn find_by_sso_token_hash(
        &self,
        sso_token_hash: &str,
    ) -> Result<Option<Unscoped<UserSession>>, SessionError> {
        let session = crate::entity::user_sessions::Entity::find()
            .filter(crate::entity::user_sessions::Column::SsoTokenHash.eq(sso_token_hash))
            .one(&self.db)
            .await
            .map_err(|e| {
                error!("Error finding user session by sso token: {:?}", e);
                SessionError::NotFound
            })?;

        Ok(session.map(|m| Unscoped::new(UserSession::from(m))))
    }

    async fn find_by_id(
        &self,
        session_id: Uuid,
    ) -> Result<Option<Unscoped<UserSession>>, SessionError> {
        let session = crate::entity::user_sessions::Entity::find()
            .filter(crate::entity::user_sessions::Column::Id.eq(session_id))
            .one(&self.db)
            .await
            .map_err(|e| {
                error!("Error finding user session by id: {:?}", e);
                SessionError::NotFound
            })?;

        Ok(session.map(|m| Unscoped::new(m.into())))
    }

    async fn delete(&self, session: &Scoped<UserSession>) -> Result<(), SessionError> {
        crate::entity::user_sessions::Entity::delete_many()
            .filter(crate::entity::user_sessions::Column::Id.eq(session.get().id))
            .filter(crate::entity::user_sessions::Column::RealmId.eq(session.get().realm_id))
            .exec(&self.db)
            .await
            .map_err(|e| {
                error!("Error deleting user session: {:?}", e);
                SessionError::DeleteError
            })?;

        Ok(())
    }

    async fn delete_all_by_user(&self, user_id: Uuid, realm_id: Uuid) -> Result<u64, SessionError> {
        let result = crate::entity::user_sessions::Entity::delete_many()
            .filter(crate::entity::user_sessions::Column::UserId.eq(user_id))
            .filter(crate::entity::user_sessions::Column::RealmId.eq(realm_id))
            .exec(&self.db)
            .await
            .map_err(|e| {
                error!("Error deleting user sessions: {:?}", e);
                SessionError::DeleteError
            })?;

        Ok(result.rows_affected)
    }

    async fn delete_expired(
        &self,
        before: chrono::DateTime<chrono::Utc>,
        limit: u64,
    ) -> Result<u64, SessionError> {
        let oldest = sea_orm::sea_query::Query::select()
            .column(crate::entity::user_sessions::Column::Id)
            .from(crate::entity::user_sessions::Entity)
            .and_where(crate::entity::user_sessions::Column::ExpiresAt.lt(before.naive_utc()))
            .limit(limit)
            .to_owned();
        let result = crate::entity::user_sessions::Entity::delete_many()
            .filter(crate::entity::user_sessions::Column::Id.in_subquery(oldest))
            .exec(&self.db)
            .await
            .map_err(|e| {
                error!("Error deleting expired user sessions: {:?}", e);
                SessionError::DeleteError
            })?;

        Ok(result.rows_affected)
    }

    async fn update_last_seen(
        &self,
        session: &Scoped<UserSession>,
        slide: Option<SessionSlide>,
    ) -> Result<(), SessionError> {
        use crate::entity::user_sessions::{Column, Entity};

        let session = session.get();
        let now = Utc::now().naive_utc();
        let mut update = Entity::update_many()
            .col_expr(Column::LastSeenAt, Expr::value(now))
            .filter(Column::Id.eq(session.id))
            .filter(Column::RealmId.eq(session.realm_id));

        if let Some(slide) = slide {
            // The clients sharing the session slide it by their own lifetimes,
            // maybe at the same time: the latest expiry stands.
            let latest = Func::greatest([
                Expr::col(Column::ExpiresAt),
                Expr::value(slide.expires_at.naive_utc()),
            ]);
            let capped: SimpleExpr = match slide.no_later_than {
                Some(end) => Func::least([latest.into(), Expr::value(end.naive_utc())]).into(),
                None => latest.into(),
            };
            // `slide` was worked out from the login this session was read with.
            // A login recorded since then set its own expiry: keep it.
            let expiry = CaseStatement::new()
                .case(
                    Column::AuthenticatedAt.gt(session.authenticated_at.fixed_offset()),
                    Expr::col(Column::ExpiresAt),
                )
                .finally(capped);
            update = update
                .col_expr(Column::ExpiresAt, expiry.into())
                .filter(Column::ExpiresAt.gt(now));
        }

        let result = update.exec(&self.db).await.map_err(|e| {
            error!("Error recording a use of a user session: {:?}", e);
            SessionError::UpdateError
        })?;

        if slide.is_some() && result.rows_affected == 0 {
            return Err(SessionError::NotFound);
        }

        Ok(())
    }

    async fn set_sso_token_hash(
        &self,
        session: &Scoped<UserSession>,
        sso_token_hash: &str,
    ) -> Result<(), SessionError> {
        crate::entity::user_sessions::Entity::update_many()
            .col_expr(
                crate::entity::user_sessions::Column::SsoTokenHash,
                Expr::value(sso_token_hash),
            )
            .filter(crate::entity::user_sessions::Column::Id.eq(session.get().id))
            .filter(crate::entity::user_sessions::Column::RealmId.eq(session.get().realm_id))
            .exec(&self.db)
            .await
            .map_err(|e| {
                error!("Error setting sso_token_hash for user session: {:?}", e);
                SessionError::UpdateError
            })?;

        Ok(())
    }

    async fn reauthenticate(
        &self,
        session: &Scoped<UserSession>,
        keeps_later_expiry: bool,
    ) -> Result<(), SessionError> {
        let session = session.get();
        let expires_at: SimpleExpr = if keeps_later_expiry {
            Func::greatest([
                Expr::col(crate::entity::user_sessions::Column::ExpiresAt),
                Expr::value(session.expires_at.naive_utc()),
            ])
            .into()
        } else {
            Expr::value(session.expires_at.naive_utc())
        };
        let result = crate::entity::user_sessions::Entity::update_many()
            .col_expr(
                crate::entity::user_sessions::Column::SsoTokenHash,
                Expr::value(session.sso_token_hash.clone()),
            )
            .col_expr(
                crate::entity::user_sessions::Column::AuthenticatedAt,
                Expr::value(session.authenticated_at.fixed_offset()),
            )
            .col_expr(crate::entity::user_sessions::Column::ExpiresAt, expires_at)
            .col_expr(
                crate::entity::user_sessions::Column::Persistent,
                Expr::value(session.persistent),
            )
            .col_expr(
                crate::entity::user_sessions::Column::AuthenticationFactors,
                Expr::value(factors_json(session)?),
            )
            .filter(crate::entity::user_sessions::Column::Id.eq(session.id))
            .filter(crate::entity::user_sessions::Column::RealmId.eq(session.realm_id))
            .exec(&self.db)
            .await
            .map_err(|e| {
                error!("Error re-authenticating a user session: {:?}", e);
                SessionError::UpdateError
            })?;

        // A row revoked meanwhile must not come back to life as a success.
        if result.rows_affected == 0 {
            return Err(SessionError::NotFound);
        }

        Ok(())
    }

    async fn clear_sso_token_hash(
        &self,
        session: &Scoped<UserSession>,
    ) -> Result<(), SessionError> {
        crate::entity::user_sessions::Entity::update_many()
            .col_expr(
                crate::entity::user_sessions::Column::SsoTokenHash,
                Expr::value(Option::<String>::None),
            )
            .filter(crate::entity::user_sessions::Column::Id.eq(session.get().id))
            .filter(crate::entity::user_sessions::Column::RealmId.eq(session.get().realm_id))
            .exec(&self.db)
            .await
            .map_err(|e| {
                error!("Error clearing sso_token_hash for user session: {:?}", e);
                SessionError::UpdateError
            })?;

        Ok(())
    }

    async fn attach_device(
        &self,
        session: &Scoped<UserSession>,
        device_session_id: Uuid,
    ) -> Result<(), SessionError> {
        let result = crate::entity::user_sessions::Entity::update_many()
            .col_expr(
                crate::entity::user_sessions::Column::DeviceSessionId,
                Expr::value(Some(device_session_id)),
            )
            .filter(crate::entity::user_sessions::Column::Id.eq(session.get().id))
            .filter(crate::entity::user_sessions::Column::RealmId.eq(session.get().realm_id))
            .exec(&self.db)
            .await
            .map_err(|e| {
                error!("Error attaching a user session to a device: {:?}", e);
                SessionError::UpdateError
            })?;

        if result.rows_affected == 0 {
            return Err(SessionError::NotFound);
        }

        Ok(())
    }

    async fn detach_device(&self, session: &Scoped<UserSession>) -> Result<(), SessionError> {
        crate::entity::user_sessions::Entity::update_many()
            .col_expr(
                crate::entity::user_sessions::Column::DeviceSessionId,
                Expr::value(Option::<Uuid>::None),
            )
            .filter(crate::entity::user_sessions::Column::Id.eq(session.get().id))
            .filter(crate::entity::user_sessions::Column::RealmId.eq(session.get().realm_id))
            .exec(&self.db)
            .await
            .map_err(|e| {
                error!("Error detaching a user session from its device: {:?}", e);
                SessionError::UpdateError
            })?;

        Ok(())
    }

    async fn rotate_sso_token_hash(
        &self,
        session: &Scoped<UserSession>,
        expected_sso_token_hash: &str,
        expected_device_session_id: Uuid,
        new_sso_token_hash: &str,
    ) -> Result<(), SessionError> {
        use crate::entity::user_sessions::{Column, Entity};

        let result = Entity::update_many()
            .col_expr(Column::SsoTokenHash, Expr::value(new_sso_token_hash))
            .filter(Column::Id.eq(session.get().id))
            .filter(Column::RealmId.eq(session.get().realm_id))
            .filter(Column::SsoTokenHash.eq(expected_sso_token_hash))
            .filter(Column::DeviceSessionId.eq(expected_device_session_id))
            .exec(&self.db)
            .await
            .map_err(|e| {
                error!("Error rotating sso_token_hash for user session: {:?}", e);
                SessionError::UpdateError
            })?;

        if result.rows_affected == 0 {
            return Err(SessionError::NotFound);
        }

        Ok(())
    }

    async fn detach_from_device(
        &self,
        session: &Scoped<UserSession>,
        expected_device_session_id: Uuid,
    ) -> Result<(), SessionError> {
        use crate::entity::user_sessions::{Column, Entity};

        let result = Entity::update_many()
            .col_expr(Column::SsoTokenHash, Expr::value(Option::<String>::None))
            .col_expr(Column::DeviceSessionId, Expr::value(Option::<Uuid>::None))
            .filter(Column::Id.eq(session.get().id))
            .filter(Column::RealmId.eq(session.get().realm_id))
            .filter(Column::DeviceSessionId.eq(expected_device_session_id))
            .exec(&self.db)
            .await
            .map_err(|e| {
                error!("Error detaching a user session from its device: {:?}", e);
                SessionError::UpdateError
            })?;

        if result.rows_affected == 0 {
            return Err(SessionError::NotFound);
        }

        Ok(())
    }

    async fn find_resumable_by_device(
        &self,
        device_session_id: Uuid,
        realm_id: Uuid,
        active_sso_token_hash: Option<&str>,
        limit: u64,
    ) -> Result<Vec<UserSession>, SessionError> {
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let sessions = crate::entity::user_sessions::Entity::find()
            .from_raw_sql(sea_orm::Statement::from_sql_and_values(
                sea_orm::DbBackend::Postgres,
                r#"SELECT * FROM (
  SELECT DISTINCT ON (user_id) *
  FROM user_sessions
  WHERE device_session_id = $1 AND realm_id = $2
    AND sso_token_hash IS NOT NULL AND expires_at > NOW()
    AND EXISTS (
      SELECT 1 FROM users WHERE users.id = user_sessions.user_id AND users.enabled
    )
  ORDER BY user_id, (sso_token_hash = $3) DESC NULLS LAST, last_seen_at DESC NULLS LAST,
    created_at DESC, id
) AS best
ORDER BY (sso_token_hash = $3) DESC NULLS LAST, last_seen_at DESC NULLS LAST,
  created_at DESC, id
LIMIT $4"#,
                [
                    device_session_id.into(),
                    realm_id.into(),
                    active_sso_token_hash.map(str::to_owned).into(),
                    limit.into(),
                ],
            ))
            .all(&self.db)
            .await
            .map_err(|e| {
                error!("Error listing the resumable sessions of a device: {:?}", e);
                SessionError::NotFound
            })?;

        Ok(sessions.into_iter().map(UserSession::from).collect())
    }
}

#[cfg(test)]
mod tests {
    use sea_orm::{DbBackend, QueryTrait};
    use uuid::Uuid;

    use chrono::{Duration, TimeZone, Utc};
    use ferriskey_domain::token_lifetime::SessionSlide;

    use super::{PostgresUserSessionRepository, listing_select};
    use crate::domain::common::pagination::DateRange;
    use crate::domain::realm::entities::Scoped;
    use crate::domain::session::entities::{SessionError, SessionFilter, UserSession};
    use crate::domain::session::ports::UserSessionRepository;
    use crate::infrastructure::sealed_secrets_testing::migrated_schema;

    fn sql(filter: &SessionFilter) -> String {
        listing_select(Uuid::nil(), Uuid::max(), filter)
            .build(DbBackend::Postgres)
            .to_string()
    }

    #[test]
    fn listing_is_always_bound_to_the_user_and_its_realm() {
        let sql = sql(&SessionFilter::default());
        assert!(
            str::contains(
                &sql,
                r#""user_sessions"."user_id" = '00000000-0000-0000-0000-000000000000'"#
            ),
            "{sql}"
        );
        assert!(
            str::contains(
                &sql,
                r#""user_sessions"."realm_id" = 'ffffffff-ffff-ffff-ffff-ffffffffffff'"#
            ),
            "{sql}"
        );
        assert!(!str::contains(&sql, "ILIKE"), "{sql}");
        assert!(!str::contains(&sql, r#""persistent" ="#), "{sql}");
    }

    #[test]
    fn ip_address_and_user_agent_are_escaped_contains_matches() {
        let sql = sql(&SessionFilter {
            ip_address: Some("10.%".to_string()),
            user_agent: Some("fire_".to_string()),
            ..SessionFilter::default()
        });
        assert!(
            str::contains(&sql, r#""user_sessions"."ip_address" ILIKE E'%10.\\%%'"#),
            "{sql}"
        );
        assert!(
            str::contains(&sql, r#""user_sessions"."user_agent" ILIKE E'%fire\\_%'"#),
            "{sql}"
        );
    }

    #[test]
    fn search_matches_the_ip_address_or_the_user_agent() {
        let sql = sql(&SessionFilter {
            search: Some("a%".to_string()),
            ..SessionFilter::default()
        });
        assert!(
            str::contains(
                &sql,
                r#"(("user_sessions"."ip_address" ILIKE E'%a\\%%') OR ("user_sessions"."user_agent" ILIKE E'%a\\%%'))"#
            ),
            "{sql}"
        );
    }

    #[test]
    fn created_range_bounds_the_creation_date() {
        let sql = sql(&SessionFilter {
            created: DateRange::new(
                Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).single(),
                Utc.with_ymd_and_hms(2026, 2, 1, 0, 0, 0).single(),
            ),
            ..SessionFilter::default()
        });
        assert!(
            str::contains(
                &sql,
                r#""user_sessions"."created_at" >= '2026-01-01 00:00:00.000000'"#
            ),
            "{sql}"
        );
        assert!(
            str::contains(
                &sql,
                r#""user_sessions"."created_at" < '2026-02-01 00:00:00.000000'"#
            ),
            "{sql}"
        );
    }

    #[test]
    fn active_only_leaves_out_the_expired_sessions() {
        let active = sql(&SessionFilter {
            active_only: true,
            ..SessionFilter::default()
        });
        assert!(
            active.contains(r#""user_sessions"."expires_at" > '"#),
            "{active}"
        );

        let all = sql(&SessionFilter::default());
        assert!(!all.contains(r#""expires_at" >"#), "{all}");
    }

    #[test]
    fn persistent_is_an_exact_match() {
        let sql = sql(&SessionFilter {
            persistent: Some(true),
            ..SessionFilter::default()
        });
        assert!(
            str::contains(&sql, r#""user_sessions"."persistent" = TRUE"#),
            "{sql}"
        );
    }

    struct Stored {
        sessions: PostgresUserSessionRepository,
        session: Scoped<UserSession>,
        pool: sqlx::PgPool,
    }

    impl Stored {
        /// A session stored by its repository, ending in `lifetime`.
        async fn ending_in(lifetime: Duration) -> Self {
            let schema = migrated_schema("user_session_repository_test").await;
            let user_id = Uuid::new_v4();
            let realm_id = Uuid::from(schema.realm.id());
            sqlx::query("INSERT INTO users (id, realm_id, username) VALUES ($1, $2, 'alice')")
                .bind(user_id)
                .bind(realm_id)
                .execute(&schema.pool)
                .await
                .expect("insert user");
            let sessions = PostgresUserSessionRepository::new(schema.db);
            let session = UserSession::new(user_id, realm_id, None, None, lifetime, None);
            sessions.create(&session).await.expect("create session");
            // Read back so `authenticated_at` has Postgres microsecond precision.
            let session = sessions
                .find_by_id(session.id)
                .await
                .expect("read created session")
                .expect("the created session exists");

            Self {
                sessions,
                session: session.in_realm(&schema.realm).expect("same realm"),
                pool: schema.pool,
            }
        }

        async fn slide(&self, slide: SessionSlide) -> Result<(), SessionError> {
            self.sessions
                .update_last_seen(&self.session, Some(slide))
                .await
        }

        /// Seconds between the login and the stored expiry.
        async fn lasts(&self) -> i64 {
            let stored = self
                .sessions
                .find_by_id(self.session.get().id)
                .await
                .expect("read session")
                .expect("the session exists")
                .across_realms();
            (stored.expires_at - self.session.get().authenticated_at).num_seconds()
        }

        fn after(&self, seconds: i64) -> chrono::DateTime<Utc> {
            self.session.get().authenticated_at + Duration::seconds(seconds)
        }
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn overlapping_slides_never_bring_the_expiry_forward() {
        let stored = Stored::ending_in(Duration::seconds(600)).await;

        let slides = [900, 300, 3_600, 60, 1_800, 3_599, 1_200, 2_400].map(|seconds| {
            stored.slide(SessionSlide {
                expires_at: stored.after(seconds),
                no_later_than: None,
            })
        });
        for slid in futures::future::join_all(slides).await {
            slid.expect("slide");
        }
        assert_eq!(stored.lasts().await, 3_600);

        stored
            .slide(SessionSlide {
                expires_at: stored.after(700),
                no_later_than: Some(stored.after(7_200)),
            })
            .await
            .expect("a late write");
        assert_eq!(stored.lasts().await, 3_600);
        stored.pool.close().await;
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_slide_stops_at_the_maximum_and_leaves_a_later_login_alone() {
        let stored = Stored::ending_in(Duration::seconds(6_000)).await;

        stored
            .slide(SessionSlide {
                expires_at: stored.after(9_000),
                no_later_than: Some(stored.after(3_000)),
            })
            .await
            .expect("slide");
        assert_eq!(stored.lasts().await, 3_000);

        sqlx::query(
            "UPDATE user_sessions SET authenticated_at = authenticated_at + INTERVAL '1 second'",
        )
        .execute(&stored.pool)
        .await
        .expect("record a login");
        stored
            .slide(SessionSlide {
                expires_at: stored.after(9_000),
                no_later_than: None,
            })
            .await
            .expect("slide");
        assert_eq!(stored.lasts().await, 3_000, "the login set the expiry");
        stored.pool.close().await;
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_slide_never_revives_an_expired_session() {
        let stored = Stored::ending_in(Duration::seconds(-60)).await;

        let slid = stored
            .slide(SessionSlide {
                expires_at: stored.after(3_600),
                no_later_than: None,
            })
            .await;

        assert!(matches!(slid, Err(SessionError::NotFound)), "{slid:?}");
        assert_eq!(stored.lasts().await, -60);
        stored.pool.close().await;
    }
}
