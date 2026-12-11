use std::future::Future;

use uuid::Uuid;

use ferriskey_domain::auth::Identity;
use ferriskey_domain::common::app_errors::CoreError;
use ferriskey_domain::realm::RealmId;

use super::entities::{
    AppliedPlan, IdentityProviderMapper, MapperGrant, MapperSnapshot, MapperTarget, MappingPlan,
};
use super::value_objects::{
    CreateIdentityProviderMapperInput, DeleteIdentityProviderMapperInput,
    GetIdentityProviderMapperInput, ListIdentityProviderMappersInput,
    UpdateIdentityProviderMapperInput,
};
use crate::identity_provider::entities::IdentityProviderId;

#[cfg_attr(any(test, feature = "mock"), mockall::automock)]
pub trait IdentityProviderMapperRepository: Send + Sync {
    fn create(
        &self,
        mapper: &IdentityProviderMapper,
    ) -> impl Future<Output = Result<IdentityProviderMapper, CoreError>> + Send;

    fn get(
        &self,
        provider_id: IdentityProviderId,
        mapper_id: Uuid,
    ) -> impl Future<Output = Result<Option<IdentityProviderMapper>, CoreError>> + Send;

    fn update(
        &self,
        mapper: &IdentityProviderMapper,
        revoke_all_but: Option<Vec<MapperTarget>>,
    ) -> impl Future<Output = Result<IdentityProviderMapper, CoreError>> + Send;

    fn delete(
        &self,
        provider_id: IdentityProviderId,
        mapper_id: Uuid,
    ) -> impl Future<Output = Result<MapperSnapshot, CoreError>> + Send;

    fn list_by_provider(
        &self,
        provider_id: IdentityProviderId,
    ) -> impl Future<Output = Result<Vec<IdentityProviderMapper>, CoreError>> + Send;

    fn list_owned(
        &self,
        provider_id: IdentityProviderId,
        user_id: Uuid,
    ) -> impl Future<Output = Result<Vec<MapperGrant>, CoreError>> + Send;

    fn apply_plan(
        &self,
        user_id: Uuid,
        realm_id: RealmId,
        plan: &MappingPlan,
    ) -> impl Future<Output = Result<AppliedPlan, CoreError>> + Send;
}

pub trait IdentityProviderMapperService: Send + Sync {
    fn create_mapper(
        &self,
        identity: Identity,
        input: CreateIdentityProviderMapperInput,
    ) -> impl Future<Output = Result<IdentityProviderMapper, CoreError>> + Send;

    fn get_mapper(
        &self,
        identity: Identity,
        input: GetIdentityProviderMapperInput,
    ) -> impl Future<Output = Result<IdentityProviderMapper, CoreError>> + Send;

    fn list_mappers(
        &self,
        identity: Identity,
        input: ListIdentityProviderMappersInput,
    ) -> impl Future<Output = Result<Vec<IdentityProviderMapper>, CoreError>> + Send;

    fn update_mapper(
        &self,
        identity: Identity,
        input: UpdateIdentityProviderMapperInput,
    ) -> impl Future<Output = Result<IdentityProviderMapper, CoreError>> + Send;

    fn delete_mapper(
        &self,
        identity: Identity,
        input: DeleteIdentityProviderMapperInput,
    ) -> impl Future<Output = Result<(), CoreError>> + Send;
}
