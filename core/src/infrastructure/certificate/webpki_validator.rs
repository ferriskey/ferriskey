use std::time::Duration;

use chrono::{DateTime, Utc};
use rustls_pki_types::{CertificateDer, UnixTime};
use webpki::{ALL_VERIFICATION_ALGS, EndEntityCert, Error, KeyUsage, anchor_from_trusted_cert};

use crate::domain::certificate::{
    CertificateTrustError, CertificateTrustValidator, ClientCertificate, TrustAnchor,
};

#[derive(Debug, Clone, Copy, Default)]
pub struct WebpkiTrustValidator;

fn refusal(error: Error) -> CertificateTrustError {
    match error {
        Error::UnknownIssuer | Error::InvalidSignatureForPublicKey => {
            CertificateTrustError::UnknownIssuer
        }
        Error::CertExpired { .. } | Error::CertNotValidYet { .. } => {
            CertificateTrustError::NotValidAtThisTime
        }
        Error::RequiredEkuNotFoundContext(_) => CertificateTrustError::NotForClientAuthentication,
        Error::CertRevoked => CertificateTrustError::Revoked,
        other => CertificateTrustError::Invalid(other.to_string()),
    }
}

impl CertificateTrustValidator for WebpkiTrustValidator {
    async fn validate(
        &self,
        certificate: &ClientCertificate,
        anchors: &[TrustAnchor],
        at: DateTime<Utc>,
    ) -> Result<(), CertificateTrustError> {
        let presented = CertificateDer::from(certificate.der());
        let end_entity = EndEntityCert::try_from(&presented).map_err(refusal)?;

        let trusted: Vec<CertificateDer<'_>> = anchors
            .iter()
            .map(|anchor| CertificateDer::from(anchor.certificate_der.as_slice()))
            .collect();
        let trust_anchors: Vec<_> = trusted
            .iter()
            .filter_map(|der| anchor_from_trusted_cert(der).ok())
            .collect();

        let seconds = u64::try_from(at.timestamp()).unwrap_or(0);
        let time = UnixTime::since_unix_epoch(Duration::from_secs(seconds));

        end_entity
            .verify_for_usage(
                ALL_VERIFICATION_ALGS,
                &trust_anchors,
                &[],
                time,
                KeyUsage::client_auth(),
                None,
                None,
            )
            .map(|_| ())
            .map_err(refusal)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use chrono::Duration as Days;
    use rcgen::{
        BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer,
        KeyPair, KeyUsagePurpose,
    };
    use uuid::Uuid;

    use super::*;
    use crate::domain::certificate::{parse_ca_certificate_pem, parse_client_certificate};
    use crate::domain::realm::entities::RealmId;

    pub(crate) struct Authority {
        pub(crate) anchor: TrustAnchor,
        issuer: Issuer<'static, KeyPair>,
    }

    fn named(common_name: &str) -> CertificateParams {
        let mut params = CertificateParams::new(Vec::new()).expect("certificate params");
        params.distinguished_name = rcgen::DistinguishedName::new();
        params.distinguished_name.push(DnType::CountryName, "FR");
        params
            .distinguished_name
            .push(DnType::CommonName, common_name);
        params
    }

    pub(crate) fn new_authority(common_name: &str) -> Authority {
        let key = KeyPair::generate().expect("generate key");
        let mut params = named(common_name);
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        let certificate = params.self_signed(&key).expect("self sign");
        let parsed = parse_ca_certificate_pem(&certificate.pem()).expect("parse authority");
        let now = Utc::now();

        Authority {
            anchor: TrustAnchor {
                id: Uuid::new_v4(),
                realm_id: RealmId::from(Uuid::new_v4()),
                name: common_name.to_string(),
                certificate_der: parsed.der,
                thumbprint: parsed.thumbprint,
                subject: parsed.subject,
                not_before: parsed.not_before,
                not_after: parsed.not_after,
                created_at: now,
                updated_at: now,
            },
            issuer: Issuer::new(params, key),
        }
    }

    impl Authority {
        pub(crate) fn issue(&self, params: &CertificateParams) -> ClientCertificate {
            let key = KeyPair::generate().expect("generate key");
            let certificate = params.signed_by(&key, &self.issuer).expect("issue");

            parse_client_certificate(certificate.der()).expect("parse leaf")
        }

        pub(crate) fn client(&self, common_name: &str) -> ClientCertificate {
            let mut params = named(common_name);
            params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
            self.issue(&params)
        }
    }

    async fn validate(
        certificate: &ClientCertificate,
        anchors: &[TrustAnchor],
    ) -> Result<(), CertificateTrustError> {
        WebpkiTrustValidator
            .validate(certificate, anchors, Utc::now())
            .await
    }

    #[tokio::test]
    async fn spec_2129_1_a_certificate_issued_by_an_anchor_is_trusted() {
        let authority = new_authority("Example CA");
        let other = new_authority("Other CA");
        let certificate = authority.client("billing");

        assert_eq!(
            validate(&certificate, std::slice::from_ref(&authority.anchor)).await,
            Ok(())
        );
        assert_eq!(
            validate(&certificate, &[other.anchor, authority.anchor.clone()]).await,
            Ok(())
        );
    }

    #[tokio::test]
    async fn a_certificate_without_extended_key_usage_is_trusted() {
        let authority = new_authority("Example CA");
        let certificate = authority.issue(&named("billing"));

        assert_eq!(validate(&certificate, &[authority.anchor]).await, Ok(()));
    }

    #[tokio::test]
    async fn spec_2129_3_a_certificate_of_an_unknown_issuer_is_refused() {
        let authority = new_authority("Example CA");
        let impostor = new_authority("Example CA");
        let certificate = impostor.client("billing");

        assert_eq!(
            validate(&certificate, &[authority.anchor]).await,
            Err(CertificateTrustError::UnknownIssuer)
        );
        assert_eq!(
            validate(&certificate, &[]).await,
            Err(CertificateTrustError::UnknownIssuer)
        );
    }

    #[tokio::test]
    async fn spec_2129_3_a_certificate_outside_its_validity_is_refused() {
        let authority = new_authority("Example CA");
        let certificate = authority.client("billing");
        let anchors = [authority.anchor];

        for at in [
            Utc::now() + Days::days(365 * 5000),
            Utc::now() - Days::days(365 * 60),
        ] {
            assert_eq!(
                WebpkiTrustValidator
                    .validate(&certificate, &anchors, at)
                    .await,
                Err(CertificateTrustError::NotValidAtThisTime),
                "{at}"
            );
        }
    }

    #[tokio::test]
    async fn a_server_only_certificate_is_refused() {
        let authority = new_authority("Example CA");
        let mut params = named("billing");
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        let certificate = authority.issue(&params);

        assert_eq!(
            validate(&certificate, &[authority.anchor]).await,
            Err(CertificateTrustError::NotForClientAuthentication)
        );
    }

    #[tokio::test]
    async fn a_certificate_authority_is_not_a_client_certificate() {
        let authority = new_authority("Example CA");
        let itself =
            parse_client_certificate(&authority.anchor.certificate_der).expect("parse authority");

        assert!(validate(&itself, &[authority.anchor]).await.is_err());
    }
}
