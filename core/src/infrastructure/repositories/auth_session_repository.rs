use chrono::{TimeZone, Utc};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter,
    prelude::Expr,
};
use tracing::error;
use uuid::Uuid;

use crate::domain::authentication::{
    assurance::VerifiedFactor,
    entities::{AuthProtocol, AuthSession, AuthenticationError, WebAuthnChallenge},
    ports::AuthSessionRepository,
    value_objects::CodeChallengeMethod,
};
use crate::domain::realm::entities::{Scoped, Unscoped};

impl TryFrom<crate::entity::auth_sessions::Model> for AuthSession {
    type Error = AuthenticationError;

    fn try_from(model: crate::entity::auth_sessions::Model) -> Result<Self, Self::Error> {
        let created_at = Utc.from_utc_datetime(&model.created_at);
        let expires_at = Utc.from_utc_datetime(&model.expires_at);
        let webauthn_challenge_issued_at = model
            .webauthn_challenge_issued_at
            .map(|ref dt| Utc.from_utc_datetime(dt));

        let webauthn_challenge = if let Some(webauthn_challenge) = model.webauthn_challenge {
            serde_json::from_value(webauthn_challenge).ok()
        } else {
            None
        };

        let code_challenge_method = model
            .code_challenge_method
            .as_deref()
            .and_then(|s| s.parse::<CodeChallengeMethod>().ok());

        let protocol = model.protocol.parse::<AuthProtocol>().map_err(|reason| {
            error!(
                client_id = %model.client_id,
                %reason,
                "stored auth session carries a protocol this build cannot serve"
            );
            AuthenticationError::InternalServerError
        })?;

        Ok(AuthSession {
            id: model.id,
            realm_id: model.realm_id.into(),
            client_id: model.client_id,
            protocol,
            redirect_uri: model.redirect_uri,
            response_type: model.response_type,
            scope: model.scope,
            state: model.state,
            nonce: model.nonce,
            code: model.code,
            authenticated: model.authenticated,
            user_id: model.user_id,
            created_at,
            expires_at,
            webauthn_challenge,
            webauthn_challenge_issued_at,
            compass_flow_id: model.compass_flow_id,
            code_challenge: model.code_challenge,
            code_challenge_method,
            user_session_id: model.user_session_id,
            remember_me: model.remember_me,
            reauth_session_id: model.reauth_session_id,
            consent_token_hash: model.consent_token_hash,
            prompt_consent: model.prompt_consent,
            issuer: model.issuer,
            resource: model.resource,
            max_age: model.max_age,
            acr_values: model.acr_values,
            acr_essential: model.acr_essential,
            verified_factors: serde_json::from_value(model.verified_factors).unwrap_or_else(|e| {
                error!(client_id = %model.client_id, error = %e, "Ignoring unreadable verified factors");
                Vec::new()
            }),
            password_updated_by: model.password_updated_by,
        })
    }
}

#[derive(Clone, Debug)]
pub struct PostgresAuthSessionRepository {
    pub db: DatabaseConnection,
}

impl PostgresAuthSessionRepository {
    pub fn new(db: DatabaseConnection) -> Self {
        Self { db }
    }
}

impl AuthSessionRepository for PostgresAuthSessionRepository {
    async fn delete_expired(
        &self,
        before: chrono::DateTime<Utc>,
        limit: u64,
    ) -> Result<u64, AuthenticationError> {
        let oldest = sea_orm::sea_query::Query::select()
            .column(crate::entity::auth_sessions::Column::Id)
            .from(crate::entity::auth_sessions::Entity)
            .and_where(crate::entity::auth_sessions::Column::ExpiresAt.lt(before.naive_utc()))
            .limit(limit)
            .to_owned();
        let result = crate::entity::auth_sessions::Entity::delete_many()
            .filter(crate::entity::auth_sessions::Column::Id.in_subquery(oldest))
            .exec(&self.db)
            .await
            .map_err(|e| {
                error!("Error deleting expired auth sessions: {:?}", e);
                AuthenticationError::InternalServerError
            })?;

        Ok(result.rows_affected)
    }

