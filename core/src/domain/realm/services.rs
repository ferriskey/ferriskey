use std::{collections::HashSet, sync::Arc};

use crate::domain::authentication::entities::AuthProtocol;

use crate::domain::{
    abyss::identity_provider::{
        IdentityProviderRepository, entities::IdentityProviderPresentation,
    },
    authentication::value_objects::Identity,
    client::{
        entities::ClientType,
        ports::{ClientRepository, RedirectUriRepository},
        value_objects::CreateClientRequest,
    },
    common::{
        console_callback_uri,
        entities::app_errors::CoreError,
        generate_random_string,
        pagination::{Page, PageRequest},
        policies::{FerriskeyPolicy, ensure_policy},
    },
    realm::{
        entities::{
            AuthorizationServerSettings, Realm, RealmFilter, RealmId, RealmLoginSetting,
            RealmScope, RealmSetting, RealmSettingUpdate, RealmSortField, SmtpConfig,
        },
        ports::{
            CreateRealmInput, CreateRealmWithUserInput, DeleteRealmInput, DeleteSmtpConfigInput,
            GetRealmInput, GetRealmSettingInput, GetSmtpConfigInput, MailService, RealmPolicy,
            RealmRepository, RealmService, SmtpConfigRepository, UpdateRealmInput,
            UpdateRealmSettingInput, UpsertSmtpConfigInput,
        },
    },
    role::{
        entities::{Role, permission::Permissions},
        ports::RoleRepository,
        value_objects::CreateRoleRequest,
    },
    seawatch::{EventStatus, SecurityEvent, SecurityEventRepository, SecurityEventType},
    user::ports::{UserRepository, UserRoleRepository},
    webhook::{
        entities::{webhook_payload::WebhookPayload, webhook_trigger::WebhookTrigger},
        ports::WebhookRepository,
    },
};
use ferriskey_aegis::ports::{
    ClientScopeMappingRepository, ClientScopeRepository, ProtocolMapperRepository,
};
use ferriskey_aegis::value_objects::{CreateClientScopeRequest, CreateProtocolMapperRequest};
use ferriskey_domain::client::certificate_rules::CertificateRules;
use serde_json::json;
use tracing::{error, instrument};
use uuid::Uuid;

const REALM_TARGET: &str = "realm";

/// Follows the policy engine: a master user reaches a realm through its client in master,
/// any other user reaches only their own realm.
fn accessible_realm_ids(user_realm: &Realm, realms: &[Realm], user_roles: &[Role]) -> Vec<RealmId> {
    let from_master = user_realm.name == "master";

    realms
        .iter()
        .filter(|realm| from_master || realm.id == user_realm.id)
        .filter(|realm| {
            let client_id = format!("{}-realm", realm.name);
            let permissions = user_roles
                .iter()
                .filter(|role| {
                    !from_master
                        || role.client.as_ref().is_some_and(|c| {
                            c.realm_id == user_realm.id && c.client_id == client_id
                        })
                })
                .flat_map(|role| role.permissions.iter())
                .filter_map(|perm_str| Permissions::from_name(perm_str))
                .collect::<HashSet<Permissions>>();

            Permissions::has_one_of_permissions(
                &permissions,
                &[
                    Permissions::QueryRealms,
                    Permissions::ManageRealm,
                    Permissions::ViewRealm,
                ],
            )
        })
        .map(|realm| realm.id)
        .collect()
}

#[derive(Clone, Debug)]
pub struct RealmServiceImpl<R, U, C, UR, RO, W, I, CS, PM, CSM, RU, SE>
where
    R: RealmRepository,
    U: UserRepository,
    C: ClientRepository,
    UR: UserRoleRepository,
    RO: RoleRepository,
    W: WebhookRepository,
    I: IdentityProviderRepository,
    CS: ClientScopeRepository,
    PM: ProtocolMapperRepository,
    CSM: ClientScopeMappingRepository,
    RU: RedirectUriRepository,
    SE: SecurityEventRepository,
{
    pub(crate) realm_repository: Arc<R>,
    pub(crate) user_repository: Arc<U>,
    pub(crate) user_role_repository: Arc<UR>,
    pub(crate) role_repository: Arc<RO>,
    pub(crate) client_repository: Arc<C>,
    pub(crate) webhook_repository: Arc<W>,
    pub(crate) identity_provider_repository: Arc<I>,
    pub(crate) client_scope_repository: Arc<CS>,
    pub(crate) protocol_mapper_repository: Arc<PM>,
    pub(crate) client_scope_mapping_repository: Arc<CSM>,
    pub(crate) redirect_uri_repository: Arc<RU>,
    pub(crate) security_event_repository: Arc<SE>,

    pub(crate) policy: Arc<FerriskeyPolicy<U, C, UR>>,

    /// Public origin of the admin console, used to seed its callback redirect URI.
    pub(crate) webapp_url: String,
}

impl<R, U, C, UR, RO, W, I, CS, PM, CSM, RU, SE>
    RealmServiceImpl<R, U, C, UR, RO, W, I, CS, PM, CSM, RU, SE>
where
    R: RealmRepository,
    U: UserRepository,
    C: ClientRepository,
    UR: UserRoleRepository,
    RO: RoleRepository,
    W: WebhookRepository,
    I: IdentityProviderRepository,
    CS: ClientScopeRepository,
    PM: ProtocolMapperRepository,
    CSM: ClientScopeMappingRepository,
    RU: RedirectUriRepository,
    SE: SecurityEventRepository,
{
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        realm_repository: Arc<R>,
        user_repository: Arc<U>,
        user_role_repository: Arc<UR>,
        role_repository: Arc<RO>,
        client_repository: Arc<C>,
        webhook_repository: Arc<W>,
        identity_provider_repository: Arc<I>,
        client_scope_repository: Arc<CS>,
        protocol_mapper_repository: Arc<PM>,
        client_scope_mapping_repository: Arc<CSM>,
        redirect_uri_repository: Arc<RU>,
        security_event_repository: Arc<SE>,
        policy: Arc<FerriskeyPolicy<U, C, UR>>,
        webapp_url: String,
    ) -> Self {
        Self {
            webapp_url,
            realm_repository,
            user_repository,
            user_role_repository,
            role_repository,
            client_repository,
            webhook_repository,
            identity_provider_repository,
            client_scope_repository,
            protocol_mapper_repository,
            client_scope_mapping_repository,
            redirect_uri_repository,
            security_event_repository,
            policy,
        }
    }

    async fn record_certificate_rules(
        &self,
        identity: &Identity,
        realm_id: RealmId,
        (before, after): (CertificateRules, CertificateRules),
    ) {
        if before == after {
            return;
        }
        let details = |rules: CertificateRules| {
            json!({
                "require_client_certificate_authentication": rules.certificate_authentication,
                "require_certificate_bound_access_tokens": rules.bound_access_tokens,
            })
        };
        let event = SecurityEvent::new(
            realm_id,
            SecurityEventType::RealmConfigChanged,
            EventStatus::Success,
            identity.id(),
        )
        .with_target(REALM_TARGET.to_string(), realm_id.into(), None)
        .with_details(json!({ "before": details(before), "after": details(after) }));

        if let Err(error) = self.security_event_repository.store_event(event).await {
            error!(realm.id = %Uuid::from(realm_id), %error, "could not record a certificate rule change");
        }
    }

    async fn seed_default_scopes_for_client(
        &self,
        realm_id: RealmId,
        client_id: uuid::Uuid,
    ) -> Result<(), CoreError> {
        let scopes = vec![
            ("openid", true, vec![]),
            (
                "profile",
                true,
                vec![
                    (
                        "given_name",
                        "oidc-usermodel-property-mapper",
                        json!({
                            "user.attribute": "firstName",
                            "claim.name": "given_name",
                            "access.token.claim": "true",
                            "id.token.claim": "true"
                        }),
                    ),
                    (
                        "family_name",
                        "oidc-usermodel-property-mapper",
                        json!({
                            "user.attribute": "lastName",
                            "claim.name": "family_name",
                            "access.token.claim": "true",
                            "id.token.claim": "true"
                        }),
                    ),
                    (
                        "preferred_username",
                        "oidc-usermodel-property-mapper",
                        json!({
                            "user.attribute": "username",
                            "claim.name": "preferred_username",
                            "access.token.claim": "true",
                            "id.token.claim": "true"
                        }),
                    ),
                ],
            ),
            (
                "email",
                true,
                vec![
                    (
                        "email",
                        "oidc-usermodel-property-mapper",
                        json!({
                            "user.attribute": "email",
                            "claim.name": "email",
                            "access.token.claim": "true",
                            "id.token.claim": "true"
                        }),
                    ),
                    (
                        "email_verified",
                        "oidc-usermodel-property-mapper",
                        json!({
                            "user.attribute": "emailVerified",
                            "claim.name": "email_verified",
                            "jsonType.label": "boolean",
                            "access.token.claim": "true",
                            "id.token.claim": "true"
                        }),
                    ),
                ],
            ),
            (
                "roles",
                true,
                vec![(
                    "realm_access",
                    "oidc-usermodel-realm-role-mapper",
                    json!({
                        "claim.name": "realm_access.roles",
                        "access.token.claim": "true",
                        "id.token.claim": "true"
                    }),
                )],
            ),
            // Organization context: both mappers write into the `organizations` claim (deep-merged) —
            // membership contributes id/name/alias, the role mapper contributes roles/clients.
            // Mirrors `SeedOrganizationScope` (application::migrate::m0002) for existing realms.
            (
                "organization",
                true,
                vec![
                    (
                        "organizations",
                        "oidc-organization-membership-mapper",
                        json!({
                            "claim.name": "organizations",
                            "access.token.claim": "true",
                            "id.token.claim": "true"
                        }),
                    ),
                    (
                        "organization_roles",
                        "oidc-organization-role-mapper",
                        json!({
                            "claim.name": "organizations",
                            "access.token.claim": "true",
                            "id.token.claim": "true"
                        }),
                    ),
                ],
            ),
            ("offline_access", false, vec![]),
            (
                "phone",
                false,
                vec![(
                    "phone_number",
                    "oidc-usermodel-attribute-mapper",
                    json!({
                        "user.attribute": "phone_number",
                        "claim.name": "phone_number",
                        "access.token.claim": "true",
                        "id.token.claim": "true"
                    }),
                )],
            ),
            (
                "address",
                false,
                vec![(
                    "address",
                    "oidc-usermodel-attribute-mapper",
                    json!({
                        "user.attribute": "address",
                        "claim.name": "address",
                        "access.token.claim": "true",
                        "id.token.claim": "true"
                    }),
                )],
            ),
        ];

        for (name, is_default, mappers) in scopes {
            let scope = self
                .client_scope_repository
                .create(CreateClientScopeRequest {
                    realm_id,
                    name: name.to_string(),
                    description: None,
                    protocol: "openid-connect".to_string(),
                    is_default,
                    dynamic_registration_allowed: false,
                })
                .await?;

            self.client_scope_mapping_repository
                .assign_scope_to_client(client_id, scope.id, is_default, !is_default)
                .await?;

            for (mapper_name, mapper_type, config) in mappers {
                self.protocol_mapper_repository
                    .create(CreateProtocolMapperRequest {
                        client_scope_id: scope.id,
                        name: mapper_name.to_string(),
                        mapper_type: mapper_type.to_string(),
                        config,
                    })
                    .await?;
            }
        }

        Ok(())
    }
}

