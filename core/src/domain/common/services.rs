use std::sync::Arc;

use crate::domain::authentication::entities::AuthProtocol;

use ferriskey_security::jwt::ports::KeyStoreRepository;

use crate::domain::{
    client::{
        entities::ClientType,
        ports::{ClientRepository, RedirectUriRepository},
        value_objects::CreateClientRequest,
    },
    common::{
        console_callback_uri,
        entities::{InitializationResult, StartupConfig, app_errors::CoreError},
        generate_random_string,
        ports::CoreService,
    },
    credential::ports::CredentialRepository,
    crypto::HasherRepository,
    realm::{entities::RealmScope, ports::RealmRepository},
    role::{
        entities::permission::Permissions, ports::RoleRepository, value_objects::CreateRoleRequest,
    },
    user::{
        ports::{UserRepository, UserRoleRepository},
        value_objects::CreateUserRequest,
    },
};

#[derive(Clone, Debug)]
pub struct CoreServiceImpl<R, K, C, U, RO, UR, H, CR, RU>
where
    R: RealmRepository,
    K: KeyStoreRepository,
    C: ClientRepository,
    U: UserRepository,
    RO: RoleRepository,
    UR: UserRoleRepository,
    H: HasherRepository,
    CR: CredentialRepository,
    RU: RedirectUriRepository,
{
    pub(crate) realm_repository: Arc<R>,
    pub(crate) keystore_repository: Arc<K>,
    pub(crate) client_repository: Arc<C>,
    pub(crate) user_repository: Arc<U>,
    pub(crate) role_repository: Arc<RO>,
    pub(crate) user_role_repository: Arc<UR>,
    pub(crate) hasher_repository: Arc<H>,
    pub(crate) credential_repository: Arc<CR>,
    pub(crate) redirect_uri_repository: Arc<RU>,
}

async fn ensure_admin_password_credential<CR, H>(
    credential_repository: &CR,
    hasher_repository: &H,
    user_id: uuid::Uuid,
    username: &str,
    password: &str,
) -> Result<(), CoreError>
where
    H: HasherRepository,
    CR: CredentialRepository,
{
    if credential_repository
        .has_password_credential(user_id)
        .await
        .map_err(|_| CoreError::GetPasswordCredentialError)?
    {
        tracing::info!(
            "password credential already exists for user {username}; configured admin password is not applied"
        );
        return Ok(());
    }

    let hash = hasher_repository
        .hash_password(password)
        .await
        .map_err(|e| CoreError::HashPasswordError(e.to_string()))?;

    match credential_repository
        .create_credential(user_id, "password".to_string(), hash, "".into(), false)
        .await
    {
        Ok(_) => tracing::info!("credential created for user {username}"),
        Err(error) => {
            tracing::error!("failed to create password credential for user {username}: {error:?}")
        }
    }

    Ok(())
}

impl<R, K, C, U, RO, UR, H, CR, RU> CoreServiceImpl<R, K, C, U, RO, UR, H, CR, RU>
where
    R: RealmRepository,
    K: KeyStoreRepository,
    C: ClientRepository,
    U: UserRepository,
    RO: RoleRepository,
    UR: UserRoleRepository,
    H: HasherRepository,
    CR: CredentialRepository,
    RU: RedirectUriRepository,
{
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        realm_repository: Arc<R>,
        keystore_repository: Arc<K>,
        client_repository: Arc<C>,
        user_repository: Arc<U>,
        role_repository: Arc<RO>,
        user_role_repository: Arc<UR>,
        hasher_repository: Arc<H>,
        credential_repository: Arc<CR>,
        redirect_uri_repository: Arc<RU>,
    ) -> Self {
        CoreServiceImpl {
            realm_repository,
            keystore_repository,
            client_repository,
            user_repository,
            role_repository,
            user_role_repository,
            hasher_repository,
            credential_repository,
            redirect_uri_repository,
        }
    }
}

