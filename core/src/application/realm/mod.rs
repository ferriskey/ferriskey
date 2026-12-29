use std::fmt::Display;

use ferriskey_security::jwt::signing_keys::SigningKey;
use futures::Stream;
use uuid::Uuid;

use crate::{
    ApplicationService,
    domain::{
        authentication::value_objects::Identity,
        common::{
            entities::app_errors::CoreError,
            pagination::{Page, PageRequest},
        },
        portal_theme::ports::{GetThemeInput, PortalThemeService},
        realm::{
            entities::{
                AuthorizationServerSettings, Realm, RealmFilter, RealmId, RealmLoginSetting,
                RealmSetting, RealmSortField, ResourceOwner,
            },
            ports::{
                CreateRealmInput, CreateRealmWithUserInput, DeleteRealmInput, GetRealmInput,
                GetRealmSettingInput, ListResourceOwnersInput, RealmService,
                ReplaceResourceOwnersInput, ResourceOwnerService, SigningKeyService,
                UpdateRealmInput, UpdateRealmSettingInput,
            },
        },
        realm_transfer::{
            bundle::BundlePassphrase,
            ports::RealmTransferService,
            value_objects::{ImportReport, RealmBundleStream},
        },
    },
};

impl RealmService for ApplicationService {
    async fn create_realm(
        &self,
        identity: Identity,
        input: CreateRealmInput,
    ) -> Result<Realm, CoreError> {
        self.realm_service.create_realm(identity, input).await
    }

    async fn create_realm_with_user(
        &self,
        identity: Identity,
        input: CreateRealmWithUserInput,
    ) -> Result<Realm, CoreError> {
        self.realm_service
            .create_realm_with_user(identity, input)
            .await
    }

    async fn delete_realm(
        &self,
        identity: Identity,
        input: DeleteRealmInput,
    ) -> Result<(), CoreError> {
        let realm_id = self
            .realm_service
            .get_realm_by_name(
                identity.clone(),
                GetRealmInput {
                    realm_name: input.realm_name.clone(),
                },
            )
            .await
            .ok()
            .map(|realm| realm.id);

        self.realm_service.delete_realm(identity, input).await?;

        if let Some(realm_id) = realm_id {
            self.security_event_repository
                .invalidate_pii_config(realm_id.into());
        } else {
            self.security_event_repository.pii_cache().clear();
        }
        Ok(())
    }

    async fn get_login_settings(&self, realm_name: String) -> Result<RealmLoginSetting, CoreError> {
        let mut settings = self
            .realm_service
            .get_login_settings(realm_name.clone())
            .await?;
        settings.theme = self
            .portal_theme_service
            .get_public_theme(GetThemeInput { realm_name })
            .await?;
        Ok(settings)
    }

    async fn get_authorization_server_settings(
        &self,
        realm_name: String,
    ) -> Result<AuthorizationServerSettings, CoreError> {
        self.realm_service
            .get_authorization_server_settings(realm_name)
            .await
    }

    async fn get_realm_by_name(
        &self,
        identity: Identity,
        input: GetRealmInput,
    ) -> Result<Realm, CoreError> {
        self.realm_service.get_realm_by_name(identity, input).await
    }

    async fn get_realm_setting_by_name(
        &self,
        identity: Identity,
        input: GetRealmSettingInput,
    ) -> Result<RealmSetting, CoreError> {
        self.realm_service
            .get_realm_setting_by_name(identity, input)
            .await
    }

    async fn list_user_realms(
        &self,
        identity: Identity,
        request: PageRequest<RealmFilter, RealmSortField>,
    ) -> Result<Page<Realm>, CoreError> {
        self.realm_service.list_user_realms(identity, request).await
    }

    async fn update_realm(
        &self,
        identity: Identity,
        input: UpdateRealmInput,
    ) -> Result<Realm, CoreError> {
        self.realm_service.update_realm(identity, input).await
    }

    async fn update_realm_setting(
        &self,
        identity: Identity,
        input: UpdateRealmSettingInput,
    ) -> Result<Realm, CoreError> {
        let realm = self
            .realm_service
            .update_realm_setting(identity, input)
            .await?;
        self.security_event_repository
            .invalidate_pii_config(realm.id.into());
        Ok(realm)
    }

    async fn seed_default_scopes(&self, realm_id: RealmId) -> Result<(), CoreError> {
        self.realm_service.seed_default_scopes(realm_id).await
    }
}

impl ResourceOwnerService for ApplicationService {
    async fn list_resource_owners(
        &self,
        identity: Identity,
        input: ListResourceOwnersInput,
    ) -> Result<Vec<ResourceOwner>, CoreError> {
        self.resource_owner_service
            .list_resource_owners(identity, input)
            .await
    }

    async fn replace_resource_owners(
        &self,
        identity: Identity,
        input: ReplaceResourceOwnersInput,
    ) -> Result<Vec<ResourceOwner>, CoreError> {
        self.resource_owner_service
            .replace_resource_owners(identity, input)
            .await
    }
}

impl SigningKeyService for ApplicationService {
    async fn list_signing_keys(
        &self,
        identity: Identity,
        realm_name: String,
    ) -> Result<Vec<SigningKey>, CoreError> {
        self.signing_key_service
            .list_signing_keys(identity, realm_name)
            .await
    }

    async fn rotate_signing_key(
        &self,
        identity: Identity,
        realm_name: String,
    ) -> Result<SigningKey, CoreError> {
        self.signing_key_service
            .rotate_signing_key(identity, realm_name)
            .await
    }

    async fn revoke_signing_key(
        &self,
        identity: Identity,
        realm_name: String,
        kid: Uuid,
    ) -> Result<SigningKey, CoreError> {
        self.signing_key_service
            .revoke_signing_key(identity, realm_name, kid)
            .await
    }
}

impl RealmTransferService for ApplicationService {
    async fn export_realm(
        &self,
        identity: Identity,
        realm_name: String,
        passphrase: BundlePassphrase,
    ) -> Result<RealmBundleStream, CoreError> {
        self.realm_transfer_service
            .export_realm(identity, realm_name, passphrase)
            .await
    }

    async fn import_realm<S, B, E>(
        &self,
        identity: Identity,
        passphrase: BundlePassphrase,
        body: S,
    ) -> Result<ImportReport, CoreError>
    where
        S: Stream<Item = Result<B, E>> + Send + Unpin,
        B: AsRef<[u8]> + Send,
        E: Display + Send,
    {
        let report = self
            .realm_transfer_service
            .import_realm(identity, passphrase, body)
            .await?;
        self.security_event_repository.pii_cache().clear();
        Ok(report)
    }
}
