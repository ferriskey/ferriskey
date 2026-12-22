use std::sync::Arc;

use ferriskey_security::jwt::algorithm::SigningAlgorithm;
use ferriskey_security::jwt::ports::KeyStoreRepository;
use jsonwebtoken::{Algorithm, Header};

use crate::domain::authentication::backchannel_logout::{
    LOGOUT_TOKEN_TYP, LogoutTokenClaims, LogoutTokenSigner,
};
use crate::domain::common::entities::app_errors::CoreError;
use crate::domain::realm::entities::RealmId;

/// Signs logout tokens with the realm key that signs every other token, so a
/// client verifies them against the same JWKS.
#[derive(Debug, Clone)]
pub struct KeystoreLogoutTokenSigner<K: KeyStoreRepository> {
    keystore: Arc<K>,
}

impl<K: KeyStoreRepository> KeystoreLogoutTokenSigner<K> {
    pub fn new(keystore: Arc<K>) -> Self {
        Self { keystore }
    }
}

impl<K: KeyStoreRepository> LogoutTokenSigner for KeystoreLogoutTokenSigner<K> {
    async fn sign(
        &self,
        realm_id: RealmId,
        claims: LogoutTokenClaims,
    ) -> Result<String, CoreError> {
        let key_pair = self
            .keystore
            .get_or_generate_key(realm_id, SigningAlgorithm::Rs256)
            .await
            .map_err(|_| CoreError::InternalServerError)?;

        let mut header = Header::new(Algorithm::RS256);
        header.kid = Some(key_pair.id.to_string());
        header.typ = Some(LOGOUT_TOKEN_TYP.to_string());

        jsonwebtoken::encode(&header, &claims, &key_pair.encoding_key)
            .map_err(|err| CoreError::TokenGenerationError(err.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use ferriskey_security::SecurityError;
    use ferriskey_security::jwt::entities::JwtKeyPair;
    use ferriskey_security::jwt::signing_keys::RealmKeySet;
    use uuid::Uuid;

    use super::*;

    struct TwoKeys(Arc<RealmKeySet>);

    impl KeyStoreRepository for TwoKeys {
        async fn get_or_generate_key(
            &self,
            _realm_id: RealmId,
            algorithm: SigningAlgorithm,
        ) -> Result<JwtKeyPair, SecurityError> {
            self.0
                .active(algorithm)
                .cloned()
                .ok_or(SecurityError::RealmKeyNotFound)
        }

        async fn get_key_set(&self, _realm_id: RealmId) -> Result<Arc<RealmKeySet>, SecurityError> {
            Ok(Arc::clone(&self.0))
        }
    }

    fn key(algorithm: SigningAlgorithm) -> JwtKeyPair {
        let (private, public) = JwtKeyPair::generate(algorithm).expect("generate");
        JwtKeyPair::from_pem(
            algorithm,
            &private,
            &public,
            None,
            Uuid::nil(),
            Uuid::new_v4(),
        )
        .expect("load")
    }

    #[tokio::test]
    async fn spec_2098_8_a_logout_token_is_signed_with_the_rs256_key() {
        let rs256 = key(SigningAlgorithm::Rs256);
        let set = RealmKeySet::new([key(SigningAlgorithm::Es256), rs256.clone()], Vec::new())
            .expect("key set");
        let signer = KeystoreLogoutTokenSigner::new(Arc::new(TwoKeys(Arc::new(set))));

        let token = signer
            .sign(
                RealmId::default(),
                LogoutTokenClaims {
                    iss: "https://auth.example.com/realms/acme".to_string(),
                    sub: Uuid::nil(),
                    aud: "app".to_string(),
                    iat: 0,
                    exp: 4_102_444_800,
                    jti: Uuid::nil(),
                    sid: Uuid::nil(),
                    events: serde_json::json!({}),
                },
            )
            .await
            .expect("logout token");
        let header = jsonwebtoken::decode_header(&token).expect("header");

        assert_eq!(header.alg, Algorithm::RS256);
        assert_eq!(header.kid, Some(rs256.id.to_string()));
    }
}
