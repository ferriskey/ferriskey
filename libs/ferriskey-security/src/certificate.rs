use aws_lc_rs::digest::{SHA256, digest};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use std::net::IpAddr;

use chrono::{DateTime, Utc};
use ferriskey_domain::certificate::{
    AttributeTypeAndValue, CertificateIdentity, CertificatePublicKey, CertificateThumbprint,
    ClientCertificate, DistinguishedName, NamedCurve, SubjectAlternativeNames,
};
use thiserror::Error;
use x509_parser::asn1_rs::{Any, Tag, ToDer};
use x509_parser::extensions::GeneralName;
use x509_parser::prelude::{FromDer, X509Certificate};
use x509_parser::public_key::PublicKey;
use x509_parser::x509::SubjectPublicKeyInfo;

const ED25519_OID: &str = "1.3.101.112";
const P256_OID: &str = "1.2.840.10045.3.1.7";
const P384_OID: &str = "1.3.132.0.34";
const P521_OID: &str = "1.3.132.0.35";
const RSASSA_PSS_OID: &str = "1.2.840.113549.1.1.10";
const UNCOMPRESSED_POINT: u8 = 0x04;
const PEM_TAG: &str = "CERTIFICATE";
const MIN_RSA_BITS: usize = 2048;
const MAX_RSA_BITS: usize = 8192;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum CertificateError {
    #[error("not a DER encoded X.509 certificate")]
    Malformed,
    #[error("the certificate is not a certificate authority")]
    NotACertificateAuthority,
    #[error("the key usage of the certificate does not allow it to sign certificates")]
    CannotSignCertificates,
    #[error("the RSA key of the certificate must have {MIN_RSA_BITS} to {MAX_RSA_BITS} bits")]
    RsaKeySize,
    #[error("a certificate whose key is an RSASSA-PSS one cannot be used to verify others")]
    RsaPssKey,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaCertificate {
    pub der: Vec<u8>,
    pub thumbprint: CertificateThumbprint,
    pub subject: String,
    pub not_before: DateTime<Utc>,
    pub not_after: DateTime<Utc>,
}

pub fn parse_ca_certificate_pem(pem: &str) -> Result<CaCertificate, CertificateError> {
    let blocks = pem::parse_many(pem).map_err(|_| CertificateError::Malformed)?;
    let [block] = blocks.as_slice() else {
        return Err(CertificateError::Malformed);
    };
    if block.tag() != PEM_TAG {
        return Err(CertificateError::Malformed);
    }

    parse_ca_certificate_der(block.contents())
}

pub fn parse_ca_certificate_der(der: &[u8]) -> Result<CaCertificate, CertificateError> {
    let (trailing, certificate) =
        X509Certificate::from_der(der).map_err(|_| CertificateError::Malformed)?;
    if !trailing.is_empty() {
        return Err(CertificateError::Malformed);
    }
    if !certificate.is_ca() {
        return Err(CertificateError::NotACertificateAuthority);
    }
    if !may_sign_certificates(&certificate)? {
        return Err(CertificateError::CannotSignCertificates);
    }
    if certificate.public_key().algorithm.algorithm.to_id_string() == RSASSA_PSS_OID {
        return Err(CertificateError::RsaPssKey);
    }
    if let CertificatePublicKey::Rsa { modulus, .. } = public_key(certificate.public_key())
        && !(MIN_RSA_BITS..=MAX_RSA_BITS).contains(&bits(&modulus))
    {
        return Err(CertificateError::RsaKeySize);
    }

    let validity = certificate.validity();
    let instant =
        |seconds: i64| DateTime::from_timestamp(seconds, 0).ok_or(CertificateError::Malformed);

    Ok(CaCertificate {
        der: der.to_vec(),
        thumbprint: thumbprint(der)?,
        subject: subject(&certificate).to_rfc4514(),
        not_before: instant(validity.not_before.timestamp())?,
        not_after: instant(validity.not_after.timestamp())?,
    })
}

/// Authorities older than RFC 5280 have no key usage: nothing is forbidden to them.
fn may_sign_certificates(certificate: &X509Certificate<'_>) -> Result<bool, CertificateError> {
    let usage = certificate
        .key_usage()
        .map_err(|_| CertificateError::Malformed)?;

    Ok(usage.is_none_or(|usage| usage.value.key_cert_sign()))
}

fn bits(magnitude: &[u8]) -> usize {
    magnitude.first().map_or(0, |first| {
        magnitude.len() * 8 - usize::try_from(first.leading_zeros()).unwrap_or(0)
    })
}

pub fn certificate_pem(der: &[u8]) -> String {
    pem::encode_config(
        &pem::Pem::new(PEM_TAG, der),
        pem::EncodeConfig::new().set_line_ending(pem::LineEnding::LF),
    )
}

fn thumbprint(der: &[u8]) -> Result<CertificateThumbprint, CertificateError> {
    CertificateThumbprint::try_from(URL_SAFE_NO_PAD.encode(digest(&SHA256, der)))
        .map_err(|_| CertificateError::Malformed)
}

fn utf16(bytes: &[u8]) -> Option<String> {
    let (units, rest) = bytes.as_chunks::<2>();
    if !rest.is_empty() {
        return None;
    }
    let units: Vec<u16> = units.iter().copied().map(u16::from_be_bytes).collect();

    String::from_utf16(&units).ok()
}

fn utf32(bytes: &[u8]) -> Option<String> {
    let (points, rest) = bytes.as_chunks::<4>();
    if !rest.is_empty() {
        return None;
    }

    points
        .iter()
        .copied()
        .map(|point| char::from_u32(u32::from_be_bytes(point)))
        .collect()
}

fn latin1(bytes: &[u8]) -> String {
    bytes.iter().copied().map(char::from).collect()
}

fn text(value: &Any<'_>) -> Option<String> {
    let bytes = value.as_bytes();

    match value.tag() {
        Tag::Utf8String | Tag::PrintableString | Tag::Ia5String | Tag::NumericString => {
            std::str::from_utf8(bytes).ok().map(str::to_string)
        }
        Tag::BmpString => utf16(bytes),
        Tag::UniversalString => utf32(bytes),
        Tag::TeletexString => Some(latin1(bytes)),
        _ => None,
    }
}

fn attribute(attribute: &x509_parser::x509::AttributeTypeAndValue<'_>) -> AttributeTypeAndValue {
    let oid = attribute.attr_type().to_id_string();
    let value = attribute.attr_value();

    match text(value) {
        Some(text) => AttributeTypeAndValue::new(oid, text),
        None => AttributeTypeAndValue::encoded(oid, value.to_der_vec().unwrap_or_default()),
    }
}

fn subject(certificate: &X509Certificate<'_>) -> DistinguishedName {
    let relative_names = certificate
        .subject()
        .iter()
        .map(|relative_name| relative_name.iter().map(attribute).collect())
        .collect();

    DistinguishedName::from_encoding_order(relative_names)
}

fn alternative_names(certificate: &X509Certificate<'_>) -> SubjectAlternativeNames {
    let mut names = SubjectAlternativeNames::default();
    let Ok(Some(extension)) = certificate.subject_alternative_name() else {
        return names;
    };

    for name in &extension.value.general_names {
        match name {
            GeneralName::DNSName(dns) => names.dns.push((*dns).to_string()),
            GeneralName::URI(uri) => names.uri.push((*uri).to_string()),
            GeneralName::RFC822Name(email) => names.email.push((*email).to_string()),
            GeneralName::IPAddress(bytes) => names.ip.extend(ip_address(bytes)),
            _ => {}
        }
    }

    names
}

fn ip_address(bytes: &[u8]) -> Option<IpAddr> {
    <[u8; 4]>::try_from(bytes)
        .map(IpAddr::from)
        .or_else(|_| <[u8; 16]>::try_from(bytes).map(IpAddr::from))
        .ok()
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

    Ok(ClientCertificate::new(
        der.to_vec(),
        thumbprint(der)?,
        CertificateIdentity {
            subject: subject(&certificate),
            alternative_names: alternative_names(&certificate),
            public_key: public_key(certificate.public_key()),
        },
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

    fn named(params: &mut CertificateParams) {
        params.distinguished_name = rcgen::DistinguishedName::new();
        params
            .distinguished_name
            .push(rcgen::DnType::CountryName, "FR");
        params
            .distinguished_name
            .push(rcgen::DnType::OrganizationName, "Example");
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, "billing");
    }

    #[test]
    fn spec_2129_1_a_certificate_gives_its_subject_and_alternative_names() {
        let key = KeyPair::generate().expect("generate key");
        let mut params = CertificateParams::new(Vec::new()).expect("certificate params");
        named(&mut params);
        params.subject_alt_names = vec![
            rcgen::SanType::DnsName("billing.example.com".try_into().expect("dns")),
            rcgen::SanType::URI("spiffe://example.com/billing".try_into().expect("uri")),
            rcgen::SanType::IpAddress("10.1.2.3".parse().expect("ip")),
            rcgen::SanType::IpAddress("fd00::7".parse().expect("ip")),
            rcgen::SanType::Rfc822Name("billing@example.com".try_into().expect("email")),
        ];
        let der = params.self_signed(&key).expect("self sign").der().to_vec();

        let certificate = parse_client_certificate(&der).expect("parse");
        let names = certificate.alternative_names();

        assert_eq!(
            certificate.subject().to_rfc4514(),
            "CN=billing,O=Example,C=FR"
        );
        assert_eq!(names.dns, ["billing.example.com"]);
        assert_eq!(names.uri, ["spiffe://example.com/billing"]);
        assert_eq!(names.email, ["billing@example.com"]);
        assert_eq!(
            names.ip,
            [
                "10.1.2.3".parse::<std::net::IpAddr>().expect("ip"),
                "fd00::7".parse::<std::net::IpAddr>().expect("ip")
            ]
        );
    }

    fn subject_named(common_name: rcgen::DnValue) -> DistinguishedName {
        let key = KeyPair::generate().expect("generate key");
        let mut params = CertificateParams::new(Vec::new()).expect("certificate params");
        params.distinguished_name = rcgen::DistinguishedName::new();
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, common_name);
        let der = params.self_signed(&key).expect("self sign").der().to_vec();

        parse_client_certificate(&der)
            .expect("parse")
            .subject()
            .clone()
    }

    #[test]
    fn a_name_is_read_whatever_string_type_encodes_it() {
        let registered = DistinguishedName::parse_rfc4514("CN=billing").expect("name");
        let literal_hash = DistinguishedName::parse_rfc4514("CN=\\#").expect("name");

        for common_name in [
            rcgen::DnValue::Utf8String("billing".to_string()),
            rcgen::DnValue::PrintableString("billing".try_into().expect("printable")),
            rcgen::DnValue::Ia5String("billing".try_into().expect("ia5")),
            rcgen::DnValue::BmpString("billing".try_into().expect("bmp")),
            rcgen::DnValue::UniversalString("billing".try_into().expect("universal")),
            rcgen::DnValue::TeletexString("billing".try_into().expect("teletex")),
        ] {
            let subject = subject_named(common_name.clone());

            assert_eq!(subject.to_rfc4514(), "CN=billing", "{common_name:?}");
            assert!(registered.matches(&subject), "{common_name:?}");
            assert!(!literal_hash.matches(&subject), "{common_name:?}");
        }
    }

    #[test]
    fn a_name_keeps_the_characters_outside_ascii() {
        for common_name in [
            rcgen::DnValue::Utf8String("facturation été".to_string()),
            rcgen::DnValue::BmpString("facturation été".try_into().expect("bmp")),
            rcgen::DnValue::UniversalString("facturation été".try_into().expect("universal")),
        ] {
            assert_eq!(
                subject_named(common_name.clone()).to_rfc4514(),
                "CN=facturation été",
                "{common_name:?}"
            );
        }
    }

    fn authority_pem(is_ca: rcgen::IsCa) -> String {
        let key = KeyPair::generate().expect("generate key");
        let mut params = CertificateParams::new(Vec::new()).expect("certificate params");
        named(&mut params);
        params.is_ca = is_ca;

        params.self_signed(&key).expect("self sign").pem()
    }

    #[test]
    fn spec_2129_5_a_certificate_authority_is_read_from_pem() {
        let pem = authority_pem(rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained));

        let authority = parse_ca_certificate_pem(&pem).expect("parse");

        assert_eq!(authority.subject, "CN=billing,O=Example,C=FR");
        assert!(authority.not_before < authority.not_after);
        assert_eq!(
            authority.thumbprint,
            *parse_client_certificate(&authority.der)
                .expect("parse")
                .thumbprint()
        );
        assert_eq!(
            parse_ca_certificate_pem(&certificate_pem(&authority.der)),
            Ok(authority)
        );
    }

    #[test]
    fn spec_2129_5_what_is_not_one_certificate_authority_is_refused() {
        let authority = authority_pem(rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained));
        let leaf = authority_pem(rcgen::IsCa::NoCa);

        assert_eq!(
            parse_ca_certificate_pem(&leaf),
            Err(CertificateError::NotACertificateAuthority)
        );
        for text in [
            String::new(),
            "not pem".to_string(),
            format!("{authority}{authority}"),
            authority.replace("CERTIFICATE", "PRIVATE KEY"),
        ] {
            assert_eq!(
                parse_ca_certificate_pem(&text),
                Err(CertificateError::Malformed),
                "{text}"
            );
        }
    }

    fn authority_used_for(key_usages: Vec<rcgen::KeyUsagePurpose>) -> String {
        let key = KeyPair::generate().expect("generate key");
        let mut params = CertificateParams::new(Vec::new()).expect("certificate params");
        params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        params.key_usages = key_usages;

        params.self_signed(&key).expect("self sign").pem()
    }

    #[test]
    fn issue_2196_an_authority_whose_key_usage_excludes_certificates_is_refused() {
        use rcgen::KeyUsagePurpose::{CrlSign, KeyCertSign};

        assert_eq!(
            parse_ca_certificate_pem(&authority_used_for(vec![CrlSign])),
            Err(CertificateError::CannotSignCertificates)
        );
        for allowed in [vec![], vec![KeyCertSign], vec![KeyCertSign, CrlSign]] {
            assert!(
                parse_ca_certificate_pem(&authority_used_for(allowed.clone())).is_ok(),
                "{allowed:?}"
            );
        }
    }

    #[test]
    fn issue_2196_an_authority_with_a_short_rsa_key_is_refused() {
        assert_eq!(
            parse_ca_certificate_pem(include_str!("../tests/fixtures/rsa_1024_ca.pem")),
            Err(CertificateError::RsaKeySize)
        );
        assert!(
            parse_ca_certificate_pem(include_str!("../tests/fixtures/rsa_2048_ca.pem")).is_ok()
        );
    }

    #[test]
    fn issue_2196_an_authority_no_signature_can_be_verified_with_is_refused() {
        assert_eq!(
            parse_ca_certificate_pem(include_str!("../tests/fixtures/rsa_pss_ca.pem")),
            Err(CertificateError::RsaPssKey)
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
