use chrono::{DateTime, Utc};
use ferriskey_core::domain::abyss::identity_provider::mapper::{
    IdentityProviderMapper, IdpMapperSyncMode, MAPPER_TYPES,
};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;
use validator::Validate;

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum MapperSyncMode {
    #[default]
    Import,
    Force,
}

impl From<MapperSyncMode> for IdpMapperSyncMode {
    fn from(value: MapperSyncMode) -> Self {
        match value {
            MapperSyncMode::Import => Self::Import,
            MapperSyncMode::Force => Self::Force,
        }
    }
}

impl From<IdpMapperSyncMode> for MapperSyncMode {
    fn from(value: IdpMapperSyncMode) -> Self {
        match value {
            IdpMapperSyncMode::Import => Self::Import,
            IdpMapperSyncMode::Force => Self::Force,
        }
    }
}

#[derive(Debug, Serialize, Deserialize, Validate, ToSchema)]
pub struct IdentityProviderMapperValidator {
    pub name: String,

    #[serde(default)]
    pub sync_mode: Option<MapperSyncMode>,

    #[serde(rename = "type")]
    #[schema(example = "claim-to-role")]
    pub mapper_type: String,

    #[schema(value_type = Object)]
    pub config: serde_json::Value,
}

#[derive(Debug, Serialize, Deserialize, ToSchema, PartialEq)]
pub struct IdentityProviderMapperResponse {
    pub id: Uuid,
    pub identity_provider_id: Uuid,
    pub name: String,
    pub sync_mode: MapperSyncMode,
    #[serde(rename = "type")]
    pub mapper_type: String,
    #[schema(value_type = Object)]
    pub config: serde_json::Value,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl From<IdentityProviderMapper> for IdentityProviderMapperResponse {
    fn from(value: IdentityProviderMapper) -> Self {
        let (mapper_type, config) = value.config.to_wire();
        Self {
            id: value.id,
            identity_provider_id: value.identity_provider_id.as_uuid(),
            name: value.name,
            sync_mode: value.sync_mode.into(),
            mapper_type: mapper_type.to_string(),
            config,
            created_at: value.created_at,
            updated_at: value.updated_at,
        }
    }
}

#[derive(Debug, Serialize, Deserialize, ToSchema, PartialEq)]
pub struct IdentityProviderMappersResponse {
    pub data: Vec<IdentityProviderMapperResponse>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema, PartialEq)]
pub struct DeleteIdentityProviderMapperResponse {
    pub count: u32,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MapperFieldKind {
    ClaimPath,
    String,
    Conditions,
    RoleId,
    OrganizationId,
    GroupId,
    Property,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
pub struct MapperFieldDescriptor {
    pub name: String,
    pub kind: MapperFieldKind,
    pub required: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
pub struct MapperTypeDescriptor {
    #[serde(rename = "type")]
    pub mapper_type: String,
    pub display_name: String,
    pub fields: Vec<MapperFieldDescriptor>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
pub struct MapperTypesResponse {
    pub types: Vec<MapperTypeDescriptor>,
    pub match_kinds: Vec<String>,
    pub sync_modes: Vec<String>,
    pub properties: Vec<String>,
}

fn field(name: &str, kind: MapperFieldKind) -> MapperFieldDescriptor {
    MapperFieldDescriptor {
        name: name.to_string(),
        kind,
        required: true,
    }
}

fn describe(mapper_type: &str) -> Option<(&'static str, Vec<MapperFieldDescriptor>)> {
    match mapper_type {
        "claim-to-role" => Some((
            "Claim to role",
            vec![
                field("conditions", MapperFieldKind::Conditions),
                field("role_id", MapperFieldKind::RoleId),
            ],
        )),
        "hardcoded-role" => Some((
            "Hardcoded role",
            vec![field("role_id", MapperFieldKind::RoleId)],
        )),
        "claim-to-attribute" => Some((
            "Claim to user attribute",
            vec![
                field("claim", MapperFieldKind::ClaimPath),
                field("attribute", MapperFieldKind::String),
            ],
        )),
        "claim-to-group" => Some((
            "Claim to group",
            vec![
                field("conditions", MapperFieldKind::Conditions),
                field("organization_id", MapperFieldKind::OrganizationId),
                field("group_id", MapperFieldKind::GroupId),
            ],
        )),
        "claim-to-property" => Some((
            "Claim to user property",
            vec![
                field("claim", MapperFieldKind::ClaimPath),
                field("property", MapperFieldKind::Property),
            ],
        )),
        _ => None,
    }
}

pub fn mapper_types_catalog() -> MapperTypesResponse {
    MapperTypesResponse {
        types: MAPPER_TYPES
            .iter()
            .filter_map(|mapper_type| {
                describe(mapper_type).map(|(display_name, fields)| MapperTypeDescriptor {
                    mapper_type: (*mapper_type).to_string(),
                    display_name: display_name.to_string(),
                    fields,
                })
            })
            .collect(),
        match_kinds: ["equals", "contains", "regex"].map(str::to_string).to_vec(),
        sync_modes: ["import", "force"].map(str::to_string).to_vec(),
        properties: ["firstname", "lastname"].map(str::to_string).to_vec(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_describes_every_mapper_type() {
        let catalog = mapper_types_catalog();
        let types: Vec<&str> = catalog
            .types
            .iter()
            .map(|descriptor| descriptor.mapper_type.as_str())
            .collect();
        assert_eq!(types, MAPPER_TYPES.to_vec());
        assert!(catalog.types.iter().all(|d| !d.fields.is_empty()));
    }

    #[test]
    fn sync_mode_defaults_to_import_and_rejects_unknown() {
        let request: IdentityProviderMapperValidator = serde_json::from_value(serde_json::json!({
            "name": "n", "type": "hardcoded-role", "config": {}
        }))
        .expect("parses");
        assert_eq!(request.sync_mode, None);
        assert_eq!(MapperSyncMode::default(), MapperSyncMode::Import);
        assert!(
            serde_json::from_value::<IdentityProviderMapperValidator>(serde_json::json!({
                "name": "n", "sync_mode": "sometimes", "type": "x", "config": {}
            }))
            .is_err()
        );
    }
}