impl<R, K, C, U, RO, UR, H, CR, RU> CoreService for CoreServiceImpl<R, K, C, U, RO, UR, H, CR, RU>
where
    R: RealmRepository,
    K: KeyStoreRepository,
    C: ClientRepository,
    U: UserRepository,
    RO: RoleRepository,
    UR: UserRoleRepository,
    H: HasherRepository,
    CR: CredentialRepository,
    RU: RedirectUriRepository,
{
    async fn initialize_application(
        &self,
        config: StartupConfig,
    ) -> Result<InitializationResult, CoreError> {
        let realm = match self
            .realm_repository
            .get_by_name(&config.master_realm_name)
            .await
        {
            Ok(Some(realm)) => {
                tracing::info!("{} already exists", config.master_realm_name);
                realm
            }
            Ok(None) => {
                tracing::info!("creating master realm");

                let realm = self
                    .realm_repository
                    .create_realm(config.master_realm_name.clone(), None)
                    .await?;

                tracing::info!("{} realm created", config.master_realm_name);
                realm
            }
            Err(_) => {
                tracing::info!("creating master realm");
                let realm = self
                    .realm_repository
                    .create_realm(config.master_realm_name.clone(), None)
                    .await?;

                tracing::info!("{} realm created", config.master_realm_name);
                realm
            }
        };

        self.keystore_repository
            .get_or_generate_key(realm.id)
            .await
            .map_err(|_| CoreError::RealmKeyNotFound)?;

        match self.realm_repository.get_realm_settings(realm.id).await? {
            None => {
                self.realm_repository
                    .create_realm_settings(realm.id, "RSA256".to_string())
                    .await?;
            }
            _ => {
                tracing::info!(
                    "realm settings already initialized for realm {:}",
                    realm.name
                );
            }
        };

        let client = match self
            .client_repository
            .get_by_client_id(config.default_client_id.clone(), realm.id)
            .await
        {
            Ok(client) => {
                tracing::info!(
                    "client {:} already exists",
                    config.default_client_id.clone()
                );

                client
                    .in_realm(&RealmScope::from_realm(realm.clone()))?
                    .into_inner()
            }
            Err(_) => {
                tracing::info!("createing client {:}", config.default_client_id.clone());
                let client = self
                    .client_repository
                    .create_client(CreateClientRequest {
                        id: None,
                        realm_id: realm.id,
                        name: config.default_client_id.clone(),
                        client_id: config.default_client_id.clone(),
                        enabled: true,
                        protocol: AuthProtocol::OpenIdConnect,
                        // Browser SPA: no secret to keep, PKCE instead.
                        public_client: true,
                        service_account_enabled: false,
                        direct_access_grants_enabled: false,
                        oauth_device_code_grant_enabled: false,
                        token_exchange_enabled: false,
                        client_type: ClientType::Public,
                        secret: None,
                        secret_expires_at: None,
                        secret_lifetime_secs: None,
                        require_pkce: true,
                        consent_required: false,
                        registration_source:
                            crate::domain::client::entities::ClientRegistrationSource::Admin,
                        auth: ferriskey_domain::client::entities::auth_method::ClientAuthSettings::default_for(true),
                        tls_client_certificate_bound_access_tokens: false,
                    })
                    .await
                    .map_err(|_| CoreError::CreateClientError)?;

                tracing::info!("client {:} created", config.default_client_id.clone());

                client
            }
        };

        let master_realm_client_id = format!("{}-realm", config.master_realm_name);

        let master_realm_client = match self
            .client_repository
            .get_by_client_id(master_realm_client_id.clone(), realm.id)
            .await
        {
            Ok(client) => {
                tracing::info!("client {:} created", master_realm_client_id.clone());
                client
                    .in_realm(&RealmScope::from_realm(realm.clone()))?
                    .into_inner()
            }
            Err(_) => {
                tracing::info!("creating client {:}", master_realm_client_id.clone());

                let master_secret_expires_at = self
                    .realm_repository
                    .get_realm_settings(realm.id)
                    .await?
                    .and_then(|settings| settings.client_secret_lifetime_secs)
                    .filter(|&secs| secs > 0)
                    .map(|secs| chrono::Utc::now() + chrono::Duration::seconds(secs));

                let client = self
                    .client_repository
                    .create_client(CreateClientRequest {
                        id: None,
                        realm_id: realm.id,
                        name: master_realm_client_id.clone(),
                        client_id: master_realm_client_id.clone(),
                        enabled: true,
                        protocol: AuthProtocol::OpenIdConnect,
                        public_client: false,
                        service_account_enabled: false,
                        direct_access_grants_enabled: true,
                        oauth_device_code_grant_enabled: false,
                        token_exchange_enabled: false,
                        client_type: ClientType::Confidential,
                        secret: Some(generate_random_string()),
                        secret_expires_at: master_secret_expires_at,
                        secret_lifetime_secs: None,
                        require_pkce: false,
                        consent_required: false,
                        registration_source:
                            crate::domain::client::entities::ClientRegistrationSource::Admin,
                        auth: ferriskey_domain::client::entities::auth_method::ClientAuthSettings::default_for(false),
                        tls_client_certificate_bound_access_tokens: false,
                    })
                    .await
                    .map_err(|_| CoreError::CreateClientError)?;

                tracing::info!("client {:} created", master_realm_client_id.clone());

                client
            }
        };

        match self
            .client_repository
            .get_by_client_id("admin-cli".to_string(), realm.id)
            .await
        {
            Ok(_) => {
                tracing::info!("client admin-cli already exists");
            }
            Err(_) => {
                tracing::info!("creating client admin-cli");
                self.client_repository
                    .create_client(CreateClientRequest {
                        id: None,
                        realm_id: realm.id,
                        name: "admin-cli".to_string(),
                        client_id: "admin-cli".to_string(),
                        enabled: true,
                        protocol: AuthProtocol::OpenIdConnect,
                        public_client: true,
                        service_account_enabled: false,
                        direct_access_grants_enabled: true,
                        oauth_device_code_grant_enabled: false,
                        token_exchange_enabled: false,
                        client_type: ClientType::System,
                        secret: None,
                        secret_expires_at: None,
                        secret_lifetime_secs: None,
                        require_pkce: false,
                        consent_required: false,
                        registration_source:
                            crate::domain::client::entities::ClientRegistrationSource::Admin,
                        auth: ferriskey_domain::client::entities::auth_method::ClientAuthSettings::default_for(true),
                        tls_client_certificate_bound_access_tokens: false,
                    })
                    .await
                    .map_err(|_| CoreError::CreateClientError)?;

                tracing::info!("client admin-cli created");
            }
        };

        let user = match self
            .user_repository
            .get_by_username(config.admin_username.clone(), realm.id)
            .await
        {
            Ok(user) => {
                let username = user.username.clone();
                tracing::info!("user {username:} already exists");
                user
            }
            Err(_) => {
                let client_id = config.default_client_id.clone();
                tracing::info!("Creating user for client {client_id:}");
                let user = self
                    .user_repository
                    .create_user(CreateUserRequest {
                        id: None,
                        email: Some(config.admin_email.clone()),
                        email_verified: true,
                        enabled: true,
                        firstname: Some(config.admin_username.clone()),
                        lastname: Some(config.admin_username.clone()),
                        realm_id: realm.id,
                        client_id: None,
                        username: config.admin_username.clone(),
                    })
                    .await
                    .map_err(|_| CoreError::InternalServerError)?;

                tracing::info!("user {:} created", user.username);
                user
            }
        };

        let roles = self
            .role_repository
            .get_by_client_id(master_realm_client.id) // Updated to remove clone()
            .await
            .unwrap_or_default();
        let role = match roles
            .into_iter()
            .find(|r| r.name == master_realm_client_id.clone())
        {
            Some(role) => {
                tracing::info!("role {:} already exists", role.name);
                role
            }
            None => {
                let role = self
                    .role_repository
                    .create(CreateRoleRequest {
                        client_id: Some(master_realm_client.id),
                        name: master_realm_client_id.clone(),
                        permissions: Permissions::to_names(&[Permissions::ManageRealm]),
                        realm_id: realm.id,
                        description: None,
                    })
                    .await
                    .map_err(|_| CoreError::InternalServerError)?;

                tracing::info!("role {:} created", master_realm_client_id.clone());
                role
            }
        };

        match self
            .user_role_repository
            .assign_role(user.id, role.id)
            .await
        {
            Ok(_) => {
                tracing::info!("role {:} assigned to user {:}", role.name, user.username);
            }
            Err(_) => {
                tracing::info!(
                    "role {:} already assigned to user {:}",
                    role.name,
                    user.username
                );
            }
        }

        ensure_admin_password_credential(
            self.credential_repository.as_ref(),
            self.hasher_repository.as_ref(),
            user.id,
            &user.username,
            &config.admin_password,
        )
        .await?;

        // Exactly one redirect URI: the console's own callback on this deployment's
        // origin. The previous list seeded `^/*`, a regex accepting every URI, which
        // handed the master realm's authorization codes to any host an attacker named
        // (FK-002).
        let admin_redirect_patterns = vec![console_callback_uri(
            &config.webapp_url,
            &config.master_realm_name,
        )];

        let existing_uris = self
            .redirect_uri_repository
            .get_by_client_id(client.id)
            .await
            .unwrap_or_default();

        for pattern in admin_redirect_patterns {
            let pattern_exists = existing_uris.iter().any(|uri| uri.value == pattern);

            if !pattern_exists {
                match self
                    .redirect_uri_repository
                    .create_redirect_uri(client.id, pattern.to_string(), true)
                    .await
                {
                    Ok(_) => {
                        tracing::info!("redirect uri created for client {:}", client.id);
                    }
                    Err(e) => {
                        tracing::error!(
                            "failed to create redirect uri for client {:}: {}",
                            client.id,
                            e
                        );
                    }
                }
            } else {
                tracing::info!("admin redirect URI already exists: {}", pattern);
            }
        }

        // Ensure security-admin-console exists in every realm, not just master.
        // This is idempotent: existing clients and URIs are skipped.
        // It also back-fills realms that were created before this seeding was added.
        let all_realms = self
            .realm_repository
            .fetch_realm()
            .await
            .unwrap_or_default();

        for r in &all_realms {
            if r.id == realm.id {
                // master is already handled above
                continue;
            }

            let console_client = match self
                .client_repository
                .get_by_client_id(config.default_client_id.clone(), r.id)
                .await
            {
                Ok(c) => {
                    tracing::info!("security-admin-console already exists in realm {:}", r.name);
                    c.in_realm(&RealmScope::from_realm(r.clone()))?.into_inner()
                }
                Err(_) => {
                    tracing::info!("creating security-admin-console for realm {:}", r.name);
                    match self
                        .client_repository
                        .create_client(CreateClientRequest {
                            id: None,
                            realm_id: r.id,
                            name: config.default_client_id.clone(),
                            client_id: config.default_client_id.clone(),
                            enabled: true,
                            protocol: AuthProtocol::OpenIdConnect,
                            // Browser SPA: no secret to keep, PKCE instead.
                            public_client: true,
                            service_account_enabled: false,
                            direct_access_grants_enabled: false,
                            oauth_device_code_grant_enabled: false,
                            token_exchange_enabled: false,
                            client_type: ClientType::Public,
                            secret: None,
                            secret_expires_at: None,
                            secret_lifetime_secs: None,
                            require_pkce: true,
                            consent_required: false,
                            registration_source:
                                crate::domain::client::entities::ClientRegistrationSource::Admin,
                            auth: ferriskey_domain::client::entities::auth_method::ClientAuthSettings::default_for(true),
                            tls_client_certificate_bound_access_tokens: false,
                        })
                        .await
                    {
                        Ok(c) => {
                            tracing::info!("security-admin-console created for realm {:}", r.name);
                            c
                        }
                        Err(e) => {
                            tracing::error!(
                                "failed to create security-admin-console for realm {:}: {:}",
                                r.name,
                                e
                            );
                            continue;
                        }
                    }
                }
            };

            let existing_uris = self
                .redirect_uri_repository
                .get_by_client_id(console_client.id)
                .await
                .unwrap_or_default();

            let callback_uri = console_callback_uri(&config.webapp_url, &r.name);

            if !existing_uris.iter().any(|uri| uri.value == callback_uri)
                && let Err(e) = self
                    .redirect_uri_repository
                    .create_redirect_uri(console_client.id, callback_uri.clone(), true)
                    .await
            {
                tracing::error!(
                    "failed to create redirect URI '{}' for security-admin-console in realm '{}': {}",
                    callback_uri,
                    r.name,
                    e
                );
            }
        }

        Ok(InitializationResult {
            master_realm_id: realm.id,
            admin_role_id: role.id,
            admin_user_id: user.id,
            default_client_id: client.id,
        })
    }
}

