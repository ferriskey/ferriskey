use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use jsonwebtoken::jwk::{AlgorithmParameters, EllipticCurve, Jwk, JwkSet};

use crate::domain::certificate::{CertificatePublicKey, ClientCertificate, NamedCurve};

pub(crate) fn key_set_holds(set: &JwkSet, certificate: &ClientCertificate) -> bool {
    set.keys.iter().any(|jwk| key_holds(jwk, certificate))
}

fn key_holds(jwk: &Jwk, certificate: &ClientCertificate) -> bool {
    match jwk.common.x509_chain.as_deref().and_then(<[String]>::first) {
        Some(registered) => STANDARD
            .decode(registered)
            .is_ok_and(|der| der == certificate.der()),
        None => same_public_key(&jwk.algorithm, certificate.public_key()),
    }
}

fn same_public_key(registered: &AlgorithmParameters, presented: &CertificatePublicKey) -> bool {
    match (registered, presented) {
        (AlgorithmParameters::RSA(rsa), CertificatePublicKey::Rsa { modulus, exponent }) => {
            same_integer(&rsa.n, modulus) && same_integer(&rsa.e, exponent)
        }
        (
            AlgorithmParameters::EllipticCurve(point),
            CertificatePublicKey::EllipticCurve { curve, x, y },
        ) => {
            named_curve(&point.curve) == Some(*curve)
                && same_integer(&point.x, x)
                && same_integer(&point.y, y)
        }
        (
            AlgorithmParameters::OctetKeyPair(pair),
            CertificatePublicKey::OctetKeyPair { curve, x },
        ) => named_curve(&pair.curve) == Some(*curve) && same_integer(&pair.x, x),
        _ => false,
    }
}

fn named_curve(curve: &EllipticCurve) -> Option<NamedCurve> {
    match curve {
        EllipticCurve::P256 => Some(NamedCurve::P256),
        EllipticCurve::P384 => Some(NamedCurve::P384),
        EllipticCurve::P521 => Some(NamedCurve::P521),
        EllipticCurve::Ed25519 => Some(NamedCurve::Ed25519),
        _ => None,
    }
}

fn same_integer(encoded: &str, bytes: &[u8]) -> bool {
    URL_SAFE_NO_PAD
        .decode(encoded)
        .is_ok_and(|decoded| significant(&decoded) == significant(bytes) && !bytes.is_empty())
}

fn significant(bytes: &[u8]) -> &[u8] {
    let start = bytes.iter().position(|byte| *byte != 0).unwrap_or(0);

    &bytes[start..]
}

#[cfg(test)]
pub(crate) mod tests {
    use ferriskey_security::jwt::algorithm::SigningAlgorithm;
    use ferriskey_security::jwt::entities::JwtKeyPair;
    use rcgen::{CertificateParams, KeyPair, PKCS_ECDSA_P256_SHA256, PKCS_ED25519};
    use serde_json::{Value, json};
    use uuid::Uuid;

    use super::*;
    use crate::domain::certificate::parse_client_certificate;

    pub(crate) struct Holder {
        pub(crate) certificate: ClientCertificate,
        pub(crate) jwk: Value,
    }

    fn certified(key: &KeyPair) -> ClientCertificate {
        let params = CertificateParams::new(Vec::new()).expect("certificate params");
        let der = params.self_signed(key).expect("self sign").der().to_vec();

        parse_client_certificate(&der).expect("parse")
    }

    pub(crate) fn elliptic_curve_holder() -> Holder {
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).expect("generate key");
        let point = key.public_key_raw();
        let jwk = json!({
            "kty": "EC",
            "crv": "P-256",
            "x": URL_SAFE_NO_PAD.encode(&point[1..33]),
            "y": URL_SAFE_NO_PAD.encode(&point[33..]),
        });

