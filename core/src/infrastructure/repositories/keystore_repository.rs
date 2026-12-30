use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use ferriskey_security::crypto::secret_cipher::SecretCipher;
use ferriskey_security::jwt::algorithm::SigningAlgorithm;
use ferriskey_security::jwt::ports::{KeyStoreRepository, SigningKeyRepository};
use ferriskey_security::jwt::signing_keys::{
    PassiveKey, RealmKeySet, SigningKey, SigningKeyLifecycle,
};
use sea_orm::{
    ActiveValue::Set,
    ColumnTrait, ConnectionTrait, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder,
    QuerySelect, TransactionTrait,
    sea_query::{Expr, OnConflict},
};
use tracing::error;
use uuid::Uuid;

use crate::domain::realm::entities::RealmId;
use crate::domain::{
    common::generate_uuid_v7,
    jwt::{JwtError, entities::JwtKeyPair},
};
use crate::entity::{jwt_keys, realm_settings, realms};
use crate::infrastructure::token_state::{Change, TokenState};

pub const PRIVATE_KEY_PURPOSE: &str = "jwt_keys.private_key";

/// How long a replica trusts its copy of a realm's key set when it may have
/// missed a change announced by another replica.
pub const KEY_SET_TTL: Duration = Duration::from_secs(30);

struct CachedKeySet {
    set: Arc<RealmKeySet>,
    generation: u64,
    fresh_until: Option<Instant>,
}

impl CachedKeySet {
    fn is_fresh(&self, generation: u64) -> bool {
        self.generation == generation
            && self
                .fresh_until
                .is_some_and(|fresh_until| Instant::now() < fresh_until)
    }

    fn key(&self, kid: Uuid) -> Option<&JwtKeyPair> {
        self.set.all().find(|key| key.id == kid)
    }
}

#[derive(Clone)]
pub struct PostgresKeyStoreRepository {
    pub db: DatabaseConnection,
    sets: Arc<RwLock<HashMap<Uuid, CachedKeySet>>>,
    cipher: SecretCipher,
    changes: Option<Arc<TokenState>>,
}

impl fmt::Debug for PostgresKeyStoreRepository {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PostgresKeyStoreRepository")
            .field("db", &self.db)
            .finish_non_exhaustive()
    }
}

fn utc(timestamp: chrono::NaiveDateTime) -> DateTime<Utc> {
    timestamp.and_utc()
}

fn lifecycle_of(key: &jwt_keys::Model) -> SigningKeyLifecycle {
    SigningKeyLifecycle {
        rotated_at: key.rotated_at.map(utc),
        retire_at: key.retire_at.map(utc),
        revoked_at: key.revoked_at.map(utc),
    }
}

fn algorithm_of(key: &jwt_keys::Model) -> Result<SigningAlgorithm, JwtError> {
    key.algorithm.parse().inspect_err(|_| {
        error!(
            kid = %key.id,
            realm_id = %key.realm_id,
            algorithm = %key.algorithm,
            "skipped a signing key whose algorithm this version does not know"
        );
    })
}

fn signing_key_of(key: &jwt_keys::Model, now: DateTime<Utc>) -> Result<SigningKey, JwtError> {
    Ok(SigningKey::new(
        key.id,
        key.realm_id,
        algorithm_of(key)?,
        utc(key.created_at),
        lifecycle_of(key),
        now,
    ))
}

fn storage_error(error: sea_orm::DbErr) -> JwtError {
    JwtError::GenerationError(error.to_string())
}

fn active_key_filter() -> sea_orm::Condition {
    sea_orm::Condition::all()
        .add(jwt_keys::Column::RotatedAt.is_null())
        .add(jwt_keys::Column::RevokedAt.is_null())
}

impl PostgresKeyStoreRepository {
    pub fn new(db: DatabaseConnection) -> Self {
        Self::with_cipher(db, SecretCipher::disabled())
    }

    pub fn with_cipher(db: DatabaseConnection, cipher: SecretCipher) -> Self {
        Self {
            db,
            sets: Arc::new(RwLock::new(HashMap::new())),
            cipher,
            changes: None,
        }
    }

    /// Lets the other replicas drop their copy of a key set as soon as this one
    /// rotates or revokes a key, instead of waiting for [`KEY_SET_TTL`].
    pub fn announcing_changes(mut self, changes: Arc<TokenState>) -> Self {
        self.changes = Some(changes);
        self
    }

    fn generation(&self) -> u64 {
        self.changes
            .as_ref()
            .map_or(0, |changes| changes.key_generation())
    }

    fn private_key_of(&self, key: &jwt_keys::Model) -> Result<String, JwtError> {
        self.cipher
            .open(PRIVATE_KEY_PURPOSE, &key.id.to_string(), &key.private_key)
            .map_err(|error| JwtError::InvalidKey(error.to_string()))
    }

    fn fresh_set(&self, realm_id: Uuid) -> Option<Arc<RealmKeySet>> {
        let generation = self.generation();
        self.sets.read().ok().and_then(|sets| {
            sets.get(&realm_id)
                .filter(|cached| cached.is_fresh(generation))
                .map(|cached| Arc::clone(&cached.set))
        })
    }

    fn fresh_active_key(&self, realm_id: Uuid, algorithm: SigningAlgorithm) -> Option<JwtKeyPair> {
        let generation = self.generation();
        self.sets.read().ok().and_then(|sets| {
            sets.get(&realm_id)
                .filter(|cached| cached.is_fresh(generation))
                .and_then(|cached| cached.set.active(algorithm).cloned())
        })
    }

    fn known_key(&self, realm_id: Uuid, kid: Uuid) -> Option<JwtKeyPair> {
        self.sets.read().ok().and_then(|sets| {
            sets.get(&realm_id)
                .and_then(|cached| cached.key(kid).cloned())
        })
    }

    fn remember_set(&self, realm_id: Uuid, set: &Arc<RealmKeySet>, generation: u64) {
        if let Ok(mut sets) = self.sets.write() {
            sets.insert(
                realm_id,
                CachedKeySet {
                    set: Arc::clone(set),
                    generation,
                    fresh_until: Some(Instant::now() + KEY_SET_TTL),
                },
            );
        }
    }

    async fn key_set_changed(&self, realm_id: Uuid) {
        if let Ok(mut sets) = self.sets.write()
            && let Some(cached) = sets.get_mut(&realm_id)
        {
            cached.fresh_until = None;
        }

        if let Some(changes) = &self.changes {
            changes.changed(Change::Everything).await;
        }
    }

