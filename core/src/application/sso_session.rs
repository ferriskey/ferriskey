use std::sync::Arc;

use ferriskey_domain::token_lifetime::TokenLifetimes;
use uuid::Uuid;

use crate::domain::authentication::assurance::FactorUse;
use crate::domain::authentication::ports::{OpenedSsoSession, SessionOrigin, SsoSessionPort};
use crate::domain::authentication::services::{NewSession, open_or_reauthenticate_session};
use crate::domain::client::ports::ClientRepository;
use crate::domain::common::entities::app_errors::CoreError;
use crate::domain::realm::entities::RealmScope;
use crate::domain::realm::ports::RealmRepository;
use crate::domain::seawatch::SecurityEventRepository;
use crate::domain::session::ports::UserSessionRepository;

/// Opens SSO sessions the same way the authentication service does, for the
/// login steps that live outside it.
#[derive(Clone, Debug)]
pub struct SsoSessionAdapter<S, E, R, C>
where
    S: UserSessionRepository,
    E: SecurityEventRepository,
    R: RealmRepository,
    C: ClientRepository,
{
    session_repository: Arc<S>,
    security_event_repository: Arc<E>,
    realm_repository: Arc<R>,
    client_repository: Arc<C>,
}

impl<S, E, R, C> SsoSessionAdapter<S, E, R, C>
where
    S: UserSessionRepository,
    E: SecurityEventRepository,
    R: RealmRepository,
    C: ClientRepository,
{
    pub fn new(
        session_repository: Arc<S>,
        security_event_repository: Arc<E>,
        realm_repository: Arc<R>,
        client_repository: Arc<C>,
    ) -> Self {
        Self {
            session_repository,
            security_event_repository,
            realm_repository,
            client_repository,
        }
    }
}

impl<S, E, R, C> SsoSessionPort for SsoSessionAdapter<S, E, R, C>
where
    S: UserSessionRepository,
    E: SecurityEventRepository,
    R: RealmRepository,
    C: ClientRepository,
{
    async fn open_for_login(
        &self,
        scope: &RealmScope,
        user_id: Uuid,
        client_id: Uuid,
        remember_me: bool,
        reauth_session_id: Option<Uuid>,
        factors: Vec<FactorUse>,
    ) -> Result<OpenedSsoSession, CoreError> {
        let realm_settings = self
            .realm_repository
            .get_realm_settings(scope.id())
            .await?
            .ok_or(CoreError::InvalidRealm)?;

        let client = self
            .client_repository
            .get_by_id(scope.id(), client_id)
            .await
            .map_err(|_| CoreError::InvalidClient)?
            .in_realm(scope)
            .map_err(|_| CoreError::InvalidClient)?
            .into_inner();

        let lifetimes = TokenLifetimes::resolve(&realm_settings, &client);

        let (session, cookie) = open_or_reauthenticate_session(
            self.session_repository.as_ref(),
            self.security_event_repository.as_ref(),
            reauth_session_id,
            user_id,
            scope,
            NewSession {
                lifetime_seconds: lifetimes.refresh_token,
                persistent: remember_me && realm_settings.remember_me_enabled,
                origin: &SessionOrigin::default(),
            },
            &factors,
        )
        .await?;

        Ok(OpenedSsoSession {
            session_id: session.id,
            max_age_secs: session.cookie_max_age(),
            cookie,
        })
    }

    async fn open_for_action_link(
        &self,
        scope: &RealmScope,
        user_id: Uuid,
        client_id: Option<Uuid>,
        factors: Vec<FactorUse>,
    ) -> Result<OpenedSsoSession, CoreError> {
        let realm_settings = self
            .realm_repository
            .get_realm_settings(scope.id())
            .await?
            .ok_or(CoreError::InvalidRealm)?;

        let lifetimes = match client_id {
            Some(client_id) => {
                let client = self
                    .client_repository
                    .get_by_id(scope.id(), client_id)
                    .await
                    .map_err(|_| CoreError::InvalidClient)?
                    .in_realm(scope)
                    .map_err(|_| CoreError::InvalidClient)?
                    .into_inner();
                TokenLifetimes::resolve(&realm_settings, &client)
            }
            None => TokenLifetimes::from_realm(&realm_settings),
        };

        let (session, cookie) = open_or_reauthenticate_session(
            self.session_repository.as_ref(),
            self.security_event_repository.as_ref(),
            None,
            user_id,
            scope,
            NewSession {
                lifetime_seconds: lifetimes.refresh_token,
                persistent: false,
                origin: &SessionOrigin::default(),
            },
            &factors,
        )
        .await?;

        Ok(OpenedSsoSession {
            session_id: session.id,
            max_age_secs: session.cookie_max_age(),
            cookie,
        })
    }

    async fn revoke_opened_session(
        &self,
        scope: &RealmScope,
        session_id: Uuid,
    ) -> Result<(), CoreError> {
        let Some(unscoped) = self
            .session_repository
            .find_by_id(session_id)
            .await
            .map_err(|_| CoreError::InternalServerError)?
        else {
            return Ok(());
        };
        let scoped = unscoped
            .in_realm(scope)
            .map_err(|_| CoreError::InternalServerError)?;
        self.session_repository
            .delete(&scoped)
            .await
            .map_err(|_| CoreError::InternalServerError)
    }
}
