use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, Condition, DatabaseConnection, EntityTrait,
    QueryFilter, QuerySelect, QueryTrait, Select, TransactionTrait, sea_query::Expr,
};

use crate::{
    domain::common::entities::app_errors::CoreError,
    entity::realms::{ActiveModel, Entity as RealmEntity},
};

use chrono::Utc;
use uuid::Uuid;

use crate::domain::common::locale::{Locale, SupportedLocales};
use crate::domain::common::pagination::{Page, PageRequest};
use crate::domain::realm::entities::RealmId;
use crate::domain::realm::entities::{RealmFilter, RealmSortField};
use crate::domain::realm::{
    entities::{Realm, RealmSetting, RealmSettingUpdate},
    ports::RealmRepository,
};
use crate::entity::realms;
use crate::infrastructure::pagination::{SortColumn, contains, paginate};
use ferriskey_domain::authentication::assurance::AcrLoaMap;
use ferriskey_domain::realm::LoginAliases;
use tracing::{error, info_span};

impl SortColumn<realms::Entity> for RealmSortField {
    fn column(&self) -> realms::Column {
        match self {
            RealmSortField::Name => realms::Column::Name,
            RealmSortField::CreatedAt => realms::Column::CreatedAt,
            RealmSortField::UpdatedAt => realms::Column::UpdatedAt,
        }
    }
}

fn listing_select(accessible: &[RealmId], filter: &RealmFilter) -> Select<realms::Entity> {
    RealmEntity::find()
        .filter(realms::Column::Id.is_in(accessible.iter().map(|id| Uuid::from(*id))))
        .apply_if(filter.search.as_deref(), |select, value| {
            select.filter(
                Condition::any()
                    .add(contains(realms::Column::Name, value))
                    .add(contains(realms::Column::DisplayName, value)),
            )
        })
        .apply_if(filter.name.as_deref(), |select, value| {
            select.filter(contains(realms::Column::Name, value))
        })
        .apply_if(filter.display_name.as_deref(), |select, value| {
            select.filter(contains(realms::Column::DisplayName, value))
        })
}

/// Recognise a Postgres unique-constraint violation (SQLSTATE 23505).
///
/// The realm name is unique in the schema, so an insert that trips this is a
/// caller asking for a name that is taken — a conflict, not a server fault.
/// Matching on the SQLSTATE rather than the message keeps this independent of
/// the constraint's name and of the server's locale.
fn is_unique_violation(error: &sea_orm::DbErr) -> bool {
    matches!(
        error.sql_err(),
        Some(sea_orm::SqlErr::UniqueConstraintViolation(_))
    )
}

#[derive(Debug, Clone)]
pub struct PostgresRealmRepository {
    pub db: DatabaseConnection,
}

impl PostgresRealmRepository {
    pub fn new(db: DatabaseConnection) -> Self {
        Self { db }
    }
}

impl RealmRepository for PostgresRealmRepository {
    async fn fetch_realm(&self) -> Result<Vec<Realm>, CoreError> {
        let realms = RealmEntity::find()
            .all(&self.db)
            .await
            .map_err(|_| CoreError::InternalServerError)?
            .iter()
            .map(Realm::from)
            .collect::<Vec<Realm>>();

        Ok(realms)
    }

    async fn list(
        &self,
        accessible: &[RealmId],
        request: &PageRequest<RealmFilter, RealmSortField>,
    ) -> Result<Page<Realm>, CoreError> {
        let select = listing_select(accessible, &request.filter);
        let (models, total) = paginate(&self.db, select, request).await.map_err(|e| {
            error!("error listing realms: {:?}", e);
            CoreError::InternalServerError
        })?;

        Ok(Page::new(
            models.into_iter().map(Realm::from).collect(),
            total,
            request.page,
            request.limit,
        ))
    }

