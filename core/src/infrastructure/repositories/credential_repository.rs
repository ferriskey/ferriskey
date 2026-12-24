use crate::{
    domain::credential::entities::CredentialType,
    entity::credentials::{ActiveModel, Entity as CredentialEntity},
};
use chrono::{TimeZone, Utc};
use ferriskey_security::crypto::secret_cipher::SecretCipher;
use sea_orm::{
    ActiveModelTrait,
    ActiveValue::Set,
    ColumnTrait, DatabaseConnection, EntityTrait, IntoActiveModel, ModelTrait, QueryFilter,
    TransactionTrait,
    sea_query::{Expr, OnConflict},
};
use serde_json::Value;
use tracing::error;
use webauthn_rs::prelude::{AuthenticationResult, CredentialID, Passkey};

use crate::domain::{
    common::{generate_timestamp, generate_uuid_v7},
    credential::{
        entities::{Credential, CredentialData, CredentialError},
        ports::CredentialRepository,
    },
    crypto::HashResult,
    realm::entities::Scoped,
    user::entities::User,
};

impl From<crate::entity::credentials::Model> for Credential {
    fn from(model: crate::entity::credentials::Model) -> Self {
        let created_at = Utc.from_utc_datetime(&model.created_at);
        let updated_at = Utc.from_utc_datetime(&model.updated_at);

        let credential_data = serde_json::from_value(model.credential_data)
            .map_err(|_| CredentialError::GetPasswordCredentialError)
            .unwrap_or(CredentialData::Hash {
                hash_iterations: 0,
                algorithm: "default".to_string(),
            });

        let webauthn_credential_id = model.webauthn_credential_id.map(CredentialID::from);

        Self {
            id: model.id,
            salt: model.salt,
            credential_type: model.credential_type.into(),
            user_id: model.user_id,
            user_label: model.user_label,
            secret_data: model.secret_data,
            credential_data,
            temporary: model.temporary.unwrap_or(false),
            created_at,
            updated_at,
            webauthn_credential_id,
        }
    }
}

pub const OTP_SECRET_PURPOSE: &str = "credentials.otp_secret";

#[derive(Debug, Clone)]
pub struct PostgresCredentialRepository {
    pub db: DatabaseConnection,
    cipher: SecretCipher,
}

impl PostgresCredentialRepository {
    pub fn new(db: DatabaseConnection) -> Self {
        Self::with_cipher(db, SecretCipher::disabled())
    }

    pub fn with_cipher(db: DatabaseConnection, cipher: SecretCipher) -> Self {
        Self { db, cipher }
    }

    fn opened(&self, mut credential: Credential) -> Credential {
        if credential.credential_type != CredentialType::Otp {
            return credential;
        }

        match self.cipher.open(
            OTP_SECRET_PURPOSE,
            &credential.id.to_string(),
            &credential.secret_data,
        ) {
            Ok(secret) => credential.secret_data = secret,
            Err(error) => {
                tracing::error!(credential_id = %credential.id, %error, "an OTP secret could not be opened");
            }
        }

        credential
    }
}

const PASSWORD_CONFLICT_PREDICATE: &str =
    "credential_type <> 'recovery-code' AND credential_type <> 'webauthn-public-key-credential'";

impl CredentialRepository for PostgresCredentialRepository {
    async fn create_credential(
        &self,
        user_id: uuid::Uuid,
        credential_type: String,
        hash_result: HashResult,
        label: String,
        temporary: bool,
    ) -> Result<Credential, CredentialError> {
        let (now, _) = generate_timestamp();

        let payload = ActiveModel {
            id: Set(generate_uuid_v7()),
            salt: Set(Some(hash_result.salt).filter(|salt| !salt.is_empty())),
            credential_type: Set(credential_type),
            user_id: Set(user_id),
            user_label: Set(Some(label)),
            secret_data: Set(hash_result.hash),
            credential_data: Set(serde_json::to_value(CredentialData::new_hash(
                hash_result.hash_iterations,
                hash_result.algorithm.clone(),
            ))
            .map_err(|e| {
                error!("Error serializing credential_data for user {user_id}: {e:?}");
                CredentialError::CreateCredentialError
            })?),
            created_at: Set(now.naive_utc()),
            updated_at: Set(now.naive_utc()),
            temporary: Set(Some(temporary)), // Assuming credentials are not temporary by default
            webauthn_credential_id: Set(None),
            last_used_at: Set(None),
        };

        let t = payload.insert(&self.db).await.map_err(|e| {
            error!("Error creating credential for user {user_id}: {e:?}");
            CredentialError::CreateCredentialError
        })?;

        Ok(t.into())
    }