    async fn create(&self, session: &AuthSession) -> Result<AuthSession, AuthenticationError> {
        let code_challenge_method = session
            .code_challenge_method
            .as_ref()
            .map(|m| m.to_string());

        let model = crate::entity::auth_sessions::ActiveModel {
            id: Set(session.id),
            realm_id: Set(session.realm_id.into()),
            client_id: Set(session.client_id),
            protocol: Set(session.protocol.to_string()),
            redirect_uri: Set(session.redirect_uri.clone()),
            response_type: Set(session.response_type.clone()),
            scope: Set(session.scope.clone()),
            state: Set(session.state.clone()),
            nonce: Set(session.nonce.clone()),
            code: Set(session.code.clone()),
            authenticated: Set(session.authenticated),
            user_id: Set(session.user_id),
            created_at: Set(session.created_at.naive_utc()),
            expires_at: Set(session.expires_at.naive_utc()),
            webauthn_challenge: Set(None),
            webauthn_challenge_issued_at: Set(None),
            compass_flow_id: Set(session.compass_flow_id),
            code_challenge: Set(session.code_challenge.clone()),
            code_challenge_method: Set(code_challenge_method),
            user_session_id: Set(session.user_session_id),
            consent_token_hash: Set(session.consent_token_hash.clone()),
            prompt_consent: Set(session.prompt_consent),
            remember_me: Set(session.remember_me),
            reauth_session_id: Set(session.reauth_session_id),
            issuer: Set(session.issuer.clone()),
            resource: Set(session.resource.clone()),
            max_age: Set(session.max_age),
            acr_values: Set(session.acr_values.clone()),
            acr_essential: Set(session.acr_essential),
            verified_factors: Set(serde_json::to_value(&session.verified_factors).map_err(
                |e| {
                    error!("Error serializing verified factors: {:?}", e);
                    AuthenticationError::InternalServerError
                },
            )?),
            password_updated_by: Set(session.password_updated_by),
        };

        let t = model
            .insert(&self.db)
            .await
            .map_err(|e| {
                error!("Error creating session: {:?}", e);
                AuthenticationError::InternalServerError
            })?
            .try_into()?;

        Ok(t)
    }

    async fn get_by_session_code(
        &self,
        session_code: Uuid,
    ) -> Result<Unscoped<AuthSession>, AuthenticationError> {
        let session = crate::entity::auth_sessions::Entity::find()
            .filter(crate::entity::auth_sessions::Column::Id.eq(session_code))
            .one(&self.db)
            .await
            .map_err(|e| {
                error!("Error getting session: {:?}", e);
                AuthenticationError::NotFound
            })?;

        let session = session.ok_or(AuthenticationError::NotFound)?.try_into()?;

        Ok(Unscoped::new(session))
    }

    async fn get_by_code(
        &self,
        code: String,
    ) -> Result<Option<Unscoped<AuthSession>>, AuthenticationError> {
        let session = crate::entity::auth_sessions::Entity::find()
            .filter(crate::entity::auth_sessions::Column::Code.eq(code))
            .one(&self.db)
            .await
            .map_err(|e| {
                error!("Error getting session: {:?}", e);
                AuthenticationError::NotFound
            })?;

        let session = session.map(AuthSession::try_from).transpose()?;

        Ok(session.map(Unscoped::new))
    }

    async fn complete_login(
        &self,
        session_code: Uuid,
        code: String,
        user_id: Uuid,
        user_session_id: Uuid,
    ) -> Result<(), AuthenticationError> {
        let result = crate::entity::auth_sessions::Entity::update_many()
            .col_expr(
                crate::entity::auth_sessions::Column::Code,
                Expr::value(code),
            )
            .col_expr(
                crate::entity::auth_sessions::Column::Authenticated,
                Expr::value(false),
            )
            .col_expr(
                crate::entity::auth_sessions::Column::UserId,
                Expr::value(user_id),
            )
            .col_expr(
                crate::entity::auth_sessions::Column::UserSessionId,
                Expr::value(user_session_id),
            )
            .filter(crate::entity::auth_sessions::Column::Id.eq(session_code))
            .exec(&self.db)
            .await
            .map_err(|e| {
                error!("Error completing the login on the auth session: {:?}", e);
                AuthenticationError::Invalid
            })?;

        if result.rows_affected == 0 {
            return Err(AuthenticationError::NotFound);
        }

        Ok(())
    }

