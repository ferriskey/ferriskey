use chrono::{DateTime, Utc};
use thiserror::Error;
use uuid::Uuid;

use super::{CertificateThumbprint, ClientCertificate};
use crate::auth::Identity;
use crate::common::app_errors::CoreError;
use crate::realm::RealmId;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustAnchor {
    pub id: Uuid,
    pub realm_id: RealmId,
    pub name: String,
    pub certificate_der: Vec<u8>,
    pub thumbprint: CertificateThumbprint,
    pub subject: String,
    pub not_before: DateTime<Utc>,
    pub not_after: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateTrustAnchorInput {
    pub realm_name: String,
    pub name: String,
    pub certificate_pem: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustAnchorReference {
    pub realm_name: String,
    pub id: Uuid,
}

#[cfg_attr(any(test, feature = "mock"), mockall::automock)]
pub trait TrustAnchorRepository: Send + Sync {
    fn create(&self, anchor: &TrustAnchor) -> impl Future<Output = Result<(), CoreError>> + Send;

    fn list(
        &self,
        realm_id: RealmId,
    ) -> impl Future<Output = Result<Vec<TrustAnchor>, CoreError>> + Send;

    fn get(
        &self,
        realm_id: RealmId,
        id: Uuid,
    ) -> impl Future<Output = Result<Option<TrustAnchor>, CoreError>> + Send;

    fn delete(
        &self,
        realm_id: RealmId,
        id: Uuid,
    ) -> impl Future<Output = Result<(), CoreError>> + Send;
}

pub trait TrustAnchorService: Send + Sync {
    fn create_trust_anchor(
        &self,
        identity: Identity,
        input: CreateTrustAnchorInput,
    ) -> impl Future<Output = Result<TrustAnchor, CoreError>> + Send;

    fn list_trust_anchors(
        &self,
        identity: Identity,
        realm_name: String,
    ) -> impl Future<Output = Result<Vec<TrustAnchor>, CoreError>> + Send;

    fn get_trust_anchor(
        &self,
        identity: Identity,
        reference: TrustAnchorReference,
    ) -> impl Future<Output = Result<TrustAnchor, CoreError>> + Send;

    fn delete_trust_anchor(
        &self,
        identity: Identity,
        reference: TrustAnchorReference,
    ) -> impl Future<Output = Result<(), CoreError>> + Send;
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum CertificateTrustError {
    #[error("no trust anchor of the realm issued the certificate")]
    UnknownIssuer,
    #[error("the certificate is expired or not yet valid")]
    NotValidAtThisTime,
    #[error("the certificate is not meant for client authentication")]
    NotForClientAuthentication,
    #[error("the certificate is revoked")]
    Revoked,
    #[error("the certificate could not be validated: {0}")]
    Invalid(String),
}

#[cfg_attr(any(test, feature = "mock"), mockall::automock)]
pub trait CertificateTrustValidator: Send + Sync {
    fn validate(
        &self,
        certificate: &ClientCertificate,
        anchors: &[TrustAnchor],
        at: DateTime<Utc>,
    ) -> impl Future<Output = Result<(), CertificateTrustError>> + Send;
}
