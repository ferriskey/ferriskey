use std::sync::Arc;

use aws_lc_rs::{
    rand::SystemRandom,
    rsa::KeyPair,
    signature::{
        EcdsaKeyPair, Ed25519KeyPair, RSA_PKCS1_SHA256, RSA_PSS_SHA256, RsaSignatureEncoding,
    },
};
use base64::{Engine, prelude::BASE64_URL_SAFE_NO_PAD};
use chrono::{DateTime, Utc};
use jsonwebtoken::{Algorithm, Header, Validation};
use serde::{Serialize, de::DeserializeOwned};

use crate::{
    SecurityError,
    jwt::{algorithm::SigningAlgorithm, entities::JwtKeyPair, signing_keys::RealmKeySet},
};

pub const JWT_TYP: &str = "JWT";

impl From<SigningAlgorithm> for Algorithm {
    fn from(algorithm: SigningAlgorithm) -> Self {
        match algorithm {
            SigningAlgorithm::Rs256 => Self::RS256,
            SigningAlgorithm::Ps256 => Self::PS256,
            SigningAlgorithm::Es256 => Self::ES256,
            SigningAlgorithm::EdDsa => Self::EdDSA,
        }
    }
}

pub(super) enum Signer {
    Rs256(KeyPair),
    Ps256(KeyPair),
    Es256(EcdsaKeyPair),
    EdDsa(Ed25519KeyPair),
}

impl Signer {
    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, SecurityError> {
        match self {
            Self::Rs256(key) => sign_rsa(key, &RSA_PKCS1_SHA256, message),
            Self::Ps256(key) => sign_rsa(key, &RSA_PSS_SHA256, message),
            Self::Es256(key) => key
                .sign(&SystemRandom::new(), message)
                .map(|signature| signature.as_ref().to_vec())
                .map_err(generation_error),
            Self::EdDsa(key) => Ok(key.sign(message).as_ref().to_vec()),
        }
    }
}

fn sign_rsa(
    key: &KeyPair,
    encoding: &'static RsaSignatureEncoding,
    message: &[u8],
) -> Result<Vec<u8>, SecurityError> {
    let mut signature = vec![0; key.public_modulus_len()];
    key.sign(encoding, &SystemRandom::new(), message, &mut signature)
        .map_err(generation_error)?;

    Ok(signature)
}

/// A token whose header names the key that will sign it. It owns what it needs,
/// so the signature can be computed on another thread.
#[must_use]
pub struct UnsignedToken {
    signing_input: String,
    signer: Arc<Signer>,
}

impl UnsignedToken {
    pub(super) fn new<T: Serialize>(
        key: &JwtKeyPair,
        signer: Arc<Signer>,
        typ: &str,
        claims: &T,
    ) -> Result<Self, SecurityError> {
        let mut header = Header::new(key.algorithm.into());
        header.typ = Some(typ.to_string());
        header.kid = Some(key.id.to_string());
        let header = serde_json::to_vec(&header).map_err(generation_error)?;
        let claims = serde_json::to_vec(claims).map_err(generation_error)?;

        Ok(Self {
            signing_input: format!(
                "{}.{}",
                BASE64_URL_SAFE_NO_PAD.encode(header),
                BASE64_URL_SAFE_NO_PAD.encode(claims)
            ),
            signer,
        })
    }

