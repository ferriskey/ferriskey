use sea_orm::ExprTrait;
use std::collections::HashMap;

use chrono::Utc;
use sea_orm::{
    ActiveModelTrait,
    ActiveValue::Set,
    ColumnTrait, Condition, DatabaseConnection, EntityTrait, QueryFilter, QuerySelect, QueryTrait,
    Select, TransactionTrait,
    sea_query::{Expr, LikeExpr, Query, SimpleExpr, extension::postgres::PgExpr},
};
use tracing::error;
use uuid::Uuid;

use crate::domain::realm::entities::{RealmScope, Scoped, Unscoped};
use crate::domain::{
    common::{
        entities::app_errors::CoreError,
        generate_uuid_v7,
        pagination::{Page, PageRequest},
    },
    role::{
        entities::{Role, RoleFilter, RoleScope, RoleSortField, permission::Permissions},
        ports::RoleRepository,
        value_objects::{CreateRoleRequest, UpdateRolePermissionsRequest, UpdateRoleRequest},
    },
};
use crate::entity::{clients, realm_settings, roles};
use crate::infrastructure::pagination::{
    SortColumn, contains, escape_like, paginate, within_naive,
};

impl SortColumn<roles::Entity> for RoleSortField {
    fn column(&self) -> roles::Column {
        match self {
            RoleSortField::Name => roles::Column::Name,
            RoleSortField::CreatedAt => roles::Column::CreatedAt,
            RoleSortField::UpdatedAt => roles::Column::UpdatedAt,
        }
    }
}

fn client_identifier_contains(realm_id: Uuid, value: &str) -> SimpleExpr {
    roles::Column::ClientId.in_subquery(
        Query::select()
            .column((clients::Entity, clients::Column::Id))
            .from(clients::Entity)
            .and_where(clients::Column::RealmId.eq(realm_id))
            .and_where(contains(clients::Column::ClientId, value))
            .to_owned(),
    )
}

fn qualified_value_contains(realm_id: Uuid, value: &str) -> SimpleExpr {
    Expr::exists(
        Query::select()
            .expr(Expr::val(1))
            .from(clients::Entity)
            .and_where(
                Expr::col((clients::Entity, clients::Column::Id))
                    .equals((roles::Entity, roles::Column::ClientId)),
            )
            .and_where(clients::Column::RealmId.eq(realm_id))
            .and_where(
                Expr::col((clients::Entity, clients::Column::ClientId))
                    .concat(".")
                    .concat(Expr::col((roles::Entity, roles::Column::Name)))
                    .ilike(LikeExpr::new(escape_like(value))),
            )
            .to_owned(),
    )
}

fn qualified_name_equals(realm_id: Uuid, value: &str) -> Condition {
    Condition::any()
        .add(
            Condition::all()
                .add(roles::Column::ClientId.is_null())
                .add(roles::Column::Name.eq(value)),
        )
        .add(Expr::exists(
            Query::select()
                .expr(Expr::val(1))
                .from(clients::Entity)
                .and_where(
                    Expr::col((clients::Entity, clients::Column::Id))
                        .equals((roles::Entity, roles::Column::ClientId)),
                )
                .and_where(clients::Column::RealmId.eq(realm_id))
                .and_where(
                    Expr::col((clients::Entity, clients::Column::ClientId))
                        .concat(".")
                        .concat(Expr::col((roles::Entity, roles::Column::Name)))
                        .eq(value),
                )
                .to_owned(),
        ))
}

fn search_condition(realm_id: Uuid, value: &str) -> Condition {
    Condition::any()
        .add(contains(roles::Column::Name, value))
        .add(contains(roles::Column::Description, value))
        .add(client_identifier_contains(realm_id, value))
        .add(qualified_value_contains(realm_id, value))
}

fn listing_select(realm_id: Uuid, filter: &RoleFilter) -> Select<roles::Entity> {
    roles::Entity::find()
        .filter(roles::Column::RealmId.eq(realm_id))
        .filter(within_naive(roles::Column::CreatedAt, &filter.created))
        .apply_if(filter.search.as_deref(), |select, value| {
            select.filter(search_condition(realm_id, value))
        })
        .apply_if(filter.name.as_deref(), |select, value| {
            select.filter(contains(roles::Column::Name, value))
        })
        .apply_if(filter.qualified_name.as_deref(), |select, value| {
            select.filter(qualified_name_equals(realm_id, value))
        })
        .apply_if(filter.description.as_deref(), |select, value| {
            select.filter(contains(roles::Column::Description, value))
        })
        .apply_if(filter.require_mfa, |select, value| {
            select.filter(roles::Column::RequireMfa.eq(value))
        })
        .apply_if(filter.client_id, |select, client_id| {
            select.filter(roles::Column::ClientId.eq(client_id))
        })
        .apply_if(filter.scope, |select, scope| {
            select.filter(match scope {
                RoleScope::Realm => roles::Column::ClientId.is_null(),
                RoleScope::Client => roles::Column::ClientId.is_not_null(),
            })
        })
        .apply_if(filter.has_permissions, |select, granting| {
            select.filter(if granting {
                roles::Column::Permissions.ne(0)
            } else {
                roles::Column::Permissions.eq(0)
            })
        })
        .apply_if(filter.ids.as_deref(), |select, ids| {
            select.filter(roles::Column::Id.is_in(ids.iter().copied()))
        })
}