    async fn save_webauthn_challenge(
        &self,
        session_code: Uuid,
        challenge: WebAuthnChallenge,
    ) -> Result<AuthSession, AuthenticationError> {
        let challenge = serde_json::to_value(&challenge).map_err(|e| {
            error!("Error serializing WebAuthnChallenge: {e:?}");
            AuthenticationError::InternalServerError
        })?;

        let session = crate::entity::auth_sessions::Entity::update_many()
            .col_expr(
                crate::entity::auth_sessions::Column::WebauthnChallenge,
                Expr::value(challenge),
            )
            .col_expr(
                crate::entity::auth_sessions::Column::WebauthnChallengeIssuedAt,
                Expr::value(Utc::now()),
            )
            .filter(crate::entity::auth_sessions::Column::Id.eq(session_code))
            .exec_with_returning(&self.db)
            .await
            .map_err(|e| {
                error!("Error updating session: {:?}", e);
                AuthenticationError::Invalid
            })?
            .into_iter()
            .next()
            .ok_or(AuthenticationError::NotFound)?
            .try_into()?;

        Ok(session)
    }

    async fn take_webauthn_challenge(
        &self,
        session_code: Uuid,
    ) -> Result<Option<WebAuthnChallenge>, AuthenticationError> {
        // apparently this can be done in a single sql query with CTEs
        // sea_orm doesn't support them well so two queries it will be

        let auth_session_model = crate::entity::auth_sessions::Entity::find()
            .filter(crate::entity::auth_sessions::Column::Id.eq(session_code))
            .one(&self.db)
            .await
            .map_err(|e| {
                error!("Error fetching session: {e:?}");
                AuthenticationError::InternalServerError
            })?
            .ok_or(AuthenticationError::NotFound)?;

        if let Some(challenge) = auth_session_model.webauthn_challenge.clone() {
            let mut active: crate::entity::auth_sessions::ActiveModel = auth_session_model.into();

            active.webauthn_challenge = Set(None);
            active.update(&self.db).await.map_err(|e| {
                error!("Error updating session: {e:?}");
                AuthenticationError::InternalServerError
            })?;

            let challenge = serde_json::from_value(challenge).map_err(|e| {
                error!("Error deserializing webauthn_challenge: {e:?}");
                AuthenticationError::InternalServerError
            })?;

            Ok(Some(challenge))
        } else {
            Ok(None)
        }
    }

    async fn update_user_id(
        &self,
        session_code: Uuid,
        user_id: Uuid,
    ) -> Result<AuthSession, AuthenticationError> {
        let session = crate::entity::auth_sessions::Entity::update_many()
            .col_expr(
                crate::entity::auth_sessions::Column::UserId,
                Expr::value(user_id),
            )
            .filter(crate::entity::auth_sessions::Column::Id.eq(session_code))
            .exec_with_returning(&self.db)
            .await
            .map_err(|e| {
                error!("Error updating session user_id: {:?}", e);
                AuthenticationError::Invalid
            })?
            .into_iter()
            .next()
            .ok_or(AuthenticationError::NotFound)?
            .try_into()?;

        Ok(session)
    }

