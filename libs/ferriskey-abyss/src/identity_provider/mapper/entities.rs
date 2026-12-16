use chrono::{DateTime, Utc};
use serde_json::Value;
use uuid::Uuid;

use ferriskey_domain::realm::RealmId;

use super::config::{IdpMapperConfig, IdpMapperSyncMode, UserProperty};
use crate::identity_provider::entities::IdentityProviderId;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdentityProviderMapper {
    pub id: Uuid,
    pub identity_provider_id: IdentityProviderId,
    pub realm_id: RealmId,
    pub name: String,
    pub sync_mode: IdpMapperSyncMode,
    pub config: IdpMapperConfig,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MapperSnapshot {
    pub id: Uuid,
    pub identity_provider_id: IdentityProviderId,
    pub realm_id: RealmId,
    pub name: String,
    pub mapper_type: String,
    pub sync_mode: String,
    pub config: Value,
}

impl From<&IdentityProviderMapper> for MapperSnapshot {
    fn from(mapper: &IdentityProviderMapper) -> Self {
        let (mapper_type, config) = mapper.config.to_wire();
        Self {
            id: mapper.id,
            identity_provider_id: mapper.identity_provider_id,
            realm_id: mapper.realm_id,
            name: mapper.name.clone(),
            mapper_type: mapper_type.to_string(),
            sync_mode: mapper.sync_mode.as_str().to_string(),
            config,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum MapperTarget {
    Role(Uuid),
    Group {
        organization_id: Uuid,
        group_id: Uuid,
    },
    Attribute(String),
    Property(UserProperty),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct MapperGrant {
    pub mapper_id: Uuid,
    pub target: MapperTarget,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MappingEffect {
    Grant {
        mapper_id: Uuid,
        target: MapperTarget,
    },
    Set {
        mapper_id: Uuid,
        target: MapperTarget,
        value: String,
    },
    Revoke {
        mapper_id: Uuid,
        target: MapperTarget,
    },
}

impl MappingEffect {
    pub fn mapper_id(&self) -> Uuid {
        match self {
            Self::Grant { mapper_id, .. }
            | Self::Set { mapper_id, .. }
            | Self::Revoke { mapper_id, .. } => *mapper_id,
        }
    }

    pub fn target(&self) -> &MapperTarget {
        match self {
            Self::Grant { target, .. } | Self::Set { target, .. } | Self::Revoke { target, .. } => {
                target
            }
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MappingPlan {
    pub effects: Vec<MappingEffect>,
}

impl MappingPlan {
    pub fn is_empty(&self) -> bool {
        self.effects.is_empty()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FirstContact {
    Yes,
    No,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EffectOutcome {
    Applied,
    AlreadyPresent,
    Skipped(super::error::MapperSkip),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppliedEffect {
    pub effect: MappingEffect,
    pub outcome: EffectOutcome,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppliedPlan {
    pub effects: Vec<AppliedEffect>,
}