    async fn published_rows(
        &self,
        realm_id: Uuid,
        now: DateTime<Utc>,
    ) -> Result<Vec<jwt_keys::Model>, JwtError> {
        jwt_keys::Entity::find()
            .filter(jwt_keys::Column::RealmId.eq(realm_id))
            .filter(jwt_keys::Column::RevokedAt.is_null())
            .filter(
                sea_orm::Condition::any()
                    .add(jwt_keys::Column::RetireAt.is_null())
                    .add(jwt_keys::Column::RetireAt.gt(now.naive_utc())),
            )
            .order_by_desc(jwt_keys::Column::CreatedAt)
            .all(&self.db)
            .await
            .map_err(|_| JwtError::RealmKeyNotFound)
    }

    async fn certificate_common_name<C: ConnectionTrait>(
        &self,
        connection: &C,
        realm_id: Uuid,
    ) -> Result<String, JwtError> {
        realms::Entity::find_by_id(realm_id)
            .one(connection)
            .await
            .map_err(storage_error)?
            .map(|realm| realm.name)
            .ok_or(JwtError::RealmKeyNotFound)
    }

    fn new_key(
        &self,
        realm_id: Uuid,
        algorithm: SigningAlgorithm,
        common_name: &str,
        now: DateTime<Utc>,
    ) -> Result<jwt_keys::ActiveModel, JwtError> {
        let (private_key, public_key) = JwtKeyPair::generate(algorithm)?;
        let certificate = match algorithm {
            SigningAlgorithm::Rs256 => Some(JwtKeyPair::self_signed_certificate(
                &private_key,
                common_name,
            )?),
            SigningAlgorithm::Ps256 | SigningAlgorithm::Es256 | SigningAlgorithm::EdDsa => None,
        };

        let id = generate_uuid_v7();
        let sealed_private_key = self
            .cipher
            .seal(PRIVATE_KEY_PURPOSE, &id.to_string(), &private_key)
            .map_err(|error| JwtError::GenerationError(error.to_string()))?;

        Ok(jwt_keys::ActiveModel {
            id: Set(id),
            realm_id: Set(realm_id),
            public_key: Set(public_key),
            private_key: Set(sealed_private_key),
            certificate: Set(certificate),
            algorithm: Set(algorithm.to_string()),
            created_at: Set(now.naive_utc()),
            rotated_at: Set(None),
            retire_at: Set(None),
            revoked_at: Set(None),
        })
    }

    async fn generate_first_key(
        &self,
        realm_id: Uuid,
        algorithm: SigningAlgorithm,
    ) -> Result<(), JwtError> {
        let common_name = self.certificate_common_name(&self.db, realm_id).await?;
        let new_key = self.new_key(realm_id, algorithm, &common_name, Utc::now())?;

        jwt_keys::Entity::insert(new_key)
            .on_conflict(
                OnConflict::columns([jwt_keys::Column::RealmId, jwt_keys::Column::Algorithm])
                    .target_cond_where(active_key_filter())
                    .do_nothing()
                    .to_owned(),
            )
            .exec_without_returning(&self.db)
            .await
            .map_err(storage_error)?;

        Ok(())
    }

    async fn backfill_certificate(
        &self,
        key: jwt_keys::Model,
    ) -> Result<jwt_keys::Model, JwtError> {
        let common_name = self.certificate_common_name(&self.db, key.realm_id).await?;
        let private_key = self.private_key_of(&key)?;
        let certificate = JwtKeyPair::self_signed_certificate(&private_key, &common_name)?;

        jwt_keys::Entity::update_many()
            .col_expr(jwt_keys::Column::Certificate, Expr::value(certificate))
            .filter(jwt_keys::Column::Id.eq(key.id))
            .filter(jwt_keys::Column::Certificate.is_null())
            .exec(&self.db)
            .await
            .map_err(storage_error)?;

        jwt_keys::Entity::find_by_id(key.id)
            .one(&self.db)
            .await
            .map_err(|_| JwtError::RealmKeyNotFound)?
            .ok_or(JwtError::RealmKeyNotFound)
    }

    async fn key_pair_of(
        &self,
        key: jwt_keys::Model,
        algorithm: SigningAlgorithm,
    ) -> Result<JwtKeyPair, JwtError> {
        if let Some(known) = self
            .known_key(key.realm_id, key.id)
            .filter(|known| known.algorithm == algorithm)
        {
            return Ok(known);
        }

        let key = if key.certificate.is_some() || algorithm != SigningAlgorithm::Rs256 {
            key
        } else {
            self.backfill_certificate(key).await?
        };

        let private_key = self.private_key_of(&key)?;

        JwtKeyPair::from_pem(
            algorithm,
            &private_key,
            &key.public_key,
            key.certificate.as_deref(),
            key.realm_id,
            key.id,
        )
    }

    async fn realm_algorithm<C: ConnectionTrait>(
        &self,
        connection: &C,
        realm_id: Uuid,
    ) -> Result<SigningAlgorithm, JwtError> {
        let stored: Option<Option<String>> = realm_settings::Entity::find()
            .select_only()
            .column(realm_settings::Column::DefaultSigningAlgorithm)
            .filter(realm_settings::Column::RealmId.eq(realm_id))
            .into_tuple()
            .one(connection)
            .await
            .map_err(storage_error)?;

        Ok(SigningAlgorithm::of_realm(stored.flatten().as_deref()))
    }

    async fn load_set(&self, realm_id: Uuid) -> Result<Arc<RealmKeySet>, JwtError> {
        let generation = self.generation();
        let now = Utc::now();

        let signs_with = self.realm_algorithm(&self.db, realm_id).await?;
        let mut rows = self.published_rows(realm_id, now).await?;
        for algorithm in [SigningAlgorithm::Rs256, signs_with] {
            let has_active_key = rows
                .iter()
                .any(|row| row.rotated_at.is_none() && row.algorithm == algorithm.as_str());
            if !has_active_key {
                self.generate_first_key(realm_id, algorithm).await?;
                rows = self.published_rows(realm_id, now).await?;
            }
        }

        let mut active = Vec::with_capacity(rows.len());
        let mut passive = Vec::new();
        for row in rows {
            let Ok(algorithm) = algorithm_of(&row) else {
                continue;
            };
            let retire_at = row.retire_at.map(utc);
            let key = self.key_pair_of(row, algorithm).await?;
            match retire_at {
                None => active.push(key),
                Some(retire_at) => passive.push(PassiveKey { key, retire_at }),
            }
        }

        let set = Arc::new(RealmKeySet::new(signs_with, active, passive)?);
        self.remember_set(realm_id, &set, generation);

        Ok(set)
    }

    async fn lock_realm<C: ConnectionTrait>(
        &self,
        connection: &C,
        realm_id: Uuid,
    ) -> Result<realms::Model, JwtError> {
        realms::Entity::find_by_id(realm_id)
            .lock_exclusive()
            .one(connection)
            .await
            .map_err(storage_error)?
            .ok_or(JwtError::RealmKeyNotFound)
    }
}