#[cfg(test)]
pub mod tests {
    use crate::domain::authentication::entities::AuthProtocol;
    use std::panic;

    use chrono::Utc;
    use uuid::Uuid;

    use crate::domain::realm::entities::RealmId;
    use crate::domain::{
        authentication::value_objects::Identity,
        client::entities::{Client, ClientType, MaintenanceSessionStrategy},
        common::entities::app_errors::CoreError,
        realm::entities::Realm,
        role::entities::Role,
        user::entities::User,
    };

    pub fn create_test_user(realm_id: RealmId) -> User {
        User {
            id: Uuid::new_v4(),
            realm_id,
            username: "test_user".to_string(),
            firstname: Some("John".to_string()),
            lastname: Some("Doe".to_string()),
            email: Some("test@example.com".to_string()),
            email_verified: true,
            realm: None,
            client_id: None,
            enabled: true,
            required_actions: Vec::new(),
            roles: Some(Vec::new()),
            created_at: Utc::now(),
            updated_at: Utc::now(),
            failed_login_attempts: 0,
            locked_until: None,
            locale: None,
            federation_provider_id: None,
        }
    }

    pub fn create_test_user_with_realm(realm: &Realm) -> User {
        User {
            id: Uuid::new_v4(),
            username: "test_user".to_string(),
            email: Some("test@example.com".to_string()),
            realm_id: realm.id,
            realm: Some(realm.clone()),
            client_id: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            enabled: true,
            email_verified: true,
            firstname: Some("John".to_string()),
            lastname: Some("Doe".to_string()),
            required_actions: Vec::new(),
            roles: Some(Vec::new()),
            failed_login_attempts: 0,
            locked_until: None,
            locale: None,
            federation_provider_id: None,
        }
    }

