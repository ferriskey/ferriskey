use std::collections::HashSet;

use chrono::{DateTime, Utc};
use uuid::Uuid;

use crate::auth::Identity;
use crate::client::{
    commands::{
        CreateClientInput, CreatePostLogoutRedirectUriInput, CreateRedirectUriInput,
        CreateRoleInput, CreateSamlAttributeMapperInput, CreateTokenExchangePolicyInput,
        CreateWebOriginInput, DeleteClientInput, DeletePostLogoutRedirectUriInput,
        DeleteRedirectUriInput, DeleteSamlAttributeMapperInput, DeleteTokenExchangePolicyInput,
        DeleteWebOriginInput, ExpiredClientSecret, GetClientInput, GetClientRolesInput,
        GetClientSamlConfigInput, GetPostLogoutRedirectUrisInput, GetRedirectUrisInput,
        GetSamlAttributeMappersInput, GetTokenExchangePoliciesInput, GetWebOriginsInput,
        RevealedClientSecret, RotateClientSecretInput, RotatedClientSecret, SecretGracePeriod,
        SecretRotation, SetClientSamlConfigInput, UpdateClientInput,
        UpdatePostLogoutRedirectUriInput, UpdateRedirectUriInput,
    },
    entities::{
        Client, ClientFilter, ClientRegistrationSource, ClientSortField,
        redirect_uri::RedirectUri,
        saml::{
            ClientSamlConfig, SamlAttributeMapper, SamlAttributeMapperDefinition,
            SamlConfigSettings,
        },
        token_exchange_policy::{TokenExchangePolicy, TokenExchangePolicyDefinition},
        web_origin::{Origin, WebOrigin, WebOriginValue},
    },
    value_objects::{CreateClientRequest, UpdateClientRequest},
    web_origin_resolution::ClientOriginSources,
};
use crate::common::app_errors::CoreError;
use crate::common::pagination::{Page, PageRequest};
use crate::realm::scope::{RealmScope, Scoped, Unscoped};
use crate::realm::{Realm, RealmId};
use crate::role::entities::Role;
use crate::user::value_objects::CreateUserRequest;

pub trait ClientService: Send + Sync {
    fn create_client(
        &self,
        identity: Identity,
        input: CreateClientInput,
    ) -> impl Future<Output = Result<Client, CoreError>> + Send;
    fn create_redirect_uri(
        &self,
        identity: Identity,
        input: CreateRedirectUriInput,
    ) -> impl Future<Output = Result<RedirectUri, CoreError>> + Send;
    fn create_post_logout_redirect_uri(
        &self,
        identity: Identity,
        input: CreatePostLogoutRedirectUriInput,
    ) -> impl Future<Output = Result<RedirectUri, CoreError>> + Send;
    fn create_web_origin(
        &self,
        identity: Identity,
        input: CreateWebOriginInput,
    ) -> impl Future<Output = Result<WebOrigin, CoreError>> + Send;
    fn create_role(
        &self,
        identity: Identity,
        input: CreateRoleInput,
    ) -> impl Future<Output = Result<Role, CoreError>> + Send;
    fn delete_client(
        &self,
        identity: Identity,
        input: DeleteClientInput,
    ) -> impl Future<Output = Result<(), CoreError>> + Send;
    fn delete_redirect_uri(
        &self,
        identity: Identity,
        input: DeleteRedirectUriInput,
    ) -> impl Future<Output = Result<(), CoreError>> + Send;
    fn delete_post_logout_redirect_uri(
        &self,
        identity: Identity,
        input: DeletePostLogoutRedirectUriInput,
    ) -> impl Future<Output = Result<(), CoreError>> + Send;
    fn delete_web_origin(
        &self,
        identity: Identity,
        input: DeleteWebOriginInput,
    ) -> impl Future<Output = Result<(), CoreError>> + Send;
    fn get_web_origins(
        &self,
        identity: Identity,
        input: GetWebOriginsInput,
    ) -> impl Future<Output = Result<Vec<WebOrigin>, CoreError>> + Send;
    fn get_client_saml_config(
        &self,
        identity: Identity,
        input: GetClientSamlConfigInput,
    ) -> impl Future<Output = Result<ClientSamlConfig, CoreError>> + Send;
    fn set_client_saml_config(
        &self,
        identity: Identity,
        input: SetClientSamlConfigInput,
    ) -> impl Future<Output = Result<ClientSamlConfig, CoreError>> + Send;
    fn create_saml_attribute_mapper(
        &self,
        identity: Identity,
        input: CreateSamlAttributeMapperInput,
    ) -> impl Future<Output = Result<SamlAttributeMapper, CoreError>> + Send;
    fn get_saml_attribute_mappers(
        &self,
        identity: Identity,
        input: GetSamlAttributeMappersInput,
    ) -> impl Future<Output = Result<Vec<SamlAttributeMapper>, CoreError>> + Send;
    fn delete_saml_attribute_mapper(
        &self,
        identity: Identity,
        input: DeleteSamlAttributeMapperInput,
    ) -> impl Future<Output = Result<(), CoreError>> + Send;
    fn get_client_roles(
        &self,
        identity: Identity,
        input: GetClientRolesInput,
    ) -> impl Future<Output = Result<Vec<Role>, CoreError>> + Send;
    fn get_client_by_id(
        &self,
        identity: Identity,
        input: GetClientInput,
    ) -> impl Future<Output = Result<Client, CoreError>> + Send;
    fn list_clients(
        &self,
        identity: Identity,
        realm_name: String,
        request: PageRequest<ClientFilter, ClientSortField>,
    ) -> impl Future<Output = Result<Page<Client>, CoreError>> + Send;

