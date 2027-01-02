use std::fmt::Debug;

use uuid::Uuid;

use crate::domain::common::locale::SupportedLocales;
use crate::domain::realm::entities::RealmId;
use crate::domain::{
    authentication::value_objects::Identity,
    common::{
        entities::app_errors::CoreError,
        pagination::{Page, PageRequest},
    },
    realm::entities::{
        AuthorizationServerSettings, Realm, RealmFilter, RealmLoginSetting, RealmSetting,
        RealmSortField, ResourceOwner, SmtpConfig,
    },
    user::entities::User,
};
use ferriskey_domain::authentication::assurance::AcrLoaMap;
use ferriskey_domain::realm::LoginAliases;
use ferriskey_security::jwt::algorithm::SigningAlgorithm;
use ferriskey_security::jwt::signing_keys::SigningKey;

pub trait RealmService: Send + Sync {
    fn list_user_realms(
        &self,
        identity: Identity,
        request: PageRequest<RealmFilter, RealmSortField>,
    ) -> impl Future<Output = Result<Page<Realm>, CoreError>> + Send;

    fn get_realm_by_name(
        &self,
        identity: Identity,
        input: GetRealmInput,
    ) -> impl Future<Output = Result<Realm, CoreError>> + Send;

    fn get_realm_setting_by_name(
        &self,
        identity: Identity,
        input: GetRealmSettingInput,
    ) -> impl Future<Output = Result<RealmSetting, CoreError>> + Send;

    fn create_realm(
        &self,
        identity: Identity,
        input: CreateRealmInput,
    ) -> impl Future<Output = Result<Realm, CoreError>> + Send;

    fn seed_default_scopes(
        &self,
        realm_id: RealmId,
    ) -> impl Future<Output = Result<(), CoreError>> + Send;

    fn create_realm_with_user(
        &self,
        identity: Identity,
        input: CreateRealmWithUserInput,
    ) -> impl Future<Output = Result<Realm, CoreError>> + Send;

    fn update_realm(
        &self,
        identity: Identity,
        input: UpdateRealmInput,
    ) -> impl Future<Output = Result<Realm, CoreError>> + Send;

    fn update_realm_setting(
        &self,
        identity: Identity,
        input: UpdateRealmSettingInput,
    ) -> impl Future<Output = Result<Realm, CoreError>> + Send;

    fn delete_realm(
        &self,
        identity: Identity,
        input: DeleteRealmInput,
    ) -> impl Future<Output = Result<(), CoreError>> + Send;
    fn get_login_settings(
        &self,
        realm_name: String,
    ) -> impl Future<Output = Result<RealmLoginSetting, CoreError>> + Send;

    fn get_authorization_server_settings(
        &self,
        realm_name: String,
    ) -> impl Future<Output = Result<AuthorizationServerSettings, CoreError>> + Send;
}

pub trait ResourceOwnerService: Send + Sync {
    fn list_resource_owners(
        &self,
        identity: Identity,
        input: ListResourceOwnersInput,
    ) -> impl Future<Output = Result<Vec<ResourceOwner>, CoreError>> + Send;

    fn replace_resource_owners(
        &self,
        identity: Identity,
        input: ReplaceResourceOwnersInput,
    ) -> impl Future<Output = Result<Vec<ResourceOwner>, CoreError>> + Send;
}

pub trait SigningKeyService: Send + Sync {
    fn list_signing_keys(
        &self,
        identity: Identity,
        realm_name: String,
    ) -> impl Future<Output = Result<Vec<SigningKey>, CoreError>> + Send;

    /// Rotates the key of `algorithm`, or of the one the realm signs its tokens
    /// with.
    fn rotate_signing_key(
        &self,
        identity: Identity,
        realm_name: String,
        algorithm: Option<SigningAlgorithm>,
    ) -> impl Future<Output = Result<SigningKey, CoreError>> + Send;

    fn revoke_signing_key(
        &self,
        identity: Identity,
        realm_name: String,
        kid: Uuid,
    ) -> impl Future<Output = Result<SigningKey, CoreError>> + Send;
}

pub trait MailService: Send + Sync {
    fn get_smtp_config(
        &self,
        identity: Identity,
        input: GetSmtpConfigInput,
    ) -> impl Future<Output = Result<SmtpConfig, CoreError>> + Send;

    fn upsert_smtp_config(
        &self,
        identity: Identity,
        input: UpsertSmtpConfigInput,
    ) -> impl Future<Output = Result<SmtpConfig, CoreError>> + Send;

