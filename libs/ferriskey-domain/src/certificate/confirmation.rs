use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::{CertificateThumbprint, ClientCertificate};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Confirmation {
    #[serde(rename = "x5t#S256", default, skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Option<String>)]
    pub certificate_thumbprint: Option<CertificateThumbprint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jkt: Option<String>,
}

impl Confirmation {
    pub fn of_certificate(certificate: &ClientCertificate) -> Self {
        Self {
            certificate_thumbprint: Some(certificate.thumbprint().clone()),
            jkt: None,
        }
    }

    pub fn is_satisfied_by(&self, certificate: Option<&ClientCertificate>) -> bool {
        if self.jkt.is_some() {
            return false;
        }

        match &self.certificate_thumbprint {
            Some(bound) => certificate.is_some_and(|presented| presented.thumbprint() == bound),
            None => true,
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::certificate::{
        CertificateIdentity, CertificatePublicKey, DistinguishedName, SubjectAlternativeNames,
    };

    const FIRST: &str = "47DEQpj8HBSa-_TImW-5JCeuQeRkm5NMpJWZG3hSuFU";
    const SECOND: &str = "LCa0a2j_xo_5m0U8HTBBNBNCLXBkg7-g-YpeiGJm564";

    fn certificate(thumbprint: &str) -> ClientCertificate {
        ClientCertificate::new(
            vec![0x30],
            CertificateThumbprint::try_from(thumbprint.to_string()).expect("thumbprint"),
            CertificateIdentity {
                subject: DistinguishedName::default(),
                alternative_names: SubjectAlternativeNames::default(),
                public_key: CertificatePublicKey::Unsupported,
            },
        )
    }

    #[test]
    fn spec_2132_1_a_confirmation_names_the_certificate_as_x5t_s256() {
        let confirmation = Confirmation::of_certificate(&certificate(FIRST));

        assert_eq!(
            serde_json::to_value(&confirmation).expect("write"),
            json!({ "x5t#S256": FIRST })
        );
        assert_eq!(
            serde_json::from_value::<Confirmation>(json!({ "x5t#S256": FIRST })).expect("read"),
            confirmation
        );
    }

    #[test]
    fn spec_2132_4_only_the_bound_certificate_satisfies_a_confirmation() {
        let confirmation = Confirmation::of_certificate(&certificate(FIRST));

        assert!(confirmation.is_satisfied_by(Some(&certificate(FIRST))));
        assert!(!confirmation.is_satisfied_by(Some(&certificate(SECOND))));
        assert!(!confirmation.is_satisfied_by(None));
    }

    #[test]
    fn a_confirmation_this_server_cannot_check_is_never_satisfied() {
        let by_key: Confirmation =
            serde_json::from_value(json!({ "jkt": "0ZcOCORZNYy-DWpqq30jZyJGHTN0d2HglBV3uiguA4I" }))
                .expect("read");
        let both: Confirmation = serde_json::from_value(json!({
            "x5t#S256": FIRST,
            "jkt": "0ZcOCORZNYy-DWpqq30jZyJGHTN0d2HglBV3uiguA4I",
        }))
        .expect("read");

        assert!(!by_key.is_satisfied_by(Some(&certificate(FIRST))));
        assert!(!both.is_satisfied_by(Some(&certificate(FIRST))));
    }

    #[test]
    fn an_empty_confirmation_binds_nothing() {
        assert!(Confirmation::default().is_satisfied_by(None));
        assert_eq!(
            serde_json::to_value(Confirmation::default()).expect("write"),
            json!({})
        );
    }
}
