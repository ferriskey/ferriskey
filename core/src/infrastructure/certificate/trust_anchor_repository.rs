use chrono::Utc;
use sea_orm::{
    ActiveValue::Set,
    ColumnTrait, DatabaseConnection, DbErr, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder,
    QuerySelect, SqlErr, TransactionTrait,
    sea_query::{Expr, LockType},
};
use tracing::instrument;
use uuid::Uuid;

use crate::domain::certificate::{
    CertificateThumbprint, RevocationChange, RevocationSettings, TrustAnchor, TrustAnchorChange,
    TrustAnchorRepository, UnknownRevocationStatus,
};
use crate::domain::common::entities::app_errors::CoreError;
use crate::domain::realm::entities::RealmId;
use crate::entity::{realm_trust_anchors as rows, realms};

#[derive(Debug, Clone)]
pub struct PostgresTrustAnchorRepository {
    db: DatabaseConnection,
}

impl PostgresTrustAnchorRepository {
    pub fn new(db: DatabaseConnection) -> Self {
        Self { db }
    }
}

fn storage_error(context: &'static str) -> impl Fn(DbErr) -> CoreError {
    move |error| {
        tracing::error!(error = %error, "trust anchor storage failed: {context}");
        CoreError::InternalServerError
    }
}

fn row_to_anchor(row: rows::Model) -> Result<TrustAnchor, CoreError> {
    let thumbprint = CertificateThumbprint::try_from(row.thumbprint).map_err(|_| {
        tracing::error!(trust_anchor.id = %row.id, "stored trust anchor has a malformed thumbprint");
        CoreError::InternalServerError
    })?;
    Ok(TrustAnchor {
        id: row.id,
        realm_id: RealmId::from(row.realm_id),
        name: row.name,
        certificate_der: row.certificate_der,
        thumbprint,
        subject: row.subject,
        not_before: row.not_before.with_timezone(&Utc),
        not_after: row.not_after.with_timezone(&Utc),
        created_at: row.created_at.with_timezone(&Utc),
        updated_at: row.updated_at.with_timezone(&Utc),
        revocation: RevocationSettings {
            crl_url: row.crl_url,
            ocsp_url: row.ocsp_url,
            unknown_status: if row.accept_unknown_revocation_status {
                UnknownRevocationStatus::Accept
            } else {
                UnknownRevocationStatus::Refuse
            },
        },
    })
}

fn accepts_unknown(anchor: &TrustAnchor) -> bool {
    anchor.revocation.unknown_status == UnknownRevocationStatus::Accept
}

impl TrustAnchorRepository for PostgresTrustAnchorRepository {
    #[instrument(skip(self, anchor), fields(realm.id = ?anchor.realm_id))]
    async fn create(&self, anchor: &TrustAnchor, limit: u64) -> Result<(), CoreError> {
        let realm_id = Uuid::from(anchor.realm_id);
        let model = rows::ActiveModel {
            id: Set(anchor.id),
            realm_id: Set(realm_id),
            name: Set(anchor.name.clone()),
            certificate_der: Set(anchor.certificate_der.clone()),
            thumbprint: Set(anchor.thumbprint.as_str().to_string()),
            subject: Set(anchor.subject.clone()),
            not_before: Set(anchor.not_before.fixed_offset()),
            not_after: Set(anchor.not_after.fixed_offset()),
            created_at: Set(anchor.created_at.fixed_offset()),
            updated_at: Set(anchor.updated_at.fixed_offset()),
            crl_url: Set(anchor.revocation.crl_url.clone()),
            ocsp_url: Set(anchor.revocation.ocsp_url.clone()),
            accept_unknown_revocation_status: Set(accepts_unknown(anchor)),
        };
        let tx = self.db.begin().await.map_err(storage_error("create"))?;
        realms::Entity::find_by_id(realm_id)
            .lock(LockType::NoKeyUpdate)
            .one(&tx)
            .await
            .map_err(storage_error("create"))?
            .ok_or(CoreError::NotFound)?;
        let held = rows::Entity::find()
            .filter(rows::Column::RealmId.eq(realm_id))
            .count(&tx)
            .await
            .map_err(storage_error("create"))?;
        if held >= limit {
            return Err(CoreError::TrustAnchorLimitReached(limit));
        }
        rows::Entity::insert(model)
            .exec_without_returning(&tx)
            .await
            .map_err(|error| match error.sql_err() {
                Some(SqlErr::UniqueConstraintViolation(_)) => CoreError::AlreadyExists,
                Some(SqlErr::ForeignKeyConstraintViolation(_)) => CoreError::NotFound,
                _ => storage_error("create")(error),
            })?;
        tx.commit().await.map_err(storage_error("create"))
    }