impl<R, U, C, UR, RO, W, I, CS, PM, CSM, RU, SE> RealmService
    for RealmServiceImpl<R, U, C, UR, RO, W, I, CS, PM, CSM, RU, SE>
where
    R: RealmRepository,
    C: ClientRepository,
    U: UserRepository,
    RO: RoleRepository,
    UR: UserRoleRepository,
    W: WebhookRepository,
    I: IdentityProviderRepository,
    CS: ClientScopeRepository,
    PM: ProtocolMapperRepository,
    CSM: ClientScopeMappingRepository,
    RU: RedirectUriRepository,
    SE: SecurityEventRepository,
{
    #[instrument(
        skip(self, identity, input),
        fields(
            identity.id = %identity.id(),
            identity.kind = %identity.kind(),
            realm.name = %input.realm_name,
        )
    )]
    async fn create_realm(
        &self,
        identity: Identity,
        input: CreateRealmInput,
    ) -> Result<Realm, CoreError> {
        let master_scope = RealmScope::resolve(self.realm_repository.as_ref(), "master").await?;

        let realm_master_id = master_scope.id();
        ensure_policy(
            self.policy
                .can_create_realm(&identity, master_scope.realm())
                .await,
            "insufficient permissions",
        )?;

        let realm = self
            .realm_repository
            .create_realm(input.realm_name, input.display_name)
            .await?;
        self.realm_repository
            .create_realm_settings(realm.id, "RS256".to_string())
            .await?;

        let name = format!("{}-realm", realm.name);

        // Deployments that ran an older version may still hold a mirror client
        // orphaned by a realm deletion. Its name is reserved for the realm we
        // have just created, so the leftover is removed rather than reused: the
        // stale `{realm}-realm` role would otherwise hand its old holders
        // ManageRealm over a realm they were never granted.
        match self
            .client_repository
            .get_by_client_id(name.clone(), realm_master_id)
            .await
        {
            Ok(orphan) => {
                let orphan = orphan.in_realm(&master_scope)?;
                tracing::warn!(
                    client.id = %orphan.get().id,
                    client.client_id = %name,
                    "removing a mirror client orphaned by an earlier realm deletion"
                );
                self.client_repository.delete_by_id(&orphan).await?;
            }
            Err(CoreError::NotFound) => {}
            Err(e) => return Err(e),
        }

        let client = self
            .client_repository
            .create_client(CreateClientRequest::create_realm_system_client(
                realm_master_id,
                name.clone(),
            ))
            .await?;

        let role = self
            .role_repository
            .create(CreateRoleRequest {
                client_id: Some(client.id),
                description: None,
                name,
                permissions: vec![Permissions::ManageRealm.name()],
                realm_id: realm_master_id,
            })
            .await?;

        let user = match identity {
            Identity::User(u) => u,
            Identity::Client(c) => self
                .user_repository
                .get_by_client_id(c.id)
                .await?
                .across_realms(),
        };

        self.user_role_repository
            .assign_role(user.id, role.id)
            .await?;

        // Clients in the new realm
        self.client_repository
            .create_client(CreateClientRequest {
                id: None,
                client_id: "admin-cli".to_string(),
                client_type: ClientType::Public,
                direct_access_grants_enabled: true,
                oauth_device_code_grant_enabled: false,
                token_exchange_enabled: false,
                enabled: true,
                name: "admin-cli".to_string(),
                protocol: AuthProtocol::OpenIdConnect,
                public_client: true,
                realm_id: realm.id,
                secret: None,
                service_account_enabled: false,
                require_pkce: false,
                consent_required: false,
                registration_source:
                    crate::domain::client::entities::ClientRegistrationSource::Admin,
                auth: ferriskey_domain::client::entities::auth_method::ClientAuthSettings::default_for(true),
                tls_client_certificate_bound_access_tokens: false,
            })
            .await?;

        let account_client = self
            .client_repository
            .create_client(CreateClientRequest {
                id: None,
                client_id: "ferriskey-account".to_string(),
                client_type: ClientType::Public,
                direct_access_grants_enabled: false,
                oauth_device_code_grant_enabled: false,
                token_exchange_enabled: false,
                enabled: true,
                name: "ferriskey-account".to_string(),
                protocol: AuthProtocol::OpenIdConnect,
                public_client: true,
                realm_id: realm.id,
                secret: None,
                service_account_enabled: false,
                require_pkce: false,
                consent_required: false,
                registration_source:
                    crate::domain::client::entities::ClientRegistrationSource::Admin,
                auth: ferriskey_domain::client::entities::auth_method::ClientAuthSettings::default_for(true),
                tls_client_certificate_bound_access_tokens: false,
            })
            .await?;

        self.seed_default_scopes_for_client(realm.id, account_client.id)
            .await?;

        // Create the security-admin-console client for this realm so that the
        // FerrisKey webapp can initiate the OAuth flow for this realm.
        //
        // It is a browser SPA: it cannot keep a secret, so it is a public client
        // and relies on PKCE to bind authorization codes to the browser that
        // started the flow.
        let console_client = self
            .client_repository
            .create_client(CreateClientRequest {
                id: None,
                client_id: "security-admin-console".to_string(),
                client_type: ClientType::Public,
                direct_access_grants_enabled: false,
                oauth_device_code_grant_enabled: false,
                token_exchange_enabled: false,
                enabled: true,
                name: "security-admin-console".to_string(),
                protocol: AuthProtocol::OpenIdConnect,
                public_client: true,
                realm_id: realm.id,
                secret: None,
                service_account_enabled: false,
                require_pkce: true,
                consent_required: false,
                registration_source:
                    crate::domain::client::entities::ClientRegistrationSource::Admin,
                auth: ferriskey_domain::client::entities::auth_method::ClientAuthSettings::default_for(true),
                tls_client_certificate_bound_access_tokens: false,
            })
            .await?;

        // The console's callback URL is fully determined by the deployment origin and
        // the realm name, so it is registered as an exact URI. Anything broader would
        // let an authorization code be redirected off-origin (FK-002).
        let callback_uri = console_callback_uri(&self.webapp_url, &realm.name);

        if let Err(e) = self
            .redirect_uri_repository
            .create_redirect_uri(console_client.id, callback_uri.clone(), true)
            .await
        {
            tracing::error!(
                "Failed to create redirect URI '{}' for security-admin-console in realm '{}': {}",
                callback_uri,
                realm.name,
                e
            );
        }

        Ok(realm)
    }

    async fn seed_default_scopes(&self, realm_id: RealmId) -> Result<(), CoreError> {
        let account_client = self
            .client_repository
            .get_by_client_id("ferriskey-account".to_string(), realm_id)
            .await?
            .across_realms();

        self.seed_default_scopes_for_client(realm_id, account_client.id)
            .await
    }

    #[instrument(
        skip(self, identity, input),
        fields(
            identity.id = %identity.id(),
            identity.kind = %identity.kind(),
            realm.name = %input.realm_name,
        )
    )]
    async fn create_realm_with_user(
        &self,
        identity: Identity,
        input: CreateRealmWithUserInput,
    ) -> Result<Realm, CoreError> {
        let realm = self
            .create_realm(
                identity.clone(),
                CreateRealmInput {
                    realm_name: input.realm_name.clone(),
                    display_name: None,
                },
            )
            .await?;

        let user = match identity {
            Identity::User(user) => user,
            Identity::Client(client) => self
                .user_repository
                .get_by_client_id(client.id)
                .await?
                .across_realms(),
        };

        let master_scope = RealmScope::resolve(self.realm_repository.as_ref(), "master").await?;

        let client_id = format!("{}-realm", input.realm_name);
        let client = self
            .client_repository
            .create_client(CreateClientRequest {
                id: None,
                realm_id: master_scope.id(),
                name: client_id.clone(),
                client_id,
                secret: Some(generate_random_string()),
                enabled: true,
                protocol: AuthProtocol::OpenIdConnect,
                public_client: true,
                service_account_enabled: false,
                direct_access_grants_enabled: false,
                oauth_device_code_grant_enabled: false,
                token_exchange_enabled: false,
                client_type: ClientType::Public,
                require_pkce: false,
                consent_required: false,
                registration_source:
                    crate::domain::client::entities::ClientRegistrationSource::Admin,
                auth: ferriskey_domain::client::entities::auth_method::ClientAuthSettings::default_for(true),
                tls_client_certificate_bound_access_tokens: false,
            })
            .await?;

        // Create role for client
        let permissions = Permissions::to_names(&[
            Permissions::ManageRealm,
            Permissions::ManageClients,
            Permissions::ManageRoles,
            Permissions::ManageUsers,
        ]);

        let role = self
            .role_repository
            .create(CreateRoleRequest {
                client_id: Some(client.id),
                name: format!("{}-realm-admin", input.realm_name),
                permissions,
                realm_id: master_scope.id(),
                description: Some(format!("role for manage realm {}", input.realm_name)),
            })
            .await?;

        self.user_role_repository
            .assign_role(user.id, role.id)
            .await?;

        Ok(realm)
    }

    #[instrument(
        skip(self, identity, input),
        fields(
            identity.id = %identity.id(),
            identity.kind = %identity.kind(),
            realm.name = %input.realm_name,
        )
    )]
    async fn delete_realm(
        &self,
        identity: Identity,
        input: DeleteRealmInput,
    ) -> Result<(), CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;
        let realm = scope.realm().clone();

        let master_scope = RealmScope::resolve(self.realm_repository.as_ref(), "master").await?;

        if !realm.can_delete() {
            return Err(CoreError::CannotDeleteMasterRealm);
        }

        let realm_id = realm.id;

        ensure_policy(
            self.policy.can_delete_realm(&identity, &realm).await,
            "insufficient permissions",
        )?;

        // The mirror client lives in `master`, not in the realm being removed,
        // so it has to be deleted under master's id. Deleting it first keeps a
        // failure here from leaving a realm that is already gone: the two
        // deletions span separate repositories, so this ordering is the only
        // atomicity available.
        //
        // A missing mirror client is tolerated rather than propagated: the
        // realm row is what the caller asked to remove, and answering an error
        // for a client that is already absent would report a failure for an
        // operation that has nothing left to do.
        match self
            .client_repository
            .get_by_client_id(format!("{}-realm", input.realm_name), master_scope.id())
            .await
        {
            Ok(client) => {
                // Deleting the client cascades to the `{realm}-realm` role and
                // to every assignment of it.
                let client = client.in_realm(&master_scope)?;
                self.client_repository.delete_by_id(&client).await?;
            }
            Err(CoreError::NotFound) => {
                tracing::warn!(
                    realm.name = %input.realm_name,
                    "no mirror client found in master for the realm being deleted"
                );
            }
            Err(e) => return Err(e),
        }

        // Notify before the realm disappears: the subscriptions being notified
        // belong to it.
        self.webhook_repository
            .notify(
                realm_id,
                WebhookPayload::new(WebhookTrigger::RealmDeleted, realm_id.into(), Some(realm)),
            )
            .await?;

        self.realm_repository
            .delete_by_name(&input.realm_name)
            .await?;

        Ok(())
    }

    #[instrument(
        skip(self, identity, input),
        fields(
            identity.id = %identity.id(),
            identity.kind = %identity.kind(),
            realm.name = %input.realm_name,
        )
    )]
    async fn get_realm_by_name(
        &self,
        identity: Identity,
        input: GetRealmInput,
    ) -> Result<Realm, CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name)
            .await
            .map_err(|_| CoreError::InvalidRealm)?;
        let realm = scope.realm().clone();

        ensure_policy(
            self.policy.can_view_realm(&identity, scope.realm()).await,
            "insufficient permissions",
        )?;

        Ok(realm)
    }

    #[instrument(
        skip(self, identity, input),
        fields(
            identity.id = %identity.id(),
            identity.kind = %identity.kind(),
            realm.name = %input.realm_name,
        )
    )]
    async fn get_realm_setting_by_name(
        &self,
        identity: Identity,
        input: GetRealmSettingInput,
    ) -> Result<RealmSetting, CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;

        ensure_policy(
            self.policy.can_view_realm(&identity, scope.realm()).await,
            "insufficient permissions",
        )?;

        let realm_setting = self
            .realm_repository
            .get_realm_settings(scope.id())
            .await?
            .ok_or(CoreError::NotFound)?;

        Ok(realm_setting)
    }

    #[instrument(
        skip(self, identity),
        fields(
            identity.id = %identity.id(),
            identity.kind = %identity.kind(),
        )
    )]
    async fn list_user_realms(
        &self,
        identity: Identity,
        request: PageRequest<RealmFilter, RealmSortField>,
    ) -> Result<Page<Realm>, CoreError> {
        let user = match identity {
            Identity::User(user) => user,
            Identity::Client(client) => self
                .user_repository
                .get_by_client_id(client.id)
                .await?
                .across_realms(),
        };

        let realm = user.realm.as_ref().ok_or(CoreError::InternalServerError)?;
        RealmScope::resolve(self.realm_repository.as_ref(), &realm.name).await?;

        let user_roles = self.user_role_repository.get_user_roles(user.id).await?;
        let realms = self.realm_repository.fetch_realm().await?;
        let accessible = accessible_realm_ids(realm, &realms, &user_roles);

        self.realm_repository.list(&accessible, &request).await
    }

    #[instrument(
        skip(self, identity, input),
        fields(
            identity.id = %identity.id(),
            identity.kind = %identity.kind(),
            realm.name = %input.realm_name,
        )
    )]
    async fn update_realm(
        &self,
        identity: Identity,
        input: UpdateRealmInput,
    ) -> Result<Realm, CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;

        let realm_id = scope.id();
        ensure_policy(
            self.policy.can_update_realm(&identity, scope.realm()).await,
            "insufficient permissions",
        )?;

        let realm = self
            .realm_repository
            .update_realm(input.realm_name, input.name, input.display_name)
            .await?;

        self.webhook_repository
            .notify(
                realm_id,
                WebhookPayload::new(
                    WebhookTrigger::RealmUpdated,
                    realm_id.into(),
                    Some(realm.clone()),
                ),
            )
            .await?;

        Ok(realm)
    }

    #[instrument(
        skip(self, identity, input),
        fields(
            identity.id = %identity.id(),
            identity.kind = %identity.kind(),
            realm.name = %input.realm_name,
        )
    )]
    async fn update_realm_setting(
        &self,
        identity: Identity,
        input: UpdateRealmSettingInput,
    ) -> Result<Realm, CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;
        let mut realm = scope.realm().clone();

        ensure_policy(
            self.policy.can_update_realm(&identity, scope.realm()).await,
            "insufficient permissions",
        )?;

        if input.password_login_enabled == Some(false) {
            let enabled_idps = self
                .identity_provider_repository
                .list_identity_providers_by_realm(scope.id(), Some(true))
                .await?;
            let has_usable_idp = enabled_idps.iter().any(|idp| {
                !idp.link_only
                    && crate::domain::abyss::identity_provider::broker::OAuthProviderConfig::try_from(
                        idp.config.clone(),
                    )
                    .is_ok_and(|cfg| cfg.is_usable())
            });
            if !has_usable_idp {
                return Err(CoreError::PasswordLoginRequiresIdentityProvider);
            }
        }

        if let Some(Some(exempt_role_id)) = input.password_login_exempt_role_id {
            let role = self
                .role_repository
                .get_by_id(exempt_role_id)
                .await?
                .ok_or(CoreError::InvalidPasswordLoginExemptRole)?;
            if role.in_realm(&scope).is_err() {
                return Err(CoreError::InvalidPasswordLoginExemptRole);
            }
        }

        let RealmSettingUpdate {
            before,
            after: realm_setting,
        } = self
            .realm_repository
            .update_realm_setting(
                scope.id(),
                input.algorithm,
                input.user_registration_enabled,
                input.forgot_password_enabled,
                input.remember_me_enabled,
                input.magic_link_enabled,
                input.magic_link_ttl,
                input.passkey_enabled,
                input.compass_enabled,
                input.access_token_lifetime,
                input.refresh_token_lifetime,
                input.id_token_lifetime,
                input.temporary_token_lifetime,
                input.reset_password_template_id,
                input.magic_link_template_id,
                input.email_verification_template_id,
                input.email_verification_enabled,
                input.email_verification_ttl_hours,
                input.lockout_threshold,
                input.lockout_duration_seconds,
                input.login_aliases,
                input.locales,
                input.seawatch_pii_mode,
                input.seawatch_pseudo_key,
                input.require_mfa,
                input.edit_username_enabled,
                input.webhook_retry_max_attempts,
                input.webhook_retry_base_delay_ms,
                input.webhook_retry_max_delay_ms,
                input.webhook_retry_max_total_delay_ms,
                input.cimd_enabled,
                input.dcr_enabled,
                input.cimd_allowed_hosts,
                input.allowed_resources,
                input.account_chooser_enabled,
                input.account_chooser_show_email,
                input.require_pushed_authorization_requests,
                input.require_client_certificate_authentication,
                input.require_certificate_bound_access_tokens,
                input.acr_loa_map,
                input.password_login_enabled,
                input.password_login_exempt_role_id,
            )
            .await?;
        self.record_certificate_rules(
            &identity,
            scope.id(),
            (
                CertificateRules::from(&before),
                CertificateRules::from(&realm_setting),
            ),
        )
        .await;

        self.webhook_repository
            .notify(
                realm.id,
                WebhookPayload::new(
                    WebhookTrigger::RealmSettingsUpdated,
                    realm.id.into(),
                    Some(realm_setting.clone()),
                ),
            )
            .await?;

        realm.settings = Some(realm_setting);

        Ok(realm)
    }

    #[instrument(
        skip(self, realm_name),
        fields(
            realm.name = %realm_name,
        )
    )]
    async fn get_login_settings(&self, realm_name: String) -> Result<RealmLoginSetting, CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &realm_name).await?;
        let realm = scope.realm().clone();

        let mut settings: RealmLoginSetting = self
            .realm_repository
            .get_realm_settings(scope.id())
            .await?
            .ok_or(CoreError::NotFound)?
            .into();

        let idp: Vec<IdentityProviderPresentation> = self
            .identity_provider_repository
            .list_identity_providers_by_realm(scope.id(), Some(true))
            .await?
            .into_iter()
            .map(|i| IdentityProviderPresentation::new(i, &realm.name))
            .collect();

        settings.name = realm.name.clone();
        settings.display_name = realm.display_name.clone();
        settings.identity_providers = idp;

        Ok(settings)
    }

    async fn get_authorization_server_settings(
        &self,
        realm_name: String,
    ) -> Result<AuthorizationServerSettings, CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &realm_name).await?;

        let settings = self
            .realm_repository
            .get_realm_settings(scope.id())
            .await?
            .ok_or(CoreError::NotFound)?;

        let mut scopes_supported: Vec<String> = self
            .client_scope_repository
            .find_by_realm_id(scope.id())
            .await?
            .into_iter()
            .map(|client_scope| client_scope.name)
            .collect();
        scopes_supported.sort();

        Ok(AuthorizationServerSettings {
            cimd_enabled: settings.cimd_enabled,
            dcr_enabled: settings.dcr_enabled,
            require_pushed_authorization_requests: settings.require_pushed_authorization_requests,
            scopes_supported,
            acr_values_supported: settings.acr_loa_map.supported_values(),
        })
    }
}

