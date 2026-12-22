use chrono::{DateTime, FixedOffset, NaiveDateTime, Utc};
use sea_orm::ExprTrait;
use sea_orm::{
    ActiveModelTrait,
    ActiveValue::Set,
    ColumnTrait, Condition, ConnectionTrait, DatabaseConnection, DbBackend, DbErr, EntityTrait,
    ModelTrait, QueryFilter, QuerySelect, QueryTrait, Select, SqlErr, Statement, UpdateMany,
    sea_query::{Expr, Func},
};
use tracing::{error, instrument};
use uuid::Uuid;

use crate::domain::{
    common::{
        entities::app_errors::CoreError,
        pagination::{Page, PageRequest},
    },
    realm::entities::{RealmId, RealmScope, Scoped, Unscoped},
    user::{
        entities::{
            FailedLoginOutcome, LockoutPolicy, RequiredAction, UnlockUserOutcome, User, UserConfig,
            UserFilter, UserSortField,
        },
        ports::UserRepository,
        value_objects::{CreateUserRequest, EmailReconciliation, UpdateUserRequest},
    },
};
use crate::entity::{organization_group_members, organization_members, user_role, users};
use crate::infrastructure::pagination::{SortColumn, contains, paginate, within_naive};

impl SortColumn<users::Entity> for UserSortField {
    fn column(&self) -> users::Column {
        match self {
            UserSortField::Username => users::Column::Username,
            UserSortField::Email => users::Column::Email,
            UserSortField::Firstname => users::Column::Firstname,
            UserSortField::Lastname => users::Column::Lastname,
            UserSortField::Enabled => users::Column::Enabled,
            UserSortField::CreatedAt => users::Column::CreatedAt,
            UserSortField::UpdatedAt => users::Column::UpdatedAt,
        }
    }
}

fn search(value: &str) -> Condition {
    Condition::any()
        .add(contains(users::Column::Username, value))
        .add(contains(users::Column::Email, value))
        .add(contains(users::Column::Firstname, value))
        .add(contains(users::Column::Lastname, value))
}