    /// Stamps a fresh authorization code onto an existing auth session and resets
    /// the `authenticated` flag to `false`.
    ///
    /// # RFC 6749 semantics
    ///
    /// The OAuth 2.0 Authorization Code flow (RFC 6749 §4.1) separates two
    /// distinct moments:
    ///
    /// * **§4.1.2 – Authorization Response**: the authorization server issues a
    ///   short-lived, single-use authorization code and redirects the client.
    ///   At this point the code has *not* yet been exchanged.
    ///
    /// * **§4.1.3 – Access Token Request**: the client presents the code to the
    ///   token endpoint in exchange for tokens.  Only after a successful exchange
    ///   should the code be considered "used".
    ///
    /// RFC 6749 §10.5 further requires that the authorization server ensure codes
    /// "cannot be used more than once".  Ferriskey implements this invariant with
    /// the `authenticated` column: `false` means the code is ready to be
    /// exchanged; `true` means it has already been exchanged (or revoked) and
    /// must be rejected by the token endpoint.
    ///
    /// This function is called during the brokered SSO callback (RFC 8414 / OIDC
    /// Core §3.1) when Ferriskey reuses an existing `auth_session` that already
    /// has a user linked.  A fresh code is generated for the downstream client,
    /// therefore `authenticated` **must** be reset to `false` so that the token
    /// endpoint will accept the exchange.  Leaving `authenticated = true` here
    /// causes `authorization_code()` to reject the brand-new code immediately
    /// with `CoreError::InvalidToken`, breaking the entire brokered login flow.
    async fn update_code(
        &self,
        session_code: Uuid,
        code: String,
    ) -> Result<AuthSession, AuthenticationError> {
        let session = crate::entity::auth_sessions::Entity::update_many()
            .col_expr(
                crate::entity::auth_sessions::Column::Code,
                Expr::value(code),
            )
            // Reset to false: this code has not yet been exchanged for tokens.
            // See RFC 6749 §4.1.2 (code issuance) vs §4.1.3 (code exchange) and
            // the `authenticated` invariant described in the doc-comment above.
            .col_expr(
                crate::entity::auth_sessions::Column::Authenticated,
                Expr::value(false),
            )
            .filter(crate::entity::auth_sessions::Column::Id.eq(session_code))
            .exec_with_returning(&self.db)
            .await
            .map_err(|e| {
                error!("Error updating session code: {:?}", e);
                AuthenticationError::Invalid
            })?
            .into_iter()
            .next()
            .ok_or(AuthenticationError::NotFound)?
            .try_into()?;

        Ok(session)
    }

    async fn update_compass_flow_id(
        &self,
        session_code: Uuid,
        compass_flow_id: Uuid,
    ) -> Result<(), AuthenticationError> {
        crate::entity::auth_sessions::Entity::update_many()
            .col_expr(
                crate::entity::auth_sessions::Column::CompassFlowId,
                Expr::value(compass_flow_id),
            )
            .filter(crate::entity::auth_sessions::Column::Id.eq(session_code))
            .exec(&self.db)
            .await
            .map_err(|e| {
                error!("Error updating session compass_flow_id: {:?}", e);
                AuthenticationError::Invalid
            })?;

        Ok(())
    }

    async fn update_authenticated(
        &self,
        auth_session: &Scoped<AuthSession>,
        authenticated: bool,
    ) -> Result<(), AuthenticationError> {
        crate::entity::auth_sessions::Entity::update_many()
            .col_expr(
                crate::entity::auth_sessions::Column::Authenticated,
                Expr::value(authenticated),
            )
            .filter(crate::entity::auth_sessions::Column::Id.eq(auth_session.get().id))
            .exec(&self.db)
            .await
            .map_err(|e| {
                error!("Error updating session authenticated: {:?}", e);
                AuthenticationError::Invalid
            })?;

        Ok(())
    }

    async fn claim_code(
        &self,
        auth_session: &Scoped<AuthSession>,
    ) -> Result<bool, AuthenticationError> {
        let session = auth_session.get();
        let result = crate::entity::auth_sessions::Entity::update_many()
            .col_expr(
                crate::entity::auth_sessions::Column::Authenticated,
                Expr::value(true),
            )
            .filter(crate::entity::auth_sessions::Column::Id.eq(session.id))
            .filter(crate::entity::auth_sessions::Column::Code.eq(session.code.clone()))
            .filter(crate::entity::auth_sessions::Column::Authenticated.eq(false))
            .exec(&self.db)
            .await
            .map_err(|e| {
                error!("Error claiming an authorization code: {:?}", e);
                AuthenticationError::Invalid
            })?;

        Ok(result.rows_affected == 1)
    }

