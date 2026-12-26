use chrono::{DateTime, Utc};
use thiserror::Error;
use url::Url;
use uuid::Uuid;

use super::{CertificateThumbprint, ClientCertificate};
use crate::auth::Identity;
use crate::common::app_errors::CoreError;
use crate::realm::RealmId;

pub const MAX_TRUST_ANCHORS_PER_REALM: u64 = 50;
pub const MAX_REVOCATION_URL_LENGTH: usize = 2048;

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
    pub revocation: RevocationSettings,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum UnknownRevocationStatus {
    #[default]
    Refuse,
    Accept,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RevocationSettings {
    pub crl_url: Option<String>,
    pub ocsp_url: Option<String>,
    pub unknown_status: UnknownRevocationStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum InvalidRevocationSettings {
    #[error("crl_url must be an http(s) url without credentials")]
    CrlUrl,
    #[error("ocsp_url must be an http(s) url without credentials")]
    OcspUrl,
    #[error("a revocation url must be at most {MAX_REVOCATION_URL_LENGTH} characters")]
    UrlTooLong,
}

/// What an update says about the revocation settings: `None` keeps the current
/// value, `Some(None)` removes the address.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RevocationChange {
    pub crl_url: Option<Option<String>>,
    pub ocsp_url: Option<Option<String>>,
    pub unknown_status: Option<UnknownRevocationStatus>,
}

impl RevocationChange {
    pub fn applied_to(self, current: RevocationSettings) -> RevocationSettings {
        RevocationSettings {
            crl_url: self.crl_url.unwrap_or(current.crl_url),
            ocsp_url: self.ocsp_url.unwrap_or(current.ocsp_url),
            unknown_status: self.unknown_status.unwrap_or(current.unknown_status),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustAnchorChange {
    pub realm_id: RealmId,
    pub id: Uuid,
    pub name: String,
    pub revocation: RevocationChange,
    pub updated_at: DateTime<Utc>,
}

/// An address without its query string, where a key or a token may be.
pub fn without_query(url: &str) -> &str {
    url.split(['?', '#']).next().unwrap_or(url)
}

impl RevocationSettings {
    pub fn without_queries(&self) -> Self {
        let without_query =
            |url: &Option<String>| url.as_deref().map(|url| without_query(url).to_string());

        Self {
            crl_url: without_query(&self.crl_url),
            ocsp_url: without_query(&self.ocsp_url),
            unknown_status: self.unknown_status,
        }
    }

    pub fn is_checked(&self) -> bool {
        self.crl_url.is_some() || self.ocsp_url.is_some()
    }

    pub fn validate(&self) -> Result<(), InvalidRevocationSettings> {
        if [&self.crl_url, &self.ocsp_url]
            .into_iter()
            .flatten()
            .any(|url| url.chars().count() > MAX_REVOCATION_URL_LENGTH)
        {
            return Err(InvalidRevocationSettings::UrlTooLong);
        }
        if self.crl_url.as_deref().is_some_and(|url| !is_http_url(url)) {
            return Err(InvalidRevocationSettings::CrlUrl);
        }
        if self
            .ocsp_url
            .as_deref()
            .is_some_and(|url| !is_http_url(url))
        {
            return Err(InvalidRevocationSettings::OcspUrl);
        }
        Ok(())
    }
}

fn is_http_url(raw: &str) -> bool {
    Url::parse(raw).is_ok_and(|url| {
        matches!(url.scheme(), "https" | "http")
            && url.host().is_some()
            && url.username().is_empty()
            && url.password().is_none()
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateTrustAnchorInput {
    pub realm_name: String,
    pub name: String,
    pub certificate_pem: String,
    pub revocation: RevocationSettings,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateTrustAnchorInput {
    pub reference: TrustAnchorReference,
    pub name: String,
    pub revocation: RevocationChange,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustAnchorReference {
    pub realm_name: String,
    pub id: Uuid,
}

#[cfg_attr(any(test, feature = "mock"), mockall::automock)]
pub trait TrustAnchorRepository: Send + Sync {
    /// Fails with [`CoreError::TrustAnchorLimitReached`] when the realm already
    /// holds `limit` anchors, however many are created at the same time.
    fn create(
        &self,
        anchor: &TrustAnchor,
        limit: u64,
    ) -> impl Future<Output = Result<(), CoreError>> + Send;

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

    /// Writes what `change` names and nothing else, so that two updates at the
    /// same time cannot undo each other. Gives the anchor as it is stored.
    fn update(
        &self,
        change: TrustAnchorChange,
    ) -> impl Future<Output = Result<TrustAnchor, CoreError>> + Send;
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

    fn update_trust_anchor(
        &self,
        identity: Identity,
        input: UpdateTrustAnchorInput,
    ) -> impl Future<Output = Result<TrustAnchor, CoreError>> + Send;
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
    #[error("the revocation status of the certificate could not be read")]
    RevocationStatusUnknown,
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

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(crl_url: Option<&str>, ocsp_url: Option<&str>) -> RevocationSettings {
        RevocationSettings {
            crl_url: crl_url.map(str::to_string),
            ocsp_url: ocsp_url.map(str::to_string),
            unknown_status: UnknownRevocationStatus::default(),
        }
    }

    #[test]
    fn revocation_is_checked_once_a_source_is_named() {
        assert!(!settings(None, None).is_checked());
        assert!(settings(Some("http://pki.example/ca.crl"), None).is_checked());
        assert!(settings(None, Some("http://ocsp.example")).is_checked());
        assert_eq!(
            RevocationSettings::default().unknown_status,
            UnknownRevocationStatus::Refuse
        );
    }

    #[test]
    fn a_source_has_a_bounded_length() {
        let url_of = |length: usize| {
            let start = "http://pki.example/";
            format!("{start}{}", "a".repeat(length - start.len()))
        };
        let longest = url_of(MAX_REVOCATION_URL_LENGTH);
        let too_long = url_of(MAX_REVOCATION_URL_LENGTH + 1);

        assert_eq!(settings(Some(&longest), Some(&longest)).validate(), Ok(()));
        for too_long in [
            settings(Some(&too_long), None),
            settings(None, Some(&too_long)),
        ] {
            assert_eq!(
                too_long.validate(),
                Err(InvalidRevocationSettings::UrlTooLong)
            );
        }
    }

    #[test]
    fn sources_are_plain_http_urls() {
        assert_eq!(settings(None, None).validate(), Ok(()));
        assert_eq!(
            settings(
                Some("http://pki.example/ca.crl"),
                Some("https://ocsp.example/")
            )
            .validate(),
            Ok(())
        );
        for url in [
            "",
            "pki.example/ca.crl",
            "ldap://pki.example/ca.crl",
            "file:///etc/ca.crl",
            "https://user:pw@pki.example/ca.crl",
        ] {
            assert_eq!(
                settings(Some(url), None).validate(),
                Err(InvalidRevocationSettings::CrlUrl),
                "{url:?}"
            );
            assert_eq!(
                settings(None, Some(url)).validate(),
                Err(InvalidRevocationSettings::OcspUrl),
                "{url:?}"
            );
        }
    }
}