fn listing_select(realm_id: Uuid, filter: &UserFilter) -> Select<users::Entity> {
    users::Entity::find()
        .filter(users::Column::RealmId.eq(realm_id))
        .filter(within_naive(users::Column::CreatedAt, &filter.created))
        .apply_if(filter.search.as_deref(), |select, value| {
            select.filter(search(value))
        })
        .apply_if(filter.username.as_deref(), |select, value| {
            select.filter(contains(users::Column::Username, value))
        })
        .apply_if(filter.email.as_deref(), |select, value| {
            select.filter(contains(users::Column::Email, value))
        })
        .apply_if(filter.firstname.as_deref(), |select, value| {
            select.filter(contains(users::Column::Firstname, value))
        })
        .apply_if(filter.lastname.as_deref(), |select, value| {
            select.filter(contains(users::Column::Lastname, value))
        })
        .apply_if(filter.enabled, |select, value| {
            select.filter(users::Column::Enabled.eq(value))
        })
        .apply_if(filter.email_verified, |select, value| {
            select.filter(users::Column::EmailVerified.eq(value))
        })
        .apply_if(filter.service_account, |select, value| {
            select.filter(if value {
                users::Column::ClientId.is_not_null()
            } else {
                users::Column::ClientId.is_null()
            })
        })
        .apply_if(filter.ids.as_deref(), |select, ids| {
            select.filter(users::Column::Id.is_in(ids.iter().copied()))
        })
        .apply_if(filter.role_id, |select, role_id| {
            select.filter(
                users::Column::Id.in_subquery(
                    user_role::Entity::find()
                        .select_only()
                        .column(user_role::Column::UserId)
                        .filter(user_role::Column::RoleId.eq(role_id))
                        .into_query(),
                ),
            )
        })
        .apply_if(filter.not_in_group, |select, group_id| {
            select.filter(
                users::Column::Id.not_in_subquery(
                    organization_group_members::Entity::find()
                        .select_only()
                        .column(organization_group_members::Column::UserId)
                        .filter(organization_group_members::Column::GroupId.eq(group_id))
                        .into_query(),
                ),
            )
        })
        .apply_if(filter.not_in_organization, |select, organization_id| {
            select.filter(
                users::Column::Id.not_in_subquery(
                    organization_members::Entity::find()
                        .select_only()
                        .column(organization_members::Column::UserId)
                        .filter(organization_members::Column::OrganizationId.eq(organization_id))
                        .into_query(),
                ),
            )
        })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UserUniqueViolation {
    Id,
    Email,
    Username,
}

fn classify_user_unique_violation_message(message: &str) -> Option<UserUniqueViolation> {
    let err_str = message.to_lowercase();

    if err_str.contains("users_pkey") || err_str.contains("key (id)") {
        Some(UserUniqueViolation::Id)
    } else if err_str.contains("unique_username_realm_id")
        || err_str.contains("unique_lower_username_per_realm")
        || err_str.contains("key (username")
        || err_str.contains("key (realm_id, lower(username")
        || err_str.contains("username, realm_id")
    {
        Some(UserUniqueViolation::Username)
    } else if err_str.contains("unique_email_per_realm")
        || err_str.contains("unique_lower_email_per_realm")
        || err_str.contains("key (email")
        || err_str.contains("key (realm_id, lower(email")
        || err_str.contains("email, realm_id")
    {
        Some(UserUniqueViolation::Email)
    } else {
        None
    }
}

fn classify_user_unique_violation(err: &DbErr) -> Option<UserUniqueViolation> {
    match err.sql_err()? {
        SqlErr::UniqueConstraintViolation(message) => {
            classify_user_unique_violation_message(&message)
        }
        _ => None,
    }
}

fn reset_lockout_update(user_id: Uuid) -> UpdateMany<users::Entity> {
    users::Entity::update_many()
        .col_expr(users::Column::FailedLoginAttempts, Expr::value(0))
        .col_expr(
            users::Column::FirstFailedLoginAt,
            Expr::value(None::<DateTime<FixedOffset>>),
        )
        .col_expr(
            users::Column::LockedUntil,
            Expr::value(None::<DateTime<FixedOffset>>),
        )
        .col_expr(users::Column::ConsecutiveLockouts, Expr::value(0))
        .col_expr(
            users::Column::FirstLockoutAt,
            Expr::value(None::<DateTime<FixedOffset>>),
        )
        .filter(users::Column::Id.eq(user_id))
        .filter(users::Column::PermanentlyLocked.eq(false))
        .filter(
            Condition::any()
                .add(users::Column::LockedUntil.is_null())
                .add(Expr::col(users::Column::LockedUntil).lte(Expr::cust("NOW()"))),
        )
        .filter(
            Condition::any()
                .add(users::Column::FailedLoginAttempts.ne(0))
                .add(users::Column::FirstFailedLoginAt.is_not_null())
                .add(users::Column::LockedUntil.is_not_null())
                .add(users::Column::ConsecutiveLockouts.ne(0))
                .add(users::Column::FirstLockoutAt.is_not_null()),
        )
}

fn reconcile_email_update(
    user_id: Uuid,
    reconciliation: &EmailReconciliation,
    now: NaiveDateTime,
) -> UpdateMany<users::Entity> {
    match reconciliation {
        EmailReconciliation::VerifyMatching { email } => users::Entity::update_many()
            .col_expr(users::Column::EmailVerified, Expr::value(true))
            .col_expr(users::Column::UpdatedAt, Expr::value(now))
            .filter(users::Column::Id.eq(user_id))
            .filter(users::Column::EmailVerified.eq(false))
            .filter(
                Expr::expr(Func::lower(Expr::col(users::Column::Email))).eq(email.to_lowercase()),
            ),
        EmailReconciliation::BackfillMissing { email, verified } => users::Entity::update_many()
            .col_expr(users::Column::Email, Expr::value(Some(email.clone())))
            .col_expr(users::Column::EmailVerified, Expr::value(*verified))
            .col_expr(users::Column::UpdatedAt, Expr::value(now))
            .filter(users::Column::Id.eq(user_id))
            .filter(users::Column::Email.is_null()),
    }
}

#[derive(Debug, Clone)]
pub struct PostgresUserRepository {
    pub db: DatabaseConnection,
}

impl PostgresUserRepository {
    pub fn new(db: DatabaseConnection) -> Self {
        Self { db }
    }

    async fn required_actions_of(
        &self,
        user: &users::Model,
    ) -> Result<Vec<RequiredAction>, CoreError> {
        user.find_related(crate::entity::user_required_actions::Entity)
            .all(&self.db)
            .await
            .map_err(|_| CoreError::InternalServerError)?
            .into_iter()
            .map(|action| {
                action
                    .action
                    .try_into()
                    .map_err(|_| CoreError::InternalServerError)
            })
            .collect()
    }
}

fn user_with_required_actions(
    user_model: users::Model,
    actions: Vec<crate::entity::user_required_actions::Model>,
) -> Result<User, CoreError> {
    let required_actions = actions
        .into_iter()
        .map(|action| {
            action
                .action
                .try_into()
                .map_err(|_| CoreError::InternalServerError)
        })
        .collect::<Result<Vec<RequiredAction>, CoreError>>()?;

    let mut user: User = user_model.into();
    user.required_actions = required_actions;

    Ok(user)
}

pub(crate) async fn insert_user<C: ConnectionTrait>(
    db: &C,
    dto: CreateUserRequest,
) -> Result<User, CoreError> {
    let user = User::new(UserConfig {
        id: dto.id,
        client_id: dto.client_id,
        email: dto.email,
        email_verified: dto.email_verified,
        enabled: dto.enabled,
        firstname: dto.firstname,
        lastname: dto.lastname,
        username: dto.username,
        realm_id: dto.realm_id,
    });

    let model = crate::entity::users::ActiveModel {
        id: Set(user.id),
        realm_id: Set(user.realm_id.into()),
        username: Set(user.username),
        firstname: Set(user.firstname),
        lastname: Set(user.lastname),
        email: Set(user.email),
        email_verified: Set(user.email_verified),
        enabled: Set(user.enabled),
        client_id: Set(user.client_id),
        created_at: Set(user.created_at.naive_utc()),
        updated_at: Set(user.updated_at.naive_utc()),
        failed_login_attempts: Set(0),
        locked_until: Set(None),
        first_failed_login_at: Set(None),
        consecutive_lockouts: Set(0),
        first_lockout_at: Set(None),
        permanently_locked: Set(false),
        permanently_locked_at: Set(None),
        federation_provider_id: Set(None),
        locale: Set(user.locale),
    };

    let inserted =
        model
            .insert(db)
            .await
            .map_err(|e| match classify_user_unique_violation(&e) {
                Some(UserUniqueViolation::Id) => CoreError::UserIdAlreadyExists,
                Some(UserUniqueViolation::Email) => CoreError::EmailAlreadyExists,
                Some(UserUniqueViolation::Username) => CoreError::UsernameAlreadyExists,
                None => {
                    error!("error creating user: {:?}", e);
                    CoreError::InternalServerError
                }
            })?;

    Ok(inserted.into())
}

impl UserRepository for PostgresUserRepository {
    async fn create_user(&self, dto: CreateUserRequest) -> Result<User, CoreError> {
        insert_user(&self.db, dto).await
    }

    async fn find_by_username(
        &self,
        username: String,
        realm_id: RealmId,
    ) -> Result<Option<User>, CoreError> {
        let found = crate::entity::users::Entity::find()
            .filter(
                sea_orm::sea_query::Expr::expr(sea_orm::sea_query::Func::lower(
                    sea_orm::sea_query::Expr::col(crate::entity::users::Column::Username),
                ))
                .eq(username.trim().to_lowercase()),
            )
            .filter(crate::entity::users::Column::RealmId.eq::<Uuid>(realm_id.into()))
            .find_with_related(crate::entity::user_required_actions::Entity)
            .all(&self.db)
            .await
            .map_err(|e| {
                error!("error retrieving user by username: {:?}", e);
                CoreError::NotFound
            })?;

        found
            .into_iter()
            .next()
            .map(|(user_model, actions)| user_with_required_actions(user_model, actions))
            .transpose()
    }

    async fn get_by_username(
        &self,
        username: String,
        realm_id: RealmId,
    ) -> Result<User, CoreError> {
        self.find_by_username(username, realm_id)
            .await?
            .ok_or(CoreError::NotFound)
    }

    #[instrument]
    async fn get_by_client_id(&self, client_id: Uuid) -> Result<Unscoped<User>, CoreError> {
        let user = crate::entity::users::Entity::find()
            .filter(crate::entity::users::Column::ClientId.eq(client_id))
            .one(&self.db)
            .await
            .map_err(|e| {
                error!("Error retrieving user by client ID: {:?}", e);
                CoreError::InternalServerError
            })?
            .ok_or(CoreError::NotFound)?;

        let user = user.into();
        Ok(Unscoped::new(user))
    }

    async fn get_by_id(&self, id: Uuid) -> Result<Unscoped<User>, CoreError> {
        let users_model = crate::entity::users::Entity::find()
            .filter(crate::entity::users::Column::Id.eq(id))
            .find_also_related(crate::entity::realms::Entity)
            .all(&self.db)
            .await
            .map_err(|e| {
                error!("Error retrieving user by ID: {:?}", e);
                CoreError::InternalServerError
            })?;

        let (user_model, realm_model) =
            users_model.into_iter().next().ok_or(CoreError::NotFound)?;

        let required_actions = self.required_actions_of(&user_model).await?;

        let mut user: User = user_model.into();
        user.required_actions = required_actions;
        if let Some(realm_model) = realm_model {
            user.realm = Some(realm_model.into());
        }

        Ok(Unscoped::new(user))
    }

    async fn get_by_id_fresh(&self, id: Uuid) -> Result<Unscoped<User>, CoreError> {
        self.get_by_id(id).await
    }

    async fn get_by_id_without_relations(&self, id: Uuid) -> Result<Unscoped<User>, CoreError> {
        let user_model = crate::entity::users::Entity::find_by_id(id)
            .one(&self.db)
            .await
            .map_err(|e| {
                error!("Error retrieving user by ID: {:?}", e);
                CoreError::InternalServerError
            })?
            .ok_or(CoreError::NotFound)?;

        Ok(Unscoped::new(user_model.into()))
    }

    async fn list(
        &self,
        scope: &RealmScope,
        request: &PageRequest<UserFilter, UserSortField>,
    ) -> Result<Page<User>, CoreError> {
        let select = listing_select(scope.id().into(), &request.filter);
        let (models, total) = paginate(&self.db, select, request).await.map_err(|e| {
            error!("error listing users: {:?}", e);
            CoreError::InternalServerError
        })?;

        Ok(Page::new(
            models.into_iter().map(User::from).collect(),
            total,
            request.page,
            request.limit,
        ))
    }

    async fn get_by_email(
        &self,
        email: &str,
        realm_id: RealmId,
    ) -> Result<Option<User>, CoreError> {
        let found = crate::entity::users::Entity::find()
            .filter(
                sea_orm::sea_query::Expr::expr(sea_orm::sea_query::Func::lower(
                    sea_orm::sea_query::Expr::col(crate::entity::users::Column::Email),
                ))
                .eq(email.trim().to_lowercase()),
            )
            .filter(crate::entity::users::Column::RealmId.eq::<Uuid>(realm_id.into()))
            .find_with_related(crate::entity::user_required_actions::Entity)
            .all(&self.db)
            .await
            .map_err(|e| {
                error!("Error retrieving user by email: {:?}", e);
                CoreError::InternalServerError
            })?;

        found
            .into_iter()
            .next()
            .map(|(user_model, actions)| user_with_required_actions(user_model, actions))
            .transpose()
    }

    async fn bulk_delete_user(&self, realm_id: RealmId, ids: Vec<Uuid>) -> Result<u64, CoreError> {
        let rows = crate::entity::users::Entity::delete_many()
            .filter(
                Condition::all()
                    .add(crate::entity::users::Column::Id.is_in(ids.clone()))
                    .add(crate::entity::users::Column::ClientId.is_null())
                    .add(crate::entity::users::Column::RealmId.eq(Uuid::from(realm_id))),
            )
            .exec(&self.db)
            .await
            .map_err(|e| {
                error!("error deleting users: {:?}", e);
                CoreError::NotFound
            })?;

        Ok(rows.rows_affected)
    }

    async fn delete_user(&self, user: &Scoped<User>) -> Result<u64, CoreError> {
        let rows = crate::entity::users::Entity::delete_by_id(user.get().id)
            .exec(&self.db)
            .await
            .map_err(|_| CoreError::InternalServerError)?;

        Ok(rows.rows_affected)
    }

    async fn update_user(
        &self,
        user: &Scoped<User>,
        dto: UpdateUserRequest,
    ) -> Result<User, CoreError> {
        let user = crate::entity::users::Entity::find()
            .filter(crate::entity::users::Column::Id.eq(user.get().id))
            .one(&self.db)
            .await
            .map_err(|_| CoreError::NotFound)?;

        let user = user.ok_or(CoreError::NotFound)?;

        let mut active_model: crate::entity::users::ActiveModel = user.into();

        if let Some(username) = dto.username {
            active_model.username = Set(username);
        }
        active_model.firstname = Set(dto.firstname);
        active_model.lastname = Set(dto.lastname);
        active_model.email = Set(dto.email);
        active_model.email_verified = Set(dto.email_verified);
        active_model.enabled = Set(dto.enabled);

        let updated_user =
            active_model.update(&self.db).await.map_err(
                |e| match classify_user_unique_violation(&e) {
                    Some(UserUniqueViolation::Id) => CoreError::UserIdAlreadyExists,
                    Some(UserUniqueViolation::Email) => CoreError::EmailAlreadyExists,
                    Some(UserUniqueViolation::Username) => CoreError::UsernameAlreadyExists,
                    None => {
                        error!("error updating user: {:?}", e);
                        CoreError::InternalServerError
                    }
                },
            )?;

        Ok(updated_user.into())
    }

    #[instrument(skip(self), err)]
    async fn update_locale(
        &self,
        user: &Scoped<User>,
        locale: Option<String>,
    ) -> Result<User, CoreError> {
        let user = crate::entity::users::Entity::find()
            .filter(crate::entity::users::Column::Id.eq(user.get().id))
            .one(&self.db)
            .await
            .map_err(|e| {
                error!("error finding user for locale update: {:?}", e);
                CoreError::InternalServerError
            })?
            .ok_or(CoreError::NotFound)?;

        let mut active_model: crate::entity::users::ActiveModel = user.into();
        active_model.locale = Set(locale);

        let updated_user = active_model.update(&self.db).await.map_err(|e| {
            error!("error updating user locale: {:?}", e);
            CoreError::InternalServerError
        })?;

        Ok(updated_user.into())
    }

    #[instrument(skip(self), err)]
    async fn reconcile_email(
        &self,
        user: &Scoped<User>,
        reconciliation: EmailReconciliation,
    ) -> Result<User, CoreError> {
        let user_id = user.get().id;
        let updated = reconcile_email_update(user_id, &reconciliation, Utc::now().naive_utc())
            .exec_with_returning(&self.db)
            .await
            .map_err(|e| match classify_user_unique_violation(&e) {
                Some(UserUniqueViolation::Id) => CoreError::UserIdAlreadyExists,
                Some(UserUniqueViolation::Email) => CoreError::EmailAlreadyExists,
                Some(UserUniqueViolation::Username) => CoreError::UsernameAlreadyExists,
                None => {
                    error!("error reconciling user email: {:?}", e);
                    CoreError::InternalServerError
                }
            })?
            .into_iter()
            .next();

        if let Some(model) = updated {
            return Ok(model.into());
        }

        let current = users::Entity::find_by_id(user_id)
            .one(&self.db)
            .await
            .map_err(|e| {
                error!("error finding user after email reconciliation: {:?}", e);
                CoreError::InternalServerError
            })?
            .ok_or(CoreError::NotFound)?;

        Ok(current.into())
    }

    #[instrument(skip(self), err)]
    async fn increment_failed_login_attempts(
        &self,
        user_id: Uuid,
        now: DateTime<Utc>,
        policy: LockoutPolicy,
    ) -> Result<FailedLoginOutcome, CoreError> {
        let now_fixed = now.fixed_offset();
        let effective_lock_window = policy.effective_lock_window_seconds();

        const RECORD_FAILURE_SQL: &str = r#"
WITH state AS (
    SELECT
        id,
        permanently_locked,
        (NOT permanently_locked AND locked_until IS NOT NULL AND locked_until > $2::TIMESTAMPTZ) AS is_temporarily_locked,
        (permanently_locked OR (locked_until IS NOT NULL AND locked_until > $2::TIMESTAMPTZ)) AS is_actively_locked,
        CASE
            WHEN $7::INT IS NOT NULL
                 AND first_failed_login_at IS NOT NULL
                 AND $2::TIMESTAMPTZ >= first_failed_login_at + make_interval(secs => $7::INT)
            THEN 1
            ELSE LEAST(GREATEST(failed_login_attempts, 0), 2147483646) + 1
        END AS next_attempts,
        CASE
            WHEN first_failed_login_at IS NULL
                 OR ($7::INT IS NOT NULL
                     AND $2::TIMESTAMPTZ >= first_failed_login_at + make_interval(secs => $7::INT))
            THEN $2::TIMESTAMPTZ
            ELSE first_failed_login_at
        END AS next_first_failure,
        CASE
            WHEN $9::INT IS NOT NULL
                 AND first_lockout_at IS NOT NULL
                 AND $2::TIMESTAMPTZ >= first_lockout_at + make_interval(secs => $9::INT)
            THEN 0
            ELSE GREATEST(consecutive_lockouts, 0)
        END AS active_lockouts,
        CASE
            WHEN first_lockout_at IS NULL
                 OR ($9::INT IS NOT NULL
                     AND $2::TIMESTAMPTZ >= first_lockout_at + make_interval(secs => $9::INT))
            THEN $2::TIMESTAMPTZ
            ELSE first_lockout_at
        END AS active_first_lockout_at
    FROM users
    WHERE id = $1
    FOR UPDATE
),
computed AS (
    SELECT
        id,
        permanently_locked,
        is_temporarily_locked,
        is_actively_locked,
        next_attempts,
        next_first_failure,
        (NOT is_actively_locked AND $4::INT > 0 AND next_attempts >= $3::INT) AS triggers_lock,
        LEAST(GREATEST(active_lockouts, 0), 2147483646) + 1 AS next_lockouts,
        active_first_lockout_at,
        (NOT is_actively_locked
         AND $4::INT > 0
         AND next_attempts >= $3::INT
         AND $8::INT > 0
         AND active_lockouts >= $8::INT) AS becomes_permanent,
        CASE
            WHEN $4::INT <= 0 THEN 0::BIGINT
            ELSE LEAST(
                CASE
                    WHEN $6::INT IS NOT NULL THEN
                        LEAST(
                            GREATEST($4::BIGINT, 0) + (GREATEST(active_lockouts, 0)::BIGINT * GREATEST($5::BIGINT, 0)),
                            GREATEST($6::BIGINT, 0)
                        )
                    ELSE
                        GREATEST($4::BIGINT, 0) + (GREATEST(active_lockouts, 0)::BIGINT * GREATEST($5::BIGINT, 0))
                END,
                2147483647::BIGINT
            )
        END AS wait_seconds
    FROM state
)
UPDATE users u
SET
    failed_login_attempts = CASE
        WHEN c.is_actively_locked THEN u.failed_login_attempts
        WHEN c.triggers_lock THEN 0
        ELSE c.next_attempts
    END,
    first_failed_login_at = CASE
        WHEN c.is_actively_locked THEN u.first_failed_login_at
        WHEN c.triggers_lock THEN NULL
        ELSE c.next_first_failure
    END,
    consecutive_lockouts = CASE
        WHEN c.is_actively_locked THEN u.consecutive_lockouts
        WHEN c.becomes_permanent THEN c.next_lockouts
        WHEN c.triggers_lock AND c.wait_seconds > 0 THEN c.next_lockouts
        ELSE u.consecutive_lockouts
    END,
    first_lockout_at = CASE
        WHEN c.is_actively_locked THEN u.first_lockout_at
        WHEN c.becomes_permanent THEN c.active_first_lockout_at
        WHEN c.triggers_lock AND c.wait_seconds > 0 THEN c.active_first_lockout_at
        ELSE u.first_lockout_at
    END,
    locked_until = CASE
        WHEN c.is_actively_locked THEN u.locked_until
        WHEN c.becomes_permanent THEN NULL
        WHEN c.triggers_lock AND c.wait_seconds > 0 THEN $2::TIMESTAMPTZ + make_interval(secs => c.wait_seconds::DOUBLE PRECISION)
        ELSE u.locked_until
    END,
    permanently_locked = CASE
        WHEN c.is_actively_locked THEN u.permanently_locked
        WHEN c.becomes_permanent THEN TRUE
        ELSE FALSE
    END,
    permanently_locked_at = CASE
        WHEN c.is_actively_locked THEN u.permanently_locked_at
        WHEN c.becomes_permanent THEN $2::TIMESTAMPTZ
        ELSE NULL
    END
FROM computed c
WHERE u.id = c.id
RETURNING
    c.permanently_locked AS was_permanently_locked,
    c.is_temporarily_locked AS was_temporarily_locked,
    c.triggers_lock,
    c.becomes_permanent,
    c.wait_seconds,
    u.failed_login_attempts,
    u.consecutive_lockouts,
    u.locked_until,
    u.permanently_locked_at
"#;

        let row = self
            .db
            .query_one_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                RECORD_FAILURE_SQL,
                [
                    user_id.into(),
                    now_fixed.into(),
                    policy.threshold.into(),
                    policy.duration_seconds.into(),
                    policy.wait_increment_seconds.into(),
                    policy.max_wait_seconds.into(),
                    policy.failure_window_seconds.into(),
                    policy.permanent_lockout_after.into(),
                    effective_lock_window.into(),
                ],
            ))
            .await
            .map_err(|e| {
                error!("error incrementing failed login attempts: {:?}", e);
                CoreError::InternalServerError
            })?
            .ok_or(CoreError::NotFound)?;

        let was_permanently_locked: bool = row
            .try_get("", "was_permanently_locked")
            .map_err(|_| CoreError::InternalServerError)?;
        if was_permanently_locked {
            return Ok(FailedLoginOutcome::AlreadyPermanentlyLocked);
        }

        let was_temporarily_locked: bool = row
            .try_get("", "was_temporarily_locked")
            .map_err(|_| CoreError::InternalServerError)?;
        if was_temporarily_locked {
            return Ok(FailedLoginOutcome::AlreadyTemporarilyLocked);
        }

        let triggers_lock: bool = row
            .try_get("", "triggers_lock")
            .map_err(|_| CoreError::InternalServerError)?;
        let becomes_permanent: bool = row
            .try_get("", "becomes_permanent")
            .map_err(|_| CoreError::InternalServerError)?;
        let wait_seconds: i64 = row
            .try_get("", "wait_seconds")
            .map_err(|_| CoreError::InternalServerError)?;
        let failed_login_attempts: i32 = row
            .try_get("", "failed_login_attempts")
            .map_err(|_| CoreError::InternalServerError)?;
        let consecutive_lockouts: i32 = row
            .try_get("", "consecutive_lockouts")
            .map_err(|_| CoreError::InternalServerError)?;

        if becomes_permanent {
            let permanently_locked_at: Option<DateTime<FixedOffset>> = row
                .try_get("", "permanently_locked_at")
                .map_err(|_| CoreError::InternalServerError)?;
            return Ok(FailedLoginOutcome::PermanentLockTriggered {
                permanently_locked_at: permanently_locked_at
                    .map(|t| t.with_timezone(&Utc))
                    .unwrap_or(now),
                consecutive_lockouts,
            });
        }

        if triggers_lock && wait_seconds > 0 {
            let locked_until: Option<DateTime<FixedOffset>> = row
                .try_get("", "locked_until")
                .map_err(|_| CoreError::InternalServerError)?;
            if let Some(until) = locked_until {
                return Ok(FailedLoginOutcome::TemporaryLockStarted {
                    locked_until: until.with_timezone(&Utc),
                    duration_seconds: wait_seconds,
                    consecutive_lockouts,
                });
            }
        }

        Ok(FailedLoginOutcome::Recorded {
            failed_login_attempts,
        })
    }

    #[instrument(skip(self), err)]
    async fn reset_failed_login_attempts(&self, user_id: Uuid) -> Result<(), CoreError> {
        reset_lockout_update(user_id)
            .exec(&self.db)
            .await
            .map_err(|e| {
                error!("error resetting failed login attempts: {:?}", e);
                CoreError::InternalServerError
            })?;

        Ok(())
    }

    #[instrument(skip(self), err)]
    async fn unlock_user(&self, user: &Scoped<User>) -> Result<UnlockUserOutcome, CoreError> {
        const UNLOCK_USER_SQL: &str = r#"
WITH prev AS (
    SELECT
        id,
        permanently_locked,
        (NOT permanently_locked AND locked_until IS NOT NULL AND locked_until > NOW()) AS was_temporarily_locked,
        consecutive_lockouts
    FROM users
    WHERE id = $1
    FOR UPDATE
)
UPDATE users u
SET
    failed_login_attempts = 0,
    first_failed_login_at = NULL,
    locked_until = NULL,
    consecutive_lockouts = 0,
    first_lockout_at = NULL,
    permanently_locked = FALSE,
    permanently_locked_at = NULL
FROM prev p
WHERE u.id = p.id
RETURNING
    p.permanently_locked AS was_permanently_locked,
    p.was_temporarily_locked,
    p.consecutive_lockouts AS previous_consecutive_lockouts
"#;

        let row = self
            .db
            .query_one_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                UNLOCK_USER_SQL,
                [user.get().id.into()],
            ))
            .await
            .map_err(|e| {
                error!("error unlocking user: {:?}", e);
                CoreError::InternalServerError
            })?
            .ok_or(CoreError::NotFound)?;

        let was_permanently_locked: bool = row
            .try_get("", "was_permanently_locked")
            .map_err(|_| CoreError::InternalServerError)?;
        let was_temporarily_locked: bool = row
            .try_get("", "was_temporarily_locked")
            .map_err(|_| CoreError::InternalServerError)?;
        let previous_consecutive_lockouts: i32 = row
            .try_get("", "previous_consecutive_lockouts")
            .map_err(|_| CoreError::InternalServerError)?;

        Ok(UnlockUserOutcome {
            was_permanently_locked,
            was_temporarily_locked,
            previous_consecutive_lockouts,
        })
    }
}