    async fn bind_user_session(
        &self,
        session_code: Uuid,
        user_session_id: Uuid,
    ) -> Result<(), AuthenticationError> {
        let result = crate::entity::auth_sessions::Entity::update_many()
            .col_expr(
                crate::entity::auth_sessions::Column::UserSessionId,
                Expr::value(user_session_id),
            )
            .filter(crate::entity::auth_sessions::Column::Id.eq(session_code))
            .exec(&self.db)
            .await
            .map_err(|e| {
                error!("Error binding auth session to a user session: {:?}", e);
                AuthenticationError::Invalid
            })?;

        // An unbound auth session makes the code exchange open a second
        // session instead of joining this one, so a miss is an error.
        if result.rows_affected == 0 {
            return Err(AuthenticationError::NotFound);
        }

        Ok(())
    }

    async fn set_reauth_session(
        &self,
        session_code: Uuid,
        user_session_id: Uuid,
    ) -> Result<(), AuthenticationError> {
        let result = crate::entity::auth_sessions::Entity::update_many()
            .col_expr(
                crate::entity::auth_sessions::Column::ReauthSessionId,
                Expr::value(user_session_id),
            )
            .filter(crate::entity::auth_sessions::Column::Id.eq(session_code))
            .exec(&self.db)
            .await
            .map_err(|e| {
                error!(
                    "Error recording the session to re-authenticate into: {:?}",
                    e
                );
                AuthenticationError::Invalid
            })?;

        if result.rows_affected == 0 {
            return Err(AuthenticationError::NotFound);
        }

        Ok(())
    }

    async fn record_verified_factor(
        &self,
        session_code: Uuid,
        factor: VerifiedFactor,
    ) -> Result<(), AuthenticationError> {
        let entry = serde_json::to_value([factor]).map_err(|e| {
            error!("Error serializing a verified factor: {:?}", e);
            AuthenticationError::InternalServerError
        })?;

        let result = crate::entity::auth_sessions::Entity::update_many()
            .col_expr(
                crate::entity::auth_sessions::Column::VerifiedFactors,
                Expr::cust_with_values("verified_factors || $1::jsonb", [entry]),
            )
            .filter(crate::entity::auth_sessions::Column::Id.eq(session_code))
            .exec(&self.db)
            .await
            .map_err(|e| {
                error!(
                    "Error recording a verified factor on an auth session: {:?}",
                    e
                );
                AuthenticationError::Invalid
            })?;

        if result.rows_affected == 0 {
            return Err(AuthenticationError::NotFound);
        }

        Ok(())
    }

    async fn record_password_update(
        &self,
        session_code: Uuid,
        user_id: Uuid,
    ) -> Result<(), AuthenticationError> {
        let result = crate::entity::auth_sessions::Entity::update_many()
            .col_expr(
                crate::entity::auth_sessions::Column::PasswordUpdatedBy,
                Expr::value(user_id),
            )
            .filter(crate::entity::auth_sessions::Column::Id.eq(session_code))
            .exec(&self.db)
            .await
            .map_err(|e| {
                error!(
                    "Error recording a password update on an auth session: {:?}",
                    e
                );
                AuthenticationError::Invalid
            })?;

        if result.rows_affected == 0 {
            return Err(AuthenticationError::NotFound);
        }

        Ok(())
    }

    async fn set_remember_me(
        &self,
        session_code: Uuid,
        remember_me: bool,
    ) -> Result<(), AuthenticationError> {
        let result = crate::entity::auth_sessions::Entity::update_many()
            .col_expr(
                crate::entity::auth_sessions::Column::RememberMe,
                Expr::value(remember_me),
            )
            .filter(crate::entity::auth_sessions::Column::Id.eq(session_code))
            .exec(&self.db)
            .await
            .map_err(|e| {
                error!("Error recording remember_me on an auth session: {:?}", e);
                AuthenticationError::Invalid
            })?;

        if result.rows_affected == 0 {
            return Err(AuthenticationError::NotFound);
        }

        Ok(())
    }

    async fn set_consent_token_hash(
        &self,
        session_code: Uuid,
        consent_token_hash: String,
    ) -> Result<(), AuthenticationError> {
        let result = crate::entity::auth_sessions::Entity::update_many()
            .col_expr(
                crate::entity::auth_sessions::Column::ConsentTokenHash,
                Expr::value(consent_token_hash),
            )
            .filter(crate::entity::auth_sessions::Column::Id.eq(session_code))
            .exec(&self.db)
            .await
            .map_err(|e| {
                error!("Error setting consent_token_hash: {:?}", e);
                AuthenticationError::Invalid
            })?;

        if result.rows_affected == 0 {
            return Err(AuthenticationError::NotFound);
        }

        Ok(())
    }