#[derive(Debug, Clone)]
pub struct PostgresRoleRepository {
    pub db: DatabaseConnection,
}

impl PostgresRoleRepository {
    pub fn new(db: DatabaseConnection) -> Self {
        Self { db }
    }
}

impl RoleRepository for PostgresRoleRepository {
    async fn create(&self, payload: CreateRoleRequest) -> Result<Role, CoreError> {
        let id = generate_uuid_v7();
        let permissions = Permissions::from_names(&payload.permissions);
        let bitfield = Permissions::to_bitfield(&permissions);

        let model = crate::entity::roles::ActiveModel {
            id: Set(id),
            name: Set(payload.name),
            description: Set(payload.description),
            permissions: Set(bitfield as i64),
            realm_id: Set(payload.realm_id.into()),
            client_id: Set(payload.client_id),
            require_mfa: Set(false),
            created_at: Set(Utc::now().naive_utc()),
            updated_at: Set(Utc::now().naive_utc()),
        };

        let result = model
            .insert(&self.db)
            .await
            .map_err(|_| CoreError::InternalServerError)?;

        Ok(result.into())
    }

    async fn get_by_client_id(&self, client_id: uuid::Uuid) -> Result<Vec<Role>, CoreError> {
        let roles = crate::entity::roles::Entity::find()
            .filter(crate::entity::roles::Column::ClientId.eq(client_id))
            .all(&self.db)
            .await
            .map_err(|_| CoreError::InternalServerError)?
            .iter()
            .map(|model| model.clone().into())
            .collect::<Vec<Role>>();

        Ok(roles)
    }

    async fn get_by_id(&self, id: Uuid) -> Result<Option<Unscoped<Role>>, CoreError> {
        let roles_with_clients = crate::entity::roles::Entity::find()
            .filter(crate::entity::roles::Column::Id.eq(id))
            .find_with_related(crate::entity::clients::Entity)
            .all(&self.db)
            .await
            .map_err(|_| CoreError::InternalServerError)?;

        if roles_with_clients.is_empty() {
            return Ok(None);
        }

        let (role_model, related_clients) = &roles_with_clients[0];
        let mut role: Role = role_model.clone().into();

        // Only set client if it exists
        if let Some(client_model) = related_clients.first() {
            role.client = Some(client_model.clone().into());
        }

        Ok(Some(Unscoped::new(role)))
    }

    async fn delete_by_id(&self, role: &Scoped<Role>) -> Result<(), CoreError> {
        let txn = self.db.begin().await.map_err(|e| {
            error!("error starting role deletion transaction: {:?}", e);
            CoreError::InternalServerError
        })?;

        let settings = realm_settings::Entity::find()
            .filter(realm_settings::Column::RealmId.eq(Uuid::from(role.get().realm_id)))
            .lock_exclusive()
            .one(&txn)
            .await
            .map_err(|e| {
                error!("error locking realm settings before role delete: {:?}", e);
                CoreError::InternalServerError
            })?;

        if settings.is_some_and(|s| {
            !s.password_login_enabled && s.password_login_exempt_role_id == Some(role.get().id)
        }) {
            return Err(CoreError::RoleInUseAsPasswordLoginExempt);
        }

        let result = crate::entity::roles::Entity::delete_many()
            .filter(crate::entity::roles::Column::Id.eq(role.get().id))
            .filter(crate::entity::roles::Column::RealmId.eq(Uuid::from(role.get().realm_id)))
            .exec(&txn)
            .await
            .map_err(|_| CoreError::InternalServerError)?;

        if result.rows_affected == 0 {
            return Err(CoreError::InternalServerError);
        }

        txn.commit().await.map_err(|e| {
            error!("error committing role deletion transaction: {:?}", e);
            CoreError::InternalServerError
        })?;

        Ok(())
    }

