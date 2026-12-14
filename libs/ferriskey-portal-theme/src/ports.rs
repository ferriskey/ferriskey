use std::future::Future;

use uuid::Uuid;

use crate::entities::{
    PortalPageType, PortalTheme, PortalThemeConfig, PortalThemeFilter, PortalThemeSortField,
};
use ferriskey_domain::auth::Identity;
use ferriskey_domain::common::app_errors::CoreError;
use ferriskey_domain::common::pagination::{Page, PageRequest};
use ferriskey_domain::realm::Realm;
use ferriskey_domain::realm::scope::{RealmScope, Scoped, Unscoped};

pub trait PortalThemeService: Send + Sync {
    // ---------- Legacy single-theme-per-realm API (still wired to the old
    // /portal/theme endpoint; will be removed once PR4 lands). ----------

    fn get_theme(
        &self,
        identity: Identity,
        input: GetThemeInput,
    ) -> impl Future<Output = Result<PortalThemeConfig, CoreError>> + Send;

    fn update_theme(
        &self,
        identity: Identity,
        input: UpdateThemeInput,
    ) -> impl Future<Output = Result<PortalTheme, CoreError>> + Send;

    fn get_public_theme(
        &self,
        input: GetThemeInput,
    ) -> impl Future<Output = Result<PortalThemeConfig, CoreError>> + Send;

    // ---------- New collection API ----------

    fn list_themes(
        &self,
        identity: Identity,
        realm_name: String,
        request: PageRequest<PortalThemeFilter, PortalThemeSortField>,
    ) -> impl Future<Output = Result<Page<PortalTheme>, CoreError>> + Send;

    fn get_theme_by_id(
        &self,
        identity: Identity,
        input: GetThemeByIdInput,
    ) -> impl Future<Output = Result<PortalTheme, CoreError>> + Send;

    fn create_theme(
        &self,
        identity: Identity,
        input: CreateThemeInput,
    ) -> impl Future<Output = Result<PortalTheme, CoreError>> + Send;

    fn update_theme_metadata(
        &self,
        identity: Identity,
        input: UpdateThemeMetadataInput,
    ) -> impl Future<Output = Result<PortalTheme, CoreError>> + Send;

    fn update_theme_page(
        &self,
        identity: Identity,
        input: UpdateThemePageInput,
    ) -> impl Future<Output = Result<PortalTheme, CoreError>> + Send;

    fn activate_theme(
        &self,
        identity: Identity,
        input: GetThemeByIdInput,
    ) -> impl Future<Output = Result<(), CoreError>> + Send;

    fn deactivate_theme(
        &self,
        identity: Identity,
        input: ListThemesInput,
    ) -> impl Future<Output = Result<(), CoreError>> + Send;

    fn delete_theme(
        &self,
        identity: Identity,
        input: GetThemeByIdInput,
    ) -> impl Future<Output = Result<(), CoreError>> + Send;

    fn get_active_theme(
        &self,
        input: ListThemesInput,
    ) -> impl Future<Output = Result<Option<PortalTheme>, CoreError>> + Send;
}

#[cfg_attr(any(test, feature = "mock"), mockall::automock)]
pub trait PortalThemeRepository: Send + Sync {
    fn get_by_realm(
        &self,
        realm_id: Uuid,
    ) -> impl Future<Output = Result<Option<PortalTheme>, CoreError>> + Send;

    fn upsert(
        &self,
        realm_id: Uuid,
        config: PortalThemeConfig,
    ) -> impl Future<Output = Result<PortalTheme, CoreError>> + Send;

    fn list(
        &self,
        scope: &RealmScope,
        request: &PageRequest<PortalThemeFilter, PortalThemeSortField>,
    ) -> impl Future<Output = Result<Page<PortalTheme>, CoreError>> + Send;

    fn get_by_id(
        &self,
        realm_id: Uuid,
        theme_id: Uuid,
    ) -> impl Future<Output = Result<Option<Unscoped<PortalTheme>>, CoreError>> + Send;

    fn create(
        &self,
        realm_id: Uuid,
        name: String,
        layout_id: Option<Uuid>,
        config: PortalThemeConfig,
    ) -> impl Future<Output = Result<PortalTheme, CoreError>> + Send;

    fn update_metadata(
        &self,
        theme: &Scoped<PortalTheme>,
        name: String,
        layout_id: Option<Uuid>,
        config: PortalThemeConfig,
    ) -> impl Future<Output = Result<PortalTheme, CoreError>> + Send;

    fn update_page(
        &self,
        theme: &Scoped<PortalTheme>,
        page_type: PortalPageType,
        tree: serde_json::Value,
    ) -> impl Future<Output = Result<PortalTheme, CoreError>> + Send;

    fn activate(
        &self,
        theme: &Scoped<PortalTheme>,
    ) -> impl Future<Output = Result<(), CoreError>> + Send;

    fn deactivate(&self, scope: &RealmScope) -> impl Future<Output = Result<(), CoreError>> + Send;

    fn delete(
        &self,
        theme: &Scoped<PortalTheme>,
    ) -> impl Future<Output = Result<(), CoreError>> + Send;

    fn get_active(
        &self,
        realm_id: Uuid,
    ) -> impl Future<Output = Result<Option<PortalTheme>, CoreError>> + Send;
}

pub trait PortalThemePolicy: Send + Sync {
    fn can_view_theme(
        &self,
        identity: &Identity,
        target_realm: &Realm,
    ) -> impl Future<Output = Result<bool, CoreError>> + Send;

    fn can_manage_theme(
        &self,
        identity: &Identity,
        target_realm: &Realm,
    ) -> impl Future<Output = Result<bool, CoreError>> + Send;
}

pub struct GetThemeInput {
    pub realm_name: String,
}

pub struct UpdateThemeInput {
    pub realm_name: String,
    pub config: PortalThemeConfig,
}

pub struct ListThemesInput {
    pub realm_name: String,
}

pub struct GetThemeByIdInput {
    pub realm_name: String,
    pub theme_id: Uuid,
}

pub struct CreateThemeInput {
    pub realm_name: String,
    pub name: String,
    pub layout_id: Option<Uuid>,
    pub config: PortalThemeConfig,
}

pub struct UpdateThemeMetadataInput {
    pub realm_name: String,
    pub theme_id: Uuid,
    pub name: String,
    pub layout_id: Option<Uuid>,
    pub config: PortalThemeConfig,
}

pub struct UpdateThemePageInput {
    pub realm_name: String,
    pub theme_id: Uuid,
    pub page_type: PortalPageType,
    pub tree: serde_json::Value,
}

pub struct ImportPortalThemeLayout {
    pub name: String,
    pub tree: serde_json::Value,
}

pub struct ImportPortalThemeInput {
    pub realm_name: String,
    pub name: String,
    pub config: PortalThemeConfig,
    /// Every page the file carries, in the order it should be written.
    pub pages: Vec<(PortalPageType, serde_json::Value)>,
    pub layout: Option<ImportPortalThemeLayout>,
}
