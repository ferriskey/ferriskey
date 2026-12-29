use std::sync::Arc;

use chrono::{DateTime, SubsecRound, Utc};
use tracing::instrument;
use uuid::Uuid;

use crate::domain::abyss::identity_provider::mapper::{
    CreateIdentityProviderMapperInput, DeleteIdentityProviderMapperInput,
    GetIdentityProviderMapperInput, IdentityProviderMapper, IdentityProviderMapperRepository,
    IdentityProviderMapperService, IdpMapperConfig, IdpMapperError,
    ListIdentityProviderMappersInput, MapperSnapshot, UpdateIdentityProviderMapperInput,
    targets_kept_on_update,
};
use crate::domain::abyss::identity_provider::{
    IdentityProvider, IdentityProviderPolicy, IdentityProviderRepository,
};
use crate::domain::authentication::value_objects::Identity;
use crate::domain::common::entities::app_errors::CoreError;
use crate::domain::common::generate_uuid_v7;
use crate::domain::common::policies::{ensure_can_change_client_role, ensure_policy};
use crate::domain::organization::ports::{
    GroupId, GroupRepository, GroupRoleRepository, OrganizationId, OrganizationPolicy,
    OrganizationRepository,
};
use crate::domain::realm::entities::{RealmScope, Unscoped};
use crate::domain::realm::ports::RealmRepository;
use crate::domain::role::ports::{RolePolicy, RoleRepository};
use crate::domain::seawatch::{
    EventStatus, SecurityEvent, SecurityEventRepository, SecurityEventType,
};
use crate::domain::user::ports::UserPolicy;

const MAX_NAME_LEN: usize = 255;
const MAPPER_TARGET: &str = "identity_provider_mapper";

fn mapper_event(
    identity: &Identity,
    event_type: SecurityEventType,
    mapper: MapperSnapshot,
) -> SecurityEvent {
    SecurityEvent::new(
        mapper.realm_id,
        event_type,
        EventStatus::Success,
        identity.id(),
    )
    .with_target(MAPPER_TARGET.to_string(), mapper.id, None)
    .with_details(serde_json::json!({
        "identity_provider_id": Uuid::from(mapper.identity_provider_id),
        "name": mapper.name,
        "type": mapper.mapper_type,
        "sync_mode": mapper.sync_mode,
        "config": mapper.config,
    }))
}

fn ensure_name_free(
    siblings: &[IdentityProviderMapper],
    name: &str,
    except: Option<Uuid>,
) -> Result<(), CoreError> {
    let taken = siblings
        .iter()
        .any(|mapper| mapper.name == name && Some(mapper.id) != except);
    if taken {
        return Err(IdpMapperError::DuplicateName.into());
    }
    Ok(())
}

fn stored_now() -> DateTime<Utc> {
    Utc::now().trunc_subsecs(6)
}

#[derive(Clone, Debug)]
pub struct IdentityProviderMapperServiceImpl<M, IP, P, RR, RO, O, G, GR, SE>
where
    M: IdentityProviderMapperRepository,
    IP: IdentityProviderRepository,
    P: IdentityProviderPolicy + RolePolicy + OrganizationPolicy + UserPolicy,
    RR: RealmRepository,
    RO: RoleRepository,
    O: OrganizationRepository,
    G: GroupRepository,
    GR: GroupRoleRepository,
    SE: SecurityEventRepository,
{
    mapper_repository: Arc<M>,
    identity_provider_repository: Arc<IP>,
    policy: Arc<P>,
    realm_repository: Arc<RR>,
    role_repository: Arc<RO>,
    organization_repository: Arc<O>,
    group_repository: Arc<G>,
    group_role_repository: Arc<GR>,
    security_event_repository: Arc<SE>,
}

impl<M, IP, P, RR, RO, O, G, GR, SE>
    IdentityProviderMapperServiceImpl<M, IP, P, RR, RO, O, G, GR, SE>
