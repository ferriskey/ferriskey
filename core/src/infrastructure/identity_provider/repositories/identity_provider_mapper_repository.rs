use chrono::Utc;
use sea_orm::{
    ActiveValue::Set, ColumnTrait, ConnectionTrait, DatabaseConnection, DatabaseTransaction,
    DbBackend, DbErr, EntityTrait, JoinType, QueryFilter, QueryOrder, QuerySelect, RelationTrait,
    SqlErr, Statement, TransactionTrait, Value,
};
use tracing::instrument;
use uuid::Uuid;

use crate::domain::abyss::identity_provider::IdentityProviderId;
use crate::domain::abyss::identity_provider::mapper::{
    AppliedEffect, AppliedPlan, EffectOutcome, IdentityProviderMapper,
    IdentityProviderMapperRepository, IdpMapperConfig, IdpMapperSyncMode, MapperGrant, MapperSkip,
    MapperSnapshot, MapperTarget, MappingEffect, MappingPlan, UserProperty,
};
use crate::domain::common::entities::app_errors::CoreError;
use crate::domain::common::generate_uuid_v7;
use crate::domain::realm::entities::RealmId;
use crate::entity::{identity_provider_mapper_grants as grants, identity_provider_mappers as rows};

const KIND_ROLE: &str = "role";
const KIND_GROUP: &str = "group";
const KIND_ATTRIBUTE: &str = "attribute";

#[derive(Debug, Clone)]
pub struct PostgresIdentityProviderMapperRepository {
    db: DatabaseConnection,
}

impl PostgresIdentityProviderMapperRepository {
    pub fn new(db: DatabaseConnection) -> Self {
        Self { db }
    }
}

fn storage_error(context: &'static str) -> impl Fn(DbErr) -> CoreError {
    move |error| {
        tracing::error!(error = %error, "identity provider mapper storage failed: {context}");
        CoreError::InternalServerError
    }
}

fn write_error(context: &'static str) -> impl Fn(DbErr) -> CoreError {
    move |error| match error.sql_err() {
        Some(SqlErr::UniqueConstraintViolation(_)) => CoreError::AlreadyExists,
        Some(SqlErr::ForeignKeyConstraintViolation(_)) => CoreError::NotFound,
        _ => storage_error(context)(error),
    }
}

fn row_to_mapper(row: rows::Model) -> Result<IdentityProviderMapper, CoreError> {
    let config = IdpMapperConfig::from_wire(&row.mapper_type, &row.config)?;
    let sync_mode = IdpMapperSyncMode::try_from(row.sync_mode.as_str())?;
    Ok(IdentityProviderMapper {
        id: row.id,
        identity_provider_id: IdentityProviderId::from(row.identity_provider_id),
        realm_id: RealmId::from(row.realm_id),
        name: row.name,
        sync_mode,
        config,
        created_at: row.created_at.with_timezone(&Utc),
        updated_at: row.updated_at.with_timezone(&Utc),
    })
}

fn target_columns(target: &MapperTarget) -> Option<(&'static str, String)> {
    match target {
        MapperTarget::Role(role_id) => Some((KIND_ROLE, role_id.to_string())),
        MapperTarget::Group {
            organization_id,
            group_id,
        } => Some((KIND_GROUP, format!("{organization_id}:{group_id}"))),
        MapperTarget::Attribute(key) => Some((KIND_ATTRIBUTE, key.clone())),
        MapperTarget::Property(_) => None,
    }
}

fn target_from_columns(kind: &str, key: &str) -> Option<MapperTarget> {
    match kind {
        KIND_ROLE => Uuid::parse_str(key).ok().map(MapperTarget::Role),
        KIND_GROUP => {
            let (organization_id, group_id) = key.split_once(':')?;
            Some(MapperTarget::Group {
                organization_id: Uuid::parse_str(organization_id).ok()?,
                group_id: Uuid::parse_str(group_id).ok()?,
            })
        }
        KIND_ATTRIBUTE => Some(MapperTarget::Attribute(key.to_string())),
        _ => None,
    }
}

fn statement(sql: &str, values: Vec<Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Postgres, sql, values)
}

async fn exists(
    txn: &DatabaseTransaction,
    sql: &str,
    values: Vec<Value>,
) -> Result<bool, CoreError> {
    txn.query_one_raw(statement(sql, values))
        .await
        .map(|row| row.is_some())
        .map_err(storage_error("lookup"))
}

async fn affected(
    txn: &DatabaseTransaction,
    sql: &str,
    values: Vec<Value>,
) -> Result<u64, CoreError> {
    txn.execute_raw(statement(sql, values))
        .await
        .map(|result| result.rows_affected())
        .map_err(storage_error("write"))
}

const MAX_PROPERTY_LEN: usize = 255;

async fn record_grant(
    txn: &DatabaseTransaction,
    mapper_id: Uuid,
    user_id: Uuid,
    kind: &str,
    key: &str,
    assignment_id: String,
) -> Result<(), CoreError> {
    affected(
        txn,
        "INSERT INTO identity_provider_mapper_grants \
         (mapper_id, user_id, target_kind, target_key, assignment_id) \
         VALUES ($1, $2, $3, $4, $5) \
         ON CONFLICT (mapper_id, user_id, target_kind, target_key) DO UPDATE \
         SET assignment_id = EXCLUDED.assignment_id, created_at = NOW()",
        vec![
            mapper_id.into(),
            user_id.into(),
            kind.into(),
            key.into(),
            assignment_id.into(),
        ],
    )
    .await
    .map(|_| ())
}

async fn release_grant(
    txn: &DatabaseTransaction,
    mapper_id: Uuid,
    user_id: Uuid,
    kind: &str,
    key: &str,
) -> Result<Option<String>, CoreError> {
    let released = txn
        .query_one_raw(statement(
            "DELETE FROM identity_provider_mapper_grants \
             WHERE mapper_id = $1 AND user_id = $2 AND target_kind = $3 AND target_key = $4 \
             RETURNING assignment_id",
            vec![mapper_id.into(), user_id.into(), kind.into(), key.into()],
        ))
        .await
        .map_err(storage_error("release grant"))?;
    released
        .map(|row| row.try_get::<String>("", "assignment_id"))
        .transpose()
        .map_err(storage_error("read released grant"))
}

async fn grant_role(
    txn: &DatabaseTransaction,
    mapper_id: Uuid,
    user_id: Uuid,
    realm_id: Uuid,
    role_id: Uuid,
) -> Result<EffectOutcome, CoreError> {
    let role_exists = exists(
        txn,
        "SELECT 1 FROM roles WHERE id = $1 AND realm_id = $2 FOR KEY SHARE",
        vec![role_id.into(), realm_id.into()],
    )
    .await?;
    if !role_exists {
        return Ok(EffectOutcome::Skipped(MapperSkip::TargetDeleted));
    }

    let inserted = txn
        .query_one_raw(statement(
            "INSERT INTO user_role (user_id, role_id) VALUES ($1, $2) \
             ON CONFLICT (user_id, role_id) DO NOTHING \
             RETURNING (EXTRACT(EPOCH FROM created_at) * 1000000)::BIGINT AS assigned_at",
            vec![user_id.into(), role_id.into()],
        ))
        .await
        .map_err(storage_error("grant role"))?;
    let Some(inserted) = inserted else {
        return Ok(EffectOutcome::AlreadyPresent);
    };
    let assignment_id: i64 = inserted
        .try_get("", "assigned_at")
        .map_err(storage_error("read role assignment"))?;
    record_grant(
        txn,
        mapper_id,
        user_id,
        KIND_ROLE,
        &role_id.to_string(),
        assignment_id.to_string(),
    )
    .await?;
    Ok(EffectOutcome::Applied)
}

async fn grant_group(
    txn: &DatabaseTransaction,
    mapper_id: Uuid,
    user_id: Uuid,
    realm_id: Uuid,
    organization_id: Uuid,
    group_id: Uuid,
) -> Result<EffectOutcome, CoreError> {
    let group_exists = exists(
        txn,
        "SELECT 1 FROM organization_groups g \
         JOIN organizations o ON o.id = g.organization_id \
         WHERE g.id = $1 AND g.organization_id = $2 AND o.realm_id = $3 \
         FOR KEY SHARE",
        vec![group_id.into(), organization_id.into(), realm_id.into()],
    )
    .await?;
    if !group_exists {
        return Ok(EffectOutcome::Skipped(MapperSkip::TargetDeleted));
    }

    let joined_organization = affected(
        txn,
        "INSERT INTO organization_members (id, organization_id, user_id) VALUES ($1, $2, $3) \
         ON CONFLICT (organization_id, user_id) DO NOTHING",
        vec![
            generate_uuid_v7().into(),
            organization_id.into(),
            user_id.into(),
        ],
    )
    .await?;

    let membership_id = generate_uuid_v7();
    let inserted = exists(
        txn,
        "INSERT INTO organization_group_members (id, group_id, user_id) VALUES ($1, $2, $3) \
         ON CONFLICT (group_id, user_id) DO NOTHING RETURNING id",
        vec![membership_id.into(), group_id.into(), user_id.into()],
    )
    .await?;
    if !inserted {
        return Ok(if joined_organization > 0 {
            EffectOutcome::Applied
        } else {
            EffectOutcome::AlreadyPresent
        });
    }
    let key = format!("{organization_id}:{group_id}");
    record_grant(
        txn,
        mapper_id,
        user_id,
        KIND_GROUP,
        &key,
        membership_id.to_string(),
    )
    .await?;
    Ok(EffectOutcome::Applied)
}

