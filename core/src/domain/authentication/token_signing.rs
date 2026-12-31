use std::sync::LazyLock;
use std::thread;

use ferriskey_security::jwt::entities::JwtKeyPair;
use serde::Serialize;
use tokio::sync::Semaphore;

use crate::domain::common::entities::app_errors::CoreError;

static SIGNING_PERMITS: LazyLock<Semaphore> =
    LazyLock::new(|| Semaphore::new(thread::available_parallelism().map_or(1, usize::from)));

/// Every token of a realm is signed here: off the async threads, and never more
/// at once than there are cores.
pub(crate) async fn sign_token<T: Serialize>(
    key: &JwtKeyPair,
    typ: &str,
    claims: &T,
) -> Result<String, CoreError> {
    let unsigned = key.token(typ, claims).map_err(token_generation_error)?;
    let permit = SIGNING_PERMITS
        .acquire()
        .await
        .map_err(token_generation_error)?;

    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        unsigned.sign()
    })
    .await
    .map_err(token_generation_error)?
    .map_err(token_generation_error)
}

fn token_generation_error(error: impl ToString) -> CoreError {
    let message = error.to_string();
    tracing::error!("JWT generation error: {}", message);

    CoreError::TokenGenerationError(message)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use chrono::Utc;
    use ferriskey_security::jwt::algorithm::SigningAlgorithm;
    use ferriskey_security::jwt::signing_keys::RealmKeySet;
    use ferriskey_security::jwt::token::{Expiry, JWT_TYP};
    use serde_json::{Value, json};
    use uuid::Uuid;

    use super::*;

    fn key_set() -> RealmKeySet {
        let keys = SigningAlgorithm::ALL.map(|algorithm| {
            let (private, public) = JwtKeyPair::generate(algorithm).expect("generate a key");
            JwtKeyPair::from_pem(
                algorithm,
                &private,
                &public,
                None,
                Uuid::new_v4(),
                Uuid::new_v4(),
            )
            .expect("key pair")
        });

        RealmKeySet::new(SigningAlgorithm::Rs256, keys, Vec::new()).expect("key set")
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_signatures_all_verify_and_return_every_permit() {
        let set = key_set();
        let capacity = thread::available_parallelism().map_or(1, usize::from);
        let signing = (0..capacity * 4).map(|n| {
            let algorithm = SigningAlgorithm::ALL[n % SigningAlgorithm::ALL.len()];
            let key = set.active(algorithm).cloned().expect("active key");
            let claims = json!({ "sub": n, "exp": 4_102_444_800_i64 });
            tokio::spawn(async move {
                let token = sign_token(&key, JWT_TYP, &claims).await;
                (algorithm, claims, token)
            })
        });

        for task in signing.collect::<Vec<_>>() {
            let (algorithm, claims, token) = task.await.expect("join");
            let verified: Value = set
                .verify(&token.expect("sign"), Expiry::Enforced, Utc::now())
                .unwrap_or_else(|error| panic!("{algorithm}: {error}"));
            assert_eq!(verified, claims);
        }

        let every_permit = u32::try_from(capacity).expect("the capacity fits in a u32");
        let _every_permit = tokio::time::timeout(
            Duration::from_secs(30),
            SIGNING_PERMITS.acquire_many(every_permit),
        )
        .await
        .expect("every permit comes back")
        .expect("the semaphore stays open");
    }
}
