use chrono::Utc;
use sea_orm::ActiveValue::Set;
use sea_orm::{
    ColumnTrait, ConnectionTrait, DatabaseConnection, DbBackend, EntityTrait, QueryFilter,
    QuerySelect, Statement,
};
use tracing::error;
use uuid::Uuid;

use ferriskey_domain::realm::scope::Scoped;
use ferriskey_domain::role::entities::Role;
use ferriskey_domain::role::permission::Permissions;
use ferriskey_organization::{GroupId, GroupRoleMapping, GroupRoleRepository};

use crate::domain::common::entities::app_errors::CoreError;
use crate::domain::common::generate_timestamp;
use crate::entity::organization_group_roles::{
    ActiveModel as RoleActiveModel, Column as RoleColumn, Entity as RoleEntity, Model as RoleModel,
};

const EFFECTIVE_PERMISSIONS_SQL: &str = r#"
WITH RECURSIVE lineage AS (
    SELECT id, parent_group_id
    FROM organization_groups
    WHERE id = $1
  UNION
    SELECT p.id, p.parent_group_id
    FROM organization_groups p
    JOIN lineage l ON l.parent_group_id = p.id
)
SELECT COALESCE(bit_or(r.permissions), 0) AS permissions
FROM lineage l
JOIN organization_group_roles gr ON gr.group_id = l.id
JOIN roles r ON r.id = gr.role_id
"#;

#[derive(Debug, Clone)]
pub struct PostgresGroupRoleRepository {
    pub db: DatabaseConnection,
}

impl PostgresGroupRoleRepository {
    pub fn new(db: DatabaseConnection) -> Self {
        Self { db }
    }
}

fn model_to_domain(model: RoleModel) -> GroupRoleMapping {
    GroupRoleMapping {
        id: model.id,
        group_id: GroupId::new(model.group_id),
        role_id: model.role_id,
        created_at: model.created_at.with_timezone(&Utc),
    }
}

impl GroupRoleRepository for PostgresGroupRoleRepository {
    async fn assign_role(
        &self,
        group_id: GroupId,
        role: &Scoped<Role>,
    ) -> Result<GroupRoleMapping, CoreError> {
        let (_, timestamp) = generate_timestamp();
        let id = Uuid::new_v7(timestamp);
        let now = Utc::now().fixed_offset();

        let model = RoleEntity::insert(RoleActiveModel {
            id: Set(id),
            group_id: Set(group_id.as_uuid()),
            role_id: Set(role.get().id),
            created_at: Set(now),
        })
        .exec_with_returning(&self.db)
        .await
        .map_err(|e| {
            error!("Failed to assign group role: {}", e);
            CoreError::InternalServerError
        })?;

        Ok(model_to_domain(model))
    }

    async fn revoke_role(&self, group_id: GroupId, role: &Scoped<Role>) -> Result<(), CoreError> {
        RoleEntity::delete_many()
            .filter(RoleColumn::GroupId.eq(group_id.as_uuid()))
            .filter(RoleColumn::RoleId.eq(role.get().id))
            .exec(&self.db)
            .await
            .map_err(|e| {
                error!("Failed to revoke group role: {}", e);
                CoreError::InternalServerError
            })?;

        Ok(())
    }

    async fn list_role_ids(&self, group_id: GroupId) -> Result<Vec<Uuid>, CoreError> {
        let ids = RoleEntity::find()
            .filter(RoleColumn::GroupId.eq(group_id.as_uuid()))
            .select_only()
            .column(RoleColumn::RoleId)
            .into_tuple::<Uuid>()
            .all(&self.db)
            .await
            .map_err(|e| {
                error!("Failed to list group role ids: {}", e);
                CoreError::InternalServerError
            })?;

        Ok(ids)
    }

    async fn list_effective_permissions(
        &self,
        group_id: GroupId,
    ) -> Result<Vec<String>, CoreError> {
        let bitfield = self
            .db
            .query_one_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                EFFECTIVE_PERMISSIONS_SQL,
                [group_id.as_uuid().into()],
            ))
            .await
            .and_then(|row| row.map_or(Ok(0), |row| row.try_get::<i64>("", "permissions")))
            .map_err(|e| {
                error!(
                    "Failed to resolve the effective permissions of a group: {}",
                    e
                );
                CoreError::InternalServerError
            })?;

        Ok(Permissions::to_names(&Permissions::from_bitfield(
            bitfield as u64,
        )))
    }
}
