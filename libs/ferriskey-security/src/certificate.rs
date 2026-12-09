use aws_lc_rs::digest::{SHA256, digest};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use ferriskey_domain::certificate::{CertificateThumbprint, ClientCertificate};
use thiserror::Error;
use x509_parser::prelude::{FromDer, X509Certificate};

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum CertificateError {
    #[error("not a DER encoded X.509 certificate")]
    Malformed,
}

pub fn parse_client_certificate(der: &[u8]) -> Result<ClientCertificate, CertificateError> {
    let (trailing, _) = X509Certificate::from_der(der).map_err(|_| CertificateError::Malformed)?;
    if !trailing.is_empty() {
        return Err(CertificateError::Malformed);
    }

    let thumbprint = URL_SAFE_NO_PAD.encode(digest(&SHA256, der));
    let thumbprint =
        CertificateThumbprint::try_from(thumbprint).map_err(|_| CertificateError::Malformed)?;

    Ok(ClientCertificate::new(der.to_vec(), thumbprint))
}

#[cfg(test)]
mod tests {
    use rcgen::{CertificateParams, KeyPair};

    use super::*;

    fn self_signed_der(common_name: &str) -> Vec<u8> {
        let key = KeyPair::generate().expect("generate key");
        let mut params = CertificateParams::new(Vec::new()).expect("certificate params");
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, common_name);
        params.self_signed(&key).expect("self sign").der().to_vec()
    }

    #[test]
    fn a_certificate_keeps_its_bytes_and_gets_its_sha256_thumbprint() {
        let der = self_signed_der("billing");

        let certificate = parse_client_certificate(&der).expect("parse");

        assert_eq!(certificate.der(), der.as_slice());
        assert_eq!(
            certificate.thumbprint().as_str(),
            URL_SAFE_NO_PAD.encode(digest(&SHA256, &der))
        );
    }

    #[test]
    fn two_certificates_have_different_thumbprints() {
        let first = parse_client_certificate(&self_signed_der("billing")).expect("parse");
        let second = parse_client_certificate(&self_signed_der("billing")).expect("parse");

        assert_ne!(first.thumbprint(), second.thumbprint());
    }

    #[test]
    fn bytes_that_are_not_one_certificate_are_refused() {
        let der = self_signed_der("billing");
        let mut trailing = der.clone();
        trailing.extend_from_slice(b"extra");

        for bytes in [
            &b""[..],
            &b"not a certificate"[..],
            &der[..der.len() - 1],
            &trailing,
        ] {
            assert_eq!(
                parse_client_certificate(bytes),
                Err(CertificateError::Malformed)
            );
        }
    }
}