    #[instrument(skip(self), fields(realm.id = ?realm_id))]
    async fn list(&self, realm_id: RealmId) -> Result<Vec<TrustAnchor>, CoreError> {
        rows::Entity::find()
            .filter(rows::Column::RealmId.eq(Uuid::from(realm_id)))
            .order_by_asc(rows::Column::CreatedAt)
            .order_by_asc(rows::Column::Id)
            .all(&self.db)
            .await
            .map_err(storage_error("list"))?
            .into_iter()
            .map(row_to_anchor)
            .collect()
    }

    #[instrument(skip(self), fields(realm.id = ?realm_id))]
    async fn get(&self, realm_id: RealmId, id: Uuid) -> Result<Option<TrustAnchor>, CoreError> {
        rows::Entity::find()
            .filter(rows::Column::Id.eq(id))
            .filter(rows::Column::RealmId.eq(Uuid::from(realm_id)))
            .one(&self.db)
            .await
            .map_err(storage_error("get"))?
            .map(row_to_anchor)
            .transpose()
    }

    #[instrument(skip(self), fields(realm.id = ?realm_id))]
    async fn delete(&self, realm_id: RealmId, id: Uuid) -> Result<(), CoreError> {
        let result = rows::Entity::delete_many()
            .filter(rows::Column::Id.eq(id))
            .filter(rows::Column::RealmId.eq(Uuid::from(realm_id)))
            .exec(&self.db)
            .await
            .map_err(storage_error("delete"))?;
        if result.rows_affected == 0 {
            return Err(CoreError::NotFound);
        }
        Ok(())
    }

    #[instrument(skip(self, change), fields(realm.id = ?change.realm_id))]
    async fn update(&self, change: TrustAnchorChange) -> Result<TrustAnchor, CoreError> {
        let RevocationChange {
            crl_url,
            ocsp_url,
            unknown_status,
        } = change.revocation;
        let mut update = rows::Entity::update_many()
            .col_expr(rows::Column::Name, Expr::value(change.name))
            .col_expr(
                rows::Column::UpdatedAt,
                Expr::value(change.updated_at.fixed_offset()),
            );
        if let Some(crl_url) = crl_url {
            update = update.col_expr(rows::Column::CrlUrl, Expr::value(crl_url));
        }
        if let Some(ocsp_url) = ocsp_url {
            update = update.col_expr(rows::Column::OcspUrl, Expr::value(ocsp_url));
        }
        if let Some(status) = unknown_status {
            update = update.col_expr(
                rows::Column::AcceptUnknownRevocationStatus,
                Expr::value(status == UnknownRevocationStatus::Accept),
            );
        }

        update
            .filter(rows::Column::Id.eq(change.id))
            .filter(rows::Column::RealmId.eq(Uuid::from(change.realm_id)))
            .exec_with_returning(&self.db)
            .await
            .map_err(|error| match error.sql_err() {
                Some(SqlErr::UniqueConstraintViolation(_)) => CoreError::AlreadyExists,
                _ => storage_error("update")(error),
            })?
            .pop()
            .ok_or(CoreError::NotFound)
            .and_then(row_to_anchor)
    }
}