    async fn get_password_credential(
        &self,
        user_id: uuid::Uuid,
    ) -> Result<Credential, CredentialError> {
        let credential = CredentialEntity::find()
            .filter(crate::entity::credentials::Column::UserId.eq(user_id))
            .filter(crate::entity::credentials::Column::CredentialType.eq("password"))
            .one(&self.db)
            .await
            .map_err(|_| CredentialError::GetPasswordCredentialError)?
            .map(Credential::from);

        let credential = credential.ok_or(CredentialError::CredentialNotFound)?;

        Ok(credential)
    }

    async fn update_password_credential(
        &self,
        user_id: uuid::Uuid,
        expected_secret_data: &str,
        hash_result: HashResult,
        temporary: bool,
    ) -> Result<(), CredentialError> {
        let (now, _) = generate_timestamp();

        let credential_data = serde_json::to_value(CredentialData::new_hash(
            hash_result.hash_iterations,
            hash_result.algorithm,
        ))
        .map_err(|e| {
            error!("Error serializing credential_data for user {user_id}: {e:?}");
            CredentialError::UpdateCredentialError
        })?;

        let result = CredentialEntity::update_many()
            .col_expr(
                crate::entity::credentials::Column::SecretData,
                Expr::value(hash_result.hash),
            )
            .col_expr(
                crate::entity::credentials::Column::Salt,
                Expr::value(hash_result.salt),
            )
            .col_expr(
                crate::entity::credentials::Column::CredentialData,
                Expr::value(credential_data),
            )
            .col_expr(
                crate::entity::credentials::Column::Temporary,
                Expr::value(temporary),
            )
            .col_expr(
                crate::entity::credentials::Column::UpdatedAt,
                Expr::value(now.naive_utc()),
            )
            .filter(crate::entity::credentials::Column::UserId.eq(user_id))
            .filter(
                crate::entity::credentials::Column::CredentialType
                    .eq(CredentialType::Password.as_str()),
            )
            .filter(crate::entity::credentials::Column::SecretData.eq(expected_secret_data))
            .exec(&self.db)
            .await
            .map_err(|e| {
                error!("Error updating password credential for user {user_id}: {e:?}");
                CredentialError::UpdateCredentialError
            })?;

        if result.rows_affected == 0 {
            return Err(CredentialError::UpdateCredentialError);
        }

        Ok(())
    }

    async fn has_password_credential(&self, user_id: uuid::Uuid) -> Result<bool, CredentialError> {
        CredentialEntity::find()
            .filter(crate::entity::credentials::Column::UserId.eq(user_id))
            .filter(
                crate::entity::credentials::Column::CredentialType
                    .eq(CredentialType::Password.as_str()),
            )
            .one(&self.db)
            .await
            .map(|credential| credential.is_some())
            .map_err(|e| {
                error!("Error checking password credential for user {user_id}: {e:?}");
                CredentialError::GetPasswordCredentialError
            })
    }