    async fn list(
        &self,
        scope: &RealmScope,
        request: &PageRequest<RoleFilter, RoleSortField>,
    ) -> Result<Page<Role>, CoreError> {
        let select = listing_select(scope.id().into(), &request.filter);
        let (models, total) = paginate(&self.db, select, request).await.map_err(|e| {
            error!("error listing roles: {:?}", e);
            CoreError::InternalServerError
        })?;

        let client_ids: Vec<Uuid> = models.iter().filter_map(|role| role.client_id).collect();
        let clients: HashMap<Uuid, clients::Model> = if client_ids.is_empty() {
            HashMap::new()
        } else {
            clients::Entity::find()
                .filter(clients::Column::Id.is_in(client_ids))
                .all(&self.db)
                .await
                .map_err(|e| {
                    error!("error loading the clients of listed roles: {:?}", e);
                    CoreError::InternalServerError
                })?
                .into_iter()
                .map(|client| (client.id, client))
                .collect()
        };

        let roles = models
            .into_iter()
            .map(|model| {
                let client = model
                    .client_id
                    .and_then(|id| clients.get(&id).cloned())
                    .map(Into::into);
                let mut role = Role::from(model);
                role.client = client;
                role
            })
            .collect();

        Ok(Page::new(roles, total, request.page, request.limit))
    }

    async fn find_by_name(
        &self,
        name: String,
        realm_id: Uuid,
    ) -> Result<Option<Unscoped<Role>>, CoreError> {
        let role = crate::entity::roles::Entity::find()
            .filter(crate::entity::roles::Column::Name.eq(name))
            .filter(crate::entity::roles::Column::RealmId.eq(realm_id))
            .one(&self.db)
            .await
            .map_err(|_| CoreError::InternalServerError)?
            .map(Role::from)
            .map(Unscoped::new);

        Ok(role)
    }

    async fn update_by_id(
        &self,
        role: &Scoped<Role>,
        payload: UpdateRoleRequest,
    ) -> Result<Role, CoreError> {
        let role = crate::entity::roles::Entity::find()
            .filter(crate::entity::roles::Column::Id.eq(role.get().id))
            .one(&self.db)
            .await
            .map_err(|_| CoreError::InternalServerError)?
            .ok_or(CoreError::NotFound)?;

        let mut role: crate::entity::roles::ActiveModel = role.into();
        if let Some(name) = payload.name {
            role.name = Set(name);
        }

        role.description = Set(payload.description);

        if let Some(require_mfa) = payload.require_mfa {
            role.require_mfa = Set(require_mfa);
        }

        let updated_role: Role = role
            .update(&self.db)
            .await
            .map_err(|_| CoreError::InternalServerError)?
            .into();

        Ok(updated_role)
    }

    async fn update_permissions_by_id(
        &self,
        role: &Scoped<Role>,
        payload: UpdateRolePermissionsRequest,
    ) -> Result<Role, CoreError> {
        let role = crate::entity::roles::Entity::find()
            .filter(crate::entity::roles::Column::Id.eq(role.get().id))
            .one(&self.db)
            .await
            .map_err(|_| CoreError::InternalServerError)?
            .ok_or(CoreError::NotFound)?;

        let permissions = Permissions::from_names(&payload.permissions);
        let bitfield = Permissions::to_bitfield(&permissions);

        let mut role: crate::entity::roles::ActiveModel = role.into();
        role.permissions = Set(bitfield as i64);

        let updated_role: Role = role
            .update(&self.db)
            .await
            .map_err(|_| CoreError::InternalServerError)?
            .into();

        Ok(updated_role)
    }
}

#[cfg(test)]
mod tests {
    use chrono::{TimeZone, Utc};
    use sea_orm::{DbBackend, QueryTrait};
    use uuid::Uuid;

    use super::listing_select;
    use crate::domain::common::pagination::DateRange;
    use crate::domain::role::entities::{RoleFilter, RoleScope};

    fn sql(filter: &RoleFilter) -> String {
        listing_select(Uuid::nil(), filter)
            .build(DbBackend::Postgres)
            .to_string()
    }