    fn delete_smtp_config(
        &self,
        identity: Identity,
        input: DeleteSmtpConfigInput,
    ) -> impl Future<Output = Result<(), CoreError>> + Send;
}

// `RealmRepository` and `RealmPolicy` now live in the shared `ferriskey-domain` crate.
// Re-exported so existing `crate::domain::realm::ports::{RealmRepository, RealmPolicy}` sites
// (and `MockRealmRepository`, via the `mock` feature core enables) keep resolving.
// `RealmService` / `MailService` stay here — they touch `RealmLoginSetting`, still a `core`-only
// type. `SmtpConfigRepository` (and `SmtpConfig`) now live in `ferriskey-domain`, re-exported below.
pub use ferriskey_domain::realm::ports::*;

#[derive(Debug)] // TODO derive debug for instrumetnation
pub struct GetRealmInput {
    pub realm_name: String,
}

pub struct ListResourceOwnersInput {
    pub realm_name: String,
}

pub struct ReplaceResourceOwnersInput {
    pub realm_name: String,
    pub owners: Vec<ResourceOwner>,
}

pub struct GetRealmSettingInput {
    pub realm_name: String,
}

pub struct CreateRealmInput {
    pub realm_name: String,
    pub display_name: Option<String>,
}

pub struct CreateRealmWithUserInput {
    pub realm_name: String,
    pub user: User,
}

pub struct UpdateRealmInput {
    pub realm_name: String,
    pub name: String,
    pub display_name: Option<String>,
}

pub struct UpdateRealmSettingInput {
    pub realm_name: String,
    pub algorithm: Option<SigningAlgorithm>,

    pub user_registration_enabled: Option<bool>,
    pub forgot_password_enabled: Option<bool>,
    pub remember_me_enabled: Option<bool>,
    pub magic_link_enabled: Option<bool>,
    pub magic_link_ttl: Option<u32>,
    pub passkey_enabled: Option<bool>,
    pub compass_enabled: Option<bool>,

    pub access_token_lifetime: Option<i64>,
    pub refresh_token_lifetime: Option<i64>,
    pub id_token_lifetime: Option<i64>,
    pub temporary_token_lifetime: Option<i64>,

    pub reset_password_template_id: Option<Option<Uuid>>,
    pub magic_link_template_id: Option<Option<Uuid>>,
    pub email_verification_template_id: Option<Option<Uuid>>,
    pub email_verification_enabled: Option<bool>,
    pub email_verification_ttl_hours: Option<i64>,
    pub lockout_threshold: Option<i32>,
    pub lockout_duration_seconds: Option<i32>,
    pub lockout_wait_increment_seconds: Option<i32>,
    pub lockout_max_wait_seconds: Option<Option<i32>>,
    pub failure_window_seconds: Option<Option<i32>>,
    pub permanent_lockout_after: Option<i32>,
    pub lock_window_seconds: Option<Option<i32>>,
    pub login_aliases: Option<LoginAliases>,
    pub locales: Option<SupportedLocales>,
    pub seawatch_pii_mode: Option<String>,
    pub seawatch_pseudo_key: Option<Option<String>>,
    pub require_mfa: Option<bool>,
    pub edit_username_enabled: Option<bool>,
    pub webhook_retry_max_attempts: Option<Option<i32>>,
    pub webhook_retry_base_delay_ms: Option<Option<i32>>,
    pub webhook_retry_max_delay_ms: Option<Option<i32>>,
    pub webhook_retry_max_total_delay_ms: Option<Option<i32>>,
    pub cimd_enabled: Option<bool>,
    pub dcr_enabled: Option<bool>,
    pub cimd_allowed_hosts: Option<Vec<String>>,
    pub allowed_resources: Option<Vec<String>>,
    pub account_chooser_enabled: Option<bool>,
    pub account_chooser_show_email: Option<bool>,
    pub require_pushed_authorization_requests: Option<bool>,
    pub require_client_certificate_authentication: Option<bool>,
    pub require_certificate_bound_access_tokens: Option<bool>,
    pub acr_loa_map: Option<AcrLoaMap>,
}

pub struct DeleteRealmInput {
    pub realm_name: String,
}

pub struct UpsertSmtpConfigInput {
    pub realm_name: String,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: String,
    pub from_email: String,
    pub from_name: String,
    pub encryption: String,
}

pub struct GetSmtpConfigInput {
    pub realm_name: String,
}

pub struct DeleteSmtpConfigInput {
    pub realm_name: String,
}