    async fn set_password_credential(
        &self,
        user_id: uuid::Uuid,
        hash_result: HashResult,
        temporary: bool,
    ) -> Result<(), CredentialError> {
        let (now, _) = generate_timestamp();
        let credential_data = serde_json::to_value(CredentialData::new_hash(
            hash_result.hash_iterations,
            hash_result.algorithm.clone(),
        ))
        .map_err(|e| {
            error!("Error serializing credential_data for user {user_id}: {e:?}");
            CredentialError::CreateCredentialError
        })?;
        let payload = ActiveModel {
            id: Set(generate_uuid_v7()),
            salt: Set(Some(hash_result.salt).filter(|salt| !salt.is_empty())),
            credential_type: Set(CredentialType::Password.as_str().to_string()),
            user_id: Set(user_id),
            user_label: Set(Some(String::new())),
            secret_data: Set(hash_result.hash),
            credential_data: Set(credential_data),
            created_at: Set(now.naive_utc()),
            updated_at: Set(now.naive_utc()),
            temporary: Set(Some(temporary)),
            webauthn_credential_id: Set(None),
            last_used_at: Set(None),
        };

        CredentialEntity::insert(payload)
            .on_conflict(
                OnConflict::columns([
                    crate::entity::credentials::Column::UserId,
                    crate::entity::credentials::Column::CredentialType,
                ])
                .target_and_where(Expr::cust(PASSWORD_CONFLICT_PREDICATE))
                .update_columns([
                    crate::entity::credentials::Column::Salt,
                    crate::entity::credentials::Column::SecretData,
                    crate::entity::credentials::Column::CredentialData,
                    crate::entity::credentials::Column::Temporary,
                    crate::entity::credentials::Column::UpdatedAt,
                ])
                .to_owned(),
            )
            .exec(&self.db)
            .await
            .map_err(|e| {
                error!("Error setting the password credential of user {user_id}: {e:?}");
                CredentialError::CreateCredentialError
            })?;

        Ok(())
    }

    async fn delete_password_credential(&self, user_id: uuid::Uuid) -> Result<(), CredentialError> {
        let credential = CredentialEntity::find()
            .filter(crate::entity::credentials::Column::UserId.eq(user_id))
            .filter(
                crate::entity::credentials::Column::CredentialType
                    .eq(CredentialType::Password.as_str()),
            )
            .one(&self.db)
            .await
            .map_err(|e| {
                error!("Error fetching password credential: {:?}", e);
                CredentialError::DeletePasswordCredentialError
            })?
            .ok_or(CredentialError::DeletePasswordCredentialError)?;

        credential.delete(&self.db).await.map_err(|e| {
            error!("Error deleting password credential: {:?}", e);
            CredentialError::DeletePasswordCredentialError
        })?;

        Ok(())
    }

    async fn get_credentials_by_user_id(
        &self,
        user_id: uuid::Uuid,
    ) -> Result<Vec<Credential>, CredentialError> {
        let credentials = CredentialEntity::find()
            .filter(crate::entity::credentials::Column::UserId.eq(user_id))
            .all(&self.db)
            .await
            .map_err(|_| CredentialError::GetUserCredentialsError)?
            .into_iter()
            .map(|model| self.opened(Credential::from(model)))
            .collect();

        Ok(credentials)
    }

    async fn delete_by_id(
        &self,
        user: &Scoped<User>,
        credential_id: uuid::Uuid,
    ) -> Result<(), CredentialError> {
        let credential = CredentialEntity::find()
            .filter(crate::entity::credentials::Column::Id.eq(credential_id))
            .filter(crate::entity::credentials::Column::UserId.eq(user.get().id))
            .one(&self.db)
            .await
            .map_err(|_| CredentialError::DeleteCredentialError)?
            .ok_or(CredentialError::DeleteCredentialError)?;

        credential
            .delete(&self.db)
            .await
            .map_err(|_| CredentialError::DeleteCredentialError)?;

        Ok(())
    }