    fn reveal_client_secret(
        &self,
        identity: Identity,
        input: GetClientInput,
    ) -> impl Future<Output = Result<RevealedClientSecret, CoreError>> + Send;

    fn rotate_client_secret(
        &self,
        identity: Identity,
        input: RotateClientSecretInput,
    ) -> impl Future<Output = Result<RotatedClientSecret, CoreError>> + Send;

    fn revoke_previous_client_secret(
        &self,
        identity: Identity,
        input: GetClientInput,
    ) -> impl Future<Output = Result<(), CoreError>> + Send;

    fn expire_previous_client_secrets(
        &self,
    ) -> impl Future<Output = Result<usize, CoreError>> + Send;

    fn get_redirect_uris(
        &self,
        identity: Identity,
        input: GetRedirectUrisInput,
    ) -> impl Future<Output = Result<Vec<RedirectUri>, CoreError>> + Send;
    fn get_post_logout_redirect_uris(
        &self,
        identity: Identity,
        input: GetPostLogoutRedirectUrisInput,
    ) -> impl Future<Output = Result<Vec<RedirectUri>, CoreError>> + Send;
    fn update_client(
        &self,
        identity: Identity,
        input: UpdateClientInput,
    ) -> impl Future<Output = Result<Client, CoreError>> + Send;
    fn update_redirect_uri(
        &self,
        identity: Identity,
        input: UpdateRedirectUriInput,
    ) -> impl Future<Output = Result<RedirectUri, CoreError>> + Send;
    fn update_post_logout_redirect_uri(
        &self,
        identity: Identity,
        input: UpdatePostLogoutRedirectUriInput,
    ) -> impl Future<Output = Result<RedirectUri, CoreError>> + Send;
}

pub trait ClientPolicy: Send + Sync {
    fn can_create_client(
        &self,
        identity: &Identity,
        target_realm: &Realm,
    ) -> impl Future<Output = Result<bool, CoreError>> + Send;
    fn can_update_client(
        &self,
        identity: &Identity,
        target_realm: &Realm,
    ) -> impl Future<Output = Result<bool, CoreError>> + Send;
    fn can_delete_client(
        &self,
        identity: &Identity,
        target_realm: &Realm,
    ) -> impl Future<Output = Result<bool, CoreError>> + Send;
    fn can_view_client(
        &self,
        identity: &Identity,
        target_realm: &Realm,
    ) -> impl Future<Output = Result<bool, CoreError>> + Send;
}

#[cfg_attr(any(test, feature = "mock"), mockall::automock)]
pub trait ClientRepository: Send + Sync {
    fn create_client(
        &self,
        data: CreateClientRequest,
    ) -> impl Future<Output = Result<Client, CoreError>> + Send;

    fn create_client_with_service_account(
        &self,
        data: CreateClientRequest,
        service_account: CreateUserRequest,
    ) -> impl Future<Output = Result<Client, CoreError>> + Send;

    fn get_by_client_id(
        &self,
        client_id: String,
        realm_id: RealmId,
    ) -> impl Future<Output = Result<Unscoped<Client>, CoreError>> + Send;

