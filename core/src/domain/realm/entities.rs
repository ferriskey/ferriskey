pub use ferriskey_domain::realm::scope::{
    RealmOwned, RealmScope, Scoped, Unscoped, UnscopedOption,
};
pub use ferriskey_domain::realm::{
    LoginAlias, LoginAliases, Realm, RealmFilter, RealmId, RealmSetting, RealmSettingUpdate,
    RealmSortField, ResourceOwner, SmtpConfig, SmtpEncryption,
};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::domain::abyss::identity_provider::entities::IdentityProviderPresentation;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AuthorizationServerSettings {
    pub cimd_enabled: bool,
    pub dcr_enabled: bool,
    pub require_pushed_authorization_requests: bool,
    pub scopes_supported: Vec<String>,
    pub acr_values_supported: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct RealmLoginSetting {
    pub name: String,
    pub display_name: Option<String>,
    pub user_registration_enabled: bool,
    pub forgot_password_enabled: bool,
    pub remember_me_enabled: bool,
    pub email_verification_enabled: bool,
    pub identity_providers: Vec<IdentityProviderPresentation>,
    pub magic_link_enabled: bool,
    pub magic_link_ttl: u32,
    pub passkey_enabled: bool,
    pub account_chooser_enabled: bool,
    pub login_aliases: LoginAliases,
    pub default_locale: String,
    pub supported_locales: Vec<String>,
    pub password_login_enabled: bool,
    pub theme: crate::domain::portal_theme::entities::PortalThemeConfig,
}

impl From<RealmSetting> for RealmLoginSetting {
    fn from(value: RealmSetting) -> Self {
        Self {
            name: String::new(),
            display_name: None,
            forgot_password_enabled: value.forgot_password_enabled,
            remember_me_enabled: value.remember_me_enabled,
            user_registration_enabled: value.user_registration_enabled,
            email_verification_enabled: value.email_verification_enabled,
            identity_providers: Vec::new(),
            magic_link_enabled: value.magic_link_enabled,
            magic_link_ttl: value.magic_link_ttl,
            passkey_enabled: value.passkey_enabled,
            account_chooser_enabled: value.account_chooser_enabled,
            login_aliases: value.login_aliases,
            default_locale: value.default_locale,
            supported_locales: value.supported_locales,
            password_login_enabled: value.password_login_enabled,
            theme: crate::domain::portal_theme::entities::PortalThemeConfig::default(),
        }
    }
}
