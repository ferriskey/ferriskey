use crate::domain::{
    abyss::identity_provider::mapper::{
        CreateIdentityProviderMapperInput, DeleteIdentityProviderMapperInput,
        GetIdentityProviderMapperInput, IdentityProviderMapper, IdentityProviderMapperService,
        ListIdentityProviderMappersInput, UpdateIdentityProviderMapperInput,
    },
    authentication::value_objects::Identity,
    common::entities::app_errors::CoreError,
};

use super::ApplicationService;

impl IdentityProviderMapperService for ApplicationService {
    async fn create_mapper(
        &self,
        identity: Identity,
        input: CreateIdentityProviderMapperInput,
    ) -> Result<IdentityProviderMapper, CoreError> {
        self.identity_provider_mapper_service
            .create_mapper(identity, input)
            .await
    }

    async fn get_mapper(
        &self,
        identity: Identity,
        input: GetIdentityProviderMapperInput,
    ) -> Result<IdentityProviderMapper, CoreError> {
        self.identity_provider_mapper_service
            .get_mapper(identity, input)
            .await
    }

    async fn list_mappers(
        &self,
        identity: Identity,
        input: ListIdentityProviderMappersInput,
    ) -> Result<Vec<IdentityProviderMapper>, CoreError> {
        self.identity_provider_mapper_service
            .list_mappers(identity, input)
            .await
    }

    async fn update_mapper(
        &self,
        identity: Identity,
        input: UpdateIdentityProviderMapperInput,
    ) -> Result<IdentityProviderMapper, CoreError> {
        self.identity_provider_mapper_service
            .update_mapper(identity, input)
            .await
    }

    async fn delete_mapper(
        &self,
        identity: Identity,
        input: DeleteIdentityProviderMapperInput,
    ) -> Result<(), CoreError> {
        self.identity_provider_mapper_service
            .delete_mapper(identity, input)
            .await
    }
}