    async fn get_by_name(&self, name: &str) -> Result<Option<Realm>, CoreError> {
        info_span!("Fetching realm by name", name = name);
        let realm_model = RealmEntity::find()
            .filter(crate::entity::realms::Column::Name.eq(name))
            .one(&self.db)
            .await
            .map_err(|_| CoreError::InternalServerError)?;

        let Some(model) = realm_model else {
            return Ok(None);
        };

        let mut realm = Realm::from(model);

        let settings = crate::entity::realm_settings::Entity::find()
            .filter(crate::entity::realm_settings::Column::RealmId.eq::<Uuid>(realm.id.into()))
            .one(&self.db)
            .await
            .map_err(|_| CoreError::InternalServerError)?;

        realm.settings = settings.map(RealmSetting::from);

        Ok(Some(realm))
    }

    async fn get_by_id(
        &self,
        realm_id: crate::domain::realm::entities::RealmId,
    ) -> Result<Option<Realm>, CoreError> {
        let realm = RealmEntity::find()
            .filter(crate::entity::realms::Column::Id.eq::<Uuid>(realm_id.into()))
            .one(&self.db)
            .await
            .map_err(|_| CoreError::InternalServerError)?
            .map(Realm::from);

        Ok(realm)
    }

    async fn create_realm(
        &self,
        name: String,
        display_name: Option<String>,
    ) -> Result<Realm, CoreError> {
        let realm_name = name.clone();
        let mut realm = Realm::new(name);
        realm.display_name = display_name;

        let new_realm = ActiveModel {
            id: Set(realm.id.into()),
            name: Set(realm.name),
            display_name: Set(realm.display_name),
            created_at: Set(realm.created_at.naive_utc()),
            updated_at: Set(realm.updated_at.naive_utc()),
        };

        let name_for_error = realm_name.clone();
        let result_insert = new_realm.insert(&self.db).await.map_err(|e| {
            if is_unique_violation(&e) {
                return CoreError::RealmAlreadyExists(name_for_error);
            }
            tracing::error!("Failed to insert realm: {:?}", e);
            CoreError::InternalServerError
        })?;

        let realm = result_insert.into();

        Ok(realm)
    }

    async fn update_realm(
        &self,
        realm_name: String,
        name: String,
        display_name: Option<String>,
    ) -> Result<Realm, CoreError> {
        let realm = RealmEntity::find()
            .filter(crate::entity::realms::Column::Name.eq(realm_name))
            .one(&self.db)
            .await
            .map_err(|_| CoreError::InternalServerError)?
            .ok_or(CoreError::NotFound)?;

        let mut realm: ActiveModel = realm.into();
        realm.name = Set(name.clone());
        realm.display_name = Set(display_name);
        realm.updated_at = Set(Utc::now().naive_utc());
        realm
            .update(&self.db)
            .await
            .map_err(|_| CoreError::InternalServerError)?;

        let updated_realm = RealmEntity::find()
            .filter(crate::entity::realms::Column::Name.eq(name))
            .one(&self.db)
            .await
            .map_err(|_| CoreError::InternalServerError)?
            .map(Realm::from);
        let updated_realm = updated_realm.ok_or(CoreError::InternalServerError)?;
        Ok(updated_realm)
    }

    async fn delete_by_name(&self, name: &str) -> Result<(), CoreError> {
        let res = RealmEntity::delete_many()
            .filter(crate::entity::realms::Column::Name.eq(name))
            .exec(&self.db)
            .await
            .map_err(|_| CoreError::InternalServerError)?;

        if res.rows_affected == 0 {
            return Err(CoreError::InternalServerError);
        }

        Ok(())
    }

    async fn create_realm_settings(
        &self,
        realm_id: RealmId,
        algorithm: String,
    ) -> Result<RealmSetting, CoreError> {
        let realm_setting = RealmSetting::new(realm_id, Some(algorithm));

        let active_model = crate::entity::realm_settings::ActiveModel {
            id: Set(realm_setting.id),
            realm_id: Set(realm_setting.realm_id.into()),
            default_signing_algorithm: Set(realm_setting.default_signing_algorithm),
            updated_at: Set(realm_setting.updated_at.naive_utc()),
            ..Default::default()
        };

        let model: RealmSetting = active_model
            .insert(&self.db)
            .await
            .map_err(|e| {
                tracing::error!("Failed to insert realm setting: {:?}", e);
                CoreError::InternalServerError
            })?
            .into();

        Ok(model)
    }