    #[test]
    fn an_unbounded_created_range_adds_no_predicate() {
        let sql = sql(&RoleFilter::default());
        assert!(!str::contains(&sql, r#""roles"."created_at" >"#), "{sql}");
        assert!(!str::contains(&sql, r#""roles"."created_at" <"#), "{sql}");
    }

    #[test]
    fn created_range_bounds_the_creation_date() {
        let sql = sql(&RoleFilter {
            created: DateRange::new(
                Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).single(),
                Utc.with_ymd_and_hms(2026, 2, 1, 0, 0, 0).single(),
            ),
            ..RoleFilter::default()
        });
        assert!(
            str::contains(
                &sql,
                r#""roles"."created_at" >= '2026-01-01 00:00:00.000000'"#
            ),
            "{sql}"
        );
        assert!(
            str::contains(
                &sql,
                r#""roles"."created_at" < '2026-02-01 00:00:00.000000'"#
            ),
            "{sql}"
        );
    }

    #[test]
    fn listing_is_always_bound_to_the_realm() {
        let sql = sql(&RoleFilter::default());
        assert!(
            str::contains(
                &sql,
                r#""roles"."realm_id" = '00000000-0000-0000-0000-000000000000'"#
            ),
            "{sql}"
        );
    }

    #[test]
    fn text_filters_are_escaped_contains_matches() {
        let sql = sql(&RoleFilter {
            name: Some("a%".to_string()),
            description: Some("b".to_string()),
            ..RoleFilter::default()
        });
        assert!(
            str::contains(&sql, r#""roles"."name" ILIKE E'%a\\%%'"#),
            "{sql}"
        );
        assert!(
            str::contains(&sql, r#""roles"."description" ILIKE '%b%'"#),
            "{sql}"
        );
    }

    #[test]
    fn qualified_name_matches_a_realm_role_name_or_a_client_qualified_value_exactly() {
        let sql = sql(&RoleFilter {
            qualified_name: Some("app.ns_%".to_string()),
            ..RoleFilter::default()
        });
        assert!(
            str::contains(
                &sql,
                r#"AND (("roles"."client_id" IS NULL AND "roles"."name" = 'app.ns_%') OR EXISTS(SELECT 1 FROM "clients" WHERE "clients"."id" = "roles"."client_id" AND "clients"."realm_id" = '00000000-0000-0000-0000-000000000000' AND ("clients"."client_id" || '.' || "roles"."name") = 'app.ns_%'))"#
            ),
            "{sql}"
        );
        assert!(!str::contains(&sql, "ILIKE"), "{sql}");
    }

    #[test]
    fn exact_filters_are_equalities() {
        let client = Uuid::from_u128(7);
        let sql = sql(&RoleFilter {
            require_mfa: Some(true),
            client_id: Some(client),
            ..RoleFilter::default()
        });
        assert!(
            str::contains(&sql, r#""roles"."require_mfa" = TRUE"#),
            "{sql}"
        );
        assert!(
            str::contains(&sql, &format!(r#""roles"."client_id" = '{client}'"#)),
            "{sql}"
        );
    }

    #[test]
    fn ids_filter_is_an_in_list() {
        let first = Uuid::from_u128(1);
        let second = Uuid::from_u128(2);
        let sql = sql(&RoleFilter {
            ids: Some(vec![first, second]),
            ..RoleFilter::default()
        });
        assert!(
            str::contains(&sql, &format!(r#""roles"."id" IN ('{first}', '{second}')"#)),
            "{sql}"
        );
    }

    #[test]
    fn scope_follows_the_client_link() {
        let realm = sql(&RoleFilter {
            scope: Some(RoleScope::Realm),
            ..RoleFilter::default()
        });
        assert!(realm.contains(r#""roles"."client_id" IS NULL"#), "{realm}");
        let client = sql(&RoleFilter {
            scope: Some(RoleScope::Client),
            ..RoleFilter::default()
        });
        assert!(
            client.contains(r#""roles"."client_id" IS NOT NULL"#),
            "{client}"
        );
    }

    #[test]
    fn has_permissions_compares_the_bitfield_with_zero() {
        let granting = sql(&RoleFilter {
            has_permissions: Some(true),
            ..RoleFilter::default()
        });
        assert!(
            granting.contains(r#""roles"."permissions" <> 0"#),
            "{granting}"
        );
        let empty = sql(&RoleFilter {
            has_permissions: Some(false),
            ..RoleFilter::default()
        });
        assert!(empty.contains(r#""roles"."permissions" = 0"#), "{empty}");
    }

    #[test]
    fn search_matches_the_name_the_description_or_the_client_identifier() {
        let sql = sql(&RoleFilter {
            search: Some("app%".to_string()),
            ..RoleFilter::default()
        });
        assert!(
            str::contains(
                &sql,
                r#"AND (("roles"."name" ILIKE E'%app\\%%') OR ("roles"."description" ILIKE E'%app\\%%') OR "roles"."client_id" IN (SELECT "clients"."id" FROM "clients" WHERE "clients"."realm_id" = '00000000-0000-0000-0000-000000000000' AND ("clients"."client_id" ILIKE E'%app\\%%')) OR EXISTS("#
            ),
            "{sql}"
        );
    }

    #[test]
    fn search_also_matches_the_full_qualified_client_value() {
        let sql = sql(&RoleFilter {
            search: Some("app-web.ns.adm_".to_string()),
            ..RoleFilter::default()
        });
        assert!(
            str::contains(
                &sql,
                r#"OR EXISTS(SELECT 1 FROM "clients" WHERE "clients"."id" = "roles"."client_id" AND "clients"."realm_id" = '00000000-0000-0000-0000-000000000000' AND (("clients"."client_id" || '.' || "roles"."name") ILIKE E'%app-web.ns.adm\\_%')))"#
            ),
            "{sql}"
        );
        assert_eq!(sql.matches("ILIKE").count(), 4, "{sql}");
    }
}