    fn get_by_id(
        &self,
        realm_id: RealmId,
        id: Uuid,
    ) -> impl Future<Output = Result<Unscoped<Client>, CoreError>> + Send;

    fn get_by_realm_id(
        &self,
        realm_id: RealmId,
    ) -> impl Future<Output = Result<Vec<Client>, CoreError>> + Send;

    fn list(
        &self,
        scope: &RealmScope,
        request: &PageRequest<ClientFilter, ClientSortField>,
    ) -> impl Future<Output = Result<Page<Client>, CoreError>> + Send;

    fn update_client(
        &self,
        client: &Scoped<Client>,
        data: UpdateClientRequest,
    ) -> impl Future<Output = Result<Client, CoreError>> + Send;

    fn delete_by_id(
        &self,
        client: &Scoped<Client>,
    ) -> impl Future<Output = Result<(), CoreError>> + Send;

    fn count_by_source(
        &self,
        realm_id: RealmId,
        source: ClientRegistrationSource,
    ) -> impl Future<Output = Result<u64, CoreError>> + Send;

    /// Replaces the secret of `client` with `new_secret`. The secret it had
    /// becomes the previous one for the resolved grace period (clamped to
    /// `min(now + grace, new_secret_expires_at, old_secret_expires_at)`, unless
    /// it was already expired), or is dropped when grace is `None`. The realm
    /// secret policy and client row are locked in order (`realm_settings`
    /// `FOR SHARE` then `clients` `FOR UPDATE`) so concurrent policy updates
    /// and rotations are serialized and authoritative.
    fn rotate_secret(
        &self,
        client: &Scoped<Client>,
        new_secret: String,
        grace_period: SecretGracePeriod,
    ) -> impl Future<Output = Result<SecretRotation, CoreError>> + Send;

    /// Drops the previous secret of `client` while its grace period still
    /// runs. Returns whether there was one; an ended one is left to
    /// [`Self::expire_previous_secrets`] so its expiry is reported. The
    /// deadline is checked when the row is written, not when the call
    /// starts: a revoke that waited on the row lock past the deadline finds
    /// nothing to revoke.
    fn revoke_previous_secret(
        &self,
        client: &Scoped<Client>,
    ) -> impl Future<Output = Result<bool, CoreError>> + Send;

    /// Drops every previous secret whose grace period ended at or before `now`
    /// and returns what was dropped, so a given expiry is reported once.
    fn expire_previous_secrets(
        &self,
        now: DateTime<Utc>,
    ) -> impl Future<Output = Result<Vec<ExpiredClientSecret>, CoreError>> + Send;

    /// Marks every confidential client whose current secret expired at or before
    /// `now` and has not yet emitted an expiry event, returning each newly
    /// recorded expiry so it is reported once.
    fn expire_current_secrets(
        &self,
        now: DateTime<Utc>,
    ) -> impl Future<Output = Result<Vec<ExpiredClientSecret>, CoreError>> + Send;

    /// Atomically marks a single client's expired current secret as reported
    /// when `secret_expires_at <= now` and no expiry event has been recorded
    /// yet. Returns `Some` only on the first call for that secret.
    fn mark_current_secret_expired(
        &self,
        realm_id: RealmId,
        client_id: Uuid,
        now: DateTime<Utc>,
    ) -> impl Future<Output = Result<Option<ExpiredClientSecret>, CoreError>> + Send;

    /// Rolls back `secret_expired_event_at` when emitting the corresponding
    /// `client_secret_expired` audit event fails so a subsequent authentication
    /// attempt or sweep can retry emitting the event instead of losing it
    /// permanently.
    fn unmark_current_secret_expired(
        &self,
        realm_id: RealmId,
        client_id: Uuid,
        marked_at: DateTime<Utc>,
    ) -> impl Future<Output = Result<(), CoreError>> + Send;
}

#[cfg_attr(any(test, feature = "mock"), mockall::automock)]
pub trait RedirectUriRepository: Send + Sync {
    fn create_redirect_uri(
        &self,
        client_id: Uuid,
        value: String,
        enabled: bool,
    ) -> impl Future<Output = Result<RedirectUri, CoreError>> + Send;

    fn get_by_client_id(
        &self,
        client_id: Uuid,
    ) -> impl Future<Output = Result<Vec<RedirectUri>, CoreError>> + Send;