async fn set_attribute(
    txn: &DatabaseTransaction,
    mapper_id: Uuid,
    user_id: Uuid,
    realm_id: Uuid,
    key: &str,
    value: &str,
) -> Result<EffectOutcome, CoreError> {
    if value.contains('\0') {
        return Ok(EffectOutcome::Skipped(MapperSkip::ClaimShape));
    }
    let written = txn
        .query_one_raw(statement(
            "INSERT INTO user_attributes (id, user_id, realm_id, key, value) \
             VALUES ($1, $2, $3, $4, $5) \
             ON CONFLICT (user_id, key) DO UPDATE \
             SET value = EXCLUDED.value, updated_at = NOW() \
             WHERE user_attributes.value IS DISTINCT FROM EXCLUDED.value \
             RETURNING id, (xmax = 0) AS inserted",
            vec![
                generate_uuid_v7().into(),
                user_id.into(),
                realm_id.into(),
                key.into(),
                value.into(),
            ],
        ))
        .await
        .map_err(storage_error("set attribute"))?;

    let Some(written) = written else {
        return Ok(EffectOutcome::AlreadyPresent);
    };
    let inserted: bool = written
        .try_get("", "inserted")
        .map_err(storage_error("read attribute outcome"))?;
    if inserted {
        let attribute_id: Uuid = written
            .try_get("", "id")
            .map_err(storage_error("read attribute id"))?;
        record_grant(
            txn,
            mapper_id,
            user_id,
            KIND_ATTRIBUTE,
            key,
            attribute_id.to_string(),
        )
        .await?;
    }
    Ok(EffectOutcome::Applied)
}

async fn set_property(
    txn: &DatabaseTransaction,
    user_id: Uuid,
    realm_id: Uuid,
    property: UserProperty,
    value: &str,
) -> Result<EffectOutcome, CoreError> {
    if value.contains('\0') || value.chars().count() > MAX_PROPERTY_LEN {
        return Ok(EffectOutcome::Skipped(MapperSkip::ClaimShape));
    }
    let sql = match property {
        UserProperty::FirstName => {
            "UPDATE users SET firstname = $1, updated_at = NOW() \
             WHERE id = $2 AND realm_id = $3 AND firstname IS DISTINCT FROM $1"
        }
        UserProperty::LastName => {
            "UPDATE users SET lastname = $1, updated_at = NOW() \
             WHERE id = $2 AND realm_id = $3 AND lastname IS DISTINCT FROM $1"
        }
    };
    let updated = affected(
        txn,
        sql,
        vec![value.into(), user_id.into(), realm_id.into()],
    )
    .await?;
    if updated > 0 {
        return Ok(EffectOutcome::Applied);
    }
    let user_in_realm = exists(
        txn,
        "SELECT 1 FROM users WHERE id = $1 AND realm_id = $2",
        vec![user_id.into(), realm_id.into()],
    )
    .await?;
    if !user_in_realm {
        return Err(CoreError::NotFound);
    }
    Ok(EffectOutcome::AlreadyPresent)
}

async fn revoke(
    txn: &DatabaseTransaction,
    mapper_id: Uuid,
    user_id: Uuid,
    target: &MapperTarget,
) -> Result<EffectOutcome, CoreError> {
    let Some((kind, key)) = target_columns(target) else {
        return Ok(EffectOutcome::Skipped(MapperSkip::ClaimShape));
    };
    let Some(assignment_id) = release_grant(txn, mapper_id, user_id, kind, &key).await? else {
        return Ok(EffectOutcome::AlreadyPresent);
    };

    let removed = match target {
        MapperTarget::Role(role_id) => {
            let Ok(assignment_id) = assignment_id.parse::<i64>() else {
                return Ok(EffectOutcome::AlreadyPresent);
            };
            affected(
                txn,
                "DELETE FROM user_role WHERE user_id = $2 AND role_id = $3 \
                 AND (EXTRACT(EPOCH FROM created_at) * 1000000)::BIGINT = $1",
                vec![assignment_id.into(), user_id.into(), (*role_id).into()],
            )
            .await?
        }
        MapperTarget::Group { group_id, .. } => {
            let Ok(assignment_id) = Uuid::parse_str(&assignment_id) else {
                return Ok(EffectOutcome::AlreadyPresent);
            };
            affected(
                txn,
                "DELETE FROM organization_group_members \
                 WHERE id = $1 AND user_id = $2 AND group_id = $3",
                vec![assignment_id.into(), user_id.into(), (*group_id).into()],
            )
            .await?
        }
        MapperTarget::Attribute(attribute) => {
            let Ok(assignment_id) = Uuid::parse_str(&assignment_id) else {
                return Ok(EffectOutcome::AlreadyPresent);
            };
            affected(
                txn,
                "DELETE FROM user_attributes WHERE id = $1 AND user_id = $2 AND key = $3",
                vec![
                    assignment_id.into(),
                    user_id.into(),
                    attribute.as_str().into(),
                ],
            )
            .await?
        }
        MapperTarget::Property(_) => 0,
    };

    if removed > 0 {
        Ok(EffectOutcome::Applied)
    } else {
        Ok(EffectOutcome::AlreadyPresent)
    }
}

async fn revoke_all_grants_but(
    txn: &DatabaseTransaction,
    mapper_id: Uuid,
    kept: &[MapperTarget],
) -> Result<(), CoreError> {
    let kept: Vec<serde_json::Value> = kept
        .iter()
        .filter_map(target_columns)
        .map(|(kind, key)| serde_json::json!([kind, key]))
        .collect();
    txn.execute_raw(statement(
        "WITH released AS ( \
             DELETE FROM identity_provider_mapper_grants AS g \
             USING identity_provider_mappers AS updated, identity_provider_mappers AS owner \
             WHERE updated.id = $1 \
               AND owner.identity_provider_id = updated.identity_provider_id \
               AND owner.sync_mode = 'force' \
               AND g.mapper_id = owner.id \
               AND NOT EXISTS ( \
                 SELECT 1 FROM jsonb_array_elements($2::text::jsonb) AS k \
                 WHERE k->>0 = g.target_kind AND k->>1 = g.target_key) \
             RETURNING g.user_id, g.target_kind, g.target_key, g.assignment_id \
         ), roles AS ( \
             DELETE FROM user_role AS ur USING released AS r \
             WHERE r.target_kind = 'role' AND ur.user_id = r.user_id \
               AND ur.role_id::text = r.target_key \
               AND ((EXTRACT(EPOCH FROM ur.created_at) * 1000000)::BIGINT)::text = r.assignment_id \
             RETURNING 1 \
         ), groups AS ( \
             DELETE FROM organization_group_members AS m USING released AS r \
             WHERE r.target_kind = 'group' AND m.id::text = r.assignment_id \
               AND m.user_id = r.user_id \
               AND m.group_id::text = split_part(r.target_key, ':', 2) \
             RETURNING 1 \
         ), attributes AS ( \
             DELETE FROM user_attributes AS a USING released AS r \
             WHERE r.target_kind = 'attribute' AND a.id::text = r.assignment_id \
               AND a.user_id = r.user_id AND a.key = r.target_key \
             RETURNING 1 \
         ) \
         SELECT (SELECT COUNT(*) FROM roles) + (SELECT COUNT(*) FROM groups) \
              + (SELECT COUNT(*) FROM attributes)",
        vec![
            mapper_id.into(),
            serde_json::Value::Array(kept).to_string().into(),
        ],
    ))
    .await
    .map_err(storage_error("revoke retargeted grants"))?;
    Ok(())
}

async fn apply_effect(
    txn: &DatabaseTransaction,
    user_id: Uuid,
    realm_id: Uuid,
    effect: &MappingEffect,
) -> Result<EffectOutcome, CoreError> {
    match effect {
        MappingEffect::Grant {
            mapper_id,
            target: MapperTarget::Role(role_id),
        } => grant_role(txn, *mapper_id, user_id, realm_id, *role_id).await,
        MappingEffect::Grant {
            mapper_id,
            target:
                MapperTarget::Group {
                    organization_id,
                    group_id,
                },
        } => {
            grant_group(
                txn,
                *mapper_id,
                user_id,
                realm_id,
                *organization_id,
                *group_id,
            )
            .await
        }
        MappingEffect::Set {
            mapper_id,
            target: MapperTarget::Attribute(key),
            value,
        } => set_attribute(txn, *mapper_id, user_id, realm_id, key, value).await,
        MappingEffect::Set {
            target: MapperTarget::Property(property),
            value,
            ..
        } => set_property(txn, user_id, realm_id, *property, value).await,
        MappingEffect::Revoke { mapper_id, target } => {
            revoke(txn, *mapper_id, user_id, target).await
        }
        MappingEffect::Grant { .. } | MappingEffect::Set { .. } => {
            Ok(EffectOutcome::Skipped(MapperSkip::ClaimShape))
        }
    }
}