    async fn update_realm_setting(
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
        client_secret_lifetime_secs: Option<Option<i64>>,
        client_secret_default_grace_secs: Option<Option<i64>>,
    ) -> Result<RealmSettingUpdate, CoreError> {
        let txn = self
            .db
            .begin()
            .await
            .map_err(|_| CoreError::InternalServerError)?;

        let realm_setting = crate::entity::realm_settings::Entity::find()
            .filter(crate::entity::realm_settings::Column::RealmId.eq::<Uuid>(realm_id.into()))
            .lock_exclusive()
            .one(&txn)
            .await
            .map_err(|_| CoreError::InternalServerError)?
            .ok_or(CoreError::NotFound)?;
        let before = RealmSetting::from(realm_setting.clone());

        let mut realm_setting: crate::entity::realm_settings::ActiveModel = realm_setting.into();

        if let Some(algorithm) = algorithm {
            realm_setting.default_signing_algorithm = Set(Some(algorithm));
        }

        if let Some(user_registration) = user_registration_enabled {
            realm_setting.user_registration_enabled = Set(user_registration);
        }

        if let Some(forgot_password_enabled) = forgot_password_enabled {
            realm_setting.forgot_password_enabled = Set(forgot_password_enabled);
        }

        if let Some(remember_me_enabled) = remember_me_enabled {
            realm_setting.remember_me_enabled = Set(remember_me_enabled);
        }

        if let Some(magic_link_enabled) = magic_link_enabled {
            realm_setting.magic_link_enabled = Set(magic_link_enabled);
        }

        if let Some(magic_link_ttl) = magic_link_ttl {
            let ttl_minutes = i32::try_from(magic_link_ttl).map_err(|_| CoreError::Invalid)?;
            realm_setting.magic_link_ttl_minutes = Set(ttl_minutes);
        }

        if let Some(passkey_enabled) = passkey_enabled {
            realm_setting.passkey_enabled = Set(passkey_enabled);
        }

        if let Some(compass_enabled) = compass_enabled {
            realm_setting.compass_enabled = Set(compass_enabled);
        }

        if let Some(lifetime) = access_token_lifetime {
            realm_setting.access_token_lifetime_secs =
                Set(i32::try_from(lifetime).map_err(|_| CoreError::Invalid)?);
        }

        if let Some(lifetime) = refresh_token_lifetime {
            realm_setting.refresh_token_lifetime_secs =
                Set(i32::try_from(lifetime).map_err(|_| CoreError::Invalid)?);
        }

        if let Some(lifetime) = id_token_lifetime {
            realm_setting.id_token_lifetime_secs =
                Set(i32::try_from(lifetime).map_err(|_| CoreError::Invalid)?);
        }

        if let Some(lifetime) = temporary_token_lifetime {
            realm_setting.temporary_token_lifetime_secs =
                Set(i32::try_from(lifetime).map_err(|_| CoreError::Invalid)?);
        }

        if let Some(value) = reset_password_template_id {
            realm_setting.reset_password_template_id = Set(value);
        }

        if let Some(value) = magic_link_template_id {
            realm_setting.magic_link_template_id = Set(value);
        }

        if let Some(value) = email_verification_template_id {
            realm_setting.email_verification_template_id = Set(value);
        }

        if let Some(value) = email_verification_enabled {
            realm_setting.email_verification_enabled = Set(value);
        }

        if let Some(hours) = email_verification_ttl_hours {
            realm_setting.email_verification_ttl_hours =
                Set(i32::try_from(hours).map_err(|_| CoreError::Invalid)?);
        }

        if let Some(threshold) = lockout_threshold {
            realm_setting.lockout_threshold = Set(threshold);
        }

        if let Some(duration) = lockout_duration_seconds {
            realm_setting.lockout_duration_seconds = Set(duration);
        }

        if let Some(aliases) = login_aliases {
            realm_setting.login_aliases =
                Set(aliases.as_slice().iter().map(|a| a.to_string()).collect());
        }

        if let Some(locales) = locales {
            realm_setting.default_locale = Set(locales.default_locale().to_string());
            realm_setting.supported_locales =
                Set(locales.all().iter().map(Locale::to_string).collect());
        }

        if let Some(mode) = seawatch_pii_mode {
            realm_setting.seawatch_pii_mode = Set(mode);
        }

        if let Some(key) = seawatch_pseudo_key {
            realm_setting.seawatch_pseudo_key = Set(key);
        }

        if let Some(require_mfa) = require_mfa {
            realm_setting.require_mfa = Set(require_mfa);
        }

        if let Some(edit_username_enabled) = edit_username_enabled {
            realm_setting.edit_username_enabled = Set(edit_username_enabled);
        }

        if let Some(webhook_retry_max_attempts) = webhook_retry_max_attempts {
            realm_setting.webhook_retry_max_attempts = Set(webhook_retry_max_attempts);
        }

        if let Some(webhook_retry_base_delay_ms) = webhook_retry_base_delay_ms {
            realm_setting.webhook_retry_base_delay_ms = Set(webhook_retry_base_delay_ms);
        }

        if let Some(webhook_retry_max_delay_ms) = webhook_retry_max_delay_ms {
            realm_setting.webhook_retry_max_delay_ms = Set(webhook_retry_max_delay_ms);
        }

        if let Some(webhook_retry_max_total_delay_ms) = webhook_retry_max_total_delay_ms {
            realm_setting.webhook_retry_max_total_delay_ms = Set(webhook_retry_max_total_delay_ms);
        }

        if let Some(cimd_enabled) = cimd_enabled {
            realm_setting.cimd_enabled = Set(cimd_enabled);
        }

        if let Some(dcr_enabled) = dcr_enabled {
            realm_setting.dcr_enabled = Set(dcr_enabled);
        }

        if let Some(cimd_allowed_hosts) = cimd_allowed_hosts {
            realm_setting.cimd_allowed_hosts = Set(cimd_allowed_hosts);
        }

        if let Some(account_chooser_enabled) = account_chooser_enabled {
            realm_setting.account_chooser_enabled = Set(account_chooser_enabled);
        }

        if let Some(account_chooser_show_email) = account_chooser_show_email {
            realm_setting.account_chooser_show_email = Set(account_chooser_show_email);
        }

        let retained_resources = allowed_resources.clone();
        if let Some(allowed_resources) = allowed_resources {
            realm_setting.allowed_resources = Set(allowed_resources);
        }

        if let Some(required) = require_pushed_authorization_requests {
            realm_setting.require_pushed_authorization_requests = Set(required);
        }
        if let Some(required) = require_client_certificate_authentication {
            realm_setting.require_client_certificate_authentication = Set(required);
        }
        if let Some(required) = require_certificate_bound_access_tokens {
            realm_setting.require_certificate_bound_access_tokens = Set(required);
        }
        if let Some(acr_loa_map) = acr_loa_map {
            realm_setting.acr_loa_map =
                Set(serde_json::to_value(&acr_loa_map)
                    .map_err(|_| CoreError::InternalServerError)?);
        }
        if let Some(lifetime_secs) = client_secret_lifetime_secs {
            realm_setting.client_secret_lifetime_secs = Set(lifetime_secs);
        }
        if let Some(grace_secs) = client_secret_default_grace_secs {
            realm_setting.client_secret_default_grace_secs = Set(grace_secs);
        }

        realm_setting.updated_at = Set(Utc::now().naive_utc());

        let after = realm_setting
            .update(&txn)
            .await
            .map_err(|_| CoreError::InternalServerError)?
            .into();

        if let Some(retained) = retained_resources {
            crate::entity::realm_resource_owners::Entity::delete_many()
                .filter(
                    crate::entity::realm_resource_owners::Column::RealmId
                        .eq::<Uuid>(realm_id.into()),
                )
                .filter(crate::entity::realm_resource_owners::Column::Uri.is_not_in(retained))
                .exec(&txn)
                .await
                .map_err(|_| CoreError::InternalServerError)?;
        }

        if let Some(Some(lifetime_secs)) = client_secret_lifetime_secs
            && lifetime_secs > 0
        {
            let now = Utc::now();
            let expires_at = now + chrono::Duration::seconds(lifetime_secs);
            crate::entity::clients::Entity::update_many()
                .col_expr(
                    crate::entity::clients::Column::SecretExpiresAt,
                    Expr::value(Some(expires_at.fixed_offset())),
                )
                .col_expr(
                    crate::entity::clients::Column::PreviousSecretExpiresAt,
                    Expr::cust_with_values(
                        "CASE WHEN previous_secret_expires_at IS NOT NULL AND previous_secret_expires_at > $1 THEN $1 ELSE previous_secret_expires_at END",
                        [expires_at.naive_utc()],
                    ),
                )
                .col_expr(
                    crate::entity::clients::Column::SecretExpiredEventAt,
                    Expr::value(Option::<chrono::DateTime<chrono::FixedOffset>>::None),
                )
                .col_expr(
                    crate::entity::clients::Column::UpdatedAt,
                    Expr::value(now.naive_utc()),
                )
                .filter(crate::entity::clients::Column::RealmId.eq::<Uuid>(realm_id.into()))
                .filter(crate::entity::clients::Column::PublicClient.eq(false))
                .filter(crate::entity::clients::Column::Secret.is_not_null())
                .filter(crate::entity::clients::Column::SecretLifetimeSecs.is_null())
                .filter(crate::entity::clients::Column::SecretExpiresAt.is_null())
                .exec(&txn)
                .await
                .map_err(|e| {
                    error!("failed to backfill client secret expiry for realm: {:?}", e);
                    CoreError::InternalServerError
                })?;
        }

        txn.commit()
            .await
            .map_err(|_| CoreError::InternalServerError)?;

        Ok(RealmSettingUpdate { before, after })
    }