#[derive(Clone, Debug)]
pub struct MailServiceImpl<R, U, C, UR, SC>
where
    R: RealmRepository,
    U: UserRepository,
    C: ClientRepository,
    UR: UserRoleRepository,
    SC: SmtpConfigRepository,
{
    pub(crate) realm_repository: Arc<R>,
    pub(crate) smtp_config_repository: Arc<SC>,
    pub(crate) policy: Arc<FerriskeyPolicy<U, C, UR>>,
}

impl<R, U, C, UR, SC> MailServiceImpl<R, U, C, UR, SC>
where
    R: RealmRepository,
    U: UserRepository,
    C: ClientRepository,
    UR: UserRoleRepository,
    SC: SmtpConfigRepository,
{
    pub fn new(
        realm_repository: Arc<R>,
        smtp_config_repository: Arc<SC>,
        policy: Arc<FerriskeyPolicy<U, C, UR>>,
    ) -> Self {
        Self {
            realm_repository,
            smtp_config_repository,
            policy,
        }
    }
}

impl<R, U, C, UR, SC> MailService for MailServiceImpl<R, U, C, UR, SC>
where
    R: RealmRepository,
    U: UserRepository,
    C: ClientRepository,
    UR: UserRoleRepository,
    SC: SmtpConfigRepository,
{
    #[instrument(
        skip(self, identity, input),
        fields(
            identity.id = %identity.id(),
            identity.kind = %identity.kind(),
            realm.name = %input.realm_name,
        )
    )]
    async fn get_smtp_config(
        &self,
        identity: Identity,
        input: GetSmtpConfigInput,
    ) -> Result<SmtpConfig, CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;

        ensure_policy(
            self.policy.can_view_realm(&identity, scope.realm()).await,
            "view realm settings",
        )?;

        self.smtp_config_repository
            .get_by_realm_id(scope.id())
            .await?
            .ok_or(CoreError::NotFound)
    }

    #[instrument(
        skip(self, identity, input),
        fields(
            identity.id = %identity.id(),
            identity.kind = %identity.kind(),
            realm.name = %input.realm_name,
        )
    )]
    async fn upsert_smtp_config(
        &self,
        identity: Identity,
        input: UpsertSmtpConfigInput,
    ) -> Result<SmtpConfig, CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;

        ensure_policy(
            self.policy.can_update_realm(&identity, scope.realm()).await,
            "update realm SMTP config",
        )?;

        let config = SmtpConfig {
            id: uuid::Uuid::nil(),
            realm_id: scope.id().into(),
            host: input.host,
            port: input.port,
            username: input.username,
            password: input.password,
            from_email: input.from_email,
            from_name: input.from_name,
            encryption: input
                .encryption
                .parse()
                .expect("invariant: SmtpEncryption FromStr is infallible"),
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        };

        self.smtp_config_repository.upsert(&config).await
    }

    #[instrument(
        skip(self, identity, input),
        fields(
            identity.id = %identity.id(),
            identity.kind = %identity.kind(),
            realm.name = %input.realm_name,
        )
    )]
    async fn delete_smtp_config(
        &self,
        identity: Identity,
        input: DeleteSmtpConfigInput,
    ) -> Result<(), CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;

        ensure_policy(
            self.policy.can_update_realm(&identity, scope.realm()).await,
            "delete realm SMTP config",
        )?;

        self.smtp_config_repository
            .delete_by_realm_id(scope.id())
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::aegis::mocks::{
        MockClientScopeMappingRepository, MockClientScopeRepository, MockProtocolMapperRepository,
    };
    use crate::domain::realm::entities::Unscoped;
    use crate::domain::{
        abyss::identity_provider::ports::MockIdentityProviderRepository,
        client::ports::{MockClientRepository, MockRedirectUriRepository},
        common::{
            pagination::{Page, PageRequest},
            services::tests::{create_test_realm_with_name, create_test_user_identity_with_realm},
        },
        realm::{
            entities::{RealmFilter, RealmId, RealmSortField},
            ports::MockRealmRepository,
        },
        role::ports::MockRoleRepository,
        seawatch::ports::MockSecurityEventRepository,
        user::ports::{MockUserRepository, MockUserRoleRepository},
        webhook::ports::MockWebhookRepository,
    };
    use ferriskey_aegis::entities::{ClientScope, ClientScopeMapping, ProtocolMapper, ScopeType};

    struct RealmServiceTestBuilder {
        realm_repo: Arc<MockRealmRepository>,
        role_repo: Arc<MockRoleRepository>,
        webhook_repo: Arc<MockWebhookRepository>,
        user_role_repo: Arc<MockUserRoleRepository>,
        client_repo: Arc<MockClientRepository>,
        user_repo: Arc<MockUserRepository>,
        identity_provider: Arc<MockIdentityProviderRepository>,
        client_scope_repo: Arc<MockClientScopeRepository>,
        protocol_mapper_repo: Arc<MockProtocolMapperRepository>,
        client_scope_mapping_repo: Arc<MockClientScopeMappingRepository>,
        redirect_uri_repo: Arc<MockRedirectUriRepository>,
        security_event_repo: Arc<MockSecurityEventRepository>,
    }

    impl RealmServiceTestBuilder {
        pub fn new() -> Self {
            let realm_repo = Arc::new(MockRealmRepository::new());
            let role_repo = Arc::new(MockRoleRepository::new());
            let webhook_repo = Arc::new(MockWebhookRepository::new());
            let user_role_repo = Arc::new(MockUserRoleRepository::new());
            let client_repo = Arc::new(MockClientRepository::new());
            let user_repo = Arc::new(MockUserRepository::new());
            let identity_provider = Arc::new(MockIdentityProviderRepository::new());
            let client_scope_repo = Arc::new(MockClientScopeRepository::new());
            let protocol_mapper_repo = Arc::new(MockProtocolMapperRepository::new());
            let client_scope_mapping_repo = Arc::new(MockClientScopeMappingRepository::new());
            let redirect_uri_repo = Arc::new(MockRedirectUriRepository::new());
            let security_event_repo = Arc::new(MockSecurityEventRepository::new());

            Self {
                realm_repo,
                role_repo,
                webhook_repo,
                user_role_repo,
                client_repo,
                user_repo,
                identity_provider,
                client_scope_repo,
                protocol_mapper_repo,
                client_scope_mapping_repo,
                redirect_uri_repo,
                security_event_repo,
            }
        }

        fn with_master_realm(mut self, master_realm: Realm) -> Self {
            Arc::get_mut(&mut self.realm_repo)
                .unwrap()
                .expect_get_by_name()
                .with(mockall::predicate::eq("master"))
                .times(1)
                .return_once(move |_| Box::pin(async move { Ok(Some(master_realm)) }));
            self
        }

        fn with_master_realm_twice(mut self, master_realm: Realm) -> Self {
            let master_realm_clone = master_realm.clone();
            Arc::get_mut(&mut self.realm_repo)
                .unwrap()
                .expect_get_by_name()
                .with(mockall::predicate::eq("master"))
                .times(2)
                .returning(move |_| {
                    let realm = master_realm_clone.clone();
                    Box::pin(async move { Ok(Some(realm)) })
                });
            self
        }

        fn with_created_realm(mut self, realm_name: String, new_realm: Realm) -> Self {
            Arc::get_mut(&mut self.realm_repo)
                .unwrap()
                .expect_create_realm()
                .with(
                    mockall::predicate::eq(realm_name),
                    mockall::predicate::always(),
                )
                .times(1)
                .return_once(move |_, _| Box::pin(async move { Ok(new_realm) }));
            self
        }

        fn with_user_permissions(
            mut self,
            user_id: uuid::Uuid,
            roles: Vec<crate::domain::role::entities::Role>,
        ) -> Self {
            Arc::get_mut(&mut self.user_role_repo)
                .unwrap()
                .expect_get_user_roles()
                .with(mockall::predicate::eq(user_id))
                .times(1)
                .return_once(move |_| Box::pin(async move { Ok(roles) }));
            self
        }

        fn with_realm_settings(mut self, realm_id: RealmId) -> Self {
            Arc::get_mut(&mut self.realm_repo)
                .unwrap()
                .expect_create_realm_settings()
                .with(
                    mockall::predicate::eq(realm_id),
                    mockall::predicate::eq("RS256".to_string()),
                )
                .times(1)
                .return_once(move |realm_id, algorithm| {
                    Box::pin(async move { Ok(RealmSetting::new(realm_id, Some(algorithm))) })
                });
            self
        }

        /// The common case: no leftover mirror client sits in master under the
        /// name the realm being created is about to claim.
        fn with_no_orphan_mirror_client(mut self) -> Self {
            Arc::get_mut(&mut self.client_repo)
                .unwrap()
                .expect_get_by_client_id()
                .withf(|client_id, _| client_id.ends_with("-realm") && client_id != "master-realm")
                .times(1)
                .return_once(|_, _| Box::pin(async move { Err(CoreError::NotFound) }));
            self
        }

        fn with_master_mirror_client_lookup(mut self) -> Self {
            Arc::get_mut(&mut self.client_repo)
                .unwrap()
                .expect_get_by_client_id()
                .withf(|client_id, _| client_id == "master-realm")
                .returning(|_, _| Box::pin(async move { Err(CoreError::NotFound) }));
            self
        }

        fn with_system_client(mut self, master_realm_id: RealmId) -> Self {
            Arc::get_mut(&mut self.client_repo)
                .unwrap()
                .expect_create_client()
                .withf(move |req| {
                    // Vérifier que c'est le client système
                    req.name.contains("-realm") && req.realm_id == master_realm_id
                })
                .times(1)
                .return_once(move |req| {
                    Box::pin(async move {
                        Ok(crate::domain::client::entities::Client::new(
                            crate::domain::client::entities::ClientConfig {
                                realm_id: req.realm_id,
                                name: req.name.clone(),
                                client_id: req.client_id.clone(),
                                secret: req.secret.clone(),
                                enabled: true,
                                protocol: req.protocol,
                                public_client: req.public_client,
                                service_account_enabled: req.service_account_enabled,
                                client_type: req.client_type.clone(),
                                direct_access_grants_enabled: Some(
                                    req.direct_access_grants_enabled,
                                ),
                                oauth_device_code_grant_enabled: Some(
                                    req.oauth_device_code_grant_enabled,
                                ),
                                token_exchange_enabled: Some(req.token_exchange_enabled),
                                access_token_lifetime: None,
                                refresh_token_lifetime: None,
                                id_token_lifetime: None,
                                temporary_token_lifetime: None,
                            },
                        ))
                    })
                });
            self
        }

        fn with_admin_cli_client(mut self, new_realm_id: RealmId) -> Self {
            Arc::get_mut(&mut self.client_repo)
                .unwrap()
                .expect_create_client()
                .withf(move |req| req.client_id == "admin-cli" && req.realm_id == new_realm_id)
                .times(1)
                .return_once(move |req| {
                    Box::pin(async move {
                        Ok(crate::domain::client::entities::Client::new(
                            crate::domain::client::entities::ClientConfig {
                                realm_id: req.realm_id,
                                name: req.name.clone(),
                                client_id: req.client_id.clone(),
                                secret: None,
                                enabled: true,
                                protocol: req.protocol,
                                public_client: true,
                                service_account_enabled: false,
                                client_type: req.client_type.clone(),
                                direct_access_grants_enabled: Some(true),
                                oauth_device_code_grant_enabled: Some(true),
                                token_exchange_enabled: None,
                                access_token_lifetime: None,
                                refresh_token_lifetime: None,
                                id_token_lifetime: None,
                                temporary_token_lifetime: None,
                            },
                        ))
                    })
                });
            self
        }

        fn with_ferriskey_account_client(mut self, new_realm_id: RealmId) -> Self {
            Arc::get_mut(&mut self.client_repo)
                .unwrap()
                .expect_create_client()
                .withf(move |req| {
                    req.client_id == "ferriskey-account" && req.realm_id == new_realm_id
                })
                .times(1)
                .return_once(move |req| {
                    Box::pin(async move {
                        Ok(crate::domain::client::entities::Client::new(
                            crate::domain::client::entities::ClientConfig {
                                realm_id: req.realm_id,
                                name: req.name.clone(),
                                client_id: req.client_id.clone(),
                                secret: None,
                                enabled: true,
                                protocol: req.protocol,
                                public_client: true,
                                service_account_enabled: false,
                                client_type: req.client_type.clone(),
                                direct_access_grants_enabled: Some(false),
                                oauth_device_code_grant_enabled: Some(false),
                                token_exchange_enabled: None,
                                access_token_lifetime: None,
                                refresh_token_lifetime: None,
                                id_token_lifetime: None,
                                temporary_token_lifetime: None,
                            },
                        ))
                    })
                });
            self
        }

        fn with_security_admin_console_client(mut self, new_realm_id: RealmId) -> Self {
            Arc::get_mut(&mut self.client_repo)
                .unwrap()
                .expect_create_client()
                .withf(move |req| {
                    req.client_id == "security-admin-console" && req.realm_id == new_realm_id
                })
                .times(1)
                .return_once(move |req| {
                    Box::pin(async move {
                        Ok(crate::domain::client::entities::Client::new(
                            crate::domain::client::entities::ClientConfig {
                                realm_id: req.realm_id,
                                name: req.name.clone(),
                                client_id: req.client_id.clone(),
                                secret: req.secret.clone(),
                                enabled: true,
                                protocol: req.protocol,
                                public_client: false,
                                service_account_enabled: false,
                                client_type: req.client_type.clone(),
                                direct_access_grants_enabled: Some(false),
                                oauth_device_code_grant_enabled: Some(false),
                                token_exchange_enabled: None,
                                access_token_lifetime: None,
                                refresh_token_lifetime: None,
                                id_token_lifetime: None,
                                temporary_token_lifetime: None,
                            },
                        ))
                    })
                });
            self
        }

        fn with_redirect_uris(mut self) -> Self {
            Arc::get_mut(&mut self.redirect_uri_repo)
                .unwrap()
                .expect_create_redirect_uri()
                // The console gets exactly one redirect URI: its own callback on this
                // deployment's origin, registered as an exact literal.
                .withf(|_, value, _| {
                    value.starts_with("https://console.example/realms/")
                        && value.ends_with("/authentication/callback")
                })
                .times(1)
                .returning(|client_id, value, enabled| {
                    Box::pin(async move {
                        Ok(
                            ferriskey_domain::client::entities::redirect_uri::RedirectUri::new(
                                client_id, value, enabled,
                            ),
                        )
                    })
                });
            self
        }

        fn with_role_creation(mut self, master_realm_id: RealmId) -> Self {
            Arc::get_mut(&mut self.role_repo)
                .unwrap()
                .expect_create()
                .withf(move |req| {
                    req.realm_id == master_realm_id
                        && req.permissions.contains(&"manage_realm".to_string())
                        && req.name.ends_with("-realm")
                })
                .times(1)
                .return_once(move |req| {
                    Box::pin(async move {
                        Ok(crate::domain::role::entities::Role {
                            id: uuid::Uuid::new_v4(),
                            name: req.name,
                            description: req.description,
                            permissions: req.permissions,
                            realm_id: req.realm_id,
                            client_id: req.client_id,
                            client: None,
                            require_mfa: false,
                            created_at: chrono::Utc::now(),
                            updated_at: chrono::Utc::now(),
                        })
                    })
                });

            self
        }

        fn with_assign_role(mut self) -> Self {
            Arc::get_mut(&mut self.user_role_repo)
                .unwrap()
                .expect_assign_role()
                .withf(|_, _| true)
                .times(1)
                .return_once(|_, _| Box::pin(async move { Ok(()) }));
            self
        }

        fn with_seed_default_scopes(mut self, new_realm_id: RealmId) -> Self {
            // 8 scopes (openid, profile, email, roles, organization,
            // offline_access, phone, address), 10 mappers across them —
            // see `seed_default_scopes_for_client`.
            Arc::get_mut(&mut self.client_scope_repo)
                .unwrap()
                .expect_create()
                .withf(move |req| req.realm_id == new_realm_id)
                .times(8)
                .returning(move |req| {
                    let req = req.clone();
                    Box::pin(async move {
                        Ok(ClientScope::new(
                            req.realm_id,
                            req.name,
                            req.description,
                            req.protocol,
                        ))
                    })
                });

            Arc::get_mut(&mut self.protocol_mapper_repo)
                .unwrap()
                .expect_create()
                .withf(|_| true)
                .times(10)
                .returning(|req| {
                    let req = req.clone();
                    Box::pin(async move {
                        Ok(ProtocolMapper::new(
                            req.client_scope_id,
                            req.name,
                            req.mapper_type,
                            req.config,
                        ))
                    })
                });

            Arc::get_mut(&mut self.client_scope_mapping_repo)
                .unwrap()
                .expect_assign_scope_to_client()
                .withf(|_, _, is_default, is_optional| *is_optional != *is_default)
                .times(8)
                .returning(|client_id, scope_id, is_default, _is_optional| {
                    Box::pin(async move {
                        Ok(ClientScopeMapping {
                            client_id,
                            scope_id,
                            default_scope_type: if is_default {
                                ScopeType::Default
                            } else {
                                ScopeType::Optional
                            },
                        })
                    })
                });

            self
        }

        fn with_admin_role_creation(mut self, master_realm_id: RealmId) -> Self {
            Arc::get_mut(&mut self.role_repo)
                .unwrap()
                .expect_create()
                .withf(move |req| {
                    req.realm_id == master_realm_id
                        && req.name.ends_with("-realm-admin")
                        && req.permissions.contains(&"manage_realm".to_string())
                        && req.permissions.contains(&"manage_clients".to_string())
                        && req.permissions.contains(&"manage_roles".to_string())
                        && req.permissions.contains(&"manage_users".to_string())
                })
                .times(1)
                .return_once(move |req| {
                    Box::pin(async move {
                        Ok(crate::domain::role::entities::Role {
                            id: uuid::Uuid::new_v4(),
                            name: req.name,
                            description: req.description,
                            permissions: req.permissions,
                            realm_id: req.realm_id,
                            client_id: req.client_id,
                            client: None,
                            require_mfa: false,
                            created_at: chrono::Utc::now(),
                            updated_at: chrono::Utc::now(),
                        })
                    })
                });
            self
        }

        fn with_realm_by_name(mut self, realm: Realm) -> Self {
            let name = realm.name.clone();
            Arc::get_mut(&mut self.realm_repo)
                .unwrap()
                .expect_get_by_name()
                .with(mockall::predicate::eq(name))
                .times(1)
                .return_once(move |_| Box::pin(async move { Ok(Some(realm)) }));
            self
        }

        /// The mirror client of `realm_name`, as it actually lives: in master.
        fn with_mirror_client_in_master(
            mut self,
            realm_name: &str,
            master_realm_id: RealmId,
            client_id: uuid::Uuid,
        ) -> Self {
            let expected = format!("{realm_name}-realm");
            Arc::get_mut(&mut self.client_repo)
                .unwrap()
                .expect_get_by_client_id()
                // Looked up twice: once by the cross-realm policy to derive the
                // caller's permissions, once by the deletion itself.
                .withf(move |name, realm_id| *name == expected && *realm_id == master_realm_id)
                .times(2)
                .returning(move |name, realm_id| {
                    Box::pin(async move {
                        let mut client = crate::domain::client::entities::Client::new(
                            crate::domain::client::entities::ClientConfig {
                                realm_id,
                                name: name.clone(),
                                client_id: name,
                                secret: None,
                                enabled: true,
                                protocol: AuthProtocol::OpenIdConnect,
                                public_client: false,
                                service_account_enabled: false,
                                client_type: ClientType::Confidential,
                                direct_access_grants_enabled: Some(false),
                                oauth_device_code_grant_enabled: Some(false),
                                token_exchange_enabled: None,
                                access_token_lifetime: None,
                                refresh_token_lifetime: None,
                                id_token_lifetime: None,
                                temporary_token_lifetime: None,
                            },
                        );
                        client.id = client_id;
                        Ok(Unscoped::new(client))
                    })
                });
            self
        }

        /// Asserts the scope the mirror client is deleted under — the whole
        /// point of the fix, since deleting it under the removed realm's id
        /// matches no row and leaves the client orphaned in master.
        fn expect_client_deleted_in(mut self, realm_id: RealmId, client_id: uuid::Uuid) -> Self {
            Arc::get_mut(&mut self.client_repo)
                .unwrap()
                .expect_delete_by_id()
                .withf(move |client| {
                    client.get().realm_id == realm_id && client.get().id == client_id
                })
                .times(1)
                .return_once(|_| Box::pin(async move { Ok(()) }));
            self
        }

        fn expect_realm_deleted(mut self, realm_name: &str) -> Self {
            let name = realm_name.to_string();
            Arc::get_mut(&mut self.realm_repo)
                .unwrap()
                .expect_delete_by_name()
                .with(mockall::predicate::eq(name))
                .times(1)
                .return_once(|_| Box::pin(async move { Ok(()) }));
            self
        }

        fn expect_realm_deleted_webhook(mut self) -> Self {
            Arc::get_mut(&mut self.webhook_repo)
                .unwrap()
                .expect_notify::<Realm>()
                .withf(|_, payload: &WebhookPayload<Realm>| {
                    payload.event == WebhookTrigger::RealmDeleted
                })
                .times(1)
                .return_once(|_, _: WebhookPayload<Realm>| Box::pin(async move { Ok(()) }));
            self
        }

        fn build(
            self,
        ) -> RealmServiceImpl<
            MockRealmRepository,
            MockUserRepository,
            MockClientRepository,
            MockUserRoleRepository,
            MockRoleRepository,
            MockWebhookRepository,
            MockIdentityProviderRepository,
            MockClientScopeRepository,
            MockProtocolMapperRepository,
            MockClientScopeMappingRepository,
            MockRedirectUriRepository,
            MockSecurityEventRepository,
        > {
            let policy = Arc::new(FerriskeyPolicy::new(
                self.user_repo.clone(),
                self.client_repo.clone(),
                self.user_role_repo.clone(),
            ));
            RealmServiceImpl::new(
                self.realm_repo,
                self.user_repo,
                self.user_role_repo,
                self.role_repo,
                self.client_repo,
                self.webhook_repo,
                self.identity_provider,
                self.client_scope_repo,
                self.protocol_mapper_repo,
                self.client_scope_mapping_repo,
                self.redirect_uri_repo,
                self.security_event_repo,
                policy,
                "https://console.example".to_string(),
            )
        }
    }

    #[tokio::test]
    async fn issue_2196_a_certificate_rule_is_recorded_only_when_it_changes() {
        let realm = create_test_realm_with_name("acme");
        let identity = create_test_user_identity_with_realm(&realm);
        let realm_id = realm.id;
        let off = CertificateRules::default();
        let on = CertificateRules {
            certificate_authentication: true,
            ..off
        };
        let mut builder = RealmServiceTestBuilder::new();
        Arc::get_mut(&mut builder.security_event_repo)
            .expect("unshared")
            .expect_store_event()
            .withf(move |event| {
                let changed = event.details.as_ref().is_some_and(|details| {
                    let rule = "require_client_certificate_authentication";
                    details["before"][rule] == false && details["after"][rule] == true
                });
                event.event_type == SecurityEventType::RealmConfigChanged
                    && event.realm_id == realm_id
                    && changed
            })
            .times(1)
            .returning(|_| Box::pin(async { Err(CoreError::InternalServerError) }));
        let service = builder.build();

        for rules in [(off, off), (off, on), (on, on)] {
            service
                .record_certificate_rules(&identity, realm_id, rules)
                .await;
        }
    }

    /// Builds the identity and the ManageRealm role a deletion test needs.
    ///
    /// Deleting another realm is cross-realm access, so the policy reads the
    /// permissions off the roles attached to that realm's mirror client — hence
    /// `mirror_client_id` on the role.
    fn deletion_actor(
        master_realm: &Realm,
        mirror_client_id: uuid::Uuid,
    ) -> (Identity, crate::domain::role::entities::Role) {
        let identity = create_test_user_identity_with_realm(master_realm);
        let role = crate::domain::role::entities::Role {
            id: uuid::Uuid::new_v4(),
            name: "admin".to_string(),
            description: None,
            permissions: vec![
                crate::domain::role::entities::permission::Permissions::ManageRealm.name(),
            ],
            realm_id: master_realm.id,
            client_id: Some(mirror_client_id),
            client: None,
            require_mfa: false,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        };
        (identity, role)
    }

    #[tokio::test]
    async fn deleting_a_realm_deletes_its_mirror_client_from_master() -> Result<(), CoreError> {
        let master_realm = create_test_realm_with_name("master");
        let realm = create_test_realm_with_name("zukquote");
        let mirror_client_id = uuid::Uuid::new_v4();
        let (identity, admin_role) = deletion_actor(&master_realm, mirror_client_id);
        let user_id = match &identity {
            Identity::User(u) => u.id,
            _ => panic!("expected a user identity"),
        };

        let service = RealmServiceTestBuilder::new()
            .with_realm_by_name(realm.clone())
            .with_master_realm(master_realm.clone())
            .with_user_permissions(user_id, vec![admin_role])
            .with_mirror_client_in_master("zukquote", master_realm.id, mirror_client_id)
            // The scope under test: master's id, not the id of the realm going away.
            .expect_client_deleted_in(master_realm.id, mirror_client_id)
            .expect_realm_deleted_webhook()
            .expect_realm_deleted("zukquote")
            .build();

        let outcome = service
            .delete_realm(
                identity,
                DeleteRealmInput {
                    realm_name: "zukquote".to_string(),
                },
            )
            .await;
        assert!(outcome.is_ok(), "deletion failed: {outcome:?}");

        Ok(())
    }

    #[tokio::test]
    async fn test_create_realm() -> Result<(), CoreError> {
        let realm_name = "realm_test";
        let master_realm = create_test_realm_with_name("master");
        let identity = create_test_user_identity_with_realm(&master_realm);

        // Extract user for mocking permissions
        let user = match &identity {
            Identity::User(u) => u,
            _ => panic!("Expected user identity"),
        };

        // Create role with ManageRealm permission for the user
        let admin_role = crate::domain::role::entities::Role {
            id: uuid::Uuid::new_v4(),
            name: "admin".to_string(),
            description: None,
            permissions: vec![
                crate::domain::role::entities::permission::Permissions::ManageRealm.name(),
            ],
            realm_id: master_realm.id,
            client_id: None,
            client: None,
            require_mfa: false,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        };

        let input = CreateRealmInput {
            realm_name: "realm_test".to_string(),
            display_name: None,
        };

        // Create the new realm that will be returned
        let new_realm = create_test_realm_with_name(realm_name);

        let service = RealmServiceTestBuilder::new()
            .with_master_realm(master_realm.clone())
            .with_user_permissions(user.id, vec![admin_role])
            .with_created_realm("realm_test".to_string(), new_realm.clone())
            .with_realm_settings(new_realm.id)
            .with_no_orphan_mirror_client()
            .with_master_mirror_client_lookup()
            .with_system_client(master_realm.id)
            .with_role_creation(master_realm.id)
            .with_assign_role()
            .with_admin_cli_client(new_realm.id)
            .with_ferriskey_account_client(new_realm.id)
            .with_seed_default_scopes(new_realm.id)
            .with_security_admin_console_client(new_realm.id)
            .with_redirect_uris()
            .build();

        let created_realm = service.create_realm(identity, input).await?;
        assert_eq!(created_realm.name, realm_name);

        Ok(())
    }

    #[tokio::test]
    async fn test_create_realm_with_user() -> Result<(), CoreError> {
        let realm_name = "realm_test";

        let master_realm = create_test_realm_with_name("master");
        let identity = create_test_user_identity_with_realm(&master_realm);

        // Extract user for mocking permissions
        let user = match &identity {
            Identity::User(u) => u,
            _ => panic!("Expected user identity"),
        };

        // Create role with ManageRealm permission for the user
        let admin_role = crate::domain::role::entities::Role {
            id: uuid::Uuid::new_v4(),
            name: "admin".to_string(),
            description: None,
            permissions: vec![
                crate::domain::role::entities::permission::Permissions::ManageRealm.name(),
            ],
            realm_id: master_realm.id,
            client_id: None,
            client: None,
            require_mfa: false,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        };

        let input = CreateRealmWithUserInput {
            realm_name: "realm_test".to_string(),
            user: user.clone(),
        };

        // Create the new realm that will be returned
        let new_realm = create_test_realm_with_name(realm_name);

        let service = RealmServiceTestBuilder::new()
            .with_master_realm_twice(master_realm.clone())
            .with_user_permissions(user.id, vec![admin_role])
            .with_created_realm("realm_test".to_string(), new_realm.clone())
            .with_realm_settings(new_realm.id)
            .with_no_orphan_mirror_client()
            .with_master_mirror_client_lookup()
            .with_system_client(master_realm.id)
            .with_role_creation(master_realm.id)
            .with_assign_role()
            .with_admin_cli_client(new_realm.id)
            .with_ferriskey_account_client(new_realm.id)
            .with_seed_default_scopes(new_realm.id)
            .with_security_admin_console_client(new_realm.id)
            .with_redirect_uris()
            .with_system_client(master_realm.id)
            .with_admin_role_creation(master_realm.id)
            .with_assign_role()
            .build();

        let created_realm = service.create_realm_with_user(identity, input).await?;
        assert_eq!(created_realm.name, realm_name);

        Ok(())
    }

    fn realm_access_role(
        master_realm: &Realm,
        client_name: Option<&str>,
        permission: Permissions,
    ) -> crate::domain::role::entities::Role {
        let client = client_name.map(|name| {
            crate::domain::client::entities::Client::new(
                crate::domain::client::entities::ClientConfig {
                    realm_id: master_realm.id,
                    name: name.to_string(),
                    client_id: name.to_string(),
                    secret: None,
                    enabled: true,
                    protocol: AuthProtocol::OpenIdConnect,
                    public_client: false,
                    service_account_enabled: false,
                    client_type: ClientType::System,
                    direct_access_grants_enabled: None,
                    oauth_device_code_grant_enabled: None,
                    token_exchange_enabled: None,
                    access_token_lifetime: None,
                    refresh_token_lifetime: None,
                    id_token_lifetime: None,
                    temporary_token_lifetime: None,
                },
            )
        });
        crate::domain::role::entities::Role {
            id: uuid::Uuid::new_v4(),
            name: "realm-access".to_string(),
            description: None,
            permissions: vec![permission.name()],
            realm_id: master_realm.id,
            client_id: client.as_ref().map(|c| c.id),
            client,
            require_mfa: false,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        }
    }

    fn realms_list_request() -> PageRequest<RealmFilter, RealmSortField> {
        PageRequest {
            filter: RealmFilter {
                name: Some("al".to_string()),
                ..RealmFilter::default()
            },
            ..PageRequest::default()
        }
    }

    #[tokio::test]
    async fn list_user_realms_pages_only_the_realms_reachable_through_realm_client_roles() {
        let master = create_test_realm_with_name("master");
        let alpha = create_test_realm_with_name("alpha");
        let beta = create_test_realm_with_name("beta");
        let gamma = create_test_realm_with_name("gamma");
        let delta = create_test_realm_with_name("delta");
        let epsilon = create_test_realm_with_name("epsilon");
        let identity = create_test_user_identity_with_realm(&master);
        let user_id = match &identity {
            Identity::User(u) => u.id,
            _ => panic!("Expected user identity"),
        };
        let roles = vec![
            realm_access_role(&master, Some("alpha-realm"), Permissions::ViewRealm),
            realm_access_role(&master, Some("beta-realm"), Permissions::QueryRealms),
            realm_access_role(&master, Some("gamma-realm"), Permissions::ViewUsers),
            realm_access_role(&master, Some("delta-realm"), Permissions::ManageRealm),
            realm_access_role(&master, None, Permissions::ManageRealm),
            realm_access_role(&master, Some("epsilon-client"), Permissions::ManageRealm),
        ];
        let expected = vec![alpha.id, beta.id, delta.id];
        let listed = alpha.clone();
        let all_realms = vec![master.clone(), alpha, beta, gamma, delta, epsilon];

        let mut builder = RealmServiceTestBuilder::new()
            .with_realm_by_name(master)
            .with_user_permissions(user_id, roles);
        let realm_repo = Arc::get_mut(&mut builder.realm_repo).unwrap();
        realm_repo
            .expect_fetch_realm()
            .times(1)
            .return_once(move || Box::pin(async move { Ok(all_realms) }));
        realm_repo
            .expect_list()
            .withf(move |accessible, request| {
                accessible == expected.as_slice() && *request == realms_list_request()
            })
            .times(1)
            .return_once(move |_, request| {
                let page = Page::new(vec![listed], 3, request.page, request.limit);
                Box::pin(async move { Ok(page) })
            });
        let service = builder.build();

        let page = service
            .list_user_realms(identity, realms_list_request())
            .await
            .expect("listing succeeds");

        assert_eq!(page.metadata().total, 3);
        assert_eq!(page.data()[0].name, "alpha");
    }

    #[test]
    fn a_tenant_user_reaches_only_their_own_realm() {
        let tenant_a = create_test_realm_with_name("tenant-a");
        let tenant_b = create_test_realm_with_name("tenant-b");
        let realms = [tenant_a.clone(), tenant_b];
        let on_lookalike_client =
            realm_access_role(&tenant_a, Some("tenant-b-realm"), Permissions::ViewRealm);
        let on_own_realm = realm_access_role(&tenant_a, None, Permissions::ManageRealm);
        let unrelated = realm_access_role(&tenant_a, None, Permissions::ViewUsers);

        assert_eq!(
            accessible_realm_ids(&tenant_a, &realms, &[on_lookalike_client]),
            [tenant_a.id]
        );
        assert_eq!(
            accessible_realm_ids(&tenant_a, &realms, &[on_own_realm]),
            [tenant_a.id]
        );
        assert!(accessible_realm_ids(&tenant_a, &realms, &[unrelated]).is_empty());
    }

    #[test]
    fn a_master_user_reaches_a_realm_by_client_id_not_display_name() {
        let master = create_test_realm_with_name("master");
        let tenant = create_test_realm_with_name("tenant");
        let realms = [master.clone(), tenant.clone()];

        let mut renamed = realm_access_role(&master, Some("tenant-realm"), Permissions::ViewRealm);
        renamed.client.as_mut().unwrap().name = "Tenant".to_string();
        let mut lookalike = realm_access_role(&master, Some("other"), Permissions::ViewRealm);
        lookalike.client.as_mut().unwrap().name = "tenant-realm".to_string();

        assert_eq!(
            accessible_realm_ids(&master, &realms, &[renamed]),
            [tenant.id]
        );
        assert!(accessible_realm_ids(&master, &realms, &[lookalike]).is_empty());
    }

    #[tokio::test]
    async fn list_user_realms_refuses_an_unresolvable_caller_realm_before_listing() {
        let master = create_test_realm_with_name("master");
        let identity = create_test_user_identity_with_realm(&master);

        let mut builder = RealmServiceTestBuilder::new();
        let realm_repo = Arc::get_mut(&mut builder.realm_repo).unwrap();
        realm_repo
            .expect_get_by_name()
            .return_once(|_| Box::pin(async move { Ok(None) }));
        realm_repo.expect_fetch_realm().never();
        realm_repo.expect_list().never();
        let service = builder.build();

        let result = service
            .list_user_realms(identity, realms_list_request())
            .await;

        assert!(result.is_err(), "got {result:?}");
    }

    fn base_update_realm_setting_input(realm_name: &str) -> UpdateRealmSettingInput {
        UpdateRealmSettingInput {
            realm_name: realm_name.to_string(),
            algorithm: None,
            user_registration_enabled: None,
            forgot_password_enabled: None,
            remember_me_enabled: None,
            magic_link_enabled: None,
            magic_link_ttl: None,
            passkey_enabled: None,
            compass_enabled: None,
            access_token_lifetime: None,
            refresh_token_lifetime: None,
            id_token_lifetime: None,
            temporary_token_lifetime: None,
            reset_password_template_id: None,
            magic_link_template_id: None,
            email_verification_template_id: None,
            email_verification_enabled: None,
            email_verification_ttl_hours: None,
            lockout_threshold: None,
            lockout_duration_seconds: None,
            login_aliases: None,
            locales: None,
            seawatch_pii_mode: None,
            seawatch_pseudo_key: None,
            require_mfa: None,
            edit_username_enabled: None,
            webhook_retry_max_attempts: None,
            webhook_retry_base_delay_ms: None,
            webhook_retry_max_delay_ms: None,
            webhook_retry_max_total_delay_ms: None,
            cimd_enabled: None,
            dcr_enabled: None,
            cimd_allowed_hosts: None,
            allowed_resources: None,
            account_chooser_enabled: None,
            account_chooser_show_email: None,
            require_pushed_authorization_requests: None,
            require_client_certificate_authentication: None,
            require_certificate_bound_access_tokens: None,
            acr_loa_map: None,
            password_login_enabled: None,
            password_login_exempt_role_id: None,
        }
    }

    fn enabled_idp_for(
        realm_id: RealmId,
    ) -> crate::domain::abyss::identity_provider::entities::IdentityProvider {
        let now = chrono::Utc::now();
        crate::domain::abyss::identity_provider::entities::IdentityProvider {
            id: crate::domain::abyss::identity_provider::entities::IdentityProviderId::new(
                uuid::Uuid::now_v7(),
            ),
            realm_id,
            alias: "okta".to_string(),
            provider_id: "oidc".to_string(),
            enabled: true,
            display_name: Some("Okta".to_string()),
            first_broker_login_flow_alias: None,
            post_broker_login_flow_alias: None,
            store_token: false,
            add_read_token_role_on_create: false,
            trust_email: true,
            link_only: false,
            config: serde_json::from_value(serde_json::json!({
                "client_id": "client",
                "client_secret": "secret",
                "authorization_url": "https://idp.example.com/authorize",
                "token_url": "https://idp.example.com/token",
                "scopes": ["openid", "email"],
            }))
            .expect("valid enabled IdP config"),
            created_at: now,
            updated_at: now,
        }
    }

    fn manage_realm_role(realm_id: RealmId) -> crate::domain::role::entities::Role {
        let now = chrono::Utc::now();
        crate::domain::role::entities::Role {
            id: uuid::Uuid::now_v7(),
            name: "realm-admin".to_string(),
            description: None,
            permissions: vec![Permissions::ManageRealm.name()],
            realm_id,
            client_id: None,
            client: None,
            require_mfa: false,
            created_at: now,
            updated_at: now,
        }
    }

    #[tokio::test]
    async fn disabling_password_login_without_enabled_idp_is_rejected() {
        let realm = create_test_realm_with_name("acme");
        let identity = create_test_user_identity_with_realm(&realm);
        let user_id = match &identity {
            Identity::User(u) => u.id,
            _ => panic!("expected user identity"),
        };

        let mut builder = RealmServiceTestBuilder::new()
            .with_realm_by_name(realm.clone())
            .with_user_permissions(user_id, vec![manage_realm_role(realm.id)]);
        Arc::get_mut(&mut builder.identity_provider)
            .unwrap()
            .expect_list_identity_providers_by_realm()
            .with(
                mockall::predicate::eq(realm.id),
                mockall::predicate::eq(Some(true)),
            )
            .times(1)
            .return_once(|_, _| Box::pin(async move { Ok(vec![]) }));
        Arc::get_mut(&mut builder.realm_repo)
            .unwrap()
            .expect_update_realm_setting()
            .never();

        let service = builder.build();
        let mut input = base_update_realm_setting_input(&realm.name);
        input.password_login_enabled = Some(false);

        let err = service
            .update_realm_setting(identity, input)
            .await
            .expect_err("disabling password login without an enabled IdP must fail");
        assert!(matches!(
            err,
            CoreError::PasswordLoginRequiresIdentityProvider
        ));
    }

    #[tokio::test]
    async fn disabling_password_login_rejects_enabled_idp_with_incomplete_config() {
        let realm = create_test_realm_with_name("acme");
        let identity = create_test_user_identity_with_realm(&realm);
        let user_id = match &identity {
            Identity::User(u) => u.id,
            _ => panic!("expected user identity"),
        };

        let incomplete_idp = crate::domain::abyss::identity_provider::IdentityProvider::new(
            crate::domain::abyss::identity_provider::IdentityProviderCreationConfig {
                realm_id: realm.id,
                alias: "broken-oidc".to_string(),
                provider_id: "oidc".to_string(),
                enabled: true,
                display_name: None,
                first_broker_login_flow_alias: None,
                post_broker_login_flow_alias: None,
                store_token: false,
                add_read_token_role_on_create: false,
                trust_email: false,
                link_only: false,
                config: crate::domain::abyss::identity_provider::IdentityProviderConfig {
                    client_id: Some("client".to_string()),
                    client_secret: None,
                    extra: serde_json::json!({}),
                },
            },
        );

        let mut builder = RealmServiceTestBuilder::new()
            .with_realm_by_name(realm.clone())
            .with_user_permissions(user_id, vec![manage_realm_role(realm.id)]);
        Arc::get_mut(&mut builder.identity_provider)
            .unwrap()
            .expect_list_identity_providers_by_realm()
            .with(
                mockall::predicate::eq(realm.id),
                mockall::predicate::eq(Some(true)),
            )
            .times(1)
            .return_once(move |_, _| Box::pin(async move { Ok(vec![incomplete_idp]) }));
        Arc::get_mut(&mut builder.realm_repo)
            .unwrap()
            .expect_update_realm_setting()
            .never();

        let service = builder.build();
        let mut input = base_update_realm_setting_input(&realm.name);
        input.password_login_enabled = Some(false);

        let err = service
            .update_realm_setting(identity, input)
            .await
            .expect_err("incomplete IdP config must not satisfy password-login guard");
        assert!(matches!(
            err,
            CoreError::PasswordLoginRequiresIdentityProvider
        ));
    }

    #[tokio::test]
    async fn setting_foreign_exempt_role_is_rejected() {
        let realm = create_test_realm_with_name("acme");
        let other_realm = create_test_realm_with_name("other");
        let identity = create_test_user_identity_with_realm(&realm);
        let user_id = match &identity {
            Identity::User(u) => u.id,
            _ => panic!("expected user identity"),
        };
        let foreign_role = manage_realm_role(other_realm.id);
        let foreign_role_id = foreign_role.id;

        let mut builder = RealmServiceTestBuilder::new()
            .with_realm_by_name(realm.clone())
            .with_user_permissions(user_id, vec![manage_realm_role(realm.id)]);
        Arc::get_mut(&mut builder.role_repo)
            .unwrap()
            .expect_get_by_id()
            .with(mockall::predicate::eq(foreign_role_id))
            .times(1)
            .return_once(move |_| Box::pin(async move { Ok(Some(Unscoped::new(foreign_role))) }));
        Arc::get_mut(&mut builder.realm_repo)
            .unwrap()
            .expect_update_realm_setting()
            .never();

        let service = builder.build();
        let mut input = base_update_realm_setting_input(&realm.name);
        input.password_login_exempt_role_id = Some(Some(foreign_role_id));

        let err = service
            .update_realm_setting(identity, input)
            .await
            .expect_err("foreign exempt role must be rejected");
        assert!(matches!(err, CoreError::InvalidPasswordLoginExemptRole));
    }

    #[tokio::test]
    async fn setting_missing_exempt_role_is_rejected() {
        let realm = create_test_realm_with_name("acme");
        let identity = create_test_user_identity_with_realm(&realm);
        let user_id = match &identity {
            Identity::User(u) => u.id,
            _ => panic!("expected user identity"),
        };
        let missing_role_id = uuid::Uuid::now_v7();

        let mut builder = RealmServiceTestBuilder::new()
            .with_realm_by_name(realm.clone())
            .with_user_permissions(user_id, vec![manage_realm_role(realm.id)]);
        Arc::get_mut(&mut builder.role_repo)
            .unwrap()
            .expect_get_by_id()
            .with(mockall::predicate::eq(missing_role_id))
            .times(1)
            .return_once(|_| Box::pin(async move { Ok(None) }));
        Arc::get_mut(&mut builder.realm_repo)
            .unwrap()
            .expect_update_realm_setting()
            .never();

        let service = builder.build();
        let mut input = base_update_realm_setting_input(&realm.name);
        input.password_login_exempt_role_id = Some(Some(missing_role_id));

        let err = service
            .update_realm_setting(identity, input)
            .await
            .expect_err("missing exempt role must be rejected");
        assert!(matches!(err, CoreError::InvalidPasswordLoginExemptRole));
    }

    #[tokio::test]
    async fn disabling_password_login_with_enabled_idp_and_same_realm_exempt_role_succeeds() {
        let realm = create_test_realm_with_name("acme");
        let identity = create_test_user_identity_with_realm(&realm);
        let user_id = match &identity {
            Identity::User(u) => u.id,
            _ => panic!("expected user identity"),
        };
        let exempt_role = manage_realm_role(realm.id);
        let exempt_role_id = exempt_role.id;
        let idp = enabled_idp_for(realm.id);
        let before = RealmSetting::new(realm.id, Some("RS256".to_string()));
        let mut returned_setting = before.clone();
        returned_setting.password_login_enabled = false;
        returned_setting.password_login_exempt_role_id = Some(exempt_role_id);

        let mut builder = RealmServiceTestBuilder::new()
            .with_realm_by_name(realm.clone())
            .with_user_permissions(user_id, vec![manage_realm_role(realm.id)]);
        Arc::get_mut(&mut builder.identity_provider)
            .unwrap()
            .expect_list_identity_providers_by_realm()
            .with(
                mockall::predicate::eq(realm.id),
                mockall::predicate::eq(Some(true)),
            )
            .times(1)
            .return_once(move |_, _| Box::pin(async move { Ok(vec![idp]) }));
        Arc::get_mut(&mut builder.role_repo)
            .unwrap()
            .expect_get_by_id()
            .with(mockall::predicate::eq(exempt_role_id))
            .times(1)
            .return_once(move |_| Box::pin(async move { Ok(Some(Unscoped::new(exempt_role))) }));
        Arc::get_mut(&mut builder.realm_repo)
            .unwrap()
            .expect_update_realm_setting()
            .times(1)
            .return_once(
                move |_,
                      _,
                      _,
                      _,
                      _,
                      _,
                      _,
                      _,
                      _,
                      _,
                      _,
                      _,
                      _,
                      _,
                      _,
                      _,
                      _,
                      _,
                      _,
                      _,
                      _,
                      _,
                      _,
                      _,
                      _,
                      _,
                      _,
                      _,
                      _,
                      _,
                      _,
                      _,
                      _,
                      _,
                      _,
                      _,
                      _,
                      _,
                      _,
                      _,
                      password_login_enabled,
                      password_login_exempt_role_id| {
                    assert_eq!(password_login_enabled, Some(false));
                    assert_eq!(password_login_exempt_role_id, Some(Some(exempt_role_id)));
                    Box::pin(async move {
                        Ok(RealmSettingUpdate {
                            before,
                            after: returned_setting,
                        })
                    })
                },
            );
        Arc::get_mut(&mut builder.webhook_repo)
            .unwrap()
            .expect_notify::<RealmSetting>()
            .times(1)
            .return_once(|_, _| Box::pin(async move { Ok(()) }));

        let service = builder.build();
        let mut input = base_update_realm_setting_input(&realm.name);
        input.password_login_enabled = Some(false);
        input.password_login_exempt_role_id = Some(Some(exempt_role_id));

        let updated = service
            .update_realm_setting(identity, input)
            .await
            .expect("update succeeds");
        let settings = updated.settings.expect("settings attached");
        assert!(!settings.password_login_enabled);
        assert_eq!(settings.password_login_exempt_role_id, Some(exempt_role_id));
    }
}
