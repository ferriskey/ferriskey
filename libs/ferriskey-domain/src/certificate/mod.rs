use std::net::IpAddr;

use serde::{Deserialize, Serialize};
use thiserror::Error;

pub mod confirmation;
pub mod distinguished_name;
pub mod subject;
pub mod trust_anchor;

pub use confirmation::Confirmation;
pub use distinguished_name::{AttributeTypeAndValue, DistinguishedName, InvalidDistinguishedName};
pub use subject::{CertificateSubject, InvalidCertificateSubject, SubjectPattern};
pub use trust_anchor::{
    CertificateTrustError, CertificateTrustValidator, CreateTrustAnchorInput,
    InvalidRevocationSettings, MAX_REVOCATION_URL_LENGTH, MAX_TRUST_ANCHORS_PER_REALM,
    RevocationChange, RevocationSettings, TrustAnchor, TrustAnchorChange, TrustAnchorReference,
    TrustAnchorRepository, TrustAnchorService, UnknownRevocationStatus, UpdateTrustAnchorInput,
    without_query,
};

const THUMBPRINT_LENGTH: usize = 43;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct CertificateThumbprint(String);

#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("a certificate thumbprint is 43 base64url characters")]
pub struct InvalidThumbprint;

impl CertificateThumbprint {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for CertificateThumbprint {
    type Error = InvalidThumbprint;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        let well_formed = value.len() == THUMBPRINT_LENGTH
            && value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_');

        if well_formed {
            Ok(Self(value))
        } else {
            Err(InvalidThumbprint)
        }
    }
}

impl From<CertificateThumbprint> for String {
    fn from(thumbprint: CertificateThumbprint) -> Self {
        thumbprint.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NamedCurve {
    P256,
    P384,
    P521,
    Ed25519,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CertificatePublicKey {
    Rsa {
        modulus: Vec<u8>,
        exponent: Vec<u8>,
    },
    EllipticCurve {
        curve: NamedCurve,
        x: Vec<u8>,
        y: Vec<u8>,
    },
    OctetKeyPair {
        curve: NamedCurve,
        x: Vec<u8>,
    },
    Unsupported,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SubjectAlternativeNames {
    pub dns: Vec<String>,
    pub uri: Vec<String>,
    pub ip: Vec<IpAddr>,
    pub email: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CertificateIdentity {
    pub subject: DistinguishedName,
    pub alternative_names: SubjectAlternativeNames,
    pub public_key: CertificatePublicKey,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientCertificate {
    der: Vec<u8>,
    thumbprint: CertificateThumbprint,
    identity: CertificateIdentity,
}

impl ClientCertificate {
    pub fn new(
        der: Vec<u8>,
        thumbprint: CertificateThumbprint,
        identity: CertificateIdentity,
    ) -> Self {
        Self {
            der,
            thumbprint,
            identity,
        }
    }

    pub fn public_key(&self) -> &CertificatePublicKey {
        &self.identity.public_key
    }

    pub fn subject(&self) -> &DistinguishedName {
        &self.identity.subject
    }

    pub fn alternative_names(&self) -> &SubjectAlternativeNames {
        &self.identity.alternative_names
    }

    pub fn der(&self) -> &[u8] {
        &self.der
    }

    pub fn thumbprint(&self) -> &CertificateThumbprint {
        &self.thumbprint
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHA256_OF_EMPTY: &str = "47DEQpj8HBSa-_TImW-5JCeuQeRkm5NMpJWZG3hSuFU";

    #[test]
    fn a_base64url_sha256_is_a_thumbprint() {
        let thumbprint = CertificateThumbprint::try_from(SHA256_OF_EMPTY.to_string());

        assert_eq!(
            thumbprint.as_ref().map(CertificateThumbprint::as_str),
            Ok(SHA256_OF_EMPTY)
        );
    }

    #[test]
    fn anything_else_is_not_a_thumbprint() {
        for value in [
            "",
            "47DEQpj8HBSa-_TImW-5JCeuQeRkm5NMpJWZG3hSuF",
            "47DEQpj8HBSa-_TImW-5JCeuQeRkm5NMpJWZG3hSuFU=",
            "47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU",
        ] {
            assert_eq!(
                CertificateThumbprint::try_from(value.to_string()),
                Err(InvalidThumbprint),
                "{value:?}"
            );
        }
    }

    #[test]
    fn a_thumbprint_round_trips_through_json() {
        let json = format!("\"{SHA256_OF_EMPTY}\"");
        let thumbprint: CertificateThumbprint = serde_json::from_str(&json).expect("deserialize");

        assert_eq!(serde_json::to_string(&thumbprint).expect("serialize"), json);
        assert!(serde_json::from_str::<CertificateThumbprint>("\"short\"").is_err());
    }
}
