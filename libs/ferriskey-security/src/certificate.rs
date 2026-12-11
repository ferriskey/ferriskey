use aws_lc_rs::digest::{SHA256, digest};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use ferriskey_domain::certificate::{
    CertificatePublicKey, CertificateThumbprint, ClientCertificate, NamedCurve,
};
use thiserror::Error;
use x509_parser::prelude::{FromDer, X509Certificate};
use x509_parser::public_key::PublicKey;
use x509_parser::x509::SubjectPublicKeyInfo;

const ED25519_OID: &str = "1.3.101.112";
const P256_OID: &str = "1.2.840.10045.3.1.7";
const P384_OID: &str = "1.3.132.0.34";
const P521_OID: &str = "1.3.132.0.35";
const UNCOMPRESSED_POINT: u8 = 0x04;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum CertificateError {
    #[error("not a DER encoded X.509 certificate")]
    Malformed,
}

fn without_leading_zeros(bytes: &[u8]) -> Vec<u8> {
    let significant = bytes.iter().position(|byte| *byte != 0).unwrap_or(0);

    bytes[significant..].to_vec()
}

fn named_curve(key: &SubjectPublicKeyInfo<'_>) -> Option<NamedCurve> {
    let parameters = key.algorithm.parameters.as_ref()?;
    let curve = parameters.as_oid().ok()?.to_id_string();

    match curve.as_str() {
        P256_OID => Some(NamedCurve::P256),
        P384_OID => Some(NamedCurve::P384),
        P521_OID => Some(NamedCurve::P521),
        _ => None,
    }
}

fn elliptic_curve_key(curve: NamedCurve, point: &[u8]) -> CertificatePublicKey {
    match point.split_first() {
        Some((&UNCOMPRESSED_POINT, coordinates)) if coordinates.len() % 2 == 0 => {
            let (x, y) = coordinates.split_at(coordinates.len() / 2);
            CertificatePublicKey::EllipticCurve {
                curve,
                x: x.to_vec(),
                y: y.to_vec(),
            }
        }
        _ => CertificatePublicKey::Unsupported,
    }
}

fn public_key(key: &SubjectPublicKeyInfo<'_>) -> CertificatePublicKey {
    if key.algorithm.algorithm.to_id_string() == ED25519_OID {
        return CertificatePublicKey::OctetKeyPair {
            curve: NamedCurve::Ed25519,
            x: key.subject_public_key.data.to_vec(),
        };
    }

    match (key.parsed(), named_curve(key)) {
        (Ok(PublicKey::RSA(rsa)), _) => CertificatePublicKey::Rsa {
            modulus: without_leading_zeros(rsa.modulus),
            exponent: without_leading_zeros(rsa.exponent),
        },
        (Ok(PublicKey::EC(point)), Some(curve)) => elliptic_curve_key(curve, point.data()),
        _ => CertificatePublicKey::Unsupported,
    }
}

pub fn parse_client_certificate(der: &[u8]) -> Result<ClientCertificate, CertificateError> {
    let (trailing, certificate) =
        X509Certificate::from_der(der).map_err(|_| CertificateError::Malformed)?;
    if !trailing.is_empty() {
        return Err(CertificateError::Malformed);
    }

    let thumbprint = URL_SAFE_NO_PAD.encode(digest(&SHA256, der));
    let thumbprint =
        CertificateThumbprint::try_from(thumbprint).map_err(|_| CertificateError::Malformed)?;

    Ok(ClientCertificate::new(
        der.to_vec(),
        thumbprint,
        public_key(certificate.public_key()),
    ))
}

#[cfg(test)]
mod tests {
    use ferriskey_domain::certificate::NamedCurve;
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

    const RSA_LEAF_PEM: &str = include_str!("../tests/fixtures/rsa_leaf.pem");
    const RSA_LEAF_MODULUS_HEX: &str = include_str!("../tests/fixtures/rsa_leaf.modulus.hex");

    fn pem_der(pem: &str) -> Vec<u8> {
        pem::parse(pem).expect("pem").into_contents()
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|byte| format!("{byte:02X}")).collect()
    }

    fn certified(key: &KeyPair) -> ClientCertificate {
        let params = CertificateParams::new(Vec::new()).expect("certificate params");
        let der = params.self_signed(key).expect("self sign").der().to_vec();

        parse_client_certificate(&der).expect("parse")
    }

    #[test]
    fn an_rsa_certificate_gives_its_modulus_and_exponent() {
        let certificate = parse_client_certificate(&pem_der(RSA_LEAF_PEM)).expect("parse");

        match certificate.public_key() {
            CertificatePublicKey::Rsa { modulus, exponent } => {
                assert_eq!(hex(modulus), RSA_LEAF_MODULUS_HEX.trim());
                assert_eq!(exponent, &[0x01, 0x00, 0x01]);
            }
            other => panic!("expected an RSA key, got {other:?}"),
        }
    }

    #[test]
    fn an_elliptic_curve_certificate_gives_its_curve_and_point() {
        let cases = [
            (&rcgen::PKCS_ECDSA_P256_SHA256, NamedCurve::P256, 32),
            (&rcgen::PKCS_ECDSA_P384_SHA384, NamedCurve::P384, 48),
        ];

        for (algorithm, expected_curve, width) in cases {
            let key = KeyPair::generate_for(algorithm).expect("generate key");
            let point = key.public_key_raw().to_vec();

            match certified(&key).public_key() {
                CertificatePublicKey::EllipticCurve { curve, x, y } => {
                    assert_eq!(*curve, expected_curve);
                    assert_eq!(x.as_slice(), &point[1..=width]);
                    assert_eq!(y.as_slice(), &point[width + 1..]);
                }
                other => panic!("expected an EC key, got {other:?}"),
            }
        }
    }

    #[test]
    fn an_ed25519_certificate_gives_its_public_key() {
        let key = KeyPair::generate_for(&rcgen::PKCS_ED25519).expect("generate key");

        assert_eq!(
            certified(&key).public_key(),
            &CertificatePublicKey::OctetKeyPair {
                curve: NamedCurve::Ed25519,
                x: key.public_key_raw().to_vec(),
            }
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