    fn get_enabled_by_client_id(
        &self,
        client_id: Uuid,
    ) -> impl Future<Output = Result<Vec<RedirectUri>, CoreError>> + Send;

    fn update_enabled(
        &self,
        client_id: Uuid,
        id: Uuid,
        enabled: bool,
    ) -> impl Future<Output = Result<RedirectUri, CoreError>> + Send;

    fn delete(
        &self,
        client_id: Uuid,
        id: Uuid,
    ) -> impl Future<Output = Result<(), CoreError>> + Send;
}

#[cfg_attr(any(test, feature = "mock"), mockall::automock)]
pub trait WebOriginRepository: Send + Sync {
    fn create(
        &self,
        client_id: Uuid,
        value: WebOriginValue,
    ) -> impl Future<Output = Result<WebOrigin, CoreError>> + Send;

    fn get_by_client_id(
        &self,
        client_id: Uuid,
    ) -> impl Future<Output = Result<Vec<WebOrigin>, CoreError>> + Send;

    fn delete(
        &self,
        client_id: Uuid,
        id: Uuid,
    ) -> impl Future<Output = Result<(), CoreError>> + Send;

    fn get_origin_sources_by_realm_name(
        &self,
        realm_name: String,
    ) -> impl Future<Output = Result<Vec<ClientOriginSources>, CoreError>> + Send;
}

#[cfg_attr(any(test, feature = "mock"), mockall::automock)]
pub trait ClientSamlRepository: Send + Sync {
    fn get_config_by_client_id(
        &self,
        client_id: Uuid,
    ) -> impl Future<Output = Result<Option<Unscoped<ClientSamlConfig>>, CoreError>> + Send;

    fn upsert_config(
        &self,
        realm_id: RealmId,
        client_id: Uuid,
        settings: SamlConfigSettings,
    ) -> impl Future<Output = Result<ClientSamlConfig, CoreError>> + Send;

    fn create_attribute_mapper(
        &self,
        client_id: Uuid,
        definition: SamlAttributeMapperDefinition,
    ) -> impl Future<Output = Result<SamlAttributeMapper, CoreError>> + Send;

    fn get_attribute_mappers_by_client_id(
        &self,
        client_id: Uuid,
    ) -> impl Future<Output = Result<Vec<SamlAttributeMapper>, CoreError>> + Send;

    fn delete_attribute_mapper(
        &self,
        client_id: Uuid,
        mapper_id: Uuid,
    ) -> impl Future<Output = Result<(), CoreError>> + Send;
}

pub trait WebOriginResolver: Send + Sync {
    fn resolve_realm_origins(
        &self,
        realm_name: String,
    ) -> impl Future<Output = Result<HashSet<Origin>, CoreError>> + Send;
}

pub trait TokenExchangePolicyService: Send + Sync {
    fn create_token_exchange_policy(
        &self,
        identity: Identity,
        input: CreateTokenExchangePolicyInput,
    ) -> impl Future<Output = Result<TokenExchangePolicy, CoreError>> + Send;

    fn get_token_exchange_policies(
        &self,
        identity: Identity,
        input: GetTokenExchangePoliciesInput,
    ) -> impl Future<Output = Result<Vec<TokenExchangePolicy>, CoreError>> + Send;

    fn delete_token_exchange_policy(
        &self,
        identity: Identity,
        input: DeleteTokenExchangePolicyInput,
    ) -> impl Future<Output = Result<(), CoreError>> + Send;
}

#[cfg_attr(any(test, feature = "mock"), mockall::automock)]
pub trait TokenExchangePolicyRepository: Send + Sync {
    fn create(
        &self,
        realm_id: RealmId,
        client_id: Uuid,
        definition: TokenExchangePolicyDefinition,
    ) -> impl Future<Output = Result<TokenExchangePolicy, CoreError>> + Send;

    fn list_by_client(
        &self,
        client_id: Uuid,
    ) -> impl Future<Output = Result<Vec<TokenExchangePolicy>, CoreError>> + Send;

    fn find_for_target(
        &self,
        client_id: Uuid,
        target_audience: String,
    ) -> impl Future<Output = Result<Option<Unscoped<TokenExchangePolicy>>, CoreError>> + Send;

    fn delete(
        &self,
        client_id: Uuid,
        id: Uuid,
    ) -> impl Future<Output = Result<(), CoreError>> + Send;
}
