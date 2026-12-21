use uuid::Uuid;

use super::config::{IdpMapperConfig, IdpMapperSyncMode};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateIdentityProviderMapperInput {
    pub realm_name: String,
    pub alias: String,
    pub name: String,
    pub sync_mode: IdpMapperSyncMode,
    pub config: IdpMapperConfig,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GetIdentityProviderMapperInput {
    pub realm_name: String,
    pub alias: String,
    pub mapper_id: Uuid,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListIdentityProviderMappersInput {
    pub realm_name: String,
    pub alias: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateIdentityProviderMapperInput {
    pub realm_name: String,
    pub alias: String,
    pub mapper_id: Uuid,
    pub name: String,
    pub sync_mode: IdpMapperSyncMode,
    pub config: IdpMapperConfig,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeleteIdentityProviderMapperInput {
    pub realm_name: String,
    pub alias: String,
    pub mapper_id: Uuid,
}