    pub fn create_test_user_with_params_and_realm(
        realm: &Realm,
        username: &str,
        email: String,
        enabled: bool,
    ) -> User {
        User {
            id: Uuid::new_v4(),
            username: username.to_string(),
            email: Some(email),
            realm_id: realm.id,
            realm: Some(realm.clone()),
            client_id: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            enabled,
            email_verified: true,
            firstname: Some("John".to_string()),
            lastname: Some("Doe".to_string()),
            required_actions: Vec::new(),
            roles: Some(Vec::new()),
            failed_login_attempts: 0,
            locked_until: None,
            locale: None,
            federation_provider_id: None,
        }
    }

    pub fn create_test_user_identity_with_realm(realm: &Realm) -> Identity {
        Identity::User(create_test_user_with_realm(realm))
    }

    pub fn create_test_user_with_params(
        realm_id: RealmId,
        firstname: &str,
        lastname: &str,
        username: &str,
        email: &str,
        enabled: bool,
    ) -> User {
        User {
            id: Uuid::new_v4(),
            username: username.to_string(),
            email: Some(email.to_string()),
            firstname: Some(firstname.to_string()),
            lastname: Some(lastname.to_string()),
            realm_id,
            realm: None,
            client_id: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            enabled,
            email_verified: true,
            required_actions: Vec::new(),
            roles: Some(Vec::new()),
            failed_login_attempts: 0,
            locked_until: None,
            locale: None,
            federation_provider_id: None,
        }
    }

