use std::sync::Arc;

use ferriskey_domain::user::commands::BulkDeleteUsersInput;
use tracing::{error, warn};
use uuid::Uuid;

use crate::domain::{
    authentication::value_objects::Identity,
    client::ports::ClientRepository,
    common::{
        entities::app_errors::CoreError,
        pagination::{Page, PageRequest},
        policies::{FerriskeyPolicy, Policy, ensure_can_change_client_role, ensure_policy},
    },
    credential::ports::CredentialRepository,
    crypto::{HashResult, HasherRepository},
    password_policy::{
        entity::PasswordPolicy, repository::PasswordPolicyRepository,
        service::violations_to_core_error, validator,
    },
    realm::{
        entities::{Realm, RealmScope, Scoped},
        ports::RealmRepository,
    },
    role::{
        entities::{GetUserRolesInput, Role, permission::Permissions},
        ports::{RolePolicy, RoleRepository},
    },
    seawatch::{EventStatus, SecurityEvent, SecurityEventRepository, SecurityEventType},
    session::ports::TokenRevocationPort,
    user::{
        entities::{
            AssignRoleInput, CreateUserInput, DeleteUserAttributeInput, GetOwnProfileInput,
            GetUserAttributesInput, GetUserInput, GetUserPermissionsInput,
            ImportPasswordCredentialInput, RequiredAction, ResetPasswordInput,
            SetUserAttributesInput, UnassignRoleInput, UpdateOwnLocaleInput, UpdateOwnProfileInput,
            UpdateUserInput, User, UserAttribute, UserFilter, UserSortField,
        },
        ports::{
            UserAttributeRepository, UserPolicy, UserRepository, UserRequiredActionRepository,
            UserRoleRepository, UserService,
        },
        value_objects::{CreateUserRequest, UpdateUserRequest},
    },
    webhook::{
        entities::{webhook_payload::WebhookPayload, webhook_trigger::WebhookTrigger},
        ports::WebhookRepository,
    },
};
use serde_json::json;

fn normalize_optional_email(email: Option<String>) -> Option<String> {
    email.and_then(|e| {
        let trimmed = e.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    })
}

#[derive(Clone, Debug)]
pub struct UserServiceImpl<R, U, C, UR, CR, H, RO, URA, W, SE, UAR, PPR, TRV>
where
    R: RealmRepository,
    U: UserRepository,
    C: ClientRepository,
    UR: UserRoleRepository,
    CR: CredentialRepository,
    H: HasherRepository,
    RO: RoleRepository,
    URA: UserRequiredActionRepository,
    W: WebhookRepository,
    SE: SecurityEventRepository,
    UAR: UserAttributeRepository,
    PPR: PasswordPolicyRepository,
    TRV: TokenRevocationPort,
{
    pub(crate) realm_repository: Arc<R>,
    pub(crate) user_repository: Arc<U>,
    pub(crate) credential_repository: Arc<CR>,
    pub(crate) hasher_repository: Arc<H>,
    pub(crate) user_role_repository: Arc<UR>,
    pub(crate) role_repository: Arc<RO>,
    pub(crate) user_required_action_repository: Arc<URA>,
    pub(crate) user_attribute_repository: Arc<UAR>,
    pub(crate) webhook_repository: Arc<W>,
    pub(crate) security_event_repository: Arc<SE>,
    pub(crate) password_policy_repository: Arc<PPR>,
    pub(crate) token_revocation: Arc<TRV>,

    pub(crate) policy: Arc<FerriskeyPolicy<U, C, UR>>,
}

impl<R, U, C, UR, CR, H, RO, URA, W, SE, UAR, PPR, TRV>
    UserServiceImpl<R, U, C, UR, CR, H, RO, URA, W, SE, UAR, PPR, TRV>
where
    R: RealmRepository,
    U: UserRepository,
    C: ClientRepository,
    UR: UserRoleRepository,
    CR: CredentialRepository,
    H: HasherRepository,
    RO: RoleRepository,
    URA: UserRequiredActionRepository,
    W: WebhookRepository,
    SE: SecurityEventRepository,
    UAR: UserAttributeRepository,
    PPR: PasswordPolicyRepository,
    TRV: TokenRevocationPort,
{
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        realm_repository: Arc<R>,
        user_repository: Arc<U>,
        credential_repository: Arc<CR>,
        hasher_repository: Arc<H>,
        user_role_repository: Arc<UR>,
        role_repository: Arc<RO>,
        user_required_action_repository: Arc<URA>,
        user_attribute_repository: Arc<UAR>,
        webhook_repository: Arc<W>,
        security_event_repository: Arc<SE>,
        password_policy_repository: Arc<PPR>,
        token_revocation: Arc<TRV>,
        policy: Arc<FerriskeyPolicy<U, C, UR>>,
    ) -> Self {
        Self {
            realm_repository,
            user_repository,
            credential_repository,
            hasher_repository,
            user_role_repository,
            role_repository,
            user_required_action_repository,
            user_attribute_repository,
            webhook_repository,
            security_event_repository,
            password_policy_repository,
            token_revocation,
            policy,
        }
    }

    async fn load_role_in_realm(
        &self,
        role_id: Uuid,
        scope: &RealmScope,
    ) -> Result<Role, CoreError> {
        self.role_repository
            .get_by_id(role_id)
            .await?
            .ok_or_else(|| {
                warn!(role_id = %role_id, "Role not found");
                CoreError::NotFound
            })?
            .in_realm(scope)
            .map(Scoped::into_inner)
    }

    /// Changing an account hands over what it holds, so the subject must
    /// hold it too: the account-side twin of the bound on `assign_role`.
    async fn ensure_can_manage_user(
        &self,
        identity: &Identity,
        realm: &Realm,
        target: &User,
    ) -> Result<(), CoreError> {
        if !self.policy.can_manage_user(identity, realm, target).await? {
            warn!(
                user_id = %target.id,
                "Refused a change to a user holding permissions the subject does not hold"
            );
            return Err(CoreError::Forbidden(
                "cannot change a user holding permissions you do not hold".to_string(),
            ));
        }

        Ok(())
    }
}

impl<R, U, C, UR, CR, H, RO, URA, W, SE, UAR, PPR, TRV> UserService
    for UserServiceImpl<R, U, C, UR, CR, H, RO, URA, W, SE, UAR, PPR, TRV>