    async fn get_realm_settings(
        &self,
        realm_id: RealmId,
    ) -> Result<Option<RealmSetting>, CoreError> {
        let realm_setting = crate::entity::realm_settings::Entity::find()
            .filter(crate::entity::realm_settings::Column::RealmId.eq::<Uuid>(realm_id.into()))
            .one(&self.db)
            .await
            .map_err(|_| CoreError::InternalServerError)?;

        Ok(realm_setting.map(|setting| setting.into()))
    }
}

#[cfg(test)]
mod tests {
    use sea_orm::{DbBackend, QueryTrait};
    use uuid::Uuid;

    use super::listing_select;
    use crate::domain::realm::entities::{RealmFilter, RealmId};

    fn sql(accessible: &[RealmId], filter: &RealmFilter) -> String {
        listing_select(accessible, filter)
            .build(DbBackend::Postgres)
            .to_string()
    }

    #[test]
    fn listing_is_always_bound_to_the_accessible_realms() {
        let first = Uuid::from_u128(1);
        let second = Uuid::from_u128(2);
        let sql = sql(
            &[RealmId::new(first), RealmId::new(second)],
            &RealmFilter::default(),
        );
        assert!(
            str::contains(
                &sql,
                &format!(r#""realms"."id" IN ('{first}', '{second}')"#)
            ),
            "{sql}"
        );
    }

    #[test]
    fn no_accessible_realm_matches_nothing() {
        let sql = sql(&[], &RealmFilter::default());
        assert!(str::contains(&sql, "WHERE 1 = 2"), "{sql}");
    }

    #[test]
    fn text_filters_are_escaped_contains_matches() {
        let sql = sql(
            &[RealmId::new(Uuid::nil())],
            &RealmFilter {
                name: Some("a%".to_string()),
                display_name: Some("b".to_string()),
                ..RealmFilter::default()
            },
        );
        assert!(
            str::contains(&sql, r#""realms"."name" ILIKE E'%a\\%%'"#),
            "{sql}"
        );
        assert!(
            str::contains(&sql, r#""realms"."display_name" ILIKE '%b%'"#),
            "{sql}"
        );
    }

    #[test]
    fn search_matches_the_name_or_the_display_name() {
        let sql = sql(
            &[RealmId::new(Uuid::nil())],
            &RealmFilter {
                search: Some("a%".to_string()),
                ..RealmFilter::default()
            },
        );
        assert!(
            str::contains(
                &sql,
                r#"(("realms"."name" ILIKE E'%a\\%%') OR ("realms"."display_name" ILIKE E'%a\\%%'))"#
            ),
            "{sql}"
        );
    }
}