        Holder {
            certificate: certified(&key),
            jwk,
        }
    }

    fn ed25519_holder() -> Holder {
        let key = KeyPair::generate_for(&PKCS_ED25519).expect("generate key");
        let jwk = json!({
            "kty": "OKP",
            "crv": "Ed25519",
            "x": URL_SAFE_NO_PAD.encode(key.public_key_raw()),
        });

        Holder {
            certificate: certified(&key),
            jwk,
        }
    }

    fn rsa_holder() -> Holder {
        let (private, public) =
            JwtKeyPair::generate(SigningAlgorithm::Rs256).expect("generate a key");
        let pem = JwtKeyPair::self_signed_certificate(&private, "test").expect("certificate");
        let pair = JwtKeyPair::from_pem(
            SigningAlgorithm::Rs256,
            &private,
            &public,
            Some(&pem),
            Uuid::new_v4(),
            Uuid::new_v4(),
        )
        .expect("key pair");
        let jwk = serde_json::to_value(pair.to_jwk_key().expect("jwk")).expect("json");
        let der = x509_parser::pem::parse_x509_pem(pem.as_bytes())
            .expect("pem")
            .1
            .contents;

        Holder {
            certificate: parse_client_certificate(&der).expect("parse"),
            jwk: json!({ "kty": "RSA", "n": jwk["n"], "e": jwk["e"] }),
        }
    }

    pub(crate) fn with_certificate(mut jwk: Value, certificate: &ClientCertificate) -> Value {
        jwk["x5c"] = json!([STANDARD.encode(certificate.der())]);
        jwk
    }

    pub(crate) fn key_set(keys: &[&Value]) -> JwkSet {
        serde_json::from_value(json!({ "keys": keys })).expect("jwk set")
    }

    #[test]
    fn a_key_without_x5c_holds_the_certificate_of_the_same_public_key() {
        for holder in [elliptic_curve_holder(), ed25519_holder(), rsa_holder()] {
            assert!(
                key_set_holds(&key_set(&[&holder.jwk]), &holder.certificate),
                "{}",
                holder.jwk
            );
        }
    }

    #[test]
    fn a_key_holds_the_certificate_listed_first_in_its_x5c() {
        let holder = elliptic_curve_holder();
        let jwk = with_certificate(holder.jwk.clone(), &holder.certificate);

        assert!(key_set_holds(&key_set(&[&jwk]), &holder.certificate));
    }

    #[test]
    fn a_key_with_x5c_does_not_hold_another_certificate_of_the_same_key() {
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).expect("generate key");
        let registered = certified(&key);
        let reissued = certified(&key);
        let point = key.public_key_raw();
        let jwk = with_certificate(
            json!({
                "kty": "EC",
                "crv": "P-256",
                "x": URL_SAFE_NO_PAD.encode(&point[1..33]),
                "y": URL_SAFE_NO_PAD.encode(&point[33..]),
            }),
            &registered,
        );

        assert_ne!(registered.thumbprint(), reissued.thumbprint());
        assert!(!key_set_holds(&key_set(&[&jwk]), &reissued));
    }

    #[test]
    fn spec_2128_2_a_certificate_of_another_key_is_not_held() {
        for (registered, presented) in [
            (elliptic_curve_holder(), elliptic_curve_holder()),
            (ed25519_holder(), ed25519_holder()),
            (rsa_holder(), elliptic_curve_holder()),
            (elliptic_curve_holder(), ed25519_holder()),
        ] {
            assert!(
                !key_set_holds(&key_set(&[&registered.jwk]), &presented.certificate),
                "{}",
                registered.jwk
            );
        }
    }

    #[test]
    fn any_key_of_the_set_can_hold_the_certificate() {
        let first = elliptic_curve_holder();
        let second = elliptic_curve_holder();

        assert!(key_set_holds(
            &key_set(&[&first.jwk, &second.jwk]),
            &second.certificate
        ));
        assert!(!key_set_holds(&key_set(&[]), &second.certificate));
    }
}