    async fn create_custom_credential(
        &self,
        user_id: uuid::Uuid,
        credential_type: String, // "TOTP", "WEBAUTHN", etc.
        secret_data: String,     // base32 pour TOTP
        label: Option<String>,
        credential_data: serde_json::Value,
    ) -> Result<Credential, CredentialError> {
        let (now, _) = generate_timestamp();

        let id = generate_uuid_v7();
        let stored_secret = if credential_type == "otp" {
            self.cipher
                .seal(OTP_SECRET_PURPOSE, &id.to_string(), &secret_data)
                .map_err(|error| {
                    tracing::error!(%error, "an OTP secret could not be sealed");
                    CredentialError::CreateCredentialError
                })?
        } else {
            secret_data
        };

        let payload = ActiveModel {
            id: Set(id),
            salt: Set(None),
            credential_type: Set(credential_type),
            user_id: Set(user_id),
            user_label: Set(label),
            secret_data: Set(stored_secret),
            credential_data: Set(credential_data),
            created_at: Set(now.naive_utc()),
            updated_at: Set(now.naive_utc()),
            temporary: Set(Some(false)), // Assuming custom credentials are not temporary
            webauthn_credential_id: Set(None),
            last_used_at: Set(None),
        };

        let model = payload
            .insert(&self.db)
            .await
            .map_err(|_| CredentialError::CreateCredentialError)?;

        Ok(self.opened(model.into()))
    }

    async fn replace_otp_credential(
        &self,
        user_id: uuid::Uuid,
        secret_data: String,
        label: Option<String>,
        credential_data: serde_json::Value,
    ) -> Result<Credential, CredentialError> {
        let (now, _) = generate_timestamp();
        let id = generate_uuid_v7();
        let stored_secret = self
            .cipher
            .seal(OTP_SECRET_PURPOSE, &id.to_string(), &secret_data)
            .map_err(|error| {
                tracing::error!(%error, "an OTP secret could not be sealed");
                CredentialError::CreateCredentialError
            })?;

        let txn = self
            .db
            .begin()
            .await
            .map_err(|_| CredentialError::CreateCredentialError)?;

        CredentialEntity::delete_many()
            .filter(crate::entity::credentials::Column::UserId.eq(user_id))
            .filter(
                crate::entity::credentials::Column::CredentialType.eq(CredentialType::Otp.as_str()),
            )
            .exec(&txn)
            .await
            .map_err(|error| {
                error!(%user_id, ?error, "Failed to delete existing OTP credential before replacement");
                CredentialError::CreateCredentialError
            })?;

        let payload = ActiveModel {
            id: Set(id),
            salt: Set(None),
            credential_type: Set(CredentialType::Otp.as_str().to_string()),
            user_id: Set(user_id),
            user_label: Set(label),
            secret_data: Set(stored_secret),
            credential_data: Set(credential_data),
            created_at: Set(now.naive_utc()),
            updated_at: Set(now.naive_utc()),
            temporary: Set(Some(false)),
            webauthn_credential_id: Set(None),
            last_used_at: Set(None),
        };

        let model = payload
            .insert(&txn)
            .await
            .map_err(|_| CredentialError::CreateCredentialError)?;

        txn.commit()
            .await
            .map_err(|_| CredentialError::CreateCredentialError)?;

        Ok(self.opened(model.into()))
    }

    async fn create_recovery_code_credentials(
        &self,
        user_id: uuid::Uuid,
        hashes: Vec<HashResult>,
    ) -> Result<(), CredentialError> {
        let (now, _) = generate_timestamp();

        let credential_data = hashes
            .iter()
            .map(|h| {
                serde_json::to_value(CredentialData::new_hash(
                    h.hash_iterations,
                    h.algorithm.clone(),
                ))
                .map_err(|_| CredentialError::CreateCredentialError)
            })
            .collect::<Result<Vec<Value>, CredentialError>>()?;

        let models = hashes
            .into_iter()
            .zip(credential_data)
            .map(|(h, cred_data)| ActiveModel {
                id: Set(generate_uuid_v7()),
                salt: Set(Some(h.salt)),
                credential_type: Set("recovery-code".to_string()),
                user_id: Set(user_id),
                user_label: Set(None),
                secret_data: Set(h.hash),
                credential_data: Set(cred_data),
                created_at: Set(now.naive_utc()),
                updated_at: Set(now.naive_utc()),
                temporary: Set(Some(false)),
                webauthn_credential_id: Set(None),
                last_used_at: Set(None),
            });

        let _ = CredentialEntity::insert_many(models)
            .exec(&self.db)
            .await
            .map_err(|_| CredentialError::CreateCredentialError)?;

        Ok(())
    }