    async fn get_by_consent_token_hash(
        &self,
        consent_token_hash: String,
    ) -> Result<Option<Unscoped<AuthSession>>, AuthenticationError> {
        let session = crate::entity::auth_sessions::Entity::find()
            .filter(crate::entity::auth_sessions::Column::ConsentTokenHash.eq(consent_token_hash))
            .one(&self.db)
            .await
            .map_err(|e| {
                error!("Error looking up session by consent_token_hash: {:?}", e);
                AuthenticationError::InternalServerError
            })?;

        let session = session.map(AuthSession::try_from).transpose()?;

        Ok(session.map(Unscoped::new))
    }

    async fn clear_consent_token_hash(
        &self,
        session_code: Uuid,
        consent_token_hash: String,
    ) -> Result<(), AuthenticationError> {
        let result = crate::entity::auth_sessions::Entity::update_many()
            .col_expr(
                crate::entity::auth_sessions::Column::ConsentTokenHash,
                Expr::value(Option::<String>::None),
            )
            .filter(crate::entity::auth_sessions::Column::Id.eq(session_code))
            .filter(crate::entity::auth_sessions::Column::ConsentTokenHash.eq(consent_token_hash))
            .exec(&self.db)
            .await
            .map_err(|e| {
                error!("Error clearing consent_token_hash: {:?}", e);
                AuthenticationError::Invalid
            })?;

        if result.rows_affected == 0 {
            return Err(AuthenticationError::NotFound);
        }

        Ok(())
    }
}

/// Integration tests for `PostgresAuthSessionRepository`.
///
/// These tests require a running PostgreSQL instance and are skipped during
/// regular `cargo test` runs.  Execute them explicitly with:
///
/// ```text
/// cargo test -p ferriskey-core -- --ignored
/// ```
///
/// Environment variables (defaults shown):
/// ```text
/// DATABASE_URL = postgres://ferriskey:ferriskey@localhost:5432/ferriskey
/// ```
#[cfg(test)]
mod tests {
    use super::*;
    use sea_orm::{ConnectionTrait, Database as SeaOrmDatabase};
    use sqlx::Executor as _;
    use uuid::Uuid;

    use crate::domain::authentication::entities::{AuthSession, AuthSessionParams};
    use crate::domain::realm::entities::{Realm, RealmId, RealmScope};

    async fn setup() -> (PostgresAuthSessionRepository, Uuid, Uuid) {
        let base_url = std::env::var("DATABASE_URL").unwrap_or_else(|_| {
            "postgres://ferriskey:ferriskey@localhost:5432/ferriskey".to_string()
        });

        let schema = format!("auth_session_test_{}", Uuid::new_v4().simple());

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
        let schema_pool = sqlx::PgPool::connect(&schema_url)
            .await
            .expect("connect schema pool");
        sqlx::migrate!("./migrations")
            .run(&schema_pool)
            .await
            .expect("run migrations");

        let realm_id = Uuid::new_v4();
        let client_id = Uuid::new_v4();

        sqlx::query(
            "INSERT INTO realms (id, name, created_at, updated_at) VALUES ($1, $2, NOW(), NOW())",
        )
        .bind(realm_id)
        .bind(format!("test-realm-{realm_id}"))
        .execute(&schema_pool)
        .await
        .expect("insert test realm");

        sqlx::query(
            "INSERT INTO clients (id, realm_id, name, client_id, enabled, protocol, \
             public_client, service_account_enabled, client_type, created_at, updated_at) \
             VALUES ($1, $2, 'test-client', 'test-client', TRUE, 'openid-connect', \
             TRUE, FALSE, 'public', NOW(), NOW())",
        )
        .bind(client_id)
        .bind(realm_id)
        .execute(&schema_pool)
        .await
        .expect("insert test client");

        let db = SeaOrmDatabase::connect(&schema_url)
            .await
            .expect("sea-orm connect");
        (PostgresAuthSessionRepository::new(db), realm_id, client_id)
    }