impl IdentityProviderMapperRepository for PostgresIdentityProviderMapperRepository {
    #[instrument(skip(self, mapper), fields(mapper.id = %mapper.id, idp_id = %mapper.identity_provider_id))]
    async fn create(
        &self,
        mapper: &IdentityProviderMapper,
    ) -> Result<IdentityProviderMapper, CoreError> {
        let (mapper_type, config) = mapper.config.to_wire();
        let payload = rows::ActiveModel {
            id: Set(mapper.id),
            identity_provider_id: Set(mapper.identity_provider_id.into()),
            realm_id: Set(mapper.realm_id.into()),
            name: Set(mapper.name.clone()),
            mapper_type: Set(mapper_type.to_string()),
            sync_mode: Set(mapper.sync_mode.as_str().to_string()),
            config: Set(config),
            created_at: Set(mapper.created_at.fixed_offset()),
            updated_at: Set(mapper.updated_at.fixed_offset()),
        };

        rows::Entity::insert(payload)
            .exec(&self.db)
            .await
            .map_err(write_error("create"))?;
        Ok(mapper.clone())
    }

    #[instrument(skip(self), fields(idp_id = %provider_id))]
    async fn get(
        &self,
        provider_id: IdentityProviderId,
        mapper_id: Uuid,
    ) -> Result<Option<IdentityProviderMapper>, CoreError> {
        rows::Entity::find_by_id(mapper_id)
            .filter(rows::Column::IdentityProviderId.eq(Uuid::from(provider_id)))
            .one(&self.db)
            .await
            .map_err(storage_error("get"))?
            .map(row_to_mapper)
            .transpose()
    }

    #[instrument(skip(self, mapper, revoke_all_but), fields(mapper.id = %mapper.id, idp_id = %mapper.identity_provider_id))]
    async fn update(
        &self,
        mapper: &IdentityProviderMapper,
        revoke_all_but: Option<Vec<MapperTarget>>,
    ) -> Result<IdentityProviderMapper, CoreError> {
        let (mapper_type, config) = mapper.config.to_wire();
        let changes = rows::ActiveModel {
            name: Set(mapper.name.clone()),
            mapper_type: Set(mapper_type.to_string()),
            sync_mode: Set(mapper.sync_mode.as_str().to_string()),
            config: Set(config),
            updated_at: Set(mapper.updated_at.fixed_offset()),
            ..Default::default()
        };

        let txn = self.db.begin().await.map_err(storage_error("begin"))?;
        let result = rows::Entity::update_many()
            .set(changes)
            .filter(rows::Column::Id.eq(mapper.id))
            .filter(rows::Column::IdentityProviderId.eq(Uuid::from(mapper.identity_provider_id)))
            .exec(&txn)
            .await
            .map_err(write_error("update"))?;
        if result.rows_affected == 0 {
            return Err(CoreError::NotFound);
        }
        if let Some(kept) = revoke_all_but {
            revoke_all_grants_but(&txn, mapper.id, &kept).await?;
        }
        txn.commit().await.map_err(storage_error("commit"))?;
        Ok(mapper.clone())
    }

    #[instrument(skip(self), fields(idp_id = %provider_id))]
    async fn delete(
        &self,
        provider_id: IdentityProviderId,
        mapper_id: Uuid,
    ) -> Result<MapperSnapshot, CoreError> {
        let removed = rows::Entity::delete_many()
            .filter(rows::Column::Id.eq(mapper_id))
            .filter(rows::Column::IdentityProviderId.eq(Uuid::from(provider_id)))
            .exec_with_returning(&self.db)
            .await
            .map_err(storage_error("delete"))?
            .into_iter()
            .next()
            .ok_or(CoreError::NotFound)?;
        Ok(MapperSnapshot {
            id: removed.id,
            identity_provider_id: IdentityProviderId::from(removed.identity_provider_id),
            realm_id: RealmId::from(removed.realm_id),
            name: removed.name,
            mapper_type: removed.mapper_type,
            sync_mode: removed.sync_mode,
            config: removed.config,
        })
    }

    #[instrument(skip(self), fields(idp_id = %provider_id))]
    async fn list_by_provider(
        &self,
        provider_id: IdentityProviderId,
    ) -> Result<Vec<IdentityProviderMapper>, CoreError> {
        let stored = rows::Entity::find()
            .filter(rows::Column::IdentityProviderId.eq(Uuid::from(provider_id)))
            .order_by_asc(rows::Column::CreatedAt)
            .order_by_asc(rows::Column::Id)
            .all(&self.db)
            .await
            .map_err(storage_error("list"))?;

        Ok(stored
            .into_iter()
            .filter_map(|row| {
                let id = row.id;
                match row_to_mapper(row) {
                    Ok(mapper) => Some(mapper),
                    Err(_) => {
                        tracing::warn!(mapper.id = %id, "skipping an identity provider mapper with an unreadable configuration");
                        None
                    }
                }
            })
            .collect())
    }

    #[instrument(skip(self), fields(idp_id = %provider_id, user_id = %user_id))]
    async fn list_owned(
        &self,
        provider_id: IdentityProviderId,
        user_id: Uuid,
    ) -> Result<Vec<MapperGrant>, CoreError> {
        let stored = grants::Entity::find()
            .join(
                JoinType::InnerJoin,
                grants::Relation::IdentityProviderMappers.def(),
            )
            .filter(rows::Column::IdentityProviderId.eq(Uuid::from(provider_id)))
            .filter(grants::Column::UserId.eq(user_id))
            .order_by_asc(grants::Column::CreatedAt)
            .all(&self.db)
            .await
            .map_err(storage_error("list owned"))?;

        Ok(stored
            .into_iter()
            .filter_map(|grant| {
                let Some(target) = target_from_columns(&grant.target_kind, &grant.target_key)
                else {
                    tracing::warn!(mapper.id = %grant.mapper_id, "skipping an unreadable identity provider mapper grant");
                    return None;
                };
                Some(MapperGrant {
                    mapper_id: grant.mapper_id,
                    target,
                })
            })
            .collect())
    }

    #[instrument(skip(self, plan), fields(user_id = %user_id, effects = plan.effects.len()))]
    async fn apply_plan(
        &self,
        user_id: Uuid,
        realm_id: RealmId,
        plan: &MappingPlan,
    ) -> Result<AppliedPlan, CoreError> {
        if plan.is_empty() {
            return Ok(AppliedPlan::default());
        }
        let realm_id = Uuid::from(realm_id);
        let txn = self.db.begin().await.map_err(storage_error("begin"))?;

        exists(
            &txn,
            "SELECT pg_advisory_xact_lock(hashtextextended($1::text, 0))",
            vec![user_id.into()],
        )
        .await?;
        let user_in_realm = exists(
            &txn,
            "SELECT 1 FROM users WHERE id = $1 AND realm_id = $2",
            vec![user_id.into(), realm_id.into()],
        )
        .await?;
        if !user_in_realm {
            return Err(CoreError::Forbidden(
                "the user does not belong to the mapper realm".to_string(),
            ));
        }
        let mut mapper_ids: Vec<Uuid> = plan.effects.iter().map(MappingEffect::mapper_id).collect();
        mapper_ids.sort_unstable();
        mapper_ids.dedup();
        for mapper_id in mapper_ids {
            let mapper_in_realm = exists(
                &txn,
                "SELECT 1 FROM identity_provider_mappers WHERE id = $1 AND realm_id = $2",
                vec![mapper_id.into(), realm_id.into()],
            )
            .await?;
            if !mapper_in_realm {
                return Err(CoreError::Forbidden(
                    "a mapper in the plan belongs to another realm".to_string(),
                ));
            }
        }

        let mut applied = Vec::with_capacity(plan.effects.len());
        for effect in &plan.effects {
            let outcome = apply_effect(&txn, user_id, realm_id, effect).await?;
            applied.push(AppliedEffect {
                effect: effect.clone(),
                outcome,
            });
        }

        txn.commit().await.map_err(storage_error("commit"))?;
        Ok(AppliedPlan { effects: applied })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::realm::entities::RealmId;
    use crate::domain::realm_transfer::bundle::{BundleHeader, BundleRealm, BundleRow};
    use crate::domain::realm_transfer::ports::{RealmArchiveRepository, RowSink, RowSource};
    use crate::domain::realm_transfer::value_objects::ImportMode;
    use crate::infrastructure::realm_transfer::postgres_archive::PostgresRealmArchiveRepository;
    use crate::infrastructure::repositories::keystore_repository::PRIVATE_KEY_PURPOSE;
    use crate::infrastructure::sealed_secrets_testing::{
        TestSchema, migrated_schema, sealing_cipher,
    };
    use ferriskey_security::crypto::secret_cipher::SecretCipher;
    use serde_json::{Value, json};
    use sqlx::PgPool;

    struct World {
        schema: TestSchema,
        repository: PostgresIdentityProviderMapperRepository,
        realm_id: Uuid,
        provider_id: Uuid,
        user_id: Uuid,
    }

    async fn run(pool: &PgPool, sql: &str, ids: &[Uuid]) {
        let mut query = sqlx::query(sqlx::AssertSqlSafe(sql));
        for id in ids {
            query = query.bind(*id);
        }
        query
            .execute(pool)
            .await
            .unwrap_or_else(|error| panic!("{sql}: {error}"));
    }

    async fn count(pool: &PgPool, sql: &str, ids: &[Uuid]) -> i64 {
        let mut query = sqlx::query_scalar(sqlx::AssertSqlSafe(sql));
        for id in ids {
            query = query.bind(*id);
        }
        query
            .fetch_one(pool)
            .await
            .unwrap_or_else(|error| panic!("{sql}: {error}"))
    }

    async fn insert_user(pool: &PgPool, realm_id: Uuid, username: &str) -> Uuid {
        let user_id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO users (id, realm_id, username, email, email_verified, enabled, firstname, lastname, created_at, updated_at) \
             VALUES ($1, $2, $3, $4, true, true, 'Ada', 'Lovelace', NOW(), NOW())",
        )
        .bind(user_id)
        .bind(realm_id)
        .bind(username)
        .bind(format!("{username}@acme.test"))
        .execute(pool)
        .await
        .expect("user");
        user_id
    }