#[cfg(test)]
mod tests {
    use sea_orm::{DbBackend, QueryTrait};
    use uuid::Uuid;

    use chrono::{TimeZone, Utc};

    use super::{
        EmailReconciliation, UserUniqueViolation, classify_user_unique_violation_message,
        listing_select, reconcile_email_update, reset_lockout_update,
    };
    use crate::domain::common::pagination::DateRange;
    use crate::domain::user::entities::UserFilter;

    fn sql(filter: &UserFilter) -> String {
        listing_select(Uuid::nil(), filter)
            .build(DbBackend::Postgres)
            .to_string()
    }

    #[test]
    fn listing_is_always_bound_to_the_realm() {
        let sql = sql(&UserFilter::default());
        assert!(!str::contains(&sql, r#""users"."created_at" >"#), "{sql}");
        assert!(!str::contains(&sql, r#""users"."created_at" <"#), "{sql}");
        assert!(!str::contains(&sql, "TRUE"), "{sql}");
        assert!(
            str::contains(
                &sql,
                r#""users"."realm_id" = '00000000-0000-0000-0000-000000000000'"#
            ),
            "{sql}"
        );
    }

    #[test]
    fn text_filters_are_escaped_contains_matches() {
        let sql = sql(&UserFilter {
            username: Some("a%".to_string()),
            email: Some("b".to_string()),
            firstname: Some("c".to_string()),
            lastname: Some("d".to_string()),
            ..UserFilter::default()
        });
        assert!(
            str::contains(&sql, r#""users"."username" ILIKE E'%a\\%%'"#),
            "{sql}"
        );
        assert!(
            str::contains(&sql, r#""users"."email" ILIKE '%b%'"#),
            "{sql}"
        );
        assert!(
            str::contains(&sql, r#""users"."firstname" ILIKE '%c%'"#),
            "{sql}"
        );
        assert!(
            str::contains(&sql, r#""users"."lastname" ILIKE '%d%'"#),
            "{sql}"
        );
    }

    #[test]
    fn search_matches_any_of_the_text_fields() {
        let sql = sql(&UserFilter {
            search: Some("a%".to_string()),
            ..UserFilter::default()
        });
        assert!(
            str::contains(
                &sql,
                r#"(("users"."username" ILIKE E'%a\\%%') OR ("users"."email" ILIKE E'%a\\%%') OR ("users"."firstname" ILIKE E'%a\\%%') OR ("users"."lastname" ILIKE E'%a\\%%'))"#
            ),
            "{sql}"
        );
    }

    #[test]
    fn created_range_bounds_the_creation_date() {
        let sql = sql(&UserFilter {
            created: DateRange::new(
                Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).single(),
                Utc.with_ymd_and_hms(2026, 2, 1, 0, 0, 0).single(),
            ),
            ..UserFilter::default()
        });
        assert!(
            str::contains(
                &sql,
                r#""users"."created_at" >= '2026-01-01 00:00:00.000000'"#
            ),
            "{sql}"
        );
        assert!(
            str::contains(
                &sql,
                r#""users"."created_at" < '2026-02-01 00:00:00.000000'"#
            ),
            "{sql}"
        );
    }

    #[test]
    fn flags_are_exact_matches() {
        let sql = sql(&UserFilter {
            enabled: Some(true),
            email_verified: Some(false),
            ..UserFilter::default()
        });
        assert!(str::contains(&sql, r#""users"."enabled" = TRUE"#), "{sql}");
        assert!(
            str::contains(&sql, r#""users"."email_verified" = FALSE"#),
            "{sql}"
        );
    }

    #[test]
    fn service_account_follows_the_client_link() {
        let on = sql(&UserFilter {
            service_account: Some(true),
            ..UserFilter::default()
        });
        assert!(on.contains(r#""users"."client_id" IS NOT NULL"#), "{on}");
        let off = sql(&UserFilter {
            service_account: Some(false),
            ..UserFilter::default()
        });
        assert!(off.contains(r#""users"."client_id" IS NULL"#), "{off}");
    }

    #[test]
    fn ids_filter_is_an_in_list() {
        let first = Uuid::from_u128(1);
        let second = Uuid::from_u128(2);
        let sql = sql(&UserFilter {
            ids: Some(vec![first, second]),
            ..UserFilter::default()
        });
        assert!(
            str::contains(&sql, &format!(r#""users"."id" IN ('{first}', '{second}')"#)),
            "{sql}"
        );
    }

    #[test]
    fn role_filter_is_a_subquery_without_join() {
        let sql = sql(&UserFilter {
            role_id: Some(Uuid::nil()),
            ..UserFilter::default()
        });
        assert!(!str::contains(&sql, "JOIN"), "{sql}");
        assert!(
            str::contains(
                &sql,
                r#""users"."id" IN (SELECT "user_role"."user_id" FROM "user_role" WHERE "user_role"."role_id" = '00000000-0000-0000-0000-000000000000')"#
            ),
            "{sql}"
        );
    }

    #[test]
    fn not_in_group_excludes_the_members_of_that_group() {
        let group_id = Uuid::from_u128(9);
        let sql = sql(&UserFilter {
            not_in_group: Some(group_id),
            ..UserFilter::default()
        });
        assert!(!str::contains(&sql, "JOIN"), "{sql}");
        assert!(
            str::contains(
                &sql,
                &format!(
                    r#""users"."id" NOT IN (SELECT "organization_group_members"."user_id" FROM "organization_group_members" WHERE "organization_group_members"."group_id" = '{group_id}')"#
                )
            ),
            "{sql}"
        );
        assert!(
            str::contains(
                &sql,
                r#""users"."realm_id" = '00000000-0000-0000-0000-000000000000'"#
            ),
            "{sql}"
        );
    }

    #[test]
    fn not_in_organization_excludes_the_members_of_that_organization() {
        let organization_id = Uuid::from_u128(11);
        let sql = sql(&UserFilter {
            not_in_organization: Some(organization_id),
            ..UserFilter::default()
        });
        assert!(!str::contains(&sql, "JOIN"), "{sql}");
        assert!(
            str::contains(
                &sql,
                &format!(
                    r#""users"."id" NOT IN (SELECT "organization_members"."user_id" FROM "organization_members" WHERE "organization_members"."organization_id" = '{organization_id}')"#
                )
            ),
            "{sql}"
        );
        assert!(
            str::contains(
                &sql,
                r#""users"."realm_id" = '00000000-0000-0000-0000-000000000000'"#
            ),
            "{sql}"
        );
    }

    #[test]
    fn classifies_username_unique_constraint_violation() {
        let message =
            r#"ERROR: duplicate key value violates unique constraint "unique_username_realm_id""#;

        assert_eq!(
            classify_user_unique_violation_message(message),
            Some(UserUniqueViolation::Username)
        );
    }

    #[test]
    fn classifies_email_unique_constraint_violation() {
        let message =
            r#"ERROR: duplicate key value violates unique constraint "unique_email_per_realm""#;

        assert_eq!(
            classify_user_unique_violation_message(message),
            Some(UserUniqueViolation::Email)
        );
    }

    #[test]
    fn classifies_the_case_insensitive_indexes() {
        assert_eq!(
            classify_user_unique_violation_message(
                r#"ERROR: duplicate key value violates unique constraint "unique_lower_username_per_realm""#
            ),
            Some(UserUniqueViolation::Username)
        );

        assert_eq!(
            classify_user_unique_violation_message(
                r#"ERROR: duplicate key value violates unique constraint "unique_lower_email_per_realm""#
            ),
            Some(UserUniqueViolation::Email)
        );
    }

    #[test]
    fn classifies_id_unique_constraint_violation() {
        let message = r#"ERROR: duplicate key value violates unique constraint "users_pkey""#;

        assert_eq!(
            classify_user_unique_violation_message(message),
            Some(UserUniqueViolation::Id)
        );
    }

    #[test]
    fn ignores_unknown_unique_constraint_violation() {
        let message =
            r#"ERROR: duplicate key value violates unique constraint "users_other_unique""#;

        assert_eq!(classify_user_unique_violation_message(message), None);
    }

    #[test]
    fn resetting_the_lockout_counter_is_a_single_conditional_update() {
        let sql = reset_lockout_update(Uuid::nil())
            .build(DbBackend::Postgres)
            .to_string();

        assert!(str::starts_with(&sql, r#"UPDATE "users" SET"#), "{sql}");
        assert!(
            str::contains(&sql, r#""failed_login_attempts" = 0"#),
            "{sql}"
        );
        assert!(
            str::contains(&sql, r#""first_failed_login_at" = NULL"#),
            "{sql}"
        );
        assert!(str::contains(&sql, r#""locked_until" = NULL"#), "{sql}");
        assert!(
            str::contains(&sql, r#""consecutive_lockouts" = 0"#),
            "{sql}"
        );
        assert!(str::contains(&sql, r#""first_lockout_at" = NULL"#), "{sql}");
        assert!(
            str::contains(&sql, r#""permanently_locked" = FALSE"#),
            "{sql}"
        );
        assert!(
            str::contains(&sql, r#""id" = '00000000-0000-0000-0000-000000000000'"#),
            "{sql}"
        );
        assert!(
            str::contains(
                &sql,
                r#""failed_login_attempts" <> 0 OR "users"."first_failed_login_at" IS NOT NULL OR "users"."locked_until" IS NOT NULL OR "users"."consecutive_lockouts" <> 0 OR "users"."first_lockout_at" IS NOT NULL"#
            ),
            "{sql}"
        );
    }

    #[test]
    fn reconcile_email_updates_only_email_fields_with_conditional_guards() {
        let now = Utc
            .with_ymd_and_hms(2026, 11, 22, 12, 0, 0)
            .unwrap()
            .naive_utc();
        let verify_sql = reconcile_email_update(
            Uuid::nil(),
            &EmailReconciliation::VerifyMatching {
                email: "Octocat@GitHub.com".to_string(),
            },
            now,
        )
        .build(DbBackend::Postgres)
        .to_string();

        assert!(
            verify_sql.starts_with(r#"UPDATE "users" SET"#),
            "{verify_sql}"
        );
        assert!(
            verify_sql.contains(r#""email_verified" = TRUE"#),
            "{verify_sql}"
        );
        assert!(
            verify_sql.contains(r#""email_verified" = FALSE"#),
            "{verify_sql}"
        );
        assert!(
            verify_sql.contains(r#"LOWER("email") = 'octocat@github.com'"#),
            "{verify_sql}"
        );
        assert!(!verify_sql.contains("enabled"), "{verify_sql}");
        assert!(!verify_sql.contains("firstname"), "{verify_sql}");
        assert!(!verify_sql.contains("lastname"), "{verify_sql}");

        let backfill_sql = reconcile_email_update(
            Uuid::nil(),
            &EmailReconciliation::BackfillMissing {
                email: "octocat@github.com".to_string(),
                verified: true,
            },
            now,
        )
        .build(DbBackend::Postgres)
        .to_string();

        assert!(
            backfill_sql.starts_with(r#"UPDATE "users" SET"#),
            "{backfill_sql}"
        );
        assert!(
            backfill_sql.contains(r#""email" = 'octocat@github.com'"#),
            "{backfill_sql}"
        );
        assert!(
            backfill_sql.contains(r#""users"."email" IS NULL"#),
            "{backfill_sql}"
        );
        assert!(!backfill_sql.contains("enabled"), "{backfill_sql}");
        assert!(!backfill_sql.contains("firstname"), "{backfill_sql}");
        assert!(!backfill_sql.contains("lastname"), "{backfill_sql}");
    }

    mod postgres {
        use sea_orm::Database as SeaOrmDatabase;
        use sqlx::Executor as _;
        use uuid::Uuid;

        use crate::domain::realm::entities::RealmId;
        use crate::domain::user::entities::RequiredAction;
        use crate::domain::user::ports::UserRepository;
        use crate::infrastructure::user::repository::PostgresUserRepository;

        struct Fixture {
            repository: PostgresUserRepository,
            pool: sqlx::PgPool,
        }

        async fn setup() -> Fixture {
            let base_url = std::env::var("DATABASE_URL").unwrap_or_else(|_| {
                "postgres://ferriskey:ferriskey@localhost:5432/ferriskey".to_string()
            });

            let schema = format!("user_repository_test_{}", Uuid::new_v4().simple());

            let admin_pool = sqlx::PgPool::connect(&base_url)
                .await
                .expect("connect admin pool");
            admin_pool
                .execute(sqlx::query(sqlx::AssertSqlSafe(format!(
                    r#"CREATE SCHEMA "{}""#,
                    schema
                ))))
                .await
                .expect("create test schema");

            let separator = if str::contains(base_url.as_str(), '?') {
                '&'
            } else {
                '?'
            };
            let schema_url = format!("{base_url}{separator}options=-c search_path={schema}");
            let pool = sqlx::PgPool::connect(&schema_url)
                .await
                .expect("connect schema pool");
            sqlx::migrate!("./migrations")
                .run(&pool)
                .await
                .expect("run migrations");

            let db = SeaOrmDatabase::connect(&schema_url)
                .await
                .expect("sea-orm connect");

            Fixture {
                repository: PostgresUserRepository::new(db),
                pool,
            }
        }

        async fn insert_user(pool: &sqlx::PgPool) -> (Uuid, Uuid) {
            let realm_id = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO realms (id, name, created_at, updated_at) VALUES ($1, $2, NOW(), NOW())",
            )
            .bind(realm_id)
            .bind(format!("realm-{}", realm_id.simple()))
            .execute(pool)
            .await
            .expect("insert realm");

            let user_id = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO users (id, realm_id, username, firstname, lastname, email) \
                 VALUES ($1, $2, 'alice', '', '', 'alice@example.com')",
            )
            .bind(user_id)
            .bind(realm_id)
            .execute(pool)
            .await
            .expect("insert user");

            (realm_id, user_id)
        }

        async fn lockout_state(pool: &sqlx::PgPool, user_id: Uuid) -> (i32, bool, String) {
            sqlx::query_as::<_, (i32, bool, String)>(
                "SELECT failed_login_attempts, locked_until IS NULL, xmin::text FROM users WHERE id = $1",
            )
            .bind(user_id)
            .fetch_one(pool)
            .await
            .expect("read lockout state")
        }

        #[tokio::test]
        #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
        async fn resetting_the_lockout_counter_clears_the_attempts_and_expired_lock() {
            let fixture = setup().await;
            let (_, user_id) = insert_user(&fixture.pool).await;
            sqlx::query(
                "UPDATE users SET failed_login_attempts = 3, locked_until = NOW() - INTERVAL '1 minute' WHERE id = $1",
            )
            .bind(user_id)
            .execute(&fixture.pool)
            .await
            .expect("seed an expired lock");

            fixture
                .repository
                .reset_failed_login_attempts(user_id)
                .await
                .expect("reset");

            let (attempts, unlocked, _) = lockout_state(&fixture.pool, user_id).await;
            assert_eq!(attempts, 0);
            assert!(unlocked);
        }

        #[tokio::test]
        #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
        async fn resetting_a_clean_counter_leaves_the_row_untouched() {
            let fixture = setup().await;
            let (_, user_id) = insert_user(&fixture.pool).await;
            let (_, _, before) = lockout_state(&fixture.pool, user_id).await;

            fixture
                .repository
                .reset_failed_login_attempts(user_id)
                .await
                .expect("reset");

            let (attempts, unlocked, after) = lockout_state(&fixture.pool, user_id).await;
            assert_eq!(attempts, 0);
            assert!(unlocked);
            assert_eq!(before, after, "the row version must not change");
        }

        #[tokio::test]
        #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
        async fn looking_a_user_up_by_email_carries_the_required_actions() {
            let fixture = setup().await;
            let (realm_id, user_id) = insert_user(&fixture.pool).await;
            sqlx::query(
                "INSERT INTO user_required_actions (id, user_id, action) VALUES ($1, $2, 'update_password')",
            )
            .bind(Uuid::new_v4())
            .bind(user_id)
            .execute(&fixture.pool)
            .await
            .expect("insert required action");

            let user = fixture
                .repository
                .get_by_email("Alice@Example.com", RealmId::from(realm_id))
                .await
                .expect("lookup")
                .expect("user exists");

            assert_eq!(user.id, user_id);
            assert_eq!(user.required_actions, vec![RequiredAction::UpdatePassword]);
        }

        #[tokio::test]
        #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
        async fn progressive_backoff_windows_and_permanent_lockout_are_atomic() {
            use chrono::{TimeZone, Utc};
            use ferriskey_domain::realm::scope::{RealmScope, Unscoped};

            use crate::domain::user::entities::{FailedLoginOutcome, LockoutPolicy};

            let fixture = setup().await;
            let (realm_id, user_id) = insert_user(&fixture.pool).await;
            let base_time = Utc.with_ymd_and_hms(2026, 6, 1, 12, 0, 0).single().unwrap();

            let policy = LockoutPolicy {
                threshold: 2,
                duration_seconds: 60,
                wait_increment_seconds: 60,
                max_wait_seconds: Some(150),
                failure_window_seconds: Some(300),
                permanent_lockout_after: 3,
                lock_window_seconds: Some(3600),
            };

            // Failure 1 at t=0 -> recorded (1)
            let out = fixture
                .repository
                .increment_failed_login_attempts(user_id, base_time, policy)
                .await
                .unwrap();
            assert_eq!(
                out,
                FailedLoginOutcome::Recorded {
                    failed_login_attempts: 1
                }
            );

            // Failure 2 at t=400s (> failure_window 300s) -> window expired, resets to 1!
            let t1 = base_time + chrono::Duration::seconds(400);
            let out = fixture
                .repository
                .increment_failed_login_attempts(user_id, t1, policy)
                .await
                .unwrap();
            assert_eq!(
                out,
                FailedLoginOutcome::Recorded {
                    failed_login_attempts: 1
                }
            );

            // Failure at t1+10s -> 1st temporary lock (60s)
            let t2 = t1 + chrono::Duration::seconds(10);
            let out = fixture
                .repository
                .increment_failed_login_attempts(user_id, t2, policy)
                .await
                .unwrap();
            assert_eq!(
                out,
                FailedLoginOutcome::TemporaryLockStarted {
                    locked_until: t2 + chrono::Duration::seconds(60),
                    duration_seconds: 60,
                    consecutive_lockouts: 1,
                }
            );

            // 2nd lock at t2+100s -> 120s (60 + 1*60)
            let t3 = t2 + chrono::Duration::seconds(100);
            let _ = fixture
                .repository
                .increment_failed_login_attempts(user_id, t3, policy)
                .await
                .unwrap();
            let out = fixture
                .repository
                .increment_failed_login_attempts(user_id, t3 + chrono::Duration::seconds(1), policy)
                .await
                .unwrap();
            assert_eq!(
                out,
                FailedLoginOutcome::TemporaryLockStarted {
                    locked_until: t3 + chrono::Duration::seconds(121),
                    duration_seconds: 120,
                    consecutive_lockouts: 2,
                }
            );

            // 3rd lock -> capped at max_wait_seconds = 150 (instead of 180)
            let t4 = t3 + chrono::Duration::seconds(200);
            let _ = fixture
                .repository
                .increment_failed_login_attempts(user_id, t4, policy)
                .await
                .unwrap();
            let out = fixture
                .repository
                .increment_failed_login_attempts(user_id, t4 + chrono::Duration::seconds(1), policy)
                .await
                .unwrap();
            assert_eq!(
                out,
                FailedLoginOutcome::TemporaryLockStarted {
                    locked_until: t4 + chrono::Duration::seconds(151),
                    duration_seconds: 150,
                    consecutive_lockouts: 3,
                }
            );

            // 4th lock within lock_window (3600s) -> permanent lock!
            let t5 = t4 + chrono::Duration::seconds(200);
            let _ = fixture
                .repository
                .increment_failed_login_attempts(user_id, t5, policy)
                .await
                .unwrap();
            let out = fixture
                .repository
                .increment_failed_login_attempts(user_id, t5 + chrono::Duration::seconds(1), policy)
                .await
                .unwrap();
            assert_eq!(
                out,
                FailedLoginOutcome::PermanentLockTriggered {
                    permanently_locked_at: t5 + chrono::Duration::seconds(1),
                    consecutive_lockouts: 4,
                }
            );

            // Subsequent failure while permanently locked -> AlreadyPermanentlyLocked
            let out = fixture
                .repository
                .increment_failed_login_attempts(
                    user_id,
                    t5 + chrono::Duration::seconds(10),
                    policy,
                )
                .await
                .unwrap();
            assert_eq!(out, FailedLoginOutcome::AlreadyPermanentlyLocked);

            // reset_failed_login_attempts must NEVER clear permanent lock
            fixture
                .repository
                .reset_failed_login_attempts(user_id)
                .await
                .unwrap();
            let user = fixture
                .repository
                .get_by_id(user_id)
                .await
                .unwrap()
                .across_realms();
            assert!(user.permanently_locked);
            assert!(user.locked_until.is_none());

            // unlock_user clears both permanent lock and all counters/windows
            let realm = crate::domain::realm::entities::Realm {
                id: RealmId::from(realm_id),
                name: "test".to_string(),
                display_name: None,
                settings: None,
                created_at: base_time,
                updated_at: base_time,
            };
            let scope = RealmScope::from_realm(realm);
            let scoped_user = Unscoped::new(user).in_realm(&scope).unwrap();
            fixture.repository.unlock_user(&scoped_user).await.unwrap();

            let unlocked = fixture
                .repository
                .get_by_id(user_id)
                .await
                .unwrap()
                .across_realms();
            assert!(!unlocked.permanently_locked);
            assert!(unlocked.permanently_locked_at.is_none());
            assert!(unlocked.locked_until.is_none());
            assert_eq!(unlocked.failed_login_attempts, 0);
            assert!(unlocked.first_failed_login_at.is_none());
            assert_eq!(unlocked.consecutive_lockouts, 0);
            assert!(unlocked.first_lockout_at.is_none());
        }

        #[tokio::test]
        #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
        async fn lock_window_expiry_resets_consecutive_lockouts_and_falls_back_to_failure_window() {
            use chrono::{TimeZone, Utc};

            use crate::domain::user::entities::{FailedLoginOutcome, LockoutPolicy};

            let fixture = setup().await;
            let (_, user_id) = insert_user(&fixture.pool).await;
            let t0 = Utc.with_ymd_and_hms(2026, 6, 1, 12, 0, 0).single().unwrap();

            // lock_window_seconds is None -> falls back to failure_window_seconds (600s)
            let policy = LockoutPolicy {
                threshold: 1,
                duration_seconds: 60,
                wait_increment_seconds: 60,
                max_wait_seconds: None,
                failure_window_seconds: Some(600),
                permanent_lockout_after: 1,
                lock_window_seconds: None,
            };

            let first = fixture
                .repository
                .increment_failed_login_attempts(user_id, t0, policy)
                .await
                .unwrap();
            assert_eq!(
                first,
                FailedLoginOutcome::TemporaryLockStarted {
                    locked_until: t0 + chrono::Duration::seconds(60),
                    duration_seconds: 60,
                    consecutive_lockouts: 1,
                }
            );

            // Next failure after 601s (> fallback lock_window 600s) starts fresh at lock #1 instead of permanent lock!
            let t1 = t0 + chrono::Duration::seconds(601);
            let second = fixture
                .repository
                .increment_failed_login_attempts(user_id, t1, policy)
                .await
                .unwrap();
            assert_eq!(
                second,
                FailedLoginOutcome::TemporaryLockStarted {
                    locked_until: t1 + chrono::Duration::seconds(60),
                    duration_seconds: 60,
                    consecutive_lockouts: 1,
                }
            );
        }

        #[tokio::test]
        #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
        async fn concurrent_failures_on_active_temporary_lock_do_not_escalate_to_permanent_lock() {
            use chrono::Utc;

            use crate::domain::user::entities::{FailedLoginOutcome, LockoutPolicy};

            let fixture = setup().await;
            let (_, user_id) = insert_user(&fixture.pool).await;
            let now = Utc::now();

            // threshold = 1, permanent_lockout_after = 1:
            // Lock #1 is temporary; lock #2 would be permanent. Two concurrent wrong-password
            // requests arriving at the same instant must trigger at most one temporary lock and
            // must NEVER jump to permanent lockout.
            let policy = LockoutPolicy {
                threshold: 1,
                duration_seconds: 600,
                wait_increment_seconds: 0,
                max_wait_seconds: None,
                failure_window_seconds: Some(3600),
                permanent_lockout_after: 1,
                lock_window_seconds: Some(3600),
            };

            let (r1, r2) = tokio::join!(
                fixture
                    .repository
                    .increment_failed_login_attempts(user_id, now, policy),
                fixture
                    .repository
                    .increment_failed_login_attempts(user_id, now, policy),
            );

            let outcomes = [r1.unwrap(), r2.unwrap()];
            assert!(
                outcomes
                    .iter()
                    .any(|o| matches!(o, FailedLoginOutcome::TemporaryLockStarted { .. })),
                "one concurrent request must trigger the temporary lock: {outcomes:?}"
            );
            assert!(
                outcomes
                    .iter()
                    .any(|o| matches!(o, FailedLoginOutcome::AlreadyTemporarilyLocked)),
                "the second concurrent request must see the active temporary lock and not escalate: {outcomes:?}"
            );

            let stored = fixture
                .repository
                .get_by_id(user_id)
                .await
                .unwrap()
                .across_realms();
            assert!(!stored.permanently_locked);
            assert_eq!(stored.consecutive_lockouts, 1);
            assert!(stored.locked_until.is_some());
        }

        #[tokio::test]
        #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
        async fn reset_failed_login_attempts_preserves_active_temporary_lock_and_unlock_is_idempotent()
         {
            use chrono::Utc;

            use crate::domain::realm::entities::{RealmId, RealmScope, Unscoped};
            use crate::domain::user::entities::LockoutPolicy;

            let fixture = setup().await;
            let (realm_id, user_id) = insert_user(&fixture.pool).await;
            let now = Utc::now();
            let policy = LockoutPolicy {
                threshold: 1,
                duration_seconds: 600,
                wait_increment_seconds: 0,
                max_wait_seconds: None,
                failure_window_seconds: None,
                permanent_lockout_after: 0,
                lock_window_seconds: None,
            };

            fixture
                .repository
                .increment_failed_login_attempts(user_id, now, policy)
                .await
                .unwrap();

            // Active temporary lock must NOT be cleared by reset_failed_login_attempts.
            fixture
                .repository
                .reset_failed_login_attempts(user_id)
                .await
                .unwrap();
            let still_locked = fixture
                .repository
                .get_by_id(user_id)
                .await
                .unwrap()
                .across_realms();
            assert!(
                still_locked.locked_until.is_some(),
                "reset_failed_login_attempts must preserve an active temporary lock"
            );
            assert_eq!(still_locked.consecutive_lockouts, 1);

            // First unlock transitions from locked -> unlocked; immediate second unlock is a no-op.
            let realm = crate::domain::realm::entities::Realm {
                id: RealmId::from(realm_id),
                name: "test".to_string(),
                display_name: None,
                settings: None,
                created_at: now,
                updated_at: now,
            };
            let scope = RealmScope::from_realm(realm);
            let scoped_user = Unscoped::new(still_locked).in_realm(&scope).unwrap();

            let first_unlock = fixture.repository.unlock_user(&scoped_user).await.unwrap();
            assert!(first_unlock.transitioned());
            assert!(first_unlock.was_temporarily_locked);
            assert!(!first_unlock.was_permanently_locked);
            assert_eq!(first_unlock.previous_consecutive_lockouts, 1);

            let second_unlock = fixture.repository.unlock_user(&scoped_user).await.unwrap();
            assert!(
                !second_unlock.transitioned(),
                "a repeated unlock on an already unlocked account must report no transition"
            );
        }

        #[tokio::test]
        #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
        async fn extreme_lockout_counters_and_increments_saturate_without_overflow() {
            use chrono::Utc;

            use crate::domain::user::entities::{FailedLoginOutcome, LockoutPolicy};

            let fixture = setup().await;
            let (_, user_id) = insert_user(&fixture.pool).await;
            let now = Utc::now();

            // Seed counters at i32::MAX with an expired temporary lock and recent lock window.
            sqlx::query(
                "UPDATE users \
                 SET failed_login_attempts = $1, \
                     consecutive_lockouts = $1, \
                     first_failed_login_at = $2, \
                     first_lockout_at = $2, \
                     locked_until = $3 \
                 WHERE id = $4",
            )
            .bind(i32::MAX)
            .bind(now - chrono::Duration::seconds(10))
            .bind(now - chrono::Duration::seconds(1))
            .bind(user_id)
            .execute(&fixture.pool)
            .await
            .unwrap();

            let policy = LockoutPolicy {
                threshold: 1,
                duration_seconds: i32::MAX,
                wait_increment_seconds: i32::MAX,
                max_wait_seconds: None,
                failure_window_seconds: Some(3600),
                permanent_lockout_after: 0,
                lock_window_seconds: Some(3600),
            };

            let outcome = fixture
                .repository
                .increment_failed_login_attempts(user_id, now, policy)
                .await
                .expect("extreme counters and wait increments must saturate rather than overflow");

            match outcome {
                FailedLoginOutcome::TemporaryLockStarted {
                    duration_seconds,
                    consecutive_lockouts,
                    ..
                } => {
                    assert_eq!(duration_seconds, i64::from(i32::MAX));
                    assert_eq!(consecutive_lockouts, i32::MAX);
                }
                other => panic!("expected TemporaryLockStarted, got {other:?}"),
            }
        }
    }
}