    fn make_scope(realm_id: Uuid) -> RealmScope {
        let mut realm = Realm::new(format!("test-realm-{realm_id}"));
        realm.id = RealmId::new(realm_id);
        RealmScope::from_realm(realm)
    }

    fn make_session(realm_id: Uuid, client_id: Uuid, authenticated: bool) -> AuthSession {
        AuthSession::new(AuthSessionParams {
            realm_id: RealmId::new(realm_id),
            client_id,
            protocol: AuthProtocol::OpenIdConnect,
            redirect_uri: "http://localhost/callback".into(),
            response_type: Some("code".into()),
            scope: Some("openid".into()),
            state: None,
            nonce: None,
            user_id: None,
            code: None,
            authenticated,
            webauthn_challenge: None,
            webauthn_challenge_issued_at: None,
            code_challenge: None,
            code_challenge_method: None,
            compass_flow_id: None,
            prompt_consent: false,
            issuer: None,
            resource: None,
            max_age: None,
            acr_values: None,
            acr_essential: false,
        })
    }

    /// A freshly-issued authorization code must have `authenticated = false`.
    ///
    /// RFC 6749 §4.1.2 defines code issuance (step D of the flow); the code has
    /// not been exchanged yet so it must not be pre-marked as used.
    ///
    /// Regression: `update_code` was previously setting `authenticated = true`,
    /// causing the token endpoint to reject the brand-new code immediately with
    /// `CoreError::InvalidToken` — breaking every brokered SSO login where
    /// Ferriskey reused an existing `auth_session` row.
    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_session_may_name_a_compass_flow_the_writer_has_not_stored_yet() {
        let (repo, realm_id, client_id) = setup().await;
        let mut session = make_session(realm_id, client_id, false);
        session.compass_flow_id = Some(Uuid::new_v4());

        repo.create(&session)
            .await
            .expect("the flow row is written by another task, possibly later");

        let stored = repo
            .get_by_session_code(session.id)
            .await
            .expect("read the session back")
            .across_realms();
        assert_eq!(stored.compass_flow_id, session.compass_flow_id);
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn update_code_resets_authenticated_to_false() {
        let (repo, realm_id, client_id) = setup().await;

        // Start with an already-consumed session (authenticated = true).
        let session = make_session(realm_id, client_id, true);
        let created = repo.create(&session).await.expect("create session");
        assert!(created.authenticated, "pre-condition");

        let updated = repo
            .update_code(created.id, "fresh-auth-code".into())
            .await
            .expect("update_code");

        assert!(
            !updated.authenticated,
            "update_code must reset authenticated to false (RFC 6749 §4.1.2)"
        );
        assert_eq!(updated.code, Some("fresh-auth-code".into()));
    }

    /// `update_code` must reset `authenticated` on every call so a session can
    /// be reused across multiple brokered SSO login cycles.
    ///
    /// RFC 6749 §10.5 requires single-use per code, not per session: after a
    /// successful exchange (`authenticated = true`) a subsequent `update_code`
    /// must produce a fresh, exchangeable code.
    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn update_code_enables_reuse_across_login_cycles() {
        let (repo, realm_id, client_id) = setup().await;

        let session = make_session(realm_id, client_id, false);
        let created = repo.create(&session).await.expect("create session");

        // First SSO callback — issues code for first login.
        let after_first = repo
            .update_code(created.id, "code-round-1".into())
            .await
            .expect("first update_code");
        assert!(!after_first.authenticated, "ready for first exchange");

        // Token exchange marks the code as used (RFC 6749 §4.1.3).
        let scoped = Unscoped::new(after_first.clone())
            .in_realm(&make_scope(realm_id))
            .expect("the session belongs to the realm it was created in");
        repo.update_authenticated(&scoped, true)
            .await
            .expect("mark used");

        // Second SSO callback — reuses the session for a new login cycle.
        let after_second = repo
            .update_code(created.id, "code-round-2".into())
            .await
            .expect("second update_code");

        assert!(
            !after_second.authenticated,
            "update_code must reset authenticated to false on reuse (RFC 6749 §10.5)"
        );
        assert_eq!(after_second.code, Some("code-round-2".into()));
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn complete_login_stamps_the_code_the_user_and_the_session_in_one_update() {
        let (repo, realm_id, client_id) = setup().await;

        let session = make_session(realm_id, client_id, true);
        let created = repo.create(&session).await.expect("create session");
        assert!(created.authenticated, "pre-condition");

        let user_id = Uuid::new_v4();
        repo.db
            .execute_unprepared(&format!(
                "INSERT INTO users (id, realm_id, username, email_verified, enabled, created_at, updated_at) \
                 VALUES ('{user_id}', '{realm_id}', 'user-{user_id}', TRUE, TRUE, NOW(), NOW())"
            ))
            .await
            .expect("insert the user the code is issued to");
        let user_session_id = Uuid::new_v4();
        repo.db
            .execute_unprepared(&format!(
                "INSERT INTO user_sessions (id, user_id, realm_id, created_at, expires_at, persistent, authenticated_at) \
                 VALUES ('{user_session_id}', '{user_id}', '{realm_id}', NOW(), NOW() + INTERVAL '1 hour', FALSE, NOW())"
            ))
            .await
            .expect("insert the SSO session the login opened");

        repo.complete_login(created.id, "fresh-code".into(), user_id, user_session_id)
            .await
            .expect("complete_login");

        let updated = repo
            .get_by_session_code(created.id)
            .await
            .expect("read the session back")
            .across_realms();
        assert!(!updated.authenticated);
        assert_eq!(updated.code, Some("fresh-code".into()));
        assert_eq!(updated.user_id, Some(user_id));
        assert_eq!(updated.user_session_id, Some(user_session_id));
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn complete_login_fails_when_the_auth_session_is_gone() {
        let (repo, _realm_id, _client_id) = setup().await;

        let result = repo
            .complete_login(
                Uuid::new_v4(),
                "code".into(),
                Uuid::new_v4(),
                Uuid::new_v4(),
            )
            .await;

        assert!(
            matches!(result, Err(AuthenticationError::NotFound)),
            "completing an unknown auth session must fail, got {result:?}"
        );
    }

    /// Binding an auth session that no longer exists must not report success,
    /// otherwise the code exchange silently opens a second SSO session.
    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn bind_user_session_fails_when_the_auth_session_is_gone() {
        let (repo, _realm_id, _client_id) = setup().await;

        let result = repo.bind_user_session(Uuid::new_v4(), Uuid::new_v4()).await;

        assert!(
            matches!(result, Err(AuthenticationError::NotFound)),
            "binding an unknown auth session must fail, got {result:?}"
        );
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_code_can_be_claimed_only_once() {
        let (repo, realm_id, client_id) = setup().await;
        let created = repo
            .create(&make_session(realm_id, client_id, false))
            .await
            .expect("create session");
        let issued = repo
            .update_code(created.id, "claim-once".into())
            .await
            .expect("issue code");
        let scoped = Unscoped::new(issued)
            .in_realm(&make_scope(realm_id))
            .expect("the session belongs to the realm it was created in");

        let (first, second) = tokio::join!(repo.claim_code(&scoped), repo.claim_code(&scoped));
        let wins = [first.expect("claim"), second.expect("claim")]
            .iter()
            .filter(|claimed| **claimed)
            .count();

        assert_eq!(wins, 1, "exactly one concurrent claim must win");
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL — run with: cargo test -p ferriskey-core -- --ignored"]
    async fn a_replaced_code_cannot_be_claimed() {
        let (repo, realm_id, client_id) = setup().await;
        let created = repo
            .create(&make_session(realm_id, client_id, false))
            .await
            .expect("create session");
        let stale = repo
            .update_code(created.id, "first-code".into())
            .await
            .expect("issue code");
        repo.update_code(created.id, "second-code".into())
            .await
            .expect("reissue code");
        let scoped = Unscoped::new(stale)
            .in_realm(&make_scope(realm_id))
            .expect("the session belongs to the realm it was created in");

        assert!(!repo.claim_code(&scoped).await.expect("claim"));
    }
}