    async fn create_webauthn_credential(
        &self,
        user_id: uuid::Uuid,
        webauthn_credential: Passkey,
    ) -> Result<Credential, CredentialError> {
        let (now, _) = generate_timestamp();

        let credential_id = Vec::from(webauthn_credential.cred_id().to_owned());
        let credential_data = CredentialData::new_webauthn(webauthn_credential);

        let credential_data = serde_json::to_value(credential_data)
            .map_err(|_| CredentialError::CreateCredentialError)?;

        let payload = ActiveModel {
            id: Set(generate_uuid_v7()),
            salt: Set(None),
            credential_type: Set(CredentialType::WebAuthnPublicKeyCredential.to_string()),
            user_id: Set(user_id),
            user_label: Set(None),
            secret_data: Set("".to_string()),
            credential_data: Set(credential_data),
            created_at: Set(now.naive_utc()),
            updated_at: Set(now.naive_utc()),
            temporary: Set(Some(false)),
            webauthn_credential_id: Set(Some(credential_id)),
            last_used_at: Set(None),
        };

        let model = payload
            .insert(&self.db)
            .await
            .map_err(|_| CredentialError::CreateCredentialError)?;

        Ok(model.into())
    }

    async fn get_webauthn_public_key_credentials(
        &self,
        user_id: uuid::Uuid,
    ) -> Result<Vec<Credential>, CredentialError> {
        let credentials = CredentialEntity::find()
            .filter(crate::entity::credentials::Column::UserId.eq(user_id))
            .filter(
                crate::entity::credentials::Column::CredentialType
                    .eq(CredentialType::WebAuthnPublicKeyCredential.as_str()),
            )
            .all(&self.db)
            .await
            .map_err(|_| CredentialError::GetUserCredentialsError)?
            .into_iter()
            .map(Credential::from)
            .collect();

        Ok(credentials)
    }

    async fn get_webauthn_credential_by_credential_id_and_user(
        &self,
        credential_id: &[u8],
        user: &Scoped<User>,
    ) -> Result<Option<Credential>, CredentialError> {
        let credential = CredentialEntity::find()
            .filter(crate::entity::credentials::Column::WebauthnCredentialId.eq(credential_id))
            .filter(crate::entity::credentials::Column::UserId.eq(user.get().id))
            .one(&self.db)
            .await
            .map_err(|_| CredentialError::GetUserCredentialsError)?
            .map(Credential::from);

        Ok(credential)
    }

    async fn update_webauthn_credential(
        &self,
        user: &Scoped<User>,
        auth_result: &AuthenticationResult,
    ) -> Result<bool, CredentialError> {
        let credential_id: &[u8] = auth_result.cred_id().as_slice();

        let credential_model = CredentialEntity::find()
            .filter(crate::entity::credentials::Column::WebauthnCredentialId.eq(credential_id))
            .filter(crate::entity::credentials::Column::UserId.eq(user.get().id))
            .one(&self.db)
            .await
            .map_err(|_| CredentialError::GetUserCredentialsError)?
            .ok_or(CredentialError::GetUserCredentialsError)?;

        let credential: Credential = credential_model.clone().into();

        let update_res;
        let updated_data = match credential.credential_data {
            CredentialData::WebAuthn { credential } => {
                let mut passkey = Passkey::from(*credential);

                update_res = passkey
                    .update_credential(auth_result)
                    .ok_or(CredentialError::UpdateCredentialError)?;

                CredentialData::WebAuthn {
                    credential: Box::new(passkey.into()),
                }
            }
            _ => return Err(CredentialError::UnexpectedCredentialData),
        };

        let updated_data = serde_json::to_value(updated_data)
            .map_err(|_| CredentialError::UpdateCredentialError)?;

        let mut active_model = credential_model.into_active_model();
        active_model.credential_data = Set(updated_data);
        active_model
            .update(&self.db)
            .await
            .map_err(|_| CredentialError::UpdateCredentialError)?;

        Ok(update_res)
    }
}

#[cfg(test)]
mod tests {
    use sea_orm::{ConnectionTrait, DbBackend, Statement};