impl KeyStoreRepository for PostgresKeyStoreRepository {
    async fn get_or_generate_key(
        &self,
        realm_id: RealmId,
        algorithm: SigningAlgorithm,
    ) -> Result<JwtKeyPair, JwtError> {
        let realm_id: Uuid = realm_id.into();

        if let Some(key) = self.fresh_active_key(realm_id, algorithm) {
            return Ok(key);
        }
        if let Some(key) = self.load_set(realm_id).await?.active(algorithm) {
            return Ok(key.clone());
        }

        self.generate_first_key(realm_id, algorithm).await?;
        self.key_set_changed(realm_id).await;

        self.load_set(realm_id)
            .await?
            .active(algorithm)
            .cloned()
            .ok_or(JwtError::RealmKeyNotFound)
    }

    async fn get_key_set(&self, realm_id: RealmId) -> Result<Arc<RealmKeySet>, JwtError> {
        let realm_id: Uuid = realm_id.into();

        if let Some(set) = self.fresh_set(realm_id) {
            return Ok(set);
        }

        self.load_set(realm_id).await
    }
}

impl SigningKeyRepository for PostgresKeyStoreRepository {
    async fn list_keys(&self, realm_id: RealmId) -> Result<Vec<SigningKey>, JwtError> {
        // Generates the keys the realm still misses, such as the one of an
        // algorithm it was just moved to. A key that does not open must stay
        // listed: its `kid` is what an admin needs to revoke it.
        if let Err(error) = self.get_key_set(realm_id).await {
            error!(
                realm_id = %Uuid::from(realm_id),
                %error,
                "listing the signing keys of a realm whose key set does not load"
            );
        }
        let now = Utc::now();

        let keys = jwt_keys::Entity::find()
            .filter(jwt_keys::Column::RealmId.eq(Uuid::from(realm_id)))
            .order_by_desc(jwt_keys::Column::CreatedAt)
            .all(&self.db)
            .await
            .map_err(storage_error)?;

        Ok(keys
            .iter()
            .filter_map(|key| signing_key_of(key, now).ok())
            .collect())
    }

    async fn rotate_key(
        &self,
        realm_id: RealmId,
        algorithm: SigningAlgorithm,
        grace: chrono::Duration,
    ) -> Result<SigningKey, JwtError> {
        let realm_id: Uuid = realm_id.into();
        let now = Utc::now();

        let transaction = self.db.begin().await.map_err(storage_error)?;
        let realm = self.lock_realm(&transaction, realm_id).await?;

        jwt_keys::Entity::update_many()
            .col_expr(jwt_keys::Column::RotatedAt, Expr::value(now.naive_utc()))
            .col_expr(
                jwt_keys::Column::RetireAt,
                Expr::value((now + grace).naive_utc()),
            )
            .filter(jwt_keys::Column::RealmId.eq(realm_id))
            .filter(jwt_keys::Column::Algorithm.eq(algorithm.as_str()))
            .filter(active_key_filter())
            .exec(&transaction)
            .await
            .map_err(storage_error)?;

        let new_key =
            jwt_keys::Entity::insert(self.new_key(realm_id, algorithm, &realm.name, now)?)
                .exec_with_returning(&transaction)
                .await
                .map_err(storage_error)?;

        transaction.commit().await.map_err(storage_error)?;
        self.key_set_changed(realm_id).await;

        signing_key_of(&new_key, now)
    }

    async fn revoke_key(
        &self,
        realm_id: RealmId,
        kid: Uuid,
    ) -> Result<Option<SigningKey>, JwtError> {
        let realm_id: Uuid = realm_id.into();
        let now = Utc::now();

        let transaction = self.db.begin().await.map_err(storage_error)?;
        let realm = self.lock_realm(&transaction, realm_id).await?;

        let Some(key) = jwt_keys::Entity::find_by_id(kid)
            .filter(jwt_keys::Column::RealmId.eq(realm_id))
            .one(&transaction)
            .await
            .map_err(storage_error)?
        else {
            return Ok(None);
        };

        if key.revoked_at.is_some() {
            return signing_key_of(&key, now).map(Some);
        }

        let algorithm = algorithm_of(&key)?;
        let revoked = jwt_keys::Entity::update(jwt_keys::ActiveModel {
            id: Set(key.id),
            revoked_at: Set(Some(now.naive_utc())),
            ..Default::default()
        })
        .exec(&transaction)
        .await
        .map_err(storage_error)?;

        let still_signs = algorithm == SigningAlgorithm::Rs256
            || algorithm == self.realm_algorithm(&transaction, realm_id).await?;
        if key.rotated_at.is_none() && still_signs {
            jwt_keys::Entity::insert(self.new_key(realm_id, algorithm, &realm.name, now)?)
                .exec_without_returning(&transaction)
                .await
                .map_err(storage_error)?;
        }

        transaction.commit().await.map_err(storage_error)?;
        self.key_set_changed(realm_id).await;

        signing_key_of(&revoked, now).map(Some)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferriskey_security::jwt::signing_keys::SigningKeyStatus;
    use sea_orm::Database as SeaOrmDatabase;
    use sqlx::Executor as _;
    use x509_parser::pem::parse_x509_pem;

    struct Fixture {
        repository: PostgresKeyStoreRepository,
        pool: sqlx::PgPool,
    }

    async fn setup() -> Fixture {
        let base_url = std::env::var("DATABASE_URL").unwrap_or_else(|_| {
            "postgres://ferriskey:ferriskey@localhost:5432/ferriskey".to_string()
        });

        let schema = format!("keystore_repository_test_{}", Uuid::new_v4().simple());

        let admin_pool = sqlx::PgPool::connect(&base_url)
            .await
            .expect("connect admin pool");
        admin_pool
            .execute(sqlx::query(sqlx::AssertSqlSafe(format!(
                r#"CREATE SCHEMA "{}""#,
                schema
            ))))
            .await
            .expect("create test schema");

        let separator = if str::contains(base_url.as_str(), '?') {
            '&'
        } else {
            '?'
        };
        let schema_url = format!("{base_url}{separator}options=-c search_path={schema}");
        let pool = sqlx::PgPool::connect(&schema_url)
            .await
            .expect("connect schema pool");
        sqlx::migrate!("./migrations")
            .run(&pool)
            .await
            .expect("run migrations");

        let db = SeaOrmDatabase::connect(&schema_url)
            .await
            .expect("sea-orm connect");

        Fixture {
            repository: PostgresKeyStoreRepository::new(db),
            pool,
        }
    }

    async fn insert_realm(pool: &sqlx::PgPool, name: &str) -> RealmId {
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO realms (id, name, created_at, updated_at) VALUES ($1, $2, NOW(), NOW())",
        )
        .bind(id)
        .bind(name)
        .execute(pool)
        .await
        .expect("insert realm");
        RealmId::new(id)
    }