where
    M: IdentityProviderMapperRepository,
    IP: IdentityProviderRepository,
    P: IdentityProviderPolicy + RolePolicy + OrganizationPolicy + UserPolicy,
    RR: RealmRepository,
    RO: RoleRepository,
    O: OrganizationRepository,
    G: GroupRepository,
    GR: GroupRoleRepository,
    SE: SecurityEventRepository,
{
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        mapper_repository: Arc<M>,
        identity_provider_repository: Arc<IP>,
        policy: Arc<P>,
        realm_repository: Arc<RR>,
        role_repository: Arc<RO>,
        organization_repository: Arc<O>,
        group_repository: Arc<G>,
        group_role_repository: Arc<GR>,
        security_event_repository: Arc<SE>,
    ) -> Self {
        Self {
            mapper_repository,
            identity_provider_repository,
            policy,
            realm_repository,
            role_repository,
            organization_repository,
            group_repository,
            group_role_repository,
            security_event_repository,
        }
    }

    async fn record(
        &self,
        identity: &Identity,
        event_type: SecurityEventType,
        mapper: MapperSnapshot,
    ) -> Result<(), CoreError> {
        self.security_event_repository
            .store_event(mapper_event(identity, event_type, mapper))
            .await
    }

    async fn resolve_provider(
        &self,
        scope: &RealmScope,
        alias: &str,
    ) -> Result<IdentityProvider, CoreError> {
        self.identity_provider_repository
            .get_identity_provider_by_realm_and_alias(scope.id(), alias)
            .await?
            .map(Unscoped::new)
            .ok_or(CoreError::ProviderNotFound)?
            .in_realm(scope)
            .map(|provider| provider.into_inner())
    }

    async fn ensure_manages_accounts(
        &self,
        identity: &Identity,
        scope: &RealmScope,
    ) -> Result<(), CoreError> {
        ensure_policy(
            self.policy.can_update_user(identity, scope.realm()).await,
            "cannot create or change a mapper that writes to accounts you do not manage",
        )
    }

    async fn ensure_role_grantable(
        &self,
        identity: &Identity,
        scope: &RealmScope,
        role_id: Uuid,
    ) -> Result<(), CoreError> {
        let role = self
            .role_repository
            .get_by_id(role_id)
            .await
            .map_err(|_| IdpMapperError::TargetNotInRealm)?
            .ok_or(IdpMapperError::TargetNotInRealm)?
            .in_realm(scope)
            .map_err(|_| IdpMapperError::TargetNotInRealm)?
            .into_inner();
        ensure_can_change_client_role(
            self.policy.as_ref(),
            identity,
            scope.realm(),
            role.client_id,
        )
        .await?;
        if !self
            .policy
            .can_grant_permissions(identity, scope.realm(), &role.permissions)
            .await?
        {
            return Err(CoreError::Forbidden(
                "cannot map a role granting permissions you do not hold".to_string(),
            ));
        }
        Ok(())
    }

    async fn ensure_group_in_realm(
        &self,
        scope: &RealmScope,
        organization_id: Uuid,
        group_id: Uuid,
    ) -> Result<(), IdpMapperError> {
        let organization_id = OrganizationId::from(organization_id);
        let organization = self
            .organization_repository
            .get_organization_by_id(organization_id)
            .await
            .map_err(|_| IdpMapperError::TargetNotInRealm)?
            .ok_or(IdpMapperError::TargetNotInRealm)?;
        organization
            .in_realm(scope)
            .map_err(|_| IdpMapperError::TargetNotInRealm)?;

        let group = self
            .group_repository
            .get_group_by_id(GroupId::from(group_id))
            .await
            .map_err(|_| IdpMapperError::TargetNotInRealm)?
            .ok_or(IdpMapperError::TargetNotInRealm)?;
        if group.organization_id != organization_id {
            return Err(IdpMapperError::TargetNotInRealm);
        }
        Ok(())
    }

    async fn ensure_group_grantable(
        &self,
        identity: &Identity,
        scope: &RealmScope,
        group_id: Uuid,
    ) -> Result<(), CoreError> {
        let permissions = self
            .group_role_repository
            .list_effective_permissions(GroupId::from(group_id))
            .await?;
        if !self
            .policy
            .can_grant_permissions(identity, scope.realm(), &permissions)
            .await?
        {
            return Err(CoreError::Forbidden(
                "cannot map a group granting permissions you do not hold".to_string(),
            ));
        }
        Ok(())
    }

    async fn validate_write(
        &self,
        identity: &Identity,
        scope: &RealmScope,
        name: &str,
        config: &IdpMapperConfig,
    ) -> Result<(), CoreError> {
        if name.trim().is_empty() || name.chars().count() > MAX_NAME_LEN {
            return Err(IdpMapperError::InvalidConfig(
                "name must be 1 to 255 characters".to_string(),
            )
            .into());
        }
        if name.contains('\0') {
            return Err(IdpMapperError::InvalidConfig(
                "name must not contain a NUL character".to_string(),
            )
            .into());
        }
        config.validate()?;
        match config {
            IdpMapperConfig::ClaimToRole { role_id, .. }
            | IdpMapperConfig::HardcodedRole { role_id } => {
                self.ensure_manages_accounts(identity, scope).await?;
                self.ensure_role_grantable(identity, scope, *role_id)
                    .await?
            }
            IdpMapperConfig::ClaimToGroup {
                organization_id,
                group_id,
                ..
            } => {
                if !self
                    .policy
                    .can_manage_members(identity, scope.realm())
                    .await?
                {
                    return Err(CoreError::Forbidden(
                        "cannot map a group whose members you do not manage".to_string(),
                    ));
                }
                self.ensure_group_in_realm(scope, *organization_id, *group_id)
                    .await?;
                self.ensure_group_grantable(identity, scope, *group_id)
                    .await?
            }
            IdpMapperConfig::ClaimToAttribute { .. } | IdpMapperConfig::ClaimToProperty { .. } => {
                self.ensure_manages_accounts(identity, scope).await?
            }
        }
        Ok(())
    }

    async fn find_mapper(
        &self,
        provider: &IdentityProvider,
        mapper_id: Uuid,
    ) -> Result<IdentityProviderMapper, CoreError> {
        self.mapper_repository
            .get(provider.id, mapper_id)
            .await?
            .ok_or_else(|| IdpMapperError::NotFound.into())
    }
}

impl<M, IP, P, RR, RO, O, G, GR, SE> IdentityProviderMapperService
    for IdentityProviderMapperServiceImpl<M, IP, P, RR, RO, O, G, GR, SE>