where
    R: RealmRepository,
    U: UserRepository,
    C: ClientRepository,
    UR: UserRoleRepository,
    CR: CredentialRepository,
    H: HasherRepository,
    RO: RoleRepository,
    URA: UserRequiredActionRepository,
    W: WebhookRepository,
    SE: SecurityEventRepository,
    UAR: UserAttributeRepository,
    PPR: PasswordPolicyRepository,
    TRV: TokenRevocationPort,
{
    async fn delete_user(
        &self,
        identity: Identity,
        realm_name: String,
        user_id: Uuid,
    ) -> Result<u64, CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &realm_name).await?;
        let realm = scope.realm().clone();

        let realm_id = realm.id;
        ensure_policy(
            self.policy.can_delete_user(&identity, &realm).await,
            "insufficient permissions",
        )?;

        let user = self
            .user_repository
            .get_by_id(user_id)
            .await?
            .in_realm(&scope)?;
        self.ensure_can_manage_user(&identity, &realm, user.get())
            .await?;

        // Deleting the row cascades to the user's sessions without going
        // through the session store; end them first so their clients are told.
        self.token_revocation
            .revoke_all_user_access(user.get().id, realm_id.into())
            .await?;

        let count = self
            .user_repository
            .delete_user(&user)
            .await
            .map_err(|_| CoreError::InternalServerError)?;

        self.security_event_repository
            .store_event(
                SecurityEvent::new(
                    realm_id,
                    SecurityEventType::UserDeleted,
                    EventStatus::Success,
                    identity.id(),
                )
                .with_target("user".to_string(), user.get().id, None),
            )
            .await?;

        self.webhook_repository
            .notify(
                realm_id,
                WebhookPayload::new(
                    WebhookTrigger::UserDeleted,
                    realm_id.into(),
                    Some(user.into_inner()),
                ),
            )
            .await?;

        Ok(count)
    }

    async fn reset_password(
        &self,
        identity: Identity,
        input: ResetPasswordInput,
    ) -> Result<(), CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;
        let realm = scope.realm().clone();

        ensure_policy(
            self.policy.can_update_user(&identity, &realm).await,
            "insufficient permissions",
        )?;

        let policy = self
            .password_policy_repository
            .find_by_realm_id(realm.id.into())
            .await
            .map_err(|e| {
                error!(
                    "reset_password: failed to load password policy for realm {:?}: {e:?}",
                    realm.id
                );
                e
            })?
            .unwrap_or_else(|| PasswordPolicy::default(realm.id.into()));

        let target_user = self
            .user_repository
            .get_by_id(input.user_id)
            .await?
            .in_realm(&scope)?
            .into_inner();
        self.ensure_can_manage_user(&identity, &realm, &target_user)
            .await?;

        let username = target_user.username.clone();
        let email_local_buf = target_user
            .email
            .as_deref()
            .and_then(|e| e.split('@').next())
            .map(str::to_string);
        let (username_ref, email_local_ref) = (Some(username.as_str()), email_local_buf.as_deref());

        validator::validate(&input.password, &policy, username_ref, email_local_ref).map_err(
            |e| {
                warn!(
                    "reset_password: password policy violation for user {}: {e:?}",
                    input.user_id
                );
                violations_to_core_error(e)
            },
        )?;

        let hash_result = self
            .hasher_repository
            .hash_password(&input.password)
            .await
            .map_err(|e| {
                error!(
                    "reset_password: failed to hash password for user {}: {e:?}",
                    input.user_id
                );
                CoreError::HashPasswordError(e.to_string())
            })?;

        self.credential_repository
            .set_password_credential(input.user_id, hash_result, input.temporary)
            .await
            .map_err(|e| {
                error!(
                    "reset_password: failed to store the password credential for user {}: {e:?}",
                    input.user_id
                );
                CoreError::CreateCredentialError
            })?;

        self.token_revocation
            .revoke_all_user_access(input.user_id, realm.id.into())
            .await?;

        self.security_event_repository
            .store_event(
                SecurityEvent::new(
                    realm.id,
                    SecurityEventType::PasswordReset,
                    EventStatus::Success,
                    identity.id(),
                )
                .with_target("user".to_string(), input.user_id, None),
            )
            .await
            .map_err(|e| {
                error!(
                    "reset_password: failed to store security event for user {}: {e:?}",
                    input.user_id
                );
                e
            })?;

        // @TODO: webhook call action

        Ok(())
    }

    async fn import_password_credential(
        &self,
        identity: Identity,
        input: ImportPasswordCredentialInput,
    ) -> Result<(), CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;
        let realm = scope.realm().clone();

        ensure_policy(
            self.policy.can_update_user(&identity, &realm).await,
            "insufficient permissions",
        )?;

        let target = self
            .user_repository
            .get_by_id(input.user_id)
            .await?
            .in_realm(&scope)?;
        self.ensure_can_manage_user(&identity, &realm, target.get())
            .await?;

        self.hasher_repository
            .validate_hash(&input.algorithm, &input.secret_data, input.hash_iterations)
            .map_err(|e| {
                warn!(
                    "import_password_credential: rejected hash for user {}: {e}",
                    input.user_id
                );
                CoreError::InvalidPasswordHash(e.to_string())
            })?;

        let has_password = self
            .credential_repository
            .has_password_credential(input.user_id)
            .await
            .map_err(|e| {
                error!(
                    "import_password_credential: failed to check password credential for user {}: {e:?}",
                    input.user_id
                );
                CoreError::GetPasswordCredentialError
            })?;

        if has_password {
            return Err(CoreError::PasswordCredentialAlreadyExists);
        }

        let hash_result = HashResult::new(
            input.secret_data,
            input.salt.unwrap_or_default(),
            input.hash_iterations,
            input.algorithm,
        );

        self.credential_repository
            .create_credential(
                input.user_id,
                "password".into(),
                hash_result,
                "".into(),
                input.temporary,
            )
            .await
            .map_err(|e| {
                error!(
                    "import_password_credential: failed to create password credential for user {}: {e:?}",
                    input.user_id
                );
                CoreError::CreateCredentialError
            })?;

        self.security_event_repository
            .store_event(
                SecurityEvent::new(
                    realm.id,
                    SecurityEventType::PasswordImported,
                    EventStatus::Success,
                    identity.id(),
                )
                .with_target("user".to_string(), input.user_id, None),
            )
            .await
            .map_err(|e| {
                error!(
                    "import_password_credential: failed to store security event for user {}: {e:?}",
                    input.user_id
                );
                e
            })?;

        Ok(())
    }

    async fn update_user(
        &self,
        identity: Identity,
        input: UpdateUserInput,
    ) -> Result<User, CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;
        let realm = scope.realm().clone();

        let realm_id = realm.id;
        ensure_policy(
            self.policy.can_update_user(&identity, &realm).await,
            "You are not allowed to update users in this realm.",
        )?;

        let existing = self
            .user_repository
            .get_by_id(input.user_id)
            .await?
            .in_realm(&scope)?;
        self.ensure_can_manage_user(&identity, &realm, existing.get())
            .await?;
        let is_being_disabled = existing.get().enabled && !input.enabled;

        if let Some(ref required_actions) = input.required_actions {
            let wants_passkey = required_actions.iter().any(|a| a == "configure_passkey");
            if wants_passkey {
                let credentials = self
                    .credential_repository
                    .get_credentials_by_user_id(existing.get().id)
                    .await
                    .map_err(|_| CoreError::InternalServerError)?;
                if credentials.is_empty() {
                    return Err(CoreError::InvalidRequiredAction(
                        "Cannot assign configure_passkey to a user with no credentials".into(),
                    ));
                }
            }
        }

        let user = self
            .user_repository
            .update_user(
                &existing,
                UpdateUserRequest {
                    username: None,
                    email: normalize_optional_email(input.email),
                    email_verified: input.email_verified.unwrap_or(false),
                    enabled: input.enabled,
                    firstname: input.firstname,
                    lastname: input.lastname,
                    required_actions: None,
                },
            )
            .await?;

        if is_being_disabled {
            self.token_revocation
                .revoke_all_user_access(user.id, realm_id.into())
                .await?;
        }

        if let Some(required_actions) = input.required_actions {
            self.user_required_action_repository
                .clear_required_actions(user.id)
                .await
                .map_err(|_| CoreError::InternalServerError)?;

            for action in required_actions {
                let required_action: RequiredAction = RequiredAction::try_from(action.clone())
                    .map_err(|_| CoreError::InvalidRequiredAction(action))?;
                self.user_required_action_repository
                    .add_required_action(user.id, required_action)
                    .await
                    .map_err(|_| CoreError::InternalServerError)?;
            }
        }

        self.webhook_repository
            .notify(
                realm_id,
                WebhookPayload::new(
                    WebhookTrigger::UserUpdated,
                    realm_id.into(),
                    Some(user.clone()),
                ),
            )
            .await?;

        Ok(user)
    }

    async fn list_users(
        &self,
        identity: Identity,
        realm_name: String,
        request: PageRequest<UserFilter, UserSortField>,
    ) -> Result<Page<User>, CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &realm_name).await?;

        ensure_policy(
            self.policy.can_view_user(&identity, scope.realm()).await,
            "You are not allowed to view users in this realm.",
        )?;

        self.user_repository.list(&scope, &request).await
    }

    async fn assign_role(
        &self,
        identity: Identity,
        input: AssignRoleInput,
    ) -> Result<(), CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;
        let realm = scope.realm().clone();

        let realm_id = realm.id;

        ensure_policy(
            self.policy.can_update_user(&identity, &realm).await,
            "insufficient permissions",
        )?;

        self.user_repository
            .get_by_id(input.user_id)
            .await?
            .in_realm(&scope)?;
        let role = self.load_role_in_realm(input.role_id, &scope).await?;
        ensure_can_change_client_role(self.policy.as_ref(), &identity, &realm, role.client_id)
            .await?;

        // Holding a role is holding its permissions: assigning one is granting
        // them, so the same bound applies as when editing a role.
        if !self
            .policy
            .can_grant_permissions(&identity, &realm, &role.permissions)
            .await?
        {
            return Err(CoreError::Forbidden(
                "cannot assign a role granting permissions you do not hold".to_string(),
            ));
        }

        self.user_role_repository
            .assign_role(input.user_id, input.role_id)
            .await
            .map_err(|_| CoreError::InternalServerError)?;

        self.security_event_repository
            .store_event(
                SecurityEvent::new(
                    realm_id,
                    SecurityEventType::RoleAssigned,
                    EventStatus::Success,
                    identity.id(),
                )
                .with_target(
                    "user".to_string(),
                    input.user_id,
                    Some(role.name.clone()),
                ),
            )
            .await?;

        self.webhook_repository
            .notify(
                realm_id,
                WebhookPayload::new(
                    WebhookTrigger::UserRoleAssigned,
                    realm_id.into(),
                    Some(role.clone()),
                ),
            )
            .await?;

        Ok(())
    }

    async fn bulk_delete_users(
        &self,
        identity: Identity,
        input: BulkDeleteUsersInput,
    ) -> Result<u64, CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;
        let realm = scope.realm().clone();

        let realm_id = realm.id;

        ensure_policy(
            self.policy.can_delete_user(&identity, &realm).await,
            "insufficient permissions",
        )?;

        let mut ids = Vec::with_capacity(input.ids.len());
        for user_id in &input.ids {
            let user = match self.user_repository.get_by_id(*user_id).await {
                Ok(user) => user,
                Err(CoreError::NotFound) => continue,
                Err(e) => return Err(e),
            };
            let Ok(user) = user.in_realm(&scope) else {
                continue;
            };
            if user.get().client_id.is_none() {
                self.ensure_can_manage_user(&identity, &realm, user.get())
                    .await?;
                ids.push(*user_id);
            }
        }

        for user_id in &ids {
            self.token_revocation
                .revoke_all_user_access(*user_id, realm_id.into())
                .await?;
        }

        let count = self
            .user_repository
            .bulk_delete_user(realm_id, ids.clone())
            .await
            .map_err(|_| CoreError::InternalServerError)?;

        self.security_event_repository
            .store_event(
                SecurityEvent::new(
                    realm_id,
                    SecurityEventType::UserDeleted,
                    EventStatus::Success,
                    identity.id(),
                )
                .with_details(json!({ "user_ids": ids })),
            )
            .await?;

        self.webhook_repository
            .notify(
                realm_id,
                WebhookPayload::new(WebhookTrigger::UserBulkDeleted, realm_id.into(), Some(ids)),
            )
            .await?;

        Ok(count)
    }

    async fn create_user(
        &self,
        identity: Identity,
        input: CreateUserInput,
    ) -> Result<User, CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;
        let realm = scope.realm().clone();

        let realm_id = realm.id;
        ensure_policy(
            self.policy.can_create_user(&identity, &realm).await,
            "insufficient permissions",
        )?;

        if let Some(id) = input.id {
            match self.user_repository.get_by_id(id).await {
                Ok(_) => return Err(CoreError::UserIdAlreadyExists),
                Err(CoreError::NotFound) => {}
                Err(error) => return Err(error),
            }
        }

        let mut user = self
            .user_repository
            .create_user(CreateUserRequest {
                id: input.id,
                client_id: None,
                realm_id,
                username: input.username,
                firstname: input.firstname,
                lastname: input.lastname,
                email: normalize_optional_email(input.email),
                email_verified: input.email_verified.unwrap_or(false),
                enabled: true,
            })
            .await?;

        user.realm = Some(realm);

        self.security_event_repository
            .store_event(
                SecurityEvent::new(
                    realm_id,
                    SecurityEventType::UserCreated,
                    EventStatus::Success,
                    identity.id(),
                )
                .with_target("user".to_string(), user.id, None),
            )
            .await?;

        self.webhook_repository
            .notify(
                realm_id,
                WebhookPayload::new(
                    WebhookTrigger::UserCreated,
                    realm_id.into(),
                    Some(user.clone()),
                ),
            )
            .await?;

        Ok(user)
    }

    async fn get_user(&self, identity: Identity, input: GetUserInput) -> Result<User, CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;
        let realm = scope.realm().clone();

        ensure_policy(
            self.policy.can_view_user(&identity, &realm).await,
            "insufficient permissions",
        )?;

        self.user_repository
            .get_by_id(input.user_id)
            .await?
            .in_realm(&scope)
            .map(Scoped::into_inner)
    }

    async fn get_own_profile(
        &self,
        identity: Identity,
        input: GetOwnProfileInput,
    ) -> Result<User, CoreError> {
        if !identity.is_regular_user() {
            return Err(CoreError::Forbidden("is not user".to_string()));
        }

        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;

        self.user_repository
            .get_by_id(identity.id())
            .await?
            .in_realm(&scope)
            .map(Scoped::into_inner)
    }

    async fn update_own_profile(
        &self,
        identity: Identity,
        input: UpdateOwnProfileInput,
    ) -> Result<User, CoreError> {
        if !identity.is_regular_user() {
            return Err(CoreError::Forbidden("is not user".to_string()));
        }

        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;

        let existing = self
            .user_repository
            .get_by_id(identity.id())
            .await?
            .in_realm(&scope)?;

        let username = match input.username {
            Some(username) if username != existing.get().username => {
                let edit_username_enabled = self
                    .realm_repository
                    .get_realm_settings(scope.id())
                    .await?
                    .map(|settings| settings.edit_username_enabled)
                    .unwrap_or(false);

                if !edit_username_enabled {
                    return Err(CoreError::Forbidden(
                        "username editing is disabled for this realm".to_string(),
                    ));
                }

                Some(username)
            }
            _ => None,
        };

        let email = normalize_optional_email(input.email);
        // A changed email has not been verified under its new value, whatever
        // the old address's verification status was.
        let email_verified = match &email {
            Some(email) if Some(email) != existing.get().email.as_ref() => false,
            _ => existing.get().email_verified,
        };

        let enabled = existing.get().enabled;

        self.user_repository
            .update_user(
                &existing,
                UpdateUserRequest {
                    username,
                    firstname: input.firstname,
                    lastname: input.lastname,
                    email,
                    email_verified,
                    enabled,
                    required_actions: None,
                },
            )
            .await
    }

    async fn update_own_locale(
        &self,
        identity: Identity,
        input: UpdateOwnLocaleInput,
    ) -> Result<User, CoreError> {
        if !identity.is_regular_user() {
            return Err(CoreError::Forbidden("is not user".to_string()));
        }

        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;

        let user = self
            .user_repository
            .get_by_id(identity.id())
            .await?
            .in_realm(&scope)?;

        self.user_repository
            .update_locale(&user, input.locale)
            .await
    }

    async fn unassign_role(
        &self,
        identity: Identity,
        input: UnassignRoleInput,
    ) -> Result<(), CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;
        let realm = scope.realm().clone();

        let realm_id = realm.id;
        ensure_policy(
            self.policy.can_update_user(&identity, &realm).await,
            "insufficient permissions",
        )?;

        let target = self
            .user_repository
            .get_by_id(input.user_id)
            .await?
            .in_realm(&scope)?;
        self.ensure_can_manage_user(&identity, &realm, target.get())
            .await?;
        let role = self.load_role_in_realm(input.role_id, &scope).await?;
        ensure_can_change_client_role(self.policy.as_ref(), &identity, &realm, role.client_id)
            .await?;

        self.user_role_repository
            .revoke_role(input.user_id, input.role_id)
            .await
            .map_err(|_| CoreError::InternalServerError)?;

        self.security_event_repository
            .store_event(
                SecurityEvent::new(
                    realm_id,
                    SecurityEventType::RoleUnassigned,
                    EventStatus::Success,
                    identity.id(),
                )
                .with_target(
                    "user".to_string(),
                    input.user_id,
                    Some(role.name.clone()),
                ),
            )
            .await?;

        self.webhook_repository
            .notify(
                realm_id,
                WebhookPayload::new(
                    WebhookTrigger::UserUpdated,
                    realm_id.into(),
                    Some(role.clone()),
                ),
            )
            .await?;

        Ok(())
    }

    async fn get_user_permissions(
        &self,
        identity: Identity,
        input: GetUserPermissionsInput,
    ) -> Result<Vec<Permissions>, CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;
        let realm = scope.realm().clone();

        ensure_policy(
            self.policy
                .can_view_user_permissions(&identity, &realm, input.user_id)
                .await,
            "insufficient permissions",
        )?;

        let user = self
            .user_repository
            .get_by_id(input.user_id)
            .await?
            .in_realm(&scope)?;

        let permissions = self
            .policy
            .get_permission_for_target_realm(user.get(), &realm)
            .await?;

        Ok(permissions.into_iter().collect())
    }

    async fn get_user_roles(
        &self,
        identity: Identity,
        input: GetUserRolesInput,
    ) -> Result<Vec<Role>, CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;
        let realm = scope.realm().clone();

        ensure_policy(
            self.policy.can_view_role(&identity, &realm).await,
            "insufficient permissions",
        )?;

        self.user_repository
            .get_by_id(input.user_id)
            .await?
            .in_realm(&scope)?;

        self.user_role_repository
            .get_user_roles(input.user_id)
            .await
            .map_err(|_| CoreError::InternalServerError)
    }

    async fn get_user_attributes(
        &self,
        identity: Identity,
        input: GetUserAttributesInput,
    ) -> Result<Vec<UserAttribute>, CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;
        let realm = scope.realm().clone();

        ensure_policy(
            self.policy.can_view_user(&identity, &realm).await,
            "insufficient permissions",
        )?;

        self.user_repository
            .get_by_id(input.user_id)
            .await?
            .in_realm(&scope)?;

        self.user_attribute_repository
            .list_by_user_id(input.user_id)
            .await
    }

    async fn set_user_attributes(
        &self,
        identity: Identity,
        input: SetUserAttributesInput,
    ) -> Result<Vec<UserAttribute>, CoreError> {
        if input.attributes.keys().any(|key| key.trim().is_empty()) {
            return Err(CoreError::Invalid);
        }

        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;
        let realm = scope.realm().clone();

        ensure_policy(
            self.policy.can_update_user(&identity, &realm).await,
            "insufficient permissions",
        )?;

        let target = self
            .user_repository
            .get_by_id(input.user_id)
            .await?
            .in_realm(&scope)?;
        self.ensure_can_manage_user(&identity, &realm, target.get())
            .await?;

        self.user_attribute_repository
            .upsert_many(input.user_id, scope.id(), input.attributes)
            .await
    }

    async fn delete_user_attribute(
        &self,
        identity: Identity,
        input: DeleteUserAttributeInput,
    ) -> Result<(), CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &input.realm_name).await?;
        let realm = scope.realm().clone();

        ensure_policy(
            self.policy.can_update_user(&identity, &realm).await,
            "insufficient permissions",
        )?;

        let target = self
            .user_repository
            .get_by_id(input.user_id)
            .await?
            .in_realm(&scope)?;
        self.ensure_can_manage_user(&identity, &realm, target.get())
            .await?;

        self.user_attribute_repository
            .delete_by_key(input.user_id, input.key)
            .await
    }

    async fn unlock_user(
        &self,
        identity: Identity,
        realm_name: String,
        user_id: Uuid,
    ) -> Result<(), CoreError> {
        let scope = RealmScope::resolve(self.realm_repository.as_ref(), &realm_name).await?;
        let realm = scope.realm().clone();

        ensure_policy(
            self.policy.can_update_user(&identity, &realm).await,
            "insufficient permissions",
        )?;

        let user = self
            .user_repository
            .get_by_id(user_id)
            .await?
            .in_realm(&scope)?;
        self.ensure_can_manage_user(&identity, &realm, user.get())
            .await?;

        let username = user.get().username.clone();
        let outcome = self.user_repository.unlock_user(&user).await?;

        if outcome.transitioned() {
            if let Err(err) = self
                .security_event_repository
                .store_event(
                    SecurityEvent::new(
                        realm.id,
                        SecurityEventType::AccountUnlocked,
                        EventStatus::Success,
                        identity.id(),
                    )
                    .with_target("user".to_string(), user_id, Some(username.clone()))
                    .with_details(json!({
                        "was_permanently_locked": outcome.was_permanently_locked,
                        "was_temporarily_locked": outcome.was_temporarily_locked,
                        "previous_consecutive_lockouts": outcome.previous_consecutive_lockouts,
                    })),
                )
                .await
            {
                tracing::warn!(%user_id, error = %err, "failed to store account_unlocked security event");
            }

            if let Err(err) = self
                .webhook_repository
                .notify(
                    realm.id,
                    WebhookPayload::new(
                        WebhookTrigger::UserUnlocked,
                        user_id,
                        Some(crate::domain::user::lockout::UserUnlockedWebhookPayload {
                            user_id,
                            username,
                            was_permanently_locked: outcome.was_permanently_locked,
                            was_temporarily_locked: outcome.was_temporarily_locked,
                            previous_consecutive_lockouts: outcome.previous_consecutive_lockouts,
                        }),
                    ),
                )
                .await
            {
                tracing::warn!(%user_id, error = %err, "failed to dispatch user.unlocked webhook");
            }
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{
        client::ports::MockClientRepository,
        common::services::tests::{
            create_test_realm_with_name, create_test_user_identity_with_realm,
            create_test_user_with_params_and_realm,
        },
        credential::ports::MockCredentialRepository,
        crypto::MockHasherRepository,
        password_policy::repository::MockPasswordPolicyRepository,
        realm::{
            entities::{Realm, Unscoped},
            ports::MockRealmRepository,
        },
        role::ports::MockRoleRepository,
        seawatch::ports::MockSecurityEventRepository,
        session::ports::MockTokenRevocationPort,
        user::ports::{
            MockUserAttributeRepository, MockUserRepository, MockUserRequiredActionRepository,
            MockUserRoleRepository,
        },
        webhook::{entities::webhook_payload::WebhookPayload, ports::MockWebhookRepository},
    };

    type TestUserService = UserServiceImpl<
        MockRealmRepository,
        MockUserRepository,
        MockClientRepository,
        MockUserRoleRepository,
        MockCredentialRepository,
        MockHasherRepository,
        MockRoleRepository,
        MockUserRequiredActionRepository,
        MockWebhookRepository,
        MockSecurityEventRepository,
        MockUserAttributeRepository,
        MockPasswordPolicyRepository,
        MockTokenRevocationPort,
    >;

    struct UserServiceTestBuilder {
        realm_repo: Arc<MockRealmRepository>,
        user_repo: Arc<MockUserRepository>,
        credential_repo: Arc<MockCredentialRepository>,
        hasher_repo: Arc<MockHasherRepository>,
        user_role_repo: Arc<MockUserRoleRepository>,
        role_repo: Arc<MockRoleRepository>,
        user_required_action_repo: Arc<MockUserRequiredActionRepository>,
        user_attribute_repo: Arc<MockUserAttributeRepository>,
        webhook_repo: Arc<MockWebhookRepository>,
        client_repo: Arc<MockClientRepository>,
        security_event_repo: Arc<MockSecurityEventRepository>,
        password_policy_repo: Arc<MockPasswordPolicyRepository>,
        token_revocation: Arc<MockTokenRevocationPort>,
    }

    impl UserServiceTestBuilder {
        pub fn new() -> Self {
            Self {
                realm_repo: Arc::new(MockRealmRepository::new()),
                user_repo: Arc::new(MockUserRepository::new()),
                credential_repo: Arc::new(MockCredentialRepository::new()),
                hasher_repo: Arc::new(MockHasherRepository::new()),
                user_role_repo: Arc::new(MockUserRoleRepository::new()),
                role_repo: Arc::new(MockRoleRepository::new()),
                user_required_action_repo: Arc::new(MockUserRequiredActionRepository::new()),
                user_attribute_repo: Arc::new(MockUserAttributeRepository::new()),
                webhook_repo: Arc::new(MockWebhookRepository::new()),
                client_repo: Arc::new(MockClientRepository::new()),
                security_event_repo: Arc::new(MockSecurityEventRepository::new()),
                password_policy_repo: Arc::new(MockPasswordPolicyRepository::new()),
                token_revocation: Arc::new(MockTokenRevocationPort::new()),
            }
        }

        fn with_user_access_revoked(mut self, user_id: uuid::Uuid, times: usize) -> Self {
            let expectation = Arc::get_mut(&mut self.token_revocation)
                .unwrap()
                .expect_revoke_all_user_access();

            if times == 0 {
                expectation.never();
            } else {
                expectation
                    .withf(move |uid, _realm_id| *uid == user_id)
                    .times(times)
                    .returning(|_, _| Box::pin(async { Ok(()) }));
            }
            self
        }

        fn with_realm(mut self, realm_name: String, realm: Realm) -> Self {
            Arc::get_mut(&mut self.realm_repo)
                .unwrap()
                .expect_get_by_name()
                .with(mockall::predicate::eq(realm_name))
                .times(1)
                .return_once(move |_| Box::pin(async move { Ok(Some(realm)) }));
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
                .returning(move |_| {
                    let roles = roles.clone();
                    Box::pin(async move { Ok(roles) })
                });
            self
        }

        fn with_create_user_success(mut self, created_user: User) -> Self {
            Arc::get_mut(&mut self.user_repo)
                .unwrap()
                .expect_create_user()
                .times(1)
                .return_once(move |_| Box::pin(async move { Ok(created_user) }));
            Arc::get_mut(&mut self.security_event_repo)
                .unwrap()
                .expect_store_event()
                .times(1)
                .return_once(|_| Box::pin(async move { Ok(()) }));
            self
        }

        fn with_create_user_expecting_id(
            mut self,
            expected_id: Option<uuid::Uuid>,
            created_user: User,
        ) -> Self {
            Arc::get_mut(&mut self.user_repo)
                .unwrap()
                .expect_create_user()
                .withf(move |request: &CreateUserRequest| request.id == expected_id)
                .times(1)
                .return_once(move |_| Box::pin(async move { Ok(created_user) }));
            Arc::get_mut(&mut self.security_event_repo)
                .unwrap()
                .expect_store_event()
                .times(1)
                .return_once(|_| Box::pin(async move { Ok(()) }));
            self
        }

        fn with_no_user_created(mut self) -> Self {
            Arc::get_mut(&mut self.user_repo)
                .unwrap()
                .expect_create_user()
                .never();
            self
        }

        fn with_id_available(mut self, id: uuid::Uuid) -> Self {
            Arc::get_mut(&mut self.user_repo)
                .unwrap()
                .expect_get_by_id()
                .with(mockall::predicate::eq(id))
                .times(1)
                .return_once(|_| Box::pin(async move { Err(CoreError::NotFound) }));
            self
        }

        fn with_id_taken(mut self, user: User) -> Self {
            Arc::get_mut(&mut self.user_repo)
                .unwrap()
                .expect_get_by_id()
                .with(mockall::predicate::eq(user.id))
                .times(1)
                .return_once(move |_| Box::pin(async move { Ok(Unscoped::new(user)) }));
            self
        }

        fn with_no_id_lookup(mut self) -> Self {
            Arc::get_mut(&mut self.user_repo)
                .unwrap()
                .expect_get_by_id()
                .never();
            self
        }

        fn with_create_user_email_exists(mut self) -> Self {
            Arc::get_mut(&mut self.user_repo)
                .unwrap()
                .expect_create_user()
                .times(1)
                .return_once(move |_| Box::pin(async move { Err(CoreError::EmailAlreadyExists) }));
            self
        }

        fn with_update_user_success(mut self, user_id: uuid::Uuid, updated_user: User) -> Self {
            Arc::get_mut(&mut self.user_repo)
                .unwrap()
                .expect_update_user()
                .with(
                    mockall::predicate::function(move |user: &Scoped<User>| {
                        user.get().id == user_id
                    }),
                    mockall::predicate::always(),
                )
                .times(1)
                .return_once(move |_, _| Box::pin(async move { Ok(updated_user) }));
            self
        }

        fn with_update_user_email_exists(mut self, user_id: uuid::Uuid) -> Self {
            Arc::get_mut(&mut self.user_repo)
                .unwrap()
                .expect_update_user()
                .with(
                    mockall::predicate::function(move |user: &Scoped<User>| {
                        user.get().id == user_id
                    }),
                    mockall::predicate::always(),
                )
                .times(1)
                .return_once(move |_, _| {
                    Box::pin(async move { Err(CoreError::EmailAlreadyExists) })
                });
            self
        }

        /// Stub the `get_by_id` that `load_role_in_realm` performs.
        fn with_role(mut self, role: crate::domain::role::entities::Role) -> Self {
            Arc::get_mut(&mut self.role_repo)
                .unwrap()
                .expect_get_by_id()
                .with(mockall::predicate::eq(role.id))
                .times(1)
                .return_once(move |_| Box::pin(async move { Ok(Some(Unscoped::new(role))) }));
            self
        }

        fn with_target_user(mut self, user: User) -> Self {
            Arc::get_mut(&mut self.user_repo)
                .unwrap()
                .expect_get_by_id()
                .with(mockall::predicate::eq(user.id))
                .times(1)
                .return_once(move |_| Box::pin(async move { Ok(Unscoped::new(user)) }));
            self
        }

        /// A target holding no role, so any admin may change its account.
        fn with_unprivileged_target(self, user: User) -> Self {
            let user_id = user.id;
            self.with_target_user(user)
                .with_user_permissions(user_id, Vec::new())
        }

        fn with_role_assignment_success(
            mut self,
            user_id: uuid::Uuid,
            role_id: uuid::Uuid,
        ) -> Self {
            Arc::get_mut(&mut self.user_role_repo)
                .unwrap()
                .expect_assign_role()
                .with(
                    mockall::predicate::eq(user_id),
                    mockall::predicate::eq(role_id),
                )
                .times(1)
                .return_once(|_, _| Box::pin(async move { Ok(()) }));
            Arc::get_mut(&mut self.security_event_repo)
                .unwrap()
                .expect_store_event()
                .times(1)
                .return_once(|_| Box::pin(async move { Ok(()) }));
            Arc::get_mut(&mut self.webhook_repo)
                .unwrap()
                .expect_notify::<crate::domain::role::entities::Role>()
                .times(1)
                .return_once(|_, _| Box::pin(async move { Ok(()) }));
            self
        }

        fn with_webhook_notify(mut self) -> Self {
            Arc::get_mut(&mut self.webhook_repo)
                .unwrap()
                .expect_notify::<User>()
                .times(1)
                .return_once(|_, _: WebhookPayload<User>| Box::pin(async move { Ok(()) }));
            self
        }

        fn build(self) -> TestUserService {
            use crate::domain::common::policies::FerriskeyPolicy;

            let policy = FerriskeyPolicy::new(
                self.user_repo.clone(),
                self.client_repo.clone(),
                self.user_role_repo.clone(),
            );

            UserServiceImpl::new(
                self.realm_repo,
                self.user_repo,
                self.credential_repo,
                self.hasher_repo,
                self.user_role_repo,
                self.role_repo,
                self.user_required_action_repo,
                self.user_attribute_repo,
                self.webhook_repo,
                self.security_event_repo,
                self.password_policy_repo,
                self.token_revocation,
                Arc::new(policy),
            )
        }
    }

    fn create_admin_role(realm: &Realm) -> crate::domain::role::entities::Role {
        crate::domain::role::entities::Role {
            id: uuid::Uuid::new_v4(),
            name: "admin".to_string(),
            description: None,
            permissions: vec![
                crate::domain::role::entities::permission::Permissions::ManageUsers.name(),
            ],
            realm_id: realm.id,
            client_id: None,
            client: None,
            require_mfa: false,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        }
    }

    #[tokio::test]
    async fn test_create_user_with_duplicate_email_in_same_realm_fails() {
        let realm = create_test_realm_with_name("test-realm");
        let identity = create_test_user_identity_with_realm(&realm);
        let admin_role = create_admin_role(&realm);

        let user_id = match &identity {
            Identity::User(u) => u.id,
            _ => panic!("Expected user identity"),
        };

        // Repository returns EmailAlreadyExists when constraint is violated
        let service = UserServiceTestBuilder::new()
            .with_realm("test-realm".to_string(), realm.clone())
            .with_user_permissions(user_id, vec![admin_role])
            .with_create_user_email_exists()
            .build();

        let input = CreateUserInput {
            id: None,
            realm_name: "test-realm".to_string(),
            username: "new_user".to_string(),
            firstname: Some("New".to_string()),
            lastname: Some("User".to_string()),
            email: Some("test@example.com".to_string()),
            email_verified: Some(false),
        };

        let result = service.create_user(identity, input).await;

        assert!(result.is_err());
        assert!(matches!(result.unwrap_err(), CoreError::EmailAlreadyExists));
    }

    #[tokio::test]
    async fn test_create_user_with_unique_email_succeeds() {
        let realm = create_test_realm_with_name("test-realm");
        let identity = create_test_user_identity_with_realm(&realm);
        let admin_role = create_admin_role(&realm);

        let user_id = match &identity {
            Identity::User(u) => u.id,
            _ => panic!("Expected user identity"),
        };

        let new_user = create_test_user_with_params_and_realm(
            &realm,
            "new_user",
            "unique@example.com".to_string(),
            true,
        );

        let service = UserServiceTestBuilder::new()
            .with_realm("test-realm".to_string(), realm.clone())
            .with_user_permissions(user_id, vec![admin_role])
            .with_create_user_success(new_user.clone())
            .with_webhook_notify()
            .build();

        let input = CreateUserInput {
            id: None,
            realm_name: "test-realm".to_string(),
            username: "new_user".to_string(),
            firstname: Some("New".to_string()),
            lastname: Some("User".to_string()),
            email: Some("unique@example.com".to_string()),
            email_verified: Some(false),
        };

        let result = service.create_user(identity, input).await;

        assert!(result.is_ok());
        let created_user = result.unwrap();
        assert_eq!(created_user.email, Some("unique@example.com".to_string()));
    }

    fn create_user_input(id: Option<uuid::Uuid>) -> CreateUserInput {
        CreateUserInput {
            id,
            realm_name: "test-realm".to_string(),
            username: "imported_user".to_string(),
            firstname: Some("Imported".to_string()),
            lastname: Some("User".to_string()),
            email: Some("imported@example.com".to_string()),
            email_verified: Some(false),
        }
    }

    #[tokio::test]
    async fn test_create_user_forwards_a_supplied_id_to_the_repository() {
        let realm = create_test_realm_with_name("test-realm");
        let identity = create_test_user_identity_with_realm(&realm);
        let admin_role = create_admin_role(&realm);

        let user_id = match &identity {
            Identity::User(u) => u.id,
            _ => panic!("Expected user identity"),
        };

        let supplied = uuid::Uuid::new_v4();
        let new_user = create_test_user_with_params_and_realm(
            &realm,
            "imported_user",
            "imported@example.com".to_string(),
            true,
        );

        let service = UserServiceTestBuilder::new()
            .with_realm("test-realm".to_string(), realm.clone())
            .with_user_permissions(user_id, vec![admin_role])
            .with_id_available(supplied)
            .with_create_user_expecting_id(Some(supplied), new_user.clone())
            .with_webhook_notify()
            .build();

        let result = service
            .create_user(identity, create_user_input(Some(supplied)))
            .await;

        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn test_create_user_with_a_taken_id_fails_without_inserting() {
        let realm = create_test_realm_with_name("test-realm");
        let identity = create_test_user_identity_with_realm(&realm);
        let admin_role = create_admin_role(&realm);

        let user_id = match &identity {
            Identity::User(u) => u.id,
            _ => panic!("Expected user identity"),
        };

        let existing = create_test_user_with_params_and_realm(
            &realm,
            "already_there",
            "already@example.com".to_string(),
            true,
        );

        let service = UserServiceTestBuilder::new()
            .with_realm("test-realm".to_string(), realm.clone())
            .with_user_permissions(user_id, vec![admin_role])
            .with_id_taken(existing.clone())
            .with_no_user_created()
            .build();

        let result = service
            .create_user(identity, create_user_input(Some(existing.id)))
            .await;

        assert!(matches!(
            result.unwrap_err(),
            CoreError::UserIdAlreadyExists
        ));
    }

    #[tokio::test]
    async fn test_create_user_without_an_id_does_not_look_for_a_collision() {
        let realm = create_test_realm_with_name("test-realm");
        let identity = create_test_user_identity_with_realm(&realm);
        let admin_role = create_admin_role(&realm);

        let user_id = match &identity {
            Identity::User(u) => u.id,
            _ => panic!("Expected user identity"),
        };

        let new_user = create_test_user_with_params_and_realm(
            &realm,
            "imported_user",
            "imported@example.com".to_string(),
            true,
        );

        let service = UserServiceTestBuilder::new()
            .with_realm("test-realm".to_string(), realm.clone())
            .with_user_permissions(user_id, vec![admin_role])
            .with_no_id_lookup()
            .with_create_user_expecting_id(None, new_user.clone())
            .with_webhook_notify()
            .build();

        let result = service.create_user(identity, create_user_input(None)).await;

        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn test_update_user_with_another_users_email_fails() {
        let realm = create_test_realm_with_name("test-realm");
        let identity = create_test_user_identity_with_realm(&realm);
        let admin_role = create_admin_role(&realm);

        let user_id = match &identity {
            Identity::User(u) => u.id,
            _ => panic!("Expected user identity"),
        };

        let user_to_update = create_test_user_with_params_and_realm(
            &realm,
            "user_to_update",
            "original@example.com".to_string(),
            true,
        );

        // Repository returns EmailAlreadyExists when constraint is violated
        let service = UserServiceTestBuilder::new()
            .with_realm("test-realm".to_string(), realm.clone())
            .with_user_permissions(user_id, vec![admin_role])
            .with_unprivileged_target(user_to_update.clone())
            .with_update_user_email_exists(user_to_update.id)
            .build();

        let input = UpdateUserInput {
            realm_name: "test-realm".to_string(),
            user_id: user_to_update.id,
            firstname: Some("Updated".to_string()),
            lastname: Some("User".to_string()),
            email: Some("taken@example.com".to_string()), // Email belongs to another user
            email_verified: Some(true),
            enabled: true,
            required_actions: None,
        };

        let result = service.update_user(identity, input).await;

        assert!(result.is_err());
        assert!(matches!(result.unwrap_err(), CoreError::EmailAlreadyExists));
    }

    #[tokio::test]
    async fn test_update_user_keeping_own_email_succeeds() {
        let realm = create_test_realm_with_name("test-realm");
        let identity = create_test_user_identity_with_realm(&realm);
        let admin_role = create_admin_role(&realm);

        let user_id = match &identity {
            Identity::User(u) => u.id,
            _ => panic!("Expected user identity"),
        };

        let mut user_to_update = create_test_user_with_params_and_realm(
            &realm,
            "user_to_update",
            "myemail@example.com".to_string(),
            true,
        );

        let update_user_id = user_to_update.id;
        user_to_update.firstname = Some("Updated".to_string());

        // Keeping own email doesn't violate the constraint
        let service = UserServiceTestBuilder::new()
            .with_realm("test-realm".to_string(), realm.clone())
            .with_user_permissions(user_id, vec![admin_role])
            .with_unprivileged_target(user_to_update.clone())
            .with_update_user_success(update_user_id, user_to_update.clone())
            .with_webhook_notify()
            .build();

        let input = UpdateUserInput {
            realm_name: "test-realm".to_string(),
            user_id: update_user_id,
            firstname: Some("Updated".to_string()),
            lastname: Some("User".to_string()),
            email: Some("myemail@example.com".to_string()), // Same email as before
            email_verified: Some(true),
            enabled: true,
            required_actions: None,
        };

        let result = service.update_user(identity, input).await;

        assert!(result.is_ok());
        let updated_user = result.unwrap();
        assert_eq!(updated_user.email, Some("myemail@example.com".to_string()));
        assert_eq!(updated_user.firstname, Some("Updated".to_string()));
    }

    #[tokio::test]
    async fn test_update_user_with_new_unique_email_succeeds() {
        let realm = create_test_realm_with_name("test-realm");
        let identity = create_test_user_identity_with_realm(&realm);
        let admin_role = create_admin_role(&realm);

        let user_id = match &identity {
            Identity::User(u) => u.id,
            _ => panic!("Expected user identity"),
        };

        let mut user_to_update = create_test_user_with_params_and_realm(
            &realm,
            "user_to_update",
            "old@example.com".to_string(),
            true,
        );

        let update_user_id = user_to_update.id;
        user_to_update.email = Some("newemail@example.com".to_string());

        let service = UserServiceTestBuilder::new()
            .with_realm("test-realm".to_string(), realm.clone())
            .with_user_permissions(user_id, vec![admin_role])
            .with_unprivileged_target(user_to_update.clone())
            .with_update_user_success(update_user_id, user_to_update.clone())
            .with_webhook_notify()
            .build();

        let input = UpdateUserInput {
            realm_name: "test-realm".to_string(),
            user_id: update_user_id,
            firstname: Some("Test".to_string()),
            lastname: Some("User".to_string()),
            email: Some("newemail@example.com".to_string()), // New unique email
            email_verified: Some(true),
            enabled: true,
            required_actions: None,
        };

        let result = service.update_user(identity, input).await;

        assert!(result.is_ok());
        let updated_user = result.unwrap();
        assert_eq!(updated_user.email, Some("newemail@example.com".to_string()));
    }

    // ---- FK-004: the realm in the URL binds the target -----------------------
    //
    // Each of these builds a service that has *no* expectation for the mutating
    // repository call. If the boundary check regressed, the write would fire and
    // mockall would panic on an unexpected call — so the assertion is doubled.

    #[tokio::test]
    async fn update_user_refuses_a_target_from_another_realm() {
        let attacker_realm = create_test_realm_with_name("tenant-a");
        let victim_realm = create_test_realm_with_name("tenant-b");
        let identity = create_test_user_identity_with_realm(&attacker_realm);
        let admin_role = create_admin_role(&attacker_realm);

        let admin_id = match &identity {
            Identity::User(u) => u.id,
            _ => panic!("Expected user identity"),
        };

        let victim = create_test_user_with_params_and_realm(
            &victim_realm,
            "victim",
            "victim@tenant-b.example".to_string(),
            true,
        );

        let service = UserServiceTestBuilder::new()
            .with_realm("tenant-a".to_string(), attacker_realm.clone())
            .with_user_permissions(admin_id, vec![admin_role])
            .with_target_user(victim.clone())
            .build();

        let result = service
            .update_user(
                identity,
                UpdateUserInput {
                    realm_name: "tenant-a".to_string(),
                    user_id: victim.id,
                    firstname: Some("Pwned".to_string()),
                    lastname: None,
                    email: Some("attacker@evil.example".to_string()),
                    email_verified: Some(true),
                    enabled: true,
                    required_actions: None,
                },
            )
            .await;

        assert!(matches!(result, Err(CoreError::NotFound)));
    }

    #[tokio::test]
    async fn update_user_disabling_an_account_revokes_all_its_tokens() {
        let realm = create_test_realm_with_name("test-realm");
        let identity = create_test_user_identity_with_realm(&realm);
        let admin_role = create_admin_role(&realm);
        let admin_id = match &identity {
            Identity::User(u) => u.id,
            _ => panic!("Expected user identity"),
        };

        let target = create_test_user_with_params_and_realm(
            &realm,
            "compromised",
            "compromised@example.com".to_string(),
            true,
        );
        let mut disabled = target.clone();
        disabled.enabled = false;

        let service = UserServiceTestBuilder::new()
            .with_realm("test-realm".to_string(), realm.clone())
            .with_user_permissions(admin_id, vec![admin_role])
            .with_unprivileged_target(target.clone())
            .with_update_user_success(target.id, disabled)
            .with_webhook_notify()
            .with_user_access_revoked(target.id, 1)
            .build();

        let result = service
            .update_user(
                identity,
                UpdateUserInput {
                    realm_name: "test-realm".to_string(),
                    user_id: target.id,
                    firstname: None,
                    lastname: None,
                    email: None,
                    email_verified: Some(true),
                    enabled: false,
                    required_actions: None,
                },
            )
            .await;

        assert!(result.is_ok(), "update_user should succeed");
    }

    #[tokio::test]
    async fn update_user_that_does_not_disable_the_account_revokes_nothing() {
        let realm = create_test_realm_with_name("test-realm");
        let identity = create_test_user_identity_with_realm(&realm);
        let admin_role = create_admin_role(&realm);
        let admin_id = match &identity {
            Identity::User(u) => u.id,
            _ => panic!("Expected user identity"),
        };

        let target = create_test_user_with_params_and_realm(
            &realm,
            "regular",
            "regular@example.com".to_string(),
            true,
        );
        let mut renamed = target.clone();
        renamed.firstname = Some("Renamed".to_string());

        let service = UserServiceTestBuilder::new()
            .with_realm("test-realm".to_string(), realm.clone())
            .with_user_permissions(admin_id, vec![admin_role])
            .with_unprivileged_target(target.clone())
            .with_update_user_success(target.id, renamed)
            .with_webhook_notify()
            .with_user_access_revoked(target.id, 0)
            .build();

        let result = service
            .update_user(
                identity,
                UpdateUserInput {
                    realm_name: "test-realm".to_string(),
                    user_id: target.id,
                    firstname: Some("Renamed".to_string()),
                    lastname: None,
                    email: None,
                    email_verified: Some(true),
                    enabled: true,
                    required_actions: None,
                },
            )
            .await;

        assert!(result.is_ok(), "update_user should succeed");
    }

    #[tokio::test]
    async fn update_user_on_an_already_disabled_account_revokes_nothing() {
        let realm = create_test_realm_with_name("test-realm");
        let identity = create_test_user_identity_with_realm(&realm);
        let admin_role = create_admin_role(&realm);
        let admin_id = match &identity {
            Identity::User(u) => u.id,
            _ => panic!("Expected user identity"),
        };

        let target = create_test_user_with_params_and_realm(
            &realm,
            "already-off",
            "already-off@example.com".to_string(),
            false,
        );

        let service = UserServiceTestBuilder::new()
            .with_realm("test-realm".to_string(), realm.clone())
            .with_user_permissions(admin_id, vec![admin_role])
            .with_unprivileged_target(target.clone())
            .with_update_user_success(target.id, target.clone())
            .with_webhook_notify()
            .with_user_access_revoked(target.id, 0)
            .build();

        let result = service
            .update_user(
                identity,
                UpdateUserInput {
                    realm_name: "test-realm".to_string(),
                    user_id: target.id,
                    firstname: None,
                    lastname: None,
                    email: None,
                    email_verified: Some(true),
                    enabled: false,
                    required_actions: None,
                },
            )
            .await;

        assert!(result.is_ok(), "update_user should succeed");
    }

    #[tokio::test]
    async fn reset_password_revokes_all_user_tokens() {
        use ferriskey_security::crypto::entities::HashResult;

        let realm = create_test_realm_with_name("test-realm");
        let identity = create_test_user_identity_with_realm(&realm);
        let admin_role = create_admin_role(&realm);
        let admin_id = match &identity {
            Identity::User(u) => u.id,
            _ => panic!("Expected user identity"),
        };

        let target = create_test_user_with_params_and_realm(
            &realm,
            "victim",
            "victim@example.com".to_string(),
            true,
        );
        let target_id = target.id;

        let mut builder = UserServiceTestBuilder::new()
            .with_realm("test-realm".to_string(), realm.clone())
            .with_user_permissions(admin_id, vec![admin_role])
            .with_unprivileged_target(target.clone())
            .with_user_access_revoked(target_id, 1);

        Arc::get_mut(&mut builder.password_policy_repo)
            .unwrap()
            .expect_find_by_realm_id()
            .returning(|_| Box::pin(async { Ok(None) }));

        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_get_password_credential()
            .returning(|_| {
                Box::pin(async {
                    Err(
                        crate::domain::credential::entities::CredentialError::GetPasswordCredentialError,
                    )
                })
            });

        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_set_password_credential()
            .returning(|_, _, _| Box::pin(async { Ok(()) }));

        Arc::get_mut(&mut builder.hasher_repo)
            .unwrap()
            .expect_hash_password()
            .returning(|_| {
                Box::pin(async {
                    Ok(HashResult::new(
                        "new_hash".to_string(),
                        "salt".to_string(),
                        1,
                        "argon2".to_string(),
                    ))
                })
            });

        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_create_credential()
            .returning(move |_, _, _, _, _| {
                let cred = crate::domain::credential::entities::Credential {
                    id: uuid::Uuid::new_v4(),
                    salt: Some("salt".to_string()),
                    credential_type: crate::domain::credential::entities::CredentialType::Password,
                    user_id: target_id,
                    user_label: None,
                    secret_data: "new_hash".to_string(),
                    credential_data: crate::domain::credential::entities::CredentialData::new_hash(
                        1,
                        "argon2".to_string(),
                    ),
                    temporary: false,
                    created_at: chrono::Utc::now(),
                    updated_at: chrono::Utc::now(),
                    webauthn_credential_id: None,
                };
                Box::pin(async move { Ok(cred) })
            });

        Arc::get_mut(&mut builder.security_event_repo)
            .unwrap()
            .expect_store_event()
            .returning(|_| Box::pin(async { Ok(()) }));

        let service = builder.build();

        let result = service
            .reset_password(
                identity,
                ResetPasswordInput {
                    realm_name: "test-realm".to_string(),
                    user_id: target_id,
                    password: "Str0ng!P@ssword#2024".to_string(),
                    temporary: false,
                },
            )
            .await;

        assert!(result.is_ok(), "reset_password should succeed: {result:?}");
    }

    #[tokio::test]
    async fn delete_user_refuses_a_target_from_another_realm() {
        let attacker_realm = create_test_realm_with_name("tenant-a");
        let victim_realm = create_test_realm_with_name("tenant-b");
        let identity = create_test_user_identity_with_realm(&attacker_realm);
        let admin_role = create_admin_role(&attacker_realm);

        let admin_id = match &identity {
            Identity::User(u) => u.id,
            _ => panic!("Expected user identity"),
        };

        let victim = create_test_user_with_params_and_realm(
            &victim_realm,
            "victim",
            "victim@tenant-b.example".to_string(),
            true,
        );

        // No `expect_delete_user`: the mock panics if the deletion is reached.
        let service = UserServiceTestBuilder::new()
            .with_realm("tenant-a".to_string(), attacker_realm.clone())
            .with_user_permissions(admin_id, vec![admin_role])
            .with_target_user(victim.clone())
            .build();

        let result = service
            .delete_user(identity, "tenant-a".to_string(), victim.id)
            .await;

        assert!(
            matches!(result, Err(CoreError::NotFound)),
            "deleting a user of another realm must not succeed, got {result:?}"
        );
    }

    #[tokio::test]
    async fn get_user_refuses_a_target_from_another_realm() {
        let attacker_realm = create_test_realm_with_name("tenant-a");
        let victim_realm = create_test_realm_with_name("tenant-b");
        let identity = create_test_user_identity_with_realm(&attacker_realm);
        // `can_view_user` wants ViewUsers or ManageRealm, which the shared admin
        // helper does not grant — without it the policy would reject first and the
        // test would pass without ever reaching the realm binding.
        let mut viewer_role = create_admin_role(&attacker_realm);
        viewer_role.permissions.push(Permissions::ViewUsers.name());

        let admin_id = match &identity {
            Identity::User(u) => u.id,
            _ => panic!("Expected user identity"),
        };

        let victim = create_test_user_with_params_and_realm(
            &victim_realm,
            "victim",
            "victim@tenant-b.example".to_string(),
            true,
        );

        let service = UserServiceTestBuilder::new()
            .with_realm("tenant-a".to_string(), attacker_realm.clone())
            .with_user_permissions(admin_id, vec![viewer_role])
            .with_target_user(victim.clone())
            .build();

        let result = service
            .get_user(
                identity,
                GetUserInput {
                    realm_name: "tenant-a".to_string(),
                    user_id: victim.id,
                },
            )
            .await;

        assert!(
            matches!(result, Err(CoreError::NotFound)),
            "reading a user of another realm must not disclose it"
        );
    }

    #[tokio::test]
    async fn assign_role_refuses_a_role_from_another_realm() {
        // The user is legitimate; the *role* is not. Granting it would carry another
        // tenant's permissions across the boundary.
        let realm = create_test_realm_with_name("tenant-a");
        let other_realm = create_test_realm_with_name("tenant-b");
        let identity = create_test_user_identity_with_realm(&realm);
        let admin_role = create_admin_role(&realm);

        let admin_id = match &identity {
            Identity::User(u) => u.id,
            _ => panic!("Expected user identity"),
        };

        let target = create_test_user_with_params_and_realm(
            &realm,
            "member",
            "member@tenant-a.example".to_string(),
            true,
        );
        let foreign_role = create_admin_role(&other_realm);

        let service = UserServiceTestBuilder::new()
            .with_realm("tenant-a".to_string(), realm.clone())
            .with_user_permissions(admin_id, vec![admin_role])
            .with_target_user(target.clone())
            .with_role(foreign_role.clone())
            .build();

        let result = service
            .assign_role(
                identity,
                AssignRoleInput {
                    realm_name: "tenant-a".to_string(),
                    user_id: target.id,
                    role_id: foreign_role.id,
                },
            )
            .await;

        assert!(matches!(result, Err(CoreError::NotFound)));
    }

    fn role_granting(
        realm: &Realm,
        permissions: &[Permissions],
    ) -> crate::domain::role::entities::Role {
        let mut role = create_admin_role(realm);
        role.name = "granted".to_string();
        role.permissions = permissions.iter().map(|p| p.name()).collect();
        role
    }

    #[tokio::test]
    async fn assign_role_refuses_a_role_granting_more_than_the_caller_holds() {
        let realm = create_test_realm_with_name("tenant-a");
        let identity = create_test_user_identity_with_realm(&realm);
        let admin = match &identity {
            Identity::User(u) => u.clone(),
            _ => panic!("Expected user identity"),
        };
        let realm_admin_role = role_granting(&realm, &[Permissions::ManageRealm]);

        // No `with_role_assignment_success`: the mock panics if the write is reached.
        let service = UserServiceTestBuilder::new()
            .with_realm("tenant-a".to_string(), realm.clone())
            .with_user_permissions(admin.id, vec![create_admin_role(&realm)])
            .with_target_user(admin.clone())
            .with_role(realm_admin_role.clone())
            .build();

        let result = service
            .assign_role(
                identity,
                AssignRoleInput {
                    realm_name: "tenant-a".to_string(),
                    user_id: admin.id,
                    role_id: realm_admin_role.id,
                },
            )
            .await;

        assert!(
            matches!(result, Err(CoreError::Forbidden(_))),
            "assigning a role above the caller's own permissions must be refused, got {result:?}"
        );
    }

    #[tokio::test]
    async fn assign_role_accepts_a_role_within_the_callers_permissions() {
        let realm = create_test_realm_with_name("tenant-a");
        let identity = create_test_user_identity_with_realm(&realm);
        let admin_id = match &identity {
            Identity::User(u) => u.id,
            _ => panic!("Expected user identity"),
        };
        let target = create_test_user_with_params_and_realm(
            &realm,
            "member",
            "member@tenant-a.example".to_string(),
            true,
        );
        let reader_role = role_granting(&realm, &[Permissions::ManageUsers]);

        let service = UserServiceTestBuilder::new()
            .with_realm("tenant-a".to_string(), realm.clone())
            .with_user_permissions(admin_id, vec![create_admin_role(&realm)])
            .with_target_user(target.clone())
            .with_role(reader_role.clone())
            .with_role_assignment_success(target.id, reader_role.id)
            .build();

        let result = service
            .assign_role(
                identity,
                AssignRoleInput {
                    realm_name: "tenant-a".to_string(),
                    user_id: target.id,
                    role_id: reader_role.id,
                },
            )
            .await;

        assert!(
            result.is_ok(),
            "assigning a role within held permissions must succeed: {result:?}"
        );
    }

    const IMPORTED_BCRYPT_HASH: &str =
        "$2a$10$N9qo8uLOickgx2ZMRZoMyeIjZAgcfl7p92ldGxad68LJZdL17lhWy";

    fn import_input(user_id: uuid::Uuid) -> ImportPasswordCredentialInput {
        ImportPasswordCredentialInput {
            realm_name: "test-realm".to_string(),
            user_id,
            algorithm: "bcrypt".to_string(),
            secret_data: IMPORTED_BCRYPT_HASH.to_string(),
            hash_iterations: 10,
            salt: None,
            temporary: false,
        }
    }

    fn import_fixture() -> (Realm, Identity, uuid::Uuid, User) {
        let realm = create_test_realm_with_name("test-realm");
        let identity = create_test_user_identity_with_realm(&realm);
        let admin_id = match &identity {
            Identity::User(u) => u.id,
            _ => panic!("Expected user identity"),
        };
        let target = create_test_user_with_params_and_realm(
            &realm,
            "imported",
            "imported@example.com".to_string(),
            true,
        );
        (realm, identity, admin_id, target)
    }

    fn with_hash_validation(
        mut builder: UserServiceTestBuilder,
        outcome: Result<(), ferriskey_security::SecurityError>,
    ) -> UserServiceTestBuilder {
        Arc::get_mut(&mut builder.hasher_repo)
            .unwrap()
            .expect_validate_hash()
            .withf(|algorithm, secret_data, hash_iterations| {
                algorithm == "bcrypt"
                    && secret_data == IMPORTED_BCRYPT_HASH
                    && *hash_iterations == 10
            })
            .times(1)
            .return_once(move |_, _, _| outcome);
        builder
    }

    fn with_existing_password(
        mut builder: UserServiceTestBuilder,
        exists: bool,
    ) -> UserServiceTestBuilder {
        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_has_password_credential()
            .times(1)
            .returning(move |_| Box::pin(async move { Ok(exists) }));
        builder
    }

    #[tokio::test]
    async fn import_password_credential_stores_the_hash_verbatim() {
        let (realm, identity, admin_id, target) = import_fixture();
        let target_id = target.id;

        let builder = UserServiceTestBuilder::new()
            .with_realm("test-realm".to_string(), realm.clone())
            .with_user_permissions(admin_id, vec![create_admin_role(&realm)])
            .with_unprivileged_target(target);
        let builder = with_hash_validation(builder, Ok(()));
        let mut builder = with_existing_password(builder, false);

        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_create_credential()
            .withf(move |user_id, credential_type, hash_result, _, temporary| {
                *user_id == target_id
                    && credential_type == "password"
                    && hash_result.hash == IMPORTED_BCRYPT_HASH
                    && hash_result.salt.is_empty()
                    && hash_result.hash_iterations == 10
                    && hash_result.algorithm == "bcrypt"
                    && !*temporary
            })
            .times(1)
            .returning(move |_, _, _, _, _| {
                let credential = crate::domain::credential::entities::Credential {
                    id: uuid::Uuid::new_v4(),
                    salt: None,
                    credential_type: crate::domain::credential::entities::CredentialType::Password,
                    user_id: target_id,
                    user_label: None,
                    secret_data: IMPORTED_BCRYPT_HASH.to_string(),
                    credential_data: crate::domain::credential::entities::CredentialData::new_hash(
                        10,
                        "bcrypt".to_string(),
                    ),
                    temporary: false,
                    created_at: chrono::Utc::now(),
                    updated_at: chrono::Utc::now(),
                    webauthn_credential_id: None,
                };
                Box::pin(async move { Ok(credential) })
            });

        Arc::get_mut(&mut builder.security_event_repo)
            .unwrap()
            .expect_store_event()
            .withf(move |event| {
                event.event_type == SecurityEventType::PasswordImported
                    && event.target_id == Some(target_id)
            })
            .times(1)
            .returning(|_| Box::pin(async { Ok(()) }));

        let result = builder
            .build()
            .import_password_credential(identity, import_input(target_id))
            .await;

        assert!(result.is_ok(), "import should succeed: {result:?}");
    }

    #[tokio::test]
    async fn import_password_credential_conflicts_with_an_existing_password() {
        let (realm, identity, admin_id, target) = import_fixture();
        let target_id = target.id;

        let builder = UserServiceTestBuilder::new()
            .with_realm("test-realm".to_string(), realm.clone())
            .with_user_permissions(admin_id, vec![create_admin_role(&realm)])
            .with_unprivileged_target(target);
        let builder = with_hash_validation(builder, Ok(()));
        let mut builder = with_existing_password(builder, true);
        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_create_credential()
            .never();
        Arc::get_mut(&mut builder.security_event_repo)
            .unwrap()
            .expect_store_event()
            .never();

        let result = builder
            .build()
            .import_password_credential(identity, import_input(target_id))
            .await;

        assert!(matches!(
            result,
            Err(CoreError::PasswordCredentialAlreadyExists)
        ));
    }

    #[tokio::test]
    async fn import_password_credential_rejects_an_unsupported_hash() {
        let (realm, identity, admin_id, target) = import_fixture();
        let target_id = target.id;

        let builder = UserServiceTestBuilder::new()
            .with_realm("test-realm".to_string(), realm.clone())
            .with_user_permissions(admin_id, vec![create_admin_role(&realm)])
            .with_unprivileged_target(target);
        let mut builder = with_hash_validation(
            builder,
            Err(ferriskey_security::SecurityError::UnsupportedHash(
                "bad".to_string(),
            )),
        );
        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_has_password_credential()
            .never();
        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_create_credential()
            .never();

        let result = builder
            .build()
            .import_password_credential(identity, import_input(target_id))
            .await;

        assert!(matches!(result, Err(CoreError::InvalidPasswordHash(_))));
    }

    #[tokio::test]
    async fn import_password_credential_requires_manage_users() {
        let (realm, identity, admin_id, target) = import_fixture();
        let mut role = create_admin_role(&realm);
        role.permissions.clear();

        let mut builder = UserServiceTestBuilder::new()
            .with_realm("test-realm".to_string(), realm.clone())
            .with_user_permissions(admin_id, vec![role]);
        Arc::get_mut(&mut builder.hasher_repo)
            .unwrap()
            .expect_validate_hash()
            .never();
        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_create_credential()
            .never();

        let result = builder
            .build()
            .import_password_credential(identity, import_input(target.id))
            .await;

        assert!(matches!(result, Err(CoreError::Forbidden(_))));
    }

    #[tokio::test]
    async fn import_password_credential_refuses_a_user_from_another_realm() {
        let (realm, identity, admin_id, _) = import_fixture();
        let other_realm = create_test_realm_with_name("tenant-b");
        let foreign = create_test_user_with_params_and_realm(
            &other_realm,
            "foreign",
            "foreign@tenant-b.example".to_string(),
            true,
        );

        let mut builder = UserServiceTestBuilder::new()
            .with_realm("test-realm".to_string(), realm.clone())
            .with_user_permissions(admin_id, vec![create_admin_role(&realm)])
            .with_target_user(foreign.clone());
        Arc::get_mut(&mut builder.hasher_repo)
            .unwrap()
            .expect_validate_hash()
            .never();
        Arc::get_mut(&mut builder.credential_repo)
            .unwrap()
            .expect_create_credential()
            .never();

        let result = builder
            .build()
            .import_password_credential(identity, import_input(foreign.id))
            .await;

        assert!(matches!(result, Err(CoreError::NotFound)));
    }

    fn list_request() -> PageRequest<UserFilter, UserSortField> {
        PageRequest {
            filter: UserFilter {
                username: Some("jo".to_string()),
                ..UserFilter::default()
            },
            ..PageRequest::default()
        }
    }

    #[tokio::test]
    async fn update_user_refusal_names_the_update_it_denies() {
        let realm = create_test_realm_with_name("test-realm");
        let identity = create_test_user_identity_with_realm(&realm);
        let caller_id = match &identity {
            Identity::User(u) => u.id,
            _ => panic!("Expected user identity"),
        };
        let target = create_test_user_with_params_and_realm(
            &realm,
            "target",
            "target@test-realm.example".to_string(),
            true,
        );

        let service = UserServiceTestBuilder::new()
            .with_realm("test-realm".to_string(), realm)
            .with_user_permissions(caller_id, vec![])
            .build();

        let result = service
            .update_user(
                identity,
                UpdateUserInput {
                    realm_name: "test-realm".to_string(),
                    user_id: target.id,
                    firstname: Some("Renamed".to_string()),
                    lastname: None,
                    email: None,
                    email_verified: None,
                    enabled: true,
                    required_actions: None,
                },
            )
            .await;

        match result {
            Err(CoreError::Forbidden(message)) => {
                assert_eq!(
                    message,
                    "You are not allowed to update users in this realm."
                )
            }
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn list_users_refuses_a_caller_without_view_rights_before_listing() {
        let realm = create_test_realm_with_name("test-realm");
        let identity = create_test_user_identity_with_realm(&realm);
        let caller_id = match &identity {
            Identity::User(u) => u.id,
            _ => panic!("Expected user identity"),
        };

        let mut builder = UserServiceTestBuilder::new()
            .with_realm("test-realm".to_string(), realm)
            .with_user_permissions(caller_id, vec![]);
        Arc::get_mut(&mut builder.user_repo)
            .unwrap()
            .expect_list()
            .never();
        let service = builder.build();

        let result = service
            .list_users(identity, "test-realm".to_string(), list_request())
            .await;

        assert!(
            matches!(result, Err(CoreError::Forbidden(_))),
            "got {result:?}"
        );
    }

    #[tokio::test]
    async fn list_users_pages_the_resolved_realm_with_the_request() {
        let realm = create_test_realm_with_name("test-realm");
        let identity = create_test_user_identity_with_realm(&realm);
        let caller_id = match &identity {
            Identity::User(u) => u.id,
            _ => panic!("Expected user identity"),
        };
        let mut viewer_role = create_admin_role(&realm);
        viewer_role.permissions.push(Permissions::ViewUsers.name());
        let listed = create_test_user_with_params_and_realm(
            &realm,
            "john",
            "john@example.com".to_string(),
            true,
        );
        let expected_id = listed.id;
        let realm_id = realm.id;

        let mut builder = UserServiceTestBuilder::new()
            .with_realm("test-realm".to_string(), realm)
            .with_user_permissions(caller_id, vec![viewer_role]);
        Arc::get_mut(&mut builder.user_repo)
            .unwrap()
            .expect_list()
            .withf(move |scope, request| scope.id() == realm_id && *request == list_request())
            .times(1)
            .return_once(move |_, request| {
                let page = Page::new(vec![listed], 1, request.page, request.limit);
                Box::pin(async move { Ok(page) })
            });
        let service = builder.build();

        let page = service
            .list_users(identity, "test-realm".to_string(), list_request())
            .await
            .expect("listing succeeds");

        assert_eq!(page.metadata().total, 1);
        assert_eq!(page.data()[0].id, expected_id);
    }

    #[tokio::test]
    async fn unlock_user_clears_lock_emits_security_event_and_triggers_webhook() {
        let realm = create_test_realm_with_name("test-realm");
        let identity = create_test_user_identity_with_realm(&realm);
        let caller_id = match &identity {
            Identity::User(u) => u.id,
            _ => panic!("Expected user identity"),
        };
        let mut role = create_admin_role(&realm);
        role.permissions.push(Permissions::ManageUsers.name());

        let mut target = create_test_user_with_params_and_realm(
            &realm,
            "locked-user",
            "locked@example.com".to_string(),
            true,
        );
        target.permanently_locked = true;
        target.permanently_locked_at = Some(chrono::Utc::now());
        target.consecutive_lockouts = 3;
        let target_id = target.id;
        let realm_id = realm.id;

        let mut builder = UserServiceTestBuilder::new()
            .with_realm("test-realm".to_string(), realm)
            .with_user_permissions(caller_id, vec![role])
            .with_user_permissions(target_id, vec![]);

        let target_for_lookup = target.clone();
        Arc::get_mut(&mut builder.user_repo)
            .unwrap()
            .expect_get_by_id()
            .withf(move |id| *id == target_id)
            .times(1)
            .return_once(move |_| Box::pin(async move { Ok(Unscoped::new(target_for_lookup)) }));
        Arc::get_mut(&mut builder.user_repo)
            .unwrap()
            .expect_unlock_user()
            .withf(move |u| u.get().id == target_id)
            .times(1)
            .return_once(|_| {
                Box::pin(async {
                    Ok(ferriskey_domain::user::entities::UnlockUserOutcome {
                        was_permanently_locked: true,
                        was_temporarily_locked: false,
                        previous_consecutive_lockouts: 3,
                    })
                })
            });

        Arc::get_mut(&mut builder.security_event_repo)
            .unwrap()
            .expect_store_event()
            .withf(move |event| {
                event.realm_id == realm_id
                    && event.event_type == SecurityEventType::AccountUnlocked
                    && event.target_id == Some(target_id)
                    && event
                        .details
                        .as_ref()
                        .and_then(|d| d.get("was_permanently_locked"))
                        == Some(&serde_json::json!(true))
            })
            .times(1)
            .return_once(|_| Box::pin(async { Ok(()) }));

        Arc::get_mut(&mut builder.webhook_repo)
            .unwrap()
            .expect_notify::<crate::domain::user::lockout::UserUnlockedWebhookPayload>()
            .withf(move |rid, payload| {
                *rid == realm_id
                    && payload.event == WebhookTrigger::UserUnlocked
                    && payload.resource_id == target_id
                    && payload
                        .data
                        .as_ref()
                        .is_some_and(|d| d.user_id == target_id && d.was_permanently_locked)
            })
            .times(1)
            .return_once(|_, _| Box::pin(async { Ok(()) }));

        let service = builder.build();
        service
            .unlock_user(identity, "test-realm".to_string(), target_id)
            .await
            .expect("unlock_user succeeds");
    }

    #[tokio::test]
    async fn unlock_user_on_already_unlocked_account_emits_no_event_or_webhook() {
        let realm = create_test_realm_with_name("test-realm");
        let identity = create_test_user_identity_with_realm(&realm);
        let caller_id = match &identity {
            Identity::User(u) => u.id,
            _ => panic!("Expected user identity"),
        };
        let mut role = create_admin_role(&realm);
        role.permissions.push(Permissions::ManageUsers.name());

        let target = create_test_user_with_params_and_realm(
            &realm,
            "unlocked-user",
            "unlocked@example.com".to_string(),
            true,
        );
        let target_id = target.id;

        let mut builder = UserServiceTestBuilder::new()
            .with_realm("test-realm".to_string(), realm)
            .with_user_permissions(caller_id, vec![role])
            .with_user_permissions(target_id, vec![]);

        let target_for_lookup = target.clone();
        Arc::get_mut(&mut builder.user_repo)
            .unwrap()
            .expect_get_by_id()
            .withf(move |id| *id == target_id)
            .times(1)
            .return_once(move |_| Box::pin(async move { Ok(Unscoped::new(target_for_lookup)) }));
        Arc::get_mut(&mut builder.user_repo)
            .unwrap()
            .expect_unlock_user()
            .withf(move |u| u.get().id == target_id)
            .times(1)
            .return_once(|_| {
                Box::pin(async {
                    Ok(ferriskey_domain::user::entities::UnlockUserOutcome {
                        was_permanently_locked: false,
                        was_temporarily_locked: false,
                        previous_consecutive_lockouts: 0,
                    })
                })
            });

        Arc::get_mut(&mut builder.security_event_repo)
            .unwrap()
            .expect_store_event()
            .never();

        Arc::get_mut(&mut builder.webhook_repo)
            .unwrap()
            .expect_notify::<crate::domain::user::lockout::UserUnlockedWebhookPayload>()
            .never();

        let service = builder.build();
        service
            .unlock_user(identity, "test-realm".to_string(), target_id)
            .await
            .expect("idempotent unlock_user succeeds without emitting false notifications");
    }
}