    pub fn sign(self) -> Result<String, SecurityError> {
        let signature = self.signer.sign(self.signing_input.as_bytes())?;
        let mut token = self.signing_input;
        token.push('.');
        BASE64_URL_SAFE_NO_PAD.encode_string(signature, &mut token);

        Ok(token)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Expiry {
    Enforced,
    Ignored,
}

impl RealmKeySet {
    /// The claims of a token this realm signed. The key named by `kid` decides
    /// the algorithm: a header that announces another one is refused.
    pub fn verify<T: DeserializeOwned>(
        &self,
        token: &str,
        expiry: Expiry,
        now: DateTime<Utc>,
    ) -> Result<T, SecurityError> {
        let kid = jsonwebtoken::decode_header(token)
            .map_err(validation_error)?
            .kid;
        let key = self
            .verification_key(kid.as_deref(), now)
            .ok_or_else(|| SecurityError::ValidationError("unknown signing key".to_string()))?;

        let mut validation = Validation::new(key.algorithm.into());
        validation.validate_aud = false;
        validation.validate_exp = expiry == Expiry::Enforced;

        jsonwebtoken::decode::<T>(token, key.decoding_key(), &validation)
            .map(|token| token.claims)
            .map_err(validation_error)
    }
}

fn generation_error(error: impl ToString) -> SecurityError {
    SecurityError::GenerationError(error.to_string())
}

fn validation_error(error: jsonwebtoken::errors::Error) -> SecurityError {
    SecurityError::ValidationError(format!("{:?}: {}", error.kind(), error))
}

#[cfg(test)]
mod tests {
    use jsonwebtoken::EncodingKey;
    use serde_json::{Value, json};
    use uuid::Uuid;

    use super::*;

    const FAR_FUTURE: i64 = 4_102_444_800;

    fn key(algorithm: SigningAlgorithm) -> JwtKeyPair {
        let (private, public) = JwtKeyPair::generate(algorithm).expect("generate");
        load(algorithm, &private, &public, Uuid::new_v4())
    }

    fn load(algorithm: SigningAlgorithm, private: &str, public: &str, id: Uuid) -> JwtKeyPair {
        JwtKeyPair::from_pem(algorithm, private, public, None, Uuid::nil(), id).expect("load")
    }

    fn one_key_per_algorithm() -> RealmKeySet {
        RealmKeySet::new(
            SigningAlgorithm::Rs256,
            SigningAlgorithm::ALL.map(key),
            Vec::new(),
        )
        .expect("key set")
    }

    fn library_token(key: &JwtKeyPair, announced: Algorithm, kid: Option<Uuid>) -> String {
        let private = key.private_key.as_bytes();
        let encoding_key = match key.algorithm {
            SigningAlgorithm::Rs256 | SigningAlgorithm::Ps256 => EncodingKey::from_rsa_pem(private),
            SigningAlgorithm::Es256 => EncodingKey::from_ec_pem(private),
            SigningAlgorithm::EdDsa => EncodingKey::from_ed_pem(private),
        }
        .expect("encoding key");
        let mut header = Header::new(announced);
        header.kid = kid.map(|kid| kid.to_string());

        jsonwebtoken::encode(&header, &claims(), &encoding_key).expect("sign with the library")
    }

    fn claims() -> Value {
        json!({ "sub": "alice", "exp": FAR_FUTURE })
    }

    fn verified(set: &RealmKeySet, token: &str) -> Result<Value, SecurityError> {
        set.verify(token, Expiry::Enforced, Utc::now())
    }

    #[test]
    fn spec_2099_1_the_header_comes_from_the_key_and_the_token_verifies() {
        let set = one_key_per_algorithm();

        for algorithm in SigningAlgorithm::ALL {
            let key = set.active(algorithm).expect("active key");
            let token = key
                .token("logout+jwt", &claims())
                .and_then(UnsignedToken::sign)
                .unwrap_or_else(|error| panic!("{algorithm} does not sign: {error}"));
            let header = jsonwebtoken::decode_header(&token).expect("header");

            assert_eq!(header.alg, Algorithm::from(algorithm));
            assert_eq!(header.kid, Some(key.id.to_string()));
            assert_eq!(header.typ.as_deref(), Some("logout+jwt"));
            assert_eq!(
                verified(&set, &token).unwrap_or_else(|error| panic!("{algorithm}: {error}")),
                claims()
            );
        }
    }

    #[test]
    fn spec_2099_2_deterministic_signatures_equal_those_of_the_library() {
        for algorithm in [SigningAlgorithm::Rs256, SigningAlgorithm::EdDsa] {
            let key = key(algorithm);
            let token = key
                .token(JWT_TYP, &claims())
                .and_then(UnsignedToken::sign)
                .expect("sign");

            assert_eq!(
                token,
                library_token(&key, algorithm.into(), Some(key.id)),
                "{algorithm}"
            );
        }
    }

    #[test]
    fn spec_2099_3_a_valid_signature_under_another_algorithm_is_refused() {
        for (owned, announced) in [
            (SigningAlgorithm::Rs256, Algorithm::PS256),
            (SigningAlgorithm::Ps256, Algorithm::RS256),
        ] {
            let (private, public) = JwtKeyPair::generate(owned).expect("generate");
            let signing = load(owned, &private, &public, Uuid::new_v4());
            let active = if owned == SigningAlgorithm::Rs256 {
                vec![signing.clone()]
            } else {
                vec![signing.clone(), key(SigningAlgorithm::Rs256)]
            };
            let set =
                RealmKeySet::new(SigningAlgorithm::Rs256, active, Vec::new()).expect("key set");

            let accepted = library_token(&signing, owned.into(), Some(signing.id));
            let refused = library_token(&signing, announced, Some(signing.id));

            assert!(verified(&set, &accepted).is_ok(), "{owned}");
            let error = verified(&set, &refused).expect_err("another algorithm");
            assert!(error.to_string().contains("InvalidAlgorithm"), "{error}");
        }
    }

    #[test]
    fn spec_2099_3_a_kid_of_a_key_of_another_type_is_refused() {
        let set = one_key_per_algorithm();

        for signing in SigningAlgorithm::ALL {
            for named in SigningAlgorithm::ALL.into_iter().filter(|a| *a != signing) {
                let signing_key = set.active(signing).expect("active key");
                let named_key = set.active(named).expect("active key");
                let token = library_token(signing_key, signing.into(), Some(named_key.id));

                let error = verified(&set, &token).expect_err("kid of another key");
                assert!(
                    error.to_string().contains("InvalidAlgorithm"),
                    "{signing} under the kid of {named}: {error}"
                );
            }
        }
    }

    #[test]
    fn spec_2099_4_a_public_key_used_as_an_hmac_secret_is_refused() {
        let set = one_key_per_algorithm();

        for algorithm in SigningAlgorithm::ALL {
            let key = set.active(algorithm).expect("active key");
            let mut header = Header::new(Algorithm::HS256);
            header.kid = Some(key.id.to_string());
            let forged = jsonwebtoken::encode(
                &header,
                &claims(),
                &EncodingKey::from_secret(key.public_key.as_bytes()),
            )
            .expect("sign with the public key as a secret");

            assert!(verified(&set, &forged).is_err(), "{algorithm}");
        }
    }

    #[test]
    fn spec_2099_4_an_unsigned_token_is_refused() {
        let set = one_key_per_algorithm();
        let header = json!({ "alg": "none", "kid": set.active_rs256().id });
        let token = format!(
            "{}.{}.",
            BASE64_URL_SAFE_NO_PAD.encode(header.to_string()),
            BASE64_URL_SAFE_NO_PAD.encode(claims().to_string())
        );

        assert!(verified(&set, &token).is_err());
    }

    #[test]
    fn spec_2099_5_a_token_without_a_kid_is_verified_as_rs256_only() {
        let set = one_key_per_algorithm();

        for algorithm in SigningAlgorithm::ALL {
            let key = set.active(algorithm).expect("active key");
            let token = library_token(key, algorithm.into(), None);

            assert_eq!(
                verified(&set, &token).is_ok(),
                algorithm == SigningAlgorithm::Rs256,
                "{algorithm}"
            );
        }
    }

    #[test]
    fn an_expired_token_verifies_only_when_the_expiry_is_ignored() {
        let set = one_key_per_algorithm();
        let expired = json!({ "sub": "alice", "exp": 1 });
        let token = set
            .active_rs256()
            .token(JWT_TYP, &expired)
            .and_then(UnsignedToken::sign)
            .expect("sign");

        let enforced = set.verify::<Value>(&token, Expiry::Enforced, Utc::now());
        let ignored = set.verify::<Value>(&token, Expiry::Ignored, Utc::now());

        assert!(
            matches!(&enforced, Err(SecurityError::ValidationError(message)) if message.starts_with("ExpiredSignature")),
            "{enforced:?}"
        );
        assert_eq!(ignored.expect("expiry ignored"), expired);
    }
}