    async fn count_keys(pool: &sqlx::PgPool, realm_id: RealmId) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM jwt_keys WHERE realm_id = $1")
            .bind(Uuid::from(realm_id))
            .fetch_one(pool)
            .await
            .expect("count keys")
    }

    fn common_name_of(certificate_pem: &str) -> String {
        let (_, pem) =
            parse_x509_pem(certificate_pem.as_bytes()).expect("certificate is valid PEM");
        pem.parse_x509()
            .expect("certificate is valid X.509")
            .subject()
            .to_string()
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_realm_key_is_generated_once_with_a_certificate_for_the_realm() {
        let fixture = setup().await;
        let realm_id = insert_realm(&fixture.pool, "tenant-alpha").await;

        let first = fixture
            .repository
            .get_or_generate_key(realm_id, SigningAlgorithm::Rs256)
            .await
            .expect("generate realm key");

        assert_eq!(
            common_name_of(first.certificate.as_deref().expect("certificate")),
            "CN=tenant-alpha"
        );
        assert_eq!(count_keys(&fixture.pool, realm_id).await, 1);
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_realm_key_is_stable_across_calls() {
        let fixture = setup().await;
        let realm_id = insert_realm(&fixture.pool, "tenant-beta").await;

        let first = fixture
            .repository
            .get_or_generate_key(realm_id, SigningAlgorithm::Rs256)
            .await
            .expect("generate realm key");
        let second = fixture
            .repository
            .get_or_generate_key(realm_id, SigningAlgorithm::Rs256)
            .await
            .expect("read realm key");

        assert_eq!(first.id, second.id);
        assert_eq!(first.private_key, second.private_key);
        assert_eq!(first.certificate, second.certificate);
        assert_eq!(count_keys(&fixture.pool, realm_id).await, 1);
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_key_predating_certificates_is_backfilled_in_place() {
        let fixture = setup().await;
        let realm_id = insert_realm(&fixture.pool, "tenant-legacy").await;

        let (private_key, public_key) =
            JwtKeyPair::generate(SigningAlgorithm::Rs256).expect("generate legacy key");
        let legacy_id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO jwt_keys (id, realm_id, private_key, public_key, created_at) \
             VALUES ($1, $2, $3, $4, NOW())",
        )
        .bind(legacy_id)
        .bind(Uuid::from(realm_id))
        .bind(&private_key)
        .bind(&public_key)
        .execute(&fixture.pool)
        .await
        .expect("insert legacy key");

        let key_pair = fixture
            .repository
            .get_or_generate_key(realm_id, SigningAlgorithm::Rs256)
            .await
            .expect("backfill certificate");

        assert_eq!(key_pair.id, legacy_id);
        assert_eq!(key_pair.private_key, private_key);
        assert_eq!(
            common_name_of(key_pair.certificate.as_deref().expect("certificate")),
            "CN=tenant-legacy"
        );
        assert_eq!(count_keys(&fixture.pool, realm_id).await, 1);

        let persisted: Option<String> =
            sqlx::query_scalar("SELECT certificate FROM jwt_keys WHERE id = $1")
                .bind(legacy_id)
                .fetch_one(&fixture.pool)
                .await
                .expect("read back certificate");
        assert_eq!(persisted, key_pair.certificate);
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn keys_of_two_realms_stay_distinct() {
        let fixture = setup().await;
        let alpha = insert_realm(&fixture.pool, "tenant-one").await;
        let beta = insert_realm(&fixture.pool, "tenant-two").await;

        let alpha_key = fixture
            .repository
            .get_or_generate_key(alpha, SigningAlgorithm::Rs256)
            .await
            .expect("generate key for tenant-one");
        let beta_key = fixture
            .repository
            .get_or_generate_key(beta, SigningAlgorithm::Rs256)
            .await
            .expect("generate key for tenant-two");

        assert_ne!(alpha_key.certificate, beta_key.certificate);
        assert_eq!(
            common_name_of(alpha_key.certificate.as_deref().expect("certificate")),
            "CN=tenant-one"
        );
        assert_eq!(
            common_name_of(beta_key.certificate.as_deref().expect("certificate")),
            "CN=tenant-two"
        );
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_loaded_key_is_served_from_memory_afterwards() {
        let fixture = setup().await;
        let realm_id = insert_realm(&fixture.pool, "cached").await;

        let first = fixture
            .repository
            .get_or_generate_key(realm_id, SigningAlgorithm::Rs256)
            .await
            .expect("first load");
        sqlx::query("DELETE FROM jwt_keys WHERE realm_id = $1")
            .bind(Uuid::from(realm_id))
            .execute(&fixture.pool)
            .await
            .expect("delete the stored key");

        let second = fixture
            .repository
            .get_or_generate_key(realm_id, SigningAlgorithm::Rs256)
            .await
            .expect("second load");

        assert_eq!(second.id, first.id);
        assert_eq!(count_keys(&fixture.pool, realm_id).await, 0);
    }

    const SEALING_KEY: &str = "kid-a:AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=";

    fn sealing(db: sea_orm::DatabaseConnection) -> PostgresKeyStoreRepository {
        PostgresKeyStoreRepository::with_cipher(
            db,
            ferriskey_security::crypto::secret_cipher::SecretCipher::from_config(SEALING_KEY)
                .expect("a valid key ring"),
        )
    }

    async fn stored_private_key(pool: &sqlx::PgPool, realm_id: RealmId) -> String {
        sqlx::query_scalar("SELECT private_key FROM jwt_keys WHERE realm_id = $1")
            .bind(Uuid::from(realm_id))
            .fetch_one(pool)
            .await
            .expect("read the stored key")
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn with_a_cipher_the_private_key_is_sealed_at_rest_and_still_usable() {
        let fixture = setup().await;
        let repository = sealing(fixture.repository.db.clone());
        let realm_id = insert_realm(&fixture.pool, "tenant-sealed").await;

        let key_pair = repository
            .get_or_generate_key(realm_id, SigningAlgorithm::Rs256)
            .await
            .expect("generate realm key");

        let stored = stored_private_key(&fixture.pool, realm_id).await;
        assert!(stored.starts_with("fk1:kid-a:"), "{stored}");
        assert!(!stored.contains("PRIVATE KEY"));
        assert!(key_pair.private_key.contains("PRIVATE KEY"));
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_sealed_key_is_read_back_by_another_instance_with_the_same_key() {
        let fixture = setup().await;
        let realm_id = insert_realm(&fixture.pool, "tenant-shared").await;

        let first = sealing(fixture.repository.db.clone())
            .get_or_generate_key(realm_id, SigningAlgorithm::Rs256)
            .await
            .expect("generate realm key");
        let second = sealing(fixture.repository.db.clone())
            .get_or_generate_key(realm_id, SigningAlgorithm::Rs256)
            .await
            .expect("read the sealed key");

        assert_eq!(first.private_key, second.private_key);
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_plaintext_key_is_still_read_when_a_cipher_is_configured() {
        let fixture = setup().await;
        let realm_id = insert_realm(&fixture.pool, "tenant-plain").await;
        let (private_key, public_key) =
            JwtKeyPair::generate(SigningAlgorithm::Rs256).expect("generate legacy key");
        sqlx::query(
            "INSERT INTO jwt_keys (id, realm_id, private_key, public_key, certificate, created_at) \
             VALUES ($1, $2, $3, $4, $5, NOW())",
        )
        .bind(Uuid::new_v4())
        .bind(Uuid::from(realm_id))
        .bind(&private_key)
        .bind(&public_key)
        .bind(
            JwtKeyPair::self_signed_certificate(&private_key, "tenant-plain").expect("certificate"),
        )
        .execute(&fixture.pool)
        .await
        .expect("insert legacy key");

        let key_pair = sealing(fixture.repository.db.clone())
            .get_or_generate_key(realm_id, SigningAlgorithm::Rs256)
            .await
            .expect("read the legacy key");

        assert_eq!(key_pair.private_key, private_key);
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_sealed_key_is_refused_by_an_instance_without_a_cipher() {
        let fixture = setup().await;
        let realm_id = insert_realm(&fixture.pool, "tenant-locked").await;
        sealing(fixture.repository.db.clone())
            .get_or_generate_key(realm_id, SigningAlgorithm::Rs256)
            .await
            .expect("generate realm key");

        let unaware = PostgresKeyStoreRepository::new(fixture.repository.db.clone());

        assert!(
            unaware
                .get_or_generate_key(realm_id, SigningAlgorithm::Rs256)
                .await
                .is_err()
        );
    }

    const DAY: chrono::Duration = chrono::Duration::days(1);

    async fn active_count(pool: &sqlx::PgPool, realm_id: RealmId) -> i64 {
        sqlx::query_scalar(
            "SELECT count(*) FROM jwt_keys \
             WHERE realm_id = $1 AND rotated_at IS NULL AND revoked_at IS NULL",
        )
        .bind(Uuid::from(realm_id))
        .fetch_one(pool)
        .await
        .expect("count active keys")
    }

    fn published(set: &RealmKeySet) -> Vec<Uuid> {
        set.published_at(Utc::now()).map(|key| key.id).collect()
    }

    fn status_of(keys: &[SigningKey], kid: Uuid) -> SigningKeyStatus {
        keys.iter()
            .find(|key| key.kid == kid)
            .map(|key| key.status)
            .expect("the key is listed")
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_rotation_signs_with_a_new_key_and_keeps_the_previous_one_published() {
        let fixture = setup().await;
        let realm_id = insert_realm(&fixture.pool, "tenant-rotated").await;
        let previous = fixture
            .repository
            .get_or_generate_key(realm_id, SigningAlgorithm::Rs256)
            .await
            .expect("first key");

        let rotated = fixture
            .repository
            .rotate_key(realm_id, SigningAlgorithm::Rs256, DAY)
            .await
            .expect("rotate");

        let active = fixture
            .repository
            .get_or_generate_key(realm_id, SigningAlgorithm::Rs256)
            .await
            .expect("active key");
        let set = fixture
            .repository
            .get_key_set(realm_id)
            .await
            .expect("key set");
        let keys = fixture.repository.list_keys(realm_id).await.expect("list");

        assert_eq!(active.id, rotated.kid);
        assert_eq!(rotated.status, SigningKeyStatus::Active);
        assert_eq!(published(&set), vec![rotated.kid, previous.id]);
        assert_eq!(status_of(&keys, previous.id), SigningKeyStatus::Passive);
        assert_eq!(active_count(&fixture.pool, realm_id).await, 1);
        assert!(
            set.verification_key(Some(&previous.id.to_string()), Utc::now())
                .is_some()
        );
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_rotated_key_leaves_the_key_set_once_its_grace_has_passed() {
        let fixture = setup().await;
        let realm_id = insert_realm(&fixture.pool, "tenant-retired").await;
        let previous = fixture
            .repository
            .get_or_generate_key(realm_id, SigningAlgorithm::Rs256)
            .await
            .expect("first key");

        let rotated = fixture
            .repository
            .rotate_key(realm_id, SigningAlgorithm::Rs256, chrono::Duration::zero())
            .await
            .expect("rotate");

        let set = fixture
            .repository
            .get_key_set(realm_id)
            .await
            .expect("key set");
        let keys = fixture.repository.list_keys(realm_id).await.expect("list");

        assert_eq!(published(&set), vec![rotated.kid]);
        assert_eq!(status_of(&keys, previous.id), SigningKeyStatus::Retired);
        assert_eq!(count_keys(&fixture.pool, realm_id).await, 2);
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn revoking_a_passive_key_withdraws_it_at_once() {
        let fixture = setup().await;
        let realm_id = insert_realm(&fixture.pool, "tenant-leaked").await;
        let leaked = fixture
            .repository
            .get_or_generate_key(realm_id, SigningAlgorithm::Rs256)
            .await
            .expect("first key");
        let rotated = fixture
            .repository
            .rotate_key(realm_id, SigningAlgorithm::Rs256, DAY)
            .await
            .expect("rotate");
        fixture
            .repository
            .get_key_set(realm_id)
            .await
            .expect("warm the cache");

        let revoked = fixture
            .repository
            .revoke_key(realm_id, leaked.id)
            .await
            .expect("revoke")
            .expect("the key exists");

        let set = fixture
            .repository
            .get_key_set(realm_id)
            .await
            .expect("key set");

        assert_eq!(revoked.status, SigningKeyStatus::Revoked);
        assert_eq!(published(&set), vec![rotated.kid]);
        assert!(
            set.verification_key(Some(&leaked.id.to_string()), Utc::now())
                .is_none()
        );
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn revoking_the_active_key_installs_a_new_one() {
        let fixture = setup().await;
        let realm_id = insert_realm(&fixture.pool, "tenant-compromised").await;
        let leaked = fixture
            .repository
            .get_or_generate_key(realm_id, SigningAlgorithm::Rs256)
            .await
            .expect("first key");

        fixture
            .repository
            .revoke_key(realm_id, leaked.id)
            .await
            .expect("revoke")
            .expect("the key exists");

        let active = fixture
            .repository
            .get_or_generate_key(realm_id, SigningAlgorithm::Rs256)
            .await
            .expect("active key");
        let set = fixture
            .repository
            .get_key_set(realm_id)
            .await
            .expect("key set");

        assert_ne!(active.id, leaked.id);
        assert_eq!(published(&set), vec![active.id]);
        assert_eq!(active_count(&fixture.pool, realm_id).await, 1);
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn revoking_twice_or_an_unknown_key_changes_nothing() {
        let fixture = setup().await;
        let realm_id = insert_realm(&fixture.pool, "tenant-idempotent").await;
        let other_realm = insert_realm(&fixture.pool, "tenant-other").await;
        let foreign = fixture
            .repository
            .get_or_generate_key(other_realm, SigningAlgorithm::Rs256)
            .await
            .expect("foreign key");
        let key = fixture
            .repository
            .get_or_generate_key(realm_id, SigningAlgorithm::Rs256)
            .await
            .expect("first key");

        let first = fixture
            .repository
            .revoke_key(realm_id, key.id)
            .await
            .expect("revoke");
        let second = fixture
            .repository
            .revoke_key(realm_id, key.id)
            .await
            .expect("revoke again");
        let unknown = fixture
            .repository
            .revoke_key(realm_id, Uuid::new_v4())
            .await
            .expect("revoke unknown");
        let cross_realm = fixture
            .repository
            .revoke_key(realm_id, foreign.id)
            .await
            .expect("revoke a key of another realm");

        assert_eq!(
            first.map(|key| key.revoked_at),
            second.map(|key| key.revoked_at)
        );
        assert!(unknown.is_none());
        assert!(cross_realm.is_none());
        assert_eq!(count_keys(&fixture.pool, realm_id).await, 2);
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn concurrent_rotations_leave_exactly_one_active_key() {
        let fixture = setup().await;
        let realm_id = insert_realm(&fixture.pool, "tenant-racing").await;
        fixture
            .repository
            .get_or_generate_key(realm_id, SigningAlgorithm::Rs256)
            .await
            .expect("first key");

        let rotations = (0..4).map(|_| {
            let repository = fixture.repository.clone();
            tokio::spawn(async move {
                repository
                    .rotate_key(realm_id, SigningAlgorithm::Rs256, DAY)
                    .await
            })
        });
        for rotation in rotations {
            rotation
                .await
                .expect("the rotation task ran")
                .expect("every rotation succeeds");
        }

        assert_eq!(active_count(&fixture.pool, realm_id).await, 1);
        assert_eq!(count_keys(&fixture.pool, realm_id).await, 5);
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn another_replica_drops_its_key_set_when_a_change_is_announced() {
        let fixture = setup().await;
        let realm_id = insert_realm(&fixture.pool, "tenant-replicated").await;
        let (elsewhere, _feed) = TokenState::new(Duration::from_secs(30));
        let replica = PostgresKeyStoreRepository::new(fixture.repository.db.clone())
            .announcing_changes(Arc::clone(&elsewhere));
        let before = replica
            .get_or_generate_key(realm_id, SigningAlgorithm::Rs256)
            .await
            .expect("replica loads the key");

        let rotated = fixture
            .repository
            .rotate_key(realm_id, SigningAlgorithm::Rs256, DAY)
            .await
            .expect("rotate");
        let stale = replica
            .get_or_generate_key(realm_id, SigningAlgorithm::Rs256)
            .await
            .expect("replica still trusts its copy");
        elsewhere.changed_elsewhere(&Change::Everything).await;
        let fresh = replica
            .get_or_generate_key(realm_id, SigningAlgorithm::Rs256)
            .await
            .expect("replica reloads");

        assert_eq!(stale.id, before.id);
        assert_eq!(fresh.id, rotated.kid);
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn another_replica_keeps_its_key_set_when_a_logout_is_announced() {
        let fixture = setup().await;
        let realm_id = insert_realm(&fixture.pool, "tenant-logged-out").await;
        let (elsewhere, _feed) = TokenState::new(Duration::from_secs(30));
        let replica = PostgresKeyStoreRepository::new(fixture.repository.db.clone())
            .announcing_changes(Arc::clone(&elsewhere));
        let before = replica
            .get_or_generate_key(realm_id, SigningAlgorithm::Rs256)
            .await
            .expect("replica loads the key");
        fixture
            .repository
            .rotate_key(realm_id, SigningAlgorithm::Rs256, DAY)
            .await
            .expect("rotate");

        elsewhere
            .changed_elsewhere(&Change::Session(Uuid::new_v4()))
            .await;
        let kept = replica
            .get_or_generate_key(realm_id, SigningAlgorithm::Rs256)
            .await
            .expect("replica still trusts its copy");

        assert_eq!(kept.id, before.id);
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_rotated_key_is_sealed_like_the_first_one() {
        let fixture = setup().await;
        let repository = sealing(fixture.repository.db.clone());
        let realm_id = insert_realm(&fixture.pool, "tenant-sealed-rotation").await;
        repository
            .get_or_generate_key(realm_id, SigningAlgorithm::Rs256)
            .await
            .expect("first key");

        let rotated = repository
            .rotate_key(realm_id, SigningAlgorithm::Rs256, DAY)
            .await
            .expect("rotate");
        let stored: String = sqlx::query_scalar("SELECT private_key FROM jwt_keys WHERE id = $1")
            .bind(rotated.kid)
            .fetch_one(&fixture.pool)
            .await
            .expect("read the rotated key");

        assert!(stored.starts_with("fk1:kid-a:"), "{stored}");
        assert_eq!(
            repository
                .get_or_generate_key(realm_id, SigningAlgorithm::Rs256)
                .await
                .expect("active key")
                .id,
            rotated.kid
        );
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn spec_2098_2_a_key_of_every_algorithm_is_read_back_by_another_instance() {
        let fixture = setup().await;
        let realm_id = insert_realm(&fixture.pool, "tenant-algorithms").await;

        for algorithm in SigningAlgorithm::ALL {
            let written = sealing(fixture.repository.db.clone())
                .get_or_generate_key(realm_id, algorithm)
                .await
                .expect("generate");
            let read = sealing(fixture.repository.db.clone())
                .get_or_generate_key(realm_id, algorithm)
                .await
                .expect("read back");

            assert_eq!(read.id, written.id);
            assert_eq!(read.algorithm, algorithm);
            assert_eq!(
                read.to_jwk_key().expect("jwk"),
                written.to_jwk_key().expect("jwk")
            );
            assert_eq!(
                read.certificate.is_some(),
                algorithm == SigningAlgorithm::Rs256
            );
        }
        assert_eq!(count_keys(&fixture.pool, realm_id).await, 4);
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn spec_2098_3_a_key_with_an_unknown_algorithm_is_skipped() {
        let fixture = setup().await;
        let repository = &fixture.repository;
        let realm_id = insert_realm(&fixture.pool, "tenant-unknown").await;
        let mut kids = Vec::new();
        for _ in 0..3 {
            let key = repository
                .rotate_key(realm_id, SigningAlgorithm::Rs256, DAY)
                .await
                .expect("rotate");
            kids.push(key.kid);
        }
        let [unknown, passive, active] = kids[..] else {
            panic!("three keys");
        };
        sqlx::query("UPDATE jwt_keys SET algorithm = 'ML-DSA-65' WHERE id = $1")
            .bind(unknown)
            .execute(&fixture.pool)
            .await
            .expect("rename the algorithm");

        let set = repository.get_key_set(realm_id).await.expect("key set");
        let listed = repository.list_keys(realm_id).await.expect("listed keys");
        let refused = repository.revoke_key(realm_id, unknown).await.err();

        assert_eq!(published(&set), [active, passive]);
        assert_eq!(
            listed.iter().map(|key| key.kid).collect::<Vec<_>>(),
            [active, passive]
        );
        assert!(
            matches!(&refused, Some(JwtError::UnsupportedAlgorithm(name)) if name == "ML-DSA-65"),
            "{refused:?}"
        );
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_known_key_whose_algorithm_changed_is_read_again() {
        let fixture = setup().await;
        let repository = &fixture.repository;
        let realm_id = insert_realm(&fixture.pool, "tenant-reimported").await;
        let imported = repository
            .rotate_key(realm_id, SigningAlgorithm::Rs256, DAY)
            .await
            .expect("first key");
        repository
            .rotate_key(realm_id, SigningAlgorithm::Rs256, DAY)
            .await
            .expect("second key");
        repository.get_key_set(realm_id).await.expect("key set");

        sqlx::query("UPDATE jwt_keys SET algorithm = 'PS256' WHERE id = $1")
            .bind(imported.kid)
            .execute(&fixture.pool)
            .await
            .expect("change the algorithm");
        repository.key_set_changed(realm_id.into()).await;

        let set = repository.get_key_set(realm_id).await.expect("key set");
        assert_eq!(
            set.all()
                .find(|key| key.id == imported.kid)
                .map(|key| key.algorithm),
            Some(SigningAlgorithm::Ps256)
        );
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn spec_2098_5_a_realm_has_one_active_key_per_algorithm() {
        let fixture = setup().await;
        let realm_id = insert_realm(&fixture.pool, "tenant-two-algorithms").await;
        for algorithm in [SigningAlgorithm::Rs256, SigningAlgorithm::Es256] {
            fixture
                .repository
                .get_or_generate_key(realm_id, algorithm)
                .await
                .expect("generate");
        }

        let second = sqlx::query(
            "INSERT INTO jwt_keys (id, realm_id, private_key, public_key, created_at, algorithm) \
             VALUES ($1, $2, 'private', 'public', NOW(), 'ES256')",
        )
        .bind(Uuid::new_v4())
        .bind(Uuid::from(realm_id))
        .execute(&fixture.pool)
        .await
        .expect_err("a second active ES256 key");

        assert_eq!(active_count(&fixture.pool, realm_id).await, 2);
        assert_eq!(
            second
                .as_database_error()
                .and_then(|error| error.constraint()),
            Some("jwt_keys_one_active_per_algorithm")
        );
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn spec_2098_6_concurrent_first_requests_create_one_key() {
        let fixture = setup().await;
        let realm_id = insert_realm(&fixture.pool, "tenant-first").await;

        for (algorithm, keys) in [(SigningAlgorithm::Rs256, 1), (SigningAlgorithm::Es256, 2)] {
            let requests: Vec<_> = (0..4)
                .map(|_| {
                    let repository = PostgresKeyStoreRepository::new(fixture.repository.db.clone());
                    tokio::spawn(async move {
                        repository.get_or_generate_key(realm_id, algorithm).await
                    })
                })
                .collect();
            let mut found = Vec::new();
            for request in requests {
                found.push(request.await.expect("the task ran").expect("a key").id);
            }
            found.dedup();

            assert_eq!(found.len(), 1);
            assert_eq!(count_keys(&fixture.pool, realm_id).await, keys);
        }
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn spec_2098_7_rotation_and_revocation_stay_within_one_algorithm() {
        let fixture = setup().await;
        let repository = &fixture.repository;
        let realm_id = insert_realm(&fixture.pool, "tenant-independent").await;
        let es256 = repository
            .get_or_generate_key(realm_id, SigningAlgorithm::Es256)
            .await
            .expect("es256");

        let rs256 = repository
            .rotate_key(realm_id, SigningAlgorithm::Rs256, DAY)
            .await
            .expect("rotate rs256");
        let after_rotation = repository.get_key_set(realm_id).await.expect("key set");
        repository
            .revoke_key(realm_id, es256.id)
            .await
            .expect("revoke es256")
            .expect("the key exists");
        let after_revocation = repository.get_key_set(realm_id).await.expect("key set");
        assert_eq!(
            after_rotation
                .active(SigningAlgorithm::Es256)
                .map(|key| key.id),
            Some(es256.id)
        );
        assert_eq!(after_rotation.active_rs256().id, rs256.kid);
        assert_eq!(after_revocation.active_rs256().id, rs256.kid);
        assert!(after_revocation.active(SigningAlgorithm::Es256).is_none());
        assert!(!published(&after_revocation).contains(&es256.id));
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_first_key_of_another_algorithm_reaches_the_other_replicas() {
        let fixture = setup().await;
        let realm_id = insert_realm(&fixture.pool, "tenant-new-algorithm").await;
        let (changes, _feed) = TokenState::new(Duration::from_secs(30));
        let announcing = PostgresKeyStoreRepository::new(fixture.repository.db.clone())
            .announcing_changes(Arc::clone(&changes));
        let replica = PostgresKeyStoreRepository::new(fixture.repository.db.clone())
            .announcing_changes(changes);
        replica.get_key_set(realm_id).await.expect("warm the copy");

        let created = announcing
            .get_or_generate_key(realm_id, SigningAlgorithm::Es256)
            .await
            .expect("es256");
        let seen = replica.get_key_set(realm_id).await.expect("key set");

        assert!(published(&seen).contains(&created.id));
    }

    const UP: &str =
        include_str!("../../../migrations/20261222100000_add_algorithm_to_jwt_keys.up.sql");
    const DOWN: &str =
        include_str!("../../../migrations/20261222100000_add_algorithm_to_jwt_keys.down.sql");

    async fn store_realm_algorithm(
        pool: &sqlx::PgPool,
        realm_id: RealmId,
        algorithm: Option<&str>,
    ) {
        sqlx::query(
            "INSERT INTO realm_settings (id, realm_id, updated_at, default_signing_algorithm) \
             VALUES ($1, $2, NOW(), $3)",
        )
        .bind(Uuid::new_v4())
        .bind(Uuid::from(realm_id))
        .bind(algorithm)
        .execute(pool)
        .await
        .expect("realm settings");
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn spec_2100_1_the_key_set_holds_the_key_of_the_realm_algorithm() {
        let fixture = setup().await;

        for (name, stored, expected, keys) in [
            ("tenant-none", None, SigningAlgorithm::Rs256, 1),
            ("tenant-rs", Some("RS256"), SigningAlgorithm::Rs256, 1),
            ("tenant-es", Some("ES256"), SigningAlgorithm::Es256, 2),
            ("tenant-unknown", Some("RSA256"), SigningAlgorithm::Rs256, 1),
        ] {
            let realm_id = insert_realm(&fixture.pool, name).await;
            store_realm_algorithm(&fixture.pool, realm_id, stored).await;

            let set = fixture
                .repository
                .get_key_set(realm_id)
                .await
                .expect("key set");
            let signing = fixture
                .repository
                .get_signing_key(realm_id)
                .await
                .expect("signing key");

            assert_eq!(signing.algorithm, expected, "{name}");
            assert_eq!(set.signing_key().id, signing.id, "{name}");
            assert_eq!(count_keys(&fixture.pool, realm_id).await, keys, "{name}");
        }
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_revoked_key_is_replaced_only_while_the_realm_signs_with_its_algorithm() {
        let fixture = setup().await;
        let repository = &fixture.repository;
        let realm_id = insert_realm(&fixture.pool, "tenant-back-to-rs256").await;
        store_realm_algorithm(&fixture.pool, realm_id, Some("ES256")).await;
        let first = repository.get_signing_key(realm_id).await.expect("es256");

        repository
            .revoke_key(realm_id, first.id)
            .await
            .expect("revoke the key in use");
        let second = repository.get_signing_key(realm_id).await.expect("es256");
        sqlx::query("UPDATE realm_settings SET default_signing_algorithm = 'RS256'")
            .execute(&fixture.pool)
            .await
            .expect("go back to RS256");
        repository
            .revoke_key(realm_id, second.id)
            .await
            .expect("revoke the key left behind");
        let set = repository.get_key_set(realm_id).await.expect("key set");

        assert_eq!(second.algorithm, SigningAlgorithm::Es256);
        assert_ne!(second.id, first.id);
        assert_eq!(published(&set), [set.active_rs256().id]);
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_key_that_does_not_open_is_still_listed_and_can_be_revoked() {
        let fixture = setup().await;
        let realm_id = insert_realm(&fixture.pool, "tenant-unreadable").await;
        let sealed = sealing(fixture.repository.db.clone())
            .get_or_generate_key(realm_id, SigningAlgorithm::Rs256)
            .await
            .expect("sealed key");
        let repository = PostgresKeyStoreRepository::new(fixture.repository.db.clone());

        assert!(repository.get_key_set(realm_id).await.is_err());
        let listed = repository.list_keys(realm_id).await.expect("listed keys");
        repository
            .revoke_key(realm_id, sealed.id)
            .await
            .expect("revoke");
        let recovered = repository.get_key_set(realm_id).await.expect("key set");

        assert_eq!(
            listed.iter().map(|key| key.kid).collect::<Vec<_>>(),
            [sealed.id]
        );
        assert_ne!(recovered.active_rs256().id, sealed.id);
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn spec_2100_4_the_migration_resets_a_setting_that_had_no_effect() {
        const UP: &str = include_str!(
            "../../../migrations/20261222110000_reset_default_signing_algorithm.up.sql"
        );
        let fixture = setup().await;
        for (name, stored) in [
            ("tenant-none", None),
            ("tenant-es", Some("ES256")),
            ("tenant-master", Some("RSA256")),
        ] {
            let realm_id = insert_realm(&fixture.pool, name).await;
            store_realm_algorithm(&fixture.pool, realm_id, stored).await;
        }

        sqlx::raw_sql(UP).execute(&fixture.pool).await.expect("up");

        let stored: Vec<Option<String>> =
            sqlx::query_scalar("SELECT DISTINCT default_signing_algorithm FROM realm_settings")
                .fetch_all(&fixture.pool)
                .await
                .expect("stored algorithms");
        assert_eq!(stored, [Some("RS256".to_string())]);
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn spec_2098_1_and_13_the_migration_keeps_the_jwks_and_its_reverse_archives_the_rest() {
        let fixture = setup().await;
        let realm_id = insert_realm(&fixture.pool, "tenant-migrated").await;
        let rotate = |grace| {
            fixture
                .repository
                .rotate_key(realm_id, SigningAlgorithm::Rs256, grace)
        };
        let revoked = rotate(DAY).await.expect("key to revoke");
        rotate(DAY).await.expect("key to retire");
        rotate(chrono::Duration::zero()).await.expect("passive key");
        rotate(DAY).await.expect("active key");
        fixture
            .repository
            .revoke_key(realm_id, revoked.kid)
            .await
            .expect("revoke");
        let es256 = fixture
            .repository
            .get_or_generate_key(realm_id, SigningAlgorithm::Es256)
            .await
            .expect("es256");
        let rs256_jwks = async || {
            let set = PostgresKeyStoreRepository::new(fixture.repository.db.clone())
                .get_key_set(realm_id)
                .await
                .expect("key set");
            let jwks: Vec<_> = set
                .published_at(Utc::now())
                .filter(|key| key.algorithm == SigningAlgorithm::Rs256)
                .map(|key| key.to_jwk_key().expect("jwk"))
                .collect();
            serde_json::to_string(&jwks).expect("json")
        };
        let before = rs256_jwks().await;

        sqlx::raw_sql(DOWN)
            .execute(&fixture.pool)
            .await
            .expect("down");
        let active = active_count(&fixture.pool, realm_id).await;
        let archived: Vec<Uuid> =
            sqlx::query_scalar("SELECT id FROM jwt_keys_superseded WHERE realm_id = $1")
                .bind(Uuid::from(realm_id))
                .fetch_all(&fixture.pool)
                .await
                .expect("archived keys");
        sqlx::raw_sql(UP).execute(&fixture.pool).await.expect("up");

        assert_eq!(active, 1);
        assert_eq!(archived, [es256.id]);
        assert_eq!(rs256_jwks().await, before);
        assert_eq!(before.matches("\"kid\"").count(), 2);
    }
}
