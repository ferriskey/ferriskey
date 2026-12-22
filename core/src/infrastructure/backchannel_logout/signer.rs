use std::sync::Arc;

use ferriskey_security::jwt::ports::KeyStoreRepository;

use crate::domain::authentication::backchannel_logout::{
    LOGOUT_TOKEN_TYP, LogoutTokenClaims, LogoutTokenSigner,
};
use crate::domain::authentication::token_signing::sign_token;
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
            .get_signing_key(realm_id)
            .await
            .map_err(|_| CoreError::InternalServerError)?;

        sign_token(&key_pair, LOGOUT_TOKEN_TYP, &claims).await
    }
}

#[cfg(test)]
mod tests {
    use ferriskey_security::SecurityError;
    use ferriskey_security::jwt::algorithm::SigningAlgorithm;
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
    async fn spec_2100_1_a_logout_token_is_signed_with_the_key_of_the_realm_algorithm() {
        let es256 = key(SigningAlgorithm::Es256);
        let set = RealmKeySet::new(
            SigningAlgorithm::Es256,
            [key(SigningAlgorithm::Rs256), es256.clone()],
            Vec::new(),
        )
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

        assert_eq!(header.alg, jsonwebtoken::Algorithm::ES256);
        assert_eq!(header.typ.as_deref(), Some(LOGOUT_TOKEN_TYP));
        assert_eq!(header.kid, Some(es256.id.to_string()));
    }
}