    use super::*;
    use sea_orm::Database as SeaOrmDatabase;
    use sqlx::Executor as _;
    use uuid::Uuid;

    struct Fixture {
        repository: PostgresCredentialRepository,
        pool: sqlx::PgPool,
        schema_url: String,
    }

    async fn setup() -> Fixture {
        let base_url = std::env::var("DATABASE_URL").unwrap_or_else(|_| {
            "postgres://ferriskey:ferriskey@localhost:5432/ferriskey".to_string()
        });

        let schema = format!("credential_repository_test_{}", Uuid::new_v4().simple());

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
            repository: PostgresCredentialRepository::new(db),
            pool,
            schema_url,
        }
    }

    async fn insert_user(pool: &sqlx::PgPool) -> Uuid {
        let realm_id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO realms (id, name, created_at, updated_at) VALUES ($1, $2, NOW(), NOW())",
        )
        .bind(realm_id)
        .bind(format!("realm-{}", realm_id.simple()))
        .execute(pool)
        .await
        .expect("insert realm");

        let user_id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO users (id, realm_id, username, firstname, lastname, email) \
             VALUES ($1, $2, 'imported', '', '', 'imported@example.com')",
        )
        .bind(user_id)
        .bind(realm_id)
        .execute(pool)
        .await
        .expect("insert user");

        user_id
    }

    async fn insert_bcrypt_password(pool: &sqlx::PgPool, user_id: Uuid, temporary: bool) {
        sqlx::query(
            "INSERT INTO credentials \
             (id, salt, credential_type, user_id, secret_data, credential_data, temporary) \
             VALUES ($1, NULL, 'password', $2, '$2a$10$legacy', $3, $4)",
        )
        .bind(Uuid::new_v4())
        .bind(user_id)
        .bind(serde_json::json!({ "hash_iterations": 10, "algorithm": "bcrypt" }))
        .bind(temporary)
        .execute(pool)
        .await
        .expect("insert bcrypt credential");
    }

    fn argon2id_hash() -> HashResult {
        HashResult::new(
            "$argon2id$v=19$m=7168,t=5,p=1$new".to_string(),
            "new_salt".to_string(),
            5,
            "argon2id".to_string(),
        )
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn update_password_credential_replaces_the_hash_in_place() {
        let fixture = setup().await;
        let user_id = insert_user(&fixture.pool).await;
        insert_bcrypt_password(&fixture.pool, user_id, true).await;
        let before = fixture
            .repository
            .get_password_credential(user_id)
            .await
            .expect("bcrypt credential");

        fixture
            .repository
            .update_password_credential(user_id, "$2a$10$legacy", argon2id_hash(), true)
            .await
            .expect("update password credential");

        let after = fixture
            .repository
            .get_password_credential(user_id)
            .await
            .expect("argon2id credential");

        assert_eq!(after.id, before.id);
        assert_eq!(after.secret_data, "$argon2id$v=19$m=7168,t=5,p=1$new");
        assert_eq!(after.salt.as_deref(), Some("new_salt"));
        assert!(after.temporary);
        assert!(matches!(
            after.credential_data,
            CredentialData::Hash { hash_iterations: 5, ref algorithm } if algorithm == "argon2id"
        ));
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn create_credential_stores_an_empty_salt_as_null() {
        let fixture = setup().await;
        let user_id = insert_user(&fixture.pool).await;

        fixture
            .repository
            .create_credential(
                user_id,
                "password".to_string(),
                HashResult::new(
                    "$2a$10$N9qo8uLOickgx2ZMRZoMyeIjZAgcfl7p92ldGxad68LJZdL17lhWy".to_string(),
                    String::new(),
                    10,
                    "bcrypt".to_string(),
                ),
                String::new(),
                false,
            )
            .await
            .expect("create bcrypt credential");

        let credential = fixture
            .repository
            .get_password_credential(user_id)
            .await
            .expect("bcrypt credential");

        assert_eq!(credential.salt, None);
        assert!(matches!(
            credential.credential_data,
            CredentialData::Hash { hash_iterations: 10, ref algorithm } if algorithm == "bcrypt"
        ));
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn update_password_credential_writes_the_temporary_flag_it_is_given() {
        let fixture = setup().await;
        let user_id = insert_user(&fixture.pool).await;
        insert_bcrypt_password(&fixture.pool, user_id, true).await;

        fixture
            .repository
            .update_password_credential(user_id, "$2a$10$legacy", argon2id_hash(), false)
            .await
            .expect("update password credential");

        let after = fixture
            .repository
            .get_password_credential(user_id)
            .await
            .expect("argon2id credential");

        assert!(!after.temporary);
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn update_password_credential_keeps_a_hash_changed_since_verification() {
        let fixture = setup().await;
        let user_id = insert_user(&fixture.pool).await;
        insert_bcrypt_password(&fixture.pool, user_id, false).await;
        sqlx::query("UPDATE credentials SET secret_data = '$argon2id$reset' WHERE user_id = $1")
            .bind(user_id)
            .execute(&fixture.pool)
            .await
            .expect("simulate a concurrent reset");

        let result = fixture
            .repository
            .update_password_credential(user_id, "$2a$10$legacy", argon2id_hash(), false)
            .await;

        assert!(matches!(
            result,
            Err(CredentialError::UpdateCredentialError)
        ));
        let credential = fixture
            .repository
            .get_password_credential(user_id)
            .await
            .expect("password credential");
        assert_eq!(credential.secret_data, "$argon2id$reset");
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn update_password_credential_fails_without_a_password_credential() {
        let fixture = setup().await;
        let user_id = insert_user(&fixture.pool).await;

        let result = fixture
            .repository
            .update_password_credential(user_id, "$2a$10$legacy", argon2id_hash(), false)
            .await;

        assert!(matches!(
            result,
            Err(CredentialError::UpdateCredentialError)
        ));
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn set_password_credential_inserts_then_replaces_in_place() {
        let fixture = setup().await;
        let user_id = insert_user(&fixture.pool).await;
        let rows = |pool: sqlx::PgPool| async move {
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM credentials WHERE user_id = $1 AND credential_type = 'password'",
            )
            .bind(user_id)
            .fetch_one(&pool)
            .await
            .expect("count password credentials")
        };

        fixture
            .repository
            .set_password_credential(
                user_id,
                HashResult::new(
                    "$argon2id$v=19$m=7168,t=5,p=1$one".to_string(),
                    "salt-one".to_string(),
                    5,
                    "argon2id".to_string(),
                ),
                true,
            )
            .await
            .expect("a user without a password gets one");
        let first = fixture
            .repository
            .get_password_credential(user_id)
            .await
            .expect("read the first credential");
        assert_eq!(first.secret_data, "$argon2id$v=19$m=7168,t=5,p=1$one");
        assert!(first.temporary);

        fixture
            .repository
            .set_password_credential(
                user_id,
                HashResult::new(
                    "$argon2id$v=19$m=7168,t=5,p=1$two".to_string(),
                    "salt-two".to_string(),
                    5,
                    "argon2id".to_string(),
                ),
                false,
            )
            .await
            .expect("an existing password is replaced in place");
        let second = fixture
            .repository
            .get_password_credential(user_id)
            .await
            .expect("read the replaced credential");
        assert_eq!(second.id, first.id, "the row is updated, not recreated");
        assert_eq!(second.secret_data, "$argon2id$v=19$m=7168,t=5,p=1$two");
        assert_eq!(second.salt.as_deref(), Some("salt-two"));
        assert!(!second.temporary);
        assert_eq!(rows(fixture.pool.clone()).await, 1);
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn set_password_credential_survives_a_generic_plan() {
        let fixture = setup().await;
        let user_id = insert_user(&fixture.pool).await;
        let single = sea_orm::Database::connect(
            sea_orm::ConnectOptions::new(fixture.schema_url.clone())
                .max_connections(1)
                .to_owned(),
        )
        .await
        .expect("one pooled connection");
        single
            .execute_raw(Statement::from_string(
                DbBackend::Postgres,
                "SET plan_cache_mode = force_generic_plan",
            ))
            .await
            .expect("force generic plans on the connection");
        let repository = PostgresCredentialRepository::new(single);

        for round in 1..=3u32 {
            repository
                .set_password_credential(
                    user_id,
                    HashResult::new(
                        format!("$argon2id$v=19$m=7168,t=5,p=1$round{round}"),
                        "salt".to_string(),
                        5,
                        "argon2id".to_string(),
                    ),
                    false,
                )
                .await
                .unwrap_or_else(|e| panic!("round {round} under a generic plan: {e:?}"));
        }
    }

    const SEALING_KEY: &str = "kid-a:AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=";

    fn sealing_repository(db: DatabaseConnection) -> PostgresCredentialRepository {
        PostgresCredentialRepository::with_cipher(
            db,
            SecretCipher::from_config(SEALING_KEY).expect("a valid key ring"),
        )
    }

    async fn stored_secret(pool: &sqlx::PgPool, credential_id: Uuid) -> String {
        sqlx::query_scalar("SELECT secret_data FROM credentials WHERE id = $1")
            .bind(credential_id)
            .fetch_one(pool)
            .await
            .expect("read the stored secret")
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn an_otp_secret_is_sealed_at_rest_and_read_back_in_the_clear() {
        let fixture = setup().await;
        let user_id = insert_user(&fixture.pool).await;
        let repository = sealing_repository(fixture.repository.db.clone());

        let created = repository
            .create_custom_credential(
                user_id,
                "otp".to_string(),
                "JBSWY3DPEHPK3PXP".to_string(),
                None,
                serde_json::json!({}),
            )
            .await
            .expect("create the otp credential");

        assert_eq!(created.secret_data, "JBSWY3DPEHPK3PXP");
        let stored = stored_secret(&fixture.pool, created.id).await;
        assert!(stored.starts_with("fk1:kid-a:"), "{stored}");
        assert!(!stored.contains("JBSWY3DP"));

        let listed = repository
            .get_credentials_by_user_id(user_id)
            .await
            .expect("list the credentials");
        assert_eq!(listed[0].secret_data, "JBSWY3DPEHPK3PXP");
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_secret_that_is_not_an_otp_seed_is_stored_as_given() {
        let fixture = setup().await;
        let user_id = insert_user(&fixture.pool).await;
        let repository = sealing_repository(fixture.repository.db.clone());

        let created = repository
            .create_custom_credential(
                user_id,
                "federated".to_string(),
                "federated".to_string(),
                None,
                serde_json::json!({}),
            )
            .await
            .expect("create the credential");

        assert_eq!(stored_secret(&fixture.pool, created.id).await, "federated");
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_plaintext_otp_seed_is_still_read_when_a_cipher_is_configured() {
        let fixture = setup().await;
        let user_id = insert_user(&fixture.pool).await;
        let credential_id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO credentials (id, credential_type, user_id, secret_data, credential_data) \
             VALUES ($1, 'otp', $2, 'JBSWY3DPEHPK3PXP', '{}'::jsonb)",
        )
        .bind(credential_id)
        .bind(user_id)
        .execute(&fixture.pool)
        .await
        .expect("insert a legacy seed");

        let listed = sealing_repository(fixture.repository.db.clone())
            .get_credentials_by_user_id(user_id)
            .await
            .expect("list the credentials");

        assert_eq!(listed[0].secret_data, "JBSWY3DPEHPK3PXP");
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_sealed_seed_is_never_handed_out_as_a_usable_secret_without_the_key() {
        let fixture = setup().await;
        let user_id = insert_user(&fixture.pool).await;
        let created = sealing_repository(fixture.repository.db.clone())
            .create_custom_credential(
                user_id,
                "otp".to_string(),
                "JBSWY3DPEHPK3PXP".to_string(),
                None,
                serde_json::json!({}),
            )
            .await
            .expect("create the otp credential");

        let listed = fixture
            .repository
            .get_credentials_by_user_id(user_id)
            .await
            .expect("list the credentials");

        assert_eq!(listed[0].id, created.id);
        assert!(listed[0].secret_data.starts_with("fk1:"));
    }
}