    pub fn create_test_realm() -> Realm {
        Realm {
            id: RealmId::default(),
            name: "test-realm".to_string(),
            display_name: None,
            settings: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    pub fn create_test_realm_with_name(name: &str) -> Realm {
        Realm {
            id: RealmId::default(),
            name: name.to_string(),
            display_name: None,
            settings: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    /// Crée un rôle de test
    pub fn create_test_role(realm_id: RealmId) -> Role {
        Role {
            id: Uuid::new_v4(),
            name: "test-role".to_string(),
            description: Some("Test role description".to_string()),
            permissions: vec!["read:users".to_string(), "write:users".to_string()],
            realm_id,
            client_id: None,
            client: None,
            require_mfa: false,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    /// Crée un rôle de test avec des paramètres personnalisés
    pub fn create_test_role_with_params(
        realm_id: RealmId,
        name: &str,
        permissions: Vec<String>,
        client_id: Option<Uuid>,
    ) -> Role {
        Role {
            id: Uuid::new_v4(),
            name: name.to_string(),
            description: Some(format!("{} description", name)),
            permissions,
            realm_id,
            client_id,
            client: None,
            require_mfa: false,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    /// Crée une identité utilisateur de test
    pub fn create_test_user_identity(realm_id: RealmId) -> Identity {
        Identity::User(create_test_user(realm_id))
    }

    pub fn create_test_client_identity(realm_id: RealmId) -> Identity {
        let client = Client {
            id: Uuid::new_v4(),
            client_id: "test-client".to_string(),
            secret: Some(maskass::Masked::new("secret".to_string())),
            secret_expires_at: None,
            secret_lifetime_secs: None,
            previous_secret: None,
            name: "Test Client".to_string(),
            realm_id,
            enabled: true,
            public_client: false,
            direct_access_grants_enabled: true,
            oauth_device_code_grant_enabled: false,
            token_exchange_enabled: false,
            require_pkce: false,
            require_pushed_authorization_requests: false,
            service_account_enabled: true,
            client_type: ClientType::Confidential,
            protocol: AuthProtocol::OpenIdConnect,
            redirect_uris: None,
            access_token_lifetime: None,
            refresh_token_lifetime: None,
            id_token_lifetime: None,
            temporary_token_lifetime: None,
            maintenance_enabled: false,
            maintenance_reason: None,
            maintenance_session_strategy: MaintenanceSessionStrategy::default(),
            created_at: Utc::now(),
            updated_at: Utc::now(),
            backchannel_logout_uri: None,
            backchannel_logout_session_required: true,
            consent_required: false,
            registration_source: crate::domain::client::entities::ClientRegistrationSource::Admin,
            token_endpoint_auth_method: crate::domain::client::entities::auth_method::TokenEndpointAuthMethod::ClientSecretBasic,
            jwks: None,
            jwks_uri: None,
            certificate_subject: None,
            tls_client_certificate_bound_access_tokens: false,
        };

        Identity::Client(client)
    }

    pub fn assert_core_erro(
        result: Result<impl std::fmt::Debug, CoreError>,
        expected_error: CoreError,
    ) {
        match result {
            Err(actual_error) => {
                assert!(
                    std::mem::discriminant(&actual_error)
                        == std::mem::discriminant(&expected_error),
                    "Expected error {:?}, but got {:?}",
                    expected_error,
                    actual_error
                );
            }
            Ok(value) => panic!(
                "Expected error {:?}, but got Ok({:?})",
                expected_error, value
            ),
        }
    }

    pub fn assert_success<T: std::fmt::Debug, E: std::fmt::Debug>(result: Result<T, E>) -> T {
        match result {
            Ok(value) => value,
            Err(error) => panic!("Expected success, but got error: {:?}", error),
        }
    }
}

#[cfg(test)]
mod initialization_tests {
    use super::*;
    use crate::domain::{
        common::services::tests::create_test_user, credential::ports::MockCredentialRepository,
        crypto::MockHasherRepository, realm::entities::RealmId,
    };
    use mockall::predicate::eq;

    #[tokio::test]
    async fn skips_creating_admin_password_when_one_already_exists() -> Result<(), CoreError> {
        let user = create_test_user(RealmId::default());

        let mut credential_repository = MockCredentialRepository::new();
        credential_repository
            .expect_has_password_credential()
            .with(eq(user.id))
            .times(1)
            .return_once(|_| Box::pin(async move { Ok(true) }));

        let hasher_repository = MockHasherRepository::new();

        ensure_admin_password_credential(
            &credential_repository,
            &hasher_repository,
            user.id,
            &user.username,
            "admin-password",
        )
        .await?;

        Ok(())
    }
}
