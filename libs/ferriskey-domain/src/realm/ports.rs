use uuid::Uuid;

use crate::auth::Identity;
use crate::authentication::assurance::AcrLoaMap;
use crate::common::app_errors::CoreError;
use crate::common::locale::SupportedLocales;
use crate::common::pagination::{Page, PageRequest};
use crate::realm::{
    LoginAliases, Realm, RealmFilter, RealmId, RealmSetting, RealmSettingUpdate, RealmSortField,
    ResourceOwner, SmtpConfig,
};

pub trait RealmPolicy: Send + Sync {
    fn can_create_realm(
        &self,
        identity: &Identity,
        target_realm: &Realm,
    ) -> impl Future<Output = Result<bool, CoreError>> + Send;
    fn can_delete_realm(
        &self,
        identity: &Identity,
        target_realm: &Realm,
    ) -> impl Future<Output = Result<bool, CoreError>> + Send;
    fn can_view_realm(
        &self,
        identity: &Identity,
        target_realm: &Realm,
    ) -> impl Future<Output = Result<bool, CoreError>> + Send;
    fn can_update_realm(
        &self,
        identity: &Identity,
        target_realm: &Realm,
    ) -> impl Future<Output = Result<bool, CoreError>> + Send;
}

#[cfg_attr(any(test, feature = "mock"), mockall::automock)]
pub trait RealmRepository: Send + Sync {
    fn fetch_realm(&self) -> impl Future<Output = Result<Vec<Realm>, CoreError>> + Send;

    fn list(
        &self,
        accessible: &[RealmId],
        request: &PageRequest<RealmFilter, RealmSortField>,
    ) -> impl Future<Output = Result<Page<Realm>, CoreError>> + Send;

    fn get_by_name(
        &self,
        name: &str,
    ) -> impl Future<Output = Result<Option<Realm>, CoreError>> + Send;

    fn get_by_id(
        &self,
        realm_id: RealmId,
    ) -> impl Future<Output = Result<Option<Realm>, CoreError>> + Send;

    fn create_realm(
        &self,
        name: String,
        display_name: Option<String>,
    ) -> impl Future<Output = Result<Realm, CoreError>> + Send;

    fn update_realm(
        &self,
        realm_name: String,
        name: String,
        display_name: Option<String>,
    ) -> impl Future<Output = Result<Realm, CoreError>> + Send;
    fn delete_by_name(&self, name: &str) -> impl Future<Output = Result<(), CoreError>> + Send;

    fn create_realm_settings(
        &self,
        realm_id: RealmId,
        algorithm: String,
    ) -> impl Future<Output = Result<RealmSetting, CoreError>> + Send;

    #[allow(clippy::too_many_arguments)]
    fn update_realm_setting(
        &self,
        realm_id: RealmId,
        algorithm: Option<String>,
        user_registration_enabled: Option<bool>,
        forgot_password_enabled: Option<bool>,
        remember_me_enabled: Option<bool>,
        magic_link_enabled: Option<bool>,
        magic_link_ttl: Option<u32>,
        passkey_enabled: Option<bool>,
        compass_enabled: Option<bool>,
        access_token_lifetime: Option<i64>,
        refresh_token_lifetime: Option<i64>,
        id_token_lifetime: Option<i64>,
        temporary_token_lifetime: Option<i64>,
        reset_password_template_id: Option<Option<Uuid>>,
        magic_link_template_id: Option<Option<Uuid>>,
        email_verification_template_id: Option<Option<Uuid>>,
        email_verification_enabled: Option<bool>,
        email_verification_ttl_hours: Option<i64>,
        lockout_threshold: Option<i32>,
        lockout_duration_seconds: Option<i32>,
        lockout_wait_increment_seconds: Option<i32>,
        lockout_max_wait_seconds: Option<Option<i32>>,
        failure_window_seconds: Option<Option<i32>>,
        permanent_lockout_after: Option<i32>,
        lock_window_seconds: Option<Option<i32>>,
        login_aliases: Option<LoginAliases>,
        locales: Option<SupportedLocales>,
        seawatch_pii_mode: Option<String>,
        seawatch_pseudo_key: Option<Option<String>>,
        require_mfa: Option<bool>,
        edit_username_enabled: Option<bool>,
        webhook_retry_max_attempts: Option<Option<i32>>,
        webhook_retry_base_delay_ms: Option<Option<i32>>,
        webhook_retry_max_delay_ms: Option<Option<i32>>,
        webhook_retry_max_total_delay_ms: Option<Option<i32>>,
        cimd_enabled: Option<bool>,
        dcr_enabled: Option<bool>,
        cimd_allowed_hosts: Option<Vec<String>>,
        allowed_resources: Option<Vec<String>>,
        account_chooser_enabled: Option<bool>,
        account_chooser_show_email: Option<bool>,
        require_pushed_authorization_requests: Option<bool>,
        require_client_certificate_authentication: Option<bool>,
        require_certificate_bound_access_tokens: Option<bool>,
        acr_loa_map: Option<AcrLoaMap>,
    ) -> impl Future<Output = Result<RealmSettingUpdate, CoreError>> + Send;

    fn get_realm_settings(
        &self,
        realm_id: RealmId,
    ) -> impl Future<Output = Result<Option<RealmSetting>, CoreError>> + Send;
}

#[cfg_attr(any(test, feature = "mock"), mockall::automock)]
pub trait SmtpConfigRepository: Send + Sync {
    fn get_by_realm_id(
        &self,
        realm_id: RealmId,
    ) -> impl Future<Output = Result<Option<SmtpConfig>, CoreError>> + Send;

    fn upsert(
        &self,
        config: &SmtpConfig,
    ) -> impl Future<Output = Result<SmtpConfig, CoreError>> + Send;

    fn delete_by_realm_id(
        &self,
        realm_id: RealmId,
    ) -> impl Future<Output = Result<(), CoreError>> + Send;
}

#[cfg_attr(any(test, feature = "mock"), mockall::automock)]
pub trait ResourceOwnerRepository: Send + Sync {
    fn list_by_realm(
        &self,
        realm_id: RealmId,
    ) -> impl Future<Output = Result<Vec<ResourceOwner>, CoreError>> + Send;

    fn replace_for_realm(
        &self,
        realm_id: RealmId,
        owners: &[ResourceOwner],
    ) -> impl Future<Output = Result<(), CoreError>> + Send;

    fn owns_any(
        &self,
        realm_id: RealmId,
        client_id: Uuid,
        uris: &[String],
    ) -> impl Future<Output = Result<bool, CoreError>> + Send;
}