where
    M: IdentityProviderMapperRepository,
    IP: IdentityProviderRepository,
    P: IdentityProviderPolicy + RolePolicy + OrganizationPolicy + UserPolicy,
    RR: RealmRepository,
    RO: RoleRepository,
    O: OrganizationRepository,
    G: GroupRepository,
    GR: GroupRoleRepository,
    SE: SecurityEventRepository,
{
    #[instrument(
        skip(self, identity, input),
        fields(
            identity.id = %identity.id(),
            realm.name = %input.realm_name,
            provider.alias = %input.alias,
        )
    )]
    async fn create_mapper(
        &self,
        identity: Identity,
        input: CreateIdentityProviderMapperInput,
    ) -> Result<IdentityProviderMapper, CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;
        ensure_policy(
            self.policy
                .can_update_identity_provider(&identity, scope.realm())
                .await,
            "insufficient permissions to manage identity provider mappers",
        )?;
        let provider = self.resolve_provider(&scope, &input.alias).await?;
        self.validate_write(&identity, &scope, &input.name, &input.config)
            .await?;
        let siblings = self.mapper_repository.list_by_provider(provider.id).await?;
        ensure_name_free(&siblings, &input.name, None)?;

        let now = stored_now();
        let mapper = IdentityProviderMapper {
            id: generate_uuid_v7(),
            identity_provider_id: provider.id,
            realm_id: scope.id(),
            name: input.name,
            sync_mode: input.sync_mode,
            config: input.config,
            created_at: now,
            updated_at: now,
        };
        let created = self.mapper_repository.create(&mapper).await?;
        self.record(
            &identity,
            SecurityEventType::IdentityProviderMapperCreated,
            MapperSnapshot::from(&created),
        )
        .await?;
        Ok(created)
    }

    #[instrument(
        skip(self, identity, input),
        fields(
            identity.id = %identity.id(),
            realm.name = %input.realm_name,
            provider.alias = %input.alias,
            mapper.id = %input.mapper_id,
        )
    )]
    async fn get_mapper(
        &self,
        identity: Identity,
        input: GetIdentityProviderMapperInput,
    ) -> Result<IdentityProviderMapper, CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;
        ensure_policy(
            self.policy
                .can_view_identity_provider(&identity, scope.realm())
                .await,
            "insufficient permissions to view identity provider mappers",
        )?;
        let provider = self.resolve_provider(&scope, &input.alias).await?;
        self.find_mapper(&provider, input.mapper_id).await
    }

    #[instrument(
        skip(self, identity, input),
        fields(
            identity.id = %identity.id(),
            realm.name = %input.realm_name,
            provider.alias = %input.alias,
        )
    )]
    async fn list_mappers(
        &self,
        identity: Identity,
        input: ListIdentityProviderMappersInput,
    ) -> Result<Vec<IdentityProviderMapper>, CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;
        ensure_policy(
            self.policy
                .can_view_identity_provider(&identity, scope.realm())
                .await,
            "insufficient permissions to view identity provider mappers",
        )?;
        let provider = self.resolve_provider(&scope, &input.alias).await?;
        self.mapper_repository.list_by_provider(provider.id).await
    }

    #[instrument(
        skip(self, identity, input),
        fields(
            identity.id = %identity.id(),
            realm.name = %input.realm_name,
            provider.alias = %input.alias,
            mapper.id = %input.mapper_id,
        )
    )]
    async fn update_mapper(
        &self,
        identity: Identity,
        input: UpdateIdentityProviderMapperInput,
    ) -> Result<IdentityProviderMapper, CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;
        ensure_policy(
            self.policy
                .can_update_identity_provider(&identity, scope.realm())
                .await,
            "insufficient permissions to manage identity provider mappers",
        )?;
        let provider = self.resolve_provider(&scope, &input.alias).await?;
        let existing = self.find_mapper(&provider, input.mapper_id).await?;
        self.validate_write(&identity, &scope, &input.name, &input.config)
            .await?;
        let siblings = self.mapper_repository.list_by_provider(provider.id).await?;
        ensure_name_free(&siblings, &input.name, Some(existing.id))?;

        let mapper = IdentityProviderMapper {
            name: input.name,
            sync_mode: input.sync_mode,
            config: input.config,
            updated_at: stored_now(),
            ..existing
        };
        let revoke_all_but = targets_kept_on_update(&mapper, &siblings);
        let updated = self
            .mapper_repository
            .update(&mapper, revoke_all_but)
            .await?;
        self.record(
            &identity,
            SecurityEventType::IdentityProviderMapperUpdated,
            MapperSnapshot::from(&updated),
        )
        .await?;
        Ok(updated)
    }

    #[instrument(
        skip(self, identity, input),
        fields(
            identity.id = %identity.id(),
            realm.name = %input.realm_name,
            provider.alias = %input.alias,
            mapper.id = %input.mapper_id,
        )
    )]
    async fn delete_mapper(
        &self,
        identity: Identity,
        input: DeleteIdentityProviderMapperInput,
    ) -> Result<(), CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;
        ensure_policy(
            self.policy
                .can_delete_identity_provider(&identity, scope.realm())
                .await,
            "insufficient permissions to manage identity provider mappers",
        )?;
        let provider = self.resolve_provider(&scope, &input.alias).await?;
        let removed = self
            .mapper_repository
            .delete(provider.id, input.mapper_id)
            .await?;
        self.record(
            &identity,
            SecurityEventType::IdentityProviderMapperDeleted,
            removed,
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::abyss::identity_provider::mapper::ports::MockIdentityProviderMapperRepository;
    use crate::domain::abyss::identity_provider::mapper::{
        ClaimCondition, ClaimMatch, ClaimPath, Conditions, IdpMapperSyncMode, MapperTarget,
        UserProperty,
    };
    use crate::domain::abyss::identity_provider::ports::MockIdentityProviderRepository;
    use crate::domain::abyss::identity_provider::{
        IdentityProviderConfig, IdentityProviderCreationConfig,
    };
    use crate::domain::client::ports::MockClientRepository;
    use crate::domain::common::policies::FerriskeyPolicy;
    use crate::domain::common::services::tests::{
        create_test_realm_with_name, create_test_user_identity_with_realm,
    };
    use crate::domain::realm::entities::{Realm, RealmId};
    use crate::domain::realm::ports::MockRealmRepository;
    use crate::domain::role::entities::Role;
    use crate::domain::role::entities::permission::Permissions;
    use crate::domain::role::ports::MockRoleRepository;
    use crate::domain::seawatch::ports::MockSecurityEventRepository;
    use crate::domain::user::ports::{MockUserRepository, MockUserRoleRepository};
    use ferriskey_organization::{
        Group, MockGroupRepository, MockGroupRoleRepository, MockOrganizationRepository,
        Organization,
    };
    use std::sync::Mutex;

    type TestService = IdentityProviderMapperServiceImpl<
        MockIdentityProviderMapperRepository,
        MockIdentityProviderRepository,
        FerriskeyPolicy<MockUserRepository, MockClientRepository, MockUserRoleRepository>,
        MockRealmRepository,
        MockRoleRepository,
        MockOrganizationRepository,
        MockGroupRepository,
        MockGroupRoleRepository,
        MockSecurityEventRepository,
    >;

    #[derive(Default)]
    struct Mocks {
        mappers: MockIdentityProviderMapperRepository,
        providers: MockIdentityProviderRepository,
        roles: MockRoleRepository,
        organizations: MockOrganizationRepository,
        groups: MockGroupRepository,
        group_roles: MockGroupRoleRepository,
        events: MockSecurityEventRepository,
    }

    fn recording() -> MockSecurityEventRepository {
        let mut events = MockSecurityEventRepository::new();
        events
            .expect_store_event()
            .returning(|_| Box::pin(async { Ok(()) }));
        events
    }

    fn capturing() -> (MockSecurityEventRepository, Arc<Mutex<Vec<SecurityEvent>>>) {
        let stored = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&stored);
        let mut events = MockSecurityEventRepository::new();
        events
            .expect_store_event()
            .times(1)
            .returning(move |event| {
                sink.lock().expect("event sink").push(event);
                Box::pin(async { Ok(()) })
            });
        (events, stored)
    }

    fn only_event(stored: &Mutex<Vec<SecurityEvent>>) -> SecurityEvent {
        let mut events = stored.lock().expect("event sink");
        assert_eq!(events.len(), 1);
        events.remove(0)
    }

    fn role(realm_id: RealmId, id: Uuid, permissions: Vec<String>) -> Role {
        Role {
            id,
            name: "r".to_string(),
            description: None,
            permissions,
            realm_id,
            client_id: None,
            client: None,
            require_mfa: false,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    fn provider(realm: &Realm) -> IdentityProvider {
        IdentityProvider::new(IdentityProviderCreationConfig {
            realm_id: realm.id,
            alias: "idp".to_string(),
            provider_id: "oidc".to_string(),
            enabled: true,
            display_name: None,
            first_broker_login_flow_alias: None,
            post_broker_login_flow_alias: None,
            store_token: false,
            add_read_token_role_on_create: false,
            trust_email: false,
            link_only: false,
            config: IdentityProviderConfig {
                client_id: None,
                client_secret: None,
                extra: serde_json::json!({}),
            },
        })
    }

    fn provider_found(realm: &Realm) -> MockIdentityProviderRepository {
        let mut providers = MockIdentityProviderRepository::new();
        let found = provider(realm);
        providers
            .expect_get_identity_provider_by_realm_and_alias()
            .returning(move |_, _| {
                let found = found.clone();
                Box::pin(async move { Ok(Some(found)) })
            });
        providers
    }

    fn service(realm: &Realm, caller: Vec<String>, mocks: Mocks) -> TestService {
        let mut realm_repository = MockRealmRepository::new();
        let found = realm.clone();
        realm_repository.expect_get_by_name().returning(move |_| {
            let found = found.clone();
            Box::pin(async move { Ok(Some(found)) })
        });
        let caller_roles = vec![role(realm.id, Uuid::new_v4(), caller)];
        let mut user_roles = MockUserRoleRepository::new();
        user_roles.expect_get_user_roles().returning(move |_| {
            let roles = caller_roles.clone();
            Box::pin(async move { Ok(roles) })
        });
        let policy = FerriskeyPolicy::new(
            Arc::new(MockUserRepository::new()),
            Arc::new(MockClientRepository::new()),
            Arc::new(user_roles),
        );
        IdentityProviderMapperServiceImpl::new(
            Arc::new(mocks.mappers),
            Arc::new(mocks.providers),
            Arc::new(policy),
            Arc::new(realm_repository),
            Arc::new(mocks.roles),
            Arc::new(mocks.organizations),
            Arc::new(mocks.groups),
            Arc::new(mocks.group_roles),
            Arc::new(mocks.events),
        )
    }

    fn provider_manager() -> Vec<String> {
        vec![Permissions::ManageIdentityProviders.name()]
    }

    fn manager() -> Vec<String> {
        vec![
            Permissions::ManageIdentityProviders.name(),
            Permissions::ManageUsers.name(),
        ]
    }

    fn viewer() -> Vec<String> {
        vec![Permissions::ViewIdentityProviders.name()]
    }

    fn role_config(role_id: Uuid) -> IdpMapperConfig {
        IdpMapperConfig::ClaimToRole {
            conditions: Conditions::try_from(vec![ClaimCondition {
                claim: "groups".parse::<ClaimPath>().expect("path"),
                matches: ClaimMatch::Contains("a".to_string()),
            }])
            .expect("conditions"),
            role_id,
        }
    }

    fn create_input(config: IdpMapperConfig) -> CreateIdentityProviderMapperInput {
        CreateIdentityProviderMapperInput {
            realm_name: "test-realm".to_string(),
            alias: "idp".to_string(),
            name: "m".to_string(),
            sync_mode: IdpMapperSyncMode::Import,
            config,
        }
    }

    fn stored(realm: &Realm, name: &str) -> IdentityProviderMapper {
        IdentityProviderMapper {
            id: Uuid::new_v4(),
            identity_provider_id: provider(realm).id,
            realm_id: realm.id,
            name: name.to_string(),
            sync_mode: IdpMapperSyncMode::Force,
            config: IdpMapperConfig::HardcodedRole {
                role_id: Uuid::new_v4(),
            },
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    fn fixture() -> (Realm, Identity) {
        let realm = create_test_realm_with_name("test-realm");
        let identity = create_test_user_identity_with_realm(&realm);
        (realm, identity)
    }

    #[tokio::test]
    async fn create_refuses_a_role_of_another_realm() {
        let (realm, identity) = fixture();
        let role_id = Uuid::new_v4();
        let foreign = role(RealmId::default(), role_id, vec![]);
        let mut mocks = Mocks {
            providers: provider_found(&realm),
            ..Mocks::default()
        };
        mocks.roles.expect_get_by_id().returning(move |_| {
            let foreign = foreign.clone();
            Box::pin(async move { Ok(Some(Unscoped::new(foreign))) })
        });
        mocks.mappers.expect_create().never();
        let service = service(&realm, manager(), mocks);

        let result = service
            .create_mapper(identity, create_input(role_config(role_id)))
            .await;

        assert!(
            matches!(result, Err(CoreError::InvalidProviderConfiguration(_))),
            "got {result:?}"
        );
    }

    #[tokio::test]
    async fn create_refuses_a_missing_role() {
        let (realm, identity) = fixture();
        let mut mocks = Mocks {
            providers: provider_found(&realm),
            ..Mocks::default()
        };
        mocks
            .roles
            .expect_get_by_id()
            .returning(|_| Box::pin(async { Ok(None) }));
        let service = service(&realm, manager(), mocks);

        let result = service
            .create_mapper(identity, create_input(role_config(Uuid::new_v4())))
            .await;

        assert!(matches!(
            result,
            Err(CoreError::InvalidProviderConfiguration(_))
        ));
    }

    #[tokio::test]
    async fn create_stores_a_mapper_for_a_role_of_the_realm() {
        let (realm, identity) = fixture();
        let role_id = Uuid::new_v4();
        let local = role(realm.id, role_id, vec![]);
        let provider_id = provider(&realm).id;
        let mut mocks = Mocks {
            providers: {
                let mut providers = MockIdentityProviderRepository::new();
                let mut found = provider(&realm);
                found.id = provider_id;
                providers
                    .expect_get_identity_provider_by_realm_and_alias()
                    .returning(move |_, _| {
                        let found = found.clone();
                        Box::pin(async move { Ok(Some(found)) })
                    });
                providers
            },
            ..Mocks::default()
        };
        mocks.roles.expect_get_by_id().returning(move |_| {
            let local = local.clone();
            Box::pin(async move { Ok(Some(Unscoped::new(local))) })
        });
        mocks
            .mappers
            .expect_list_by_provider()
            .returning(|_| Box::pin(async { Ok(vec![]) }));
        let realm_id = realm.id;
        mocks
            .mappers
            .expect_create()
            .withf(move |mapper| {
                mapper.identity_provider_id == provider_id
                    && mapper.realm_id == realm_id
                    && mapper.name == "m"
            })
            .times(1)
            .returning(|mapper| {
                let mapper = mapper.clone();
                Box::pin(async move { Ok(mapper) })
            });
        mocks.events = recording();
        let service = service(&realm, manager(), mocks);

        let created = service
            .create_mapper(identity, create_input(role_config(role_id)))
            .await
            .expect("created");

        assert_eq!(created.name, "m");
        assert_eq!(created.created_at.timestamp_subsec_nanos() % 1_000, 0);
    }

    #[tokio::test]
    async fn create_refuses_a_role_granting_permissions_the_caller_lacks() {
        let (realm, identity) = fixture();
        let role_id = Uuid::new_v4();
        let powerful = role(realm.id, role_id, vec![Permissions::ManageRealm.name()]);
        let mut mocks = Mocks {
            providers: provider_found(&realm),
            ..Mocks::default()
        };
        mocks.roles.expect_get_by_id().returning(move |_| {
            let powerful = powerful.clone();
            Box::pin(async move { Ok(Some(Unscoped::new(powerful))) })
        });
        mocks.mappers.expect_create().never();
        let service = service(&realm, manager(), mocks);

        let result = service
            .create_mapper(
                identity,
                create_input(IdpMapperConfig::HardcodedRole { role_id }),
            )
            .await;

        assert!(matches!(result, Err(CoreError::Forbidden(_))));
    }

    fn account_configs() -> Vec<IdpMapperConfig> {
        let role_id = Uuid::new_v4();
        vec![
            role_config(role_id),
            IdpMapperConfig::HardcodedRole { role_id },
            IdpMapperConfig::ClaimToAttribute {
                claim: "a".parse::<ClaimPath>().expect("path"),
                attribute: "a".to_string(),
            },
            IdpMapperConfig::ClaimToProperty {
                claim: "a".parse::<ClaimPath>().expect("path"),
                property: UserProperty::FirstName,
            },
        ]
    }

    #[tokio::test]
    async fn create_refuses_a_mapper_that_changes_accounts_the_caller_does_not_manage() {
        for config in account_configs() {
            let (realm, identity) = fixture();
            let mut mocks = Mocks {
                providers: provider_found(&realm),
                ..Mocks::default()
            };
            mocks.roles.expect_get_by_id().never();
            mocks.mappers.expect_create().never();
            let service = service(&realm, provider_manager(), mocks);

            let result = service
                .create_mapper(identity, create_input(config.clone()))
                .await;

            assert!(
                matches!(result, Err(CoreError::Forbidden(_))),
                "{config:?}: got {result:?}"
            );
        }
    }

    #[tokio::test]
    async fn update_refuses_a_mapper_that_changes_accounts_the_caller_does_not_manage() {
        for config in account_configs() {
            let (realm, identity) = fixture();
            let existing = stored(&realm, "m");
            let mapper_id = existing.id;
            let mut mocks = Mocks {
                providers: provider_found(&realm),
                ..Mocks::default()
            };
            mocks.mappers.expect_get().returning(move |_, _| {
                let found = existing.clone();
                Box::pin(async move { Ok(Some(found)) })
            });
            mocks.mappers.expect_update().never();
            let service = service(&realm, provider_manager(), mocks);

            let result = service
                .update_mapper(
                    identity,
                    UpdateIdentityProviderMapperInput {
                        realm_name: "test-realm".to_string(),
                        alias: "idp".to_string(),
                        mapper_id,
                        name: "m".to_string(),
                        sync_mode: IdpMapperSyncMode::Force,
                        config: config.clone(),
                    },
                )
                .await;

            assert!(
                matches!(result, Err(CoreError::Forbidden(_))),
                "{config:?}: got {result:?}"
            );
        }
    }

    fn group_manager() -> Vec<String> {
        vec![
            Permissions::ManageIdentityProviders.name(),
            Permissions::ManageOrganizations.name(),
        ]
    }

    fn group_config(organization_id: Uuid, group_id: Uuid) -> IdpMapperConfig {
        IdpMapperConfig::ClaimToGroup {
            conditions: Conditions::try_from(vec![ClaimCondition {
                claim: "groups".parse::<ClaimPath>().expect("path"),
                matches: ClaimMatch::Equals("a".to_string()),
            }])
            .expect("conditions"),
            organization_id,
            group_id,
        }
    }

    fn group_found(
        realm: &Realm,
        organization_id: Uuid,
        group_id: Uuid,
        group_organization_id: Uuid,
    ) -> Mocks {
        let organization = Organization {
            id: organization_id.into(),
            realm_id: realm.id,
            name: "acme".to_string(),
            alias: "acme".to_string(),
            domain: None,
            redirect_url: None,
            description: None,
            enabled: true,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };
        let group = Group {
            id: group_id.into(),
            organization_id: group_organization_id.into(),
            parent_group_id: None,
            name: "g".to_string(),
            description: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };
        let mut mocks = Mocks {
            providers: provider_found(realm),
            ..Mocks::default()
        };
        mocks
            .organizations
            .expect_get_organization_by_id()
            .returning(move |_| {
                let organization = organization.clone();
                Box::pin(async move { Ok(Some(Unscoped::new(organization))) })
            });
        mocks.groups.expect_get_group_by_id().returning(move |_| {
            let group = group.clone();
            Box::pin(async move { Ok(Some(group)) })
        });
        mocks
    }

    #[tokio::test]
    async fn create_refuses_a_group_outside_the_organization() {
        let (realm, identity) = fixture();
        let organization_id = Uuid::new_v4();
        let group_id = Uuid::new_v4();
        let mut mocks = group_found(&realm, organization_id, group_id, Uuid::new_v4());
        mocks.mappers.expect_create().never();
        let service = service(&realm, group_manager(), mocks);

        let result = service
            .create_mapper(
                identity,
                create_input(group_config(organization_id, group_id)),
            )
            .await;

        assert!(matches!(
            result,
            Err(CoreError::InvalidProviderConfiguration(_))
        ));
    }

    fn granting(permissions: Vec<String>) -> MockGroupRoleRepository {
        let mut group_roles = MockGroupRoleRepository::new();
        group_roles
            .expect_list_effective_permissions()
            .times(1)
            .returning(move |_| {
                let permissions = permissions.clone();
                Box::pin(async move { Ok(permissions) })
            });
        group_roles
    }

    #[tokio::test]
    async fn create_refuses_a_group_granting_permissions_the_caller_lacks() {
        let (realm, identity) = fixture();
        let organization_id = Uuid::new_v4();
        let group_id = Uuid::new_v4();
        let mut mocks = group_found(&realm, organization_id, group_id, organization_id);
        mocks.group_roles = granting(vec![Permissions::ManageRealm.name()]);
        mocks.mappers.expect_create().never();
        let service = service(&realm, group_manager(), mocks);

        let result = service
            .create_mapper(
                identity,
                create_input(group_config(organization_id, group_id)),
            )
            .await;

        assert!(
            matches!(result, Err(CoreError::Forbidden(_))),
            "got {result:?}"
        );
    }

    #[tokio::test]
    async fn create_refuses_a_group_whose_members_the_caller_does_not_manage() {
        let (realm, identity) = fixture();
        let organization_id = Uuid::new_v4();
        let group_id = Uuid::new_v4();
        let mut mocks = group_found(&realm, organization_id, group_id, organization_id);
        mocks.mappers.expect_create().never();
        let service = service(&realm, manager(), mocks);

        let result = service
            .create_mapper(
                identity,
                create_input(group_config(organization_id, group_id)),
            )
            .await;

        assert!(
            matches!(result, Err(CoreError::Forbidden(_))),
            "got {result:?}"
        );
    }

    #[tokio::test]
    async fn create_stores_a_group_mapper_for_a_caller_who_manages_members() {
        let (realm, identity) = fixture();
        let organization_id = Uuid::new_v4();
        let group_id = Uuid::new_v4();
        let mut mocks = group_found(&realm, organization_id, group_id, organization_id);
        mocks
            .mappers
            .expect_list_by_provider()
            .returning(|_| Box::pin(async { Ok(vec![]) }));
        mocks.mappers.expect_create().times(1).returning(|mapper| {
            let mapper = mapper.clone();
            Box::pin(async move { Ok(mapper) })
        });
        mocks.group_roles = granting(vec![Permissions::ManageOrganizations.name()]);
        mocks.events = recording();
        let service = service(&realm, group_manager(), mocks);

        let created = service
            .create_mapper(
                identity,
                create_input(group_config(organization_id, group_id)),
            )
            .await
            .expect("created");

        assert_eq!(created.config, group_config(organization_id, group_id));
    }

    #[tokio::test]
    async fn update_refuses_a_group_whose_members_the_caller_does_not_manage() {
        let (realm, identity) = fixture();
        let organization_id = Uuid::new_v4();
        let group_id = Uuid::new_v4();
        let existing = stored(&realm, "m");
        let mapper_id = existing.id;
        let mut mocks = group_found(&realm, organization_id, group_id, organization_id);
        mocks.mappers.expect_get().returning(move |_, _| {
            let found = existing.clone();
            Box::pin(async move { Ok(Some(found)) })
        });
        mocks.mappers.expect_update().never();
        let service = service(&realm, manager(), mocks);

        let result = service
            .update_mapper(
                identity,
                UpdateIdentityProviderMapperInput {
                    realm_name: "test-realm".to_string(),
                    alias: "idp".to_string(),
                    mapper_id,
                    name: "m".to_string(),
                    sync_mode: IdpMapperSyncMode::Force,
                    config: group_config(organization_id, group_id),
                },
            )
            .await;

        assert!(
            matches!(result, Err(CoreError::Forbidden(_))),
            "got {result:?}"
        );
    }

    #[tokio::test]
    async fn create_refuses_a_name_with_a_nul_character() {
        let (realm, identity) = fixture();
        let mut mocks = Mocks {
            providers: provider_found(&realm),
            ..Mocks::default()
        };
        mocks.mappers.expect_create().never();
        let service = service(&realm, manager(), mocks);
        let input = CreateIdentityProviderMapperInput {
            name: "m\0".to_string(),
            ..create_input(IdpMapperConfig::ClaimToAttribute {
                claim: "a".parse::<ClaimPath>().expect("path"),
                attribute: "a".to_string(),
            })
        };

        let result = service.create_mapper(identity, input).await;

        assert!(
            matches!(result, Err(CoreError::InvalidProviderConfiguration(_))),
            "got {result:?}"
        );
    }

    #[tokio::test]
    async fn create_refuses_a_nul_character_in_the_configuration() {
        let (realm, identity) = fixture();
        let mut mocks = Mocks {
            providers: provider_found(&realm),
            ..Mocks::default()
        };
        mocks.mappers.expect_create().never();
        let service = service(&realm, manager(), mocks);
        let config = IdpMapperConfig::ClaimToAttribute {
            claim: "a\0".parse::<ClaimPath>().expect("path"),
            attribute: "a".to_string(),
        };

        let result = service.create_mapper(identity, create_input(config)).await;

        assert!(
            matches!(result, Err(CoreError::InvalidProviderConfiguration(_))),
            "got {result:?}"
        );
    }

    #[tokio::test]
    async fn create_refuses_a_duplicate_name() {
        let (realm, identity) = fixture();
        let mut mocks = Mocks {
            providers: provider_found(&realm),
            ..Mocks::default()
        };
        let existing = stored(&realm, "m");
        mocks.mappers.expect_list_by_provider().returning(move |_| {
            let existing = existing.clone();
            Box::pin(async move { Ok(vec![existing]) })
        });
        mocks.mappers.expect_create().never();
        let service = service(&realm, manager(), mocks);
        let config = IdpMapperConfig::ClaimToAttribute {
            claim: "a".parse::<ClaimPath>().expect("path"),
            attribute: "a".to_string(),
        };

        let result = service.create_mapper(identity, create_input(config)).await;

        assert!(matches!(result, Err(CoreError::AlreadyExists)));
    }

    #[tokio::test]
    async fn create_refuses_an_invalid_attribute_name() {
        let (realm, identity) = fixture();
        let mocks = Mocks {
            providers: provider_found(&realm),
            ..Mocks::default()
        };
        let service = service(&realm, manager(), mocks);
        let config = IdpMapperConfig::ClaimToAttribute {
            claim: "a".parse::<ClaimPath>().expect("path"),
            attribute: String::new(),
        };

        let result = service.create_mapper(identity, create_input(config)).await;

        assert!(matches!(
            result,
            Err(CoreError::InvalidProviderConfiguration(_))
        ));
    }

    #[tokio::test]
    async fn missing_provider_is_not_found() {
        let (realm, identity) = fixture();
        let mut mocks = Mocks::default();
        mocks
            .providers
            .expect_get_identity_provider_by_realm_and_alias()
            .returning(|_, _| Box::pin(async { Ok(None) }));
        let service = service(&realm, viewer(), mocks);

        let result = service
            .list_mappers(
                identity,
                ListIdentityProviderMappersInput {
                    realm_name: "test-realm".to_string(),
                    alias: "ghost".to_string(),
                },
            )
            .await;

        assert!(matches!(result, Err(CoreError::ProviderNotFound)));
    }

    #[tokio::test]
    async fn viewer_can_list_but_not_write() {
        let (realm, identity) = fixture();
        let mut mocks = Mocks {
            providers: provider_found(&realm),
            ..Mocks::default()
        };
        mocks
            .mappers
            .expect_list_by_provider()
            .times(1)
            .returning(|_| Box::pin(async { Ok(vec![]) }));
        mocks.mappers.expect_create().never();
        mocks.mappers.expect_update().never();
        mocks.mappers.expect_delete().never();
        let service = service(&realm, viewer(), mocks);

        let listed = service
            .list_mappers(
                identity.clone(),
                ListIdentityProviderMappersInput {
                    realm_name: "test-realm".to_string(),
                    alias: "idp".to_string(),
                },
            )
            .await;
        assert!(listed.is_ok());

        let created = service
            .create_mapper(
                identity.clone(),
                create_input(IdpMapperConfig::HardcodedRole {
                    role_id: Uuid::new_v4(),
                }),
            )
            .await;
        assert!(matches!(created, Err(CoreError::Forbidden(_))));

        let updated = service
            .update_mapper(
                identity.clone(),
                UpdateIdentityProviderMapperInput {
                    realm_name: "test-realm".to_string(),
                    alias: "idp".to_string(),
                    mapper_id: Uuid::new_v4(),
                    name: "m".to_string(),
                    sync_mode: IdpMapperSyncMode::Force,
                    config: IdpMapperConfig::HardcodedRole {
                        role_id: Uuid::new_v4(),
                    },
                },
            )
            .await;
        assert!(matches!(updated, Err(CoreError::Forbidden(_))));

        let deleted = service
            .delete_mapper(
                identity,
                DeleteIdentityProviderMapperInput {
                    realm_name: "test-realm".to_string(),
                    alias: "idp".to_string(),
                    mapper_id: Uuid::new_v4(),
                },
            )
            .await;
        assert!(matches!(deleted, Err(CoreError::Forbidden(_))));
    }

    #[tokio::test]
    async fn caller_without_rights_cannot_list() {
        let (realm, identity) = fixture();
        let mut mocks = Mocks::default();
        mocks.mappers.expect_list_by_provider().never();
        let service = service(&realm, vec![], mocks);

        let result = service
            .list_mappers(
                identity,
                ListIdentityProviderMappersInput {
                    realm_name: "test-realm".to_string(),
                    alias: "idp".to_string(),
                },
            )
            .await;

        assert!(matches!(result, Err(CoreError::Forbidden(_))));
    }

    #[tokio::test]
    async fn unknown_mapper_is_not_found() {
        let (realm, identity) = fixture();
        let mut mocks = Mocks {
            providers: provider_found(&realm),
            ..Mocks::default()
        };
        mocks
            .mappers
            .expect_get()
            .returning(|_, _| Box::pin(async { Ok(None) }));
        let service = service(&realm, viewer(), mocks);

        let result = service
            .get_mapper(
                identity,
                GetIdentityProviderMapperInput {
                    realm_name: "test-realm".to_string(),
                    alias: "idp".to_string(),
                    mapper_id: Uuid::new_v4(),
                },
            )
            .await;

        assert!(matches!(result, Err(CoreError::NotFound)));
    }

    #[tokio::test]
    async fn update_keeps_identity_and_allows_its_own_name() {
        let (realm, identity) = fixture();
        let existing = stored(&realm, "m");
        let existing_id = existing.id;
        let created_at = existing.created_at;
        let mut mocks = Mocks {
            providers: provider_found(&realm),
            ..Mocks::default()
        };
        let for_get = existing.clone();
        mocks.mappers.expect_get().returning(move |_, _| {
            let found = for_get.clone();
            Box::pin(async move { Ok(Some(found)) })
        });
        mocks.mappers.expect_list_by_provider().returning(move |_| {
            let existing = existing.clone();
            Box::pin(async move { Ok(vec![existing]) })
        });
        mocks
            .mappers
            .expect_update()
            .withf(move |mapper, revoke_all_but| {
                mapper.id == existing_id
                    && mapper.created_at == created_at
                    && revoke_all_but == &Some(Vec::new())
            })
            .times(1)
            .returning(|mapper, _| {
                let mapper = mapper.clone();
                Box::pin(async move { Ok(mapper) })
            });
        mocks.events = recording();
        let service = service(&realm, manager(), mocks);
        let config = IdpMapperConfig::ClaimToProperty {
            claim: "given_name".parse::<ClaimPath>().expect("path"),
            property: UserProperty::FirstName,
        };

        let updated = service
            .update_mapper(
                identity,
                UpdateIdentityProviderMapperInput {
                    realm_name: "test-realm".to_string(),
                    alias: "idp".to_string(),
                    mapper_id: existing_id,
                    name: "m".to_string(),
                    sync_mode: IdpMapperSyncMode::Force,
                    config,
                },
            )
            .await
            .expect("updated");

        assert_eq!(updated.id, existing_id);
    }

    fn attribute_update(
        sync_mode: IdpMapperSyncMode,
        mapper_id: Uuid,
    ) -> UpdateIdentityProviderMapperInput {
        UpdateIdentityProviderMapperInput {
            realm_name: "test-realm".to_string(),
            alias: "idp".to_string(),
            mapper_id,
            name: "m".to_string(),
            sync_mode,
            config: IdpMapperConfig::ClaimToAttribute {
                claim: "office".parse::<ClaimPath>().expect("path"),
                attribute: "office".to_string(),
            },
        }
    }

    fn updating(
        realm: &Realm,
        existing: IdentityProviderMapper,
        sibling: IdentityProviderMapper,
        expected: Option<Vec<MapperTarget>>,
    ) -> TestService {
        updating_with(realm, existing, sibling, expected, recording())
    }

    fn updating_with(
        realm: &Realm,
        existing: IdentityProviderMapper,
        sibling: IdentityProviderMapper,
        expected: Option<Vec<MapperTarget>>,
        events: MockSecurityEventRepository,
    ) -> TestService {
        let mut mocks = Mocks {
            providers: provider_found(realm),
            events,
            ..Mocks::default()
        };
        let for_get = existing.clone();
        mocks.mappers.expect_get().returning(move |_, _| {
            let found = for_get.clone();
            Box::pin(async move { Ok(Some(found)) })
        });
        mocks.mappers.expect_list_by_provider().returning(move |_| {
            let listed = vec![existing.clone(), sibling.clone()];
            Box::pin(async move { Ok(listed) })
        });
        mocks
            .mappers
            .expect_update()
            .withf(move |_, revoke_all_but| revoke_all_but == &expected)
            .times(1)
            .returning(|mapper, _| {
                let mapper = mapper.clone();
                Box::pin(async move { Ok(mapper) })
            });
        service(realm, manager(), mocks)
    }

    #[tokio::test]
    async fn a_force_update_revokes_all_but_its_target_and_those_of_its_siblings() {
        let (realm, identity) = fixture();
        let existing = stored(&realm, "m");
        let existing_id = existing.id;
        let sibling = stored(&realm, "other");
        let IdpMapperConfig::HardcodedRole { role_id } = sibling.config else {
            panic!("hardcoded role fixture");
        };
        let expected = Some(vec![
            MapperTarget::Attribute("office".to_string()),
            MapperTarget::Role(role_id),
        ]);
        let service = updating(&realm, existing, sibling, expected);

        service
            .update_mapper(
                identity,
                attribute_update(IdpMapperSyncMode::Force, existing_id),
            )
            .await
            .expect("updated");
    }

    #[tokio::test]
    async fn an_import_update_revokes_nothing() {
        let (realm, identity) = fixture();
        let existing = stored(&realm, "m");
        let existing_id = existing.id;
        let sibling = stored(&realm, "other");
        let service = updating(&realm, existing, sibling, None);

        service
            .update_mapper(
                identity,
                attribute_update(IdpMapperSyncMode::Import, existing_id),
            )
            .await
            .expect("updated");
    }

    #[tokio::test]
    async fn create_records_who_created_which_mapper() {
        let (realm, identity) = fixture();
        let actor = identity.id();
        let role_id = Uuid::new_v4();
        let local = role(realm.id, role_id, vec![]);
        let (events, stored_events) = capturing();
        let mut mocks = Mocks {
            providers: provider_found(&realm),
            events,
            ..Mocks::default()
        };
        mocks.roles.expect_get_by_id().returning(move |_| {
            let local = local.clone();
            Box::pin(async move { Ok(Some(Unscoped::new(local))) })
        });
        mocks
            .mappers
            .expect_list_by_provider()
            .returning(|_| Box::pin(async { Ok(vec![]) }));
        mocks.mappers.expect_create().returning(|mapper| {
            let mapper = mapper.clone();
            Box::pin(async move { Ok(mapper) })
        });
        let service = service(&realm, manager(), mocks);

        let created = service
            .create_mapper(identity, create_input(role_config(role_id)))
            .await
            .expect("created");

        let event = only_event(&stored_events);
        assert_eq!(
            event.event_type,
            SecurityEventType::IdentityProviderMapperCreated
        );
        assert_eq!(event.status, EventStatus::Success);
        assert_eq!(event.actor_id, Some(actor));
        assert_eq!(
            event.target_type.as_deref(),
            Some("identity_provider_mapper")
        );
        assert_eq!(event.target_id, Some(created.id));
        let details = event.details.expect("details");
        assert_eq!(
            details["identity_provider_id"],
            Uuid::from(created.identity_provider_id).to_string()
        );
        assert_eq!(details["name"], "m");
        assert_eq!(details["type"], "claim-to-role");
        assert_eq!(details["sync_mode"], "import");
        assert_eq!(details["config"]["role_id"], role_id.to_string());
    }

    #[tokio::test]
    async fn update_records_the_new_configuration() {
        let (realm, identity) = fixture();
        let existing = stored(&realm, "m");
        let existing_id = existing.id;
        let sibling = stored(&realm, "other");
        let (events, stored_events) = capturing();
        let service = updating_with(&realm, existing, sibling, None, events);

        service
            .update_mapper(
                identity,
                attribute_update(IdpMapperSyncMode::Import, existing_id),
            )
            .await
            .expect("updated");

        let event = only_event(&stored_events);
        assert_eq!(
            event.event_type,
            SecurityEventType::IdentityProviderMapperUpdated
        );
        assert_eq!(event.target_id, Some(existing_id));
        let details = event.details.expect("details");
        assert_eq!(details["type"], "claim-to-attribute");
        assert_eq!(details["sync_mode"], "import");
        assert_eq!(details["config"]["attribute"], "office");
    }

    fn delete_input(mapper_id: Uuid) -> DeleteIdentityProviderMapperInput {
        DeleteIdentityProviderMapperInput {
            realm_name: "test-realm".to_string(),
            alias: "idp".to_string(),
            mapper_id,
        }
    }

    #[tokio::test]
    async fn delete_records_the_removed_mapper() {
        let (realm, identity) = fixture();
        let existing = MapperSnapshot::from(&stored(&realm, "m"));
        let existing_id = existing.id;
        let (events, stored_events) = capturing();
        let mut mocks = Mocks {
            providers: provider_found(&realm),
            events,
            ..Mocks::default()
        };
        mocks
            .mappers
            .expect_delete()
            .withf(move |_, mapper_id| *mapper_id == existing_id)
            .times(1)
            .returning(move |_, _| {
                let removed = existing.clone();
                Box::pin(async move { Ok(removed) })
            });
        let service = service(&realm, manager(), mocks);

        service
            .delete_mapper(identity, delete_input(existing_id))
            .await
            .expect("deleted");

        let event = only_event(&stored_events);
        assert_eq!(
            event.event_type,
            SecurityEventType::IdentityProviderMapperDeleted
        );
        assert_eq!(event.target_id, Some(existing_id));
        let details = event.details.expect("details");
        assert_eq!(details["name"], "m");
        assert_eq!(details["type"], "hardcoded-role");
    }

    #[tokio::test]
    async fn deleting_an_unknown_mapper_records_nothing() {
        let (realm, identity) = fixture();
        let mut mocks = Mocks {
            providers: provider_found(&realm),
            ..Mocks::default()
        };
        mocks
            .mappers
            .expect_delete()
            .returning(|_, _| Box::pin(async { Err(CoreError::NotFound) }));
        mocks.events.expect_store_event().never();
        let service = service(&realm, manager(), mocks);

        let result = service
            .delete_mapper(identity, delete_input(Uuid::new_v4()))
            .await;

        assert!(matches!(result, Err(CoreError::NotFound)), "{result:?}");
    }

    #[tokio::test]
    async fn a_failed_write_records_nothing() {
        let (realm, identity) = fixture();
        let role_id = Uuid::new_v4();
        let local = role(realm.id, role_id, vec![]);
        let mut mocks = Mocks {
            providers: provider_found(&realm),
            ..Mocks::default()
        };
        mocks.roles.expect_get_by_id().returning(move |_| {
            let local = local.clone();
            Box::pin(async move { Ok(Some(Unscoped::new(local))) })
        });
        mocks
            .mappers
            .expect_list_by_provider()
            .returning(|_| Box::pin(async { Ok(vec![]) }));
        mocks
            .mappers
            .expect_create()
            .returning(|_| Box::pin(async { Err(CoreError::InternalServerError) }));
        mocks.events.expect_store_event().never();
        let service = service(&realm, manager(), mocks);

        let result = service
            .create_mapper(identity, create_input(role_config(role_id)))
            .await;

        assert!(matches!(result, Err(CoreError::InternalServerError)));
    }
}