    async fn insert_provider(pool: &PgPool, realm_id: Uuid, alias: &str) -> Uuid {
        let provider_id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO identity_providers (id, realm_id, alias, provider_id, config) \
             VALUES ($1, $2, $3, 'oidc', '{}'::jsonb)",
        )
        .bind(provider_id)
        .bind(realm_id)
        .bind(alias)
        .execute(pool)
        .await
        .expect("provider");
        provider_id
    }

    async fn insert_role(pool: &PgPool, realm_id: Uuid, name: &str) -> Uuid {
        let role_id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO roles (id, name, permissions, realm_id, created_at, updated_at) \
             VALUES ($1, $2, 0, $3, NOW(), NOW())",
        )
        .bind(role_id)
        .bind(name)
        .bind(realm_id)
        .execute(pool)
        .await
        .expect("role");
        role_id
    }

    async fn insert_group(pool: &PgPool, realm_id: Uuid) -> (Uuid, Uuid) {
        let organization_id = Uuid::now_v7();
        let group_id = Uuid::now_v7();
        run(
            pool,
            "INSERT INTO organizations (id, realm_id, name, alias, enabled, created_at, updated_at) \
             VALUES ($1, $2, 'Acme', 'acme', true, NOW(), NOW())",
            &[organization_id, realm_id],
        )
        .await;
        run(
            pool,
            "INSERT INTO organization_groups (id, organization_id, parent_group_id, name, created_at, updated_at) \
             VALUES ($1, $2, NULL, 'staff', NOW(), NOW())",
            &[group_id, organization_id],
        )
        .await;
        (organization_id, group_id)
    }

    async fn world() -> World {
        let schema = migrated_schema("idp_mapper_repository_test").await;
        let realm_id = Uuid::from(schema.realm.id());
        let provider_id = insert_provider(&schema.pool, realm_id, "corp").await;
        let user_id = insert_user(&schema.pool, realm_id, "alice").await;
        World {
            repository: PostgresIdentityProviderMapperRepository::new(schema.db.clone()),
            schema,
            realm_id,
            provider_id,
            user_id,
        }
    }

    fn hardcoded_role(role_id: Uuid) -> IdpMapperConfig {
        IdpMapperConfig::from_wire("hardcoded-role", &json!({"role_id": role_id}))
            .expect("hardcoded role")
    }

    fn group_config(organization_id: Uuid, group_id: Uuid) -> IdpMapperConfig {
        IdpMapperConfig::from_wire(
            "claim-to-group",
            &json!({
                "conditions": [{"claim": "groups", "match": "contains", "value": "staff"}],
                "organization_id": organization_id,
                "group_id": group_id,
            }),
        )
        .expect("group mapper")
    }

    fn attribute_config(attribute: &str) -> IdpMapperConfig {
        IdpMapperConfig::from_wire(
            "claim-to-attribute",
            &json!({"claim": "department", "attribute": attribute}),
        )
        .expect("attribute mapper")
    }

    fn mapper(world: &World, name: &str, config: IdpMapperConfig) -> IdentityProviderMapper {
        let now = Utc::now();
        IdentityProviderMapper {
            id: Uuid::now_v7(),
            identity_provider_id: IdentityProviderId::from(world.provider_id),
            realm_id: RealmId::from(world.realm_id),
            name: name.to_string(),
            sync_mode: IdpMapperSyncMode::Force,
            config,
            created_at: now,
            updated_at: now,
        }
    }

    async fn stored_mapper(
        world: &World,
        name: &str,
        config: IdpMapperConfig,
    ) -> IdentityProviderMapper {
        world
            .repository
            .create(&mapper(world, name, config))
            .await
            .expect("create mapper")
    }

    fn plan(effects: Vec<MappingEffect>) -> MappingPlan {
        MappingPlan { effects }
    }

    fn grant(mapper_id: Uuid, target: MapperTarget) -> MappingEffect {
        MappingEffect::Grant { mapper_id, target }
    }

    fn revoke_effect(mapper_id: Uuid, target: MapperTarget) -> MappingEffect {
        MappingEffect::Revoke { mapper_id, target }
    }

    async fn apply(world: &World, effects: Vec<MappingEffect>) -> Result<AppliedPlan, CoreError> {
        world
            .repository
            .apply_plan(world.user_id, RealmId::from(world.realm_id), &plan(effects))
            .await
    }

    async fn holds_role(world: &World, role_id: Uuid) -> bool {
        count(
            &world.schema.pool,
            "SELECT COUNT(*) FROM user_role WHERE user_id = $1 AND role_id = $2",
            &[world.user_id, role_id],
        )
        .await
            == 1
    }

    async fn grants_of(world: &World) -> i64 {
        count(
            &world.schema.pool,
            "SELECT COUNT(*) FROM identity_provider_mapper_grants WHERE user_id = $1",
            &[world.user_id],
        )
        .await
    }

    fn outcomes(applied: &AppliedPlan) -> Vec<EffectOutcome> {
        applied
            .effects
            .iter()
            .map(|applied| applied.outcome.clone())
            .collect()
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_mapper_is_stored_read_updated_and_deleted() {
        let world = world().await;
        let role_id = insert_role(&world.schema.pool, world.realm_id, "admin").await;
        let provider = IdentityProviderId::from(world.provider_id);
        let created = stored_mapper(&world, "admin-role", hardcoded_role(role_id)).await;

        let fetched = world
            .repository
            .get(provider, created.id)
            .await
            .expect("get")
            .expect("a mapper");
        assert_eq!(fetched.name, created.name);
        assert_eq!(fetched.config, created.config);
        assert_eq!(fetched.sync_mode, IdpMapperSyncMode::Force);
        assert_eq!(fetched.realm_id, created.realm_id);

        let renamed = IdentityProviderMapper {
            name: "renamed".to_string(),
            sync_mode: IdpMapperSyncMode::Import,
            config: attribute_config("department"),
            updated_at: Utc::now(),
            ..fetched
        };
        world
            .repository
            .update(&renamed, None)
            .await
            .expect("update");
        let reread = world
            .repository
            .get(provider, created.id)
            .await
            .expect("get")
            .expect("a mapper");
        assert_eq!(reread.name, "renamed");
        assert_eq!(reread.sync_mode, IdpMapperSyncMode::Import);
        assert_eq!(reread.config, attribute_config("department"));

        let listed = world
            .repository
            .list_by_provider(provider)
            .await
            .expect("list");
        assert_eq!(listed.len(), 1);

        let removed = world
            .repository
            .delete(provider, created.id)
            .await
            .expect("delete");
        let (stored_type, stored_config) = attribute_config("department").to_wire();
        assert_eq!(removed.id, created.id);
        assert_eq!(removed.name, "renamed");
        assert_eq!(removed.mapper_type, stored_type);
        assert_eq!(removed.sync_mode, "import");
        assert_eq!(removed.config, stored_config);
        assert!(
            world
                .repository
                .get(provider, created.id)
                .await
                .expect("get")
                .is_none()
        );
        assert!(matches!(
            world.repository.delete(provider, created.id).await,
            Err(CoreError::NotFound)
        ));
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_mapper_with_an_unreadable_configuration_is_still_deleted() {
        let world = world().await;
        let provider = IdentityProviderId::from(world.provider_id);
        let mapper_id = Uuid::now_v7();
        run(
            &world.schema.pool,
            "INSERT INTO identity_provider_mappers \
             (id, identity_provider_id, realm_id, name, mapper_type, sync_mode, config) \
             VALUES ($1, $2, $3, 'from-a-newer-version', 'future-type', 'force', '{}'::jsonb)",
            &[mapper_id, world.provider_id, world.realm_id],
        )
        .await;
        assert!(world.repository.get(provider, mapper_id).await.is_err());

        let removed = world
            .repository
            .delete(provider, mapper_id)
            .await
            .expect("delete");

        assert_eq!(removed.id, mapper_id);
        assert_eq!(removed.mapper_type, "future-type");
        assert_eq!(removed.config, json!({}));
        let left = count(
            &world.schema.pool,
            "SELECT COUNT(*) FROM identity_provider_mappers WHERE id = $1",
            &[mapper_id],
        )
        .await;
        assert_eq!(left, 0);
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_second_mapper_with_the_same_name_on_a_provider_is_refused() {
        let world = world().await;
        let role_id = insert_role(&world.schema.pool, world.realm_id, "admin").await;
        stored_mapper(&world, "same", hardcoded_role(role_id)).await;

        let duplicate = world
            .repository
            .create(&mapper(&world, "same", hardcoded_role(role_id)))
            .await;
        assert!(
            matches!(duplicate, Err(CoreError::AlreadyExists)),
            "{duplicate:?}"
        );

        let other = stored_mapper(&world, "other", hardcoded_role(role_id)).await;
        let clash = world
            .repository
            .update(
                &IdentityProviderMapper {
                    name: "same".to_string(),
                    ..other
                },
                None,
            )
            .await;
        assert!(matches!(clash, Err(CoreError::AlreadyExists)), "{clash:?}");

        let second_provider = insert_provider(&world.schema.pool, world.realm_id, "other").await;
        let elsewhere = IdentityProviderMapper {
            identity_provider_id: IdentityProviderId::from(second_provider),
            ..mapper(&world, "same", hardcoded_role(role_id))
        };
        world
            .repository
            .create(&elsewhere)
            .await
            .expect("the same name on another provider");
    }

    async fn grant_to(world: &World, user_id: Uuid, mapper_id: Uuid, target: MapperTarget) {
        world
            .repository
            .apply_plan(
                user_id,
                RealmId::from(world.realm_id),
                &plan(vec![grant(mapper_id, target)]),
            )
            .await
            .expect("grant");
    }

    async fn role_holders(world: &World, role_id: Uuid) -> i64 {
        count(
            &world.schema.pool,
            "SELECT COUNT(*) FROM user_role WHERE role_id = $1",
            &[role_id],
        )
        .await
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_retargeted_role_mapper_revokes_what_it_owns_for_every_user() {
        let world = world().await;
        let pool = &world.schema.pool;
        let admin = insert_role(pool, world.realm_id, "admin").await;
        let editor = insert_role(pool, world.realm_id, "editor").await;
        let on_role = stored_mapper(&world, "on-role", hardcoded_role(admin)).await;
        let bob = insert_user(pool, world.realm_id, "bob").await;
        let carol = insert_user(pool, world.realm_id, "carol").await;
        grant_to(&world, world.user_id, on_role.id, MapperTarget::Role(admin)).await;
        grant_to(&world, bob, on_role.id, MapperTarget::Role(admin)).await;
        run(
            pool,
            "INSERT INTO user_role (user_id, role_id, created_at, updated_at) VALUES ($1, $2, NOW(), NOW())",
            &[carol, admin],
        )
        .await;

        world
            .repository
            .update(&on_role, Some(vec![MapperTarget::Role(admin)]))
            .await
            .expect("update keeping the target");
        assert_eq!(role_holders(&world, admin).await, 3);

        let retargeted = IdentityProviderMapper {
            config: hardcoded_role(editor),
            ..on_role
        };
        world
            .repository
            .update(&retargeted, Some(vec![MapperTarget::Role(editor)]))
            .await
            .expect("retarget");

        assert_eq!(role_holders(&world, admin).await, 1);
        assert_eq!(
            count(
                pool,
                "SELECT COUNT(*) FROM user_role WHERE user_id = $1 AND role_id = $2",
                &[carol, admin],
            )
            .await,
            1
        );
        assert_eq!(
            count(
                pool,
                "SELECT COUNT(*) FROM identity_provider_mapper_grants WHERE mapper_id = $1",
                &[on_role.id],
            )
            .await,
            0
        );
        let stored = world
            .repository
            .get(IdentityProviderId::from(world.provider_id), on_role.id)
            .await
            .expect("get")
            .expect("stored");
        assert_eq!(stored.config, hardcoded_role(editor));
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_retarget_revokes_owned_groups_and_attributes_and_leaves_other_mappers_alone() {
        let world = world().await;
        let pool = &world.schema.pool;
        let (organization_id, group_id) = insert_group(pool, world.realm_id).await;
        let group = MapperTarget::Group {
            organization_id,
            group_id,
        };
        let shared = insert_role(pool, world.realm_id, "shared").await;
        let on_group =
            stored_mapper(&world, "on-group", group_config(organization_id, group_id)).await;
        let on_team = stored_mapper(&world, "on-team", attribute_config("team")).await;
        let on_shared = stored_mapper(&world, "on-shared", hardcoded_role(shared)).await;
        grant_to(&world, world.user_id, on_group.id, group.clone()).await;
        grant_to(
            &world,
            world.user_id,
            on_shared.id,
            MapperTarget::Role(shared),
        )
        .await;
        world
            .repository
            .apply_plan(
                world.user_id,
                RealmId::from(world.realm_id),
                &plan(vec![MappingEffect::Set {
                    mapper_id: on_team.id,
                    target: MapperTarget::Attribute("team".to_string()),
                    value: "core".to_string(),
                }]),
            )
            .await
            .expect("set");

        world
            .repository
            .update(
                &IdentityProviderMapper {
                    config: attribute_config("office"),
                    ..on_team
                },
                Some(vec![
                    MapperTarget::Attribute("office".to_string()),
                    group.clone(),
                    MapperTarget::Role(shared),
                ]),
            )
            .await
            .expect("retarget the attribute");
        world
            .repository
            .update(
                &IdentityProviderMapper {
                    config: hardcoded_role(shared),
                    ..on_group
                },
                Some(vec![
                    MapperTarget::Role(shared),
                    MapperTarget::Attribute("office".to_string()),
                ]),
            )
            .await
            .expect("retarget the group");

        assert_eq!(
            count(
                pool,
                "SELECT COUNT(*) FROM user_attributes WHERE user_id = $1 AND key = 'team'",
                &[world.user_id],
            )
            .await,
            0
        );
        assert_eq!(
            count(
                pool,
                "SELECT COUNT(*) FROM organization_group_members WHERE user_id = $1 AND group_id = $2",
                &[world.user_id, group_id],
            )
            .await,
            0
        );
        assert_eq!(
            count(
                pool,
                "SELECT COUNT(*) FROM organization_members WHERE user_id = $1 AND organization_id = $2",
                &[world.user_id, organization_id],
            )
            .await,
            1
        );
        assert!(holds_role(&world, shared).await);
        assert_eq!(grants_of(&world).await, 1);
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn retargeting_the_last_mapper_on_a_role_revokes_the_grant_a_sibling_owns() {
        let world = world().await;
        let pool = &world.schema.pool;
        let shared = insert_role(pool, world.realm_id, "shared").await;
        let editor = insert_role(pool, world.realm_id, "editor").await;
        let viewer = insert_role(pool, world.realm_id, "viewer").await;
        let first = stored_mapper(&world, "first", hardcoded_role(shared)).await;
        let second = stored_mapper(&world, "second", hardcoded_role(shared)).await;
        apply(
            &world,
            vec![
                grant(first.id, MapperTarget::Role(shared)),
                grant(second.id, MapperTarget::Role(shared)),
            ],
        )
        .await
        .expect("both mappers grant the role");
        assert_eq!(grants_of(&world).await, 1);

        world
            .repository
            .update(
                &IdentityProviderMapper {
                    config: hardcoded_role(editor),
                    ..first
                },
                Some(vec![MapperTarget::Role(editor), MapperTarget::Role(shared)]),
            )
            .await
            .expect("retarget the owner");
        assert!(holds_role(&world, shared).await);

        world
            .repository
            .update(
                &IdentityProviderMapper {
                    config: hardcoded_role(viewer),
                    ..second
                },
                Some(vec![MapperTarget::Role(viewer), MapperTarget::Role(editor)]),
            )
            .await
            .expect("retarget the last mapper on the role");

        assert!(!holds_role(&world, shared).await);
        assert_eq!(grants_of(&world).await, 0);
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_force_update_leaves_the_grants_of_an_import_mapper() {
        let world = world().await;
        let pool = &world.schema.pool;
        let imported = insert_role(pool, world.realm_id, "imported").await;
        let admin = insert_role(pool, world.realm_id, "admin").await;
        let editor = insert_role(pool, world.realm_id, "editor").await;
        let on_import = world
            .repository
            .create(&IdentityProviderMapper {
                sync_mode: IdpMapperSyncMode::Import,
                ..mapper(&world, "on-import", hardcoded_role(imported))
            })
            .await
            .expect("create the import mapper");
        let on_force = stored_mapper(&world, "on-force", hardcoded_role(admin)).await;
        grant_to(
            &world,
            world.user_id,
            on_import.id,
            MapperTarget::Role(imported),
        )
        .await;

        world
            .repository
            .update(
                &IdentityProviderMapper {
                    config: hardcoded_role(editor),
                    ..on_force
                },
                Some(vec![MapperTarget::Role(editor)]),
            )
            .await
            .expect("retarget the force mapper");

        assert!(holds_role(&world, imported).await);
        assert_eq!(grants_of(&world).await, 1);
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_retarget_of_a_mapper_on_another_provider_changes_and_revokes_nothing() {
        let world = world().await;
        let pool = &world.schema.pool;
        let admin = insert_role(pool, world.realm_id, "admin").await;
        let editor = insert_role(pool, world.realm_id, "editor").await;
        let on_role = stored_mapper(&world, "on-role", hardcoded_role(admin)).await;
        grant_to(&world, world.user_id, on_role.id, MapperTarget::Role(admin)).await;
        let other_provider = insert_provider(pool, world.realm_id, "other").await;

        let result = world
            .repository
            .update(
                &IdentityProviderMapper {
                    identity_provider_id: IdentityProviderId::from(other_provider),
                    config: hardcoded_role(editor),
                    ..on_role
                },
                Some(vec![MapperTarget::Role(editor)]),
            )
            .await;

        assert!(matches!(result, Err(CoreError::NotFound)), "{result:?}");
        assert!(holds_role(&world, admin).await);
        assert_eq!(grants_of(&world).await, 1);
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_mapper_with_an_unreadable_configuration_is_skipped_by_the_listing() {
        let world = world().await;
        let role_id = insert_role(&world.schema.pool, world.realm_id, "admin").await;
        let good = stored_mapper(&world, "good", hardcoded_role(role_id)).await;
        let bad = stored_mapper(&world, "bad", hardcoded_role(role_id)).await;
        sqlx::query(
            "UPDATE identity_provider_mappers SET config = '{\"nope\": 1}'::jsonb WHERE id = $1",
        )
        .bind(bad.id)
        .execute(&world.schema.pool)
        .await
        .expect("corrupt the config");

        let listed = world
            .repository
            .list_by_provider(IdentityProviderId::from(world.provider_id))
            .await
            .expect("the listing survives a bad row");

        assert_eq!(
            listed.iter().map(|m| m.id).collect::<Vec<_>>(),
            vec![good.id]
        );
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_failure_on_the_second_effect_stores_nothing_of_the_first() {
        let world = world().await;
        let role_id = insert_role(&world.schema.pool, world.realm_id, "admin").await;
        let first = stored_mapper(&world, "first", hardcoded_role(role_id)).await;
        let second = stored_mapper(&world, "second", attribute_config("department")).await;
        run(
            &world.schema.pool,
            "ALTER TABLE user_attributes ADD CONSTRAINT test_rejects_this_value CHECK (value <> 'rejected')",
            &[],
        )
        .await;

        let result = apply(
            &world,
            vec![
                grant(first.id, MapperTarget::Role(role_id)),
                MappingEffect::Set {
                    mapper_id: second.id,
                    target: MapperTarget::Attribute("department".to_string()),
                    value: "rejected".to_string(),
                },
            ],
        )
        .await;

        assert!(
            matches!(result, Err(CoreError::InternalServerError)),
            "{result:?}"
        );
        assert!(!holds_role(&world, role_id).await);
        assert_eq!(grants_of(&world).await, 0);
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_grant_is_recorded_only_when_the_mapper_created_the_role_assignment() {
        let world = world().await;
        let held = insert_role(&world.schema.pool, world.realm_id, "held").await;
        let fresh = insert_role(&world.schema.pool, world.realm_id, "fresh").await;
        run(
            &world.schema.pool,
            "INSERT INTO user_role (user_id, role_id) VALUES ($1, $2)",
            &[world.user_id, held],
        )
        .await;
        let on_held = stored_mapper(&world, "on-held", hardcoded_role(held)).await;
        let on_fresh = stored_mapper(&world, "on-fresh", hardcoded_role(fresh)).await;

        let applied = apply(
            &world,
            vec![
                grant(on_held.id, MapperTarget::Role(held)),
                grant(on_fresh.id, MapperTarget::Role(fresh)),
            ],
        )
        .await
        .expect("apply");

        assert_eq!(
            outcomes(&applied),
            vec![EffectOutcome::AlreadyPresent, EffectOutcome::Applied]
        );
        let owned = world
            .repository
            .list_owned(IdentityProviderId::from(world.provider_id), world.user_id)
            .await
            .expect("owned");
        assert_eq!(
            owned,
            vec![MapperGrant {
                mapper_id: on_fresh.id,
                target: MapperTarget::Role(fresh),
            }]
        );

        let again = apply(&world, vec![grant(on_fresh.id, MapperTarget::Role(fresh))])
            .await
            .expect("apply again");
        assert_eq!(outcomes(&again), vec![EffectOutcome::AlreadyPresent]);
        assert_eq!(grants_of(&world).await, 1);
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_revoke_removes_only_what_the_mapper_owns() {
        let world = world().await;
        let held = insert_role(&world.schema.pool, world.realm_id, "held").await;
        let fresh = insert_role(&world.schema.pool, world.realm_id, "fresh").await;
        run(
            &world.schema.pool,
            "INSERT INTO user_role (user_id, role_id) VALUES ($1, $2)",
            &[world.user_id, held],
        )
        .await;
        let on_held = stored_mapper(&world, "on-held", hardcoded_role(held)).await;
        let on_fresh = stored_mapper(&world, "on-fresh", hardcoded_role(fresh)).await;
        apply(
            &world,
            vec![
                grant(on_held.id, MapperTarget::Role(held)),
                grant(on_fresh.id, MapperTarget::Role(fresh)),
            ],
        )
        .await
        .expect("apply");

        let revoked = apply(
            &world,
            vec![
                revoke_effect(on_held.id, MapperTarget::Role(held)),
                revoke_effect(on_fresh.id, MapperTarget::Role(fresh)),
            ],
        )
        .await
        .expect("revoke");

        assert_eq!(
            outcomes(&revoked),
            vec![EffectOutcome::AlreadyPresent, EffectOutcome::Applied]
        );
        assert!(holds_role(&world, held).await);
        assert!(!holds_role(&world, fresh).await);
        assert_eq!(grants_of(&world).await, 0);
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_revoke_whose_row_is_already_gone_drops_the_stale_grant() {
        let world = world().await;
        let role_id = insert_role(&world.schema.pool, world.realm_id, "admin").await;
        let on_role = stored_mapper(&world, "on-role", hardcoded_role(role_id)).await;
        apply(&world, vec![grant(on_role.id, MapperTarget::Role(role_id))])
            .await
            .expect("apply");
        run(
            &world.schema.pool,
            "DELETE FROM user_role WHERE user_id = $1 AND role_id = $2",
            &[world.user_id, role_id],
        )
        .await;

        let revoked = apply(
            &world,
            vec![revoke_effect(on_role.id, MapperTarget::Role(role_id))],
        )
        .await
        .expect("revoke");

        assert_eq!(outcomes(&revoked), vec![EffectOutcome::AlreadyPresent]);
        assert_eq!(grants_of(&world).await, 0);
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_revoke_keeps_a_manual_assignment_that_replaced_the_mapper_one() {
        let world = world().await;
        let role_id = insert_role(&world.schema.pool, world.realm_id, "admin").await;
        let on_role = stored_mapper(&world, "on-role", hardcoded_role(role_id)).await;
        apply(&world, vec![grant(on_role.id, MapperTarget::Role(role_id))])
            .await
            .expect("apply");
        run(
            &world.schema.pool,
            "DELETE FROM user_role WHERE user_id = $1 AND role_id = $2",
            &[world.user_id, role_id],
        )
        .await;
        run(
            &world.schema.pool,
            "INSERT INTO user_role (user_id, role_id) VALUES ($1, $2)",
            &[world.user_id, role_id],
        )
        .await;

        let revoked = apply(
            &world,
            vec![revoke_effect(on_role.id, MapperTarget::Role(role_id))],
        )
        .await
        .expect("revoke");

        assert_eq!(outcomes(&revoked), vec![EffectOutcome::AlreadyPresent]);
        assert!(holds_role(&world, role_id).await);
        assert_eq!(grants_of(&world).await, 0);
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_plan_for_a_user_of_another_realm_writes_nothing() {
        let world = world().await;
        let other_realm = Uuid::now_v7();
        run(
            &world.schema.pool,
            "INSERT INTO realms (id, name, created_at, updated_at) VALUES ($1, $1::text, NOW(), NOW())",
            &[other_realm],
        )
        .await;
        let outsider = insert_user(&world.schema.pool, other_realm, "mallory").await;
        let role_id = insert_role(&world.schema.pool, world.realm_id, "admin").await;
        let on_role = stored_mapper(&world, "on-role", hardcoded_role(role_id)).await;

        let refused = world
            .repository
            .apply_plan(
                outsider,
                RealmId::from(world.realm_id),
                &plan(vec![grant(on_role.id, MapperTarget::Role(role_id))]),
            )
            .await;

        assert!(matches!(refused, Err(CoreError::Forbidden(_))));
        assert_eq!(
            count(
                &world.schema.pool,
                "SELECT COUNT(*) FROM user_role WHERE user_id = $1",
                &[outsider],
            )
            .await,
            0
        );
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_property_too_long_for_its_column_is_skipped_without_failing_the_plan() {
        let world = world().await;
        let role_id = insert_role(&world.schema.pool, world.realm_id, "admin").await;
        let on_role = stored_mapper(&world, "on-role", hardcoded_role(role_id)).await;
        let on_name = stored_mapper(
            &world,
            "on-name",
            IdpMapperConfig::from_wire(
                "claim-to-property",
                &json!({"claim": "given_name", "property": "firstname"}),
            )
            .expect("property mapper"),
        )
        .await;

        let applied = apply(
            &world,
            vec![
                grant(on_role.id, MapperTarget::Role(role_id)),
                MappingEffect::Set {
                    mapper_id: on_name.id,
                    target: MapperTarget::Property(UserProperty::FirstName),
                    value: "x".repeat(256),
                },
            ],
        )
        .await
        .expect("apply");

        assert_eq!(
            outcomes(&applied),
            vec![
                EffectOutcome::Applied,
                EffectOutcome::Skipped(MapperSkip::ClaimShape),
            ]
        );
        assert!(holds_role(&world, role_id).await);
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_value_with_a_nul_character_is_skipped_without_failing_the_plan() {
        let world = world().await;
        let role_id = insert_role(&world.schema.pool, world.realm_id, "admin").await;
        let on_role = stored_mapper(&world, "on-role", hardcoded_role(role_id)).await;
        let on_name = stored_mapper(
            &world,
            "on-name",
            IdpMapperConfig::from_wire(
                "claim-to-property",
                &json!({"claim": "given_name", "property": "firstname"}),
            )
            .expect("property mapper"),
        )
        .await;
        let on_department =
            stored_mapper(&world, "department", attribute_config("department")).await;

        let applied = apply(
            &world,
            vec![
                grant(on_role.id, MapperTarget::Role(role_id)),
                MappingEffect::Set {
                    mapper_id: on_name.id,
                    target: MapperTarget::Property(UserProperty::FirstName),
                    value: "Ali\0ce".to_string(),
                },
                MappingEffect::Set {
                    mapper_id: on_department.id,
                    target: MapperTarget::Attribute("department".to_string()),
                    value: "fin\0ance".to_string(),
                },
            ],
        )
        .await
        .expect("apply");

        assert_eq!(
            outcomes(&applied),
            vec![
                EffectOutcome::Applied,
                EffectOutcome::Skipped(MapperSkip::ClaimShape),
                EffectOutcome::Skipped(MapperSkip::ClaimShape),
            ]
        );
        assert!(holds_role(&world, role_id).await);
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_group_grant_adds_the_organization_membership_and_a_revoke_keeps_it() {
        let world = world().await;
        let (organization_id, group_id) = insert_group(&world.schema.pool, world.realm_id).await;
        let on_group =
            stored_mapper(&world, "on-group", group_config(organization_id, group_id)).await;
        let target = MapperTarget::Group {
            organization_id,
            group_id,
        };

        let granted = apply(&world, vec![grant(on_group.id, target.clone())])
            .await
            .expect("grant");
        assert_eq!(outcomes(&granted), vec![EffectOutcome::Applied]);
        let in_group =
            "SELECT COUNT(*) FROM organization_group_members WHERE user_id = $1 AND group_id = $2";
        let in_organization =
            "SELECT COUNT(*) FROM organization_members WHERE user_id = $1 AND organization_id = $2";
        assert_eq!(
            count(&world.schema.pool, in_group, &[world.user_id, group_id]).await,
            1
        );
        assert_eq!(
            count(
                &world.schema.pool,
                in_organization,
                &[world.user_id, organization_id]
            )
            .await,
            1
        );
        let owned = world
            .repository
            .list_owned(IdentityProviderId::from(world.provider_id), world.user_id)
            .await
            .expect("owned");
        assert_eq!(owned.len(), 1);
        assert_eq!(owned[0].target, target);

        let revoked = apply(&world, vec![revoke_effect(on_group.id, target)])
            .await
            .expect("revoke");
        assert_eq!(outcomes(&revoked), vec![EffectOutcome::Applied]);
        assert_eq!(
            count(&world.schema.pool, in_group, &[world.user_id, group_id]).await,
            0
        );
        assert_eq!(
            count(
                &world.schema.pool,
                in_organization,
                &[world.user_id, organization_id]
            )
            .await,
            1
        );
        assert_eq!(grants_of(&world).await, 0);
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn joining_only_the_organization_of_a_held_group_counts_as_applied() {
        let world = world().await;
        let (organization_id, group_id) = insert_group(&world.schema.pool, world.realm_id).await;
        run(
            &world.schema.pool,
            "INSERT INTO organization_group_members (id, group_id, user_id) VALUES ($1, $2, $3)",
            &[Uuid::now_v7(), group_id, world.user_id],
        )
        .await;
        let on_group =
            stored_mapper(&world, "on-group", group_config(organization_id, group_id)).await;
        let target = MapperTarget::Group {
            organization_id,
            group_id,
        };

        let joined = apply(&world, vec![grant(on_group.id, target.clone())])
            .await
            .expect("grant");
        assert_eq!(outcomes(&joined), vec![EffectOutcome::Applied]);
        assert_eq!(grants_of(&world).await, 0);

        let again = apply(&world, vec![grant(on_group.id, target)])
            .await
            .expect("grant again");
        assert_eq!(outcomes(&again), vec![EffectOutcome::AlreadyPresent]);
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_prior_organization_membership_is_not_duplicated_and_a_group_in_another_organization_is_skipped()
     {
        let world = world().await;
        let (organization_id, group_id) = insert_group(&world.schema.pool, world.realm_id).await;
        run(
            &world.schema.pool,
            "INSERT INTO organization_members (id, organization_id, user_id) VALUES ($1, $2, $3)",
            &[Uuid::now_v7(), organization_id, world.user_id],
        )
        .await;
        let on_group =
            stored_mapper(&world, "on-group", group_config(organization_id, group_id)).await;
        let elsewhere = MapperTarget::Group {
            organization_id: Uuid::now_v7(),
            group_id,
        };

        let applied = apply(
            &world,
            vec![
                grant(
                    on_group.id,
                    MapperTarget::Group {
                        organization_id,
                        group_id,
                    },
                ),
                grant(on_group.id, elsewhere),
            ],
        )
        .await
        .expect("apply");

        assert_eq!(
            outcomes(&applied),
            vec![
                EffectOutcome::Applied,
                EffectOutcome::Skipped(MapperSkip::TargetDeleted)
            ]
        );
        assert_eq!(
            count(
                &world.schema.pool,
                "SELECT COUNT(*) FROM organization_members WHERE user_id = $1",
                &[world.user_id]
            )
            .await,
            1
        );
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_deleted_role_is_skipped_without_failing_the_plan() {
        let world = world().await;
        let live = insert_role(&world.schema.pool, world.realm_id, "live").await;
        let gone = Uuid::now_v7();
        let on_live = stored_mapper(&world, "on-live", hardcoded_role(live)).await;
        let on_gone = stored_mapper(&world, "on-gone", hardcoded_role(gone)).await;

        let applied = apply(
            &world,
            vec![
                grant(on_gone.id, MapperTarget::Role(gone)),
                grant(on_live.id, MapperTarget::Role(live)),
            ],
        )
        .await
        .expect("apply");

        assert_eq!(
            outcomes(&applied),
            vec![
                EffectOutcome::Skipped(MapperSkip::TargetDeleted),
                EffectOutcome::Applied
            ]
        );
        assert!(holds_role(&world, live).await);
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn an_attribute_is_owned_only_when_the_mapper_created_it() {
        let world = world().await;
        run(
            &world.schema.pool,
            "INSERT INTO user_attributes (id, user_id, realm_id, key, value) VALUES ($1, $2, $3, 'team', 'manual')",
            &[Uuid::now_v7(), world.user_id, world.realm_id],
        )
        .await;
        let on_department =
            stored_mapper(&world, "department", attribute_config("department")).await;
        let on_team = stored_mapper(&world, "team", attribute_config("team")).await;
        let set = |mapper_id: Uuid, key: &str, value: &str| MappingEffect::Set {
            mapper_id,
            target: MapperTarget::Attribute(key.to_string()),
            value: value.to_string(),
        };

        let applied = apply(
            &world,
            vec![
                set(on_department.id, "department", "finance"),
                set(on_team.id, "team", "overwritten"),
            ],
        )
        .await
        .expect("set");
        assert_eq!(
            outcomes(&applied),
            vec![EffectOutcome::Applied, EffectOutcome::Applied]
        );
        let owned = world
            .repository
            .list_owned(IdentityProviderId::from(world.provider_id), world.user_id)
            .await
            .expect("owned");
        assert_eq!(
            owned,
            vec![MapperGrant {
                mapper_id: on_department.id,
                target: MapperTarget::Attribute("department".to_string()),
            }]
        );

        let unchanged = apply(&world, vec![set(on_department.id, "department", "finance")])
            .await
            .expect("set again");
        assert_eq!(outcomes(&unchanged), vec![EffectOutcome::AlreadyPresent]);
        let changed = apply(&world, vec![set(on_department.id, "department", "legal")])
            .await
            .expect("change");
        assert_eq!(outcomes(&changed), vec![EffectOutcome::Applied]);
        assert_eq!(grants_of(&world).await, 1);

        apply(
            &world,
            vec![
                revoke_effect(
                    on_department.id,
                    MapperTarget::Attribute("department".to_string()),
                ),
                revoke_effect(on_team.id, MapperTarget::Attribute("team".to_string())),
            ],
        )
        .await
        .expect("revoke");
        let remaining: Vec<String> =
            sqlx::query_scalar("SELECT key FROM user_attributes WHERE user_id = $1 ORDER BY key")
                .bind(world.user_id)
                .fetch_all(&world.schema.pool)
                .await
                .expect("attributes");
        assert_eq!(remaining, vec!["team".to_string()]);
        assert_eq!(grants_of(&world).await, 0);
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_property_effect_updates_the_user_and_records_no_grant() {
        let world = world().await;
        let on_name = stored_mapper(
            &world,
            "first-name",
            IdpMapperConfig::from_wire(
                "claim-to-property",
                &json!({"claim": "given_name", "property": "firstname"}),
            )
            .expect("property mapper"),
        )
        .await;

        let applied = apply(
            &world,
            vec![MappingEffect::Set {
                mapper_id: on_name.id,
                target: MapperTarget::Property(UserProperty::FirstName),
                value: "Grace".to_string(),
            }],
        )
        .await
        .expect("set");

        assert_eq!(outcomes(&applied), vec![EffectOutcome::Applied]);
        let firstname: String = sqlx::query_scalar("SELECT firstname FROM users WHERE id = $1")
            .bind(world.user_id)
            .fetch_one(&world.schema.pool)
            .await
            .expect("firstname");
        assert_eq!(firstname, "Grace");
        assert_eq!(grants_of(&world).await, 0);
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_property_effect_with_the_stored_value_writes_nothing() {
        let world = world().await;
        let on_name = stored_mapper(
            &world,
            "first-name",
            IdpMapperConfig::from_wire(
                "claim-to-property",
                &json!({"claim": "given_name", "property": "firstname"}),
            )
            .expect("property mapper"),
        )
        .await;

        let applied = apply(
            &world,
            vec![MappingEffect::Set {
                mapper_id: on_name.id,
                target: MapperTarget::Property(UserProperty::FirstName),
                value: "Ada".to_string(),
            }],
        )
        .await
        .expect("set");

        assert_eq!(outcomes(&applied), vec![EffectOutcome::AlreadyPresent]);
        let untouched = count(
            &world.schema.pool,
            "SELECT COUNT(*) FROM users WHERE id = $1 AND updated_at = created_at",
            &[world.user_id],
        )
        .await;
        assert_eq!(untouched, 1);
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_property_effect_on_a_user_deleted_meanwhile_is_not_found() {
        let world = world().await;
        let txn = world.schema.db.begin().await.expect("begin");

        let outcome = set_property(
            &txn,
            Uuid::new_v4(),
            world.realm_id,
            UserProperty::FirstName,
            "Ada",
        )
        .await;

        assert!(matches!(outcome, Err(CoreError::NotFound)), "{outcome:?}");
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn deleting_a_provider_deletes_its_mappers_and_grants_and_keeps_the_roles() {
        let world = world().await;
        let role_id = insert_role(&world.schema.pool, world.realm_id, "admin").await;
        let on_role = stored_mapper(&world, "on-role", hardcoded_role(role_id)).await;
        apply(&world, vec![grant(on_role.id, MapperTarget::Role(role_id))])
            .await
            .expect("apply");
        assert_eq!(grants_of(&world).await, 1);

        run(
            &world.schema.pool,
            "DELETE FROM identity_providers WHERE id = $1",
            &[world.provider_id],
        )
        .await;

        assert_eq!(
            count(
                &world.schema.pool,
                "SELECT COUNT(*) FROM identity_provider_mappers",
                &[]
            )
            .await,
            0
        );
        assert_eq!(grants_of(&world).await, 0);
        assert!(holds_role(&world, role_id).await);
    }

    struct Collected(Vec<BundleRow>);

    impl RowSink for Collected {
        async fn accept(&mut self, row: BundleRow) -> Result<(), CoreError> {
            self.0.push(row);
            Ok(())
        }
    }

    struct Feed(std::vec::IntoIter<BundleRow>);

    impl RowSource for Feed {
        async fn next_row(&mut self) -> Result<Option<BundleRow>, CoreError> {
            Ok(self.0.next())
        }
    }

    async fn dump(pool: &PgPool, sql: &str, realm_id: Uuid) -> Vec<Value> {
        sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT to_jsonb(t) FROM ({sql}) t"
        )))
        .bind(realm_id)
        .fetch_all(pool)
        .await
        .expect("dump")
    }

    async fn make_exportable(world: &World) -> SecretCipher {
        let cipher = sealing_cipher();
        let key_id = Uuid::now_v7();
        let sealed = cipher
            .seal(
                PRIVATE_KEY_PURPOSE,
                &key_id.to_string(),
                "-----BEGIN PRIVATE KEY-----\nMIIE\n-----END PRIVATE KEY-----",
            )
            .expect("seal");
        sqlx::query(
            "INSERT INTO jwt_keys (id, realm_id, private_key, public_key, created_at) VALUES ($1, $2, $3, 'public', NOW())",
        )
        .bind(key_id)
        .bind(world.realm_id)
        .bind(sealed)
        .execute(&world.schema.pool)
        .await
        .expect("key");
        run(
            &world.schema.pool,
            "INSERT INTO realm_settings (id, realm_id, updated_at) VALUES ($1, $2, NOW())",
            &[Uuid::now_v7(), world.realm_id],
        )
        .await;
        cipher
    }

    async fn export_realm(world: &World, cipher: &SecretCipher) -> Vec<BundleRow> {
        let mut collected = Collected(Vec::new());
        PostgresRealmArchiveRepository::new(world.schema.pool.clone(), cipher.clone())
            .export_rows(RealmId::from(world.realm_id), &mut collected)
            .await
            .expect("export");
        collected.0
    }

    async fn import_realm(
        pool: &PgPool,
        realm_id: Uuid,
        rows: Vec<BundleRow>,
        cipher: &SecretCipher,
    ) {
        let realm = BundleRealm {
            id: realm_id,
            name: format!("realm-{}", realm_id.simple()),
        };
        PostgresRealmArchiveRepository::new(pool.clone(), cipher.clone())
            .import_rows(
                &BundleHeader::new(realm, 0, Utc::now()),
                ImportMode::Update,
                &mut Feed(rows.into_iter()),
            )
            .await
            .expect("import");
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn an_older_bundle_imported_over_a_mapper_role_keeps_it_revocable() {
        let world = world().await;
        let role_id = insert_role(&world.schema.pool, world.realm_id, "admin").await;
        let on_role = stored_mapper(&world, "on-role", hardcoded_role(role_id)).await;
        run(
            &world.schema.pool,
            "INSERT INTO user_role (user_id, role_id, created_at, updated_at) \
             VALUES ($1, $2, NOW() - INTERVAL '1 day', NOW() - INTERVAL '1 day')",
            &[world.user_id, role_id],
        )
        .await;
        let cipher = make_exportable(&world).await;
        let older = export_realm(&world, &cipher).await;
        run(
            &world.schema.pool,
            "DELETE FROM user_role WHERE user_id = $1 AND role_id = $2",
            &[world.user_id, role_id],
        )
        .await;
        apply(&world, vec![grant(on_role.id, MapperTarget::Role(role_id))])
            .await
            .expect("grant");

        import_realm(&world.schema.pool, world.realm_id, older, &cipher).await;
        let revoked = apply(
            &world,
            vec![revoke_effect(on_role.id, MapperTarget::Role(role_id))],
        )
        .await
        .expect("revoke");

        assert_eq!(outcomes(&revoked), vec![EffectOutcome::Applied]);
        assert!(!holds_role(&world, role_id).await);
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn an_import_restoring_a_deleted_assignment_keeps_it_revocable() {
        let world = world().await;
        let role_id = insert_role(&world.schema.pool, world.realm_id, "admin").await;
        let on_role = stored_mapper(&world, "on-role", hardcoded_role(role_id)).await;
        let target = MapperTarget::Role(role_id);
        apply(&world, vec![grant(on_role.id, target.clone())])
            .await
            .expect("first grant");
        let cipher = make_exportable(&world).await;
        let bundle = export_realm(&world, &cipher).await;
        apply(&world, vec![revoke_effect(on_role.id, target.clone())])
            .await
            .expect("revoke");
        apply(&world, vec![grant(on_role.id, target.clone())])
            .await
            .expect("second grant");
        run(
            &world.schema.pool,
            "DELETE FROM user_role WHERE user_id = $1 AND role_id = $2",
            &[world.user_id, role_id],
        )
        .await;

        import_realm(&world.schema.pool, world.realm_id, bundle, &cipher).await;
        assert!(holds_role(&world, role_id).await);
        let revoked = apply(&world, vec![revoke_effect(on_role.id, target)])
            .await
            .expect("revoke after import");

        assert_eq!(outcomes(&revoked), vec![EffectOutcome::Applied]);
        assert!(!holds_role(&world, role_id).await);
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_realm_export_and_import_keeps_the_mappers_and_their_grants() {
        let source = world().await;
        let target = migrated_schema("idp_mapper_repository_target").await;
        let role_id = insert_role(&source.schema.pool, source.realm_id, "admin").await;
        let on_role = stored_mapper(&source, "on-role", hardcoded_role(role_id)).await;
        apply(
            &source,
            vec![grant(on_role.id, MapperTarget::Role(role_id))],
        )
        .await
        .expect("apply");

        let cipher = make_exportable(&source).await;
        let rows = export_realm(&source, &cipher).await;
        import_realm(&target.pool, source.realm_id, rows, &cipher).await;

        let mappers = "SELECT id, identity_provider_id, realm_id, name, mapper_type, sync_mode, config, created_at, updated_at \
                       FROM identity_provider_mappers WHERE realm_id = $1 ORDER BY id";
        let grants = "SELECT mapper_id, user_id, target_kind, target_key, created_at \
                      FROM identity_provider_mapper_grants WHERE mapper_id IN (SELECT id FROM identity_provider_mappers WHERE realm_id = $1) ORDER BY mapper_id";
        let exported_mappers = dump(&source.schema.pool, mappers, source.realm_id).await;
        let exported_grants = dump(&source.schema.pool, grants, source.realm_id).await;
        assert_eq!(exported_mappers.len(), 1);
        assert_eq!(exported_grants.len(), 1);
        assert_eq!(
            dump(&target.pool, mappers, source.realm_id).await,
            exported_mappers
        );
        assert_eq!(
            dump(&target.pool, grants, source.realm_id).await,
            exported_grants
        );

        let revoked = PostgresIdentityProviderMapperRepository::new(target.db.clone())
            .apply_plan(
                source.user_id,
                RealmId::from(source.realm_id),
                &plan(vec![revoke_effect(on_role.id, MapperTarget::Role(role_id))]),
            )
            .await
            .expect("revoke after import");
        assert_eq!(outcomes(&revoked), vec![EffectOutcome::Applied]);
        assert_eq!(
            count(
                &target.pool,
                "SELECT COUNT(*) FROM user_role WHERE user_id = $1 AND role_id = $2",
                &[source.user_id, role_id],
            )
            .await,
            0
        );
    }
}
