use chrono::Utc;
use criterion::{Criterion, black_box, criterion_group, criterion_main};
use ferriskey_security::jwt::algorithm::SigningAlgorithm;
use ferriskey_security::jwt::entities::{ClaimsTyp, JwtClaim, JwtKeyPair};
use ferriskey_security::jwt::signing_keys::RealmKeySet;
use ferriskey_security::jwt::token::{Expiry, JWT_TYP, UnsignedToken};
use jsonwebtoken::{Algorithm, DecodingKey, EncodingKey, Header, Validation, decode, encode};
use uuid::Uuid;

fn access_token_claims() -> JwtClaim {
    JwtClaim::new(
        Uuid::new_v4(),
        "alice".to_string(),
        "https://auth.example/realms/master".to_string(),
        vec!["master-realm".to_string(), "account".to_string()],
        ClaimsTyp::Bearer,
        "security-admin-console".to_string(),
        Some("alice@example.com".to_string()),
        Some("openid profile email".to_string()),
        300,
    )
}

fn token_signing(c: &mut Criterion) {
    let (private_pem, public_pem) =
        JwtKeyPair::generate(SigningAlgorithm::Rs256).expect("generate an RSA key pair");
    let encoding_key = EncodingKey::from_rsa_pem(private_pem.as_bytes()).expect("encoding key");
    let decoding_key = DecodingKey::from_rsa_pem(public_pem.as_bytes()).expect("decoding key");
    let header = Header::new(Algorithm::RS256);
    let claims = access_token_claims();
    let token = encode(&header, &claims, &encoding_key).expect("sign the access token");
    let certificate =
        JwtKeyPair::self_signed_certificate(&private_pem, "bench").expect("certificate");
    let key_pair = JwtKeyPair::from_pem(
        SigningAlgorithm::Rs256,
        &private_pem,
        &public_pem,
        Some(&certificate),
        Uuid::nil(),
        Uuid::nil(),
    )
    .expect("parse the key pair once");
    let mut validation = Validation::new(Algorithm::RS256);
    validation.set_audience(&["master-realm", "account"]);

    c.bench_function("rs256 sign an access token", |b| {
        b.iter(|| {
            encode(&header, black_box(&claims), &encoding_key).expect("sign the access token")
        })
    });

    c.bench_function("rs256 sign an access token with a kept key", |b| {
        b.iter(|| {
            key_pair
                .token(JWT_TYP, black_box(&claims))
                .and_then(UnsignedToken::sign)
                .expect("sign the access token")
        })
    });

    c.bench_function("parse the realm key pair", |b| {
        b.iter(|| {
            JwtKeyPair::from_pem(
                SigningAlgorithm::Rs256,
                black_box(&private_pem),
                black_box(&public_pem),
                Some(black_box(&certificate)),
                Uuid::nil(),
                Uuid::nil(),
            )
            .expect("parse the key pair")
        })
    });

    c.bench_function("rs256 verify an access token", |b| {
        b.iter(|| {
            decode::<JwtClaim>(black_box(&token), &decoding_key, &validation)
                .expect("verify the access token")
        })
    });
}

fn signing_algorithms(c: &mut Criterion) {
    let claims = access_token_claims();
    let keys = SigningAlgorithm::ALL.map(|algorithm| {
        let (private_pem, public_pem) =
            JwtKeyPair::generate(algorithm).expect("generate a key pair");
        JwtKeyPair::from_pem(
            algorithm,
            &private_pem,
            &public_pem,
            None,
            Uuid::nil(),
            Uuid::new_v4(),
        )
        .expect("load the key pair")
    });
    let key_set = RealmKeySet::new(SigningAlgorithm::Rs256, keys, Vec::new()).expect("key set");

    for algorithm in SigningAlgorithm::ALL {
        let key = key_set.active(algorithm).expect("active key");
        let sign = |claims: &JwtClaim| {
            key.token(JWT_TYP, claims)
                .and_then(UnsignedToken::sign)
                .expect("sign the access token")
        };
        let token = sign(&claims);

        c.bench_function(&format!("realm token/sign/{algorithm}"), |b| {
            b.iter(|| sign(black_box(&claims)))
        });
        c.bench_function(&format!("realm token/verify/{algorithm}"), |b| {
            b.iter(|| {
                key_set
                    .verify::<JwtClaim>(black_box(&token), Expiry::Enforced, Utc::now())
                    .expect("verify the access token")
            })
        });
    }
}

criterion_group!(benches, token_signing, signing_algorithms);
criterion_main!(benches);
